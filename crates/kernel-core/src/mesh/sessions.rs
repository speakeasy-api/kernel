//! A harness may lock its session on disk. A second device resuming that
//! session subscribes to the existing process instead of starting a second one.
use super::*;
use crate::{acp::Backend, host, lifecycle::record};
use serde_json::json;
use std::{collections::VecDeque, time::Instant};

// Only the desktop app can create this viewer. Mesh client IDs must be UUIDs.
pub(super) const LOCAL: &str = "local";
// Viewers read what the owner of a process can do from this. An owner that says
// nothing is older than v9.
#[cfg(unix)]
const PROTOCOL: u32 = keeper::HOST_PROTOCOL;
#[cfg(not(unix))]
const PROTOCOL: u32 = 9;
const REPLAY_BYTES: usize = 16 * 1024 * 1024;

const VIEWER_GRACE: Duration = Duration::from_secs(120);
const IDLE_GRACE: Duration = Duration::from_secs(120);

struct Viewer {
    reachable: bool,
    alias: String,
    last_seen: Instant,
}

// Track activity independently of the bounded replay buffer. Other devices can
// show busy and waiting sessions without attaching or starting a harness.
#[derive(Default)]
struct Activity {
    working: bool,
    /// Subagents that work, whether or not the main agent does.
    children: BTreeSet<String>,
    pending: BTreeMap<String, Value>,
}

impl Activity {
    fn update(&mut self, root: &Value, event: &Value) {
        let data = &event["data"];
        match event["kind"].as_str() {
            Some("update")
                if data["sessionId"] == *root
                    && data["update"]["sessionUpdate"] == "state_update" =>
            {
                match data["update"]["state"].as_str() {
                    Some("running" | "requires_action") => self.working = true,
                    Some("idle") => self.working = false,
                    _ => (),
                }
            }
            Some("update") if data["update"]["sessionUpdate"] == "subagent_update" => {
                self.child(
                    &data["update"]["sessionId"],
                    &data["update"]["state"]["state"],
                );
            }
            Some("runtime") if data["event"] == "subagent_state_changed" => {
                self.child(&data["id"], &data["status"]);
            }
            Some("turn-state") if data["error"].is_string() => self.working = false,
            Some("turn-state") if data["active"] == true => self.working = true,
            Some("permission" | "elicitation") => {
                if let Some(request) = data["requestId"].as_str() {
                    self.pending.insert(request.into(), event.clone());
                }
            }
            Some("action-resolved") => {
                if let Some(request) = data["requestId"].as_str() {
                    self.pending.remove(request);
                } else {
                    self.pending.clear();
                }
            }
            _ => {}
        }
    }

    fn child(&mut self, id: &Value, state: &Value) {
        let Some(id) = id.as_str() else { return };
        match state.as_str() {
            Some("running" | "requires_action" | "working" | "starting") => {
                self.children.insert(id.into());
            }
            Some(_) => {
                self.children.remove(id);
            }
            None => (),
        }
    }

    fn state(&self) -> Option<&'static str> {
        if !self.pending.is_empty() {
            Some("attention")
        } else {
            self.working.then_some("working")
        }
    }
}

struct Live {
    unattended_since: Option<Instant>,
    checking: bool,
    background: bool,
    activity: Activity,
    launch: Value,
    wire: Option<Value>,
    viewers: HashMap<String, Viewer>,
    replay: VecDeque<(usize, Instant, Value)>,
    size: usize,
    truncated: bool,
}

