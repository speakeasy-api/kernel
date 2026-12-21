//! The desktop can go away while an ACP turn is running. A detached copy of
//! this binary owns the pipes and the existing Sessions registry. One desktop
//! at a time owns the local viewer; request lifetimes are independent of it.
use super::{
    sessions::{Sessions, LOCAL},
    *,
};
use serde::{de::DeserializeOwned, Deserialize};
use std::{
    fs,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        process::CommandExt,
    },
    path::PathBuf,
    process::Stdio,
    sync::Weak,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

#[derive(Serialize, Deserialize)]
pub(super) enum Call {
    Dispatch(String, String, Value),
    States,
    Prune(Option<Routes>),
}

#[derive(Serialize, Deserialize)]
enum Message {
    Reply(u64, Response),
    Events(String, Vec<Value>),
}

// Keep the socket name short even on macOS (sun_path is 104 bytes). Never
// follow a symlink or trust a directory another local user can write to.
fn endpoint(legacy: bool) -> io::Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let dir = PathBuf::from(format!("/tmp/kernel-acp-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "Expected a private Kernel session directory",
        ));
    }
    let prefix = if cfg!(debug_assertions) { "dev-" } else { "" };
    let version = if legacy { 1 } else { 2 };
    Ok(dir.join(format!("{prefix}v{version}.sock")))
}

async fn connect(legacy: bool) -> io::Result<UnixStream> {
    let path = endpoint(legacy)?;
    if legacy {
        return UnixStream::connect(path).await;
    }
    if let Ok(stream) = UnixStream::connect(&path).await {
        return Ok(stream);
    }
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .arg("--session-host")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(30)).await;
        if let Ok(stream) = UnixStream::connect(&path).await {
            return Ok(stream);
        }
    }
    Err(io::Error::other("Could not start Kernel session host"))
}

async fn write(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    value: impl Serialize,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await
}

fn decode<T: DeserializeOwned>(line: Option<String>) -> io::Result<T> {
    Ok(serde_json::from_str(
        &line.ok_or(io::ErrorKind::UnexpectedEof)?,
    )?)
}

type Request = (Call, oneshot::Sender<Response>);
// A running v1 host silently ignores MCP grants. Drain its existing sessions
// through their original pipes, but only let a v2 host start new processes.
pub(super) struct Proxy {
    current: Channel,
    legacy: Option<Channel>,
    legacy_viewers: Mutex<BTreeSet<(String, String)>>,
}

impl Proxy {
    pub fn start(
        sessions: Weak<Sessions>,
        emit: impl Fn(Vec<Value>) + Send + Sync + 'static,
    ) -> Self {
        let emit = Arc::new(emit);
        let legacy = endpoint(true)
            .is_ok_and(|path| path.exists())
            .then(|| Channel::start(sessions.clone(), emit.clone(), true));
        Self {
            current: Channel::start(sessions, emit, false),
            legacy,
            legacy_viewers: Mutex::default(),
        }
    }

    pub async fn call(&self, call: Call) -> Response {
        let Some(old) = &self.legacy else {
            return self.current.call(call).await;
        };
        match &call {
            Call::States => {
                let mut states = self.current.call(call).await?;
                if let (Some(all), Ok(Value::Object(previous))) =
                    (states.as_object_mut(), old.call(Call::States).await)
                {
                    all.extend(previous);
                }
                return Ok(states);
            }
            Call::Dispatch(client, command, _) if client == LOCAL && command == "acp_running" => {
                let mut running = self.current.call(call).await?;
                let query = Call::Dispatch(LOCAL.into(), "acp_running".into(), Value::Null);
                if let (Some(all), Ok(Value::Array(previous))) =
                    (running.as_array_mut(), old.call(query).await)
                {
                    all.extend(previous);
                }
                return Ok(running);
            }
            Call::Dispatch(client, command, args) => {
                if let Some(alias) = args["connectionId"].as_str() {
                    let key = (client.clone(), alias.to_owned());
                    if command == "acp_connect" {
                        self.legacy_viewers.lock().unwrap().remove(&key);
                        if args["attach"] != "resume" {
                            return self.current.call(call).await;
                        }
                        let mut probe = args.clone();
                        probe["reattachOnly"] = Value::Bool(true);
                        if let Ok(wire) = old
                            .call(Call::Dispatch(client.clone(), command.clone(), probe))
                            .await
                        {
                            self.legacy_viewers.lock().unwrap().insert(key);
                            return Ok(wire);
                        }
                    } else if self.legacy_viewers.lock().unwrap().contains(&key) {
                        if command == "acp_disconnect" {
                            self.legacy_viewers.lock().unwrap().remove(&key);
                        }
                        return old.call(call).await;
                    }
                }
            }
            Call::Prune(_) => unreachable!("prune is fire-and-forget"),
        }
        self.current.call(call).await
    }

