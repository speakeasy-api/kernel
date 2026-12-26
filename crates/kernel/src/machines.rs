use super::*;
use gpui_kit::component::live_region::LiveRegion;
use qrcode::{Color, QrCode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

pub(super) enum MachineEvent {
    Call {
        host: String,
        command: String,
        args: Value,
    },
    Select(String),
    All,
    Close,
    Inform(String),
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Status {
    mobile: bool,
    joined: bool,
    hosting: Option<String>,
    inviting: bool,
    network: Option<String>,
    local: Option<String>,
    known: BTreeSet<String>,
    connected_clients: BTreeSet<String>,
    hosts: BTreeMap<String, Vec<String>>,
    reconnecting: bool,
    warning: Option<String>,
    tailnet: Option<String>,
    paused: Vec<Paused>,
    guests: Vec<Guest>,
    shared: BTreeMap<String, Shared>,
    offering: bool,
}

/// What a guest can do with the sessions on one machine.
#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Access {
    Read,
    Write,
}

/// Someone who can see part of this mesh.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Guest {
    /// Empty until the invitation is accepted.
    id: String,
    login: String,
    machines: BTreeMap<String, Access>,
    projects: BTreeMap<String, String>,
    viewing: bool,
}

impl Guest {
    fn terms(&self) -> Value {
        json!({"machines":self.machines, "projects":self.projects})
    }
    fn complete(&self) -> bool {
        !self.machines.is_empty() && !self.projects.is_empty()
    }
    fn summary(&self) -> String {
        let count = |n: usize, what: &str| match n {
            1 => format!("1 {what}"),
            n => format!("{n} {what}s"),
        };
        if !self.complete() {
            return "Sees nothing".into();
        }
        let writes = self.machines.values().any(|a| *a == Access::Write);
        format!(
            "{} · {} on {}",
            if writes { "Can write" } else { "Can read" },
            count(self.projects.len(), "project"),
            count(self.machines.len(), "machine"),
        )
    }
}

/// A machine that someone else lets us use.
#[derive(Clone, Deserialize)]
struct Shared {
    link: String,
    owner: String,
    access: Option<Access>,
}

/// Projects by ID, with the machines that have sessions in them.
pub(super) type Projects = BTreeMap<String, (String, BTreeSet<String>)>;

/// A mesh of another tailnet.
#[derive(Clone, Deserialize)]
struct Paused {
    network: String,
    tailnet: Option<String>,
    machines: usize,
}

impl Paused {
    fn name(&self) -> &str {
        self.tailnet.as_deref().unwrap_or("another tailnet")
    }
}

impl Status {
    fn available(&self, ip: &str, hosts: &BTreeSet<String>) -> bool {
        self.local.as_deref() != Some(ip)
            && !hosts.contains(ip)
            && !self.connected_clients.contains(ip)
            && !self.shared.contains_key(ip)
    }

    fn hosted_elsewhere(&self) -> bool {
        !self.mobile
            && self.hosting.is_none()
            && self
                .local
                .as_ref()
                .is_some_and(|ip| self.hosts.contains_key(ip))
    }
    fn remotes(&self) -> BTreeSet<String> {
        let mut peers = self.known.clone();
        peers.extend(self.hosts.keys().cloned());
        peers.retain(|ip| !self.shared.contains_key(ip));
        if let Some(host) = self.hosting.as_ref().or(self.local.as_ref()) {
            peers.remove(host);
        }
        peers
    }
    /// Every machine of this mesh that a guest could get access to.
    fn own(&self) -> Vec<String> {
        let this =
            (self.hosting.iter()).chain(self.local.iter().filter(|_| self.hosted_elsewhere()));
        this.cloned().chain(self.remotes()).collect()
    }
}

#[derive(Clone, Deserialize)]
struct Peer {
    name: String,
    ip: String,
    os: String,
    online: bool,
}

impl Peer {
    fn phone(&self) -> bool {
        let os = self.os.to_lowercase();
        os.contains("ios") || os.contains("android")
    }
}

// Limits enforced by kernel_core::mesh.
const APPROVAL: Duration = Duration::from_secs(90);
const INVITATION: Duration = Duration::from_secs(120);
const GUEST_INVITATION: Duration = Duration::from_secs(600);
const ARMING: Duration = Duration::from_millis(800);

fn remaining(age: Duration, limit: Duration) -> String {
    let left = limit.saturating_sub(age).as_secs_f32().ceil() as u64;
    format!("{}:{:02}", left / 60, left % 60)
}

#[derive(Deserialize)]
struct Request {
    id: String,
    name: String,
    ip: String,
    #[serde(skip, default = "Instant::now")]
    received: Instant,
}

#[derive(Default)]
enum Page {
    #[default]
    List,
    Host,
    Leave,
    Forget(Paused),
    Invite {
        code: String,
        qr: Rc<QrCode>,
        copied: bool,
        issued: Instant,
    },
    Pair {
        host: String,
        code: String,
    },
    Rename(String),
    /// What a guest can do, before or after inviting them.
    Guest(Guest),
    Offer {
        code: String,
        copied: bool,
        issued: Instant,
    },
    Unshare(Guest),
    Accept(String),
    Unlink(Shared),
    Connect {
        peer: Peer,
        ssh: bool,
        checked: bool,
        done: bool,
    },
}

#[derive(Clone, Copy)]
enum Operation {
    Host,
    Show,
    Hide,
    Join,
    Rename,
    Leave,
    Forget,
    Request,
    Check,
    Install,
    Connect,
    Share,
    Withdraw,
    Update,
    Unshare,
    Accept,
    Unlink,
}

impl Operation {
    fn peer_command(
        self,
        ip: &str,
        user: &str,
        checked: bool,
        hosting: bool,
    ) -> Result<(&'static str, Value), &'static str> {
        use Operation::*;
        let user = user.trim();
        if matches!(self, Check | Install | Connect) && user.is_empty() {
            return Err("Enter an SSH username.");
        }
        if matches!(self, Install | Connect) && !checked {
            return Err("Check the SSH connection first.");
        }
        let action = match self {
            Request | Connect if !hosting => return Ok(("mesh_join", json!({"code":null}))),
            Request => return Ok(("mesh_request", json!({"ip":ip}))),
            Check => "check",
            Install => "install",
            Connect => "connect",
            _ => unreachable!(),
        };
        Ok((
            "mesh_provision",
            json!({"ip":ip,"user":user,"action":action}),
        ))
    }

    fn progress(self) -> &'static str {
        match self {
            Self::Host => "Starting to host…",
            Self::Show => "Creating invitation…",
            Self::Hide => "Closing invitation…",
            Self::Join | Self::Connect => "Pairing…",
            Self::Rename => "Saving name…",
            Self::Leave | Self::Forget => "Leaving mesh…",
            Self::Request => "Waiting for approval on the other computer…",
            Self::Check => "Checking Kernel and harnesses…",
            Self::Install => "Installing Kernel. This can take a few minutes…",
            Self::Share => "Creating invitation…",
            Self::Withdraw => "Withdrawing invitation…",
            Self::Update => "Saving…",
            Self::Unshare => "Ending access…",
            Self::Accept => "Opening invitation…",
            Self::Unlink => "Removing…",
        }
    }
}

pub(super) struct Machines {
    status: Option<Status>,
    status_error: Option<String>,
    page: Page,
    pending: Option<Operation>,
    started: Instant,
    error: Option<String>,
    message: Option<String>,
    invitation: Entity<InputState>,
    name: Entity<InputState>,
    user: Entity<InputState>,
    requests: VecDeque<Request>,
    responding: Option<(String, bool)>,
    response_error: Option<(String, String)>,
    peers: Vec<Peer>,
    active: bool,
    discovering: bool,
    cancel_invitation: bool,
    discovery_error: Option<String>,
    offline: bool,
    paste_open: bool,
    filter: Option<String>,
    names: BTreeMap<String, String>,
    pub(super) projects: Projects,
}

impl EventEmitter<MachineEvent> for Machines {}

const PAIR: &str = "kernel:pair:v2:";
const GUEST: &str = "kernel:guest:v1:";

fn invitation_host<'a>(code: &'a str, kind: &str) -> Option<&'a str> {
    let (host, key) = code.strip_prefix(kind)?.split_once(':')?;
    if !matches!(
        host.parse::<std::net::Ipv4Addr>().ok()?.octets(),
        [100, 64..=127, _, _]
    ) {
        return None;
    }
    (key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())).then_some(host)
}

