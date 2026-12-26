//! Newline-delimited ACP JSON-RPC. Negotiate once per child and expose a
//! common session contract regardless of the peer's protocol version.
#[path = "acp/approvals.rs"]
mod approvals;
#[path = "acp/management.rs"]
pub(crate) mod management;
#[path = "acp/v1.rs"]
mod v1;
use crate::lifecycle::record;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{broadcast, oneshot, Mutex as AsyncMutex},
};

struct Reply {
    tx: oneshot::Sender<Result<Value, String>>,
    steer_id: Option<String>,
}
type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;
const PROTOCOL_VERSION: u64 = 2;
// Resume replays whole transcripts, including attached media, in single frames.
const MAX_FRAME: usize = 64 * 1024 * 1024;
const MAX_ATTACHMENT: u64 = 10 * 1024 * 1024;
const MAX_STDERR_LINE: usize = 1024 * 1024;
const RUNTIME_MARKER: &[u8] = b"\x01kit-runtime\x01";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Methods the frontend may call, and whether they target the root session.
const SESSION_METHODS: &[&str] = &[
    "session/prompt",
    "session/inject",
    "session/replace_inject",
    "session/revoke_inject",
    "session/set_config_option",
    "kit/subagent/steer",
    "kit/compose/detach",
    "kit/background/cancel",
];
const CATALOG_METHODS: &[&str] = &["kit/files/search"];

/// Events from every connection leave in one batch per interval, so hundreds of
/// streaming sessions send the client a bounded number of messages.
const FLUSH_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Default)]
struct Outbox {
    queue: Mutex<Vec<Value>>,
    #[cfg(not(desktop))]
    local: Option<tokio::sync::mpsc::UnboundedSender<Value>>,
    remote: OnceLock<broadcast::Sender<Value>>,
}
impl Outbox {
    fn push(self: &Arc<Self>, event: Value) {
        #[cfg(not(desktop))]
        if let Some(local) = &self.local {
            let _ = local.send(event);
            return;
        }
        let mut queue = self.queue.lock().unwrap();
        queue.push(event);
        if queue.len() != 1 {
            return;
        }
        // Only the first event schedules a flush. No background waiter holds
        // onto a remote client's outbox after it disconnects.
        let outbox = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(FLUSH_INTERVAL).await;
            let batch = std::mem::take(&mut *outbox.queue.lock().unwrap());
            if let Some(remote) = outbox.remote.get() {
                let _ = remote.send(Value::Array(batch));
            }
        });
    }
}

