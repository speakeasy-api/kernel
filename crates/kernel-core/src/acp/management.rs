//! Each opted-in ACP connection supplies its own stdio MCP server. The helper
//! only relays bytes. The host owns the grant and routes calls to the local UI.
use super::{Backend, Emit};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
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

enum Request {
    Tool,
    Resource,
    Subscribe(String),
}

struct Pending {
    rpc_id: Value,
    client: Uuid,
    request: Request,
}

struct Client {
    initialized: bool,
    replies: mpsc::UnboundedSender<Value>,
    subscriptions: HashSet<String>,
}

#[derive(Default)]
struct Routing {
    pending: HashMap<String, Pending>,
    clients: HashMap<Uuid, Client>,
}

type Routes = Arc<Mutex<Routing>>;

pub(super) struct Server {
    pub role: Role,
    descriptor: Value,
    routes: Routes,
    task: JoinHandle<()>,
}

// A compatible desktop update can replace the on-disk executable while this
// host lives on. Resolve the launcher before the old binary is moved/unlinked.
pub(crate) fn launcher() -> io::Result<&'static std::path::Path> {
    static PATH: std::sync::LazyLock<io::Result<std::path::PathBuf>> =
        std::sync::LazyLock::new(std::env::current_exe);
    PATH.as_deref().map_err(io::Error::other)
}