    pub fn prune(&self, routes: Option<Routes>) {
        if let Some(old) = &self.legacy {
            old.prune(routes.clone());
        }
        self.current.prune(routes);
    }
}

struct Channel(mpsc::UnboundedSender<Request>);
impl Channel {
    fn start(
        sessions: Weak<Sessions>,
        emit: Arc<impl Fn(Vec<Value>) + Send + Sync + 'static>,
        legacy: bool,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
        tokio::spawn(async move {
            let mut pending = HashMap::new();
            let mut id = 0u64;
            while let Some(first) = rx.recv().await {
                let mut stream = match connect(legacy).await {
                    Ok(stream) => stream,
                    Err(e) => {
                        let _ = first.1.send(Err(e.to_string()));
                        continue;
                    }
                };
                // A second desktop must not wait indefinitely behind the first.
                if !matches!(timeout(CONNECT, stream.read_u8()).await, Ok(Ok(1))) {
                    let _ = first
                        .1
                        .send(Err("Kernel session host is already in use".into()));
                    continue;
                }
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                let mut next = Some(first);
                loop {
                    if let Some((call, reply)) = next.take() {
                        id += 1;
                        pending.insert(id, reply);
                        if write(&mut writer, (id, call)).await.is_err() {
                            break;
                        }
                    }
                    tokio::select! {
                        request = rx.recv() => {
                            if request.is_none() { return; }
                            next = request;
                        }
                        line = lines.next_line() => match line.and_then(decode) {
                            Ok(Message::Reply(id, result)) => {
                                if let Some(reply) = pending.remove(&id) { let _ = reply.send(result); }
                            }
                            Ok(Message::Events(client, events)) => {
                                if client == LOCAL { emit(events); }
                                else if let Some(registry) = sessions.upgrade() {
                                    registry.send_remote(client, events).await;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                // Never retry a possibly delivered prompt.
                pending.clear();
            }
        });
        Self(tx)
    }

    pub async fn call(&self, call: Call) -> Response {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send((call, tx));
        rx.await.map_err(|_| "Kernel session host disconnected")?
    }

    pub fn prune(&self, routes: Option<Routes>) {
        let _ = self.0.send((Call::Prune(routes), oneshot::channel().0));
    }
}

#[derive(Default, Clone)]
pub(super) struct Relay(Arc<Mutex<Option<mpsc::UnboundedSender<Message>>>>);
impl Relay {
    pub fn send(&self, client: String, events: Vec<Value>) -> bool {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|tx| tx.send(Message::Events(client, events)).is_ok())
    }
}

async fn attached(stream: UnixStream, sessions: &Arc<Sessions>, relay: &Relay) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    let (tx, mut rx) = mpsc::unbounded_channel();
    *relay.0.lock().unwrap() = Some(tx.clone());
    writer.write_u8(1).await?;
    // Drain both directions concurrently: replay and a new prompt can each
    // exceed the socket buffer. Dropping a viewer never cancels a pending turn.
    let send = async {
        while let Some(message) = rx.recv().await {
            timeout(Duration::from_secs(30), write(&mut writer, message)).await??;
        }
        Ok(())
    };
    let receive = async {
        loop {
            let (id, call): (u64, Call) = decode(lines.next_line().await?)?;
            let result = match call {
                Call::Dispatch(client, command, args) => {
                    let sessions = sessions.clone();
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        let result = sessions.dispatch(client, &command, args).await;
                        let _ = tx.send(Message::Reply(id, result));
                    });
                    continue;
                }
                Call::States => serde_json::json!(sessions.states()),
                Call::Prune(routes) => {
                    if let Some(routes) = routes {
                        sessions.sweep(&routes);
                    } else {
                        sessions.leave();
                    }
                    Value::Null
                }
            };
            let _ = tx.send(Message::Reply(id, Ok(result)));
        }
    };
    tokio::select! {
        result = send => result,
        result = receive => result,
    }
}

pub(crate) async fn serve() -> io::Result<()> {
    let path = endpoint(false)?;
    let lock = fs::File::create(path.with_extension("lock"))?;
    lock.try_lock()?;
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let relay = Relay::default();
    let sessions = Sessions::keeper(relay.clone());
    loop {
        match timeout(Duration::from_secs(30), listener.accept()).await {
            Ok(result) => {
                let (stream, _) = result?;
                let _ = attached(stream, &sessions, &relay).await;
                relay.0.lock().unwrap().take();
                sessions.desktop_disconnected();
                sessions.leave();
            }
            Err(_) if sessions.empty() => break,
            Err(_) => continue,
        }
    }
    fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn upgrade_reattaches_existing_sessions_and_only_launches_on_current_host() {
        fn channel(legacy: bool) -> Channel {
            let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
            tokio::spawn(async move {
                while let Some((call, reply)) = rx.recv().await {
                    let Call::Dispatch(_, command, args) = call else {
                        panic!()
                    };
                    let result = match command.as_str() {
                        "acp_running" => Ok(json!([if legacy { "old" } else { "new" }])),
                        "acp_connect" if legacy => {
                            assert_eq!(args["reattachOnly"], true);
                            if args["sessionId"] == "old" {
                                Ok(json!(true))
                            } else {
                                Err("absent".into())
                            }
                        }
                        _ => Ok(json!(legacy)),
                    };
                    let _ = reply.send(result);
                }
            });
            Channel(tx)
        }
        let proxy = Proxy {
            current: channel(false),
            legacy: Some(channel(true)),
            legacy_viewers: Mutex::default(),
        };
        let request =
            |command: &str, args| proxy.call(Call::Dispatch(LOCAL.into(), command.into(), args));
        assert_eq!(
            request("acp_running", Value::Null).await.unwrap(),
            json!(["new", "old"])
        );
        for (session, attach, legacy) in [
            ("old", "resume", true),
            ("new", "resume", false),
            ("fresh", "new", false),
        ] {
            let args = json!({"sessionId":session, "connectionId":session, "attach":attach});
            assert_eq!(request("acp_connect", args).await.unwrap(), legacy);
            for command in ["acp_request", "acp_disconnect"] {
                assert_eq!(
                    request(command, json!({"connectionId":session}))
                        .await
                        .unwrap(),
                    legacy
                );
            }
        }
        assert!(proxy.legacy_viewers.lock().unwrap().is_empty());
    }

    async fn viewer(sessions: Arc<Sessions>, relay: Relay) -> UnixStream {
        let (mut client, server) = UnixStream::pair().unwrap();
        tokio::spawn(async move {
            let _ = attached(server, &sessions, &relay).await;
            sessions.leave();
        });
        assert_eq!(client.read_u8().await.unwrap(), 1);
        client
    }

    async fn call(stream: &mut UnixStream, command: &str, args: Value) -> Response {
        let request = Call::Dispatch(LOCAL.into(), command.into(), args);
        let mut bytes = serde_json::to_vec(&(1, request)).unwrap();
        bytes.push(b'\n');
        stream.write_all(&bytes).await.unwrap();
        let mut lines = BufReader::new(stream).lines();
        loop {
            if let Message::Reply(_, result) = decode(lines.next_line().await.unwrap()).unwrap() {
                return result;
            }
        }
    }

    #[tokio::test]
    async fn reattach_after_socket_close_replays_and_never_relaunches() {
        timeout(Duration::from_secs(5), async {
            let relay = Relay::default();
            let sessions = Sessions::keeper(relay.clone());
            let mut first = viewer(sessions.clone(), relay.clone()).await;
            let launch = super::super::tests::test_launch();
            call(&mut first, "acp_connect", launch).await.unwrap();
            drop(first);
            while !sessions.states().contains_key("same") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let mut second = viewer(sessions.clone(), relay).await;
            let mut args = call(&mut second, "acp_running", json!({})).await.unwrap()[0].take();
            assert_eq!(args["sessionId"], "same");
            args["connectionId"] = json!("B");
            args["attach"] = json!("resume");
            args["reattachOnly"] = json!(true);
            let wire = call(&mut second, "acp_connect", args.clone())
                .await
                .unwrap();
            assert_eq!(wire["connectionId"], "B");
            assert_eq!(wire["meshReplay"][0]["data"]["update"]["state"], "running");
            call(&mut second, "acp_disconnect", json!({"connectionId":"B"}))
                .await
                .unwrap();
            assert!(call(&mut second, "acp_connect", args).await.is_err());
            assert!(sessions.empty());
        })
        .await
        .unwrap();
    }
}