impl Live {
    fn state(&self) -> Option<&'static str> {
        self.activity
            .state()
            .or((self.background || !self.activity.children.is_empty()).then_some("working"))
    }

    fn log(&self, id: &str, event: &str, client: Option<&str>) {
        record(json!({"event":event, "connection":id, "viewer":client,
            "session":self.wire.as_ref().and_then(|w| w["sessionId"].as_str()),
            "activity":self.state().unwrap_or("idle")}));
    }

    // A viewer lease only controls event delivery. Start a separate clock once
    // the last viewer is gone AND the harness is no longer doing work.
    fn idle_expired(&mut self, now: Instant) -> bool {
        let working = self.activity.state().is_some() || !self.activity.children.is_empty();
        if !self.viewers.is_empty() || self.wire.is_none() || working {
            self.unattended_since = None;
            return false;
        }
        now.duration_since(*self.unattended_since.get_or_insert(now)) >= IDLE_GRACE
    }

    fn subscribe(&mut self, client: String, alias: String) -> Response {
        let mut wire = self.wire.clone().ok_or("Session is still starting")?;
        wire["connectionId"] = json!(alias);
        wire["meshReplayTruncated"] = json!(self.truncated);
        // Relative ages preserve turn and message timing across machines without
        // assuming their wall clocks are synchronized.
        let now = Instant::now();
        let mut replay: Vec<_> = self
            .replay
            .iter()
            .map(|(_, at, event)| {
                let mut event = event.clone();
                event["meshAgeMs"] = json!(now.duration_since(*at).as_millis() as u64);
                event
            })
            .collect();
        // Truncating the transcript must not hide a running turn or lose an
        // unanswered permission. Rebuild those from the live snapshot. An answered
        // one is followed by its answer, and viewers keep a record of both.
        if self.truncated {
            replay.retain(|event| {
                let request = event["data"]["requestId"].as_str();
                !matches!(event["kind"].as_str(), Some("permission" | "elicitation"))
                    || request.is_none_or(|id| !self.activity.pending.contains_key(id))
            });
            replay.extend(self.activity.pending.values().cloned());
            if self.activity.working {
                replay.push(json!({"kind":"turn-state", "data":{"active":true}}));
            }
        }
        for event in &mut replay {
            event["connectionId"] = json!(alias);
            name_decider(event, &client);
        }
        wire["meshReplay"] = Value::Array(replay);
        self.unattended_since = None;
        self.background = false;
        self.viewers.insert(
            client,
            Viewer {
                alias,
                last_seen: Instant::now(),
                reachable: true,
            },
        );
        Ok(wire)
    }

    fn remember(&mut self, event: &Value) {
        if let Some(wire) = &self.wire {
            self.activity.update(&wire["sessionId"], event);
            // A whole turn can start and finish between consecutive sweeps.
            if self.activity.state().is_some() {
                self.unattended_since = None;
            }
        }
        let size = serde_json::to_vec(event).map_or(0, |bytes| bytes.len());
        self.size += size;
        self.replay.push_back((size, Instant::now(), event.clone()));
        while self.size > REPLAY_BYTES || self.replay.len() > 30000 {
            if let Some((bytes, _, _)) = self.replay.pop_front() {
                self.size -= bytes;
            }
            self.truncated = true;
        }
    }
}

/// What was decided, for the record that each viewer keeps. The parent agent
/// answers its children through the desktop, so only that may name it.
/// `question` is the schema that was answered. Answers go to every viewer, so fields
/// marked as secret stay out. Without the schema nobody can tell, so none are sent.
fn decision(client: &str, command: &str, args: &Value, question: Option<&Value>) -> Value {
    let agent = client == LOCAL && args["by"] == "agent";
    let mut decision = json!({"by":if agent { "agent" } else { client }, "device":!agent});
    match command {
        "acp_permission" => {
            for key in ["optionId", "forceScope", "forceMinutes"] {
                decision[key] = args[key].clone();
            }
        }
        "acp_elicitation" => {
            let response = &args["response"];
            decision["action"] = response["action"].clone();
            if let Some(schema) = question.filter(|_| response["action"] == "accept") {
                decision["content"] = crate::elicitation::shareable(schema, &response["content"]);
            }
        }
        _ => {}
    }
    decision
}

/// Viewers learn whether they decided or another device did, but not which one.
/// A guest goes by name.
fn name_decider(event: &mut Value, client: &str) {
    if event["kind"] == "sender" {
        event["data"]["you"] = json!(event["data"]["client"] == client);
        event["data"]["client"].take();
    }
    if event["kind"] != "action-resolved" {
        return;
    }
    let Some(data) = event["data"].as_object_mut() else {
        return;
    };
    if data.remove("device") == Some(json!(true)) {
        let you = data["by"] == client;
        if let Some(name) = data["by"].as_str().and_then(guests::login) {
            let name = json!(name);
            data.insert("name".into(), name);
        }
        data["by"] = json!(if you { "you" } else { "device" });
    }
}

#[derive(Default)]
pub(super) struct Sessions {
    #[cfg(unix)]
    proxy: Option<keeper::Proxy>,
    #[cfg(unix)]
    relay: Option<keeper::Relay>,
    backend: Backend,
    host: Mutex<Option<Arc<Node>>>,
    last_sweep: Mutex<Option<Instant>>,
    live: Mutex<HashMap<String, Live>>,
}

fn launch(args: &Value) -> Value {
    json!([
        args["executable"],
        args["args"],
        args["cwd"],
        args["additionalDirectories"]
    ])
}

impl Sessions {
    #[cfg(unix)]
    pub(super) fn desktop_disconnected(&self) {
        self.backend.management_disconnected();
    }

