use super::*;
use serde::{Deserialize, Serialize};

mod native;
pub(super) use native::init;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Target {
    host: String,
    network: String,
    key: String,
}

impl Target {
    fn matches(&self, e: &Entry) -> bool {
        self.key == e.key && self.host == e.host && (e.host.is_empty() || self.network == e.network)
    }
}

// Opening this notification only needs to bring the window forward.
const PAIRING: &str = "pairing-request";

struct Toast {
    id: usize,
    target: Target,
    label: &'static str,
    title: String,
    text: String,
    expires: Option<Instant>,
    /// The request to resolve. These toasts stay until it is.
    request: Option<Value>,
    waiting: usize,
}

// Requests beyond this many are counted, and the sidebar lists them all.
const REQUESTS: usize = 2;
const OUTCOMES: usize = 2;
pub(super) const TOASTS: f32 = if cfg!(mobile) { 320. } else { 300. };

impl Toast {
    fn rank(&self) -> u8 {
        match self.label {
            _ if self.request.is_some() => 2,
            "Finished" => 0,
            _ => 1,
        }
    }

    /// Follow the session's first unresolved request. False when none is left.
    fn follow(&mut self, pending: &[Value]) -> bool {
        let Some(event) = pending.first() else {
            return false;
        };
        self.waiting = pending.len();
        if self.request.as_ref() != Some(&event["data"]["requestId"])
            && let Some((label, text)) = request_notice(event)
        {
            self.label = label;
            self.text = preview(&text);
            self.request = Some(event["data"]["requestId"].clone());
        }
        true
    }
}

/// Each session holds at most one request and one outcome. Requests are never
/// dropped to make room. The oldest, least important outcome goes first.
fn admit(toasts: &mut VecDeque<Toast>, toast: Toast) {
    let same = |t: &Toast| {
        t.request.is_some() == toast.request.is_some()
            && t.target.key == toast.target.key
            && t.target.host == toast.target.host
    };
    if let Some(i) = toasts.iter().position(same) {
        toasts[i] = toast;
        return;
    }
    toasts.push_back(toast);
    while toasts.iter().filter(|t| t.request.is_none()).count() > OUTCOMES {
        let (i, _) = toasts
            .iter()
            .enumerate()
            .filter(|(_, t)| t.request.is_none())
            .min_by_key(|(_, t)| t.rank())
            .unwrap();
        toasts.remove(i);
    }
}

/// How many requests to show, and which outcomes. The rest are counted or wait.
fn shown<T>(requests: usize, mut outcomes: Vec<T>, compact: bool) -> (usize, Vec<T>) {
    if compact {
        outcomes.truncate(usize::from(requests == 0));
    }
    (requests.min(if compact { 1 } else { REQUESTS }), outcomes)
}

#[derive(Default)]
pub(super) struct Attention {
    toasts: VecDeque<Toast>,
    next: usize,
    requested: bool,
    badge: Option<usize>,
    pending_open: Option<(Target, Instant)>,
    running: HashSet<String>,
}

fn preview(text: &str) -> String {
    let text = text.trim();
    if text.chars().nth(140).is_some() {
        format!("{}…", text.chars().take(139).collect::<String>().trim_end())
    } else {
        text.to_owned()
    }
}

fn request_notice(event: &Value) -> Option<(&'static str, String)> {
    let d = &event["data"];
    match event["kind"].as_str()? {
        "permission" if d["requestId"].is_string() => Some(("Approve", questions::target(d))),
        "elicitation" if d["requestId"].is_string() => Some((
            "Answer",
            d["message"].as_str().unwrap_or_default().to_owned(),
        )),
        _ => None,
    }
}

fn notice<'a>(
    event: &'a Value,
    s: &'a Session,
    was_running: bool,
) -> Option<(&'static str, &'a str)> {
    let d = &event["data"];
    let u = &d["update"];
    match event["kind"].as_str()? {
        "exit" => Some((
            "Stopped",
            d["message"].as_str().unwrap_or("The agent stopped."),
        )),
        "update"
            if was_running
                && !s.state.running
                && u["sessionUpdate"] == "state_update"
                && u["state"] == "idle"
                && u["stopReason"] != "cancelled"
                && (d["sessionId"].is_null() || d["sessionId"] == s.wire["sessionId"]) =>
        {
            if let Some(error) = s.state.error.as_deref() {
                Some(("Failed", error))
            } else {
                Some((
                    "Finished",
                    s.state
                        .turns
                        .last()
                        .and_then(|t| t.parts.last().map(String::as_str))
                        .unwrap_or_default(),
                ))
            }
        }
        _ => None,
    }
}

impl Kernel {
    pub(super) fn notification_setting(&mut self, _cx: &mut Context<Self>) {
        if self.catalog.settings.notifications && !demo::active() {
            self.attention.requested = true;
            native::request();
        }
    }

