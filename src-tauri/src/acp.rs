//! ACP v1 newline-delimited JSON-RPC. Values are retained verbatim so agent
//! extensions and newer session-update variants can reach the frontend.
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tauri::Emitter;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{oneshot, Mutex as AsyncMutex},
};

type Reply = oneshot::Sender<Result<Value, String>>;
type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;
const MAX_FRAME: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub struct Backend {
    active: Mutex<Option<Arc<Connection>>>,
    connecting: AsyncMutex<()>,
}
impl Backend {
    pub async fn shutdown(&self) {
        let active = self.active.lock().unwrap().take();
        if let Some(c) = active {
            c.stop_and_wait().await;
        }
    }
    fn get(&self, id: &str) -> Result<Arc<Connection>, String> {
        self.active
            .lock()
            .unwrap()
            .as_ref()
            .filter(|c| c.id == id && !c.closed.load(Ordering::SeqCst))
            .cloned()
            .ok_or_else(|| "Connection is closed or unknown. Reconnect to the agent.".into())
    }
}
struct Permission {
    rpc_id: Value,
    options: Vec<String>,
}
struct Connection {
    id: String,
    stdin: AsyncMutex<ChildStdin>,
    pending: Mutex<HashMap<u64, Reply>>,
    permissions: Mutex<HashMap<String, Permission>>,
    session: Mutex<Option<String>>,
    modes: Mutex<Vec<String>>,
    models: Mutex<Vec<String>>,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    closed: AtomicBool,
    terminated: AtomicBool,
    can_close: AtomicBool,
    sequence: AtomicU64,
    prompting: AtomicBool,
    emit: Emit,
}
impl Connection {
    fn finish(&self, message: String) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        for (_, tx) in self.pending.lock().unwrap().drain() {
            let _ = tx.send(Err(message.clone()));
        }
        self.permissions.lock().unwrap().clear();
        (self.emit)("exit", json!({"message":message}));
    }
    fn stop(&self) {
        self.finish("Agent disconnected".into());
        if let Some(tx) = self.shutdown.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }
    async fn stop_and_wait(&self) {
        if !self.closed.load(Ordering::SeqCst) && self.can_close.load(Ordering::SeqCst) {
            let session = self.session.lock().unwrap().clone();
            if let Some(session) = session {
                let _ = self.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}})).await;
                let _ = self.cancel_permissions().await;
                if let Err(error) = self
                    .request(
                        "session/close",
                        json!({"sessionId":session}),
                        Some(Duration::from_secs(3)),
                    )
                    .await
                {
                    (self.emit)(
                        "error",
                        json!({"message":format!("Agent session close failed; session durability is not confirmed: {error}")}),
                    );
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
        let id = self.sequence.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            if self.closed.load(Ordering::SeqCst) {
                return Err("Agent connection is closed".into());
            }
            pending.insert(id, tx);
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
                if method == "session/request_permission" {
                    let valid_session = params["sessionId"]
                        .as_str()
                        .is_some_and(|s| self.validate_session(s).is_ok());
                    let options: Vec<String> = params["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|o| o["optionId"].as_str().map(str::to_owned))
                        .collect();
                    if !valid_session || options.is_empty() {
                        return self.send(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}})).await;
                    }
                    let request_id = uuid::Uuid::new_v4().to_string();
                    self.permissions.lock().unwrap().insert(
                        request_id.clone(),
                        Permission {
                            rpc_id: id.clone(),
                            options,
                        },
                    );
                    (self.emit)(
                        "permission",
                        json!({"requestId":request_id,"sessionId":params["sessionId"],"toolCall":params["toolCall"],"options":params["options"]}),
                    );
                    return Ok(());
                }
                return self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Client method not supported; filesystem and terminal capabilities are disabled"}})).await;
            }
            if method == "session/update" {
                (self.emit)("update", params.clone());
            }
        } else if let Some(id) = value["id"].as_u64() {
            if let Some(tx) = self.pending.lock().unwrap().remove(&id) {
                let result = if let Some(error) = value.get("error") {
                    if error["code"] == -32000
                        || error["message"].as_str().is_some_and(|message| {
                            let message = message.to_lowercase();
                            message.contains("auth")
                                || message.contains("sign in")
                                || message.contains("credential")
                        })
                    {
                        Err("Agent authentication is required or failed. Sign in using the agent CLI outside Kernel (for Kit: kit auth login), then reconnect.".into())
                    } else {
                        Err(format!("Agent error: {error}"))
                    }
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
    async fn permission(&self, request_id: &str, option_id: Option<String>) -> Result<(), String> {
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
            permissions.remove(request_id).unwrap()
        };
        let outcome = match option_id {
            Some(id) => json!({"outcome":"selected","optionId":id}),
            None => json!({"outcome":"cancelled"}),
        };
        self.send(json!({"jsonrpc":"2.0","id":permission.rpc_id,"result":{"outcome":outcome}}))
            .await
    }
    async fn cancel_permissions(&self) -> Result<(), String> {
        let ids: Vec<_> = self.permissions.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.permission(&id, None).await?;
        }
        Ok(())
    }
}