fn call(host: &str, command: &str, args: Value, cx: &mut Context<Machines>) {
    cx.emit(MachineEvent::Call {
        host: host.into(),
        command: command.into(),
        args,
    });
}

impl Machines {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        let user = cx.new(|cx| InputState::new(w, cx).placeholder("SSH username"));
        cx.subscribe(&user, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Page::Connect { checked, .. } = &mut this.page
            {
                *checked = false;
                this.message = None;
                this.error = None;
                cx.notify();
            }
        })
        .detach();
        Self {
            status: None,
            status_error: None,
            page: Page::List,
            pending: None,
            started: Instant::now(),
            error: None,
            message: None,
            invitation: cx.new(|cx| {
                InputState::new(w, cx)
                    .masked(true)
                    .placeholder("Invitation")
            }),
            name: cx.new(|cx| {
                InputState::new(w, cx)
                    .placeholder("Device name")
                    .validate(|s, _| s.chars().count() <= 64 && !s.chars().any(char::is_control))
            }),
            user,
            requests: VecDeque::new(),
            responding: None,
            response_error: None,
            peers: vec![],
            active: false,
            discovering: false,
            cancel_invitation: false,
            discovery_error: None,
            offline: false,
            paste_open: false,
            filter: None,
            names: BTreeMap::new(),
            projects: Projects::new(),
        }
    }

    pub(super) fn request(&mut self, data: Value, cx: &mut Context<Self>) {
        let Ok(req) = serde_json::from_value::<Request>(data) else {
            return;
        };
        let id = req.id.clone();
        if self.requests.iter().any(|r| r.id == id) {
            return;
        }
        self.requests.push_back(req);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(APPROVAL).await;
            _ = this.update(cx, |this, cx| {
                // An answer in flight reports its own result.
                let expired = this
                    .requests
                    .iter()
                    .position(|r| r.id == id)
                    .and_then(|i| this.requests.remove(i))
                    .filter(|_| this.responding.as_ref().is_none_or(|(r, _)| *r != id));
                if let Some(r) = expired
                    && this.response_error.is_none()
                {
                    cx.emit(MachineEvent::Inform(format!(
                        "The pairing request from {} expired. Send it again to connect.",
                        r.name
                    )));
                }
                if this
                    .response_error
                    .as_ref()
                    .is_some_and(|(failed, _)| failed == &id)
                {
                    this.response_error = None;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn invite(&mut self, cx: &mut Context<Self>) {
        self.start(Operation::Show, cx);
    }

    /// Show what the first guest can do.
    pub(super) fn edit_guest(&mut self, cx: &mut Context<Self>) {
        let guest = self.status.as_ref().and_then(|s| s.guests.first());
        if let Some(guest) = guest.cloned() {
            self.navigate(Page::Guest(guest));
            cx.notify();
        }
    }

    fn discover(&mut self, cx: &mut Context<Self>) {
        if !self.discovering {
            self.discovering = true;
            self.discovery_error = None;
            call("", "mesh_discover", json!({}), cx);
        }
    }

    fn refresh(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status_error = None;
        let old = self.status.as_ref();
        let discover = !status.mobile
            && status.local.is_some()
            && old.is_none_or(|s| s.local != status.local || s.network != status.network);
        if old.is_some_and(|s| s.network != status.network || s.joined != status.joined) {
            self.names.clear();
            self.filter = None;
        }
        if let Page::Invite { issued, .. } = &self.page {
            // An expired code stays, so it can be explained and replaced.
            // The host may notice the expiry slightly before this window does.
            let expired = issued.elapsed() + Duration::from_secs(2) >= INVITATION;
            if status.local.is_none() {
                self.navigate(Page::List);
                self.error =
                    Some("Tailscale disconnected, so the invitation was closed. Reconnect it, then show a new code.".into());
                if status.inviting {
                    self.start(Operation::Hide, cx);
                }
            } else if !status.inviting && !expired {
                self.navigate(Page::List);
                self.message = Some(
                    "The invitation was used. The new device appears here once it connects.".into(),
                );
            }
        }
        if let Page::Offer { issued, .. } = &self.page
            && !status.offering
            && issued.elapsed() + Duration::from_secs(2) < GUEST_INVITATION
        {
            self.navigate(Page::List);
            self.message = Some("The invitation was accepted.".into());
        }
        self.status = Some(status);
        if discover && self.active {
            self.discover(cx);
        }
    }

    fn start(&mut self, op: Operation, cx: &mut Context<Self>) {
        use Operation::*;
        if self.pending.is_some() {
            return;
        }
        self.error = None;
        self.message = None;
        self.pending = Some(op);
        self.started = Instant::now();
        if matches!(op, Host | Show) {
            self.cancel_invitation = false;
        }
        match op {
            Host => call("", "mesh_join", json!({"code":null}), cx),
            Show | Hide => call("", "mesh_invite", json!({"show":matches!(op,Show)}), cx),
            Leave => call("", "mesh_leave", json!({}), cx),
            Forget => {
                let Page::Forget(mesh) = &self.page else {
                    unreachable!()
                };
                call("", "mesh_leave", json!({"network":mesh.network}), cx);
            }
            Join => {
                let Page::Pair { code, .. } = &self.page else {
                    unreachable!()
                };
                call("", "mesh_join", json!({"code":code}), cx);
            }
            Share => {
                let Page::Guest(guest) = &self.page else {
                    unreachable!()
                };
                call("", "mesh_share", json!({"terms":guest.terms()}), cx);
            }
            Withdraw => call("", "mesh_share", json!({"terms":null}), cx),
            Update => {
                let Page::Guest(guest) = &self.page else {
                    unreachable!()
                };
                let args = json!({"id":guest.id, "terms":guest.terms()});
                call("", "mesh_guest", args, cx);
            }
            Unshare => {
                let Page::Unshare(guest) = &self.page else {
                    unreachable!()
                };
                call("", "mesh_guest", json!({"id":guest.id, "terms":null}), cx);
            }
            Accept => {
                let Page::Accept(code) = &self.page else {
                    unreachable!()
                };
                call("", "mesh_accept", json!({"code":code}), cx);
            }
            Unlink => {
                let Page::Unlink(shared) = &self.page else {
                    unreachable!()
                };
                call("", "mesh_unlink", json!({"id":shared.link}), cx);
            }
            Rename => {
                let Page::Rename(host) = &self.page else {
                    unreachable!()
                };
                call(
                    host,
                    "mesh_info",
                    json!({"name":self.name.read(cx).value().trim()}),
                    cx,
                );
            }
            Request | Check | Install | Connect => {
                let Page::Connect { peer, checked, .. } = &mut self.page else {
                    unreachable!()
                };
                if matches!(op, Check) {
                    *checked = false;
                }
                let hosting = self.status.as_ref().is_some_and(|s| s.hosting.is_some());
                match op.peer_command(&peer.ip, &self.user.read(cx).value(), *checked, hosting) {
                    Ok((command, args)) => call("", command, args, cx),
                    Err(error) => {
                        self.pending = None;
                        self.error = Some(error.into());
                    }
                }
            }
        }
    }

    pub(super) fn result(
        &mut self,
        command: &str,
        result: Result<Value, String>,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        match command {
            "mesh_status" => {
                match result.and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string())) {
                    Ok(s) => self.refresh(s, cx),
                    Err(e) => self.status_error = Some(e),
                }
            }
            "mesh_discover" => {
                self.discovering = false;
                self.peers.clear();
                match result
                    .and_then(|v| serde_json::from_value::<Vec<Peer>>(v).map_err(|e| e.to_string()))
                {
                    Ok(mut peers) => {
                        peers.sort_by_key(|p| (!p.online, p.name.to_lowercase()));
                        self.peers = peers;
                    }
                    Err(e) => self.discovery_error = Some(e),
                }
            }
            "mesh_respond" => {
                if let Some((id, allow)) = self.responding.take() {
                    match result {
                        Ok(_) => {
                            let Some(i) = self.requests.iter().position(|r| r.id == id) else {
                                return;
                            };
                            let r = self.requests.remove(i).unwrap();
                            cx.emit(MachineEvent::Inform(if allow {
                                format!(
                                    "Allowed {}. It appears in Machines once pairing finishes.",
                                    r.name
                                )
                            } else {
                                format!("Declined {}. Nothing was shared.", r.name)
                            }));
                        }
                        Err(error) if self.requests.front().is_some_and(|r| r.id == id) => {
                            self.response_error = Some((id, error))
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
            }
            _ => {
                let Some(op) = self.pending.take() else {
                    return;
                };
                if let Err(e) = result.and_then(|value| self.finish(op, command, value, cx)) {
                    self.error = Some(e);
                }
                if self.pending.is_none() {
                    call("", "mesh_status", json!({}), cx);
                }
            }
        }
    }

    pub(super) fn cache_name(&mut self, host: String, info: &Value) {
        if let Some(name) = info["name"].as_str() {
            self.names.insert(host, name.into());
        }
    }

    fn finish(
        &mut self,
        op: Operation,
        command: &str,
        value: Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use Operation::*;
        match op {
            Host if self.cancel_invitation => self.navigate(Page::List),
            Show if self.cancel_invitation => self.start(Hide, cx),
            Host => self.start(Show, cx),
            Show => {
                let code = value.as_str().ok_or("Missing invitation")?.to_string();
                let qr = QrCode::new(&code).map_err(|e| e.to_string())?;
                self.page = Page::Invite {
                    code,
                    qr: Rc::new(qr),
                    copied: false,
                    // The host starts its clock while this call is in flight.
                    issued: self.started - demo::invitation_age(),
                };
            }
            Hide => {}
            Share => {
                self.page = Page::Offer {
                    code: value.as_str().ok_or("Missing invitation")?.to_string(),
                    copied: false,
                    issued: self.started,
                };
            }
            Withdraw | Update | Unshare | Unlink => self.navigate(Page::List),
            Accept => {
                self.navigate(Page::List);
                self.message = Some("Done. What they share with you is in your sidebar.".into());
            }
            Forget => self.navigate(Page::List),
            Leave => {
                self.active = false;
                self.page = Page::List;
                self.names.clear();
                self.filter = None;
                self.status = None;
                cx.emit(MachineEvent::Select(String::new()));
            }
            Join => {
                let host = value.as_str().ok_or("Missing paired host")?.to_string();
                self.select(host, cx);
            }
            Rename => {
                if let Page::Rename(host) = std::mem::take(&mut self.page) {
                    self.cache_name(host.clone(), &value);
                    let name = self.label(&host);
                    self.message = Some(format!("Saved. It is now shown as {name}."));
                }
            }
            Request | Connect if command == "mesh_join" => {
                if let Some(s) = &mut self.status {
                    s.hosting = Some(value.as_str().ok_or("Missing host address")?.into());
                }
                self.start(op, cx);
            }
            Request | Connect | Install | Check => {
                self.message = value.as_str().map(str::to_string);
                if let Page::Connect { checked, done, .. } = &mut self.page {
                    if matches!(op, Check) {
                        *checked = true;
                    }
                    *done = matches!(op, Request | Connect);
                }
            }
        }
        Ok(())
    }

    fn navigate(&mut self, page: Page) {
        self.page = page;
        self.error = None;
        self.message = None;
    }

    pub(super) fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.active = false;
        self.paste_open = false;
        self.back(cx);
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if matches!(self.pending, Some(Operation::Host | Operation::Show)) {
            self.cancel_invitation = true;
        }
        if matches!(self.page, Page::Invite { .. }) {
            self.start(Operation::Hide, cx);
        }
        if self.pending.is_none() || matches!(self.pending, Some(Operation::Hide)) {
            self.navigate(Page::List);
        }
        cx.notify();
    }

    fn select(&mut self, host: String, cx: &mut Context<Self>) {
        self.dismiss(cx);
        self.filter = Some(host.clone());
        cx.emit(MachineEvent::Select(host));
    }

    #[cfg(target_os = "ios")]
    fn scan(&mut self, photo: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        w.blur(cx);
        cx.spawn_in(w, async move |this, cx| {
            let result = ios::scan(photo).await;
            let _ = this.update_in(cx, |machines, w, cx| {
                if !machines.active
                    || !matches!(machines.page, Page::List)
                    || machines
                        .status
                        .as_ref()
                        .is_none_or(|s| s.joined || s.local.is_none())
                {
                    return;
                }
                match result {
                    Ok(Some(code)) => machines.review(&code, w, cx),
                    Ok(None) => {}
                    Err(error) => machines.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn review(&mut self, code: &str, w: &mut Window, cx: &mut Context<Self>) {
        let code = code.trim();
        let joined = self.status.as_ref().is_some_and(|s| s.joined);
        let page = if invitation_host(code, GUEST).is_some() {
            Page::Accept(code.into())
        } else if let Some(host) = invitation_host(code, PAIR).filter(|_| !joined) {
            Page::Pair {
                host: host.into(),
                code: code.into(),
            }
        } else {
            self.error = Some(if joined && code.starts_with(PAIR) {
                "This invitation pairs your own devices, and this one is already paired.".into()
            } else {
                "Use a complete Kernel invitation.".into()
            });
            return;
        };
        self.invitation.update(cx, |s, cx| s.set_value("", w, cx));
        self.paste_open = false;
        self.navigate(page);
    }
}
/// Removes this device from the group of paired machines.
fn disconnect(s: &Status) -> &'static str {
    match (s.mobile, s.hosting.is_some()) {
        (true, _) => "Disconnect this phone",
        (_, true) => "Stop hosting and disconnect",
        _ => "Disconnect this computer",
    }
}

fn note(text: impl Into<SharedString>) -> Div {
    div().text_color(rgb(MUTED)).child(text.into())
}

fn small(text: impl Into<SharedString>) -> Div {
    note(text)
        .truncate()
        .text_size(scaled(12.))
        .line_height(scaled(18.))
}

fn button(
    label: &'static str,
    color: u32,
    cx: &Context<Machines>,
    action: impl Fn(&mut Machines, &mut Window, &mut Context<Machines>) + 'static,
) -> ui::Control {
    ui::button(label, label, ui::Kind::Secondary)
        .text_color(rgb(color))
        .on_click(cx.listener(move |this, _, w, cx| {
            action(this, w, cx);
            cx.notify();
        }))
}

fn run(label: &'static str, op: Operation, cx: &Context<Machines>) -> ui::Control {
    button(
        label,
        if matches!(
            op,
            Operation::Leave | Operation::Forget | Operation::Unshare | Operation::Unlink
        ) {
            RED
        } else {
            TX
        },
        cx,
        move |this, _, cx| this.start(op, cx),
    )
}

fn field(input: &Entity<InputState>) -> Div {
    div()
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(rgb(EDGE))
        .bg(rgb(BG))
        .px(px(8.))
        .py(px(5.))
        .child(Input::new(input).appearance(false))
}

fn qr_image(qr: Rc<QrCode>) -> impl IntoElement {
    let step = (250 / (qr.width() + 8)) as f32;
    let side = step * (qr.width() + 8) as f32;
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            window.paint_quad(fill(bounds, rgb(0xffffff)));
            for y in 0..qr.width() {
                for x in 0..qr.width() {
                    if qr[(x, y)] == Color::Dark {
                        let origin = bounds.origin
                            + point(px((x + 4) as f32 * step), px((y + 4) as f32 * step));
                        window.paint_quad(fill(
                            Bounds::new(origin, size(px(step), px(step))),
                            rgb(0),
                        ));
                    }
                }
            }
        },
    )
    .size(px(side))
    .flex_none()
}

impl Machines {
    fn label(&self, host: &str) -> String {
        self.names
            .get(host)
            .filter(|name| !name.is_empty() && *name != host)
            .cloned()
            .or_else(|| {
                self.peers
                    .iter()
                    .find(|p| p.ip == host)
                    .map(|p| p.name.clone())
            })
            .unwrap_or_else(|| host.into())
    }

    fn host_row(&self, host: &str, s: &Status, cx: &Context<Self>) -> impl IntoElement {
        let local = host.is_empty();
        let target = if local {
            s.hosting.clone()
        } else {
            Some(host.to_string())
        };
        let name = if local {
            "This computer".to_string()
        } else {
            self.label(host)
        };
        let online = local || s.hosts.contains_key(host);
        let detail = if local {
            s.hosting
                .as_ref()
                .map(|h| format!("Hosting · {}", self.label(h)))
                .unwrap_or_else(|| {
                    if s.hosted_elsewhere() {
                        "Hosted by another Kernel window".into()
                    } else {
                        "Local".into()
                    }
                })
        } else {
            match s.hosts.get(host) {
                None => "Offline".into(),
                Some(path) if path.len() > 1 => format!("Via {}", self.label(&path[0])),
                _ => "Direct".into(),
            }
        };
        let id = host.to_string();
        let selected = self.filter.as_deref() == Some(host);
        row()
            .id(SharedString::from(format!("machine:{host}")))
            .border_t_1()
            .border_color(rgb(LINE))
            .when(selected, |el| el.bg(rgb(HOVER)))
            .child(
                ui::control("select", Role::Button, format!("Show sessions on {name}"))
                    .aria_description(detail.clone())
                    .aria_selected(selected)
                    .min_h(px(55.))
                    .min_w_0()
                    .flex_1()
                    .gap(px(12.))
                    .px(px(8.))
                    .blocked((!online).then(|| {
                        format!(
                            "{name} is offline. Check that it is awake and connected to Tailscale."
                        )
                    }))
                    .unfaded()
                    .when(!online, |el| el.text_color(rgb(MUTED)))
                    .hover(|s| s.bg(rgb(HOVER)))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(id.clone(), cx)))
                    .child(icon("monitor", 16., MUTED))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().child(name.clone()))
                            .child(
                                note(detail)
                                    .truncate()
                                    .text_size(scaled(12.))
                                    .line_height(scaled(18.)),
                            ),
                    )
                    .when(selected, |el| el.child(icon("check", 16., TX))),
            )
            .when(!s.mobile && !local && s.local.is_some(), |el| {
                let peer = Peer {
                    name: name.clone(),
                    ip: host.into(),
                    os: String::new(),
                    online,
                };
                el.child(
                    button("SSH", MUTED, cx, move |this, w, cx| {
                        this.connect(peer.clone(), true, w, cx)
                    })
                    .label(format!("Check or update {name} over SSH"))
                    .border_0()
                    .px(px(8.))
                    .min_h(px(44.)),
                )
            })
            .when_some(target.filter(|_| online), |el, id| {
                el.child(
                    ui::icon_button("rename", "pencil", format!("Rename {name}"))
                        .w(px(if cfg!(mobile) { 44. } else { 32. }))
                        .h(px(44.))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let name = this.names.get(&id).cloned().unwrap_or_default();
                            this.name
                                .update(cx, |input, cx| input.set_value(name, w, cx));
                            this.navigate(Page::Rename(id.clone()));
                            cx.notify();
                        })),
                )
            })
    }

    fn connect(&mut self, peer: Peer, ssh: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.user.update(cx, |s, cx| s.set_value("", w, cx));
        self.navigate(Page::Connect {
            peer,
            ssh,
            checked: false,
            done: false,
        });
    }

    fn discovery(
        &self,
        w: &Window,
        s: &Status,
        hosts: &BTreeSet<String>,
        cx: &Context<Self>,
    ) -> Div {
        let view = col().mt(px(14.)).child(
            row()
                .h(px(44.))
                .justify_between()
                .child(settings::caption("Discovered on Tailscale").text_color(rgb(MUTED)))
                .child(
                    ui::icon_button("refresh", "refresh", "Look for machines again")
                        .disabled(self.discovering)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.discover(cx);
                            cx.notify();
                        })),
                ),
        );
        if self.discovering {
            return view.child(note("Checking Tailscale…"));
        }
        if let Some(e) = &self.discovery_error {
            return view.child(notices::Problem::new("discovery-error", e));
        }
        let (online, offline): (Vec<_>, Vec<_>) = self
            .peers
            .iter()
            .filter(|p| s.available(&p.ip, hosts))
            .partition(|p| p.online);
        if online.is_empty() && offline.is_empty() {
            return view.child(note("No other machines found."));
        }
        let mut peers = col()
            .id("discovery-peers")
            .overflow_y_scroll()
            .max_h(px((f32::from(w.viewport_size().height) * 0.38).min(300.)));
        for (i, peer) in online.iter().enumerate() {
            peers = peers.child(
                self.peer_row(peer, s, cx)
                    .when(i > 0, |el| el.border_t_1().border_color(rgb(LINE))),
            );
        }
        if !offline.is_empty() {
            peers = peers.child(
                ui::control(
                    "offline",
                    Role::Button,
                    format!("Offline machines, {}", offline.len()),
                )
                .aria_expanded(self.offline)
                .flex_none()
                .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 38. }))
                .px(px(8.))
                .gap(px(14.))
                .when(!online.is_empty(), |el| {
                    el.border_t_1().border_color(rgb(LINE))
                })
                .text_size(scaled(12.))
                .text_color(rgb(MUTED))
                .hover(|el| el.text_color(rgb(TX)))
                .child(icon(
                    if self.offline {
                        "chevron-down"
                    } else {
                        "chevron"
                    },
                    14.,
                    MUTED,
                ))
                .child(format!("Offline ({})", offline.len()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.offline = !this.offline;
                    cx.notify();
                })),
            );
            if self.offline {
                for peer in offline {
                    peers = peers.child(self.peer_row(peer, s, cx));
                }
            }
        }
        view.child(peers)
    }

    fn peer_row(&self, peer: &Peer, s: &Status, cx: &Context<Self>) -> ui::Control {
        let phone = peer.phone();
        let hosting = s.hosting.is_some();
        ui::control(
            SharedString::from(format!("peer:{}", peer.ip)),
            Role::Button,
            format!("Connect {}", peer.name),
        )
        .aria_description(format!("{} {}", peer.os, peer.ip))
        .blocked((!peer.online).then(|| {
            format!(
                "{} is offline. Wake it and connect it to Tailscale.",
                peer.name
            )
        }))
        .unfaded()
        .flex_none()
        .min_h(px(56.))
        .px(px(8.))
        .gap(px(12.))
        .when(!peer.online, |el| el.text_color(rgb(MUTED)))
        .child(icon(if phone { "phone" } else { "monitor" }, 16., MUTED))
        .child(
            col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().truncate().child(peer.name.clone()))
                .child(
                    mono()
                        .truncate()
                        .line_height(scaled(17.))
                        .text_color(rgb(MUTED))
                        .child(format!("{} · {}", peer.os, peer.ip)),
                ),
        )
        .when(peer.online, |el| {
            let peer = peer.clone();
            el.child(
                row()
                    .gap(px(4.))
                    .text_size(scaled(12.))
                    .text_color(rgb(MUTED))
                    .child("Connect")
                    .child(icon("chevron", 13., MUTED)),
            )
            .hover(|s| s.bg(rgb(HOVER)))
            .on_click(cx.listener(move |this, _, w, cx| {
                if !phone {
                    this.connect(peer.clone(), false, w, cx);
                } else if hosting {
                    this.start(Operation::Show, cx);
                } else {
                    this.navigate(Page::Host);
                }
                cx.notify();
            }))
        })
    }

    fn list(&self, w: &Window, s: &Status, cx: &Context<Self>) -> Div {
        let confirming = matches!(self.page, Page::Host);
        let hosts = s.remotes();
        let mut view = col();
        if !s.mobile || !hosts.is_empty() {
            let mut rows = col().border_y_1().border_color(rgb(EDGE)).child(
                ui::control(
                    "all-machines",
                    Role::Button,
                    "Show sessions on all machines",
                )
                .aria_selected(self.filter.is_none())
                .min_h(px(44.))
                .px(px(8.))
                .gap(px(12.))
                .hover(|el| el.bg(rgb(HOVER)))
                .when(self.filter.is_none(), |el| el.bg(rgb(HOVER)))
                .child(icon("grid", 16., MUTED))
                .child(div().flex_1().child("All machines"))
                .when(self.filter.is_none(), |el| el.child(icon("check", 16., TX)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.filter = None;
                    this.dismiss(cx);
                    cx.emit(MachineEvent::All);
                })),
            );
            if !s.mobile {
                rows = rows.child(self.host_row("", s, cx));
            }
            for host in &hosts {
                rows = rows.child(self.host_row(host, s, cx));
            }
            for ip in s.connected_clients.difference(&hosts) {
                if s.local.as_ref() == Some(ip) {
                    continue;
                }
                let peer = self.peers.iter().find(|p| &p.ip == ip);
                let name = peer.map_or(ip, |p| &p.name);
                let device = if peer.is_some_and(Peer::phone) {
                    "phone"
                } else {
                    "monitor"
                };
                rows = rows.child(
                    row()
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .min_h(px(56.))
                        .px(px(8.))
                        .gap(px(12.))
                        .child(icon(device, 16., MUTED))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(div().truncate().child(name.clone()))
                                .child(note("Connected")),
                        ),
                );
            }
            view = view.child(rows);
        }
        if s.joined && !confirming {
            view = view
                .children(self.guests(s, cx))
                .children(self.shared(s, cx));
        }
        if !s.mobile && s.local.is_some() && !confirming {
            view = view.child(self.discovery(w, s, &hosts, cx));
        }
        let reconnecting = s.joined && (s.reconnecting || s.hosts.is_empty());
        let can_host = !s.mobile && s.hosting.is_none() && !s.hosted_elsewhere();
        let mut actions = col().mt(px(18.)).mb(px(8.)).gap(px(12.));
        if s.local.is_none() {
            actions = actions.child("Tailscale isn’t connected");
            if s.joined {
                actions =
                    actions.child(note("Kernel will reconnect when Tailscale is back online."));
            } else {
                actions = actions
                    .child(note(if s.mobile {
                        "Tailscale is a private network between your own devices. Install it on \
                         this phone and your computer, sign in to both with the same account, \
                         then come back here."
                    } else {
                        "Install and connect Tailscale on both machines, signed in to the same account."
                    }))
                    .child(button("Get Tailscale", TX, cx, |_, _, cx| {
                        if !demo::active() {
                            cx.open_url("https://tailscale.com/download")
                        }
                    }).child(icon("external", 12., MUTED)));
            }
            actions = actions.child(button("Check again", TX, cx, |_, _, cx| {
                call("", "mesh_status", json!({}), cx)
            }));
        } else {
            if reconnecting {
                actions = actions.child(note("Reconnecting to your machines…"));
            }
            if can_host {
                if confirming {
                    let warning = "Paired devices can run commands as you on this computer. Only pair devices you trust.";
                    actions = actions
                        .child(note(warning))
                        .child(
                            ui::button("host", "Start hosting and show QR code", ui::Kind::Primary)
                                .min_h(px(46.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start(Operation::Host, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            button("Cancel", MUTED, cx, |this, _, cx| this.back(cx)).min_h(px(46.)),
                        );
                } else {
                    actions = actions.child(
                        button("Host this computer", TX, cx, |this, _, _| {
                            this.navigate(Page::Host)
                        })
                        .min_h(px(46.)),
                    );
                }
            }
            if !s.joined && !confirming {
                actions = if s.mobile {
                    actions.children(
                        [
                            "Open Kernel on your computer.",
                            "Choose All machines, then Host this computer.",
                            "Scan the QR code it shows.",
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, step)| {
                            row()
                                .items_start()
                                .gap(px(12.))
                                .child(
                                    mono()
                                        .text_size(scaled(13.))
                                        .text_color(rgb(MUTED))
                                        .child(format!("{}", i + 1)),
                                )
                                .child(div().flex_1().min_w_0().child(step))
                        }),
                    )
                    .child(note(
                        "Kernel can’t alert you once your phone stops it, soon after you leave it. \
                         Open Kernel to see what needs you.",
                    ))
                } else {
                    actions.child(note("On the computer you want to connect to, open All machines → Host this computer to show its pairing code."))
                };
                #[cfg(target_os = "ios")]
                {
                    actions = actions
                        .child(
                            ui::button("scan", "Scan QR code", ui::Kind::Primary)
                                .min_h(px(46.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.scan(false, w, cx);
                                    cx.notify();
                                })),
                        )
                        .child(button("Choose a QR image", TX, cx, |this, w, cx| {
                            this.scan(true, w, cx)
                        }));
                }
                actions = self.paste(actions, "Paste invitation", cx);
            }
        }
        if s.local.is_none() || reconnecting || can_host || !s.joined {
            view = view.child(actions);
        }
        if s.joined && !confirming {
            view = view.child(
                row()
                    .mt(px(14.))
                    .pt(px(16.))
                    .border_t_1()
                    .border_color(rgb(EDGE))
                    .flex_wrap()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        ui::button("leave-mesh", disconnect(s), ui::Kind::Quiet)
                            .text_color(rgb(MUTED))
                            .hover(|el| el.text_color(rgb(RED)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.navigate(Page::Leave);
                                cx.notify();
                            })),
                    )
                    .when(s.local.is_some() && s.hosting.is_some(), |el| {
                        el.child(
                            ui::control("pair-qr", Role::Button, "Pair with QR code")
                                .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 36. }))
                                .border_1()
                                .border_color(rgb(EDGE))
                                .px(px(12.))
                                .gap(px(8.))
                                .hover(|el| el.bg(rgb(HOVER)))
                                .child(icon("qr", 16., TX))
                                .child("Pair with QR code")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.start(Operation::Show, cx)),
                                ),
                        )
                    }),
            );
        }
        if !confirming {
            view = view.children(s.paused.iter().map(|mesh| Self::paused_row(mesh, cx)));
        }
        view
    }

    fn paste(&self, view: Div, label: &'static str, cx: &Context<Self>) -> Div {
        let chevron = if self.paste_open {
            "chevron-down"
        } else {
            "chevron"
        };
        let view = view.child(
            ui::control("paste-invitation", Role::Button, label)
                .aria_expanded(self.paste_open)
                .min_h(px(44.))
                .justify_center()
                .gap(px(6.))
                .hover(|el| el.bg(rgb(HOVER)))
                .child(icon(chevron, 14., MUTED))
                .child(label)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.paste_open = !this.paste_open;
                    cx.notify();
                })),
        );
        if !self.paste_open {
            return view;
        }
        view.child(note("Invitation"))
            .child(field(&self.invitation))
            .child(
                button("Review invitation", TX, cx, |this, w, cx| {
                    let text = this.invitation.read(cx).value();
                    this.review(&text, w, cx);
                })
                .min_h(px(42.)),
            )
    }

    /// People who can see part of this mesh.
    fn guests(&self, s: &Status, cx: &Context<Self>) -> Option<Div> {
        // Only a machine that listens can take the answer to an invitation.
        let invites = s.hosting.is_some() && s.local.is_some();
        if !invites && s.guests.is_empty() {
            return None;
        }
        let mut view = col().mt(px(14.)).child(
            row()
                .min_h(px(44.))
                .justify_between()
                .child(settings::caption("Guests").text_color(rgb(MUTED)))
                .when(invites && !s.offering, |el| {
                    let mut guest = Guest::default();
                    let this = s.hosting.clone().unwrap_or_default();
                    guest.machines.insert(this, Access::Read);
                    el.child(
                        button("Invite a guest", TX, cx, move |this, _, _| {
                            this.navigate(Page::Guest(guest.clone()))
                        })
                        .border_0()
                        .px(px(8.)),
                    )
                }),
        );
        if s.offering {
            view = view.child(
                row()
                    .min_h(px(44.))
                    .px(px(8.))
                    .justify_between()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(note("An invitation is open"))
                    .child(
                        run("Withdraw", Operation::Withdraw, cx)
                            .border_0()
                            .px(px(8.)),
                    ),
            );
        }
        for guest in &s.guests {
            let page = guest.clone();
            let detail = if guest.viewing {
                format!("{} · Here now", guest.summary())
            } else {
                guest.summary()
            };
            view = view.child(
                ui::control(
                    SharedString::from(format!("guest:{}", guest.id)),
                    Role::Button,
                    format!("Change what {} can do", guest.login),
                )
                .aria_description(detail.clone())
                .min_h(px(55.))
                .px(px(8.))
                .gap(px(12.))
                .border_t_1()
                .border_color(rgb(LINE))
                .hover(|el| el.bg(rgb(HOVER)))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().truncate().child(guest.login.clone()))
                        .child(small(detail)),
                )
                .child(icon("chevron", 13., MUTED))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.navigate(Page::Guest(page.clone()));
                    cx.notify();
                })),
            );
        }
        Some(view)
    }

    /// Machines of other people.
    fn shared(&self, s: &Status, cx: &Context<Self>) -> Option<Div> {
        let mut view = col().mt(px(14.));
        let mut owners = BTreeMap::<&str, Vec<(&String, &Shared)>>::new();
        for (ip, shared) in &s.shared {
            owners.entry(&shared.link).or_default().push((ip, shared));
        }
        for machines in owners.values() {
            let link = machines[0].1.clone();
            let owner = link.owner.clone();
            view = view.child(
                row()
                    .min_h(px(44.))
                    .gap(px(8.))
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(scaled(12.))
                            .text_color(rgb(MUTED))
                            .child(format!("Shared by {owner}")),
                    )
                    .child(
                        button("Remove", MUTED, cx, move |this, _, _| {
                            this.navigate(Page::Unlink(link.clone()))
                        })
                        .label(format!("Remove what {owner} shares"))
                        .border_0()
                        .px(px(8.)),
                    ),
            );
            for (ip, shared) in machines {
                let name = self.label(ip);
                let detail = match shared.access {
                    Some(Access::Write) => "You can read and write",
                    Some(Access::Read) => "You can read",
                    None => "Offline",
                };
                let id = ip.to_string();
                let selected = self.filter.as_ref() == Some(*ip);
                view = view.child(
                    ui::control(
                        SharedString::from(format!("shared:{ip}")),
                        Role::Button,
                        format!("Show sessions on {name}"),
                    )
                    .aria_description(detail)
                    .aria_selected(selected)
                    .min_h(px(55.))
                    .px(px(8.))
                    .gap(px(12.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .when(selected, |el| el.bg(rgb(HOVER)))
                    .when(shared.access.is_none(), |el| el.text_color(rgb(MUTED)))
                    .hover(|el| el.bg(rgb(HOVER)))
                    .child(icon("monitor", 16., MUTED))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().child(name))
                            .child(small(detail)),
                    )
                    .when(selected, |el| el.child(icon("check", 16., TX)))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(id.clone(), cx))),
                );
            }
        }
        if s.local.is_some() {
            view = self.paste(view, "Open a guest invitation", cx);
        }
        (s.local.is_some() || !s.shared.is_empty()).then_some(view)
    }

    fn guest_page(&self, guest: &Guest, s: &Status, cx: &Context<Self>) -> Div {
        let new = guest.id.is_empty();
        let mut body = col()
            .gap(px(14.))
            .child(if new {
                "Choose what your guest can see.".to_owned()
            } else {
                guest.login.clone()
            })
            .child(settings::caption("Machines").text_color(rgb(MUTED)));
        let mut machines = s.own();
        machines.extend(guest.machines.keys().cloned());
        let mut seen = BTreeSet::new();
        machines.retain(|ip| seen.insert(ip.clone()));
        for ip in &machines {
            let name = if s.hosting.as_ref() == Some(ip) {
                "This computer".to_owned()
            } else {
                self.label(ip)
            };
            let now = guest.machines.get(ip).copied();
            let mut cells = ui::radio_group(
                SharedString::from(format!("access:{ip}")),
                format!("Access to {name}"),
            )
            .flex()
            .w_full()
            .border_1()
            .border_color(rgb(EDGE));
            for (label, access) in [
                ("No access", None),
                ("Read", Some(Access::Read)),
                ("Write", Some(Access::Write)),
            ] {
                let ip = ip.clone();
                cells = cells.child(ui::segment(label, label, now == access).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Page::Guest(guest) = &mut this.page {
                            match access {
                                Some(access) => guest.machines.insert(ip.clone(), access),
                                None => guest.machines.remove(&ip),
                            };
                        }
                        cx.notify();
                    }),
                ));
            }
            body = body.child(col().gap(px(6.)).child(name).child(cells));
        }
        if guest.machines.values().any(|a| *a == Access::Write) {
            body = body.child(note(
                "With Write they drive your sessions as you do. The agent acts as you, so it can \
                 reach anything on that machine, not only the projects below.",
            ));
        }
        body = body.child(settings::caption("Projects").text_color(rgb(MUTED)));
        let mut projects = self.projects.clone();
        for (id, name) in &guest.projects {
            projects
                .entry(id.clone())
                .or_insert_with(|| (name.clone(), BTreeSet::new()));
        }
        let mut projects: Vec<_> = projects.into_iter().collect();
        projects.sort_by_key(|(id, (name, _))| (name.to_lowercase(), id.clone()));
        if projects.is_empty() {
            body = body.child(note("There are no projects with sessions yet."));
        }
        let mut list = col().gap(px(2.));
        for (id, (name, hosts)) in &projects {
            // Two projects can have the same name.
            let twin = projects.iter().any(|(i, (n, _))| i != id && n == name);
            let on: Vec<_> = hosts
                .iter()
                .map(|host| {
                    if host.is_empty() {
                        "This computer".into()
                    } else {
                        self.label(host)
                    }
                })
                .collect();
            let label = if twin && !on.is_empty() {
                format!("{name} ({})", on.join(", "))
            } else {
                name.clone()
            };
            let checked = guest.projects.contains_key(id);
            let (key, name) = (id.clone(), name.clone());
            list = list.child(
                ui::checkbox(SharedString::from(format!("project:{id}")), label, checked).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Page::Guest(guest) = &mut this.page
                            && guest.projects.remove(&key).is_none()
                        {
                            guest.projects.insert(key.clone(), name.clone());
                        }
                        cx.notify();
                    }),
                ),
            );
        }
        body = body.child(list).child(note(
            "They see every session of these projects on the machines above.",
        ));
        let (label, op) = if new {
            ("Create invitation", Operation::Share)
        } else {
            ("Save", Operation::Update)
        };
        let blocked = !guest.complete();
        body = body.child(
            ui::button("save-guest", label, ui::Kind::Primary)
                .blocked(blocked.then_some("Choose at least one machine and one project"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start(op, cx);
                    cx.notify();
                })),
        );
        if !new {
            let guest = guest.clone();
            body = body.child(button("Stop sharing", RED, cx, move |this, _, _| {
                this.navigate(Page::Unshare(guest.clone()))
            }));
        }
        body
    }

    fn paused_row(mesh: &Paused, cx: &Context<Self>) -> impl IntoElement + use<> {
        let name = mesh.name().to_owned();
        let machines = match mesh.machines {
            1 => "1 machine".into(),
            n => format!("{n} machines"),
        };
        let page = mesh.clone();
        row()
            .id(SharedString::from(format!("mesh:{}", mesh.network)))
            .mt(px(14.))
            .pt(px(8.))
            .gap(px(8.))
            .border_t_1()
            .border_color(rgb(EDGE))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name.clone()))
                    .child(
                        note(format!("{machines} · Switch Tailscale to it to connect"))
                            .text_size(scaled(12.))
                            .line_height(scaled(18.)),
                    ),
            )
            .child(
                button("Forget", MUTED, cx, move |this, _, _| {
                    this.navigate(Page::Forget(page.clone()))
                })
                .label(format!("Forget the machines on {name}"))
                .border_0()
                .px(px(8.))
                .min_h(px(44.)),
            )
    }

    fn page(&self, w: &Window, s: &Status, cx: &Context<Self>) -> Div {
        let mut body = col().gap(px(14.));
        match &self.page {
            Page::List | Page::Host => self.list(w, s, cx),
            Page::Leave => body
                .child(format!("{}?", disconnect(s)))
                .when(s.hosting.is_some(), |el| {
                    el.child(note("Your other devices lose access to this computer."))
                })
                .child(note("It loses access to your other machines. Pair it again to reconnect."))
                .child(run("Disconnect", Operation::Leave, cx)),
            Page::Forget(mesh) => body
                .child(format!("Forget the machines on {}?", mesh.name()))
                .child(note(
                    "This device can’t connect to them until you pair it again.",
                ))
                .child(run("Forget", Operation::Forget, cx)),
            Page::Invite { issued, .. } if issued.elapsed() >= INVITATION => body
                .child(
                    row()
                        .gap(px(8.))
                        .child(icon("warning", 14., AMBER))
                        .child("This code expired"),
                )
                .child(note(
                    "Codes work for two minutes so nobody can use an old one. Show a new code, then scan it or copy the new invitation.",
                ))
                .child(
                    ui::button("new-code", "Show a new code", ui::Kind::Primary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.start(Operation::Show, cx);
                            cx.notify();
                        })),
                ),
            Page::Invite { qr, copied, issued, .. } => body
                .child(row().justify_center().child(qr_image(qr.clone())))
                .child(
                    row()
                        .justify_center()
                        .gap(px(6.))
                        .child(note("Expires in"))
                        .child(mono().child(remaining(issued.elapsed(), INVITATION))),
                )
                .child(note(
                    "Scan this code or paste the invitation on your other device. \
                    Keep this window open. The invitation works once.",
                ))
                .child(button(
                    if *copied {
                        "Invitation copied"
                    } else {
                        "Copy invitation"
                    },
                    TX,
                    cx,
                    |this, _, cx| {
                        if let Page::Invite { code, copied, .. } = &mut this.page {
                            cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                            *copied = true;
                        }
                    },
                ))
                .child(button("Show this computer’s sessions", TX, cx, |this, _, cx| {
                    this.select(String::new(), cx)
                })),
            Page::Pair { host, .. } => {
                let name = self.label(host);
                body.child(format!("Pair with {name}?"))
                    .when(name != *host, |el| el.child(note(host.clone())))
                    .child(run("Pair device", Operation::Join, cx))
            }
            Page::Guest(guest) => self.guest_page(guest, s, cx),
            Page::Offer { issued, .. } if issued.elapsed() >= GUEST_INVITATION => {
                body.child("This invitation expired. Go back to create a new one.")
            }
            Page::Offer { copied, issued, .. } => body
                .child("Send this invitation to your guest.")
                .child(note(
                    "They open it in Kernel, in Machines. It works once, on this tailnet. \
                     They then appear under Guests with their Tailscale login.",
                ))
                .child(
                    row()
                        .gap(px(6.))
                        .child(note("Expires in"))
                        .child(mono().child(remaining(issued.elapsed(), GUEST_INVITATION))),
                )
                .child(button(
                    if *copied {
                        "Invitation copied"
                    } else {
                        "Copy invitation"
                    },
                    TX,
                    cx,
                    |this, _, cx| {
                        if let Page::Offer { code, copied, .. } = &mut this.page {
                            cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                            *copied = true;
                        }
                    },
                ))
                .child(run("Withdraw invitation", Operation::Withdraw, cx)),
            Page::Unshare(guest) => body
                .child(format!("Stop sharing with {}?", guest.login))
                .child(note(
                    "They lose access to all of your machines at once. You can invite them again.",
                ))
                .child(run("Stop sharing", Operation::Unshare, cx)),
            Page::Accept(code) => {
                let host = invitation_host(code, GUEST).unwrap_or_default();
                let name = self.label(host);
                body.child(format!("Open the invitation from {name}?"))
                    .when(name != host, |el| el.child(note(host.to_owned())))
                    .child(note(
                        "You see the sessions they share. They see your Tailscale login, and \
                         nothing of your machines.",
                    ))
                    .child(run("Open invitation", Operation::Accept, cx))
            }
            Page::Unlink(shared) => body
                .child(format!("Remove what {} shares with you?", shared.owner))
                .child(note(
                    "Their sessions disappear from all of your devices. To see them again, you need a new invitation.",
                ))
                .child(run("Remove", Operation::Unlink, cx)),
            Page::Rename(host) => body
                .child(format!("Rename {}", self.label(host)))
                .child(note("This name appears on every paired device. Leave it blank to use the Tailscale name. Maximum 64 characters."))
                .child(field(&self.name))
                .child(run("Save name", Operation::Rename, cx)),
            Page::Connect {
                peer,
                ssh,
                checked,
                done,
            } => {
                body = body.child(peer.name.clone()).child(
                    mono()
                        .text_color(rgb(MUTED))
                        .child(format!("{} {}", peer.os, peer.ip)),
                );
                if *done {
                    return body.child("Paired successfully.");
                }
                let paired = s.remotes().contains(&peer.ip);
                let ssh = *ssh || paired;
                if !paired {
                    body = body.child(button(
                        if ssh {
                            "Use Kernel instead"
                        } else {
                            "Use SSH instead"
                        },
                        MUTED,
                        cx,
                        |this, _, _| {
                            if let Page::Connect { ssh, .. } = &mut this.page {
                                *ssh = !*ssh;
                            }
                            this.error = None;
                            this.message = None;
                        },
                    ));
                }
                if ssh {
                    body = body
                        .child(note(
                            "Use an existing SSH login that works without a password prompt.",
                        ))
                        .child(field(&self.user))
                        .child(run("Check connection", Operation::Check, cx));
                    if !checked {
                        return body;
                    }
                    body = body
                        .child(note(
                            "Copy this build to the other computer. \
                            The login service uses the update the next time it starts.",
                        ))
                        .child(run("Install or update Kernel", Operation::Install, cx));
                } else {
                    body = body.child(note(
                        "Approve in Kernel on the other computer within 90 seconds.",
                    ));
                }
                if !paired {
                    if s.hosting.is_none() {
                        body = body.child(note("This computer will start hosting."));
                    }
                    body = body.child(note(
                        "Every paired device can run commands and access files on both computers.",
                    ));
                    if ssh {
                        body = body
                            .child(note("The other computer starts hosting automatically at login."))
                            .child(run("Pair that computer", Operation::Connect, cx));
                    } else {
                        body = body.child(run("Send pairing request", Operation::Request, cx));
                    }
                }
                body
            }
        }
    }

    fn respond(&mut self, id: &str, allow: bool, cx: &mut Context<Self>) {
        // A timed-out request may still have a queued click when a newer
        // request arrives. Responses must never migrate to another requester.
        if self
            .requests
            .front()
            .is_some_and(|r| r.received.elapsed() < ARMING)
            || self.responding.is_some()
            || self.response_error.is_some()
            || self.requests.front().is_none_or(|r| r.id != id)
        {
            return;
        }
        self.responding = Some((id.into(), allow));
        call("", "mesh_respond", json!({"id":id,"allow":allow}), cx);
        cx.notify();
    }

    /// Whether something on screen shows the time left.
    pub(super) fn counting(&self) -> bool {
        !self.requests.is_empty() || matches!(self.page, Page::Invite { .. } | Page::Offer { .. })
    }

    /// A pairing request floats over the window. It must be noticed, but it
    /// never takes focus or replaces what the user is doing.
    /// Whether a computer waits for permission to connect.
    pub(super) fn asked(&self) -> bool {
        !self.requests.is_empty()
    }

    pub(super) fn approval(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let r = self.requests.front()?;
        let age = r.received.elapsed();
        let heading = format!("Allow {} to connect?", r.name);
        let mut view = notices::card("pair-request")
            .role(Role::Alert)
            .aria_label("Pairing request")
            .border_color(rgb(AMBER))
            .flex()
            .flex_col()
            .p(px(14.))
            .gap(px(8.))
            .child(
                row()
                    .gap(px(10.))
                    .child(icon("warning", 15., AMBER))
                    .child(
                        LiveRegion::new("pair-heading", heading)
                            .assertive()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(
                        mono()
                            .flex_none()
                            .text_color(rgb(AMBER))
                            .child(format!("{} left", remaining(age, APPROVAL))),
                    ),
            )
            .child(
                mono()
                    .text_color(rgb(MUTED))
                    .child(format!("Tailscale address {}", r.ip)),
            )
            .child(note(
                "Only allow a computer you started pairing from. This computer will start hosting, \
                and every device paired with that one can run commands as you and access your files.",
            ));
        if self.requests.len() > 1 {
            view = view.child(note(format!("{} more waiting", self.requests.len() - 1)));
        }
        if let Some((id, error)) = &self.response_error
            && id == &r.id
        {
            return Some(
                view.child(notices::Problem::new("pair-error", error))
                    .child(row().justify_end().child(
                        ui::button("close-request", "Close", ui::Kind::Secondary).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some((id, _)) = this.response_error.take() {
                                    this.requests.retain(|r| r.id != id);
                                }
                                cx.notify();
                            }),
                        ),
                    ))
                    .into_any_element(),
            );
        }
        if let Some((_, allow)) = &self.responding {
            return Some(
                view.child(note(if *allow {
                    "Allowing and starting to host…"
                } else {
                    "Declining…"
                }))
                .into_any_element(),
            );
        }
        // A click already on its way must not answer a request that just appeared.
        let armed = age >= ARMING;
        let mut actions = row().justify_end().flex_wrap().gap(px(8.));
        for (id, label, allow, kind) in [
            ("decline", "Decline", false, ui::Kind::Secondary),
            ("allow", "Allow and host", true, ui::Kind::Secondary),
        ] {
            let request = r.id.clone();
            actions =
                actions.child(ui::button(id, label, kind).disabled(!armed).on_click(
                    cx.listener(move |this, _, _, cx| this.respond(&request, allow, cx)),
                ));
        }
        Some(view.child(actions).into_any_element())
    }
}