    pub fn states(&self) -> BTreeMap<String, &'static str> {
        self.live
            .lock()
            .unwrap()
            .values()
            .filter_map(|live| {
                let state = live.state()?;
                let session_id = live.wire.as_ref()?["sessionId"].as_str()?;
                Some((session_id.into(), state))
            })
            .collect()
    }

    pub async fn status(&self) -> Response {
        #[cfg(unix)]
        if let Some(proxy) = &self.proxy {
            return proxy.call(keeper::Call::States).await;
        }
        Ok(json!(self.states()))
    }

    #[cfg(unix)]
    pub fn desktop(emit: impl Fn(Vec<Value>) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            proxy: Some(keeper::Proxy::start(weak.clone(), emit)),
            ..Self::default()
        })
    }

    pub async fn send_remote(&self, client: String, events: Vec<Value>) {
        let host = self.host.lock().unwrap().clone();
        if let Some(node) = host {
            if client.starts_with(guests::CLIENT) {
                node.guests.deliver(&client, events);
                return;
            }
            let _ = node.send(client, Body::Events(Value::Array(events))).await;
        }
    }

    pub fn start(emit: impl Fn(Vec<Value>) + Send + 'static) -> Arc<Self> {
        Self::default().listen(emit)
    }

    #[cfg(unix)]
    pub fn keeper(relay: keeper::Relay) -> Arc<Self> {
        Self {
            relay: Some(relay),
            ..Self::default()
        }
        .listen(|_| {})
    }

    fn listen(self, emit: impl Fn(Vec<Value>) + Send + 'static) -> Arc<Self> {
        let sessions = Arc::new(self);
        // The process owner must collect idle sessions even if the desktop
        // quits, the listener goes away, or a new desktop opens offline.
        // Normal route snapshots arrive every 15 seconds and take priority.
        let owner = Arc::downgrade(&sessions);
        tokio::spawn(async move {
            let period = Duration::from_secs(30);
            loop {
                tokio::time::sleep(period).await;
                let Some(owner) = owner.upgrade() else { break };
                let last = owner.last_sweep.lock().unwrap();
                if last.is_none_or(|at| at.elapsed() >= period) {
                    owner.prune(Some(&Routes::new()));
                }
            }
        });
        let mut events = host::events(&sessions.backend);
        let weak = Arc::downgrade(&sessions);
        tokio::spawn(async move {
            loop {
                let batch = match events.recv().await {
                    Ok(Value::Array(events)) => events,
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let Some(sessions) = weak.upgrade() else {
                            break;
                        };
                        let live = sessions.live.lock().unwrap();
                        live.keys().map(|id| json!({
                            "connectionId":id, "kind":"error",
                            "data":{"message":"Missed session updates. Close this session and reopen it to refresh."}
                        })).collect()
                    }
                };
                let Some(sessions) = weak.upgrade() else {
                    break;
                };
                for (client, events) in sessions.distribute(batch) {
                    #[cfg(unix)]
                    if let Some(relay) = &sessions.relay {
                        if !relay.send(client, events) {
                            sessions.desktop_disconnected();
                        }
                        continue;
                    }
                    if client == LOCAL {
                        emit(events);
                    } else {
                        sessions.send_remote(client, events).await;
                    }
                }
            }
        });
        sessions
    }

    fn distribute(&self, batch: Vec<Value>) -> HashMap<String, Vec<Value>> {
        let mut live = self.live.lock().unwrap();
        let mut deliveries = HashMap::<String, Vec<Value>>::new();
        for event in batch {
            let Some(id) = event["connectionId"].as_str() else {
                continue;
            };
            let Some(session) = live.get_mut(id) else {
                continue;
            };
            // Commands are never replayable transcript entries. Only the local
            // desktop may service them, even if the ACP session has mesh viewers.
            if event["kind"] == "management" {
                if let Some(viewer) = session.viewers.get(LOCAL) {
                    let mut command = event;
                    command["connectionId"] = json!(viewer.alias);
                    deliveries.entry(LOCAL.into()).or_default().push(command);
                } else if let Some(request) = event["data"]["requestId"].as_str() {
                    let _ = self.backend.management_reply(
                        id,
                        request,
                        Value::Null,
                        Some("Kernel desktop is unavailable".into()),
                    );
                }
                continue;
            }
            session.remember(&event);
            for (client, viewer) in &session.viewers {
                let mut copy = event.clone();
                copy["connectionId"] = json!(viewer.alias);
                name_decider(&mut copy, client);
                deliveries.entry(client.clone()).or_default().push(copy);
            }
            if event["kind"] == "exit" {
                live.remove(id);
            }
        }
        deliveries
    }

    async fn connect(&self, client: String, alias: String, mut args: Value) -> Response {
        let launch = launch(&args);
        let id = Uuid::new_v4().to_string();
        {
            // Registration and detach must take these locks in the same order:
            // a queued remote connect cannot outlive the mesh it arrived on.
            let host = self.host.lock().unwrap();
            #[cfg(unix)]
            let detached = self.relay.is_some();
            #[cfg(not(unix))]
            let detached = false;
            if !detached && client != LOCAL && host.is_none() {
                return Err("Hosting stopped".into());
            }
            let mut live = self.live.lock().unwrap();
            if args["attach"] == "resume" && args["sessionId"].is_string() {
                if let Some((existing_id, existing)) = live.iter_mut().find(|(_, s)| {
                    s.launch == launch
                        && s.wire
                            .as_ref()
                            .is_some_and(|w| w["sessionId"] == args["sessionId"])
                }) {
                    existing.log(existing_id, "viewer_reattached", Some(&client));
                    return existing.subscribe(client, alias);
                }
            }
            if args["reattachOnly"] == true {
                return Err("Session is no longer running".into());
            }
            record(json!({"event":"viewer_attached", "connection":id, "viewer":client}));
            live.insert(
                id.clone(),
                Live {
                    unattended_since: None,
                    checking: false,
                    background: false,
                    activity: Activity::default(),
                    launch,
                    wire: None,
                    viewers: HashMap::from([(
                        client,
                        Viewer {
                            alias: alias.clone(),
                            last_seen: Instant::now(),
                            reachable: true,
                        },
                    )]),
                    replay: VecDeque::new(),
                    size: 0,
                    truncated: false,
                },
            );
        }
        args["connectionId"] = json!(id);
        let result = host::dispatch(&self.backend, "acp_connect", args).await;
        let mut live = self.live.lock().unwrap();
        match result {
            Ok(mut wire) => {
                let session = live.get_mut(&id).ok_or("Agent exited while starting")?;
                // ACP can deliver updates before connect returns the root id.
                for (_, _, event) in &session.replay {
                    session.activity.update(&wire["sessionId"], event);
                }
                wire["hostProtocol"] = json!(PROTOCOL);
                session.wire = Some(wire.clone());
                session.log(&id, "session_started", None);
                wire["connectionId"] = json!(alias);
                Ok(wire)
            }
            Err(e) => {
                live.remove(&id);
                Err(e)
            }
        }
    }

    #[cfg(unix)]
    pub fn empty(&self) -> bool {
        self.live.lock().unwrap().is_empty()
    }

    fn running(&self) -> Value {
        let live = self.live.lock().unwrap();
        Value::Array(
            live.values()
                .filter_map(|s| {
                    s.viewers.get(LOCAL)?;
                    let wire = s.wire.as_ref()?;
                    Some(json!({
                        "sessionId": wire["sessionId"],
                        "executable": s.launch[0],
                        "args": s.launch[1],
                        "cwd": s.launch[2],
                        "additionalDirectories": s.launch[3]
                    }))
                })
                .collect(),
        )
    }

    pub async fn dispatch(&self, client: String, command: &str, args: Value) -> Response {
        // Stage before forwarding to a possibly older, already running keeper.
        // Only ordinary ACP links ever enter the keeper or its replay buffer.
        if command == "acp_request_with_files" {
            let args =
                tokio::task::spawn_blocking(move || attachments::stage(&crate::data_dir()?, args))
                    .await
                    .map_err(|e| e.to_string())??;
            return self.dispatch_session(client, "acp_request", args).await;
        }
        // Older keepers already answer this query, so it is not forwarded as a command.
        if client == LOCAL && command == "acp_states" {
            return self.status().await;
        }
        let deleted = if command == "acp_delete_session" && args.get("connectionId").is_none() {
            args["sessionId"].as_str().map(str::to_owned)
        } else {
            None
        };
        let reply = self.dispatch_session(client, command, args).await?;
        if let Some(id) = deleted {
            tokio::task::spawn_blocking(move || attachments::remove(&crate::data_dir()?, &id))
                .await
                .map_err(|e| e.to_string())??;
        }
        Ok(reply)
    }

    async fn dispatch_session(&self, client: String, command: &str, mut args: Value) -> Response {
        if client != LOCAL
            && (matches!(command, "acp_management_reply" | "acp_management_notify")
                || (command == "acp_connect" && !args["management"].is_null()))
        {
            return Err("Kernel session management is local only".into());
        }
        #[cfg(unix)]
        if let Some(proxy) = &self.proxy {
            if client != LOCAL && self.host.lock().unwrap().is_none() {
                return Err("Hosting stopped".into());
            }
            return proxy
                .call(keeper::Call::Dispatch(client, command.into(), args))
                .await;
        }
        if client == LOCAL && command == "acp_running" {
            return Ok(self.running());
        }
        let Some(alias) = args["connectionId"].as_str().map(String::from) else {
            return host::dispatch(&self.backend, command, args).await;
        };
        if command == "acp_connect" {
            return self.connect(client, alias, args).await;
        }
        let prompt = command == "acp_request" && args["method"] == "session/prompt";
        // Stopping one subagent settles only its own requests.
        let child_cancel;
        let id = {
            let mut live = self.live.lock().unwrap();
            let (id, session) = live
                .iter_mut()
                .find(|(_, s)| s.viewers.get(&client).is_some_and(|v| v.alias == alias))
                .ok_or("Session is not attached on this device")?;
            // How many other devices would lose the session.
            if command == "acp_viewers" {
                return Ok(json!(session.viewers.len() - 1));
            }
            let id = id.clone();
            // The agent only knows one user. Say whose message comes next.
            let sends = matches!(
                args["method"].as_str(),
                Some("session/prompt" | "session/inject" | "kernel/steer")
            );
            if let Some(name) = guests::login(&client).filter(|_| sends) {
                let sender = json!({"name":name, "client":client});
                let event = json!({"connectionId":id, "kind":"sender", "data":sender});
                if prompt && self.backend.is_legacy(&id) {
                    session.remember(&event);
                } else {
                    self.backend.push(event);
                }
            }
            // V1 has no turn-start notification or user echo. The initiating
            // viewer renders these optimistically; retain them for new viewers.
            if prompt && self.backend.is_legacy(&id) {
                let params = &args["params"];
                for update in [
                    json!({"sessionUpdate":"user_message", "messageId":Uuid::new_v4().to_string(), "content":params["prompt"]}),
                    json!({"sessionUpdate":"state_update", "state":"running"}),
                ] {
                    session.remember(&json!({"kind":"update", "connectionId":id,
                        "data":{"sessionId":params["sessionId"], "update":update}}));
                }
            }
            child_cancel = command == "acp_cancel"
                && session
                    .wire
                    .as_ref()
                    .is_some_and(|wire| wire["sessionId"] != args["sessionId"]);
            if command == "acp_cancel" && !child_cancel {
                session.log(&id, "cancel_requested", Some(&client));
            }
            if command == "acp_disconnect" {
                session.log(&id, "viewer_disconnected", Some(&client));
                session.viewers.remove(&client);
                if session.viewers.is_empty() {
                    live.remove(&id);
                } else if args["end"] != true {
                    return Ok(Value::Null);
                }
                // The other viewers learn that it ended from its exit event,
                // which also forgets the session.
            }
            id
        };
        args["connectionId"] = json!(id);
        let request = args.get("requestId").cloned();
        let question = request.as_ref().and_then(|request| {
            let live = self.live.lock().unwrap();
            let asked = live.get(&id)?.activity.pending.get(request.as_str()?)?;
            asked["data"].get("requestedSchema").cloned()
        });
        let decision = decision(&client, command, &args, question.as_ref());
        let configure = command == "acp_request" && args["method"] == "session/set_config_option";
        let result = host::dispatch(&self.backend, command, args).await;
        if configure {
            if let Some(options) = result.as_ref().ok().and_then(|v| v.get("configOptions")) {
                if let Some(wire) = self
                    .live
                    .lock()
                    .unwrap()
                    .get_mut(&id)
                    .and_then(|s| s.wire.as_mut())
                {
                    wire["configOptions"] = options.clone();
                }
            }
        }
        // V1 reports a failed turn only to the device that sent the prompt.
        // Remember why, or the others would show the turn as finished.
        let failed = result.as_ref().err();
        if let Some(error) = failed.filter(|_| prompt && self.backend.is_legacy(&id)) {
            if let Some(session) = self.live.lock().unwrap().get_mut(&id) {
                if let Some(wire) = &session.wire {
                    session.remember(&json!({"kind":"update", "connectionId":id,
                        "data":{"sessionId":wire["sessionId"], "update":{"sessionUpdate":"state_update", "state":"idle",
                            "stopReason":"error", "error":{"message":error}}}}));
                }
            }
        }
        if result.is_ok()
            && !child_cancel
            && matches!(command, "acp_permission" | "acp_elicitation" | "acp_cancel")
        {
            self.backend.resolve_action(id, request, decision);
        }
        // Tells it apart from only leaving a session that others still view.
        if command == "acp_disconnect" {
            return result.map(|_| json!({"ended":true}));
        }
        result
    }

    pub fn attach_host(&self, node: Arc<Node>) {
        *self.host.lock().unwrap() = Some(node);
    }

    pub fn detach_host(&self, node: &Arc<Node>) {
        let mut host = self.host.lock().unwrap();
        if host
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, node))
        {
            *host = None;
        }
    }

    pub fn leave(self: &Arc<Self>) {
        *self.host.lock().unwrap() = None;
        self.prune(None);
    }

    pub fn sweep(self: &Arc<Self>, routes: &Routes) {
        let mut last = self.last_sweep.lock().unwrap();
        *last = Some(Instant::now());
        self.prune(Some(routes));
    }

    fn prune(self: &Arc<Self>, routes: Option<&Routes>) {
        #[cfg(unix)]
        if let Some(proxy) = &self.proxy {
            proxy.prune(routes.cloned());
            return;
        }
        let now = Instant::now();
        self.live.lock().unwrap().retain(|id, session| {
            session.viewers.retain(|client, v| {
                if client == LOCAL {
                    return true;
                }
                let Some(routes) = routes else {
                    return false;
                };
                let reachable = routes.contains_key(client);
                if reachable != v.reachable {
                    v.reachable = reachable;
                    let event = if reachable {
                        "route_restored"
                    } else {
                        "route_lost"
                    };
                    record(json!({"event":event, "connection":id, "viewer":client}));
                }
                if reachable {
                    v.last_seen = now;
                }
                if now.duration_since(v.last_seen) < VIEWER_GRACE {
                    return true;
                }
                record(
                    json!({"event":"viewer_expired", "connection":id, "viewer":client,
                    "activity":session.activity.state().unwrap_or("idle")}),
                );
                false
            });
            // None is an explicit mesh leave. Never carry remote ownership
            // across memberships, or terminate a locally owned session.
            if !session.viewers.is_empty() {
                return true;
            }
            if routes.is_some() {
                let Some(wire) = &session.wire else {
                    return true;
                };
                if session.activity.state().is_some() {
                    return true;
                }
                // Kit may be between foreground turns while detached tools or
                // subagents run. Confirm settlement throughout the idle window.
                if wire["info"]["name"] == "kit"
                    && wire["capabilities"]["_meta"]["kit/session/status"].is_object()
                {
                    if !session.checking {
                        session.checking = true;
                        let sessions = self.clone();
                        let id = id.clone();
                        let root = wire["sessionId"].as_str().unwrap_or_default().to_owned();
                        tokio::spawn(async move {
                            sessions.check_idle(id, root).await;
                        });
                    }
                    return true;
                }
                if !session.idle_expired(now) {
                    return true;
                }
            }
            let reason = if routes.is_some() {
                "idle_expired"
            } else {
                "mesh_left"
            };
            session.log(id, reason, None);
            let sessions = self.clone();
            let id = id.clone();
            tokio::spawn(async move {
                let _ = crate::acp::disconnect(&sessions.backend, id).await;
            });
            false
        });
    }

    async fn check_idle(&self, id: String, root: String) {
        let settled = self.backend.settled(&id, &root).await;
        {
            // A viewer may have attached or a turn started during the request.
            let mut live = self.live.lock().unwrap();
            let Some(session) = live.get_mut(&id) else {
                return;
            };
            session.checking = false;
            if !session.viewers.is_empty() || session.activity.state().is_some() {
                return;
            }
            if let Some(settled) = settled {
                session.background = !settled;
                if settled {
                    // The agent knows best, even if a subagent never reported its end.
                    session.activity.children.clear();
                }
            }
            if settled != Some(true) {
                session.unattended_since = None;
                return;
            }
            if !session.idle_expired(Instant::now()) {
                return;
            }
            session.log(&id, "idle_expired", None);
            live.remove(&id);
        }
        let _ = crate::acp::disconnect(&self.backend, id).await;
    }

    pub async fn shutdown(&self) {
        self.backend.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_turn_outlives_its_viewer_and_reattaches_without_relaunch() {
        let sessions = Sessions::keeper(keeper::Relay::default());
        let mut args = super::super::tests::test_launch();
        let first = Uuid::new_v4().to_string();
        let replacement = Uuid::new_v4().to_string();
        sessions
            .dispatch(first.clone(), "acp_connect", args.clone())
            .await
            .unwrap();
        timeout(Duration::from_secs(3), async {
            while sessions.states().get("same") != Some(&"working") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let id = {
            let mut live = sessions.live.lock().unwrap();
            let (id, session) = live.iter_mut().next().unwrap();
            session.viewers.get_mut(&first).unwrap().last_seen -= VIEWER_GRACE;
            id.clone()
        };
        sessions.desktop_disconnected();
        let routes = Routes::from([(replacement.clone(), vec![replacement.clone()])]);
        sessions.sweep(&routes);
        sessions.sweep(&Routes::new());
        assert!(sessions.live.lock().unwrap()[&id].viewers.is_empty());
        assert_eq!(sessions.states()["same"], "working");
        args["attach"] = json!("resume");
        args["sessionId"] = json!("same");
        args["connectionId"] = json!("B");
        args["reattachOnly"] = json!(true);
        let wire = sessions
            .dispatch(replacement.clone(), "acp_connect", args)
            .await
            .unwrap();
        assert_eq!(wire["meshReplay"][0]["data"]["update"]["state"], "running");
        assert_eq!(
            sessions.live.lock().unwrap()[&id].viewers[&replacement].alias,
            "B"
        );
        sessions
            .dispatch(replacement, "acp_disconnect", json!({"connectionId":"B"}))
            .await
            .unwrap();
        assert!(sessions.empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kit_background_work_and_uncertain_status_prevent_collection() {
        let sessions = Sessions::keeper(keeper::Relay::default());
        let mut args = super::super::tests::test_launch();
        args["args"][1] = json!(
            r#"read line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"info":{"name":"kit"},"capabilities":{"_meta":{"kit/session/status":{}}}}}'
read line
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"same"}}'
for id in 3 4 5 6; do
  read line
  case "$line" in *kit/session/status*) ;; *) exit 1;; esac
  case "$id" in
    3) result='{"sessionId":"same","settled":false,"backgroundActive":true}';;
    4) result='{"sessionId":"wrong","settled":true}';;
    *) result='{"sessionId":"same","settled":true}';;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
