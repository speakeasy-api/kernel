//! Each opted-in ACP connection supplies its own stdio MCP server. The helper
//! only relays bytes. The host owns the grant and routes calls to the local UI.
use super::{Backend, Emit};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Manager,
    Child,
}

/// Invoked by an ACP harness, not by the desktop application. EOF on either
/// side terminates the relay, even if the other direction is blocked reading.
pub fn management_stdio() -> io::Result<()> {
    use std::io::Write;
    let invalid = || io::Error::other("Missing Kernel management endpoint");
    let port: u16 = std::env::var("KRNL_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)?;
    let token = std::env::var("KRNL_TOKEN").map_err(|_| invalid())?;
    let mut stream = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))?;
    stream.write_all(token.as_bytes())?;
    let mut tx = stream.try_clone()?;
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut tx);
        let _ = tx.shutdown(std::net::Shutdown::Both);
    });
    io::copy(&mut stream, &mut io::stdout().lock())?;
    Ok(())
}

struct Pending {
    rpc_id: Value,
    replies: mpsc::UnboundedSender<Value>,
}

type Calls = Arc<Mutex<HashMap<String, Pending>>>;

pub(super) struct Server {
    pub role: Role,
    descriptor: Value,
    calls: Calls,
    task: JoinHandle<()>,
}

