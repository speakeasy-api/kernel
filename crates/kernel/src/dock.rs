use super::*;
use gpui_kit::component::{
    input::{Textarea, TextareaState},
    live_region::LiveRegion,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
pub(super) struct Dock {
    live: HashMap<String, Live>,
    inspector: Option<Inspector>,
    page: Option<Page>,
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
    /// Background tools, counted at this revision of the conversation.
    counted: std::cell::Cell<Option<(u64, usize)>>,
    problem: Option<String>,
}

/// What goes on beside the main agent, as far as the harness reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Background {
    pub agents: usize,
    pub tasks: usize,
}

impl Background {
    pub(super) fn total(self) -> usize {
        self.agents + self.tasks
    }
    /// "2 agents and 1 background task".
    pub(super) fn count(self) -> String {
        let count = |n: usize, name: &str| match n {
            0 => None,
            1 => Some(format!("1 {name}")),
            n => Some(format!("{n} {name}s")),
        };
        [
            count(self.agents, "agent"),
            count(self.tasks, "background task"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" and ")
    }
    /// The state of a session whose main agent is idle.
    pub(super) fn state(self) -> String {
        match (self.agents, self.tasks) {
            (0, 1) => "1 task running".into(),
            (0, n) => format!("{n} tasks running"),
            (1, 0) => "1 agent working".into(),
            (n, 0) => format!("{n} agents working"),
            (n, m) => format!(
                "{} working",
                Background {
                    agents: n,
                    tasks: m
                }
                .short()
            ),
        }
    }
    fn short(self) -> String {
        let s = |n: usize| if n == 1 { "" } else { "s" };
        let (a, t) = (self.agents, self.tasks);
        format!("{a} agent{}, {t} task{}", s(a), s(t))
    }
}

#[derive(Default)]
struct Agent {
    name: String,
    parent: String,
    status: String,
    task: String,
    generation: u64,
    grant: bool,
    // The harness lets a client stop this agent by itself.
    cancel: bool,
    stopping: bool,
    info: Value,
    activity: String,
    transcript: Transcript,
    /// What the user typed for this agent and has not sent.
    draft: String,
    /// Messages on their way to it.
    sending: Vec<String>,
}

impl Agent {
    /// Why it takes no messages from the user right now.
    fn refusal(&self, session: &Session) -> Option<&'static str> {
        if !session.connected() {
            Some("Not connected. You can message this agent once its session is back.")
        } else if !self.working() {
            Some("This agent isn’t running. Ask the main agent to continue it.")
        } else if !self.grant || !kit(&session.wire) {
            Some("You can’t message this agent directly. Ask the main agent to pass it on.")
        } else {
            None
        }
    }
    /// When its current work began, while it works.
    fn started(&self, now: i64) -> Option<Instant> {
        self.working().then(|| {
            let start = self.info["generation_started_at_unix_ms"]
                .as_i64()
                .unwrap_or(now);
            let age = Duration::from_millis(now.saturating_sub(start).max(0) as u64);
            Instant::now().checked_sub(age).unwrap_or_else(Instant::now)
        })
    }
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
                self.stopping = false;
                self.activity.clear();
            }
        }
        true
    }
    fn state(&mut self, state: &Value, reason: &Value) {
        match state.as_str() {
            Some("running" | "requires_action") => {
                self.status = "working".into();
                self.info["outcome"] = Value::Null;
            }
            Some("idle") => {
                self.status = "idle".into();
                self.grant = false;
                self.stopping = false;
                if reason == "cancelled" {
                    self.info["outcome"] = json!("cancelled");
                }
            }
            _ => (),
        }
    }
    fn status_label(&self) -> &'static str {
        match self.info["outcome"].as_str() {
            _ if self.working() && self.stopping => "Stopping…",
            _ if self.status == "starting" => "Starting",
            _ if self.working() => "Working",
            Some("failed") => "Failed",
            Some("cancelled" | "canceled") => "Stopped",
            _ => "Idle",
        }
    }
    fn metadata(&self, now: i64) -> String {
        let mut parts = vec![self.status_label().to_owned()];
        if let Some(name) = self.info["model"]
            .as_str()
            .or_else(|| self.info["harness"].as_str())
            .filter(|s| !s.is_empty())
        {
            parts.push(name.to_owned());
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
        let mut parts = Vec::new();
        if let Some(size) = self.info["size"].as_u64().filter(|n| *n > 0) {
            let used = self.info["used"].as_u64().unwrap_or_default();
            parts.push(format!("Context {} of {}", tokens(used), tokens(size)));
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
            parts.push(editor::format_currency(&number, currency));
        }
        parts.join(" · ")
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
                    a.stopping = false;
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
                    a.state(&u["state"]["state"], &u["state"]["stopReason"]);
                    // Each report replaces the last one. Without it nothing changed.
                    if let Some(capabilities) = u.get("capabilities") {
                        a.cancel = capabilities["cancel"].is_object();
                    }
                    if steer.is_object() {
                        a.grant = steer["canSteer"] == true;
                    }
                } else if let Some(session) = child {
                    let a = self.agent(session);
                    if kind == "state_update" {
                        a.state(&u["state"], &u["stopReason"]);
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
    /// State counts such as "2 working · 1 idle".
    fn counts(&self) -> String {
        let working = self.agents.values().filter(|a| a.working()).count();
        let idle = self.agents.len() - working;
        [(working, "working"), (idle, "idle")]
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, state)| format!("{count} {state}"))
            .collect::<Vec<_>>()
            .join(" · ")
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
    if approvals["global"] == true {
        Some("global")
    } else if saved {
        Some("harness")
    } else if session {
        Some("session")
    } else {
        None
    }
}
/// Why a working agent has no Stop button.
fn cannot_stop(wire: &Value) -> String {
    let name = if kit(wire) { "Kit" } else { "This harness" };
    format!("{name} can’t stop one agent by itself. Ask the main agent to stop it.")
}
pub(super) fn legacy_steer(caps: &Value) -> bool {
    let inject = &caps["inject"];
    inject["modes"]
        .as_array()
        .is_some_and(|xs| xs.iter().any(|x| x == "steer"))
        && inject["steerInStream"]
            .as_array()
            .is_some_and(|xs| xs.iter().any(|x| x == "finish"))
}
pub(super) fn foreground(s: &Session) -> bool {
    s.state.turns.last().is_some_and(|turn| {
        turn.tools.iter().any(|t| {
            t.session_id == s.wire["sessionId"]
                && t.category == "tool_call"
                && t.active()
                && !t.background()
        })
    })
}
pub(super) fn running(s: &Session) -> impl DoubleEndedIterator<Item = &transcript::Tool> {
    s.state
        .turns
        .iter()
        .flat_map(|t| t.tools.iter())
        .filter(|t| {
            t.session_id == s.wire["sessionId"]
                && t.metadata["toolCallId"].is_string()
                && t.parent().is_none()
                && t.active()
        })
}

#[derive(Clone)]
enum Target {
    Local(usize, String, Vec<Value>),
    Remote(String),
}
/// The dialog that edits a queued message.
struct Inspector {
    key: String,
    target: Target,
    input: Entity<TextareaState>,
}
/// A subagent opened in place of its session, with the same parts.
struct Page {
    key: String,
    id: String,
    timeline: Entity<Timeline>,
    editor: Entity<Editor>,
}
/// What the header says about an open subagent.
pub(super) struct Shown {
    pub name: String,
    pub status: &'static str,
    pub working: bool,
    pub failed: bool,
    /// What the user has to do before it goes on, as the sidebar says it.
    pub asks: Option<&'static str>,
    pub timeline: Entity<Timeline>,
}
struct Pending {
    id: String,
    text: String,
    blocks: Vec<Value>,
    native: bool,
    sending: bool,
    editable: bool,
    withdrawal: Option<Withdrawal>,
}
/// What becomes of a message once the agent has given it back.
#[derive(Clone)]
enum Withdrawal {
    Remove,
    Replace(String),
    /// Keep it for the user, at this place among the unsent messages.
    Hold(usize),
}

impl Pending {
    fn message(self) -> unsent::Message {
        let blocks = if self.blocks.is_empty() {
            vec![json!({"type":"text","text":self.text})]
        } else {
            self.blocks
        };
        (self.text, blocks)
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

fn replacement(blocks: &[Value], text: &str) -> Vec<Value> {
    let mut next = vec![json!({"type":"text","text":text})];
    next.extend(blocks.iter().filter(|b| b["type"] != "text").cloned());
    next
}
/// The agent itself refused, so it did not take the message.
pub(super) fn answered(error: &str) -> bool {
    error.contains("Agent error:")
}
pub(super) fn cancelled(result: &Response) -> bool {
    let Err(error) = result else { return false };
    error
        .split_once("Agent error:")
        .and_then(|(_, s)| serde_json::from_str::<Value>(s.trim()).ok())
        .is_some_and(|e| e["code"] == -32800)
}

/// Whether this message followed a refusal, in which case it waits for the end of
/// the turn. It goes out again then as an ordinary prompt, so only once.
fn follows(sessions: &mut HashMap<String, Session>, key: &str, p: &Pending) -> bool {
    let Some(s) = sessions.get_mut(key) else {
        return false;
    };
    let sent = |r: &&mut sessions::Redirect| r.sent.as_ref() == Some(&p.text);
    let Some(redirect) = s.redirect.as_mut().filter(sent) else {
        return false;
    };
    redirect.after_turn = true;
    s.queued.push_front((p.text.clone(), p.blocks.clone()));
    true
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
            for (id, old) in old.agents {
                if let Some(agent) = live.agents.get_mut(&id) {
                    agent.draft = old.draft;
                }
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
        if (!modern && !legacy) || s.queued.now() > 0 || (!replaceable && foreground(s)) {
            s.queued.push_now((text.into(), blocks.to_vec()));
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
        if let Some(redirect) = s.redirect.as_mut().filter(|r| r.sent.is_none()) {
            redirect.sent = Some(text.into());
        }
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
                    cx.notify();
                    return;
                }
                let mut p = live.pending.remove(i);
                if result.is_ok()
                    && let Some(s) = app.sessions.get_mut(&key)
                    && s.redirect
                        .as_ref()
                        .is_some_and(|r| r.sent.as_ref() == Some(&p.text))
                {
                    s.redirect = None;
                }
                // A successful withdraw RPC only dispatched cancellation. Wait for
                // the original request to confirm it before sending a replacement.
                match (p.withdrawal.take(), result) {
                    (Some(Withdrawal::Remove), r) if cancelled(&r) => (),
                    (Some(Withdrawal::Replace(text)), r) if cancelled(&r) => {
                        app.send(&key, text.clone(), replacement(&p.blocks, &text), cx);
                    }
                    (Some(Withdrawal::Hold(place)), r) if cancelled(&r) => {
                        app.unsent.insert(&key, place, p.message());
                    }
                    // The refusal ended the turn first. The agent never took the
                    // message, so it starts the next turn.
                    (None, r) if cancelled(&r) && follows(&mut app.sessions, &key, &p) => {
                        app.dequeue(&key, cx);
                    }
                    (_, Err(error)) => {
                        // The transport may have lost a reply after delivery,
                        // so only the user can decide to send it again.
                        let mut message = p.message();
                        if !answered(&error) {
                            message = unsent::doubt(message);
                        }
                        if !cancelled(&Err(error.clone())) {
                            live.problem = Some(error);
                        }
                        app.unsent.hold(&key, [message]);
                    }
                    (Some(Withdrawal::Remove | Withdrawal::Replace(_)), Ok(_)) => {
                        live.problem =
                            Some("Message already delivered. No replacement sent.".into());
                    }
                    _ => (),
                }
                cx.notify();
            },
        );
        cx.notify();
        true
    }
    // Invoke once after a notification batch: sibling tools may start together.
    pub(super) fn dock_dequeue(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(s) = self.sessions.get(key) else {
            return false;
        };
        if s.queued.is_empty() {
            return false;
        }
        // These were written after Stop. They wait for the turn to end.
        if s.stopping.is_some() {
            return true;
        }
        let waits = |r: &sessions::Redirect| r.waits(s.state.running);
        if s.redirect.as_ref().is_some_and(waits) {
            return true;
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
        if !self.dock.live.contains_key(key) || !s.state.running {
            return false;
        }
        // A gap between tool calls is not permission to cancel a turn.
        // Without steering, leave the queue intact until the root goes idle.
        let caps = &s.wire["capabilities"]["session"];
        if foreground(s)
            || (!caps["prompt"]["delivery"]["steer"].is_object() && !legacy_steer(caps))
        {
            return true;
        }
        if let Some((text, blocks)) = self.sessions.get_mut(key).unwrap().queued.take_now() {
            self.send(key, text, blocks, cx);
        }
        true
    }
    /// Nothing that waits for the agent may start by itself any more.
    pub(super) fn hold_all(&mut self, key: &str, cx: &mut Context<Self>) {
        self.hold_all_then(key, |_, _| (), cx);
    }

    /// The connection ended. The agent may or may not have read these.
    pub(super) fn hold_undelivered(&mut self, key: &str) {
        let Some(live) = self.dock.live.get_mut(key) else {
            return;
        };
        for mut p in std::mem::take(&mut live.pending) {
            match p.withdrawal.take() {
                Some(Withdrawal::Remove) => continue,
                Some(Withdrawal::Replace(text)) => {
                    p.blocks = replacement(&p.blocks, &text);
                    p.text = text;
                }
                Some(Withdrawal::Hold(_)) | None => (),
            }
            self.unsent.hold(key, [unsent::doubt(p.message())]);
        }
    }

    /// Also takes back messages that the agent has not read, then runs `done`.
    pub(super) fn hold_all_then(
        &mut self,
        key: &str,
        done: impl Fn(&mut Self, &str) + Send + Sync + 'static,
        cx: &mut Context<Self>,
    ) {
        let first = self.unsent.count(key);
        self.hold_queue(key);
        let mut ids = Vec::new();
        for p in self
            .dock
            .live
            .get_mut(key)
            .into_iter()
            .flat_map(|live| &mut live.pending)
        {
            let place = Withdrawal::Hold(first + ids.len());
            match p.withdrawal.replace(place.clone()) {
                None if p.native || !p.sending => {
                    p.withdrawal = None;
                    ids.push((p.id.clone(), place));
                }
                // Not withdrawn yet by the agent. Keep the edited text instead.
                Some(Withdrawal::Replace(text)) => {
                    p.blocks = replacement(&p.blocks, &text);
                    p.text = text;
                }
                Some(Withdrawal::Remove) => p.withdrawal = Some(Withdrawal::Remove),
                Some(Withdrawal::Hold(old)) => p.withdrawal = Some(Withdrawal::Hold(old)),
                // This agent offers no way to take it back.
                None => p.withdrawal = None,
            }
        }
        if ids.is_empty() {
            return done(self, key);
        }
        let left = Arc::new(AtomicUsize::new(ids.len()));
        let done = Arc::new(done);
        for (id, place) in ids {
            let (left, done) = (left.clone(), done.clone());
            self.withdraw(
                key,
                &id,
                place,
                move |app, key| {
                    if left.fetch_sub(1, Ordering::Relaxed) == 1 {
                        done(app, key);
                    }
                },
                cx,
            );
        }
    }

    /// Subagents and background tools that outlive the visible turn. Every state,
    /// alert and question about unfinished work counts them here.
    pub(super) fn background(&self, key: &str) -> Background {
        let Some(live) = self.dock.live.get(key) else {
            return Background::default();
        };
        let agents = live.agents.values().filter(|agent| agent.working()).count();
        // Every row and every event asks, so count long conversations only once.
        let tasks = self.sessions.get(key).filter(|_| !live.tools.is_empty());
        let tasks = tasks.map_or(0, |s| match live.counted.get() {
            Some((revision, count)) if revision == s.state.revision => count,
            _ => {
                let count = running(s).filter(|t| t.background()).count();
                live.counted.set(Some((s.state.revision, count)));
                count
            }
        });
        Background { agents, tasks }
    }
    /// The background work that can be stopped by itself: tools, then agents.
    fn background_stops(&self, key: &str) -> (Vec<String>, Vec<String>) {
        let session = self.sessions.get(key).filter(|s| kit(&s.wire));
        let tools = session.into_iter().flat_map(running);
        let agents = self.dock.live.get(key).into_iter().flat_map(|l| &l.agents);
        (
            tools
                .filter(|t| t.background())
                .map(|t| t.id.clone())
                .collect(),
            agents
                .filter(|(_, a)| a.cancel && a.working())
                .map(|(id, _)| id.clone())
                .collect(),
        )
    }
    /// Whether all of its background work can stop while the process stays.
    pub(super) fn background_stoppable(&self, key: &str) -> bool {
        let (tools, agents) = self.background_stops(key);
        tools.len() + agents.len() == self.background(key).total()
    }
    pub(super) fn stop_background(&mut self, key: &str, cx: &mut Context<Self>) {
        let (tools, agents) = self.background_stops(key);
        for id in tools {
            self.tool_action(key, &id, true, cx);
        }
        for id in agents {
            self.stop_agent(key, &id, cx);
        }
    }
    pub(super) fn close_roster(&mut self) -> bool {
        self.dock.roster_key.take().is_some()
    }
    pub(super) fn dock_closed(&mut self, cx: &mut Context<Self>) {
        self.dock.page = None;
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
                if !running(s).any(|t| t.id == id && t.background()) {
                    return false;
                }
                self.tool_action(&key, &id, true, cx);
            }
            "g" if k.modifiers.control && !self.has_inspector(w, cx) => {
                if !self.has_roster() {
                    return false;
                }
                self.dock.roster_key = Some(key);
                cx.notify();
            }
            "b" if k.modifiers.platform && kit(&s.wire) => {
                let Some(t) = running(s).rev().find(|t| {
                    (t.title == "compose" || t.metadata["name"] == "compose") && !t.background()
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
        if !self.has_inspector(w, cx) {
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
            self.dock.page = None;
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
        if cfg!(desktop) {
            input.update(cx, |s, cx| s.focus(w, cx));
        }
        self.dock.inspector = Some(Inspector { key, target, input });
    }

    /// Open a subagent like a session: its conversation above its own composer.
    pub(super) fn open_agent(&mut self, id: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active().map(str::to_owned) else {
            return;
        };
        let live = self.dock.live.get(&key);
        let Some(draft) = live.and_then(|l| l.agents.get(id)).map(|a| a.draft.clone()) else {
            return;
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_agent(w, cx);
            editor.set_draft(draft, w, cx);
            editor
        });
        let agent = id.to_owned();
        let session = key.clone();
        cx.subscribe_in(&editor, w, move |app, _, event: &EditorEvent, w, cx| {
            app.agent_event(&session, &agent, event, w, cx)
        })
        .detach();
        let cwd = self.sessions[&key].wire["harness"]["cwd"]
            .as_str()
            .unwrap_or_default();
        let timeline = Timeline::for_session(&key, cwd, cx);
        cx.subscribe_in(&timeline, w, |app, _, event: &TimelineEvent, w, cx| {
            let Some(page) = app.dock.page.as_ref() else {
                return;
            };
            let key = page.key.clone();
            if matches!(event, TimelineEvent::Open(_)) {
                app.timeline_event(&key, event, w, cx);
                return;
            }
            if let Some(l) = app.dock.live.get_mut(&key) {
                l.problem = Some(match event {
                    TimelineEvent::Error(e) => e.clone(),
                    _ => "Return to the main agent to change the conversation.".into(),
                });
                cx.notify();
            }
        })
        .detach();
        self.dock.inspector = None;
        self.dock.page = Some(Page {
            key,
            id: id.to_owned(),
            timeline,
            editor: editor.clone(),
        });
        self.transition = Instant::now();
        self.show(Panel::Dock, w, cx);
        if cfg!(desktop) {
            editor.update(cx, |ed, cx| ed.focus(w, cx));
        }
    }

    fn agent_event(
        &mut self,
        key: &str,
        id: &str,
        event: &EditorEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            EditorEvent::Draft(text) => {
                if let Some(agent) = self
                    .dock
                    .live
                    .get_mut(key)
                    .and_then(|l| l.agents.get_mut(id))
                {
                    agent.draft.clone_from(text);
                }
                return;
            }
            EditorEvent::Send { text, .. } => self.steer_agent(key, id, text, w, cx),
            EditorEvent::Cancel => self.stop_agent(key, id, cx),
            EditorEvent::Error(error) => self.fail(Some(key), "", error),
            _ => return,
        }
        cx.notify();
    }

    fn steer_agent(
        &mut self,
        key: &str,
        id: &str,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(s), Some(live)) = (self.sessions.get(key), self.dock.live.get_mut(key)) else {
            return;
        };
        let Some(agent) = live.agents.get_mut(id) else {
            return;
        };
        if agent.refusal(s).is_some() {
            // It finished between the keystroke and this call.
            return self.return_steer(key, id, text, w, cx);
        }
        live.problem = None;
        agent.sending.push(text.to_owned());
        let params = json!({"session_id":s.wire["sessionId"],"id":id,"generation":agent.generation,"prompt":text});
        let (id, text) = (id.to_owned(), text.to_owned());
        self.rpc(
            key,
            "acp_request",
            json!({"method":"kit/subagent/steer","params":params}),
            move |app, key, result, w, cx| {
                if let Some(live) = app.dock.live.get_mut(&key) {
                    if let Some(agent) = live.agents.get_mut(&id)
                        && let Some(i) = agent.sending.iter().position(|t| *t == text)
                    {
                        agent.sending.remove(i);
                    }
                    if let Err(error) = result {
                        live.problem = Some(error);
                        app.return_steer(&key, &id, &text, w, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    /// Put a message that was not delivered back before what was typed since.
    fn return_steer(
        &mut self,
        key: &str,
        id: &str,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live = self.dock.live.get_mut(key);
        let Some(agent) = live.and_then(|l| l.agents.get_mut(id)) else {
            return;
        };
        if agent.draft.trim().is_empty() {
            agent.draft = text.to_owned();
        } else {
            agent.draft = format!("{text}\n{}", agent.draft);
        }
        let draft = agent.draft.clone();
        if let Some(page) = self
            .dock
            .page
            .as_ref()
            .filter(|p| p.key == key && p.id == id)
        {
            page.editor.update(cx, |ed, cx| ed.set_draft(draft, w, cx));
        }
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
        let target = view.target.clone();
        self.change_steer(&key, target, Some(text), cx);
        self.show(Panel::None, w, cx);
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
                    s.queued.take_at(index);
                }
            } else if let Some(text) = new
                && let Some(place) = self
                    .unsent
                    .held(key)
                    .and_then(|held| held.iter().position(|m| m.0 == original && m.1 == blocks))
                && self.unsent.take(key, place, &original).is_some()
            {
                // The session stopped while this was being edited.
                let blocks = replacement(&blocks, &text);
                self.unsent.insert(key, place, (text, blocks));
            } else {
                self.warn(Some(key), "This message is no longer queued.");
            }
            cx.notify();
            return;
        }
        let Target::Remote(id) = target else { return };
        let how = new.map_or(Withdrawal::Remove, Withdrawal::Replace);
        self.withdraw(key, &id, how, |_, _| (), cx);
    }

    /// Let the agent have a message now that waited for the end of the turn.
    pub(super) fn send_waiting(
        &mut self,
        key: &str,
        index: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.sessions.get_mut(key) else {
            return;
        };
        if s.queued.get(index).is_some_and(|m| m.0 == text)
            && let Some((text, blocks)) = s.queued.take_at(index)
        {
            self.send(key, text, blocks, cx);
        }
    }

    /// Ask the agent for a message that it has not read yet.
    fn withdraw(
        &mut self,
        key: &str,
        id: &str,
        how: Withdrawal,
        done: impl FnOnce(&mut Self, &str) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.sessions.get(key) else {
            return;
        };
        let Some(live) = self.dock.live.get_mut(key).filter(|_| s.connected()) else {
            return;
        };
        let replaces = matches!(how, Withdrawal::Replace(_));
        let Some(p) = live.pending.iter_mut().find(|p| p.id == id) else {
            return;
        };
        if p.withdrawal.is_some() || (replaces && !p.editable) {
            return;
        }
        let native = p.native;
        p.withdrawal = Some(how.clone());
        let (method, params) = if native {
            (
                "kernel/withdraw_steer",
                json!({"sessionId":live.root,"steerId":id}),
            )
        } else if let Withdrawal::Replace(text) = &how {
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
        let id = id.to_owned();
        self.rpc(
            key,
            "acp_request",
            json!({"method":method,"params":params}),
            move |app, key, result, _, cx| {
                app.withdrawn(&key, &id, native, how, result, cx);
                done(app, &key);
                cx.notify();
            },
        );
        cx.notify();
    }

    fn withdrawn(
        &mut self,
        key: &str,
        id: &str,
        native: bool,
        how: Withdrawal,
        result: Response,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.dock.live.get_mut(key) else {
            return;
        };
        let Some(i) = live.pending.iter().position(|p| p.id == id) else {
            return;
        };
        if let Err(error) = result {
            live.problem = Some(error);
            live.pending[i].withdrawal = None;
            return;
        }
        if native {
            return;
        }
        match how {
            Withdrawal::Replace(text) => {
                // Stop can have asked to keep it since.
                let p = &mut live.pending[i];
                p.blocks = replacement(&p.blocks, &text);
                p.text = text;
                if let Some(hold @ Withdrawal::Hold(_)) = p.withdrawal.take() {
                    self.withdraw(key, id, hold, |_, _| (), cx);
                }
            }
            Withdrawal::Remove => {
                live.pending.remove(i);
            }
            Withdrawal::Hold(place) => {
                let message = live.pending.remove(i).message();
                self.unsent.insert(key, place, message);
            }
        }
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
    fn stop_agent(&mut self, key: &str, id: &str, cx: &mut Context<Self>) {
        if !self.sessions.get(key).is_some_and(Session::connected) {
            return;
        }
        let Some(live) = self.dock.live.get_mut(key) else {
            return;
        };
        let Some(agent) = live.agents.get_mut(id).filter(|a| a.cancel && a.working()) else {
            return;
        };
        // The agent confirms by going idle. Accepting the request is not enough.
        agent.stopping = true;
        live.problem = None;
        let child = id.to_owned();
        self.rpc(
            key,
            "acp_cancel",
            json!({"sessionId":id}),
            move |app, key, result, _, cx| {
                if let Err(error) = result
                    && let Some(live) = app.dock.live.get_mut(&key)
                {
                    if let Some(agent) = live.agents.get_mut(&child) {
                        agent.stopping = false;
                    }
                    live.problem = Some(error);
                }
                cx.notify();
            },
        );
        cx.notify();
    }
    fn stop_button(&self, key: &str, id: &str, agent: &Agent, cx: &Context<Self>) -> ui::Control {
        let key = key.to_owned();
        let id = id.to_owned();
        ui::button(
            SharedString::from(format!("stop-agent:{id}")),
            if agent.stopping {
                "Stopping…"
            } else {
                "Stop"
            },
            ui::Kind::Quiet,
        )
        .px(px(6.))
        .label(format!("Stop agent {}", agent.name))
        .disabled(agent.stopping)
        .on_click(cx.listener(move |app, _, _, cx| {
            cx.stop_propagation();
            app.stop_agent(&key, &id, cx);
        }))
    }
    fn tool_action(&mut self, key: &str, id: &str, stop: bool, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.get(key).filter(|s| kit(&s.wire)) else {
            return;
        };
        if !running(s).any(|t| t.id == id && t.background() == stop) {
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
        label: &str,
        busy: bool,
        mut tools: Vec<ui::Control>,
        w: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let note = mono()
            .text_color(rgb(DIM))
            .child(format!("⇥ {}", capital(label)))
            .into_any_element();
        if !busy {
            if editable {
                let target = target.clone();
                let text = text.to_owned();
                tools.push(action("Edit").on_click(cx.listener(move |app, _, w, cx| {
                    app.inspect(target.clone(), text.clone(), w, cx)
                })));
            }
            let key = key.to_owned();
            tools.push(action("Remove").on_click(
                cx.listener(move |app, _, _, cx| app.change_steer(&key, target.clone(), None, cx)),
            ));
        }
        lifecycle::waiting_message(w, text, Some(note), tools)
            .text_color(rgb(TX))
            .id(("queued", index))
    }
    fn has_roster(&self) -> bool {
        self.session().is_some_and(|session| {
            kit(&session.wire) || session.wire["capabilities"]["session"]["subagents"].is_object()
        }) || self
            .active()
            .and_then(|key| self.dock.live.get(key))
            .is_some_and(|l| !l.agents.is_empty())
    }
    /// Stop reaches the main agent only, so say what goes on after it.
    fn still_working(&self, key: &str, s: &Session, cx: &mut Context<Self>) -> Option<AnyElement> {
        let work = self.background(key);
        let stopped = s.state.turns.last().is_some_and(|t| t.status == "Stopped");
        if !stopped || s.state.running || !s.connected() || work.total() == 0 {
            return None;
        }
        let verb = if work.total() == 1 { "is" } else { "are" };
        let text = format!(
            "Only the main agent stopped. {} {verb} still working.",
            work.count()
        );
        let (tools, agents) = self.background_stops(key);
        let asked = |id: &String| self.dock.live[key].agents[id].stopping;
        let stop =
            self.background_stoppable(key) && (!tools.is_empty() || !agents.iter().all(asked));
        let key = key.to_owned();
        Some(
            row()
                .flex_none()
                .min_h(px(28.))
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(TX))
                        .child(LiveRegion::new("still-working", text)),
                )
                .when(stop, |el| {
                    el.child(
                        action("Stop the rest").on_click(
                            cx.listener(move |app, _, _, cx| app.stop_background(&key, cx)),
                        ),
                    )
                })
                .into_any_element(),
        )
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
        rows.extend(self.still_working(key, s, cx));
        if let Some(live) = live {
            if let Some(error) = &live.problem {
                let key = key.to_string();
                rows.push(
                    row()
                        .child(
                            summary(&notices::plain(&notices::explain(error).text))
                                .text_color(rgb(RED)),
                        )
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
            // Where a request needs the room, this summary waits until it is answered.
            let yields =
                self.question.is_some() && self.dock.roster_key.is_none() && questions::short(w);
            if !live.agents.is_empty() && !self.has_inspector(w, cx) && !yields {
                let summary = live.counts();
                let open = self.dock.roster_key.is_some();
                rows.push(
                    ui::control("agents", Role::Button, format!("Agents, {summary}"))
                        .aria_expanded(open)
                        .w_full()
                        .min_h(px(if cfg!(mobile) || w.viewport_size().width < px(1024.) {
                            44.
                        } else {
                            28.
                        }))
                        .flex_none()
                        .gap(px(12.))
                        .text_color(rgb(MUTED))
                        .hover(|s| s.text_color(rgb(TX)))
                        .child(icon(
                            if open {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            },
                            12.,
                            MUTED,
                        ))
                        .child(div().flex_none().child("Agents"))
                        .child(div().min_w_0().truncate().child(summary))
                        .on_click(cx.listener(|app, _, w, cx| app.show_dock(w, cx)))
                        .into_any_element(),
                );
            }
            if !live.tools.is_empty() {
                for (i, t) in running(s).filter(|t| t.background()).enumerate() {
                    let id = t.id.clone();
                    let key = key.to_owned();
                    let selected = live.selected_background.as_ref() == Some(&id);
                    let elapsed = live
                        .tools
                        .get(&id)
                        .map(Instant::elapsed)
                        .unwrap_or_default();
                    rows.push(
                        ui::control(
                            ("background", i),
                            Role::Button,
                            format!("Background command: {}", t.title),
                        )
                        .toggled(selected)
                        .gap(px(12.))
                        .flex_none()
                        .min_h(px(if cfg!(mobile) || w.viewport_size().width < px(1024.) {
                            44.
                        } else {
                            28.
                        }))
                        .text_color(rgb(MUTED))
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
                            action("Stop")
                                .label(format!("Stop {}", t.title))
                                .when(selected && cfg!(desktop), |b| {
                                    b.shortcut(shortcuts::format("ctrl-k"))
                                        .child(mono().child(shortcuts::format("ctrl-k")))
                                })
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
                        if p.withdrawal.is_some() {
                            "taking back"
                        } else if p.sending {
                            "sending"
                        } else {
                            editor::Delivery::Steer.promise()
                        },
                        p.sending || p.withdrawal.is_some(),
                        vec![],
                        w,
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }
        for (i, (text, blocks)) in s.queued.iter().enumerate() {
            let text_only = blocks.iter().all(|b| b["type"] == "text");
            let label = if s.stopping.is_some() {
                editor::Delivery::AfterStop.promise()
            } else if !s.state.pending.is_empty() {
                "sends after your answers"
            } else if s.redirect.as_ref().is_some_and(|r| r.after_turn) {
                editor::Delivery::AfterTurn.promise()
            } else if s.state.running && i >= s.queued.now() {
                editor::Delivery::AfterTurn.promise()
            } else if s.state.running {
                editor::Delivery::new(&s.wire, foreground(s), text_only).promise()
            } else {
                "queued"
            };
            let mut tools = Vec::new();
            if s.queued.moves_up(i) {
                let (key, text) = (key.to_owned(), text.clone());
                tools.push(
                    ui::icon_button(("move-up", i), "up", "Move up").on_click(cx.listener(
                        move |app, _, _, cx| {
                            // Rows can change under a click.
                            if let Some(s) = app.sessions.get_mut(&key)
                                && s.queued.get(i).is_some_and(|m| m.0 == text)
                            {
                                s.queued.move_up(i);
                            }
                            cx.notify();
                        },
                    )),
                );
            }
            if s.state.running
                && i >= s.queued.now()
                && s.stopping.is_none()
                && s.state.pending.is_empty()
            {
                let (key, text) = (key.to_owned(), text.clone());
                tools.push(action("Send now").on_click(
                    cx.listener(move |app, _, _, cx| app.send_waiting(&key, i, &text, cx)),
                ));
            }
            rows.push(
                self.queue_row(
                    key,
                    i + live.map_or(0, |l| l.pending.len()),
                    Target::Local(i, text.clone(), blocks.clone()),
                    text,
                    true,
                    label,
                    false,
                    tools,
                    w,
                    cx,
                )
                .into_any_element(),
            );
        }
        let roster =
            self.dock.roster_key.is_some() && !self.has_inspector(w, cx) && self.has_roster();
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
                            .max_h(lifecycle::waiting_height(w))
                            .flex_none()
                            .px(px(14.))
                            .py(px(4.))
                            .font_family(SANS)
                            .text_size(scaled(12.5))
                            .line_height(scaled(17.5))
                            .border_t_1()
                            .border_l_1()
                            .border_r_1()
                            .border_color(rgb(EDGE))
                            .children(rows),
                    )
                })
                .when(roster, |el| {
                    el.child(
                        self.roster_view(live, false, cx)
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
            && self
                .dock
                .page
                .as_ref()
                .is_some_and(|page| self.active() == Some(&page.key))
    }

    /// The conversation on screen, which is the subagent's while its page is open.
    pub(super) fn shown_timeline(&self) -> Option<Entity<Timeline>> {
        if self.dock_child_active() {
            return self.dock.page.as_ref().map(|page| page.timeline.clone());
        }
        Some(self.session()?.views.as_ref()?.timeline.clone())
    }

    /// The newest reply in the conversation on screen.
    pub(super) fn last_reply(&self) -> Option<&str> {
        let transcript = if self.dock_child_active() {
            let page = self.dock.page.as_ref()?;
            &self
                .dock
                .live
                .get(&page.key)?
                .agents
                .get(&page.id)?
                .transcript
        } else {
            &self.session()?.state
        };
        let mut replies = transcript.turns.iter().rev().map(|turn| &turn.reply);
        replies.find(|reply| !reply.is_empty()).map(String::as_str)
    }

    /// The session that started the one on screen, which the Back bar leads to.
    fn parent_session(&self) -> Option<&history::Entry> {
        let entry = self.current()?;
        let mut others = self.catalog.sessions.iter();
        others.find(|p| p.key != entry.key && sidebar::is_child(p, entry))
    }

    /// Esc does what the Back bar does, once nothing else on the page wants it.
    pub(super) fn leave_child(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key != "escape" || e.is_held || self.panel != Panel::None {
            return;
        }
        if let Some(parent) = self.parent_session().map(|p| p.key.clone()) {
            self.select(&parent, w, cx);
            cx.stop_propagation();
        }
    }

    /// `alone` is false under the dock row, which already names the list and counts it.
    fn roster_view(&self, live: Option<&Live>, alone: bool, cx: &Context<Self>) -> Stateful<Div> {
        let rows = live.map(Live::tree).unwrap_or_default();
        let mut list = col()
            .id("roster")
            .w_full()
            .overflow_y_scroll()
            .py(px(if alone { 18. } else { 8. }))
            .when(alone && !rows.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .px(px(ROSTER_PAD))
                        .pb(px(12.))
                        .text_color(rgb(MUTED))
                        .children(live.map(Live::counts)),
                )
            });
        if rows.is_empty() {
            return list.child(
                div()
                    .px(px(ROSTER_PAD))
                    .text_color(rgb(MUTED))
                    .child("Subagents appear here while they run."),
            );
        }
        let now = chrono::Utc::now().timestamp_millis();
        let session = self.active().zip(self.session());
        let mut stuck = false;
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
            let label = format!("Open agent {name}, {}", agent.status_label());
            let stop = session
                .filter(|(_, s)| agent.working() && s.connected())
                .and_then(|(key, _)| {
                    stuck |= !agent.cancel;
                    agent
                        .cancel
                        .then(|| self.stop_button(key, id, agent, cx).flex_none())
                });
            let mut details = col().min_w_0().flex_1().gap(px(2.)).child(
                div()
                    .truncate()
                    .text_color(rgb(TX))
                    .text_size(scaled(13.))
                    .line_height(scaled(18.))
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
                            .line_height(scaled(16.5))
                            .text_color(rgb(color))
                            .child(text),
                    );
                }
            }
            let target = id.to_owned();
            list = list.child(
                ui::control(
                    SharedString::from(format!("agent:{id}")),
                    Role::Button,
                    label,
                )
                .items_start()
                .flex_none()
                .w_full()
                .gap(px(10.))
                .py(px(8.))
                .pl(px(ROSTER_PAD + 14. * depth as f32))
                .pr(px(20.))
                .hover(|el| el.bg(rgb(HOVER)))
                .child(div().mt(px(2.)).flex_none().child(mark))
                .child(details)
                .children(stop)
                .on_click(cx.listener(move |app, _, w, cx| app.open_agent(&target, w, cx))),
            );
        }
        list.when_some(session.filter(|_| stuck), |list, (_, s)| {
            list.child(
                div()
                    .flex_none()
                    .px(px(ROSTER_PAD))
                    .pt(px(8.))
                    .text_size(scaled(12.5))
                    .line_height(scaled(18.))
                    .text_color(rgb(MUTED))
                    .child(cannot_stop(&s.wire)),
            )
        })
    }

    fn agent_asks(&self, key: &str, id: &str) -> Option<&'static str> {
        let pending = &self.sessions.get(key)?.state.pending;
        let event = pending.iter().find(|p| p["data"]["sessionId"] == id)?;
        Some(sidebar::request_state(event))
    }

    /// The open subagent, for the header.
    pub(super) fn shown_agent(&self) -> Option<Shown> {
        let page = self
            .dock
            .page
            .as_ref()
            .filter(|_| self.dock_child_active())?;
        let agent = self.dock.live.get(&page.key)?.agents.get(&page.id)?;
        Some(Shown {
            name: agent.name.clone(),
            status: agent.status_label(),
            working: agent.working(),
            failed: agent.info["outcome"] == "failed",
            asks: self.agent_asks(&page.key, &page.id),
            timeline: page.timeline.clone(),
        })
    }

    /// The composer on screen: that of the open subagent, or of the session.
    pub(super) fn composer(&self) -> Option<Entity<Editor>> {
        if self.dock_child_active() {
            return self.dock.page.as_ref().map(|page| page.editor.clone());
        }
        let views = self.session()?.views.as_ref()?;
        Some(views.editor.clone())
    }

    pub(super) fn focus_agent(&self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(page) = self.dock.page.as_ref().filter(|_| self.dock_child_active()) else {
            return false;
        };
        page.editor.update(cx, |ed, cx| ed.focus(w, cx));
        true
    }

    /// The way back to the agent that started this one. A subagent has it here,
    /// whether the harness runs it or it is a session of its own.
    pub(super) fn parent_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let entry = self.current()?;
        let (parent, key, task) = if self.dock_child_active() {
            let page = self.dock.page.as_ref()?;
            let agent = self.dock.live.get(&page.key)?.agents.get(&page.id);
            let task = agent.map(|a| a.task.clone()).unwrap_or_default();
            (self.session_title(entry), None, task)
        } else {
            let parent = self.parent_session()?;
            let key = Some(parent.key.clone());
            (self.session_title(parent), key, String::new())
        };
        let name = format!("Back to {parent}");
        Some(
            row()
                .flex_none()
                .w_full()
                .gap(px(12.))
                .px(px(if cfg!(mobile) { 8. } else { 24. }))
                .border_b_1()
                .border_color(rgb(LINE))
                .text_size(scaled(12.5))
                .text_color(rgb(MUTED))
                .child(
                    ui::control("to-parent", Role::Button, name.clone())
                        .min_w_0()
                        .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 32. }))
                        .px(px(8.))
                        .gap(px(8.))
                        .hover(|s| s.text_color(rgb(TX)))
                        .child(icon("chevron-left", 14., MUTED))
                        .child(div().min_w_0().truncate().child(name))
                        .on_click(cx.listener(move |app, _, w, cx| match &key {
                            Some(key) => app.select(&key.clone(), w, cx),
                            None => app.show(Panel::None, w, cx),
                        })),
                )
                .when(!task.is_empty() && !cfg!(mobile), |el| {
                    el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_color(rgb(DIM))
                            .child(task),
                    )
                }),
        )
    }

    /// A subagent, laid out like the session that it belongs to.
    pub(super) fn agent_page(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let body = col()
            .flex_1()
            .min_h_0()
            .w_full()
            .children(self.parent_bar(cx));
        let Some((page, s)) = self.dock.page.as_ref().zip(self.session()) else {
            return body;
        };
        let live = self.dock.live.get(&page.key);
        let Some(agent) = live.and_then(|l| l.agents.get(&page.id)) else {
            return body.child(
                div()
                    .p(px(24.))
                    .text_color(rgb(MUTED))
                    .child("The main agent no longer keeps this agent."),
            );
        };
        let now = chrono::Utc::now().timestamp_millis();
        let held = self.agent_asks(&page.key, &page.id).is_some();
        page.timeline.update(cx, |t, cx| {
            t.disconnected = !s.connected();
            t.held = held;
            t.preferences(
                true,
                self.catalog.settings.collapse_activity,
                self.reduced_motion,
                cx,
            );
            t.sync(&agent.transcript, cx)
        });
        let gate = editor::Gate::agent(
            agent.refusal(s),
            agent.stopping,
            agent.cancel,
            self.question.is_some(),
        );
        let started = agent.started(now).filter(|_| s.connected());
        page.editor.update(cx, |ed, cx| {
            ed.sync_agent(&s.wire, &agent.info, started, gate, cx)
        });
        let column = || {
            col()
                .w_full()
                .flex_none()
                .items_center()
                .px(editor::composer_edge(w))
        };
        let problem = live.and_then(|l| l.problem.as_ref());
        let stuck = agent.working() && s.connected() && !agent.cancel;
        body.child(self.conversation(page.timeline.clone()))
            .children(self.connection_bar(cx))
            // It may be this agent that asks, and it waits until then.
            .when(self.question.is_some(), |el| {
                el.child(self.questions.clone())
            })
            .children(problem.map(|error| {
                column().pb(px(8.)).child(
                    div()
                        .w_full()
                        .max_w(px(780.))
                        .child(notices::Problem::new("agent-problem", error)),
                )
            }))
            .when(stuck, |el| {
                el.child(
                    column().pb(px(8.)).child(
                        div()
                            .w_full()
                            .max_w(px(780.))
                            .text_size(scaled(12.5))
                            .line_height(scaled(18.))
                            .text_color(rgb(MUTED))
                            .child(cannot_stop(&s.wire)),
                    ),
                )
            })
            .when(!agent.sending.is_empty(), |el| {
                el.child(
                    column().child(
                        col()
                            .id("agent-sending")
                            .w_full()
                            .max_w(px(780.))
                            .max_h(lifecycle::waiting_height(w))
                            .overflow_y_scroll()
                            .px(px(14.))
                            .py(px(4.))
                            .text_size(scaled(12.5))
                            .border_t_1()
                            .border_l_1()
                            .border_r_1()
                            .border_color(rgb(EDGE))
                            .children(agent.sending.iter().map(|text| {
                                let note = mono().text_color(rgb(DIM)).child("⇥ Sending");
                                lifecycle::waiting_message(
                                    w,
                                    text,
                                    Some(note.into_any_element()),
                                    Vec::new(),
                                )
                            })),
                    ),
                )
            })
            .child(page.editor.clone())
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
            .text_size(scaled(13.))
            .p(px(12.))
            .gap(px(8.));
        let Some(v) = self.dock.inspector.as_ref().filter(|v| v.key == key) else {
            return panel
                .child(self.roster_view(live, true, cx).flex_1().min_h_0())
                .into_any_element();
        };
        let editable;
        if let Some(error) = live.and_then(|l| l.problem.as_ref()) {
            panel = panel.child(notices::Problem::new("dock-problem", error));
        }
        match &v.target {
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
        panel = panel.child(if editable {
            "Edit queued message"
        } else {
            "Message is no longer queued."
        });
        if editable {
            panel = panel.child(
                row()
                    .gap(px(8.))
                    .flex_none()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Textarea::new(&v.input).text_size(scaled(14.))),
                    )
                    .child(
                        ui::button("save-queued", "Save", ui::Kind::Primary)
                            .on_click(cx.listener(|app, _, w, cx| app.dock_save(w, cx))),
                    ),
            );
        }
        panel.into_any_element()
    }
}
const ROSTER_PAD: f32 = 14.;
fn action(label: &'static str) -> ui::Control {
    ui::button(label, label, ui::Kind::Quiet).px(px(6.))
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
        assert_eq!(l.agents["a"].metadata(62500), "Working · model-a · 1m02s");
        l.runtime(&json!({"event":"subagent_usage","id":"a","size":100000,"used":1500,"cost":{"amount":0.401,"currency":"USD"}}));
        assert_eq!(l.agents["a"].usage(), "Context 1.5k of 100k · $0.401");
        l.agents.get_mut("a").unwrap().info["size"] = Value::Null;
        assert_eq!(l.agents["a"].usage(), "$0.401");
        l.runtime(&json!({"event":"subagent_state_changed","id":"a","status":"idle","generation":3,"model":null,"harness":"kit","outcome":"failed","generation_finished_at_unix_ms":5000,"generation_started_at_unix_ms":1000}));
        assert_eq!(l.agents["a"].metadata(80000), "Failed · kit · 4s");
        l.runtime(&json!({"event":"subagent_state_changed","id":"b","status":"working"}));
        assert_eq!(l.counts(), "1 working · 1 idle");
        l.runtime(&json!({"event":"subagent_state_changed","id":"a","status":"removed"}));
        assert_eq!(l.counts(), "1 working");
    }
    #[test]
    fn an_agent_can_be_stopped_only_while_its_harness_says_so() {
        let mut l = live();
        let update = |mut u: Value| {
            u["sessionUpdate"] = json!("subagent_update");
            u["sessionId"] = json!("a");
            json!({"kind":"update","data":{"sessionId":"main","update":u}})
        };
        l.event(&update(json!({"state":{"state":"running"}})));
        assert!(!l.agents["a"].cancel);
        l.event(&update(json!({"capabilities":{"cancel":{}}})));
        l.event(&update(json!({"title":"Review"})));
        assert!(l.agents["a"].cancel, "an unrelated update keeps it");
        l.agents.get_mut("a").unwrap().stopping = true;
        assert_eq!(l.agents["a"].status_label(), "Stopping…");
        l.event(&update(
            json!({"state":{"state":"idle","stopReason":"cancelled"},"capabilities":null}),
        ));
        let a = &l.agents["a"];
        assert!(!a.cancel && !a.stopping);
        assert_eq!(a.status_label(), "Stopped");
        l.event(&update(json!({"state":{"state":"running"}})));
        assert_eq!(l.agents["a"].status_label(), "Working");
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
        assert_eq!(super::running(&s).filter(|t| t.background()).count(), 1);
        assert!(!super::foreground(&s));
        s.state.event(&json!({"kind":"update","data":{"sessionId":"main","update":{"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"}}}));
        assert_eq!(super::running(&s).count(), 0);
    }
    #[test]
    fn approval_scope_names_the_widest_active_rule() {
        let h = json!({"executable":"kit","args":[]});
        let mut a = json!({"global":true,"harnesses":[]});
        assert_eq!(force(&a, &h), Some("global"));
        a["harnesses"] = json!(["[\"kit\",[]]"]);
        assert_eq!(force(&a, &h), Some("global"));
        a["global"] = json!(false);
        assert_eq!(force(&a, &h), Some("harness"));
        a["harnesses"] = json!([]);
        assert_eq!(force(&a, &h), None);
    }

    #[gpui_kit::test]
    fn a_subagent_is_opened_steered_and_left_like_a_session(cx: &mut gpui_kit::TestAppContext) {
        use super::*;
        use lifecycle::tests::{add, event, open};
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let (service, mut jobs) = Runtime::fake();
            app.service = Some(service);
            let key = add(app, "root", true, w, cx);
            app.catalog.active = Some(key.clone());
            let s = app.sessions.get_mut(&key).unwrap();
            s.wire["info"] = json!({"name":"kit"});
            s.wire["harness"] = json!({"executable":"kit","args":[],"cwd":"/work/root"});
            let wire = s.wire.clone();
            app.dock_connected(&key, &wire);
            for data in [
                json!({"event":"subagent_state_changed","id":"child","name":"Load","generation":1,"status":"working"}),
                json!({"event":"subagent_capabilities","id":"child","generation":1,"can_steer":true}),
            ] {
                event(app, "root", "runtime", data, w, cx);
            }
            app.open_agent("child", w, cx);
            assert_eq!(app.shown_agent().unwrap().name, "Load");
            assert!(app.parent_bar(cx).is_some());
            // Find and the page keys act on the conversation that is on screen.
            let page = app.dock.page.as_ref().unwrap().timeline.clone();
            app.run(palette::Command::Find, w, cx);
            assert!(app.dock_child_active(), "searching stays on the page");
            assert!(app.shown_timeline().unwrap() == page);

            let text = |app: &Kernel| app.dock.live[&key].agents["child"].draft.clone();
            let draft = EditorEvent::Draft("Also test holds".into());
            app.agent_event(&key, "child", &draft, w, cx);
            // Copying takes the reply of the agent on screen.
            let mut said = transcript::Turn::default();
            said.reply = "From the main agent".into();
            app.sessions.get_mut(&key).unwrap().state.turns.push(said);
            assert_eq!(app.last_reply(), None, "this agent has not replied");
            let mut said = transcript::Turn::default();
            said.reply = "From Load".into();
            let agents = &mut app.dock.live.get_mut(&key).unwrap().agents;
            agents.get_mut("child").unwrap().transcript.turns.push(said);
            assert_eq!(app.last_reply(), Some("From Load"));
            app.show(Panel::None, w, cx);
            assert_eq!(app.last_reply(), Some("From the main agent"));
            assert!(app.shown_agent().is_none());
            assert!(app.parent_bar(cx).is_none(), "the main agent has no parent");
            assert!(app.shown_timeline().unwrap() != page);
            assert_eq!(text(app), "Also test holds", "kept for the next visit");
            app.open_agent("child", w, cx);

            while jobs.try_recv().is_ok() {}
            let send = EditorEvent::Send {
                text: "Use 400 users".into(),
                blocks: vec![],
                steer: true,
                later: false,
            };
            app.agent_event(&key, "child", &send, w, cx);
            let mut steers = Vec::new();
            while let Ok(job) = jobs.try_recv() {
                if let runtime::Job::Call(_, _, args, _) = job
                    && args["method"] == "kit/subagent/steer"
                {
                    steers.push(args["params"].clone());
                }
            }
            assert_eq!(steers.len(), 1);
            assert_eq!(steers[0]["id"], "child");
            assert_eq!(steers[0]["prompt"], "Use 400 users");

            // It asks where it is being read, and its composer still belongs to it.
            let ask = json!({"requestId":"p","sessionId":"child","subject":{"command":"k6 run"},
                "options":[{"optionId":"no","kind":"reject_once","name":"Deny"}]});
            event(app, "root", "permission", ask, w, cx);
            assert!(app.question.is_some() && app.dock_child_active());
            assert_eq!(app.shown_agent().unwrap().asks, Some("Needs approval"));
            let page = app.dock.page.as_ref().unwrap().editor.clone();
            assert!(app.composer().unwrap() == page);

            // A message for an agent that has just finished returns to the draft.
            let done = json!({"event":"subagent_state_changed","id":"child","generation":1,"status":"idle"});
            event(app, "root", "runtime", done, w, cx);
            app.agent_event(&key, "child", &send, w, cx);
            assert!(text(app).starts_with("Use 400 users\n"));
        });

        // Esc closes the search first, and only then the page.
        app.update_in(cx, |app, w, cx| {
            app.question = None;
            let said = json!({"sessionId":"child","update":{"sessionUpdate":"agent_message_chunk",
                "messageId":"m","content":{"type":"text","text":"Holds expire on time."}}});
            event(app, "root", "update", said, w, cx);
        });
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            app.run(palette::Command::Find, w, cx);
            assert!(app.shown_timeline().unwrap().read(cx).finding(w, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        app.update_in(cx, |app, w, cx| {
            assert!(app.dock_child_active());
            assert!(!app.shown_timeline().unwrap().read(cx).finding(w, cx));
        });
        cx.simulate_keystrokes("escape");
        app.update(cx, |app, _| assert!(!app.dock_child_active()));
    }
}