impl Render for Machines {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.active {
            self.active = true;
            if self
                .status
                .as_ref()
                .is_some_and(|s| !s.mobile && s.local.is_some())
            {
                self.discover(cx);
            }
        }
        let setup = cfg!(mobile)
            && self
                .status
                .as_ref()
                .is_none_or(|s| s.hosts.is_empty() && s.known.is_empty());
        if setup && self.status.is_none() {
            let view = col().id("opening").gap(px(16.)).text_color(rgb(TX));
            return match self.status_error.clone() {
                None => view.child("Opening Kernel…"),
                Some(error) => view
                    .child("Kernel couldn’t start")
                    .child(notices::Problem::new("opening-error", &error))
                    .child(button("Try again", TX, cx, |this, _, cx| {
                        this.status_error = None;
                        call("", "mesh_status", json!({}), cx)
                    })),
            };
        }
        let mut header = row().min_h(px(32.)).gap(px(8.)).flex_none();
        let mut body = col().gap(px(12.)).flex_none();
        let title = if matches!(self.page, Page::Invite { .. }) {
            "Pair a device"
        } else if matches!(&self.page, Page::Offer { .. })
            || matches!(&self.page, Page::Guest(guest) if guest.id.is_empty())
        {
            "Invite a guest"
        } else if self.status.as_ref().is_some_and(|s| s.mobile && !s.joined) {
            "Connect a computer"
        } else {
            "Machines"
        };
        header = header.child(
            div()
                .flex_1()
                .text_size(scaled(21.))
                .line_height(scaled(32.))
                .font_weight(FontWeight::MEDIUM)
                .child(title),
        );
        if let Some(pending) = self.pending {
            body = body.child(
                LiveRegion::new("machines-progress", pending.progress()).text_color(rgb(MUTED)),
            );
        } else {
            if !matches!(self.page, Page::List | Page::Host) {
                let label = if matches!(&self.page, Page::Invite { issued, .. } if issued.elapsed() < INVITATION)
                {
                    "Hide code"
                } else {
                    "Back"
                };
                header = header.child(button(label, MUTED, cx, |this, _, cx| this.back(cx)));
            }
            if !setup {
                header = header.child(
                    ui::icon_button("close-machines", "x", "Close Machines").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.dismiss(cx);
                            cx.emit(MachineEvent::Close);
                        },
                    )),
                );
            }
            if let Some(s) = &self.status {
                if let Some(ip) = &s.local {
                    header = header.mb(px(4.));
                    body = body.child(
                        row()
                            .gap(px(8.))
                            .mb(px(4.))
                            .line_height(scaled(18.))
                            .text_size(scaled(12.))
                            .text_color(rgb(MUTED))
                            .child(div().size(px(6.)).bg(rgb(GREEN)))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(s.tailnet.clone().unwrap_or_else(|| "Tailscale".into())),
                            )
                            .child(mono().flex_none().ml(px(2.)).child(ip.clone())),
                    );
                }
                if let Some(warning) = &s.warning
                    && !(s.hosted_elsewhere() && warning.contains("Address already in use"))
                {
                    body = body.child(div().text_color(rgb(AMBER)).child(warning.clone()));
                }
            }
            for error in self.error.iter().chain(&self.status_error) {
                body = body.child(notices::Problem::new("machines-error", error));
            }
            if let Some(message) = &self.message {
                body = body.child(
                    row()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_none()
                                .pt(px(2.))
                                .child(icon("check", 14., GREEN)),
                        )
                        .child(
                            LiveRegion::new("machines-message", message.clone())
                                .flex_1()
                                .min_w_0(),
                        ),
                );
            }
            if let Some(status) = &self.status {
                body = body.child(self.page(w, status, cx));
            } else {
                body = body.child(note("Checking your machines…"));
            }
        }
        let scroll_id = if matches!(self.page, Page::List) {
            "machine-list"
        } else {
            "machine-detail"
        };
        div()
            .id(scroll_id)
            .min_h_0()
            .overflow_y_scroll()
            .bg(rgb(if setup { BG } else { PANEL }))
            .text_color(rgb(TX))
            .text_size(scaled(if cfg!(mobile) { 14. } else { 13. }))
            .line_height(scaled(if cfg!(mobile) { 21. } else { 19. }))
            .child(
                col()
                    .when_else(
                        setup,
                        |el| el.child(settings::caption("Kernel")),
                        |el| el.p(px(20.)),
                    )
                    .child(header)
                    .when(setup, |el| {
                        el.child(note(
                            "Coding agents run on your computer. This phone lets you start, \
                             follow and answer them from anywhere.",
                        ))
                        .gap(px(12.))
                    })
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        APPROVAL, BTreeSet, Duration, GUEST, PAIR, Request, Status, invitation_host, json,
        remaining,
    };

    #[test]
    fn countdowns_never_claim_zero_early_or_go_negative() {
        assert_eq!(remaining(Duration::ZERO, APPROVAL), "1:30");
        assert_eq!(remaining(Duration::from_millis(89_500), APPROVAL), "0:01");
        assert_eq!(remaining(Duration::from_secs(500), APPROVAL), "0:00");
        let r: Request =
            serde_json::from_value(json!({"id":"a","name":"Linux","ip":"100.64.1.2"})).unwrap();
        assert!(r.received.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn only_pairing_starts_hosting_and_ssh_install_requires_a_check() {
        use super::Operation::*;
        let ip = "100.64.1.1";
        assert!(Install.peer_command(ip, "user", false, false).is_err());
        assert!(Connect.peer_command(ip, "user", false, false).is_err());
        assert!(Check.peer_command(ip, "  ", false, false).is_err());
        for (op, action) in [(Check, "check"), (Install, "install"), (Connect, "connect")] {
            let (name, args) = op
                .peer_command(ip, " alice ", true, action == "connect")
                .unwrap();
            assert_eq!(name, "mesh_provision");
            assert_eq!(args, json!({"ip":ip,"user":"alice","action":action}));
        }
        for op in [Request, Connect] {
            assert_eq!(
                op.peer_command(ip, "user", true, false).unwrap(),
                ("mesh_join", json!({"code":null}))
            );
        }
        assert_eq!(
            Request.peer_command(ip, "", false, true).unwrap(),
            ("mesh_request", json!({"ip":ip}))
        );
    }

    #[test]
    fn review_requires_a_complete_tailnet_invitation() {
        let code = format!("kernel:pair:v2:100.64.1.2:{}", "fe".repeat(32));
        assert_eq!(invitation_host(&code, PAIR), Some("100.64.1.2"));
        assert_eq!(invitation_host(&code[..code.len() - 1], PAIR), None);
        assert_eq!(
            invitation_host(&code.replace("100.64", "100.128"), PAIR),
            None
        );
        assert_eq!(invitation_host(&code.replace("fe", "zz"), PAIR), None);
        assert_eq!(invitation_host(&code.replace("v2", "v1"), PAIR), None);
    }

    #[test]
    fn connected_phone_is_neither_available_nor_a_session_host() {
        let ip = "100.64.1.2";
        let mut s: Status = serde_json::from_value(json!({
            "hosting": "100.64.1.1", "connected_clients": [ip]
        }))
        .unwrap();
        let hosts = s.remotes();
        assert!(!hosts.contains(ip));
        assert!(!s.available(ip, &hosts));
        assert!(s.available("100.64.1.3", &hosts));
        s.connected_clients.clear();
        assert!(s.available(ip, &hosts));
    }

    #[test]
    fn machines_of_others_are_never_treated_as_ours() {
        let theirs = "100.64.2.1";
        let s: Status = serde_json::from_value(json!({
            "hosting": "100.64.1.1", "known": ["100.64.1.2"],
            "hosts": {theirs: [theirs]},
            "shared": {theirs: {"link":"l", "owner":"sam@example.com", "access":"read"}},
            "guests": [{"id":"g", "login":"kim@example.com", "machines":{"100.64.1.1":"write"},
                "projects":{"p":"api"}, "viewing":true}]
        }))
        .unwrap();
        assert!(!s.remotes().contains(theirs));
        assert_eq!(s.own(), ["100.64.1.1", "100.64.1.2"]);
        assert!(!s.available(theirs, &s.remotes()));
        assert_eq!(s.guests[0].summary(), "Can write · 1 project on 1 machine");
        let terms = json!({"machines":{"100.64.1.1":"write"}, "projects":{"p":"api"}});
        assert_eq!(s.guests[0].terms(), terms);
        let code = format!("kernel:guest:v1:{theirs}:{}", "fe".repeat(32));
        assert_eq!(invitation_host(&code, GUEST), Some(theirs));
        assert_eq!(invitation_host(&code, PAIR), None);
    }

    #[test]
    fn remotes_include_known_offline_and_routed_peers_without_the_embedded_host() {
        let s: Status = serde_json::from_value(json!({
            "hosting": "100.64.1.1",
            "known": ["100.64.1.1", "100.64.1.2", "100.64.1.3"],
            "hosts": {"100.64.1.2": ["100.64.1.2"], "100.64.1.4": ["100.64.1.2", "100.64.1.4"]}
        }))
        .unwrap();
        assert_eq!(
            s.remotes(),
            BTreeSet::from([
                "100.64.1.2".into(),
                "100.64.1.3".into(),
                "100.64.1.4".into()
            ])
        );
    }
}