/// Every live session is its own agent process, keyed by connection ID.
#[derive(Default)]
pub struct Backend {
    approvals: approvals::Approvals,
    connections: Arc<Mutex<HashMap<String, Arc<Connection>>>>,
    closing: AtomicBool,
    outbox: Arc<Outbox>,
}
impl Backend {
    /// Native consumers need ordered delivery before prompt completion, without
    /// remote batching delays or an intermediate JSON serialization.
    #[cfg(not(desktop))]
    pub fn native(events: tokio::sync::mpsc::UnboundedSender<Value>) -> Self {
        Self {
            outbox: Arc::new(Outbox {
                local: Some(events),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
    pub async fn shutdown(&self) {
        record(json!({"event":"backend_shutdown"}));
        self.closing.store(true, Ordering::SeqCst);
        let all: Vec<_> = self
            .connections
            .lock()
            .unwrap()
            .drain()
            .map(|(_, c)| c)
            .collect();
        let stops: Vec<_> = all
            .into_iter()
            .map(|c| tokio::spawn(async move { c.stop_and_wait().await }))
            .collect();
        for stop in stops {
            let _ = stop.await;
        }
    }
    fn get(&self, id: &str) -> Result<Arc<Connection>, String> {
        self.connections
            .lock()
            .unwrap()
            .get(id)
            .filter(|c| !c.closed.load(Ordering::SeqCst))
            .cloned()
            .ok_or_else(|| "Connection is closed or unknown. Reconnect to the agent.".into())
    }
    pub fn is_legacy(&self, id: &str) -> bool {
        self.get(id).is_ok_and(|c| c.legacy().is_some())
    }
    // Internal read-only probe. Do not expose private methods through the
    // viewer request allowlist. A timed out or malformed reply is not idle.
    pub async fn settled(&self, id: &str, session: &str) -> Option<bool> {
        let c = self.get(id).ok()?;
        let status = c
            .request(
                "kit/session/status",
                json!({"sessionId":session}),
                Some(Duration::from_secs(5)),
            )
            .await
            .ok()?;
        if status["sessionId"] != session {
            return None;
        }
        status["settled"].as_bool()
    }
    /// Tell every viewer that a request is over. `decision` says how and by whom.
    /// Without a request, all of them are.
    pub fn resolve_action(&self, id: String, request: Option<Value>, mut decision: Value) {
        decision["requestId"] = json!(request);
        self.outbox
            .push(json!({"connectionId":id,"kind":"action-resolved","data":decision}));
    }
    pub fn push(&self, event: Value) {
        self.outbox.push(event);
    }
    pub fn events(&self) -> broadcast::Receiver<Value> {
        self.outbox
            .remote
            .get_or_init(|| broadcast::channel(64).0)
            .subscribe()
    }
}
struct Permission {
    session: Value,
    allow_once: Option<String>,
    rpc_id: Value,
    options: Vec<String>,
}
struct Negotiated {
    legacy: Option<v1::Adapter>,
    session: Value,
    kit: bool,
}

struct Connection {
    harness_key: String,
    approvals: OnceLock<approvals::Approvals>,
    cwd: String,
    seen_permission: AtomicBool,
    id: String,
    stdin: AsyncMutex<ChildStdin>,
    pending: Mutex<HashMap<u64, Reply>>,
    session_updates: AtomicU64,
    permissions: Mutex<HashMap<String, Permission>>,
    // Session that asked, and the JSON-RPC ID to answer.
    elicitations: Mutex<HashMap<String, (Value, Value)>>,
    session: Mutex<Option<String>>,
    // Subagent sessions, and whether each can be stopped by itself right now.
    children: Mutex<HashMap<String, bool>>,
    protocol: OnceLock<Negotiated>,
    management: OnceLock<management::Server>,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    closed: AtomicBool,
    terminated: AtomicBool,
    sequence: AtomicU64,
    emit: Emit,
}
impl Connection {
    fn legacy(&self) -> Option<&v1::Adapter> {
        self.protocol.get()?.legacy.as_ref()
    }

    fn finish(&self, message: String) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(server) = self.management.get() {
            server.stop();
        }
        for (_, reply) in self.pending.lock().unwrap().drain() {
            let _ = reply.tx.send(Err(message.clone()));
        }
        self.permissions.lock().unwrap().clear();
        self.elicitations.lock().unwrap().clear();
        (self.emit)("exit", json!({"message":message}));
    }
    fn stop(&self) {
        self.finish("Agent disconnected".into());
        if let Some(tx) = self.shutdown.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }
    async fn stop_and_wait(&self) {
        let session = self.session.lock().unwrap().clone();
        if let (false, Some(session)) = (self.closed.load(Ordering::SeqCst), session) {
            let _ = self.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}})).await;
            let _ = self.cancel_permissions().await;
            let _ = self.cancel_elicitations().await;
            if self
                .protocol
                .get()
                .is_some_and(|p| p.session["close"].is_object())
            {
                if let Err(error) = self
                    .request(
                        "session/close",
                        json!({"sessionId":session}),
                        Some(Duration::from_secs(3)),
                    )
                    .await
                {
                    if !error.contains("-32601") {
                        (self.emit)(
                            "error",
                            json!({"message":format!("Agent session close failed; session durability is not confirmed: {error}")}),
                        );
                    }
                }
            }
        }
        self.stop();
        while !self.terminated.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    fn validate_session(&self, session: &str) -> Result<(), String> {
        if self.session.lock().unwrap().as_deref() == Some(session) {
            Ok(())
        } else {
            Err("Unknown session for this connection".into())
        }
    }
    fn knows_session(&self, session: &str) -> bool {
        self.validate_session(session).is_ok()
            || self.children.lock().unwrap().contains_key(session)
    }
    async fn send(&self, value: Value) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("Agent connection is closed".into());
        }
        let mut bytes = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        tokio::time::timeout(Duration::from_secs(10), async {
            stdin.write_all(&bytes).await?;
            stdin.flush().await
        })
        .await
        .map_err(|_| "Agent stdin write timed out".to_string())?
        .map_err(|e| e.to_string())
    }
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        self.tracked_request(method, params, timeout, None).await
    }

    async fn tracked_request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
        steer_id: Option<String>,
    ) -> Result<Value, String> {
        let id = self.sequence.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            if self.closed.load(Ordering::SeqCst) {
                return Err("Agent connection is closed".into());
            }
            if steer_id.is_some() && pending.values().any(|r| r.steer_id == steer_id) {
                return Err("Duplicate pending steer".into());
            }
            pending.insert(id, Reply { tx, steer_id });
        }
        if let Err(e) = self
            .send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await
        {
            self.pending.lock().unwrap().remove(&id);
            self.stop();
            return Err(e);
        }
        let result = if let Some(duration) = timeout {
            match tokio::time::timeout(duration, rx).await {
                Ok(result) => result,
                Err(_) => {
                    self.pending.lock().unwrap().remove(&id);
                    return Err(format!("{method} timed out"));
                }
            }
        } else {
            rx.await
        };
        self.pending.lock().unwrap().remove(&id);
        result.map_err(|_| "Agent connection ended".to_string())?
    }
    async fn message(&self, value: Value) -> Result<(), String> {
        if value["jsonrpc"] != "2.0" {
            return Err("Agent sent invalid JSON-RPC".into());
        }
        if let Some(method) = value["method"].as_str() {
            let params = &value["params"];
            if let Some(id) = value.get("id") {
                return self.agent_request(method, id, params).await;
            }
            match method {
                "session/update" => {
                    if params["update"]["sessionUpdate"] == "subagent_update" {
                        let update = &params["update"];
                        if let Some(child) = update["sessionId"].as_str() {
                            let mut children = self.children.lock().unwrap();
                            let cancel = children.entry(child.to_owned()).or_default();
                            // Each report replaces the last one. Without it nothing changed.
                            if let Some(capabilities) = update.get("capabilities") {
                                *cancel = capabilities["cancel"].is_object();
                            }
                        }
                    }
                    let mut event = params.clone();
                    if let Some(adapter) = self.legacy() {
                        if !event["update"].is_object() {
                            return Err("Invalid session update".into());
                        }
                        adapter.update(&mut event);
                    }
                    self.session_updates.fetch_add(1, Ordering::Relaxed);
                    (self.emit)("update", event);
                }
                "kit/turn/state" => (self.emit)("turn-state", params.clone()),
                "$/cancel_request" => self.withdraw(&params["requestId"]).await?,
                "elicitation/complete" => (self.emit)("elicitation-complete", params.clone()),
                _ => {}
            }
        } else if let Some(id) = value["id"].as_u64() {
            if let Some(Reply { tx, .. }) = self.pending.lock().unwrap().remove(&id) {
                let result = if let Some(error) = value.get("error") {
                    Err(crate::auth::describe(error))
                } else if let Some(result) = value.get("result") {
                    Ok(result.clone())
                } else {
                    Err("Invalid JSON-RPC response".into())
                };
                let _ = tx.send(result);
            }
        }
        Ok(())
    }
    async fn agent_request(&self, method: &str, id: &Value, params: &Value) -> Result<(), String> {
        match method {
            "session/request_permission" => {
                let valid_session = params["sessionId"]
                    .as_str()
                    .is_some_and(|s| self.knows_session(s));
                let options: Vec<String> = params["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|o| o["optionId"].as_str().map(str::to_owned))
                    .collect();
                if !valid_session || options.is_empty() {
                    return self.send(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}})).await;
                }
                let allow_once = approvals::allow_once(&params["options"]);
                if let Some(scope) = self.approvals.get().and_then(|policy| policy.approving(self)) {
                    if let Some(option) = allow_once {
                        self.permission_reply(id, Some(option)).await?;
                        let title = params["title"].as_str()
                            .or_else(|| params["toolCall"]["title"].as_str())
                            .or_else(|| params["subject"]["command"].as_str())
                            .unwrap_or("Requested action");
                        let call_id = params["subject"]["toolCall"]["toolCallId"].as_str()
                            .or_else(|| params["toolCall"]["toolCallId"].as_str());
                        (self.emit)("permission-auto", json!({
                            "sessionId": params["sessionId"], "title": title, "toolCallId": call_id, "scope": scope,
                        }));
                        return Ok(());
                    }
                }
                let request_id = uuid::Uuid::new_v4().to_string();
                self.permissions.lock().unwrap().insert(
                    request_id.clone(),
                    Permission {
                        session: params["sessionId"].clone(),
                        allow_once: allow_once.map(String::from),
                        rpc_id: id.clone(),
                        options,
                    },
                );
                let mut event = params.clone();
                if self.legacy().is_some() && event["toolCall"].is_object() {
                    event["title"] = event["toolCall"]["title"].clone();
                    event["subject"] = json!({"type":"tool_call", "toolCall":event["toolCall"]});
                }
                event["requestId"] = json!(request_id);
                (self.emit)("permission", event);
                Ok(())
            }
            "elicitation/create" if params["mode"] == "form" => {
                let request_id = uuid::Uuid::new_v4().to_string();
                self.elicitations
                    .lock()
                    .unwrap()
                    .insert(request_id.clone(), (params["sessionId"].clone(), id.clone()));
                let mut event = params.clone();
                event["requestId"] = json!(request_id);
                (self.emit)("elicitation", event);
                Ok(())
            }
            // URL elicitation is not advertised, so decline rather than stall the turn.
            "elicitation/create" => {
                self.send(json!({"jsonrpc":"2.0","id":id,"result":{"action":"cancel"}}))
                    .await
            }
            _ => {
                self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Client method not supported; filesystem and terminal capabilities are disabled"}})).await
            }
        }
    }
    async fn elicitation(&self, request_id: &str, response: Value) -> Result<(), String> {
        let (_, rpc_id) = self
            .elicitations
            .lock()
            .unwrap()
            .remove(request_id)
            .ok_or("Question is expired or unknown")?;
        self.send(json!({"jsonrpc":"2.0","id":rpc_id,"result":response}))
            .await
    }
    async fn cancel_elicitations(&self) -> Result<(), String> {
        let ids: Vec<_> = self.elicitations.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.drop_request(&id).await?;
        }
        Ok(())
    }
    /// Tell the agent that nobody answers this request. Returns whether it was still
    /// open: an answer can settle it at any moment, which is no error here.
    async fn drop_request(&self, id: &str) -> Result<bool, String> {
        let permission = self.permissions.lock().unwrap().remove(id);
        if let Some(permission) = permission {
            self.permission_reply(&permission.rpc_id, None).await?;
            return Ok(true);
        }
        let question = self.elicitations.lock().unwrap().remove(id);
        let Some((_, rpc_id)) = question else {
            return Ok(false);
        };
        self.send(json!({"jsonrpc":"2.0","id":rpc_id,"result":{"action":"cancel"}}))
            .await?;
        Ok(true)
    }
    async fn permission(
        &self,
        request_id: &str,
        option_id: Option<String>,
        // The scope to approve from now on, and for how many minutes.
        force: Option<(&str, Option<u64>)>,
    ) -> Result<(), String> {
        let permission = {
            let mut permissions = self.permissions.lock().unwrap();
            let permission = permissions
                .get(request_id)
                .ok_or("Permission request is expired or unknown")?;
            if option_id
                .as_ref()
                .is_some_and(|id| !permission.options.contains(id))
            {
                return Err("Unknown permission option; nothing was approved".into());
            }
            if let Some((scope, minutes)) = force {
                if !matches!(scope, "session" | "harness")
                    || option_id.is_none()
                    || option_id != permission.allow_once
                {
                    return Err("Force approval requires a single one-time allow option".into());
                }
                self.approvals
                    .get()
                    .ok_or("No approval policy for this connection")?
                    .set(scope, true, Some(self), None, minutes)?;
            }
            permissions.remove(request_id).unwrap()
        };
        self.permission_reply(&permission.rpc_id, option_id.as_deref())
            .await
    }
    async fn permission_reply(
        &self,
        rpc_id: &Value,
        option_id: Option<&str>,
    ) -> Result<(), String> {
        let outcome = match option_id {
            Some(id) => json!({"outcome":"selected","optionId":id}),
            None => json!({"outcome":"cancelled"}),
        };
        self.send(json!({"jsonrpc":"2.0","id":rpc_id,"result":{"outcome":outcome}}))
            .await
    }
    // Stops one subagent. Requests from the parent and its other subagents stay open.
    async fn cancel_child(&self, child: &str) -> Result<(), String> {
        self.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":child}}))
            .await?;
        let asked = |session: &Value| session == child;
        let questions: Vec<_> = self
            .elicitations
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, (session, _))| asked(session))
            .map(|(id, _)| id.clone())
            .collect();
        let permissions: Vec<_> = self
            .permissions
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, permission)| asked(&permission.session))
            .map(|(id, _)| id.clone())
            .collect();
        for id in questions.iter().chain(&permissions) {
            if self.drop_request(id).await? {
                (self.emit)(
                    "action-resolved",
                    json!({"requestId":id, "withdrawn":"stopped"}),
                );
            }
        }
        Ok(())
    }
    /// The agent no longer waits for an answer. Take the request off every screen,
    /// or the user could still seem to decide it.
    async fn withdraw(&self, rpc_id: &Value) -> Result<(), String> {
        let permission = self
            .permissions
            .lock()
            .unwrap()
            .iter()
            .find(|(_, permission)| permission.rpc_id == *rpc_id)
            .map(|(id, _)| id.clone());
        let question = self
            .elicitations
            .lock()
            .unwrap()
            .iter()
            .find(|(_, (_, rpc))| rpc == rpc_id)
            .map(|(id, _)| id.clone());
        let Some(id) = permission.or(question) else {
            return Ok(());
        };
        if self.drop_request(&id).await? {
            (self.emit)(
                "action-resolved",
                json!({"requestId":id, "withdrawn":"agent"}),
            );
        }
        Ok(())
    }
    async fn cancel_permissions(&self) -> Result<(), String> {
        let ids: Vec<_> = self.permissions.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.drop_request(&id).await?;
        }
        Ok(())
    }
}

/// Kit multiplexes private runtime events onto stderr; anything else is diagnostics.
fn stderr_line(line: &[u8], tail: &Mutex<Vec<u8>>, emit: &Emit) {
    if let Some(event) = line
        .strip_prefix(RUNTIME_MARKER)
        .and_then(|payload| serde_json::from_slice::<Value>(payload).ok())
    {
        emit("runtime", event);
        return;
    }
    let mut tail = tail.lock().unwrap();
    tail.extend_from_slice(line);
    let excess = tail.len().saturating_sub(8192);
    tail.drain(..excess);
}