    pub(super) fn attend(
        &mut self,
        key: &str,
        event: &Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.sessions.get(key) else {
            return;
        };
        if s.connecting || self.benchmarking {
            return;
        }
        let Some(alias) = event["connectionId"].as_str() else {
            return;
        };
        if s.state.running && !self.attention.running.contains(alias) {
            self.attention.running.insert(alias.to_owned());
        }
        let stopped = !s.state.running && self.attention.running.remove(alias);
        let request = request_notice(event);
        let needs_you = request.is_some();
        let pending = s.state.pending.clone();
        let Some((label, text)) =
            request.or_else(|| notice(event, s, stopped).map(|(label, text)| (label, text.into())))
        else {
            return;
        };
        let Some(e) = self.catalog.get(key).filter(|e| !e.archived) else {
            return;
        };
        // Backend errors can be raw protocol text.
        let text = if matches!(label, "Stopped" | "Failed") {
            notices::explain(&text).text
        } else {
            text
        };
        // The connection bar explains a stopped session that is already open.
        let viewed = self.active() == Some(key);
        // A demo window always shows toasts and never posts to the system.
        let focused = demo::active() || w.is_window_active();
        let notify = !focused && self.catalog.settings.notifications;
        // A request keeps its toast even if it arrives in the background or in the
        // open session. The toast is hidden while its session is on screen.
        if !notify && !needs_you && (viewed || !focused) {
            return;
        }
        let title = if e.title.trim().is_empty() {
            e.harness["workspaceName"]
                .as_str()
                .or_else(|| e.harness["cwd"].as_str()?.rsplit(['/', '\\']).next())
                .unwrap_or("Workspace")
                .to_owned()
        } else {
            e.title.clone()
        };
        let target = Target {
            host: e.host.clone(),
            network: e.network.clone(),
            key: key.to_owned(),
        };
        let text = preview(&text);
        if notify {
            if !self.attention.requested {
                self.notification_setting(cx);
            }
            native::send(&format!("{label} · {title}"), &text, &target, cx);
            if !needs_you {
                return;
            }
        }
        let a = &mut self.attention;
        a.next += 1;
        let mut toast = Toast {
            id: a.next,
            target,
            label,
            title,
            text,
            expires: (!needs_you && !demo::active())
                .then(|| Instant::now() + Duration::from_secs(8)),
            request: needs_you.then(|| event["data"]["requestId"].clone()),
            waiting: 1,
        };
        if needs_you {
            // Name the request that opening the session will show first.
            toast.follow(&pending);
        }
        admit(&mut a.toasts, toast);
        cx.notify();
    }

    /// The request card is only visible inside Kernel and expires in 90 seconds.
    pub(super) fn announce_pairing(&self, name: &str, w: &Window, cx: &App) {
        if !w.is_window_active() && self.catalog.settings.notifications {
            let target = Target {
                host: String::new(),
                network: String::new(),
                key: PAIRING.into(),
            };
            native::send(
                "Pairing request",
                &format!("{name} wants to connect. Answer within 90 seconds."),
                &target,
                cx,
            );
        }
    }

    fn open_notice(&mut self, target: &Target, w: &mut Window, cx: &mut Context<Self>) {
        if target.key == PAIRING {
            return;
        }
        if self.catalog.visible().iter().any(|e| target.matches(e)) {
            self.show(Panel::None, w, cx);
            self.select(&target.key, w, cx);
        } else {
            self.warn(None, "That notification’s session is no longer available.");
        }
        cx.notify();
    }

    pub(super) fn attention_tick(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.benchmarking {
            return;
        }
        if let Some(target) = native::take() {
            cx.activate(true);
            w.activate_window();
            self.attention.pending_open = Some((target, Instant::now()));
        }
        // On cold launch the first mesh status establishes which network's
        // saved remote sessions are visible. Local sessions are ready at once.
        if let Some((target, since)) = self.attention.pending_open.take() {
            if !target.host.is_empty()
                && self.mesh.is_null()
                && since.elapsed() < Duration::from_secs(10)
            {
                self.attention.pending_open = Some((target, since));
            } else {
                self.open_notice(&target, w, cx);
            }
        }
        if !self.attention.requested
            && self.catalog.settings.notifications
            && self.sessions.values().any(Session::connected)
        {
            self.notification_setting(cx);
        }
        let a = &mut self.attention;
        // A recovered or locally submitted turn can already be running
        // before its first live update arrives.
        a.running.retain(|id| self.aliases.contains_key(id));
        for s in self.sessions.values() {
            if s.connected() && s.state.running && !a.running.contains(&s.alias) {
                a.running.insert(s.alias.clone());
            }
        }
        let now = Instant::now();
        let state = |a: &Attention| -> Vec<_> {
            a.toasts
                .iter()
                .map(|t| (t.request.clone(), t.waiting))
                .collect()
        };
        let before = state(a);
        a.toasts.retain_mut(|t| {
            let pending = self
                .sessions
                .get(&t.target.key)
                .map_or(&[][..], |s| s.state.pending.as_slice());
            (t.request.is_none() || t.follow(pending))
                && t.expires.is_none_or(|time| time > now)
                && self
                    .catalog
                    .get(&t.target.key)
                    .is_some_and(|e| !e.archived && t.target.matches(e))
        });
        if before != state(a) {
            cx.notify();
        }
        let count = self
            .catalog
            .visible()
            .iter()
            .filter(|e| {
                !e.archived
                    && self.sessions.get(&e.key).is_some_and(|s| {
                        !s.state.pending.is_empty() || (s.unread && !s.state.running)
                    })
            })
            .count();
        if a.badge != Some(count) {
            native::badge(count, w);
            a.badge = Some(count);
        }
    }