impl Server {
    pub async fn start(role: Role, emit: Emit) -> io::Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let token = Uuid::new_v4().to_string();
        let descriptor = json!({
            "name":"kernel", "command": launcher()?, "args":["--management-stdio"],
            "env":[{"name":"KRNL_PORT","value":listener.local_addr()?.port().to_string()},
                   {"name":"KRNL_TOKEN","value":token}]
        });
        let routes = Routes::default();
        let routing = routes.clone();
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = clients.join_next(), if !clients.is_empty() => (),
                    accepted = listener.accept() => {
                        let Ok((socket, _)) = accepted else { break };
                        clients.spawn(serve(socket, token.clone(), role, emit.clone(), routing.clone()));
                    }
                }
            }
        });
        Ok(Self {
            role,
            descriptor,
            routes,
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
        *self.routes.lock().unwrap() = Routing::default();
    }

    fn reply(&self, request: &str, result: Value, error: Option<String>) -> Result<(), String> {
        let mut routes = self.routes.lock().unwrap();
        let pending = routes
            .pending
            .remove(request)
            .ok_or("Unknown management request")?;
        let client = routes
            .clients
            .get_mut(&pending.client)
            .ok_or("Management client disconnected")?;
        let mut response = json!({"jsonrpc":"2.0","id":pending.rpc_id});
        if matches!(pending.request, Request::Tool) {
            let failed = error.is_some();
            let text = error.unwrap_or_else(|| result.to_string());
            response["result"] = json!({"content":[{"type":"text","text":text}],"isError":failed});
        } else if let Some(message) = error {
            response["error"] = json!({"code":-32002,"message":message});
        } else {
            // Only a successful desktop authorization can create a subscription.
            if let Request::Subscribe(uri) = pending.request {
                client.subscriptions.insert(uri);
            }
            response["result"] = result;
        }
        client
            .replies
            .send(response)
            .map_err(|_| "Management client disconnected".into())
    }

    fn notify(&self, uri: Option<&str>) {
        let notification = match uri {
            Some(uri) => {
                json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":uri}})
            }
            None => json!({"jsonrpc":"2.0","method":"notifications/resources/list_changed"}),
        };
        for client in self.routes.lock().unwrap().clients.values() {
            if uri.map_or(client.initialized, |key| client.subscriptions.contains(key)) {
                let _ = client.replies.send(notification.clone());
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Backend {
    pub(crate) fn management_notify(
        &self,
        connection: &str,
        uri: Option<&str>,
    ) -> Result<(), String> {
        self.get(connection)?
            .management
            .get()
            .ok_or("Session management is disabled")?
            .notify(uri);
        Ok(())
    }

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
                    .routes
                    .lock()
                    .unwrap()
                    .pending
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

const SKILL_URI: &str = "skill://kernel/kernel-sessions/SKILL.md";

// Kit surfaces MCP skill metadata even when it doesn't activate remote skills.
// Keep the role-specific summary actionable without fetching the full resource.
fn skill_summary(role: Role) -> &'static str {
    match role {
        Role::Manager => "Coordinate Kernel sessions via kernel MCP. Use list_harnesses, then spawn_session or fork_session with settings and wait:false, never shell substitutes. Subscribe to resourceUri, read immediately and on updates. Without subscriptions, use send_message to request milestones and completion by DM to 'parent'. Answer known child ask_user choices with answer_question; ask the user for unresolved decisions. Read skill://kernel/kernel-sessions/SKILL.md for details.",
        Role::Child => "Collaborate in a Kernel child session via kernel MCP. Subscribe to sibling resource URIs and read on updates. For blockers or when subscriptions are unavailable, use send_message with sessionId 'parent' to report progress and completion. Kit ask_user questions go to the parent; permissions stay with the user. Read skill://kernel/kernel-sessions/SKILL.md for details.",
    }
}

fn skill(role: Role) -> String {
    format!(
        "---\nname: kernel-sessions\ndescription: {}\n---\n\n{}",
        skill_summary(role),
        include_str!("kernel-sessions.md")
    )
}

fn tools(role: Role) -> Vec<Value> {
    let target =
        json!({"sessionId":{"type":"string","description":"Session ID from list_sessions"}});
    let prompt = json!({"type":"string","minLength":1});
    let mut spawn = json!({"name":{"type":"string"},"prompt":prompt});
    spawn["wait"] = json!({"type":"boolean","default":true,"description":"Use false to return sessionId and resourceUri immediately. Subscribe to the MCP resource, then read it now and on each update for progress, questions and the final response. Use answer_question for child questions."});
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
        let wait = "By default waits for its answer. For long tasks set the outer tool timeout_seconds to 3600 or use wait:false to subscribe to the session resource and answer child questions.";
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
            "Prompt another active session and wait for its answer. For long tasks set the outer tool timeout_seconds to 3600.",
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
            "Close an idle session without archiving it. This ends its process; activate_session resumes it.",
            target,
            &["sessionId"],
        );
        add(
            "archive_session",
            "Archive an idle session by ID, or use 'self' to archive after your final reply.",
            json!({"sessionId":{"type":"string"}}),
            &["sessionId"],
        );
        add(
            "answer_question",
            "Answer a pending ask_user question from your direct child. Read its session resource for requestId, question IDs and options. This does not grant permissions.",
            json!({
                "sessionId":{"type":"string","minLength":1},
                "requestId":{"type":"string","minLength":1},
                "answers":{"type":"array","minItems":1,"items":{
                    "type":"object","additionalProperties":false,"required":["questionId","optionIds"],
                    "properties":{
                        "questionId":{"type":"string"},
                        "optionIds":{"type":"array","items":{"type":"string"}},
                        "custom":{"type":"string"}
                    }
                }}
            }),
            &["sessionId","requestId","answers"],
        );
    } else {
        add(
            "archive_session",
            "Archive this session after your final reply.",
            json!({"sessionId":{"type":"string","enum":["self"]}}),
            &["sessionId"],
        );
    }
    add(
        "send_message",
        "Notify another session in this family via session input without waiting for a reply. A child can use 'parent' as sessionId. Find session IDs via Kernel MCP resources.",
        json!({"sessionId":{"type":"string","minLength":1},"message":{"type":"string","minLength":1}}),
        &["sessionId","message"],
    );
    tools
}

async fn serve(
    mut socket: TcpStream,
    token: String,
    role: Role,
    emit: Emit,
    routes: Routes,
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
    let client = Uuid::new_v4();
    let forward = |id: &Value, name: &str, args: Value, request: Request| {
        let request_id = Uuid::new_v4().to_string();
        routes.lock().unwrap().pending.insert(
            request_id.clone(),
            Pending {
                rpc_id: id.clone(),
                client,
                request,
            },
        );
        emit(
            "management",
            json!({"requestId":request_id,"name":name,"arguments":args}),
        );
    };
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
                    routes
                        .lock()
                        .unwrap()
                        .pending
                        .retain(|_, p| p.client != client || p.rpc_id != params["requestId"]);
                }
                continue;
            };
            let mut response = json!({"jsonrpc":"2.0","id":id});
            match method {
                "initialize" => {
                    response["result"] = json!({
                        "protocolVersion":params["protocolVersion"], "capabilities":{
                            "tools":{},"resources":{"subscribe":true,"listChanged":true},
                            "extensions":{"io.modelcontextprotocol/skills":{}}
                        },
                        "instructions":skill(role),
                        "serverInfo":{"name":"kernel","version":env!("CARGO_PKG_VERSION")}
                    });
                    // Queue the initialize response before any list-change notifications.
                    if let Some(socket) = routes.lock().unwrap().clients.get_mut(&client) {
                        let _ = socket.replies.send(response);
                        socket.initialized = true;
                    }
                    continue;
                }
                "ping" => response["result"] = json!({}),
                "skills/list" => {
                    response["result"] = json!({
                        "resultType":"complete", "skills":[{
                            "uri":SKILL_URI, "resources":"dynamic",
                            "frontmatter":{"name":"kernel-sessions","description":skill_summary(role)}
                        }]
                    })
                }
                "resources/read" if params["uri"] == SKILL_URI => {
                    response["result"] = json!({
                        "contents":[{"uri":SKILL_URI,"mimeType":"text/markdown","text":skill(role)}]
                    })
                }
                "resources/templates/list" => response["result"] = json!({"resourceTemplates":[]}),
                "resources/list" => {
                    forward(
                        id,
                        method,
                        request.get("params").cloned().unwrap_or_else(|| json!({})),
                        Request::Resource,
                    );
                    continue;
                }
                "resources/read" | "resources/subscribe" | "resources/unsubscribe" => {
                    let Some(uri) = params["uri"].as_str().filter(|uri| !uri.is_empty()) else {
                        response["error"] = json!({"code":-32602,"message":"Missing resource URI"});
                        let _ = tx.send(response);
                        continue;
                    };
                    if method == "resources/unsubscribe" {
                        let mut routes = routes.lock().unwrap();
                        if let Some(socket) = routes.clients.get_mut(&client) {
                            socket.subscriptions.remove(uri);
                        }
                        // An earlier subscribe may still be awaiting authorization.
                        for call in routes.pending.values_mut() {
                            if call.client == client
                                && matches!(&call.request, Request::Subscribe(key) if key == uri)
                            {
                                call.request = Request::Resource;
                            }
                        }
                        response["result"] = json!({});
                    } else {
                        let kind = if method == "resources/subscribe" {
                            Request::Subscribe(uri.into())
                        } else {
                            Request::Resource
                        };
                        forward(id, method, params.clone(), kind);
                        continue;
                    }
                }
                "tools/list" => response["result"] = json!({"tools":definitions}),
                "tools/call" => {
                    let name = params["name"].as_str().unwrap_or_default();
                    let args = params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    if args.is_object()
                        && definitions.iter().any(|tool| tool["name"] == name)
                        && (role == Role::Manager
                            || name == "send_message"
                            || args["sessionId"] == "self")
                    {
                        forward(id, name, args, Request::Tool);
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
    routes.lock().unwrap().clients.insert(
        client,
        Client {
            initialized: false,
            replies: tx.clone(),
            subscriptions: HashSet::new(),
        },
    );
    let result = tokio::select! { r = receive => r, r = send => r };
    let mut routes = routes.lock().unwrap();
    routes.clients.remove(&client);
    routes.pending.retain(|_, p| p.client != client);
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
                "archive_session",
                "answer_question",
                "send_message"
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
            assert_eq!(tool["inputSchema"]["properties"]["wait"]["default"], true);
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
    async fn each_role_receives_the_collaboration_skill() {
        for role in [Role::Manager, Role::Child] {
            let server = Server::start(role, Arc::new(|_, _| panic!("unexpected UI request")))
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
            let init = response(&mut socket).await;
            assert!(
                init["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/skills"]
                    .is_object()
            );
            send(&mut socket, 2, "skills/list", json!({})).await;
            let list = response(&mut socket).await;
            let entry = &list["result"]["skills"][0];
            assert_eq!(entry["frontmatter"]["description"], skill_summary(role));
            send(
                &mut socket,
                3,
                "resources/read",
                json!({"uri":entry["uri"]}),
            )
            .await;
            let read = response(&mut socket).await;
            let body = &read["result"]["contents"][0]["text"];
            assert_eq!(body, &init["result"]["instructions"]);
            assert!(body.as_str().unwrap().contains("send_message"));
        }
    }

    #[tokio::test]
    async fn resource_watches_are_authorized_and_socket_scoped() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = Server::start(Role::Child, Arc::new(move |_, data| tx.send(data).unwrap()))
            .await
            .unwrap();
        let mut socket = client(&server).await;
        let mut other = client(&server).await;
        for c in [&mut socket, &mut other] {
            send(c, 1, "initialize", json!({"protocolVersion":"2025-06-18"})).await;
            assert_eq!(
                response(c).await["result"]["capabilities"]["resources"],
                json!({"subscribe":true,"listChanged":true})
            );
        }
        let uri = "kernel://session/parent";
        let resource = json!({"uri":uri});
        for (method, args, result) in [
            (
                "resources/list",
                json!({}),
                json!({"resources":[{"uri":uri, "name":"Parent"}]}),
            ),
            (
                "resources/read",
                resource.clone(),
                json!({"contents":[{"uri":uri,"text":"hello"}]}),
            ),
            ("resources/subscribe", resource.clone(), json!({})),
        ] {
            send(&mut socket, 2, method, args.clone()).await;
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event["name"], method);
            assert_eq!(event["arguments"], args);
            server.notify(Some(uri)); // no watch before authorization
            server
                .reply(event["requestId"].as_str().unwrap(), result.clone(), None)
                .unwrap();
            assert_eq!(response(&mut socket).await["result"], result);
        }
        send(&mut other, 3, "resources/subscribe", resource.clone()).await;
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        server
            .reply(
                event["requestId"].as_str().unwrap(),
                Value::Null,
                Some("Access denied".into()),
            )
            .unwrap();
        assert_eq!(
            response(&mut other).await["error"]["message"],
            "Access denied"
        );
        server.notify(Some("kernel://session/not-watched"));
        server.notify(Some(uri));
        assert_eq!(
            response(&mut socket).await,
            json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":resource})
        );
        send(&mut socket, 4, "resources/unsubscribe", resource.clone()).await;
        assert_eq!(response(&mut socket).await["result"], json!({}));
        server.notify(Some(uri));
        server.notify(None);
        for c in [&mut socket, &mut other] {
            assert_eq!(
                response(c).await["method"],
                "notifications/resources/list_changed"
            );
        }
        // Unsubscribing while authorization is in flight must not restore the watch.
        send(&mut socket, 5, "resources/subscribe", resource.clone()).await;
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        send(&mut socket, 6, "resources/unsubscribe", resource).await;
        assert_eq!(response(&mut socket).await["id"], 6);
        server
            .reply(event["requestId"].as_str().unwrap(), json!({}), None)
            .unwrap();
        assert_eq!(response(&mut socket).await["id"], 5);
        server.notify(Some(uri));
        send(&mut socket, 7, "ping", json!({})).await;
        assert_eq!(response(&mut socket).await["id"], 7);
    }

    #[tokio::test]
    async fn child_can_message_family_but_only_archive_itself() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = Server::start(Role::Child, Arc::new(move |_, data| tx.send(data).unwrap()))
            .await
            .unwrap();
        let mut socket = client(&server).await;
        send(&mut socket, 1, "tools/list", json!({})).await;
        let list = response(&mut socket).await;
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 2);
        assert_eq!(list["result"]["tools"][1]["name"], "send_message");
        assert_eq!(list["result"]["tools"][0]["name"], "archive_session");
        for (name, target) in [
            ("spawn_session", "self"),
            ("archive_session", "parent"),
            ("answer_question", "self"),
            ("resources/read", "self"),
        ] {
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
        send(
            &mut socket,
            4,
            "tools/call",
            json!({"name":"send_message","arguments":{"sessionId":"parent","message":"Ready"}}),
        )
        .await;
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event["name"], "send_message");
        assert_eq!(event["arguments"]["sessionId"], "parent");
    }
}