fn spawn(
    id: String,
    executable: &str,
    args: &[String],
    cwd: &str,
    emit: Emit,
) -> Result<Arc<Connection>, String> {
    if !std::path::Path::new(cwd).is_absolute() || !std::path::Path::new(cwd).is_dir() {
        return Err("Choose an existing absolute workspace directory".into());
    }
    let mut command = Command::new(executable);
    #[cfg(unix)]
    command.process_group(0);
    let path = crate::discovery::path_for(executable);
    if std::env::var_os("CLAUDE_CODE_EXECUTABLE").is_none() {
        if let Some(cli) = crate::discovery::claude_for_adapter(executable, &path) {
            command.env("CLAUDE_CODE_EXECUTABLE", cli);
        }
    }
    let mut child = command
        .env("PATH", path)
        .args(args)
        .current_dir(cwd)
        .env("KIT_RUNTIME_EVENTS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            format!("Cannot launch {executable}: {e}. Check the executable path and arguments.")
        })?;
    let pid = child.id();
    record(json!({"event":"agent_started", "connection":id, "pid":pid}));
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let c = Arc::new(Connection {
        harness_key: json!([executable, args]).to_string(),
        approvals: OnceLock::new(),
        cwd: cwd.to_owned(),
        seen_permission: AtomicBool::new(false),
        id,
        stdin: AsyncMutex::new(child.stdin.take().unwrap()),
        pending: Mutex::new(HashMap::new()),
        session_updates: AtomicU64::new(0),
        permissions: Mutex::new(HashMap::new()),
        elicitations: Mutex::new(HashMap::new()),
        session: Mutex::new(None),
        children: Mutex::new(HashMap::new()),
        protocol: OnceLock::new(),
        management: OnceLock::new(),
        shutdown: Mutex::new(Some(shutdown_tx)),
        closed: AtomicBool::new(false),
        terminated: AtomicBool::new(false),
        sequence: AtomicU64::new(1),
        emit: emit.clone(),
    });
    let diagnostics = Arc::new(Mutex::new(Vec::<u8>::new()));
    let tail = diagnostics.clone();
    let stderr_emit = emit;
    let stderr_task = tokio::spawn(async move {
        let mut bytes = [0; 2048];
        let mut line = Vec::new();
        while let Ok(n) = stderr.read(&mut bytes).await {
            if n == 0 {
                break;
            }
            for chunk in bytes[..n].split_inclusive(|byte| *byte == b'\n') {
                line.extend_from_slice(chunk);
                let complete = chunk.ends_with(b"\n");
                if complete || line.len() > MAX_STDERR_LINE {
                    stderr_line(&line, &tail, &stderr_emit);
                    line.clear();
                }
            }
        }
        if !line.is_empty() {
            stderr_line(&line, &tail, &stderr_emit);
        }
    });
    let reader_c = c.clone();
    let reader_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        loop {
            // Limit each frame before allocation: stdout is untrusted protocol input.
            let mut bytes = Vec::new();
            let result = (&mut reader)
                .take((MAX_FRAME + 1) as u64)
                .read_until(b'\n', &mut bytes)
                .await;
            let error = match result {
                Ok(0) => Some("Agent closed protocol stdout".to_string()),
                Ok(_) if bytes.len() > MAX_FRAME => {
                    Some("Agent protocol frame exceeded 8 MiB".into())
                }
                Ok(_) => match serde_json::from_slice(&bytes) {
                    Ok(value) => reader_c.message(value).await.err(),
                    Err(e) => Some(format!(
                        "Invalid ACP stdout (only JSON-RPC is allowed): {e}"
                    )),
                },
                Err(e) => Some(format!("Reading ACP stdout failed: {e}")),
            };
            if let Some(message) = error {
                record(json!({"event":"protocol_closed", "connection":reader_c.id}));
                (reader_c.emit)("error", json!({"message":message}));
                reader_c.stop();
                break;
            }
        }
    });
    let process_c = c.clone();
    tokio::spawn(async move {
        let (exit, reason) = tokio::select! {
            status = child.wait() => (status, "exited"),
            _ = shutdown_rx => {
                // EOF lets agents flush transcripts and release durable-session locks.
                let _ = process_c.stdin.lock().await.shutdown().await;
                match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
                    Ok(status) => (status, "disconnected"),
                    Err(_) => {
                        let _ = child.start_kill();
                        (child.wait().await, "forced_shutdown")
                    }
                }
            }
        };
        #[cfg(unix)]
        if let Some(pid) = pid {
            // The child has its own process group; terminate any descendants too.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        let status = exit
            .map(|s| s.to_string())
            .unwrap_or_else(|e| e.to_string());
        record(
            json!({"event":"agent_exited", "connection":process_c.id, "pid":pid,
            "reason":reason, "status":status}),
        );
        let status = if reason == "exited" {
            status.as_str()
        } else {
            "disconnected"
        };
        process_c.terminated.store(true, Ordering::SeqCst);
        reader_task.abort();
        stderr_task.abort();
        let tail = String::from_utf8_lossy(&diagnostics.lock().unwrap()).to_string();
        let message = if tail.is_empty() {
            format!("Agent exited: {status}")
        } else {
            format!("Agent exited: {status}\nStderr (last 8 KiB): {tail}")
        };
        if process_c.closed.load(Ordering::SeqCst) && !tail.is_empty() {
            (process_c.emit)("error", json!({"message":message}));
        } else {
            process_c.finish(message);
        }
    });
    Ok(c)
}

/// What `acp_connect` should attach to once the agent is initialized.
#[derive(serde::Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Attach {
    New,
    Resume,
    Fork,
    Rewind(String),
}

#[allow(clippy::too_many_arguments)]
pub async fn connect(
    state: &Backend,
    executable: String,
    args: Vec<String>,
    cwd: String,
    attach: Attach,
    session_id: Option<String>,
    additional_directories: Vec<String>,
    connection_id: String,
    management: Option<management::Role>,
) -> Result<Value, String> {
    // The frontend names the connection so it can route replayed updates that
    // arrive before this command returns.
    let connections = Arc::downgrade(&state.connections);
    let outbox = state.outbox.clone();
    let event_id = connection_id.clone();
    let emit: Emit = Arc::new(move |kind, data| {
        if kind == "exit" {
            if let Some(connections) = connections.upgrade() {
                connections.lock().unwrap().remove(&event_id);
            }
        }
        outbox.push(json!({"connectionId":event_id,"kind":kind,"data":data}));
    });
    // Reserve and register atomically: concurrent requests must never replace
    // a live process or launch one after the client has disconnected.
    let c = {
        let mut connections = state.connections.lock().unwrap();
        if state.closing.load(Ordering::SeqCst) {
            return Err("Backend is shutting down".into());
        }
        if connection_id.is_empty() || connections.contains_key(&connection_id) {
            return Err("Connection ID is missing or already in use".into());
        }
        let c = spawn(connection_id.clone(), &executable, &args, &cwd, emit)?;
        state.approvals.register(&c);
        connections.insert(connection_id, c.clone());
        c
    };
    let result = async {
        if let Some(role) = management {
            let server = management::Server::start(role, c.emit.clone())
                .await
                .map_err(|e| format!("Cannot start Kernel management: {e}"))?;
            c.management
                .set(server)
                .map_err(|_| "Session management is already running")?;
        }
        initialize(&c, &cwd, attach, session_id, &additional_directories).await
    }
    .await;
    if result.is_err() {
        c.stop();
    }
    result
}
async fn handshake(c: &Connection) -> Result<Value, String> {
    let info = json!({"name":"kernel","title":"Kernel","version":env!("CARGO_PKG_VERSION")});
    let offered = c
        .request(
            "initialize",
            json!({
                "protocolVersion":PROTOCOL_VERSION, "info":info,
                "capabilities":{"elicitation":{"form":{}}}
            }),
            Some(REQUEST_TIMEOUT),
        )
        .await;
    // Most v1 agents negotiate down. Strict decoders can instead reject the
    // v2 field names with JSON-RPC Invalid params. Retry only that error.
    let mut init = match offered {
        Err(error)
            if error
                .strip_prefix("Agent error: ")
                .and_then(|json| serde_json::from_str::<Value>(json).ok())
                .is_some_and(|err| err["code"] == -32602) =>
        {
            c.request(
                "initialize",
                json!({
                    "protocolVersion":1, "clientInfo":info, "clientCapabilities":{}
                }),
                Some(REQUEST_TIMEOUT),
            )
            .await?
        }
        other => other?,
    };
    let legacy = match init["protocolVersion"].as_u64() {
        Some(1) => Some(v1::Adapter::negotiate(&mut init)),
        Some(PROTOCOL_VERSION) => {
            // Resume, list and close are baseline methods in v2.
            if !init["capabilities"].is_object() {
                init["capabilities"] = json!({});
            }
            let session = &mut init["capabilities"]["session"];
            if !session.is_object() {
                *session = json!({});
            }
            for key in ["resume", "list", "close"] {
                session[key] = json!({});
            }
            None
        }
        _ => return Err("Agent did not negotiate ACP protocol version 1 or 2".into()),
    };
    let kit = legacy.is_none() && init["info"]["name"] == "kit";
    if kit {
        // Kit accepts this field even in releases that omit its advertisement.
        init["capabilities"]["session"]["additionalDirectories"] = json!({});
    }
    c.protocol
        .set(Negotiated {
            legacy,
            kit,
            session: init["capabilities"]["session"].clone(),
        })
        .map_err(|_| "Connection already initialized")?;
    Ok(init)
}
async fn initialize(
    c: &Connection,
    cwd: &str,
    attach: Attach,
    session_id: Option<String>,
    additional_directories: &[String],
) -> Result<Value, String> {
    let init = handshake(c).await?;
    let session = &init["capabilities"]["session"];
    if !additional_directories.is_empty() && !session["additionalDirectories"].is_object() {
        return Err("This agent does not support additional directories".into());
    }
    if attach == Attach::Resume && !session["resume"].is_object() {
        return Err("This agent does not support resuming sessions".into());
    }
    if attach == Attach::Fork && !session["fork"].is_object() {
        return Err("This agent does not support forking sessions".into());
    }
    let mut result = if let Some(adapter) = c.legacy() {
        adapter
            .attach(c, cwd, attach.clone(), session_id, additional_directories)
            .await?
    } else {
        attach_v2(c, cwd, &attach, session_id, additional_directories, &init).await?
    };
    if attach == Attach::Resume {
        if result.is_null() {
            result = json!({});
        }
        if !result.is_object() {
            return Err("Invalid session response".into());
        }
        result["sessionId"] = c.session.lock().unwrap().clone().into();
    }
    let id = result["sessionId"]
        .as_str()
        .ok_or("Agent did not return a sessionId")?;
    *c.session.lock().unwrap() = Some(id.into());
    let mut wire = json!({
        "connectionId": c.id,
        "management": c.management.get().map(|s| s.role),
        "sessionId": id,
        "info": init["info"],
        "protocolVersion": init["protocolVersion"],
        "capabilities": init["capabilities"],
        "authMethods": init["authMethods"],
        "configOptions": result["configOptions"],
    });
    // Kit sends the inherited prefix before the fork reply, but our batched
    // event stream can reach the client after this command returns.
    if matches!(attach, Attach::Rewind(_)) {
        wire["rewindUpdates"] = json!(c.session_updates.load(Ordering::Relaxed));
    }
    Ok(wire)
}