async fn spawn(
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
    let mut child = command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            format!("Cannot launch {executable}: {e}. Check the executable path and arguments.")
        })?;
    let pid = child.id();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let c = Arc::new(Connection {
        id,
        stdin: AsyncMutex::new(child.stdin.take().unwrap()),
        pending: Mutex::new(HashMap::new()),
        permissions: Mutex::new(HashMap::new()),
        session: Mutex::new(None),
        modes: Mutex::new(Vec::new()),
        models: Mutex::new(Vec::new()),
        shutdown: Mutex::new(Some(shutdown_tx)),
        closed: AtomicBool::new(false),
        terminated: AtomicBool::new(false),
        can_close: AtomicBool::new(false),
        sequence: AtomicU64::new(1),
        prompting: AtomicBool::new(false),
        emit,
    });
    let diagnostics = Arc::new(Mutex::new(Vec::<u8>::new()));
    let tail = diagnostics.clone();
    let stderr_task = tokio::spawn(async move {
        let mut bytes = [0; 2048];
        while let Ok(n) = stderr.read(&mut bytes).await {
            if n == 0 {
                break;
            }
            let mut tail = tail.lock().unwrap();
            tail.extend_from_slice(&bytes[..n]);
            let excess = tail.len().saturating_sub(8192);
            tail.drain(..excess);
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
                (reader_c.emit)("error", json!({"message":message}));
                reader_c.stop();
                break;
            }
        }
    });
    let process_c = c.clone();
    tokio::spawn(async move {
        let status = tokio::select! {
            status = child.wait() => status.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string()),
            _ = shutdown_rx => {
                // EOF lets agents flush transcripts and release durable-session locks.
                let _ = process_c.stdin.lock().await.shutdown().await;
                if tokio::time::timeout(Duration::from_secs(3), child.wait()).await.is_err() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                "disconnected".into()
            }
        };
        #[cfg(unix)]
        if let Some(pid) = pid {
            // The child has its own process group; terminate any descendants too.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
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

#[tauri::command]
pub async fn acp_connect(
    app: tauri::AppHandle,
    state: tauri::State<'_, Backend>,
    executable: String,
    args: Vec<String>,
    cwd: String,
    session_id: Option<String>,
) -> Result<Value, String> {
    let _guard = state.connecting.lock().await;
    let previous = state.active.lock().unwrap().take();
    if let Some(previous) = previous {
        previous.stop_and_wait().await;
    }
    let id = uuid::Uuid::new_v4().to_string();
    let event_id = id.clone();
    let emit: Emit = Arc::new(move |kind, data| {
        let _ = app.emit(
            "acp-event",
            json!({"connectionId":event_id,"kind":kind,"data":data}),
        );
    });
    let c = spawn(id, &executable, &args, &cwd, emit).await?;
    *state.active.lock().unwrap() = Some(c.clone());
    let result = initialize(&c, &cwd, session_id).await;
    if result.is_err() {
        c.stop();
    }
    result
}
async fn initialize(
    c: &Connection,
    cwd: &str,
    session_id: Option<String>,
) -> Result<Value, String> {
    let timeout = Some(Duration::from_secs(30));
    let init = c.request("initialize", json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"kernel","version":env!("CARGO_PKG_VERSION")}}), timeout).await?;
    if init["protocolVersion"] != 1 {
        return Err("Agent did not negotiate ACP protocol version 1".into());
    }
    c.can_close.store(
        init["agentCapabilities"]["sessionCapabilities"]["close"].is_object(),
        Ordering::SeqCst,
    );
    let session = if let Some(id) = session_id {
        if init["agentCapabilities"]["loadSession"] != true {
            return Err(
                "This agent does not support session/load. Start a new session instead.".into(),
            );
        }
        *c.session.lock().unwrap() = Some(id.clone());
        let result = c
            .request(
                "session/load",
                json!({"sessionId":id,"cwd":cwd,"mcpServers":[]}),
                timeout,
            )
            .await?;
        let mut result = result
            .as_object()
            .cloned()
            .ok_or("Invalid session/load response")?;
        result.insert("sessionId".into(), json!(id));
        Value::Object(result)
    } else {
        c.request("session/new", json!({"cwd":cwd,"mcpServers":[]}), timeout)
            .await?
    };
    let id = session["sessionId"]
        .as_str()
        .ok_or("Agent did not return a sessionId")?;
    *c.session.lock().unwrap() = Some(id.into());
    *c.modes.lock().unwrap() = advertised_ids(&session["modes"]["availableModes"], "id");
    *c.models.lock().unwrap() = advertised_ids(&session["models"]["availableModels"], "modelId");
    Ok(
        json!({"connectionId":c.id,"sessionId":id,"agentInfo":init["agentInfo"],"agentCapabilities":init["agentCapabilities"],"modes":session["modes"],"models":session["models"],"configOptions":session["configOptions"]}),
    )
}
fn advertised_ids(values: &Value, field: &str) -> Vec<String> {
    values
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value[field].as_str().map(str::to_owned))
        .collect()
}
async fn set_selection(
    c: &Connection,
    session_id: &str,
    id: &str,
    model: bool,
) -> Result<Value, String> {
    c.validate_session(session_id)?;
    let allowed = if model { &c.models } else { &c.modes };
    if !allowed
        .lock()
        .unwrap()
        .iter()
        .any(|available| available == id)
    {
        return Err(format!(
            "The agent did not advertise this {} for the current session",
            if model { "model" } else { "mode" }
        ));
    }
    let (method, params) = if model {
        (
            "session/set_model",
            json!({"sessionId":session_id,"modelId":id}),
        )
    } else {
        (
            "session/set_mode",
            json!({"sessionId":session_id,"modeId":id}),
        )
    };
    c.request(method, params, Some(Duration::from_secs(30)))
        .await
}
#[tauri::command]
pub async fn acp_set_mode(
    state: tauri::State<'_, Backend>,
    connection_id: String,
    session_id: String,
    mode_id: String,
) -> Result<Value, String> {
    let c = state.get(&connection_id)?;
    set_selection(&c, &session_id, &mode_id, false).await
}
#[tauri::command]
pub async fn acp_set_model(
    state: tauri::State<'_, Backend>,
    connection_id: String,
    session_id: String,
    model_id: String,
) -> Result<Value, String> {
    let c = state.get(&connection_id)?;
    set_selection(&c, &session_id, &model_id, true).await
}
#[tauri::command]
pub async fn acp_prompt(
    state: tauri::State<'_, Backend>,
    connection_id: String,
    session_id: String,
    text: String,
) -> Result<Value, String> {
    let c = state.get(&connection_id)?;
    c.validate_session(&session_id)?;
    if c.prompting.swap(true, Ordering::SeqCst) {
        return Err("A prompt is already running".into());
    }
    let result = c
        .request(
            "session/prompt",
            json!({"sessionId":session_id,"prompt":[{"type":"text","text":text}]}),
            None,
        )
        .await;
    c.prompting.store(false, Ordering::SeqCst);
    let _ = c.cancel_permissions().await;
    result
}
#[tauri::command]
pub async fn acp_cancel(
    state: tauri::State<'_, Backend>,
    connection_id: String,
    session_id: String,
) -> Result<(), String> {
    let c = state.get(&connection_id)?;
    c.validate_session(&session_id)?;
    c.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session_id}}))
        .await?;
    c.cancel_permissions().await
}
#[tauri::command]
pub async fn acp_disconnect(
    state: tauri::State<'_, Backend>,
    connection_id: String,
) -> Result<(), String> {
    let c = state.get(&connection_id)?;
    let _ = c.cancel_permissions().await;
    c.stop_and_wait().await;
    Ok(())
}
#[tauri::command]
pub async fn acp_permission(
    state: tauri::State<'_, Backend>,
    connection_id: String,
    request_id: String,
    option_id: Option<String>,
) -> Result<(), String> {
    state
        .get(&connection_id)?
        .permission(&request_id, option_id)
        .await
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
        .await
        .unwrap();
        (c, events)
    }
    #[tokio::test]
    #[ignore = "launches installed Kit and creates a real empty session; no paid prompt"]
    async fn real_kit_initialize_new_load_smoke() {
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        let cwd = cwd.to_str().unwrap();
        let args = vec!["acp".into(), "--root".into(), cwd.into()];
        // Discard all agent events: neither credentials nor diagnostics are printed.
        let emit: Emit = Arc::new(|_, _| {});
        let first = spawn("kit-new".into(), "kit", &args, cwd, emit.clone())
            .await
            .expect("Kit launch failed");
        let created = initialize(&first, cwd, None).await;
        first.stop_and_wait().await;
        assert!(
            created.is_ok(),
            "Kit initialize/session-new failed (details withheld)"
        );
        let created = created.unwrap();
        assert_eq!(
            created["agentCapabilities"]["loadSession"], true,
            "Kit must advertise loadSession for this smoke test"
        );
        let session_id = created["sessionId"].as_str().unwrap().to_owned();
        let second = spawn("kit-load".into(), "kit", &args, cwd, emit)
            .await
            .expect("Kit relaunch failed");
        let loaded = initialize(&second, cwd, Some(session_id.clone())).await;
        second.stop_and_wait().await;
        assert!(
            loaded.is_ok(),
            "Kit initialize/session-load failed (details withheld)"
        );
        assert_eq!(loaded.unwrap()["sessionId"], session_id);
    }
    #[tokio::test]
    async fn selections_require_advertised_ids_and_use_acp_methods() {
        let (c, _) = fake(r#"
read line
case "$line" in *session/set_mode*modeId*) echo '{"jsonrpc":"2.0","id":1,"result":{}}';; *) exit 1;; esac
read line
case "$line" in *session/set_model*modelId*) echo '{"jsonrpc":"2.0","id":2,"result":{}}';; *) exit 1;; esac
read line
"#).await;
        *c.session.lock().unwrap() = Some("s".into());
        assert!(set_selection(&c, "s", "ask", false).await.is_err());
        assert!(set_selection(&c, "s", "model", true).await.is_err());
        *c.modes.lock().unwrap() = vec!["ask".into()];
        *c.models.lock().unwrap() = vec!["model".into()];
        assert!(set_selection(&c, "wrong", "ask", false).await.is_err());
        assert!(set_selection(&c, "s", "ask", false).await.is_ok());
        assert!(set_selection(&c, "s", "model", true).await.is_ok());
        c.stop();
    }
    #[tokio::test]
    async fn initialize_and_prompt_over_stdio() {
        let (c, events) = fake(r#"
read line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{},"agentInfo":{"name":"fake"}}}'
read line
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","modes":{"currentModeId":"ask"}}}'
read line
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello"}}}}'
echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
read line
"#).await;
        let init = initialize(&c, "/tmp", None).await.unwrap();
        assert_eq!(init["sessionId"], "s1");
        assert_eq!(init["modes"]["currentModeId"], "ask");
        let reply = c
            .request(
                "session/prompt",
                json!({"sessionId":"s1","prompt":[{"type":"text","text":"hi"}]}),
                Some(Duration::from_secs(2)),
            )
            .await
            .unwrap();
        assert_eq!(reply["stopReason"], "end_turn");
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|(kind, _)| kind == "update"));
        c.stop();
    }
    #[tokio::test]
    async fn load_replays_updates_and_preserves_session_id() {
        let (c, events) = fake(r#"
read line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}'
read line
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"existing","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"earlier"}}}}'
echo '{"jsonrpc":"2.0","id":2,"result":{}}'
read line
"#).await;
        let init = initialize(&c, "/tmp", Some("existing".into()))
            .await
            .unwrap();
        assert_eq!(init["sessionId"], "existing");
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|(kind, _)| kind == "update"));
        c.stop();
    }
    #[tokio::test]
    async fn unsupported_load_is_actionable() {
        let (c, _) = fake("read line; echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}'; read line").await;
        assert!(initialize(&c, "/tmp", Some("old".into()))
            .await
            .unwrap_err()
            .contains("Start a new session"));
        c.stop();
    }
    #[tokio::test]
    async fn permissions_reject_unknown_options_and_cancel_explicitly() {
        let (c, events) = fake("while read line; do :; done").await;
        *c.session.lock().unwrap() = Some("s".into());
        c.message(json!({"jsonrpc":"2.0","id":"agent-1","method":"session/request_permission","params":{"sessionId":"s","toolCall":{"title":"test"},"options":[{"optionId":"yes","kind":"allow_once","name":"Allow"}]}})).await.unwrap();
        let id = events.lock().unwrap()[0].1["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(c.permission(&id, Some("unknown".into())).await.is_err());
        assert_eq!(c.permissions.lock().unwrap().len(), 1);
        c.cancel_permissions().await.unwrap();
        assert!(c.permissions.lock().unwrap().is_empty());
        assert!(c.permission(&id, Some("yes".into())).await.is_err());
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
