use super::*;
use gpui_kit::component::input::{Textarea, TextareaState};

#[derive(Default)]
pub(super) struct Dock {
    live: HashMap<String, Live>,
    inspector: Option<Inspector>,
    roster_key: Option<String>,
}

#[derive(Default)]
struct Live {
    root: String,
    alias: String,
    backlog: Vec<Value>,
    agents: HashMap<String, Agent>,
    delivered: HashSet<String>,
    pending: Vec<Pending>,
    tools: HashMap<String, Instant>,
    selected_background: Option<String>,
    busy: HashSet<String>,
    problem: Option<String>,
    stopping: bool,
    paused: bool,
}

#[derive(Default)]
struct Agent {
    name: String,
    parent: String,
    status: String,
    task: String,
    generation: u64,
    grant: bool,
    info: Value,
    activity: String,
    transcript: Transcript,
}

impl Agent {
    fn working(&self) -> bool {
        matches!(self.status.as_str(), "working" | "starting")
    }
    fn generation(&mut self, value: &Value) -> bool {
        if let Some(g) = value.as_u64() {
            if g < self.generation {
                return false;
            }
            if g > self.generation {
                self.generation = g;
                self.grant = false;
                self.activity.clear();
            }
        }
        true
    }
    fn state(&mut self, state: &Value) {
        match state.as_str() {
            Some("running" | "requires_action") => self.status = "working".into(),
            Some("idle") => {
                self.status = "idle".into();
                self.grant = false;
            }
            _ => (),
        }
    }
    fn metadata(&self, now: i64) -> String {
        let mut parts = vec![if self.working() {
            self.status.clone()
        } else if self.info["outcome"] == "failed" {
            "✕ failed · resumable".to_string()
        } else {
            "idle · resumable".to_string()
        }];
        if let Some(name) = self.info["model"]
            .as_str()
            .or_else(|| self.info["harness"].as_str())
            .filter(|s| !s.is_empty())
        {
            parts.push(name.to_owned());
        }
        if self.generation > 0 {
            parts.push(format!("g{}", self.generation));
        }
        if let Some(start) = self.info["generation_started_at_unix_ms"].as_i64() {
            let end = self.info["generation_finished_at_unix_ms"]
                .as_i64()
                .unwrap_or(now);
            parts.push(timeline::elapsed_label(Duration::from_millis(
                end.saturating_sub(start).max(0) as u64,
            )));
        }
        parts.join(" · ")
    }
    fn usage(&self) -> String {
        let mut line = String::new();
        if let Some(size) = self.info["size"].as_u64().filter(|n| *n > 0) {
            let used = self.info["used"].as_u64().unwrap_or_default();
            line = format!("{} / {}", tokens(used), tokens(size));
        }
        if let Some(amount) = self.info["cost"]["amount"].as_f64() {
            let currency = self.info["cost"]["currency"].as_str().unwrap_or_default();
            let mut number = if amount < 1. {
                format!("{amount:.3}")
            } else {
                format!("{amount:.2}")
            };
            if amount < 1. && number.ends_with('0') {
                number.pop();
            }
            line.push_str(" · ");
            line.push_str(&match currency {
                "USD" => format!("${number}"),
                "EUR" => format!("€{number}"),
                "GBP" => format!("£{number}"),
                _ => format!("{number} {currency}"),
            });
        }
        line
    }
}

fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..10000 => format!("{:.1}k", n as f64 / 1000.),
        10000..1000000 => format!("{}k", (n + 500) / 1000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.),
    }
}