async fn attach_v2(
    c: &Connection,
    cwd: &str,
    attach: &Attach,
    session_id: Option<String>,
    additional_directories: &[String],
    init: &Value,
) -> Result<Value, String> {
    let session = &init["capabilities"]["session"];
    let source = session_id.ok_or("Choose a session first");
    let mut forked_from = None;
    let (method, mut params) = match attach {
        Attach::New => (
            "session/new",
            json!({"cwd":cwd,"additionalDirectories":additional_directories}),
        ),
        Attach::Resume => {
            let id = source?;
            // Replayed updates are routed against the session being restored.
            *c.session.lock().unwrap() = Some(id.clone());
            (
                "session/resume",
                json!({"sessionId":id,"cwd":cwd,"additionalDirectories":additional_directories,"replayFrom":{"type":"start"}}),
            )
        }
        Attach::Rewind(cursor) => {
            if cursor.is_empty()
                || !session["fork"].is_object()
                || !init["capabilities"]["_meta"]["kit/fork/replay"].is_object()
            {
                return Err("This agent does not support rewinding messages".into());
            }
            // Kit can fork a durable cursor across processes. Leave the source open.
            (
                "session/fork",
                json!({
                    "sessionId": source?, "cursorId": cursor, "cwd": cwd,
                    "additionalDirectories": additional_directories,
                    "_meta": {"kit/fork/replay": true}
                }),
            )
        }
        Attach::Fork
            if c.management
                .get()
                .is_some_and(|server| server.role == management::Role::Child) =>
        {
            // A delegated fork must leave its live parent running. Request a
            // snapshot directly rather than trying to acquire the parent lock.
            (
                "session/fork",
                json!({"sessionId":source?,"cwd":cwd,"additionalDirectories":additional_directories}),
            )
        }
        Attach::Fork => {
            // Older Kit versions need the source live in this process.
            let id = source?;
            c.request(
                "session/resume",
                json!({"sessionId":id,"cwd":cwd,"additionalDirectories":additional_directories}),
                Some(REQUEST_TIMEOUT),
            )
            .await?;
            forked_from = Some(id.clone());
            (
                "session/fork",
                json!({"sessionId":id,"cwd":cwd,"additionalDirectories":additional_directories}),
            )
        }
    };
    if let Some(server) = c.management.get() {
        if !session["mcp"]["stdio"].is_object() {
            return Err("This agent does not support stdio MCP session tools. Turn off session management and try again.".into());
        }
        server.inject(&mut params, true);
    }
    let result = c.request(method, params, Some(REQUEST_TIMEOUT)).await?;
    if let Some(id) = forked_from {
        c.request(
            "session/close",
            json!({"sessionId":id}),
            Some(Duration::from_secs(3)),
        )
        .await?;
    }
    Ok(result)
}
/// Text and resource links are baseline ACP; other blocks need a declared capability.
fn validate_prompt(prompt: &[Value], capabilities: &Value) -> Result<(), String> {
    if prompt.is_empty() {
        return Err("The prompt is empty".into());
    }
    for block in prompt {
        let kind = block["type"].as_str().unwrap_or_default();
        let capability = match kind {
            "text" | "resource_link" => None,
            "image" => Some("image"),
            "audio" => Some("audio"),
            "resource" => Some("embeddedContext"),
            _ => return Err(format!("Unsupported prompt content: {kind}")),
        };
        if let Some(capability) = capability {
            if !capabilities[capability].is_object() {
                return Err(format!("This agent does not accept {kind} attachments"));
            }
        }
    }
    Ok(())
}
/// The frontend's single route to the agent. Everything session-scoped must
/// name the root session, and only allowlisted methods get through.
fn validate_request(c: &Connection, method: &str, params: &Value) -> Result<(), String> {
    let protocol = c.protocol.get().ok_or("Agent has not initialized")?;
    let session_caps = &protocol.session;
    if method.starts_with("kit/") && !protocol.kit {
        return Err("This operation requires Kit".into());
    }
    if CATALOG_METHODS.contains(&method) {
        return Ok(());
    }
    if !SESSION_METHODS.contains(&method) {
        return Err(format!("Unsupported agent method: {method}"));
    }
    let session = params["sessionId"]
        .as_str()
        .or(params["session_id"].as_str())
        .ok_or("Request does not name a session")?;
    c.validate_session(session)?;
    match method {
        "session/prompt" if !params["delivery"].is_null() => {
            let delivery = params["delivery"].as_str().unwrap_or_default();
            if !matches!(delivery, "steer" | "queue")
                || !session_caps["prompt"]["delivery"][delivery].is_object()
            {
                return Err("This agent does not support the requested delivery".into());
            }
        }
        "session/inject" | "session/replace_inject" | "session/revoke_inject" => {
            let inject = &session_caps["inject"];
            if !inject.is_object()
                || (method == "session/replace_inject" && inject["pending"]["replace"] != true)
                || (method == "session/inject"
                    && !inject["modes"]
                        .as_array()
                        .is_some_and(|modes| modes.contains(&params["mode"])))
            {
                return Err("This agent does not support the requested injection".into());
            }
        }
        _ => {}
    }
    let content = match method {
        "session/prompt" => params["prompt"].as_array(),
        "session/inject" | "session/replace_inject" => params["content"].as_array(),
        _ => return Ok(()),
    };
    validate_prompt(content.map_or(&[], Vec::as_slice), &session_caps["prompt"])?;
    let size = serde_json::to_vec(params).map_or(usize::MAX, |bytes| bytes.len());
    if size > MAX_FRAME {
        return Err("The prompt and its attachments are too large".into());
    }
    Ok(())
}

pub async fn request(
    state: &Backend,
    connection_id: String,
    method: String,
    params: Value,
) -> Result<Value, String> {
    let c = state.get(&connection_id)?;
    let result = session_request(&c, &method, params).await;
    // A worker can disappear while its router stays alive. Retire the shared
    // connection so resume cannot attach another viewer to the dead worker.
    if let Err(error) = &result {
        if matches!(
            method.as_str(),
            "session/prompt" | "session/set_config_option" | "kernel/steer"
        ) && missing_session(error)
        {
            c.finish(error.clone());
            c.stop();
        }
    }
    result
}

fn missing_session(error: &str) -> bool {
    error
        .strip_prefix("Agent error: ")
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
        .is_some_and(|err| {
            err["code"] == -32002
                && err["message"].as_str().is_some_and(|message| {
                    message
                        .to_ascii_lowercase()
                        .starts_with("session not found")
                })
        })
}

async fn session_request(c: &Connection, method: &str, mut params: Value) -> Result<Value, String> {
    // Only a tracked steer can be withdrawn. Never accept a raw agent RPC id.
    if matches!(method, "kernel/steer" | "kernel/withdraw_steer") {
        c.validate_session(params["sessionId"].as_str().ok_or("Missing session")?)?;
        let token = params["steerId"]
            .take()
            .as_str()
            .ok_or("Missing steer id")?
            .to_owned();
        if method == "kernel/withdraw_steer" {
            let id = c
                .pending
                .lock()
                .unwrap()
                .iter()
                .find_map(|(id, r)| (r.steer_id.as_ref() == Some(&token)).then_some(*id))
                .ok_or("This steer is no longer pending")?;
            c.send(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":id}}))
                .await?;
            return Ok(Value::Null);
        }
        if c.legacy().is_some() {
            return Err("This agent does not accept messages during a turn".into());
        }
        let mut prompt = json!({"sessionId":params["sessionId"], "prompt":params["prompt"].take()});
        // Without this choice, a v2 agent decides itself how a prompt joins the turn.
        let caps = c
            .protocol
            .get()
            .map(|p| &p.session["prompt"]["delivery"]["steer"]);
        if caps.is_some_and(Value::is_object) {
            prompt["delivery"] = json!("steer");
        }
        validate_request(c, "session/prompt", &prompt)?;
        return c
            .tracked_request("session/prompt", prompt, None, Some(token))
            .await;
    }
    validate_request(c, method, &params)?;
    if let Some(adapter) = c.legacy() {
        return match method {
            "session/prompt" => adapter.prompt(c, params).await,
            "session/set_config_option" => adapter.configure(c, params).await,
            _ => Err(format!("Unsupported agent method: {method}")),
        };
    }
    let timeout = match method {
        // A steer is acknowledged at insertion, potentially after a long tool call.
        "session/prompt" if params["delivery"] == "steer" => None,
        // A model switch can compact the transcript before it answers.
        "session/set_config_option" => Some(Duration::from_secs(600)),
        _ => Some(REQUEST_TIMEOUT),
    };
    c.request(method, params, timeout).await
}
/// Lists a workspace's sessions without disturbing the active connection.
pub async fn acp_list_sessions(
    executable: String,
    args: Vec<String>,
    cwd: String,
) -> Result<Vec<Value>, String> {
    let emit: Emit = Arc::new(|_, _| {});
    let id = uuid::Uuid::new_v4().to_string();
    let c = spawn(id, &executable, &args, &cwd, emit)?;
    let result = list_sessions(&c, &cwd).await;
    c.stop_and_wait().await;
    result
}
async fn list_sessions(c: &Connection, cwd: &str) -> Result<Vec<Value>, String> {
    if !handshake(c).await?["capabilities"]["session"]["list"].is_object() {
        return Err("This agent does not support listing sessions".into());
    }
    list_sessions_after_handshake(c, cwd).await
}
async fn list_sessions_after_handshake(c: &Connection, cwd: &str) -> Result<Vec<Value>, String> {
    let mut sessions = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = Value::Null;
    loop {
        let page = c
            .request(
                "session/list",
                json!({"cwd":cwd,"cursor":cursor}),
                Some(REQUEST_TIMEOUT),
            )
            .await?;
        sessions.extend(page["sessions"].as_array().cloned().unwrap_or_default());
        match page["nextCursor"].as_str() {
            Some(next) if !next.is_empty() && seen.insert(next.to_owned()) => {
                cursor = json!(next);
            }
            _ => return Ok(sessions),
        }
    }
}
fn media_mime(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        // Previews only: rendered through <img>, where scripts in an SVG never run.
        "svg" => Some("image/svg+xml"),
        "wav" => Some("audio/wav"),
        "mp3" => Some("audio/mpeg"),
        _ => None,
    }
}
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                TABLE[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}
/// Read only on an explicit preview request. Limit the actual read as well as
/// checking metadata: a file can grow between the two operations.
pub async fn acp_read_text(path: String) -> Result<String, String> {
    const LIMIT: u64 = 1024 * 1024;
    const LARGE: &str = "Preview is limited to files up to 1 MiB.";
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Only regular files can be previewed.".into());
    }
    if metadata.len() > LIMIT {
        return Err(LARGE.into());
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err(LARGE.into());
    }
    if bytes.contains(&0) {
        return Err("Binary files have no text preview.".into());
    }
    String::from_utf8(bytes).map_err(|_| "Preview requires UTF-8 text.".into())
}

