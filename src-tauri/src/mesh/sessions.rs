//! A harness may lock its session on disk. A second device resuming that
//! session subscribes to the existing process instead of starting a second one.
use super::*;
use crate::{acp::Backend, host};
use serde_json::json;
use std::{collections::VecDeque, time::Instant};

// Only desktop IPC can create this viewer. Mesh client IDs must be UUIDs.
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
    pending: BTreeSet<String>,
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
                    self.pending.insert(request.into());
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
    replay: VecDeque<(usize, Value)>,
    size: usize,
    truncated: bool,
}

impl Live {
    fn subscribe(&mut self, client: String, alias: String) -> Response {
        let mut wire = self.wire.clone().ok_or("Session is still starting")?;
        wire["connectionId"] = json!(alias);
        let mut replay = Vec::new();
        if self.truncated {
            replay.push(json!({"kind":"error","data":{"message":"Only the latest part of this live session is available. Disconnect all viewers and resume for full history."}}));
        }
        replay.extend(self.replay.iter().map(|(_, event)| event.clone()));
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
        self.replay.push_back((size, event.clone()));
        while self.size > REPLAY_BYTES || self.replay.len() > 30000 {
            if let Some((bytes, _)) = self.replay.pop_front() {
                self.size -= bytes;
            }
            self.truncated = true;
        }
    }
}

#[derive(Default)]
pub(super) struct Sessions {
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

    pub fn start(emit: impl Fn(Vec<Value>) + Send + 'static) -> Arc<Self> {
        let sessions = Arc::new(Self::default());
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
                            "data":{"message":"Missed session updates. Disconnect and resume to refresh."}
                        })).collect()
                    }
                };
                let Some(sessions) = weak.upgrade() else {
                    break;
                };
                for (client, events) in sessions.distribute(batch) {
                    if client == LOCAL {
                        emit(events);
                    } else {
                        let host = sessions.host.lock().unwrap().clone();
                        if let Some(node) = host {
                            let _ = node.send(client, Body::Events(Value::Array(events))).await;
                        }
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
            if client != LOCAL && host.is_none() {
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
                for (_, event) in &session.replay {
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

    pub async fn dispatch(&self, client: String, command: &str, mut args: Value) -> Response {
        let Some(alias) = args["connectionId"].as_str().map(String::from) else {
            return host::dispatch(&self.backend, command, args).await;
        };
        if command == "acp_connect" {
            return self.connect(client, alias, args).await;
        }
        let id = {
            let mut live = self.live.lock().unwrap();
            let (id, session) = live
                .iter_mut()
                .find(|(_, s)| s.viewers.get(&client).is_some_and(|v| v.alias == alias))
                .ok_or("Session is not attached on this device")?;
            let id = id.clone();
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
        let result = host::dispatch(&self.backend, command, args).await;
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