impl Live {
    fn agent(&mut self, id: &str) -> &mut Agent {
        self.agents.entry(id.into()).or_insert_with(|| {
            let mut agent = Agent {
                name: id.into(),
                status: "starting".into(),
                ..Default::default()
            };
            agent.transcript.connected(&json!({"sessionId":id}));
            agent
        })
    }
    fn runtime(&mut self, d: &Value) {
        let kind = d["event"].as_str().unwrap_or_default();
        if kind == "subagent_descendants_removed" {
            let Some(root) = d["ancestor_id"].as_str().filter(|s| !s.is_empty()) else {
                return;
            };
            let mut removed = HashSet::from([root.to_owned()]);
            loop {
                let n = removed.len();
                for (id, a) in &self.agents {
                    if removed.contains(&a.parent) {
                        removed.insert(id.clone());
                    }
                }
                if n == removed.len() {
                    break;
                }
            }
            removed.remove(root);
            self.agents.retain(|id, _| !removed.contains(id));
            return;
        }
        let Some(id) = d["id"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        if !matches!(
            kind,
            "subagent_state_changed"
                | "subagent_capabilities"
                | "subagent_usage"
                | "subagent_activity"
        ) {
            return;
        }
        if kind == "subagent_state_changed" && d["status"] == "removed" {
            self.agents.remove(id);
            return;
        }
        if kind == "subagent_activity" && !self.agents.contains_key(id) {
            return;
        }
        let a = self.agent(id);
        if !a.generation(&d["generation"]) {
            return;
        }
        match kind {
            "subagent_state_changed" => {
                for (k, v) in [
                    ("name", &mut a.name),
                    ("task", &mut a.task),
                    ("status", &mut a.status),
                    ("parent_id", &mut a.parent),
                ] {
                    if let Some(s) = d[k].as_str() {
                        *v = s.into();
                    } else if d.get(k) == Some(&Value::Null) {
                        v.clear();
                    }
                }
                if !a.working() {
                    a.grant = false;
                }
            }
            "subagent_capabilities" => a.grant = d["can_steer"] == true,
            "subagent_activity" => {
                let activity = &d["activity"];
                let field = match activity["kind"].as_str() {
                    Some("tool" | "title") => "title",
                    Some("plan") => "entry",
                    _ => return,
                };
                if let Some(value) = activity.get(field) {
                    a.activity = value.as_str().unwrap_or_default().into();
                }
            }
            _ => (),
        }
        for k in [
            "outcome",
            "parent_name",
            "generation_started_at_unix_ms",
            "generation_finished_at_unix_ms",
            "model",
            "harness",
            "cost",
            "used",
            "size",
        ] {
            if let Some(v) = d.get(k) {
                a.info[k] = v.clone();
            }
        }
    }
    fn event(&mut self, event: &Value) {
        self.route(event, Transcript::event);
    }

    fn replay(&mut self, events: &[Value]) {
        for event in events {
            self.route(event, |transcript, update| {
                transcript.replay(std::slice::from_ref(update))
            });
        }
    }

    fn route(&mut self, event: &Value, deliver: impl FnOnce(&mut Transcript, &Value)) {
        if self.root.is_empty() {
            self.backlog.push(event.clone());
            return;
        }
        if let Some(alias) = event["connectionId"].as_str()
            && alias != self.alias
        {
            return;
        }
        let d = &event["data"];
        let child = d["sessionId"].as_str().filter(|id| *id != self.root);
        match event["kind"].as_str() {
            Some("runtime") => self.runtime(d),
            Some("permission-auto") => {
                if let Some(id) = child {
                    deliver(&mut self.agent(id).transcript, event);
                }
            }
            Some("update") => {
                let u = &d["update"];
                let kind = u["sessionUpdate"].as_str().unwrap_or_default();
                if kind == "subagent_update" {
                    let Some(id) = u["sessionId"].as_str().filter(|s| !s.is_empty()) else {
                        return;
                    };
                    let steer = &u["_meta"]["kit/subagent/steer"];
                    let a = self.agent(id);
                    if !a.generation(&steer["generation"]) {
                        return;
                    }
                    if let Some(s) = u["title"].as_str() {
                        a.name = s.into();
                    }
                    if let Some(s) = u["description"].as_str() {
                        a.task = s.into();
                    }
                    a.state(&u["state"]["state"]);
                    if steer.is_object() {
                        a.grant = steer["canSteer"] == true;
                    }
                } else if let Some(session) = child {
                    let a = self.agent(session);
                    if kind == "state_update" {
                        a.state(&u["state"]);
                    }
                    if matches!(kind, "session_message" | "session_message_chunk") {
                        // Root transcripts ignore directed messages. Route through
                        // the child row path to retain the sender and chunk id.
                        let mut directed = event.clone();
                        let sender = u["senderSessionId"]
                            .as_str()
                            .filter(|id| *id != session)
                            .unwrap_or("parent");
                        directed["data"]["sessionId"] = json!(sender);
                        deliver(&mut a.transcript, &directed);
                    } else {
                        deliver(&mut a.transcript, event);
                    }
                } else if matches!(kind, "user_message" | "user_message_chunk")
                    && let Some(id) = u["messageId"].as_str()
                {
                    self.delivered.insert(id.into());
                    self.pending.retain(|p| p.id != id);
                } else if kind.starts_with("tool_call")
                    && let Some(id) = u["toolCallId"].as_str()
                {
                    if matches!(u["status"].as_str(), None | Some("pending" | "in_progress")) {
                        self.tools.entry(id.into()).or_insert_with(Instant::now);
                    } else {
                        self.tools.remove(id);
                        if self.selected_background.as_deref() == Some(id) {
                            self.selected_background = None;
                        }
                    }
                }
            }
            _ => (),
        }
    }
    fn tree(&self) -> Vec<(&str, &Agent, usize)> {
        let mut rows: Vec<_> = self.agents.iter().map(|(id, a)| (id.as_str(), a)).collect();
        rows.sort_by_key(|(id, a)| {
            (
                !a.working(),
                a.info["generation_started_at_unix_ms"]
                    .as_i64()
                    .unwrap_or_default(),
                *id,
            )
        });
        let mut stack: Vec<_> = rows
            .iter()
            .rev()
            .filter(|(_, a)| !self.agents.contains_key(&a.parent))
            .map(|&(id, a)| (id, a, 0))
            .collect();
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        while let Some((id, a, depth)) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            result.push((id, a, depth));
            stack.extend(
                rows.iter()
                    .rev()
                    .filter(|(_, child)| child.parent == id)
                    .map(|&(k, c)| (k, c, depth + 1)),
            );
        }
        result.extend(
            rows.into_iter()
                .filter(|(id, _)| !seen.contains(id))
                .map(|(id, a)| (id, a, 0)),
        );
        result
    }
}

fn kit(wire: &Value) -> bool {
    let executable = wire["harness"]["executable"]
        .as_str()
        .unwrap_or_default()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default();
    wire["info"]["name"] == "kit"
        && (executable.eq_ignore_ascii_case("kit") || executable.eq_ignore_ascii_case("kit.exe"))
}
pub(super) fn force(approvals: &Value, harness: &Value) -> Option<&'static str> {
    let key = json!([harness["executable"], harness["args"]]).to_string();
    let saved = approvals["harnesses"]
        .as_array()
        .is_some_and(|xs| xs.iter().any(|v| v == &key));
    let session = approvals["session"] == true;
    if approvals["global"] == true && (approvals["seen"] == true || saved || session) {
        Some("global")
    } else if saved {
        Some("harness")
    } else if session {
        Some("session")
    } else {
        None
    }
}
fn background(t: &transcript::Tool) -> bool {
    const MARKER: &str = "is now running in the background";
    t.metadata["rawInput"]["background"] == true
        || if !t.metadata["rawOutput"].is_null() {
            t.metadata["rawOutput"].to_string().contains(MARKER)
        } else {
            t.body.contains(MARKER)
        }
}
fn legacy_steer(caps: &Value) -> bool {
    let inject = &caps["inject"];
    inject["modes"]
        .as_array()
        .is_some_and(|xs| xs.iter().any(|x| x == "steer"))
        && inject["steerInStream"]
            .as_array()
            .is_some_and(|xs| xs.iter().any(|x| x == "finish"))
}
fn foreground(s: &Session) -> bool {
    s.state.turns.last().is_some_and(|turn| {
        turn.tools.iter().any(|t| {
            t.session_id == s.wire["sessionId"]
                && t.category == "tool_call"
                && matches!(t.status.as_str(), "" | "pending" | "in_progress")
                && !background(t)
        })
    })
}
fn running(s: &Session) -> impl DoubleEndedIterator<Item = &transcript::Tool> {
    s.state
        .turns
        .iter()
        .flat_map(|t| t.tools.iter())
        .filter(|t| {
            t.session_id == s.wire["sessionId"]
                && t.metadata["toolCallId"].is_string()
                && t.metadata["_meta"]["kit/parentToolCallId"]
                    .as_str()
                    .is_none_or(str::is_empty)
                && matches!(t.status.as_str(), "" | "pending" | "in_progress")
        })
}

#[derive(Clone)]
enum Target {
    Child(String),
    Local(usize, String, Vec<Value>),
    Remote(String),
}
struct Inspector {
    timeline: Entity<Timeline>,
    key: String,
    target: Target,
    input: Entity<TextareaState>,
}
struct Pending {
    id: String,
    text: String,
    blocks: Vec<Value>,
    native: bool,
    sending: bool,
    editable: bool,
    withdrawal: Option<Option<String>>,
}