/// Resolve both paths on the session host, including symlinks. Automatic
/// previews have a narrower scope than files explicitly opened by the user.
pub async fn preview_image(root: String, path: String) -> Result<Value, String> {
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(|e| e.to_string())?;
    let path = tokio::fs::canonicalize(path)
        .await
        .map_err(|e| e.to_string())?;
    if !path.starts_with(root) || !media_mime(&path).is_some_and(|mime| mime.starts_with("image/"))
    {
        return Err("Not an image in this workspace".into());
    }
    read_media(&path).await
}

/// Reads a local image or audio file so it can be sent or previewed.
pub async fn acp_read_media(path: String) -> Result<Value, String> {
    read_media(std::path::Path::new(&path)).await
}

async fn read_media(path: &std::path::Path) -> Result<Value, String> {
    let mime =
        media_mime(path).ok_or("Only PNG, JPEG, GIF, WebP, SVG, WAV, and MP3 files can be read")?;
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if !metadata.is_file() {
        return Err("Only regular files can be previewed.".into());
    }
    const LARGE: &str = "Files larger than 10 MiB cannot be attached";
    if metadata.len() > MAX_ATTACHMENT {
        return Err(LARGE.into());
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_ATTACHMENT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_ATTACHMENT {
        return Err(LARGE.into());
    }
    Ok(json!({"mimeType":mime,"data":base64(&bytes),"size":bytes.len()}))
}
/// Deletes a catalog session from its own short-lived connection, so it works
/// whether or not a session is open. Kit refuses to delete a locked session.
pub async fn acp_delete_session(
    executable: String,
    args: Vec<String>,
    cwd: String,
    session_id: String,
) -> Result<(), String> {
    let emit: Emit = Arc::new(|_, _| {});
    let id = uuid::Uuid::new_v4().to_string();
    let c = spawn(id, &executable, &args, &cwd, emit)?;
    let result = match handshake(&c).await {
        Ok(init) if !init["capabilities"]["session"]["delete"].is_object() => {
            Err("This agent does not support deleting sessions".into())
        }
        Ok(_) => c
            .request(
                "session/delete",
                json!({"sessionId":session_id}),
                Some(REQUEST_TIMEOUT),
            )
            .await
            .map(|_| ()),
        Err(error) => Err(error),
    };
    c.stop_and_wait().await;
    result
}
/// Kit features with no ACP surface. `kit` is launched directly with a fixed
/// subcommand shape, never through a shell.
fn cli_command_allowed(args: &[String]) -> bool {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["usage"] | ["usage", _] => true,
        ["auth", "status" | "login" | "logout", _] => true,
        ["sessions", "rename", _, _, "--root", _] => true,
        ["config", "set", "reasoning_effort" | "model" | "provider", _] => true,
        ["config", "unset", "reasoning_effort"] => true,
        _ => false,
    }
}
pub async fn kit_cli(executable: String, args: Vec<String>) -> Result<String, String> {
    if !cli_command_allowed(&args) {
        return Err("Unsupported Kit command".into());
    }
    // Browser sign-in waits for the user; everything else is a quick local read.
    let timeout = if args[0] == "auth" { 300 } else { 60 };
    let mut command = Command::new(&executable);
    command
        .env("PATH", crate::discovery::search_path())
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(timeout), command.output())
        .await
        .map_err(|_| "Kit command timed out".to_string())?
        .map_err(|e| format!("Cannot launch {executable}: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Ok(stdout.trim_end().to_owned())
    } else {
        Err(format!("{stdout}{stderr}").trim().to_owned())
    }
}

pub async fn cancel(
    state: &Backend,
    connection_id: String,
    session_id: String,
) -> Result<(), String> {
    let c = state.get(&connection_id)?;
    let child = c.children.lock().unwrap().get(&session_id).copied();
    match child {
        Some(true) => return c.cancel_child(&session_id).await,
        Some(false) => return Err("The agent can’t stop this subagent by itself.".into()),
        None => c.validate_session(&session_id)?,
    }
    c.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session_id}}))
        .await?;
    c.cancel_elicitations().await?;
    c.cancel_permissions().await
}

pub async fn elicitation(
    state: &Backend,
    connection_id: String,
    request_id: String,
    response: Value,
) -> Result<(), String> {
    state
        .get(&connection_id)?
        .elicitation(&request_id, response)
        .await
}

pub async fn disconnect(state: &Backend, connection_id: String) -> Result<(), String> {
    let c = state.get(&connection_id)?;
    c.stop_and_wait().await;
    Ok(())
}

pub async fn permission(
    state: &Backend,
    connection_id: String,
    request_id: String,
    option_id: Option<String>,
    force_scope: Option<String>,
    force_minutes: Option<u64>,
) -> Result<(), String> {
    state
        .get(&connection_id)?
        .permission(
            &request_id,
            option_id,
            force_scope.as_deref().map(|scope| (scope, force_minutes)),
        )
        .await
}

#[cfg(test)]
mod prompt_tests {
    use super::*;
    #[tokio::test]
    async fn text_preview_checks_size_type_and_encoding() {
        let path = std::env::temp_dir().join(format!("kernel-preview-{}", uuid::Uuid::new_v4()));
        let read = || acp_read_text(path.to_string_lossy().into_owned());
        assert!(read().await.is_err());
        std::fs::write(&path, "# Test\nλ").unwrap();
        assert_eq!(read().await.unwrap(), "# Test\nλ");
        for bytes in [vec![0, 1], vec![0xff], vec![b'a'; 1024 * 1024 + 1]] {
            std::fs::write(&path, bytes).unwrap();
            assert!(read().await.is_err());
        }
        std::fs::remove_file(path).unwrap();
        assert!(
            acp_read_text(std::env::temp_dir().to_string_lossy().into_owned())
                .await
                .is_err()
        );
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected);
        }
    }
    #[test]
    fn prompt_blocks_require_declared_capabilities() {
        let text = json!({"type":"text","text":"hi"});
        let link = json!({"type":"resource_link","uri":"file:///a","name":"a"});
        let image = json!({"type":"image","mimeType":"image/png","data":"AA=="});
        assert!(validate_prompt(&[], &Value::Null).is_err());
        assert!(validate_prompt(&[text.clone(), link], &Value::Null).is_ok());
        assert!(validate_prompt(&[text.clone(), image.clone()], &json!({})).is_err());
        assert!(validate_prompt(&[text, image], &json!({"image":{}})).is_ok());
        assert!(validate_prompt(&[json!({"type":"video"})], &json!({})).is_err());
    }
    #[test]
    fn cli_commands_are_a_fixed_shape() {
        let args = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert!(cli_command_allowed(&args(&["usage"])));
        assert!(cli_command_allowed(&args(&["usage", "openrouter"])));
        assert!(cli_command_allowed(&args(&["auth", "login", "openai"])));
        assert!(cli_command_allowed(&args(&["auth", "status", "openai"])));
        assert!(!cli_command_allowed(&args(&["auth", "status"])));
        assert!(cli_command_allowed(&args(&[
            "sessions", "rename", "s1", "New name", "--root", "/tmp"
        ])));
        assert!(cli_command_allowed(&args(&[
            "config",
            "set",
            "reasoning_effort",
            "high"
        ])));
        assert!(!cli_command_allowed(&args(&[])));
        assert!(!cli_command_allowed(&args(&["prompt", "hello"])));
        assert!(!cli_command_allowed(&args(&[
            "config", "set", "hooks", "x"
        ])));
        assert!(!cli_command_allowed(&args(&["usage", "a", "b"])));
    }
}