    /// `alerts` places these beside or below the notices. `compact` is for
    /// places where they would cover controls.
    pub(super) fn toasts(&self, compact: bool, cx: &mut Context<Self>) -> Option<Div> {
        // Where room is short a lasting alert would cover controls, and an open
        // sidebar already lists the request beside it.
        let listed = cfg!(desktop) && compact && self.sidebar;
        let toasts: Vec<_> = self
            .attention
            .toasts
            .iter()
            .filter(|t| t.request.is_none() || !listed && self.active() != Some(&t.target.key))
            .collect();
        if toasts.is_empty() {
            return None;
        }
        let (mut toasts, outcomes): (Vec<_>, Vec<_>) =
            toasts.into_iter().partition(|t| t.request.is_some());
        let (requests, outcomes) = shown(toasts.len(), outcomes, compact);
        let hidden = toasts.len() - requests;
        toasts.truncate(requests);
        toasts.extend(outcomes);
        let mut stack = col().w(px(TOASTS)).max_w(relative(0.92)).gap(px(8.));
        for t in toasts {
            let id = t.id;
            let target = t.target.clone();
            let label = if t.waiting > 1 && t.request.is_some() {
                format!("{} · {} waiting", t.label, t.waiting)
            } else {
                t.label.to_owned()
            };
            let color = match t.label {
                "Finished" => GREEN,
                "Stopped" | "Failed" => RED,
                _ => AMBER,
            };
            stack = stack.child(
                div()
                    .id(("toast", id))
                    .relative()
                    .occlude()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(if color == AMBER { AMBER } else { EDGE }))
                    .shadow_md()
                    .on_hover(cx.listener(move |app, hovered: &bool, _, _| {
                        if let Some(t) = app
                            .attention
                            .toasts
                            .iter_mut()
                            .find(|t| t.id == id && t.request.is_none())
                        {
                            t.expires =
                                (!*hovered).then(|| Instant::now() + Duration::from_secs(8));
                        }
                    }))
                    .child(
                        ui::control(
                            "open",
                            Role::Button,
                            format!("{label}: {}. Open session", t.title),
                        )
                        .flex_col()
                        .items_stretch()
                        .w_full()
                        .min_w_0()
                        .py(px(10.))
                        .pl(px(14.))
                        .pr(px(if cfg!(mobile) { 48. } else { 34. }))
                        .gap(px(2.))
                        .hover(|el| el.bg(rgb(HOVER)))
                        .child(mono().text_color(rgb(color)).child(label))
                        .child(div().truncate().text_color(rgb(TX)).child(t.title.clone()))
                        .when(!t.text.is_empty(), |el| {
                            el.child(
                                div()
                                    .line_clamp(2)
                                    .text_ellipsis()
                                    .text_size(scaled(12.5))
                                    .line_height(scaled(19.))
                                    .max_h(scaled(38.))
                                    .text_color(rgb(MUTED))
                                    .child(t.text.split_whitespace().collect::<Vec<_>>().join(" ")),
                            )
                        })
                        .on_click(cx.listener(move |app, _, w, cx| {
                            app.attention
                                .toasts
                                .retain(|t| t.id != id || t.request.is_some());
                            app.open_notice(&target, w, cx);
                        })),
                    )
                    .child(
                        control("x")
                            .label("Dismiss notification")
                            .absolute()
                            .top(px(4.))
                            .right(px(4.))
                            .occlude()
                            .on_click(cx.listener(move |app, _, _, cx| {
                                cx.stop_propagation();
                                app.attention.toasts.retain(|t| t.id != id);
                                cx.notify();
                            })),
                    ),
            );
        }
        if hidden > 0 {
            stack = stack.child(
                div()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(AMBER))
                    .px(px(14.))
                    .py(px(8.))
                    .text_size(scaled(12.5))
                    .child(if hidden == 1 {
                        "1 more session needs you".to_owned()
                    } else {
                        format!("{hidden} more sessions need you")
                    })
                    .when(cfg!(desktop), |s| {
                        let next = shortcuts::keys(&palette::Command::Waiting);
                        s.child(
                            mono()
                                .text_color(rgb(MUTED))
                                .child(format!("{next} opens the next")),
                        )
                    }),
            );
        }
        Some(stack)
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Session, Target, Toast, admit, notice, preview, request_notice, shown};
    use serde_json::{Value, json};
    use std::collections::VecDeque;

    fn toast(key: &str, label: &'static str, request: Option<&str>) -> Toast {
        Toast {
            id: 0,
            target: Target {
                host: String::new(),
                network: String::new(),
                key: key.into(),
            },
            label,
            title: key.into(),
            text: String::new(),
            expires: None,
            request: request.map(|id| json!(id)),
            waiting: 1,
        }
    }
    #[test]
    fn requests_never_make_room_for_outcomes() {
        let mut toasts = VecDeque::new();
        for key in ["a", "b", "c", "d", "e"] {
            admit(&mut toasts, toast(key, "Approve", Some(key)));
        }
        admit(&mut toasts, toast("f", "Failed", None));
        for key in ["g", "h", "i", "j", "k"] {
            admit(&mut toasts, toast(key, "Finished", None));
        }
        let keys: Vec<_> = toasts.iter().map(|t| t.target.key.as_str()).collect();
        assert_eq!(keys, ["a", "b", "c", "d", "e", "f", "k"]);
        // Another request from one session updates its toast.
        admit(&mut toasts, toast("a", "Answer", Some("a2")));
        assert_eq!(toasts.len(), 7);
        assert_eq!(toasts[0].label, "Answer");
    }
    #[test]
    fn request_toast_follows_the_queue_until_it_is_empty() {
        let event = |kind: &str, id: &str| json!({"kind":kind,"data":{"requestId":id,"title":"Edit","message":"Which?"}});
        let mut t = toast("a", "Approve", Some("1"));
        assert!(t.follow(&[event("permission", "1"), event("elicitation", "2")]));
        assert_eq!((t.label, t.waiting), ("Approve", 2));
        assert!(t.follow(&[event("elicitation", "2")]));
        assert_eq!(
            (t.label, t.text.as_str(), t.waiting),
            ("Answer", "Which?", 1)
        );
        let none: [Value; 0] = [];
        assert!(!t.follow(&none));
    }
    #[test]
    fn only_root_turn_transitions_finish() {
        let mut s = Session::default();
        s.wire = json!({"sessionId":"root"});
        let mut event = json!({"kind":"update","data":{"sessionId":"root","update":{"sessionUpdate":"state_update","state":"idle"}}});
        assert_eq!(notice(&event, &s, true), Some(("Finished", "")));
        assert_eq!(notice(&event, &s, false), None);
        let mut turn = crate::transcript::Turn::default();
        turn.parts = vec!["Working".into(), "Ready".into()];
        s.state.turns.push(turn);
        assert_eq!(notice(&event, &s, true), Some(("Finished", "Ready")));
        s.state.error = Some("failed".into());
        assert_eq!(notice(&event, &s, true), Some(("Failed", "failed")));
        event["data"]["sessionId"] = json!("child");
        assert_eq!(notice(&event, &s, true), None);
        event["data"]["sessionId"] = json!("root");
        event["data"]["update"]["stopReason"] = json!("cancelled");
        assert_eq!(notice(&event, &s, true), None);
    }
    #[test]
    fn permission_subject_and_unicode_preview() {
        let event = json!({"kind":"permission","data":{"title":"Shell","requestId":"1","subject":{"type":"command","command":"pwd"}}});
        assert_eq!(request_notice(&event), Some(("Approve", "pwd".into())));
        assert_eq!(preview(&"🍐".repeat(141)), format!("{}…", "🍐".repeat(139)));
    }
    #[test]
    fn durable_target_is_scoped_to_machine_and_network() {
        let mut e = Entry::default();
        e.key = "key".into();
        e.host = "host".into();
        e.network = "mesh".into();
        let t: Target =
            serde_json::from_value(json!({"key":"key","host":"host","network":"mesh"})).unwrap();
        assert!(t.matches(&e));
        e.network = "other".into();
        assert!(!t.matches(&e));
        e.network = "mesh".into();
        e.host = "other".into();
        assert!(!t.matches(&e));
    }

    #[test]
    fn alerts_below_notices_shrink_to_one_and_a_count() {
        assert_eq!(shown(5, vec!["a", "b"], false), (2, vec!["a", "b"]));
        assert_eq!(shown(5, vec!["a", "b"], true), (1, vec![]));
        assert_eq!(shown(0, vec!["a", "b"], true), (0, vec!["a"]));
    }
}
