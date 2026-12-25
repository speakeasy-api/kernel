use super::*;
use serde::{Deserialize, Serialize};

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

struct Toast {
    id: usize,
    target: Target,
    label: &'static str,
    title: String,
    text: String,
    expires: Option<Instant>,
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

fn notice<'a>(
    event: &'a Value,
    s: &'a Session,
    was_running: bool,
) -> Option<(&'static str, &'a str)> {
    let d = &event["data"];
    let u = &d["update"];
    match event["kind"].as_str()? {
        "permission" if d["requestId"].is_string() => {
            let command = &d["subject"];
            let text = command["command"]
                .as_str()
                .filter(|v| command["type"] == "command" && !v.is_empty())
                .or_else(|| d["title"].as_str().filter(|v| !v.is_empty()))
                .unwrap_or("Requested action");
            Some(("Needs approval", text))
        }
        "elicitation" if d["requestId"].is_string() => {
            Some(("Has a question", d["message"].as_str().unwrap_or_default()))
        }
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
        if self.catalog.settings.notifications {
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
        let Some((label, text)) = notice(event, s, stopped) else {
            return;
        };
        let Some(e) = self.catalog.get(key).filter(|e| !e.archived) else {
            return;
        };
        let viewed = self.active() == Some(key);
        if viewed && label == "Stopped" {
            self.error = Some(text.to_owned());
            cx.notify();
        }
        let focused = w.is_window_active();
        if (focused && viewed) || (!focused && !self.catalog.settings.notifications) {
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
        let text = preview(text);
        if !focused {
            if !self.attention.requested {
                self.notification_setting(cx);
            }
            native::send(&format!("{label} · {title}"), &text, &target);
            return;
        }
        let a = &mut self.attention;
        if a.toasts.len() == 4 {
            a.toasts.pop_front();
        }
        a.next += 1;
        a.toasts.push_back(Toast {
            id: a.next,
            target,
            label,
            title,
            text,
            expires: Some(Instant::now() + Duration::from_secs(8)),
        });
        cx.notify();
    }

    fn open_notice(&mut self, target: &Target, w: &mut Window, cx: &mut Context<Self>) {
        if self.catalog.visible().iter().any(|e| target.matches(e)) {
            self.show(Panel::None, w, cx);
            self.select(&target.key, w, cx);
        } else {
            self.error = Some("This notification’s thread is no longer available.".into());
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
        let n = a.toasts.len();
        a.toasts.retain(|t| {
            t.expires.is_none_or(|time| time > now)
                && self
                    .catalog
                    .get(&t.target.key)
                    .is_some_and(|e| !e.archived && t.target.matches(e))
        });
        if n != a.toasts.len() {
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
            native::badge(count);
            a.badge = Some(count);
        }
    }

    pub(super) fn toasts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.attention.toasts.is_empty() {
            return None;
        }
        let mut stack = col()
            .absolute()
            .when(cfg!(mobile), |el| el.top(px(60.)))
            .when(cfg!(desktop), |el| el.bottom(px(16.)))
            .right(px(16.))
            .w(px(if cfg!(mobile) { 320. } else { 300. }))
            .max_w(relative(0.92))
            .gap(px(8.));
        for t in &self.attention.toasts {
            let id = t.id;
            let target = t.target.clone();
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
                    .rounded(px(9.))
                    .border_1()
                    .border_color(rgb(if color == AMBER { AMBER } else { EDGE }))
                    .shadow_md()
                    .on_hover(cx.listener(move |app, hovered: &bool, _, _| {
                        if let Some(t) = app.attention.toasts.iter_mut().find(|t| t.id == id) {
                            t.expires =
                                (!*hovered).then(|| Instant::now() + Duration::from_secs(8));
                        }
                    }))
                    .child(
                        col()
                            .id("open")
                            .w_full()
                            .min_w_0()
                            .cursor_pointer()
                            .py(px(10.))
                            .pl(px(14.))
                            .pr(px(if cfg!(mobile) { 48. } else { 34. }))
                            .rounded(px(9.))
                            .gap(px(2.))
                            .hover(|el| el.bg(rgb(HOVER)))
                            .child(mono().text_color(rgb(color)).child(t.label))
                            .child(div().truncate().text_color(rgb(TX)).child(t.title.clone()))
                            .when(!t.text.is_empty(), |el| {
                                el.child(
                                    div()
                                        .line_clamp(2)
                                        .text_ellipsis()
                                        .text_size(px(12.5))
                                        .line_height(px(19.))
                                        .max_h(px(38.))
                                        .text_color(rgb(MUTED))
                                        .child(
                                            t.text.split_whitespace().collect::<Vec<_>>().join(" "),
                                        ),
                                )
                            })
                            .on_click(cx.listener(move |app, _, w, cx| {
                                app.attention.toasts.retain(|t| t.id != id);
                                app.open_notice(&target, w, cx);
                            })),
                    )
                    .child(
                        control("x")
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
        Some(stack.into_any_element())
    }
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
mod native {
    use super::Target;
    use std::ffi::{CStr, CString, c_char};
    unsafe extern "C" {
        fn kernel_notification_request();
        fn kernel_notification_send(
            title: *const c_char,
            body: *const c_char,
            target: *const c_char,
        );
        fn kernel_notification_take() -> *mut c_char;
        fn kernel_notification_badge(count: usize);
    }
    pub fn request() {
        unsafe { kernel_notification_request() }
    }
    pub fn badge(count: usize) {
        unsafe { kernel_notification_badge(count) }
    }
    pub fn send(title: &str, body: &str, target: &Target) {
        let title = CString::new(title.replace('\0', " ")).unwrap();
        let body = CString::new(body.replace('\0', " ")).unwrap();
        let target = CString::new(serde_json::to_vec(target).unwrap()).unwrap();
        // The bridge copies all strings before returning.
        unsafe { kernel_notification_send(title.as_ptr(), body.as_ptr(), target.as_ptr()) }
    }
    pub fn take() -> Option<Target> {
        // Ownership of a strdup buffer passes to this caller.
        unsafe {
            let p = kernel_notification_take();
            if p.is_null() {
                return None;
            }
            let target = serde_json::from_slice(CStr::from_ptr(p).to_bytes()).ok();
            libc::free(p.cast());
            target
        }
    }
}

#[cfg(not(any(target_os = "ios", target_os = "macos")))]
mod native {
    use super::Target;
    pub fn request() {}
    pub fn badge(_: usize) {}
    pub fn send(_: &str, _: &str, _: &Target) {}
    pub fn take() -> Option<Target> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Session, Target, notice, preview};
    use serde_json::json;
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
        assert_eq!(
            notice(&event, &Session::default(), false),
            Some(("Needs approval", "pwd"))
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