/// The frames Kernel sends must parse as the patched schema's own types, so a
/// shape drift fails here rather than as a runtime agent error.
#[cfg(all(test, desktop))]
mod schema_tests {
    use agent_client_protocol_schema::v2::{
        ForkSessionRequest, InitializeRequest, InjectSessionRequest, NewSessionRequest,
        PromptRequest, ReplaceInjectSessionRequest, ResumeSessionRequest,
        RevokeInjectSessionRequest, SetSessionConfigOptionRequest,
    };
    use serde_json::{from_value, json};
    #[test]
    fn requests_match_the_patched_v2_schema() {
        from_value::<InitializeRequest>(json!({
            "protocolVersion": super::PROTOCOL_VERSION,
            "info": {"name":"kernel","title":"Kernel","version":"0"},
            "capabilities": {"elicitation":{"form":{}}},
        }))
        .unwrap();
        from_value::<NewSessionRequest>(json!({"cwd":"/tmp","additionalDirectories":[]})).unwrap();
        from_value::<ResumeSessionRequest>(json!({"sessionId":"s","cwd":"/tmp","additionalDirectories":[],"replayFrom":{"type":"start"}})).unwrap();
        from_value::<ForkSessionRequest>(
            json!({"sessionId":"s","cwd":"/tmp","additionalDirectories":[]}),
        )
        .unwrap();
        let content = json!([{"type":"text","text":"hi"}]);
        from_value::<PromptRequest>(json!({"sessionId":"s","prompt":content})).unwrap();
        from_value::<InjectSessionRequest>(
            json!({"sessionId":"s","mode":"steer","content":content}),
        )
        .unwrap();
        from_value::<ReplaceInjectSessionRequest>(
            json!({"sessionId":"s","messageId":"m","content":content}),
        )
        .unwrap();
        from_value::<RevokeInjectSessionRequest>(json!({"sessionId":"s","messageId":"m"})).unwrap();
        from_value::<SetSessionConfigOptionRequest>(
            json!({"sessionId":"s","configId":"model","type":"id","value":"x"}),
        )
        .unwrap();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    async fn fake(script: &str) -> (Arc<Connection>, Arc<Mutex<Vec<(String, Value)>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: Emit =
            Arc::new(move |kind, value| sink.lock().unwrap().push((kind.into(), value)));
        let c = spawn(
            "test-connection".into(),
            "/bin/sh",
            &["-c".into(), script.into()],
            "/tmp",
            emit,
        )
        .unwrap();
        (c, events)
    }
    const INIT: &str = r#"read line
case "$line" in *'"protocolVersion":2'*) ;; *) exit 1;; esac
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"info":{"name":"fake"},"capabilities":{"session":{"prompt":{"image":{}},"inject":{"modes":["steer"],"steerInStream":["finish"]},"fork":{}}}}}'
"#;
    fn events_of(events: &Mutex<Vec<(String, Value)>>, kind: &str) -> Vec<Value> {
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k == kind)
            .map(|(_, v)| v.clone())
            .collect()
    }
    #[tokio::test]
    #[ignore = "launches installed Kit and creates real empty sessions in a temp workspace; no paid prompt"]
    async fn real_kit_v2_new_resume_list_steer_smoke() {
        let dir = std::env::temp_dir().join(format!("kernel-smoke-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let cwd = dir.to_str().unwrap();
        let args = vec![
            "acp".into(),
            "--protocol-version".into(),
            "2".into(),
            "--root".into(),
            cwd.into(),
        ];
        // Discard all agent events: neither credentials nor diagnostics are printed.
        let emit: Emit = Arc::new(|_, _| {});
        let first =
            spawn("kit-new".into(), "kit", &args, cwd, emit.clone()).expect("Kit launch failed");
        let created = initialize(&first, cwd, Attach::New, None, &[]).await;
        first.stop_and_wait().await;
        let created = created.expect("Kit initialize/session-new failed");
        assert!(created["capabilities"]["session"]["prompt"]["delivery"]["steer"].is_object());
        assert!(created["configOptions"].is_array());
        let session_id = created["sessionId"].as_str().unwrap().to_owned();
        let second = spawn("kit-resume".into(), "kit", &args, cwd, emit.clone())
            .expect("Kit relaunch failed");
        let resumed = initialize(&second, cwd, Attach::Resume, Some(session_id.clone()), &[]).await;
        second.stop_and_wait().await;
        assert_eq!(
            resumed.expect("Kit session/resume failed")["sessionId"],
            session_id
        );
        let fork =
            spawn("kit-fork".into(), "kit", &args, cwd, emit.clone()).expect("Kit relaunch failed");
        let forked = initialize(&fork, cwd, Attach::Fork, Some(session_id.clone()), &[]).await;
        fork.stop_and_wait().await;
        // Plugin hooks in a real `~/.kit` can refuse forks; that is not a client fault.
        if let Err(error) = &forked {
            assert!(
                error.contains("session.start hook dispatch failed"),
                "Kit session/fork failed: {error}"
            );
            eprintln!("skipping fork assertions: a session.start hook rejected the fork");
            std::fs::remove_dir_all(&dir).ok();
            return;
        }
        let forked = forked.unwrap();
        assert_ne!(forked["sessionId"], session_id);
        let forked_id = forked["sessionId"].as_str().unwrap().to_owned();
        kit_cli(
            "kit".into(),
            [
                "sessions",
                "rename",
                &forked_id,
                "Named fork",
                "--root",
                cwd,
            ]
            .map(str::to_owned)
            .to_vec(),
        )
        .await
        .expect("kit sessions rename failed");
        let third =
            spawn("kit-list".into(), "kit", &args, cwd, emit.clone()).expect("Kit relaunch failed");
        let listed = list_sessions(&third, cwd).await;
        third.stop_and_wait().await;
        let listed = listed.expect("Kit session/list failed");
        assert!(listed
            .iter()
            .any(|session| session["sessionId"] == session_id.as_str()));
        assert!(listed
            .iter()
            .any(|session| session["sessionId"] == forked_id.as_str()
                && session["title"] == "Named fork"));
        let fourth =
            spawn("kit-delete".into(), "kit", &args, cwd, emit).expect("Kit relaunch failed");
        handshake(&fourth).await.expect("Kit initialize failed");
        fourth
            .request(
                "session/delete",
                json!({"sessionId":session_id}),
                Some(REQUEST_TIMEOUT),
            )
            .await
            .expect("Kit session/delete failed");
        fourth
            .request(
                "session/delete",
                json!({"sessionId":forked_id}),
                Some(REQUEST_TIMEOUT),
            )
            .await
            .expect("Kit session/delete failed");
        let listed = list_sessions_after_handshake(&fourth, cwd).await;
        fourth.stop_and_wait().await;
        assert!(!listed
            .expect("Kit session/list failed")
            .iter()
            .any(|session| session["sessionId"] == session_id.as_str()));
        std::fs::remove_dir_all(&dir).ok();
    }
    #[tokio::test]
    async fn missing_session_retires_a_still_running_router() {
        let (c, events) = fake(&format!(
            r#"{INIT}read line
echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s1"}}}}'
read line
echo '{{"jsonrpc":"2.0","id":3,"error":{{"code":-32002,"message":"Not initialized"}}}}'
read line
echo '{{"jsonrpc":"2.0","id":4,"error":{{"code":-32002,"message":"Session not found: s1"}}}}'
read line
"#
        ))
        .await;
        initialize(&c, "/tmp", Attach::New, None, &[])
            .await
            .unwrap();
        let backend = Backend::default();
        backend
            .connections
            .lock()
            .unwrap()
            .insert("router".into(), c.clone());
        let send = || {
            request(
                &backend,
                "router".into(),
                "session/prompt".into(),
                json!({"sessionId":"s1","prompt":[{"type":"text","text":"hello"}]}),
            )
        };
        assert!(send().await.unwrap_err().contains("Not initialized"));
        assert!(backend.get("router").is_ok());
        let error = send().await.unwrap_err();
        assert!(missing_session(&error));
        assert!(backend.get("router").is_err());
        assert_eq!(events_of(&events, "exit"), vec![json!({"message":error})]);
    }
    #[tokio::test]
    async fn negotiates_v2_and_returns_capabilities() {
        let (c, events) = fake(&format!(
            r#"{INIT}read line
echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s1","configOptions":[{{"configId":"model"}}]}}}}'
read line
echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"state_update","state":"running"}}}}}}'
echo '{{"jsonrpc":"2.0","id":3,"result":{{"messageId":"m1"}}}}'
read line
"#
        ))
        .await;
        let init = initialize(&c, "/tmp", Attach::New, None, &[])
            .await
            .unwrap();
        assert_eq!(init["sessionId"], "s1");
        assert_eq!(init["info"]["name"], "fake");
        assert_eq!(init["capabilities"]["session"]["resume"], json!({}));
        assert_eq!(init["capabilities"]["session"]["list"], json!({}));
        assert_eq!(init["configOptions"][0]["configId"], "model");
        let reply = c
            .request(
                "session/prompt",
                json!({"sessionId":"s1","prompt":[{"type":"text","text":"hi"}]}),
                Some(Duration::from_secs(2)),
            )
            .await
            .unwrap();
        assert_eq!(reply["messageId"], "m1");
        assert_eq!(events_of(&events, "update").len(), 1);
        c.stop();
    }
    #[tokio::test]
    async fn v1_load_replays_and_normalizes_capabilities_and_options() {
        let (c, events) = fake(r#"read line
echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"missing clientCapabilities"}}'
read line
case "$line" in *clientCapabilities*) ;; *) exit 1;; esac
case "$line" in *'"protocolVersion":1'*) ;; *) exit 1;; esac
echo '{"jsonrpc":"2.0","id":2,"result":{"protocolVersion":1,"agentInfo":{"name":"legacy"},"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true,"audio":false},"sessionCapabilities":{"list":{},"fork":{}}},"authMethods":[{"id":"login"}]}}'
read line
case "$line" in *session/load*'"mcpServers":[]'*'"sessionId":"old"'*) ;; *) exit 1;; esac
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"old","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"hello"}}}}'
echo '{"jsonrpc":"2.0","id":3,"result":{"configOptions":[{"id":"choice","type":"select","options":[{"group":"g","options":[]}]}],"modes":{"currentModeId":"a","availableModes":[{"id":"a","name":"A"},{"id":"b","name":"B"}]},"models":{"currentModelId":"x","availableModels":[{"modelId":"x","name":"X"}]}}}'
read line
case "$line" in *session/set_mode*'"modeId":"b"'*) ;; *) exit 1;; esac
echo '{"jsonrpc":"2.0","id":4,"result":{}}'
read line
case "$line" in *session/set_config_option*'"configId":"choice"'*) ;; *) exit 1;; esac
echo '{"jsonrpc":"2.0","id":5,"result":{"configOptions":[{"id":"choice","currentValue":"new"}]}}'
read line
case "$line" in *session/set_model*'"modelId":"x"'*) ;; *) exit 1;; esac
echo '{"jsonrpc":"2.0","id":6,"result":{}}'
read line
"#).await;
        let init = initialize(&c, "/tmp", Attach::Resume, Some("old".into()), &[])
            .await
            .unwrap();
        assert_eq!(init["info"]["name"], "legacy");
        assert_eq!(init["authMethods"][0]["methodId"], "login");
        assert_eq!(init["sessionId"], "old");
        assert_eq!(
            init["capabilities"]["session"],
            json!({"prompt":{"image":{}},"list":{},"resume":{},"fork":{}})
        );
        assert_eq!(init["configOptions"][0]["options"][0]["groupId"], "g");
        assert!(events_of(&events, "update")[0]["update"]["messageId"].is_string());
        for (id, value) in [("mode", "b"), ("choice", "new"), ("model", "x")] {
            let changed = session_request(
                &c,
                "session/set_config_option",
                json!({"sessionId":"old","configId":id,"type":"id","value":value}),
            )
            .await
            .unwrap();
            assert_eq!(changed["configOptions"][1]["currentValue"], "b");
        }
        c.stop();
    }

    #[tokio::test]
    async fn v1_prompt_streams_chunks_permission_plan_and_idle_on_cancel() {
        let (c, events) = fake(r#"read line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
read line
case "$line" in *session/new*'"mcpServers":[]'*) ;; *) exit 1;; esac
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}'
read line
for text in one two; do
  echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"'$text'"}}}}'
