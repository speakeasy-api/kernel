use super::*;
use serde::{Deserialize, Serialize};

use dock::Background;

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
    label: String,
    title: String,
    text: String,
    clock: notices::Clock,
    /// The request to resolve. These toasts stay until it is.
    request: Option<Value>,
    waiting: usize,
}

const OUTCOMES: usize = 2;

impl Toast {
    fn rank(&self) -> u8 {
        match &self.request {
            Some(_) => 2,
            None => trouble(&self.label).into(),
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
            self.label = label.into();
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

#[derive(Default)]
pub(super) struct Attention {
    toasts: VecDeque<Toast>,
    next: usize,
    requested: bool,
    badge: Option<usize>,
    pending_open: Option<(Target, Instant)>,
    /// Whether each session waited for an answer when that was last known.
    waited: HashMap<String, bool>,
    /// Sessions that were announced while part of their work went on, and since
    /// when nothing of it is left.
    unfinished: HashMap<String, Option<Instant>>,
    /// The request that the last notification of each session was about.
    notified: HashMap<String, Value>,
}

/// An agent often goes on as soon as its last helper is done.
const REST: Duration = Duration::from_secs(3);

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
    let text = match event["kind"].as_str()? {
        _ if !d["requestId"].is_string() => return None,
        "permission" => questions::target(d),
        "elicitation" => d["message"].as_str().unwrap_or_default().to_owned(),
        _ => return None,
    };
    Some((sidebar::request_state(event), text))
}

/// An outcome that leaves the user with something to do.
fn trouble(label: &str) -> bool {
    matches!(label, "Failed" | "Disconnected")
}

/// Whether the user wants to hear about it outside Kernel. A reply and a finished
/// session can wait, unlike what the sidebar lists under "Needs you".
fn wanted(settings: &settings::Settings, needs_you: bool) -> bool {
    settings.notifications && (settings.finished_alerts || needs_you)
}

fn outcome_notice(outcome: Outcome, state: &Transcript, rest: Background) -> (String, String) {
    let reason = state.error.as_deref().unwrap_or("The agent stopped.");
    let (label, text) = match outcome {
        // Backend errors can be raw protocol text.
        Outcome::Failed => ("Failed", notices::plain(&notices::explain(reason).text)),
        Outcome::Disconnected => (
            "Disconnected",
            notices::plain(&notices::explain(reason).text),
        ),
        Outcome::Finished => {
            let reply = state.turns.last().and_then(|t| t.parts.last());
            let reply = reply.cloned().unwrap_or_default();
            if rest.total() > 0 {
                return (format!("Replied · {}", rest.state()), reply);
            }
            ("Finished", reply)
        }
    };
    (label.into(), text)
}

impl Kernel {
    #[cfg(test)]
    pub(super) fn badge_count(&self) -> Option<usize> {
        self.attention.badge
    }

    #[cfg(test)]
    pub(super) fn has_alert(&self, key: &str) -> bool {
        let toasts = &self.attention.toasts;
        toasts
            .iter()
            .any(|t| t.target.key == key && t.request.is_some())
    }

    pub(super) fn notification_setting(&mut self, _cx: &mut Context<Self>) {
        if self.catalog.settings.notifications {
            self.attention.requested = true;
            native::request();
        }
    }

    /// Announce a request that the agent just made.
    pub(super) fn attend(
        &mut self,
        key: &str,
        event: &Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(notice) = request_notice(event) {
            let request = event["data"]["requestId"].clone();
            self.attention.waited.insert(key.into(), true);
            self.alert(key, (notice.0.into(), notice.1), Some(request), w, cx);
        }
    }

    pub(super) fn announce(
        &mut self,
        key: &str,
        outcome: Outcome,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.sessions.get(key) {
            let rest = self.background(key);
            let notice = outcome_notice(outcome, &s.state, rest);
            if outcome == Outcome::Finished && rest.total() > 0 {
                self.attention.unfinished.insert(key.into(), None);
            } else {
                self.attention.unfinished.remove(key);
            }
            self.alert(key, notice, None, w, cx);
        }
    }

    fn alert(
        &mut self,
        key: &str,
        (label, text): (String, String),
        request: Option<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.sessions.get(key);
        if session.is_some_and(|s| s.connecting) || self.benchmarking {
            return;
        }
        let needs_you = request.is_some();
        let pending = session.map_or_else(Vec::new, |s| s.state.pending.clone());
        let Some(e) = self.catalog.get(key).filter(|e| needs_you || !e.archived) else {
            return;
        };
        // The connection bar explains a stopped session that is already open.
        let viewed = self.active() == Some(key);
        // A demo window always shows toasts and never posts to the system.
        let focused = demo::active() || w.is_window_active();
        let notify = !focused && wanted(&self.catalog.settings, needs_you || trouble(&label));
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
            match &request {
                Some(id) => self.attention.notified.insert(key.into(), id.clone()),
                None => self.attention.notified.remove(key),
            };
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
            clock: notices::Clock::new(
                (!needs_you && !demo::active()).then_some(Duration::from_secs(8)),
            ),
            request,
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
            // Several can wait. Show the one that the notification was about.
            let asked = self.attention.notified.remove(&target.key);
            let pending = self.sessions.get(&target.key).map(|s| &s.state.pending);
            let place = asked.zip(pending).and_then(|(id, pending)| {
                pending.iter().position(|p| p["data"]["requestId"] == id)
            });
            if let Some(place) = place {
                self.show_request(&target.key, place, w, cx);
            }
            self.reaching = Some(target.key.clone());
            self.reach_request(w, cx);
        } else {
            self.warn(None, "That notification’s session is no longer available.");
        }
        cx.notify();
    }

    /// Requests also appear without an event: in sessions that another machine
    /// runs, and after coming back to one. What waited when this window first saw
    /// it is listed, but not announced.
    fn notice_requests(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let mut waited = std::mem::take(&mut self.attention.waited);
        let mut fresh = Vec::new();
        let entries = self.catalog.visible();
        for e in &entries {
            let Some(now) = self.blocked(e) else {
                continue;
            };
            if waited.insert(e.key.clone(), now) == Some(false) && now {
                fresh.push(e.key.clone());
            }
        }
        if waited.len() > entries.len() {
            waited.retain(|key, _| self.catalog.get(key).is_some());
        }
        self.attention.waited = waited;
        // One session can be reachable by two routes. Announce the listed one.
        let listed: Vec<_> = self.needs_you().iter().map(|e| e.key.clone()).collect();
        for key in fresh.into_iter().filter(|key| listed.contains(key)) {
            let pending = self.sessions.get(&key).map(|s| &s.state.pending);
            let first = pending.and_then(|p| p.first());
            let request = first.map_or(Value::Null, |event| event["data"]["requestId"].clone());
            let notice = first.and_then(request_notice).unwrap_or_else(|| {
                let host = self.catalog.get(&key).map_or("", |e| &e.host);
                let place = self.machine_label(host);
                ("Needs you", format!("Open it to answer. On {place}."))
            });
            self.alert(&key, (notice.0.into(), notice.1), Some(request), w, cx);
        }
    }

    #[cfg(test)]
    pub(super) fn alert_labels(&self) -> Vec<String> {
        let toasts = self.attention.toasts.iter();
        toasts.map(|t| t.label.clone()).collect()
    }
    /// As if nothing had happened in the session for a while.
    #[cfg(test)]
    pub(super) fn rested(&mut self, key: &str) {
        if let Some(since) = self.attention.unfinished.get_mut(key) {
            *since = Instant::now().checked_sub(REST);
        }
    }

    /// Say that a session has finished once the rest of its work is done too.
    /// A new turn announces its own end.
    fn notice_rest(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let mut unfinished = std::mem::take(&mut self.attention.unfinished);
        let mut finished = Vec::new();
        unfinished.retain(|key, since| {
            let session = self.sessions.get(key).filter(|s| s.connected());
            if session.is_none_or(|s| s.state.running) {
                return false;
            }
            if self.background(key).total() > 0 {
                *since = None;
                return true;
            }
            if since.get_or_insert_with(Instant::now).elapsed() < REST {
                return true;
            }
            finished.push(key.clone());
            false
        });
        self.attention.unfinished = unfinished;
        for key in finished {
            self.announce(&key, Outcome::Finished, w, cx);
        }
    }

    pub(super) fn attention_tick(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.benchmarking {
            return;
        }
        self.notice_requests(w, cx);
        self.notice_rest(w, cx);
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
        let count = self.needs_you().len();
        let screen = self.screen();
        let a = &mut self.attention;
        let now = Instant::now();
        let state = |toasts: &VecDeque<Toast>| -> Vec<_> {
            toasts
                .iter()
                .map(|t| (t.request.clone(), t.waiting))
                .collect()
        };
        let mut toasts = std::mem::take(&mut a.toasts);
        let before = state(&toasts);
        toasts.retain_mut(|t| {
            let pending = self
                .sessions
                .get(&t.target.key)
                .map_or(&[][..], |s| s.state.pending.as_slice());
            let Some(entry) = self
                .catalog
                .get(&t.target.key)
                .filter(|e| t.target.matches(e))
            else {
                return false;
            };
            // Another machine says that a session waits, but not for what.
            let unnamed = t.request == Some(Value::Null) && pending.is_empty();
            let current = match t.request {
                None => !entry.archived,
                Some(_) if unnamed => self.blocked(entry) != Some(false),
                Some(_) => t.follow(pending),
            };
            current && !t.clock.tick(now, notices::Timed::Toast(t.id), &screen)
        });
        let changed = before != state(&toasts);
        let a = &mut self.attention;
        a.toasts = toasts;
        if changed {
            cx.notify();
        }
        if a.badge != Some(count) {
            native::badge(count, w);
            a.badge = Some(count);
        }
    }

    /// Alerts about other sessions: requests, then what finished or failed.
    pub(super) fn toasts(
        &self,
        cx: &mut Context<Self>,
    ) -> (Vec<notices::Card>, Vec<notices::Card>) {
        // A sidebar beside the page already lists the requests.
        let listed = self.sidebar && !self.compact;
        let (mut requests, mut outcomes) = (Vec::new(), Vec::new());
        for t in &self.attention.toasts {
            if t.request.is_some() && (listed || self.active() == Some(&t.target.key)) {
                continue;
            }
            let id = t.id;
            let target = t.target.clone();
            let label = if t.waiting > 1 && t.request.is_some() {
                format!("{} · {} waiting", t.label, t.waiting)
            } else {
                t.label.clone()
            };
            let color = match (t.rank(), t.label.as_str()) {
                (2, _) => AMBER,
                (1, _) => RED,
                (_, "Finished") => GREEN,
                _ => MUTED,
            };
            let card = div()
                .id(("toast", id))
                .relative()
                .w_full()
                .max_w(px(560.))
                .occlude()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(if color == AMBER { AMBER } else { EDGE }))
                .shadow_md()
                .on_hover(cx.listener(move |app, hovered: &bool, _, _| {
                    if let Some(t) = app.attention.toasts.iter_mut().find(|t| t.id == id) {
                        t.clock.held = *hovered;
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
                                .line_clamp(1)
                                .text_ellipsis()
                                .text_size(scaled(12.5))
                                .line_height(scaled(19.))
                                .max_h(scaled(19.))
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
                )
                .into_any_element();
            let card = (Some(notices::Timed::Toast(id)), card);
            if t.request.is_some() {
                requests.push(card);
            } else {
                outcomes.push(card);
            }
        }
        (requests, outcomes)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Background, Entry, Outcome, Target, Toast, Transcript, admit, outcome_notice, preview,
        request_notice, trouble,
    };
    use serde_json::{Value, json};
    use std::collections::VecDeque;

    #[test]
    fn finished_sessions_can_be_quiet_while_the_rest_is_heard() {
        let settings = |notifications, finished_alerts| super::settings::Settings {
            notifications,
            finished_alerts,
            ..Default::default()
        };
        for (settings, finished, other) in [
            (settings(true, true), true, true),
            (settings(true, false), false, true),
            (settings(false, true), false, false),
        ] {
            for label in ["Finished", "Replied · 2 agents working"] {
                assert_eq!(
                    super::wanted(&settings, trouble(label)),
                    finished,
                    "{label}"
                );
            }
            for label in ["Failed", "Disconnected"] {
                assert_eq!(super::wanted(&settings, trouble(label)), other, "{label}");
            }
            // A request.
            assert_eq!(super::wanted(&settings, true), other);
        }
    }

    #[gpui_kit::test]
    fn a_notification_opens_the_request_that_it_was_about(cx: &mut gpui_kit::TestAppContext) {
        use crate::lifecycle::tests::{add, event, open};
        let (app, cx) = open(cx);
        // The review covers the conversation at this width.
        cx.simulate_resize(gpui_kit::size(gpui_kit::px(800.), gpui_kit::px(800.)));
        let a = app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            app.select(&a, w, cx);
            for id in ["1", "2"] {
                let data = json!({"requestId":id,"sessionId":"a","subject":{"command":"ls"},
                    "options":[{"kind":"allow_once","optionId":"o"}]});
                event(app, "a", "permission", data, w, cx);
            }
            app.open_environment(w, cx);
            app.attention.notified.insert(a.clone(), json!("2"));
            let target = Target {
                host: String::new(),
                network: String::new(),
                key: a.clone(),
            };
            app.open_notice(&target, w, cx);
            a
        });
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            assert!(!app.reviewing());
            let (key, shown) = app.question.as_ref().unwrap();
            assert_eq!((key, &shown["data"]["requestId"]), (&a, &json!("2")));
            assert!(app.questions.read(cx).focused(w, cx));
            // Opening it answers nothing.
            assert_eq!(app.sessions[&a].state.pending.len(), 2);
        });
    }

    fn toast(key: &str, label: &'static str, request: Option<&str>) -> Toast {
        Toast {
            id: 0,
            target: Target {
                host: String::new(),
                network: String::new(),
                key: key.into(),
            },
            label: label.into(),
            title: key.into(),
            text: String::new(),
            clock: Default::default(),
            request: request.map(|id| json!(id)),
            waiting: 1,
        }
    }
    #[test]
    fn requests_never_make_room_for_outcomes() {
        let mut toasts = VecDeque::new();
        for key in ["a", "b", "c", "d", "e"] {
            admit(&mut toasts, toast(key, "Needs approval", Some(key)));
        }
        admit(&mut toasts, toast("f", "Failed", None));
        for key in ["g", "h", "i", "j", "k"] {
            admit(&mut toasts, toast(key, "Finished", None));
        }
        let keys: Vec<_> = toasts.iter().map(|t| t.target.key.as_str()).collect();
        assert_eq!(keys, ["a", "b", "c", "d", "e", "f", "k"]);
        // Another request from one session updates its toast.
        admit(&mut toasts, toast("a", "Needs an answer", Some("a2")));
        assert_eq!(toasts.len(), 7);
        assert_eq!(toasts[0].label, "Needs an answer");
    }
    #[test]
    fn request_toast_follows_the_queue_until_it_is_empty() {
        let event = |kind: &str, id: &str| json!({"kind":kind,"data":{"requestId":id,"title":"Edit","message":"Which?"}});
        let mut t = toast("a", "Needs approval", Some("1"));
        assert!(t.follow(&[event("permission", "1"), event("elicitation", "2")]));
        assert_eq!((t.label.as_str(), t.waiting), ("Needs approval", 2));
        assert!(t.follow(&[event("elicitation", "2")]));
        assert_eq!(
            (t.label.as_str(), t.text.as_str(), t.waiting),
            ("Needs an answer", "Which?", 1)
        );
        let none: [Value; 0] = [];
        assert!(!t.follow(&none));
    }
    #[test]
    fn an_outcome_says_what_ended_it() {
        let mut state = Transcript::default();
        let none = Background::default();
        let notice = |outcome, state: &Transcript, rest| {
            let (label, text) = outcome_notice(outcome, state, rest);
            format!("{label}: {text}")
        };
        assert_eq!(notice(Outcome::Finished, &state, none), "Finished: ");
        let mut turn = crate::transcript::Turn::default();
        turn.parts = vec!["Working".into(), "Ready".into()];
        state.turns.push(turn);
        assert_eq!(notice(Outcome::Finished, &state, none), "Finished: Ready");
        let rest = Background {
            agents: 2,
            tasks: 0,
        };
        assert_eq!(
            notice(Outcome::Finished, &state, rest),
            "Replied · 2 agents working: Ready"
        );
        state.error = Some("failed".into());
        assert_eq!(notice(Outcome::Failed, &state, rest), "Failed: failed");
        assert_eq!(
            notice(Outcome::Disconnected, &state, none),
            "Disconnected: failed"
        );
    }
    #[test]
    fn permission_subject_and_unicode_preview() {
        let event = json!({"kind":"permission","data":{"title":"Shell","requestId":"1","subject":{"type":"command","command":"pwd"}}});
        assert_eq!(
            request_notice(&event),
            Some(("Needs approval", "pwd".into()))
        );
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
}
