//! A harness may lock its session on disk. A second device resuming that
//! session subscribes to the existing process instead of starting a second one.
use super::*;
use crate::{acp::Backend, host};
use serde_json::json;
use std::{collections::VecDeque, time::Instant};

// Only the desktop app can create this viewer. Mesh client IDs must be UUIDs.
pub(super) const LOCAL: &str = "local";
const REPLAY_BYTES: usize = 16 * 1024 * 1024;

struct Viewer {
    alias: String,
    last_seen: Instant,
}

// Track activity independently of the bounded replay buffer. Other devices can
// show busy and waiting sessions without attaching or starting a harness.
#[derive(Default)]
struct Activity {
    working: bool,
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
                self.working = matches!(
                    data["update"]["state"].as_str(),
                    Some("running" | "requires_action")
                );
            }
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

    fn state(&self) -> Option<&'static str> {
        if !self.pending.is_empty() {
            Some("attention")
        } else {
            self.working.then_some("working")
        }
    }
}

struct Live {
    activity: Activity,
    launch: Value,
    wire: Option<Value>,
    viewers: HashMap<String, Viewer>,
    replay: VecDeque<(usize, Instant, Value)>,
    size: usize,
    truncated: bool,
}

impl Live {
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
        // unanswered permission. Rebuild those from the live snapshot.
        if self.truncated {
            replay.retain(|event| {
                !matches!(event["kind"].as_str(), Some("permission" | "elicitation"))
            });
            replay.extend(self.activity.pending.values().cloned());
            if self.activity.working {
                replay.push(json!({"kind":"turn-state", "data":{"active":true}}));
            }
        }
        for event in &mut replay {
            event["connectionId"] = json!(alias);
        }
        wire["meshReplay"] = Value::Array(replay);
        self.viewers.insert(
            client,
            Viewer {
                alias,
                last_seen: Instant::now(),
            },
        );
        Ok(wire)
    }

    fn remember(&mut self, event: &Value) {
        if let Some(wire) = &self.wire {
            self.activity.update(&wire["sessionId"], event);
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

#[derive(Default)]
pub(super) struct Sessions {
    #[cfg(unix)]
    proxy: Option<keeper::Proxy>,
    #[cfg(unix)]
    relay: Option<keeper::Relay>,
    backend: Backend,
    host: Mutex<Option<Arc<Node>>>,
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
                let state = live.activity.state()?;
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
                if let Some(existing) = live.values_mut().find(|s| {
                    s.launch == launch
                        && s.wire
                            .as_ref()
                            .is_some_and(|w| w["sessionId"] == args["sessionId"])
                }) {
                    return existing.subscribe(client, alias);
                }
            }
            if args["reattachOnly"] == true {
                return Err("Session is no longer running".into());
            }
            live.insert(
                id.clone(),
                Live {
                    activity: Activity::default(),
                    launch,
                    wire: None,
                    viewers: HashMap::from([(
                        client,
                        Viewer {
                            alias: alias.clone(),
                            last_seen: Instant::now(),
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
                session.wire = Some(wire.clone());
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
        let id = {
            let mut live = self.live.lock().unwrap();
            let (id, session) = live
                .iter_mut()
                .find(|(_, s)| s.viewers.get(&client).is_some_and(|v| v.alias == alias))
                .ok_or("Session is not attached on this device")?;
            let id = id.clone();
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
            if command == "acp_disconnect" {
                session.viewers.remove(&client);
                if !session.viewers.is_empty() {
                    return Ok(Value::Null);
                }
                live.remove(&id);
            }
            id
        };
        args["connectionId"] = json!(id);
        let request = args.get("requestId").cloned();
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
        if prompt && result.is_err() && self.backend.is_legacy(&id) {
            if let Some(session) = self.live.lock().unwrap().get_mut(&id) {
                if let Some(wire) = &session.wire {
                    session.remember(&json!({"kind":"update", "connectionId":id,
                        "data":{"sessionId":wire["sessionId"], "update":{"sessionUpdate":"state_update", "state":"idle"}}}));
                }
            }
        }
        if result.is_ok() && matches!(command, "acp_permission" | "acp_elicitation" | "acp_cancel")
        {
            self.backend.resolve_action(id, request);
        }
        result
    }

    pub fn attach_host(&self, node: Arc<Node>) {
        *self.host.lock().unwrap() = Some(node);
    }

    // A listener can disappear while the computer switches networks. Keep
    // its processes available for the same grace period as a lost client.
    pub fn detach_host(self: &Arc<Self>, node: &Arc<Node>) {
        let mut host = self.host.lock().unwrap();
        if host
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, node))
        {
            *host = None;
            let registry = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(120)).await;
                if let Some(registry) = registry.upgrade() {
                    let host = registry.host.lock().unwrap();
                    if host.is_none() {
                        registry.prune(None);
                    }
                }
            });
        }
    }

    pub fn leave(self: &Arc<Self>) {
        *self.host.lock().unwrap() = None;
        self.prune(None);
    }

    pub fn sweep(self: &Arc<Self>, routes: &Routes) {
        self.prune(Some(routes));
    }

    fn prune(self: &Arc<Self>, routes: Option<&Routes>) {
        #[cfg(unix)]
        if let Some(proxy) = &self.proxy {
            proxy.prune(routes.cloned());
            return;
        }
        self.live.lock().unwrap().retain(|id, session| {
            session.viewers.retain(|client, v| {
                if client == LOCAL {
                    return true;
                }
                let Some(routes) = routes else {
                    return false;
                };
                if routes.contains_key(client) {
                    v.last_seen = Instant::now();
                }
                v.last_seen.elapsed().as_secs() < 120
            });
            if !session.viewers.is_empty() {
                return true;
            }
            let sessions = self.clone();
            let id = id.clone();
            tokio::spawn(async move {
                let _ = crate::acp::disconnect(&sessions.backend, id).await;
            });
            false
        });
    }

    pub async fn shutdown(&self) {
        self.backend.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn management_is_local_and_never_replayed() {
        let sessions = Sessions::default();
        let mut live = Live {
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
        assert_eq!(replay.len(), 3);
        assert_eq!(replay[1]["data"]["requestId"], "waiting");
        assert_eq!(replay[2]["data"]["active"], true);
        assert!(replay.iter().all(|event| event["connectionId"] == "new"));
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
}