done
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"plan","entries":[]}}}'
echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn","usage":{"totalTokens":12}}}'
read line
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"next"}}}}'
echo '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"cancelled"}}'
read line
"#).await;
        let init = initialize(&c, "/tmp", Attach::New, None, &[])
            .await
            .unwrap();
        assert_eq!(init["capabilities"]["session"], json!({"prompt":{}}));
        let mut prompt = json!({"sessionId":"s","prompt":[{"type":"text","text":"hello"}]});
        for _ in 0..2 {
            session_request(&c, "session/prompt", prompt.clone())
                .await
                .unwrap();
        }
        let updates = events_of(&events, "update");
        assert_eq!(
            updates[0]["update"]["messageId"],
            updates[1]["update"]["messageId"]
        );
        assert_ne!(
            updates[0]["update"]["messageId"],
            updates[4]["update"]["messageId"]
        );
        assert_eq!(updates[2]["update"]["plan"]["type"], "items");
        assert_eq!(updates[3]["update"]["usage"]["totalTokens"], 12);
        assert_eq!(updates[5]["update"]["state"], "idle");
        assert_eq!(updates[5]["update"]["stopReason"], "cancelled");
        c.message(json!({"jsonrpc":"2.0","method":"session/request_permission","id":"p","params":{"sessionId":"s","toolCall":{"toolCallId":"t","title":"Read"},"options":[{"optionId":"yes","name":"Allow","kind":"allow_once"}]}})).await.unwrap();
        let permissions = events_of(&events, "permission");
        assert_eq!(permissions[0]["subject"]["toolCall"]["title"], "Read");
        c.permission(
            permissions[0]["requestId"].as_str().unwrap(),
            Some("yes".into()),
            None,
        )
        .await
        .unwrap();
        prompt["delivery"] = json!("steer");
        assert!(validate_request(&c, "session/prompt", &prompt).is_err());
        assert!(validate_request(&c, "session/inject", &prompt).is_err());
        assert!(validate_request(&c, "kit/files/search", &prompt).is_err());
        c.stop();
    }

    #[tokio::test]
    async fn rejects_unknown_protocol_versions() {
        let (c, _) = fake(
            r#"read line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":42,"agentCapabilities":{}}}'
read line
"#,
        )
        .await;
        let error = initialize(&c, "/tmp", Attach::New, None, &[])
            .await
            .unwrap_err();
        assert!(error.contains("protocol version 1 or 2"));
        c.stop();
    }
    #[tokio::test]
    async fn resume_replays_updates_and_preserves_session_id() {
        let (c, events) = fake(&format!(
            r#"{INIT}read line
case "$line" in *session/resume*replayFrom*) ;; *) exit 1;; esac
echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"existing","update":{{"sessionUpdate":"user_message","messageId":"m","content":[]}}}}}}'
echo '{{"jsonrpc":"2.0","id":2,"result":{{}}}}'
read line
"#
        ))
        .await;
        let init = initialize(&c, "/tmp", Attach::Resume, Some("existing".into()), &[])
            .await
            .unwrap();
        assert_eq!(init["sessionId"], "existing");
        assert_eq!(events_of(&events, "update").len(), 1);
        c.stop();
    }
    #[tokio::test]
    async fn rewind_requests_a_cursor_and_prefix_replay_without_resuming_the_source() {
        let init = INIT.replace(
            r#""capabilities":{"session""#,
            r#""capabilities":{"_meta":{"kit/fork/replay":{}},"session""#,
        );
        let (c, _) = fake(&format!(
            r#"{init}read line
case "$line" in *session/fork*'"sessionId":"old"'*) ;; *) exit 1;; esac
case "$line" in *'"cursorId":"cur-1"'*) ;; *) exit 1;; esac
case "$line" in *'"kit/fork/replay":true'*) ;; *) exit 1;; esac
echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"branch","update":{{"sessionUpdate":"agent_message","messageId":"prior"}}}}}}'
echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"branch"}}}}'
read line
"#
        ))
        .await;
        let attach = serde_json::from_value(json!({"rewind":"cur-1"})).unwrap();
        let result = initialize(&c, "/tmp", attach, Some("old".into()), &[])
            .await
            .unwrap();
        assert_eq!(result["sessionId"], "branch");
        assert_eq!(result["rewindUpdates"], 1);
        c.stop();
    }
    #[tokio::test]
    async fn fork_returns_the_new_session() {
        let (c, _) = fake(&format!(
            r#"{INIT}read line
case "$line" in *session/resume*'"sessionId":"old"'*) ;; *) exit 1;; esac
echo '{{"jsonrpc":"2.0","id":2,"result":{{}}}}'
read line
case "$line" in *session/fork*'"sessionId":"old"'*) ;; *) exit 1;; esac
echo '{{"jsonrpc":"2.0","id":3,"result":{{"sessionId":"forked"}}}}'
read line
case "$line" in *session/close*'"sessionId":"old"'*) ;; *) exit 1;; esac
echo '{{"jsonrpc":"2.0","id":4,"result":{{}}}}'
read line
"#
        ))
        .await;
        let init = initialize(&c, "/tmp", Attach::Fork, Some("old".into()), &[])
            .await
            .unwrap();
        assert_eq!(init["sessionId"], "forked");
        c.stop();
    }
    #[tokio::test]
    async fn withdraw_only_targets_a_pending_steer() {
        let (c, _) = fake(
            r#"read line
case "$line" in *'"session/prompt"'*) ;; *) exit 1;; esac
read line
case "$line" in *'"$/cancel_request"'*'"requestId":1'*) ;; *) exit 2;; esac
echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32800,"message":"Request cancelled"}}'
read line"#,
        )
        .await;
        *c.session.lock().unwrap() = Some("s".into());
        assert!(c
            .protocol
            .set(Negotiated {
                legacy: None,
                kit: true,
                session: json!({"prompt":{"delivery":{"steer":{}}}}),
            })
            .is_ok());
        let token = json!({"sessionId":"s","steerId":"client-id"});
        let mut prompt = token.clone();
        prompt["prompt"] = json!([{"type":"text","text":"first"}]);
        let withdraw = async {
            assert!(session_request(
                &c,
                "kernel/withdraw_steer",
                json!({"sessionId":"s","steerId":"1"})
            )
            .await
            .is_err());
            session_request(&c, "kernel/withdraw_steer", token.clone())
                .await
                .unwrap();
        };
        let (result, ()) =
            tokio::join!(biased; session_request(&c, "kernel/steer", prompt), withdraw);
        assert!(result.unwrap_err().contains("-32800"));
        assert!(session_request(&c, "kernel/withdraw_steer", token)
            .await
            .is_err());
        c.stop();
    }
    #[tokio::test]
    async fn a_steer_names_its_delivery_only_where_the_agent_offers_it() {
        let (c, _) = fake(
            r#"read line
case "$line" in *'"delivery"'*) exit 1;; *'"session/prompt"'*) ;; *) exit 1;; esac
echo '{"jsonrpc":"2.0","id":1,"result":{"messageId":"m"}}'
read line"#,
        )
        .await;
        *c.session.lock().unwrap() = Some("s".into());
        assert!(c
            .protocol
            .set(Negotiated {
                legacy: None,
                kit: false,
                session: json!({"prompt":{}}),
            })
            .is_ok());
        let steer = json!({"sessionId":"s","steerId":"x","prompt":[{"type":"text","text":"hi"}]});
        let reply = session_request(&c, "kernel/steer", steer).await.unwrap();
        assert_eq!(reply["messageId"], "m");
        c.stop();
    }
    #[tokio::test]
    async fn requests_are_allowlisted_and_scoped_to_the_root_session() {
        let (c, _) = fake("while read line; do :; done").await;
        *c.session.lock().unwrap() = Some("s".into());
        assert!(c
            .protocol
            .set(Negotiated {
                legacy: None,
                kit: true,
                session: json!({"inject":{"modes":["steer"]}})
            })
            .is_ok());
        let text = json!([{"type":"text","text":"hi"}]);
        assert!(validate_request(
            &c,
            "session/inject",
            &json!({"sessionId":"s","mode":"steer","content":text})
        )
        .is_ok());
        assert!(validate_request(
            &c,
            "kit/compose/detach",
            &json!({"session_id":"s","call_id":"c"})
        )
        .is_ok());
        assert!(validate_request(
            &c,
            "session/inject",
            &json!({"sessionId":"other","content":text})
        )
        .is_err());
        assert!(
            validate_request(&c, "session/prompt", &json!({"sessionId":"s","prompt":[]})).is_err()
        );
        assert!(validate_request(
            &c,
            "session/prompt",
            &json!({"sessionId":"s","prompt":[{"type":"image"}]})
        )
        .is_err());
        assert!(validate_request(&c, "fs/write_text_file", &json!({"sessionId":"s"})).is_err());
        assert!(validate_request(&c, "session/delete", &json!({"sessionId":"s"})).is_err());
        assert!(
            validate_request(&c, "kit/files/search", &json!({"query":"a","activation":1})).is_ok()
        );
        c.stop();
    }
    #[tokio::test]
    async fn force_approval_validates_pending_requests_and_never_picks_a_permanent_grant() {
        let (c, events) = fake(r#"while read line; do
case "$line" in *'"optionId":"one"'*) echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"state_update","state":"idle"}}}';; esac
done"#).await;
        *c.session.lock().unwrap() = Some("s".into());
        let rules = approvals::Approvals::default();
        rules.register(&c);
        let ask = |id| json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{"sessionId":"s","title":"Write","subject":{"type":"tool_call","toolCall":{"toolCallId":"a"}},"options":[{"optionId":"always","kind":"allow_always"},{"optionId":"one","kind":"allow_once"}]}});
        c.message(ask(1)).await.unwrap();
        let id = events_of(&events, "permission")[0]["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        for (option, scope) in [("always", "session"), ("one", "global")] {
            assert!(c
                .permission(&id, Some(option.into()), Some((scope, None)))
                .await
                .is_err());
        }
        assert!(!rules.should_approve(&c));
        c.permission(&id, Some("one".into()), Some(("session", Some(60))))
            .await
            .unwrap();
        assert!(c
            .permission(&id, Some("one".into()), Some(("harness", None)))
            .await
            .is_err());
        c.message(ask(2)).await.unwrap();
        assert_eq!(
            events_of(&events, "permission-auto"),
            vec![json!({"sessionId":"s","title":"Write","toolCallId":"a","scope":"session"})]
        );
        assert_eq!(events_of(&events, "permission").len(), 1);
        assert!(c.permissions.lock().unwrap().is_empty());
        tokio::time::timeout(Duration::from_secs(2), async {
            while events_of(&events, "update").len() != 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut permanent = ask(3);
        permanent["params"]["options"].as_array_mut().unwrap().pop();
        c.message(permanent).await.unwrap();
        rules.set("session", false, Some(&c), None, None).unwrap();
        c.message(ask(4)).await.unwrap();
        assert_eq!(events_of(&events, "permission").len(), 3);
        assert_eq!(
            events_of(&events, "approval-state").last().unwrap()["session"],
            false
        );
        c.stop();
    }
    #[tokio::test]
    async fn permissions_accept_known_children_and_reject_unknown_options() {
        let (c, events) = fake("while read line; do :; done").await;
        *c.session.lock().unwrap() = Some("s".into());
        let ask = |session: &str| json!({"jsonrpc":"2.0","id":"agent-1","method":"session/request_permission","params":{"sessionId":session,"title":"Run","subject":{"type":"command","command":"ls","cwd":"/"},"options":[{"optionId":"yes","kind":"allow_once","name":"Allow"}]}});
        c.message(ask("stranger")).await.unwrap();
        assert!(events_of(&events, "permission").is_empty());
        c.message(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"subagent_update","sessionId":"child"}}})).await.unwrap();
        c.message(ask("child")).await.unwrap();
        c.message(ask("s")).await.unwrap();
        let asked = events_of(&events, "permission");
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[0]["subject"]["command"], "ls");
        let id = asked[1]["requestId"].as_str().unwrap().to_owned();
        assert!(c
            .permission(&id, Some("unknown".into()), None)
            .await
            .is_err());
        assert_eq!(c.permissions.lock().unwrap().len(), 2);
        assert!(!c.drop_request("answered meanwhile").await.unwrap());
        c.cancel_permissions().await.unwrap();
        assert!(c.permissions.lock().unwrap().is_empty());
        assert!(c.permission(&id, Some("yes".into()), None).await.is_err());
        c.stop();
    }
    #[tokio::test]
    async fn a_request_the_agent_cancels_goes_and_cannot_be_answered() {
        let (c, events) = fake("while read line; do :; done").await;
        *c.session.lock().unwrap() = Some("s".into());
        let permission = |id| json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{"sessionId":"s","options":[{"optionId":"yes","kind":"allow_once"}]}});
        let cancel =
            |id| json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":id}});
        c.message(permission(1)).await.unwrap();
        c.message(permission(2)).await.unwrap();
        c.message(json!({"jsonrpc":"2.0","id":"q","method":"elicitation/create","params":{"sessionId":"s","mode":"form"}}))
            .await
            .unwrap();
        let asked = events_of(&events, "permission");
        let question = events_of(&events, "elicitation")[0]["requestId"].clone();
        for id in [json!(1), json!("q"), json!("other")] {
            c.message(cancel(id)).await.unwrap();
        }
        let gone = |id: &Value| json!({"requestId":id,"withdrawn":"agent"});
        assert_eq!(
            events_of(&events, "action-resolved"),
            [gone(&asked[0]["requestId"]), gone(&question)]
        );
        let id = asked[0]["requestId"].as_str().unwrap();
        assert!(c.permission(id, Some("yes".into()), None).await.is_err());
        assert_eq!(c.permissions.lock().unwrap().len(), 1);
        c.stop();
    }
    #[tokio::test]
    async fn one_subagent_stops_without_touching_the_rest_of_the_turn() {
        let (c, events) = fake(
            r#"while read line; do
case "$line" in *'"session/cancel"'*) echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"notice","seen":'"$line"'}}}';; esac
done"#,
        )
        .await;
        *c.session.lock().unwrap() = Some("s".into());
        let backend = Backend::default();
        backend
            .connections
            .lock()
            .unwrap()
            .insert("c".into(), c.clone());
        let stop = |id: &str| cancel(&backend, "c".into(), id.into());
        let report = |mut update: Value| {
            update["sessionUpdate"] = json!("subagent_update");
            json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":update}})
        };
        let ask = |session: &str| json!({"jsonrpc":"2.0","id":session,"method":"session/request_permission","params":{"sessionId":session,"title":"Run","options":[{"optionId":"yes","kind":"allow_once"}]}});
        for id in ["one", "two"] {
            c.message(report(json!({"sessionId":id,"capabilities":{"cancel":{}}})))
                .await
                .unwrap();
        }
        // An update about something else leaves the capability alone.
        c.message(report(json!({"sessionId":"one","title":"Review"})))
            .await
            .unwrap();
        for session in ["s", "one", "two"] {
            c.message(ask(session)).await.unwrap();
        }
        stop("one").await.unwrap();
        let left: HashSet<_> = c
            .permissions
            .lock()
            .unwrap()
            .values()
            .map(|p| p.session.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(left, HashSet::from(["s".into(), "two".into()]));
        let asked = events_of(&events, "permission");
        assert_eq!(
            events_of(&events, "action-resolved"),
            [json!({"requestId":asked[1]["requestId"],"withdrawn":"stopped"})]
        );
        let sent = || {
            events_of(&events, "update")
                .into_iter()
                .filter(|e| e["update"]["sessionUpdate"] == "notice")
                .map(|e| e["update"]["seen"]["params"]["sessionId"].clone())
                .collect::<Vec<_>>()
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            while sent().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(sent(), [json!("one")]);
        for capabilities in [json!({}), json!({"cancel":null}), Value::Null] {
            c.message(report(
                json!({"sessionId":"two","capabilities":capabilities}),
            ))
            .await
            .unwrap();
            assert!(stop("two").await.is_err());
        }
        assert!(stop("stranger").await.is_err());
        assert_eq!(c.permissions.lock().unwrap().len(), 2);
        c.stop();
    }
    #[tokio::test]
    async fn elicitations_answer_forms_and_decline_urls() {
        let (c, events) = fake(
            r#"read line
case "$line" in *'"action":"cancel"'*) ;; *) exit 1;; esac
read line
case "$line" in *'"action":"accept"'*answer*) ;; *) exit 1;; esac
read line
"#,
        )
        .await;
        c.message(json!({"jsonrpc":"2.0","id":7,"method":"elicitation/create","params":{"mode":"url","message":"m","url":"https://x"}})).await.unwrap();
        assert!(events_of(&events, "elicitation").is_empty());
        c.message(json!({"jsonrpc":"2.0","id":8,"method":"elicitation/create","params":{"mode":"form","message":"m","sessionId":"s","requestedSchema":{"properties":{}}}})).await.unwrap();
        let id = events_of(&events, "elicitation")[0]["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        c.elicitation(&id, json!({"action":"accept","content":{"q":"answer"}}))
            .await
            .unwrap();
        assert!(c
            .elicitation(&id, json!({"action":"cancel"}))
            .await
            .is_err());
        assert!(!c.closed.load(Ordering::SeqCst));
        c.stop();
    }
    #[tokio::test]
    async fn runtime_events_are_split_from_diagnostics() {
        let (c, events) = fake(
            r#"printf '\001kit-runtime\001{"event":"storage_status","pending":true,"exhausted":false}\n' >&2
printf 'plain diagnostic\n' >&2
read line"#,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let runtime = events_of(&events, "runtime");
        assert_eq!(runtime.len(), 1);
        assert_eq!(runtime[0]["event"], "storage_status");
        c.stop();
    }
    #[tokio::test]
    async fn turn_state_and_completion_notifications_are_forwarded() {
        let (c, events) = fake("while read line; do :; done").await;
        c.message(
            json!({"jsonrpc":"2.0","method":"kit/turn/state","params":{"turn_id":3,"active":true}}),
        )
        .await
        .unwrap();
        c.message(
            json!({"jsonrpc":"2.0","method":"elicitation/complete","params":{"elicitationId":"e"}}),
        )
        .await
        .unwrap();
        c.message(json!({"jsonrpc":"2.0","method":"future/thing","params":{}}))
            .await
            .unwrap();
        assert_eq!(events_of(&events, "turn-state")[0]["turn_id"], 3);
        assert_eq!(events_of(&events, "elicitation-complete").len(), 1);
        c.stop();
    }
    #[tokio::test]
    async fn exit_rejects_pending_requests_and_bounds_stderr() {
        let (c, events) = fake("read line; printf 'diagnostic' >&2; exit 7").await;
        let error = c
            .request("initialize", json!({}), Some(Duration::from_secs(2)))
            .await
            .unwrap_err();
        assert!(error.contains("disconnected") || error.contains("exited"));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(c.pending.lock().unwrap().is_empty());
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|(kind, _)| kind == "exit"));
    }
    #[tokio::test]
    async fn disconnect_clears_waiters_and_is_idempotent() {
        let (c, _) = fake("while read line; do :; done").await;
        let pending_c = c.clone();
        let request =
            tokio::spawn(async move { pending_c.request("session/prompt", json!({}), None).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        c.stop();
        c.stop();
        assert!(tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        assert!(c.pending.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn timeout_removes_waiter_and_bad_stdout_fails() {
        let (c, _) = fake("while read line; do :; done").await;
        assert!(c
            .request("initialize", json!({}), Some(Duration::from_millis(20)))
            .await
            .unwrap_err()
            .contains("timed out"));
        assert!(c.pending.lock().unwrap().is_empty());
        c.stop();
        let (c, events) = fake("read line; echo 'not protocol'; read line").await;
        assert!(c
            .request("initialize", json!({}), Some(Duration::from_secs(2)))
            .await
            .is_err());
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|(kind, value)| kind == "error"
                && value["message"]
                    .as_str()
                    .unwrap()
                    .contains("Invalid ACP stdout")));
    }
}