fn replacement(blocks: &[Value], text: &str) -> Vec<Value> {
    let mut next = vec![json!({"type":"text","text":text})];
    next.extend(blocks.iter().filter(|b| b["type"] != "text").cloned());
    next
}
fn cancelled(result: &Response) -> bool {
    let Err(error) = result else { return false };
    error
        .split_once("Agent error:")
        .and_then(|(_, s)| serde_json::from_str::<Value>(s.trim()).ok())
        .is_some_and(|e| e["code"] == -32800)
}

impl Kernel {
    pub(super) fn dock_connected(&mut self, key: &str, wire: &Value) {
        let Some(s) = self.sessions.get(key) else {
            return;
        };
        let alias = s.alias.clone();
        let mut live = Live {
            root: wire["sessionId"].as_str().unwrap_or_default().into(),
            alias: alias.clone(),
            ..Default::default()
        };
        if let Some(events) = wire["meshReplay"].as_array() {
            live.replay(events);
        }
        if let Some(old) = self.dock.live.remove(key) {
            for event in old.backlog {
                live.event(&event);
            }
        }
        self.dock.live.retain(|k, _| self.sessions.contains_key(k));
        self.dock.live.insert(key.into(), live);
        let before = s.state.approvals.clone();
        self.call(
            wire["host"].as_str().unwrap_or_default(),
            "acp_approvals",
            json!({"connectionId":alias}),
            move |app, result, _, cx| {
                if let Ok(snapshot) = result
                    && let Some(key) = app.aliases.get(&alias)
                    && let Some(s) = app.sessions.get_mut(key)
                    && s.state.approvals == before
                {
                    s.state.approvals = snapshot;
                    cx.notify();
                }
            },
        );
    }
    pub(super) fn dock_event(&mut self, key: &str, event: &Value) {
        if event["kind"] == "exit" {
            self.dock.live.remove(key);
            return;
        }
        let live = self.dock.live.entry(key.into()).or_default();
        if !live.root.is_empty()
            && self
                .sessions
                .get(key)
                .is_some_and(|s| s.alias != live.alias)
        {
            *live = Live::default();
        }
        live.event(event);
    }
    pub(super) fn dock_sent(&mut self, key: &str, text: &str, result: &Response) {
        let Some(live) = self.dock.live.get_mut(key) else {
            return;
        };
        let Some(s) = self.sessions.get(key) else {
            return;
        };
        let caps = &s.wire["capabilities"]["session"];
        if caps["prompt"]["delivery"]["steer"].is_object()
            || !caps["inject"].is_object()
            || !s
                .state
                .turns
                .iter()
                .any(|t| t.steer && t.prompt == text && t.message_id.is_none())
        {
            return;
        }
        if let Ok(reply) = result
            && let Some(id) = reply["messageId"].as_str()
            && !live.delivered.contains(id)
        {
            live.pending.push(Pending {
                id: id.into(),
                text: text.into(),
                blocks: vec![],
                native: false,
                sending: false,
                editable: caps["inject"]["pending"]["replace"].is_object()
                    || caps["inject"]["pending"]["replace"] == true,
                withdrawal: None,
            });
        }
    }
    // Called before optimistic transcript insertion. Kit acknowledges tracked
    // steers only on insertion; the transcript is fed by the actual echo.
    pub(super) fn dock_submit(
        &mut self,
        key: &str,
        text: &str,
        blocks: &[Value],
        cx: &mut Context<Self>,
    ) -> bool {
        if self.preferences_blocked(key) {
            return false;
        }
        let Some(s) = self
            .sessions
            .get_mut(key)
            .filter(|s| s.connected() && s.state.running)
        else {
            return false;
        };
        let caps = &s.wire["capabilities"]["session"];
        let modern = caps["prompt"]["delivery"]["steer"].is_object();
        let tracked = modern && s.wire["info"]["name"] == "kit";
        let inject = &caps["inject"];
        let legacy = !modern && legacy_steer(caps);
        let replaceable = tracked
            || (legacy
                && inject["pending"]["replace"] == true
                && blocks.iter().all(|b| b["type"] == "text"));
        if (!modern && !legacy) || !s.queued.is_empty() || (!replaceable && foreground(s)) {
            s.queued.push_back((text.into(), blocks.to_vec()));
            self.dock_dequeue(key, cx);
            cx.notify();
            return true;
        }
        let Some(live) = self.dock.live.get_mut(key) else {
            return false;
        };
        let id = Uuid::new_v4().to_string();
        live.pending.push(Pending {
            id: id.clone(),
            text: text.into(),
            blocks: blocks.to_vec(),
            native: tracked,
            sending: !tracked,
            editable: replaceable,
            withdrawal: None,
        });
        let (method, params) = if legacy {
            (
                "session/inject",
                json!({"sessionId":live.root,"mode":"steer","content":blocks}),
            )
        } else if tracked {
            (
                "kernel/steer",
                json!({"sessionId":live.root,"steerId":id,"delivery":"steer","prompt":blocks}),
            )
        } else {
            (
                "session/prompt",
                json!({"sessionId":live.root,"delivery":"steer","prompt":blocks}),
            )
        };
        self.rpc(
            key,
            "acp_request",
            json!({"method":method,"params":params}),
            move |app, key, result, _, cx| {
                let Some(live) = app.dock.live.get_mut(&key) else {
                    return;
                };
                let Some(i) = live.pending.iter().position(|p| p.id == id) else {
                    return;
                };
                if legacy
                    && let Ok(reply) = &result
                    && let Some(server_id) = reply["messageId"].as_str()
                    && !live.delivered.contains(server_id)
                {
                    let p = &mut live.pending[i];
                    p.id = server_id.into();
                    p.sending = false;
                    p.blocks.clear();
                    cx.notify();
                    return;
                }
                let p = live.pending.remove(i);
                // A successful withdraw RPC only dispatched cancellation. Wait for
                // the original request to confirm it before sending a replacement.
                if p.withdrawal.is_some() && cancelled(&result) {
                    if let Some(Some(text)) = p.withdrawal {
                        app.send(&key, text.clone(), replacement(&p.blocks, &text), cx);
                    }
                } else if let Err(error) = result {
                    live.problem = Some(error);
                    // Restore failed input without an automatic retry (the
                    // transport may have lost a reply after delivery).
                    if let Some(s) = app.sessions.get_mut(&key) {
                        live.paused = true;
                        s.queued.push_back((p.text, p.blocks));
                    }
                } else if p.withdrawal.is_some() {
                    live.problem = Some("Message already delivered. No replacement sent.".into());
                }
                cx.notify();
            },
        );
        cx.notify();
        true
    }
    // Invoke once after a notification batch: sibling tools may start together.
    // A cancellation write and the root idle event can arrive in either order.
    pub(super) fn dock_dequeue(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(s) = self.sessions.get(key) else {
            return false;
        };
        if s.queued.is_empty() {
            if let Some(live) = self.dock.live.get_mut(key) {
                live.paused = false;
                if !s.state.running {
                    live.stopping = false;
                }
            }
            return false;
        }
        if self.panel == Panel::Dock
            && self
                .dock
                .inspector
                .as_ref()
                .is_some_and(|v| v.key == key && matches!(v.target, Target::Local(..)))
        {
            return true;
        }
        if !s.connected()
            || self.preferences_blocked(key)
            || self.dispatch.pending(key)
            || !s.state.pending.is_empty()
            || s.state.error.is_some()
        {
            return true;
        }
        let Some(live) = self.dock.live.get_mut(key) else {
            return false;
        };
        if live.paused || live.busy.contains("stop-turn") {
            return true;
        }
        if !s.state.running {
            live.stopping = false;
            return false;
        }
        if live.stopping || foreground(s) {
            return true;
        }
        let caps = &s.wire["capabilities"]["session"];
        if !caps["prompt"]["delivery"]["steer"].is_object() && !legacy_steer(caps) {
            live.busy.insert("stop-turn".into());
            self.rpc(
                key,
                "acp_cancel",
                json!({"sessionId":s.wire["sessionId"]}),
                |app, key, result, _, cx| {
                    if let Some(live) = app.dock.live.get_mut(&key) {
                        live.busy.remove("stop-turn");
                        match result {
                            Ok(_) => {
                                live.stopping = true;
                                app.dequeue(&key, cx);
                            }
                            Err(error) => {
                                live.problem = Some(error);
                                live.paused = true;
                            }
                        }
                        cx.notify();
                    }
                },
            );
            return true;
        }
        let queued = std::mem::take(&mut self.sessions.get_mut(key).unwrap().queued);
        let text = queued
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let blocks = queued.into_iter().flat_map(|(_, blocks)| blocks).collect();
        self.send(key, text, blocks, cx);
        true
    }
    pub(super) fn dock_closed(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.dock.inspector.take()
            && matches!(view.target, Target::Local(..))
        {
            self.dequeue(&view.key, cx);
        }
    }
    pub(super) fn dock_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(key) = self.active().map(str::to_owned) else {
            return false;
        };
        let Some(s) = self.sessions.get(&key) else {
            return false;
        };
        let k = &e.keystroke;
        if self.panel != Panel::None {
            return false;
        }
        match k.key.as_str() {
            "k" if k.modifiers.control && kit(&s.wire) => {
                let Some(id) = self
                    .dock
                    .live
                    .get(&key)
                    .and_then(|l| l.selected_background.clone())
                else {
                    return false;
                };
                if !running(s).any(|t| t.id == id && background(t)) {
                    return false;
                }
                self.tool_action(&key, &id, true, cx);
            }
            "g" if k.modifiers.control && !self.has_inspector(w) => {
                if !self.has_roster() {
                    return false;
                }
                self.dock.roster_key = Some(key);
                cx.notify();
            }
            "b" if k.modifiers.platform && kit(&s.wire) => {
                let Some(t) = running(s).rev().find(|t| {
                    (t.title == "compose" || t.metadata["name"] == "compose") && !background(t)
                }) else {
                    return false;
                };
                let id = t.id.clone();
                self.tool_action(&key, &id, false, cx);
            }
            "f2" => {
                if let Some(p) = self.dock.live.get(&key).and_then(|l| {
                    l.pending
                        .iter()
                        .find(|p| p.editable && !p.sending && p.withdrawal.is_none())
                }) {
                    self.inspect(Target::Remote(p.id.clone()), p.text.clone(), w, cx);
                } else if let Some((text, blocks)) = s.queued.front() {
                    self.inspect(
                        Target::Local(0, text.clone(), blocks.clone()),
                        text.clone(),
                        w,
                        cx,
                    );
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        true
    }
    pub(super) fn show_dock(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.has_inspector(w) {
            if self.panel != Panel::None {
                self.show(Panel::None, w, cx);
            }
            self.dock.roster_key =
                if self.has_roster() && self.dock.roster_key.as_deref() != self.active() {
                    self.active().map(str::to_owned)
                } else {
                    None
                };
            cx.notify();
        } else {
            self.dock.inspector = None;
            self.show(Panel::Dock, w, cx);
        }
    }
    fn inspect(&mut self, target: Target, text: String, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active().map(str::to_owned) else {
            return;
        };
        self.show(Panel::Dock, w, cx);
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(2, 6)
                .submit_on_enter(cfg!(desktop))
                .placeholder("Enter a message")
        });
        input.update(cx, |state, cx| {
            state.set_value(text, w, cx);
        });
        cx.subscribe_in(&input, w, |app, e, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. })
                && cfg!(desktop)
                && app.dock.inspector.as_ref().is_some_and(|v| v.input == *e)
            {
                app.dock_save(w, cx);
            }
        })
        .detach();
        let editable = match &target {
            Target::Child(id) => {
                self.dock
                    .live
                    .get(&key)
                    .and_then(|l| l.agents.get(id))
                    .is_some_and(|a| a.grant)
                    && self.session().is_some_and(|s| kit(&s.wire))
            }
            _ => true,
        };
        if editable && cfg!(desktop) {
            input.update(cx, |s, cx| s.focus(w, cx));
        }
        let timeline = cx.new(|_| {
            let mut timeline = Timeline::new();
            timeline.cwd = self.sessions[&key].wire["harness"]["cwd"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            timeline
        });
        cx.subscribe_in(&timeline, w, |app, _, event: &TimelineEvent, w, cx| {
            let Some(view) = app.dock.inspector.as_ref() else {
                return;
            };
            if matches!(event, TimelineEvent::Open(_)) {
                let key = view.key.clone();
                app.timeline_event(&key, event, w, cx);
                return;
            }
            if let Some(l) = app.dock.live.get_mut(&view.key) {
                l.problem = Some(match event {
                    TimelineEvent::Error(e) => e.clone(),
                    _ => "Return to the parent session to change the conversation.".into(),
                });
                cx.notify();
            }
        })
        .detach();
        self.dock.inspector = Some(Inspector {
            key,
            target,
            input,
            timeline,
        });
    }
    fn dock_save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self
            .dock
            .inspector
            .as_ref()
            .filter(|v| self.panel == Panel::Dock && self.active() == Some(&v.key))
        else {
            return;
        };
        let key = view.key.clone();
        let text = view.input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if let Target::Child(id) = &view.target {
            let Some(s) = self
                .sessions
                .get(&key)
                .filter(|s| s.connected() && kit(&s.wire))
            else {
                return;
            };
            let Some(live) = self.dock.live.get_mut(&key) else {
                return;
            };
            let Some(agent) = live.agents.get(id).filter(|a| a.grant) else {
                return;
            };
            let busy = format!("child:{id}");
            if !live.busy.insert(busy.clone()) {
                return;
            }
            live.problem = None;
            let params = json!({"session_id":s.wire["sessionId"],"id":id,"generation":agent.generation,"prompt":text});
            let input_id = view.input.entity_id();
            self.rpc(
                &key,
                "acp_request",
                json!({"method":"kit/subagent/steer","params":params}),
                move |app, key, result, w, cx| {
                    if let Some(live) = app.dock.live.get_mut(&key) {
                        live.busy.remove(&busy);
                        if let Err(error) = result {
                            live.problem = Some(error);
                        } else if let Some(v) = &app.dock.inspector
                            && v.input.entity_id() == input_id
                            && v.input.read(cx).value().trim() == text
                        {
                            v.input.update(cx, |s, cx| s.set_value("", w, cx));
                        }
                    }
                    cx.notify();
                },
            );
            cx.notify();
        } else {
            let target = view.target.clone();
            self.change_steer(&key, target, Some(text), cx);
            self.show(Panel::None, w, cx);
        }
    }
    fn change_steer(
        &mut self,
        key: &str,
        target: Target,
        new: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.sessions.get_mut(key) else {
            return;
        };
        if let Target::Local(index, original, blocks) = target {
            if let Some(item) = s.queued.get_mut(index)
                && item.0 == original
                && item.1 == blocks
            {
                if let Some(text) = new {
                    *item = (text.clone(), replacement(&blocks, &text));
                } else {
                    s.queued.remove(index);
                    if s.queued.is_empty()
                        && let Some(l) = self.dock.live.get_mut(key)
                    {
                        l.paused = false;
                    }
                }
            } else {
                self.error = Some("This message is no longer queued.".into());
            }
            cx.notify();
            return;
        }
        let Target::Remote(id) = target else { return };
        let Some(live) = self.dock.live.get_mut(key).filter(|_| s.connected()) else {
            return;
        };
        let Some(p) = live.pending.iter_mut().find(|p| p.id == id) else {
            return;
        };
        if p.withdrawal.is_some() || (new.is_some() && !p.editable) {
            return;
        }
        let native = p.native;
        p.withdrawal = Some(new.clone());
        let (method, params) = if native {
            (
                "kernel/withdraw_steer",
                json!({"sessionId":live.root,"steerId":id}),
            )
        } else if let Some(text) = &new {
            (
                "session/replace_inject",
                json!({"sessionId":live.root,"messageId":id,"content":[{"type":"text","text":text}]}),
            )
        } else {
            (
                "session/revoke_inject",
                json!({"sessionId":live.root,"messageId":id}),
            )
        };
        self.rpc(
            key,
            "acp_request",
            json!({"method":method,"params":params}),
            move |app, key, result, _, cx| {
                let Some(live) = app.dock.live.get_mut(&key) else {
                    return;
                };
                let Some(i) = live.pending.iter().position(|p| p.id == id) else {
                    return;
                };
                if let Err(error) = &result {
                    live.problem = Some(error.clone());
                    live.pending[i].withdrawal = None;
                }
                if !native {
                    if let Some(text) = new {
                        if result.is_ok() {
                            live.pending[i].text = text;
                            live.pending[i].withdrawal = None;
                        }
                    } else {
                        live.pending.remove(i);
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }
    pub(super) fn disable_force(&mut self, key: &str, scope: &str, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(key) else {
            return;
        };
        if force(&session.state.approvals, &session.wire["harness"]) == Some(scope) {
            self.dock_action(
                key,
                "acp_set_approval",
                json!({"scope": scope, "enabled": false}),
                "force".into(),
                cx,
            );
        }
    }

    fn dock_action(
        &mut self,
        key: &str,
        command: &str,
        args: Value,
        token: String,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.dock.live.get_mut(key) else {
            return;
        };
        if !self.sessions.get(key).is_some_and(Session::connected)
            || !live.busy.insert(token.clone())
        {
            return;
        }
        live.problem = None;
        self.rpc(key, command, args, move |app, key, result, _, cx| {
            if let Some(live) = app.dock.live.get_mut(&key) {
                live.busy.remove(&token);
                if let Err(error) = result {
                    live.problem = Some(error);
                }
            }
            cx.notify();
        });
        cx.notify();
    }
    fn tool_action(&mut self, key: &str, id: &str, stop: bool, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.get(key).filter(|s| kit(&s.wire)) else {
            return;
        };
        if !running(s).any(|t| t.id == id && background(t) == stop) {
            return;
        }
        let method = if stop {
            "kit/background/cancel"
        } else {
            "kit/compose/detach"
        };
        let params = json!({"session_id":s.wire["sessionId"],"call_id":id});
        self.dock_action(
            key,
            "acp_request",
            json!({"method":method,"params":params}),
            format!("tool:{id}"),
            cx,
        );
    }
    fn queue_row(
        &self,
        key: &str,
        index: usize,
        target: Target,
        text: &str,
        editable: bool,
        busy: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let mut r = row()
            .id(("queued", index))
            .gap(px(12.))
            .min_h(px(if cfg!(mobile) { 44. } else { 28. }))
            .text_color(rgb(MUTED))
            .flex_none()
            .child(mono().text_color(rgb(DIM)).child(if busy {
                "⇥ Sending"
            } else {
                "⇥ Queued"
            }))
            .child(summary(if text.is_empty() {
                "(attachments)"
            } else {
                text
            }));
        if !busy {
            if editable {
                let target = target.clone();
                let text = text.to_owned();
                r = r.child(action("Edit").on_click(cx.listener(move |app, _, w, cx| {
                    app.inspect(target.clone(), text.clone(), w, cx)
                })));
            }
            let key = key.to_owned();
            r =
                r.child(action("Remove").on_click(cx.listener(move |app, _, _, cx| {
                    app.change_steer(&key, target.clone(), None, cx)
                })));
        }
        r
    }
    fn has_roster(&self) -> bool {
        self.session().is_some_and(|session| {
            kit(&session.wire) || session.wire["capabilities"]["session"]["subagents"].is_object()
        }) || self
            .active()
            .and_then(|key| self.dock.live.get(key))
            .is_some_and(|l| !l.agents.is_empty())
    }
    pub(super) fn dock_view(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.dock.roster_key.as_deref() != self.active() {
            self.dock.roster_key = None;
        }
        let key = self.active()?;
        let s = self.session()?;
        let live = self.dock.live.get(key);
        let mut rows = Vec::<AnyElement>::new();
        if let Some(live) = live {
            if live.paused && !s.queued.is_empty() {
                let key = key.to_owned();
                rows.push(
                    action("Retry queued messages")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(l) = app.dock.live.get_mut(&key) {
                                l.paused = false;
                                l.problem = None;
                            }
                            app.dequeue(&key, cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            if let Some(error) = &live.problem {
                let key = key.to_string();
                rows.push(
                    row()
                        .child(summary(error).text_color(rgb(RED)))
                        .child(
                            action("Dismiss").on_click(cx.listener(move |app, _, _, cx| {
                                if let Some(l) = app.dock.live.get_mut(&key) {
                                    l.problem = None;
                                }
                                cx.notify();
                            })),
                        )
                        .into_any_element(),
                );
            }
            if !live.agents.is_empty() && !self.has_inspector(w) {
                let working = live.agents.values().filter(|a| a.working()).count();
                let idle = live.agents.len() - working;
                rows.push(
                    row()
                        .id("agents")
                        .w_full()
                        .min_h(px(if cfg!(mobile) || w.viewport_size().width < px(1024.) {
                            44.
                        } else {
                            28.
                        }))
                        .flex_none()
                        .gap(px(12.))
                        .cursor_pointer()
                        .text_color(rgb(MUTED))
                        .hover(|s| s.text_color(rgb(TX)))
                        .child(mono().flex_none().text_color(rgb(DIM)).child("agents"))
                        .child(div().min_w_0().truncate().child(format!(
                            "{} agent{} · {working} working · {idle} idle",
                            live.agents.len(),
                            if live.agents.len() == 1 { "" } else { "s" }
                        )))
                        .on_click(cx.listener(|app, _, w, cx| app.show_dock(w, cx)))
                        .into_any_element(),
                );
            }
            if !live.tools.is_empty() {
                for (i, t) in running(s).filter(|t| background(t)).enumerate() {
                    let id = t.id.clone();
                    let key = key.to_owned();
                    let selected = live.selected_background.as_ref() == Some(&id);
                    let elapsed = live
                        .tools
                        .get(&id)
                        .map(Instant::elapsed)
                        .unwrap_or_default();
                    rows.push(
                        row()
                            .id(("background", i))
                            .gap(px(12.))
                            .flex_none()
                            .min_h(px(if cfg!(mobile) || w.viewport_size().width < px(1024.) {
                                44.
                            } else {
                                28.
                            }))
                            .text_color(rgb(MUTED))
                            .cursor_pointer()
                            .child(
                                mono()
                                    .flex_none()
                                    .text_color(rgb(if selected { TX } else { DIM }))
                                    .child("◔ background"),
                            )
                            .child(summary(&t.title))
                            .child(
                                mono()
                                    .text_color(rgb(DIM))
                                    .child(timeline::elapsed_label(elapsed)),
                            )
                            .child(
                                action(if selected { "Stop ^K" } else { "Stop" })
                                    .px_0()
                                    .on_click(cx.listener({
                                        let id = id.clone();
                                        let key = key.clone();
                                        move |app, _, _, cx| {
                                            cx.stop_propagation();
                                            app.tool_action(&key, &id, true, cx);
                                        }
                                    })),
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if let Some(live) = app.dock.live.get_mut(&key) {
                                    live.selected_background = (!selected).then(|| id.clone());
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
            }
            for (i, p) in live.pending.iter().enumerate() {
                rows.push(
                    self.queue_row(
                        key,
                        i,
                        Target::Remote(p.id.clone()),
                        &p.text,
                        p.editable,
                        p.sending || p.withdrawal.is_some(),
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }
        for (i, (text, blocks)) in s.queued.iter().enumerate() {
            rows.push(
                self.queue_row(
                    key,
                    i + live.map_or(0, |l| l.pending.len()),
                    Target::Local(i, text.clone(), blocks.clone()),
                    text,
                    true,
                    false,
                    cx,
                )
                .into_any_element(),
            );
        }
        let roster = self.dock.roster_key.is_some() && !self.has_inspector(w) && self.has_roster();
        if rows.is_empty() && !roster {
            return None;
        }
        Some(
            col()
                .w_full()
                .flex_none()
                .items_center()
                .px(editor::composer_edge(w))
                .when(!rows.is_empty(), |el| {
                    el.child(
                        col()
                            .id("agent-dock")
                            .w_full()
                            .max_w(px(780.))
                            .overflow_y_scroll()
                            .max_h(px(124.))
                            .flex_none()
                            .px(px(14.))
                            .py(px(4.))
                            .font_family(SANS)
                            .text_size(px(12.5))
                            .line_height(px(17.5))
                            .border_t_1()
                            .border_l_1()
                            .border_r_1()
                            .border_color(rgb(EDGE))
                            .children(rows),
                    )
                })
                .when(roster, |el| {
                    el.child(
                        self.roster_view(live, cx)
                            .border_1()
                            .border_color(rgb(EDGE))
                            .flex_none()
                            .max_w(px(780.))
                            .max_h(w.viewport_size().height * 0.30)
                            .mb(px(8.)),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn dock_child_active(&self) -> bool {
        self.panel == Panel::Dock
            && self.dock.inspector.as_ref().is_some_and(|v| {
                matches!(v.target, Target::Child(_)) && self.active() == Some(&v.key)
            })
    }

    fn roster_view(&self, live: Option<&Live>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = live.map(Live::tree).unwrap_or_default();
        let working = rows.iter().filter(|(_, a, _)| a.working()).count();
        let idle = rows.len() - working;
        let mut list = col()
            .id("roster")
            .w_full()
            .overflow_y_scroll()
            .py(px(18.))
            .child(
                row()
                    .justify_between()
                    .flex_none()
                    .px(px(28.))
                    .pb(px(12.))
                    .child(settings::caption("Agents"))
                    .child(settings::caption(&format!(
                        "{working} working · {idle} idle"
                    ))),
            );
        if rows.is_empty() {
            return list.child(
                div()
                    .px(px(28.))
                    .text_color(rgb(MUTED))
                    .child("Subagents appear here while they run."),
            );
        }
        let now = chrono::Utc::now().timestamp_millis();
        for (id, agent, depth) in rows {
            let mut name = agent.name.clone();
            if let Some(parent) = agent.info["parent_name"].as_str().filter(|s| !s.is_empty())
                && !live.is_some_and(|l| l.agents.contains_key(&agent.parent))
            {
                name.push_str(" · via ");
                name.push_str(parent);
            }
            let harness = agent.info["harness"].as_str().unwrap_or_default();
            let mark = if agent.working() && !self.reduced_motion {
                pulse(harness, 14.).into_any_element()
            } else {
                let color = if agent.working() {
                    TX
                } else if agent.info["outcome"] == "failed" {
                    RED
                } else {
                    DIM
                };
                harness_icon(harness, 14., color).into_any_element()
            };
            let mut details = col().min_w_0().flex_1().gap(px(2.)).child(
                div()
                    .truncate()
                    .text_color(rgb(TX))
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .child(name),
            );
            for (text, color) in [
                (agent.metadata(now), DIM),
                (agent.activity.clone(), MUTED),
                (agent.usage(), DIM),
            ] {
                if !text.is_empty() {
                    details = details.child(
                        mono()
                            .truncate()
                            .line_height(px(16.5))
                            .text_color(rgb(color))
                            .child(text),
                    );
                }
            }
            let target = id.to_owned();
            list = list.child(
                div()
                    .id(SharedString::from(format!("agent:{id}")))
                    .flex()
                    .flex_none()
                    .w_full()
                    .gap(px(10.))
                    .py(px(8.))
                    .pl(px(28. + 14. * depth as f32))
                    .pr(px(20.))
                    .cursor_pointer()
                    .hover(|el| el.bg(rgb(HOVER)))
                    .child(div().mt(px(2.)).flex_none().child(mark))
                    .child(details)
                    .on_click(cx.listener(move |app, _, w, cx| {
                        app.inspect(Target::Child(target.clone()), String::new(), w, cx)
                    })),
            );
        }
        list
    }

    pub(super) fn dock_panel(&self, _w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some((key, s)) = self.active().zip(self.session()) else {
            return div()
                .p(px(16.))
                .child("No active session")
                .into_any_element();
        };
        let live = self.dock.live.get(key);
        let mut panel = col()
            .flex_1()
            .min_h_0()
            .text_size(px(13.))
            .p(px(12.))
            .gap(px(8.));
        let Some(v) = self.dock.inspector.as_ref().filter(|v| v.key == key) else {
            return panel
                .child(self.roster_view(live, cx).flex_1().min_h_0())
                .into_any_element();
        };
        let mut label = "Save";
        let editable;
        if let Some(error) = live.and_then(|l| l.problem.as_ref()) {
            panel = panel.child(div().text_color(rgb(RED)).child(error.clone()));
        }
        match &v.target {
            Target::Child(id) => {
                let back = action("Back to main")
                    .on_click(cx.listener(|app, _, w, cx| app.show(Panel::None, w, cx)));
                let Some(a) = live.and_then(|l| l.agents.get(id)) else {
                    return panel
                        .child(back)
                        .child("Agent no longer available.")
                        .into_any_element();
                };
                let mut description = vec![id.clone()];
                if a.generation > 0 {
                    description.push(format!("g{}", a.generation));
                }
                if !a.task.is_empty() {
                    description.push(a.task.clone());
                }
                panel = panel.child(
                    row()
                        .gap(px(8.))
                        .flex_none()
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().child(a.name.clone()))
                                .child(
                                    mono()
                                        .truncate()
                                        .text_color(rgb(MUTED))
                                        .child(description.join(" · ")),
                                ),
                        )
                        .child(back),
                );
                if a.transcript.turns.is_empty() {
                    panel = panel.child(
                        div()
                            .flex_1()
                            .text_color(rgb(MUTED))
                            .child("No messages yet."),
                    );
                } else {
                    v.timeline.update(cx, |t, cx| t.sync(&a.transcript, cx));
                    panel = panel.child(v.timeline.clone());
                }
                editable = a.grant && kit(&s.wire) && s.connected();
                label = if live.is_some_and(|l| l.busy.contains(&format!("child:{id}"))) {
                    "Sending…"
                } else {
                    "Steer"
                };
                if !editable {
                    panel = panel.child(div().text_color(rgb(MUTED)).child(if a.status=="working" {
                        "This agent does not accept steering. It is read-only here."
                    } else {
                        "This agent is idle and read-only. Return to main and ask the parent to continue it."
                    }));
                }
            }
            Target::Local(i, text, blocks) => {
                editable = s
                    .queued
                    .get(*i)
                    .is_some_and(|item| item.0 == *text && item.1 == *blocks);
            }
            Target::Remote(id) => {
                editable = live.is_some_and(|l| {
                    l.pending
                        .iter()
                        .any(|p| p.id == *id && p.editable && p.withdrawal.is_none())
                });
            }
        }
        if matches!(v.target, Target::Local(..) | Target::Remote(_)) {
            panel = panel.child(if editable {
                "Edit queued message"
            } else {
                "Message is no longer queued."
            });
        }
        if editable {
            panel = panel.child(
                row()
                    .gap(px(8.))
                    .flex_none()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Textarea::new(&v.input).text_size(px(14.))),
                    )
                    .child(
                        action(label)
                            .text_color(rgb(GREEN))
                            .on_click(cx.listener(|app, _, w, cx| app.dock_save(w, cx))),
                    ),
            );
        }
        panel.into_any_element()
    }
}
fn action(label: &'static str) -> Stateful<Div> {
    row()
        .id(label)
        .cursor_pointer()
        .h(px(if cfg!(mobile) { 42. } else { 30. }))
        .px(px(6.))
        .hover(|s| s.bg(rgb(EDGE)))
        .child(label)
}
fn summary(text: &str) -> Div {
    div().flex_1().min_w_0().truncate().child(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{Live, Value, cancelled, force, json, replacement};
    fn live() -> Live {
        Live {
            root: "main".into(),
            ..Default::default()
        }
    }
    #[test]
    fn child_replay_does_not_restart_retry_countdowns() {
        let mut live = live();
        let event = json!({"kind":"update","data":{"sessionId":"agent","update":{
            "sessionUpdate":"notice", "_meta":{"kit/providerRetry":{
                "status":"scheduled", "route":"gemini", "attempts":1, "next_delay_ms":1800
            }}
        }}});
        live.replay(std::slice::from_ref(&event));
        assert!(
            live.agents["agent"].transcript.turns[0].tools[0]
                .retry_deadline
                .is_none()
        );
        live.event(&event);
        assert!(
            live.agents["agent"].transcript.turns[0]
                .tools
                .last()
                .unwrap()
                .retry_deadline
                .is_some()
        );
    }

    #[test]
    fn roster_metadata_tracks_state_duration_and_usage_without_task_text() {
        let mut l = live();
        l.runtime(&json!({"event":"subagent_state_changed","id":"a","name":"Review","harness":"kit","model":"model-a","task":"Details","generation":3,"status":"working","generation_started_at_unix_ms":1000}));
        assert_eq!(
            l.agents["a"].metadata(62500),
            "working · model-a · g3 · 1m02s"
        );
        l.runtime(&json!({"event":"subagent_usage","id":"a","size":100000,"used":1500,"cost":{"amount":0.401,"currency":"USD"}}));
        assert_eq!(l.agents["a"].usage(), "1.5k / 100k · $0.401");
        l.runtime(&json!({"event":"subagent_state_changed","id":"a","status":"idle","generation":3,"model":null,"harness":"kit","outcome":"failed","generation_finished_at_unix_ms":5000,"generation_started_at_unix_ms":1000}));
        assert_eq!(
            l.agents["a"].metadata(80000),
            "✕ failed · resumable · kit · g3 · 4s"
        );
    }
    #[test]
    fn activity_does_not_create_unknown_agents_or_erase_known_activity_with_unrelated_fields() {
        let mut l = live();
        let update = json!({"event":"subagent_activity","id":"agent","activity":{"kind":"plan","entry":"Reading files"}});
        l.runtime(&update);
        assert!(l.agents.is_empty());
        l.runtime(&json!({"event":"subagent_state_changed","id":"agent","status":"starting"}));
        l.runtime(&update);
        l.runtime(&json!({"event":"subagent_activity","id":"agent","activity":{"kind":"unknown"}}));
        assert_eq!(l.agents["agent"].activity, "Reading files");
        l.runtime(&json!({"event":"subagent_activity","id":"agent","activity":{"kind":"title","title":null}}));
        assert!(l.agents["agent"].activity.is_empty());
    }
    #[test]
    fn completed_background_clears_selected_shortcut() {
        let mut l = live();
        l.selected_background = Some("a".into());
        l.event(&json!({"kind":"update","data":{"sessionId":"main","update":{"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"}}}));
        assert!(l.selected_background.is_none());
    }
    #[test]
    fn generation_and_child_state_gate_steering() {
        let mut l = live();
        l.event(&json!({"kind":"update","data":{"sessionId":"main","update":{"sessionUpdate":"subagent_update","sessionId":"agent","title":"Research","_meta":{"kit/subagent/steer":{"generation":2,"canSteer":true}}}}}));
        assert!(l.agents["agent"].grant);
        l.runtime(&json!({"event":"subagent_state_changed","id":"agent","generation":3,"status":"working"}));
        l.runtime(
            &json!({"event":"subagent_capabilities","id":"agent","generation":2,"can_steer":true}),
        );
        assert!(!l.agents["agent"].grant);
        l.runtime(
            &json!({"event":"subagent_capabilities","id":"agent","generation":3,"can_steer":true}),
        );
        for state in ["idle", "running"] {
            l.event(&json!({"kind":"update","data":{"sessionId":"agent","update":{"sessionUpdate":"state_update","state":state}}}));
        }
        assert!(!l.agents["agent"].grant);
    }
    #[test]
    fn child_output_is_scoped_and_descendants_pruned() {
        let mut l = live();
        for (id, parent) in [("b", "a"), ("a", "main"), ("c", "b")] {
            l.runtime(&json!({"event":"subagent_state_changed","id":id,"parent_id":parent,"status":"working"}));
            l.event(&json!({"kind":"update","data":{"sessionId":id,"update":{"sessionUpdate":"agent_message_chunk","messageId":"shared","content":{"type":"text","text":id}}}}));
            assert_eq!(l.agents[id].transcript.turns[0].reply, id);
        }
        assert_eq!(
            l.tree()
                .iter()
                .map(|(id, _, d)| (*id, *d))
                .collect::<Vec<_>>(),
            [("a", 0), ("b", 1), ("c", 2)]
        );
        l.runtime(&json!({"event":"subagent_descendants_removed","ancestor_id":"a"}));
        assert_eq!(l.tree().len(), 1);
        assert_eq!(l.agents["a"].transcript.turns[0].reply, "a");
    }
    #[test]
    fn withdrawal_needs_real_cancellation_and_preserves_media() {
        assert!(!cancelled(&Ok(Value::Null)));
        assert!(!cancelled(&Err("timeout -32800".into())));
        assert!(cancelled(&Err("Agent error: {\"code\":-32800}".into())));
        let image = json!({"type":"image","data":"abc"});
        assert_eq!(
            replacement(&[json!({"type":"text","text":"old"}), image.clone()], "new"),
            [json!({"type":"text","text":"new"}), image]
        );
    }
    #[test]
    fn directed_child_messages_survive_chunks_and_are_attributed() {
        let mut l = live();
        for text in ["Inspect ", "files"] {
            l.event(&json!({"kind":"update","data":{"sessionId":"a","update":{"sessionUpdate":"session_message_chunk","messageId":"m","senderSessionId":"b","content":{"type":"text","text":text}}}}));
        }
        let row = &l.agents["a"].transcript.turns[0].tools[0];
        assert_eq!(row.body, "Inspect files");
        assert_eq!(row.session_id, "b");
    }
    #[test]
    fn only_root_echoes_clear_pending_steers() {
        let mut l = live();
        l.pending.push(super::Pending {
            id: "m".into(),
            text: "go".into(),
            blocks: vec![],
            native: false,
            sending: false,
            editable: true,
            withdrawal: None,
        });
        for session in ["child", "main"] {
            l.event(&json!({"kind":"update","data":{"sessionId":session,"update":{"sessionUpdate":"user_message_chunk","messageId":"m","content":{"type":"text","text":"go"}}}}));
            assert_eq!(l.pending.is_empty(), session == "main");
            assert_eq!(l.delivered.contains("m"), session == "main");
        }
    }
    #[test]
    fn background_calls_are_root_scoped_and_stop_on_completion() {
        let mut s = super::Session::default();
        s.wire = json!({"sessionId":"main"});
        s.state.connected(&s.wire);
        for session in ["child", "main"] {
            s.state.event(&json!({"kind":"update","data":{"sessionId":session,"update":{"sessionUpdate":"tool_call","toolCallId":"a","status":"in_progress","rawInput":{"background":true}}}}));
        }
        assert_eq!(
            super::running(&s).filter(|t| super::background(t)).count(),
            1
        );
        assert!(!super::foreground(&s));
        s.state.event(&json!({"kind":"update","data":{"sessionId":"main","update":{"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"}}}));
        assert_eq!(super::running(&s).count(), 0);
    }
    #[test]
    fn approval_scope_uses_saved_harness_key_and_seen() {
        let h = json!({"executable":"kit","args":[]});
        let mut a = json!({"global":true,"harnesses":[]});
        assert_eq!(force(&a, &h), None);
        a["harnesses"] = json!(["[\"kit\",[]]"]);
        assert_eq!(force(&a, &h), Some("global"));
        a["global"] = json!(false);
        assert_eq!(force(&a, &h), Some("harness"));
    }
}