while read line; do echo '{"jsonrpc":"2.0","id":7,"result":{}}'; done"#
        );
        sessions
            .dispatch("first".into(), "acp_connect", args)
            .await
            .unwrap();
        let id = {
            let mut live = sessions.live.lock().unwrap();
            let (id, session) = live.iter_mut().next().unwrap();
            session.viewers.clear();
            session.unattended_since = Some(Instant::now() - IDLE_GRACE);
            id.clone()
        };
        for attempt in 0..4 {
            sessions.sweep(&Routes::new());
            timeout(Duration::from_secs(2), async {
                while sessions
                    .live
                    .lock()
                    .unwrap()
                    .get(&id)
                    .is_some_and(|s| s.checking)
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            match attempt {
                0 | 1 => {
                    assert_eq!(sessions.states()["same"], "working");
                    assert!(sessions.live.lock().unwrap()[&id]
                        .unattended_since
                        .is_none());
                }
                2 => {
                    let mut live = sessions.live.lock().unwrap();
                    let session = live.get_mut(&id).unwrap();
                    assert!(session.unattended_since.is_some());
                    session.unattended_since = Some(Instant::now() - IDLE_GRACE);
                }
                _ => assert!(sessions.empty()),
            }
        }
    }

    #[test]
    fn a_working_subagent_keeps_an_unattended_session() {
        let mut live = Live {
            unattended_since: None,
            checking: false,
            background: false,
            activity: Activity::default(),
            launch: Value::Null,
            wire: Some(json!({"sessionId":"root"})),
            viewers: HashMap::new(),
            replay: VecDeque::new(),
            size: 0,
            truncated: false,
        };
        let child = |state| {
            json!({"kind":"update","data":{"sessionId":"root",
            "update":{"sessionUpdate":"subagent_update","sessionId":"child",
            "state":{"state":state}}}})
        };
        let now = Instant::now();
        live.remember(&child("running"));
        assert_eq!(live.state(), Some("working"));
        assert!(!live.idle_expired(now));
        assert!(!live.idle_expired(now + IDLE_GRACE));
        live.remember(&child("idle"));
        assert!(!live.idle_expired(now + IDLE_GRACE));
        assert!(live.idle_expired(now + IDLE_GRACE * 2));
    }

    #[tokio::test]
    async fn pending_action_and_new_turn_each_reset_unattended_idle_grace() {
        let sessions = Arc::new(Sessions::default());
        let mut live = Live {
            unattended_since: None,
            checking: false,
            background: false,
            activity: Activity::default(),
            launch: Value::Null,
            wire: Some(json!({"sessionId":"root"})),
            viewers: HashMap::new(),
            replay: VecDeque::new(),
            size: 0,
            truncated: false,
        };
        let now = Instant::now();
        assert!(!live.idle_expired(now));
        live.remember(&json!({"kind":"permission","data":{"requestId":"p"}}));
        assert!(!live.idle_expired(now + IDLE_GRACE));
        live.remember(&json!({"kind":"action-resolved","data":{"requestId":"p"}}));
        assert!(!live.idle_expired(now + IDLE_GRACE));
        // Even a background turn occurring entirely between sweeps resets the clock.
        for state in ["running", "idle"] {
            live.remember(&json!({"kind":"update","data":{"sessionId":"root",
                "update":{"sessionUpdate":"state_update","state":state}}}));
        }
        assert!(!live.idle_expired(now + 2 * IDLE_GRACE));
        assert!(live.idle_expired(now + 3 * IDLE_GRACE));
        live.unattended_since = Some(now - IDLE_GRACE);
        sessions.live.lock().unwrap().insert("id".into(), live);
        sessions.sweep(&Routes::new());
        assert!(sessions.live.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn management_is_local_and_never_replayed() {
        let sessions = Sessions::default();
        let mut live = Live {
            unattended_since: None,
            checking: false,
            background: false,
            activity: Activity::default(),
            launch: Value::Null,
            wire: Some(json!({"sessionId":"root"})),
            viewers: HashMap::new(),
            replay: VecDeque::new(),
            size: 0,
            truncated: false,
        };
        live.subscribe(LOCAL.into(), "desktop".into()).unwrap();
        live.subscribe("phone".into(), "remote".into()).unwrap();
        sessions.live.lock().unwrap().insert("id".into(), live);
        let deliveries = sessions.distribute(vec![json!({
            "connectionId":"id", "kind":"management", "data":{"requestId":"r"}
        })]);
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[LOCAL][0]["connectionId"], "desktop");
        assert!(sessions.live.lock().unwrap()["id"].replay.is_empty());
        for command in [
            "acp_connect",
            "acp_management_reply",
            "acp_management_notify",
        ] {
            let args = json!({"connectionId":"remote", "management":"manager"});
            let error = sessions
                .dispatch("phone".into(), command, args)
                .await
                .unwrap_err();
            assert!(error.contains("local only"));
        }
    }

    #[test]
    fn truncated_replay_keeps_live_turn_and_outstanding_actions_only() {
        let mut live = Live {
            unattended_since: None,
            checking: false,
            background: false,
            activity: Activity::default(),
            launch: Value::Null,
            wire: Some(json!({"sessionId":"root"})),
            viewers: HashMap::new(),
            replay: VecDeque::new(),
            size: 0,
            truncated: true,
        };
        live.remember(&json!({"kind":"turn-state","data":{"active":true}}));
        live.remember(&json!({"kind":"permission","data":{"requestId":"waiting"}}));
        live.replay.clear();
        live.remember(&json!({"kind":"elicitation","data":{"requestId":"done"}}));
        live.remember(&json!({"kind":"action-resolved","data":{"requestId":"done"}}));
        let wire = live.subscribe(LOCAL.into(), "new".into()).unwrap();
        let replay = wire["meshReplay"].as_array().unwrap();
        let ids: Vec<_> = replay.iter().map(|e| &e["data"]["requestId"]).collect();
        assert_eq!(
            ids,
            [
                &json!("done"),
                &json!("done"),
                &json!("waiting"),
                &Value::Null
            ]
        );
        assert_eq!(replay[3]["data"]["active"], true);
        assert!(replay.iter().all(|event| event["connectionId"] == "new"));
    }

    #[test]
    fn each_viewer_learns_who_decided_but_not_which_device() {
        let args = json!({"optionId":"once","forceScope":"session","by":"agent"});
        let mut mine = json!({"kind":"action-resolved","data":decision("phone", "acp_permission", &args, None)});
        let mut theirs = mine.clone();
        name_decider(&mut mine, "phone");
        name_decider(&mut theirs, LOCAL);
        // Only the desktop can speak for the parent agent.
        assert_eq!(mine["data"]["by"], "you");
        assert_eq!(
            theirs["data"],
            json!({"by":"device","optionId":"once","forceScope":"session","forceMinutes":null})
        );
        let args = json!({"response":{"action":"accept","content":{"q":"secret"}},"by":"agent"});
        let mut agent = json!({"kind":"action-resolved","data":decision(LOCAL, "acp_elicitation", &args, None)});
        name_decider(&mut agent, LOCAL);
        assert_eq!(agent["data"], json!({"by":"agent","action":"accept"}));
        // Every viewer learns the answers, except those marked as secret.
        let schema = json!({"properties":{"q":{"writeOnly":true},"port":{}}});
        let answer = |action: &str| {
            let args = json!({"response":{"action":action,"content":{"q":"secret","port":"1"}}});
            decision("phone", "acp_elicitation", &args, Some(&schema))
        };
        assert_eq!(answer("accept")["content"], json!({"port":"1"}));
        assert!(answer("decline").get("content").is_none());
        // A subagent that was stopped says nothing about a device.
        let mut stopped = json!({"kind":"action-resolved","data":{"withdrawn":"stopped"}});
        name_decider(&mut stopped, LOCAL);
        assert_eq!(stopped["data"], json!({"withdrawn":"stopped"}));
    }

    #[test]
    fn pending_actions_override_root_activity() {
        let mut activity = Activity::default();
        let root = json!("root");
        let update = |session: &str, state: &str| json!({"kind":"update","data":{"sessionId":session,"update":{"sessionUpdate":"state_update","state":state}}});
        let request = |kind: &str, id: &str| json!({"kind":kind,"data":{"requestId":id}});
        activity.update(&root, &update("root", "running"));
        activity.update(&root, &update("child", "idle"));
        assert_eq!(activity.state(), Some("working"));
        activity.update(&root, &request("permission", "a"));
        activity.update(&root, &request("elicitation", "b"));
        activity.update(&root, &request("action-resolved", "a"));
        assert_eq!(activity.state(), Some("attention"));
        activity.update(&root, &request("action-resolved", "b"));
        assert_eq!(activity.state(), Some("working"));
        activity.update(&root, &update("root", "idle"));
        assert_eq!(activity.state(), None);
    }

    #[test]
    fn a_session_whose_agents_still_work_is_not_ready() {
        let session = |state: &str| {
            json!({"kind":"update","data":{"sessionId":"root","update":{
            "sessionUpdate":"subagent_update","sessionId":"child","state":{"state":state}}}})
        };
        let runtime = |state: &str| {
            json!({"kind":"runtime","data":{
            "event":"subagent_state_changed","id":"other","status":state}})
        };
        let mut activity = Activity::default();
        let root = json!("root");
        activity.update(&root, &session("running"));
        activity.update(&root, &runtime("working"));
        assert_eq!(activity.state(), None, "the main agent itself is idle");
        activity.update(&root, &session("idle"));
        assert_eq!(activity.children.len(), 1);
        activity.update(&root, &runtime("completed"));
        assert!(activity.children.is_empty());
    }
}