impl Server {
    pub async fn start(role: Role, emit: Emit) -> io::Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let token = Uuid::new_v4().to_string();
        let descriptor = json!({
            "name":"kernel", "command": std::env::current_exe()?, "args":["--management-stdio"],
            "env":[{"name":"KRNL_PORT","value":listener.local_addr()?.port().to_string()},
                   {"name":"KRNL_TOKEN","value":token}]
        });
        let calls = Calls::default();
        let pending = calls.clone();
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = clients.join_next(), if !clients.is_empty() => (),
                    accepted = listener.accept() => {
                        let Ok((socket, _)) = accepted else { break };
                        clients.spawn(serve(socket, token.clone(), role, emit.clone(), pending.clone()));
                    }
                }
            }
        });
        Ok(Self {
            role,
            descriptor,
            calls,
            task,
        })
    }

    pub fn inject(&self, params: &mut Value, v2: bool) {
        let mut descriptor = self.descriptor.clone();
        if v2 {
            descriptor["type"] = json!("stdio");
        }
        params["mcpServers"] = json!([descriptor]);
    }

    pub fn stop(&self) {
        self.task.abort();
        self.calls.lock().unwrap().clear();
    }

    fn reply(&self, request: &str, result: Value, error: Option<String>) -> Result<(), String> {
        let pending = self
            .calls
            .lock()
            .unwrap()
            .remove(request)
            .ok_or("Unknown management request")?;
        let failed = error.is_some();
        let text = error.unwrap_or_else(|| result.to_string());
        pending
            .replies
            .send(json!({"jsonrpc":"2.0","id":pending.rpc_id,
            "result":{"content":[{"type":"text","text":text}],"isError":failed}}))
            .map_err(|_| "Management client disconnected".into())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Backend {
    pub(crate) fn management_reply(
        &self,
        connection: &str,
        request: &str,
        result: Value,
        error: Option<String>,
    ) -> Result<(), String> {
        let c = self.get(connection)?;
        c.management
            .get()
            .ok_or("Session management is disabled")?
            .reply(request, result, error)
    }

    #[cfg(unix)]
    pub(crate) fn management_disconnected(&self) {
        for c in self.connections.lock().unwrap().values() {
            if let Some(server) = c.management.get() {
                let requests = server
                    .calls
                    .lock()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                for id in requests {
                    let _ = server.reply(
                        &id,
                        Value::Null,
                        Some(
                            "Kernel desktop disconnected. Check session state before retrying."
                                .into(),
                        ),
                    );
                }
            }
        }
    }
}

fn tools(role: Role) -> Vec<Value> {
    let target =
        json!({"sessionId":{"type":"string","description":"Session ID from list_sessions"}});
    let prompt = json!({"type":"string","minLength":1});
    let mut spawn = json!({"name":{"type":"string"},"prompt":prompt});
    spawn["settings"] = json!({
        "type":"object",
        "additionalProperties":{"type":["string","boolean"]},
        "description":r#"Override any session config ID with a select value or boolean before prompting, e.g. {"reasoning_effort":"high"} for Kit. See list_harnesses for current options. Model is applied first; unconfirmed overrides fail before prompting."#
    });
    let mut tools = vec![];
    let mut add = |name: &str, description: &str, properties: Value, required: &[&str]| {
        tools.push(json!({"name":name,"description":description,"inputSchema":{
            "type":"object","properties":properties,"required":required,"additionalProperties":false}}));
    };
    if role == Role::Manager {
        add(
            "list_sessions",
            "List Kernel sessions, including children, errors and reasons a session is blocked.",
            json!({}),
            &[],
        );
        add(
            "list_harnesses",
            "List installed local harnesses and saved profiles for spawn_session, including profile settings and the current harness’s option IDs, values and choices.",
            json!({}),
            &[],
        );
        let mut fresh = spawn.clone();
        fresh["harness"] = json!({"type":"string","minLength":1,"description":"Harness ID from list_harnesses. Uses harness defaults."});
        fresh["model"] = json!({"type":"string","minLength":1,"description":"Optional model ID to override the harness, inherited or profile model before prompting."});
        fresh["profile"] = json!({"type":"string","minLength":1,"description":"Saved profile ID from list_harnesses. Selects both harness and settings."});
        let wait =
            "Wait for its answer. For long tasks set the outer tool timeout_seconds to 3600.";
        add(
            "spawn_session",
            &format!("Start a Kernel-managed child visible in the sidebar. Use this for Kernel sessions instead of a shell command. Pass either harness or profile from list_harnesses, or omit both to inherit this session’s harness and settings. {wait}"),
            fresh,
            &["prompt"],
        );
        add(
            "fork_session",
            &format!("Fork this session’s saved context and settings if supported, with optional settings overrides. {wait}"),
            spawn,
            &["prompt"],
        );
        let mut message = target.clone();
        message["prompt"] = prompt;
        add(
            "prompt_session",
            &format!("Prompt another active session. {wait}"),
            message,
            &["sessionId", "prompt"],
        );
        add(
            "activate_session",
            "Resume an inactive session in the background.",
            target.clone(),
            &["sessionId"],
        );
        add(
            "close_session",
            "Disconnect an idle session without archiving it.",
            target,
            &["sessionId"],
        );
        add(
            "archive_session",
            "Archive an idle session by ID, or use 'self' to archive after your final reply.",
            json!({"sessionId":{"type":"string"}}),
            &["sessionId"],
        );
    } else {
        add(
            "archive_session",
            "Archive this session after your final reply.",
            json!({"sessionId":{"type":"string","enum":["self"]}}),
            &["sessionId"],
        );
    }
    tools
}

async fn serve(
    mut socket: TcpStream,
    token: String,
    role: Role,
    emit: Emit,
    calls: Calls,
) -> io::Result<()> {
    let mut auth = vec![0; token.len()];
    tokio::time::timeout(Duration::from_secs(5), socket.read_exact(&mut auth)).await??;
    if auth != token.as_bytes() {
        return Ok(());
    }
    let (read, mut write) = socket.split();
    let mut reader = BufReader::new(read);
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let definitions = tools(role);
    // Keep reading pings, cancellations and independent requests while any
    // number of tool calls wait for the corresponding ACP turns to finish.
    let receive = async {
        loop {
            const LIMIT: usize = 1024 * 1024;
            let mut line = vec![];
            let n = (&mut reader)
                .take((LIMIT + 1) as u64)
                .read_until(b'\n', &mut line)
                .await?;
            if n == 0 || n > LIMIT {
                return Ok::<_, io::Error>(());
            }
            let request: Value = serde_json::from_slice(&line)?;
            let params = &request["params"];
            let method = request["method"].as_str().unwrap_or_default();
            let Some(id) = request.get("id") else {
                if method == "notifications/cancelled" {
                    calls.lock().unwrap().retain(|_, p| {
                        !tx.same_channel(&p.replies) || p.rpc_id != params["requestId"]
                    });
                }
                continue;
            };
            let mut response = json!({"jsonrpc":"2.0","id":id});
            match method {
                "initialize" => {
                    response["result"] = json!({
                        "protocolVersion":params["protocolVersion"], "capabilities":{"tools":{}},
                        "serverInfo":{"name":"kernel","version":env!("CARGO_PKG_VERSION")}
                    })
                }
                "ping" => response["result"] = json!({}),
                "tools/list" => response["result"] = json!({"tools":definitions}),
                "tools/call" => {
                    let name = &params["name"];
                    let args = params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    if args.is_object()
                        && definitions.iter().any(|tool| tool["name"] == *name)
                        && (role == Role::Manager || args["sessionId"] == "self")
                    {
                        let request_id = Uuid::new_v4().to_string();
                        calls.lock().unwrap().insert(
                            request_id.clone(),
                            Pending {
                                rpc_id: id.clone(),
                                replies: tx.clone(),
                            },
                        );
                        emit(
                            "management",
                            json!({"requestId":request_id,"name":name,"arguments":args}),
                        );
                        continue;
                    }
                    response["error"] = json!({"code":-32602,"message":"Unknown or unauthorized Kernel tool or arguments"});
                }
                _ => response["error"] = json!({"code":-32601,"message":"Method not found"}),
            }
            let _ = tx.send(response);
        }
    };
    let send = async {
        while let Some(reply) = rx.recv().await {
            let mut bytes = serde_json::to_vec(&reply)?;
            bytes.push(b'\n');
            write.write_all(&bytes).await?;
        }
        Ok(())
    };
    let result = tokio::select! { r = receive => r, r = send => r };
    calls
        .lock()
        .unwrap()
        .retain(|_, p| !tx.same_channel(&p.replies));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    async fn client(server: &Server) -> BufReader<TcpStream> {
        let env = &server.descriptor["env"];
        let port: u16 = env[0]["value"].as_str().unwrap().parse().unwrap();
        let mut stream = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        stream
            .write_all(env[1]["value"].as_str().unwrap().as_bytes())
            .await
            .unwrap();
        BufReader::new(stream)
    }

    async fn send(client: &mut BufReader<TcpStream>, id: u64, method: &str, params: Value) {
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        client
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn response(client: &mut BufReader<TcpStream>) -> Value {
        let mut data = String::new();
        timeout(Duration::from_secs(2), client.read_line(&mut data))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&data).unwrap()
    }

    #[tokio::test]
    async fn concurrent_calls_wait_for_matching_replies() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = Server::start(
            Role::Manager,
            Arc::new(move |kind, data| {
                assert_eq!(kind, "management");
                tx.send(data).unwrap();
            }),
        )
        .await
        .unwrap();
        let mut socket = client(&server).await;
        send(
            &mut socket,
            1,
            "initialize",
            json!({"protocolVersion":"2025-06-18"}),
        )
        .await;
        assert!(response(&mut socket).await["result"]["capabilities"]["tools"].is_object());
        send(&mut socket, 2, "tools/list", json!({})).await;
        let list = response(&mut socket).await;
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<_> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "list_sessions",
                "list_harnesses",
                "spawn_session",
                "fork_session",
                "prompt_session",
                "activate_session",
                "close_session",
                "archive_session"
            ]
        );
        for selector in ["harness", "profile", "model"] {
            assert_eq!(
                tools[2]["inputSchema"]["properties"][selector]["type"],
                "string"
            );
            assert!(tools[3]["inputSchema"]["properties"][selector].is_null());
        }
        for tool in &tools[2..=3] {
            let settings = &tool["inputSchema"]["properties"]["settings"];
            assert_eq!(settings["type"], "object");
            assert_eq!(
                settings["additionalProperties"]["type"],
                json!(["string", "boolean"])
            );
        }
        for id in [3, 4] {
            send(
                &mut socket,
                id,
                "tools/call",
                json!({"name":"spawn_session","arguments":{"prompt":"Review","settings":{"reasoning_effort":"high","toggle":false}}}),
            )
            .await;
        }
        send(&mut socket, 5, "ping", json!({})).await;
        assert_eq!(response(&mut socket).await["id"], 5);
        let first = rx.try_recv().unwrap();
        let second = rx.try_recv().unwrap();
        assert_eq!(first["arguments"]["prompt"], "Review");
        assert_eq!(first["arguments"]["settings"]["reasoning_effort"], "high");
        assert_eq!(first["arguments"]["settings"]["toggle"], false);
        server
            .reply(
                second["requestId"].as_str().unwrap(),
                json!({"answer":"OK"}),
                None,
            )
            .unwrap();
        server
            .reply(
                first["requestId"].as_str().unwrap(),
                Value::Null,
                Some("Busy".into()),
            )
            .unwrap();
        let ok = response(&mut socket).await;
        assert_eq!(ok["id"], 4);
        assert_eq!(ok["result"]["content"][0]["text"], r#"{"answer":"OK"}"#);
        let error = response(&mut socket).await;
        assert_eq!(error["id"], 3);
        assert_eq!(error["result"]["isError"], true);
        server.stop();
        assert_eq!(
            timeout(Duration::from_secs(2), socket.read(&mut [0]))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn child_can_only_archive_itself() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = Server::start(Role::Child, Arc::new(move |_, data| tx.send(data).unwrap()))
            .await
            .unwrap();
        let mut socket = client(&server).await;
        send(&mut socket, 1, "tools/list", json!({})).await;
        let list = response(&mut socket).await;
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(list["result"]["tools"][0]["name"], "archive_session");
        for (name, target) in [("spawn_session", "self"), ("archive_session", "parent")] {
            send(
                &mut socket,
                2,
                "tools/call",
                json!({"name":name,"arguments":{"sessionId":target}}),
            )
            .await;
            assert_eq!(response(&mut socket).await["error"]["code"], -32602);
        }
        assert!(rx.try_recv().is_err());
        send(
            &mut socket,
            3,
            "tools/call",
            json!({"name":"archive_session","arguments":{"sessionId":"self"}}),
        )
        .await;
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event["name"], "archive_session");
    }
}
