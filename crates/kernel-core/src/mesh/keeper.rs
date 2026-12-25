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
        fs::{DirBuilderExt, FileTypeExt, MetadataExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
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
    Empty,
}

#[derive(Serialize, Deserialize)]
enum Message {
    Reply(u64, Response),
    Events(String, Vec<Value>),
}

// Keep the socket name short even on macOS (sun_path is 104 bytes). Never
// follow a symlink or trust a directory another local user can write to.
fn socket_dir() -> io::Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let dir = PathBuf::from(format!("/tmp/kernel-acp-{uid}"));
    #[cfg(debug_assertions)]
    let dir = crate::test_session_dir().unwrap_or(dir);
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
    Ok(dir)
}

const PREFIX: &str = if cfg!(debug_assertions) { "dev-" } else { "" };

// Bump when the desktop needs a new host capability or incompatible IPC.
// Compatible desktop builds must share the same per-user socket and lock.
// Through v7 a missing viewer could terminate an active turn. Drain those
// keepers through the relay; only v8+ can safely own new remote sessions.
const HOST_PROTOCOL: u32 = 8;

fn endpoint() -> io::Result<PathBuf> {
    Ok(socket_dir()?.join(format!("{PREFIX}v{HOST_PROTOCOL}.sock")))
}

fn socket_protocol(name: &str) -> Option<u32> {
    // The side-by-side GPUI preview started its own keepers. Drain those
    // sessions through the legacy relay without starting new preview hosts.
    let name = name.strip_prefix("native-").unwrap_or(name);
    let version = name
        .strip_prefix(PREFIX)?
        .strip_prefix('v')?
        .strip_suffix(".sock")?;
    // v3 used a different socket for every executable, including UI-only builds.
    if let Some(hash) = version.strip_prefix("3-") {
        return (hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(3);
    }
    let n = version.parse::<u32>().ok()?;
    (n != 0 && n != 3 && n.to_string() == version).then_some(n)
}

fn previous_host(name: &str) -> bool {
    socket_protocol(name)
        .is_some_and(|n| n < HOST_PROTOCOL || (n == HOST_PROTOCOL && name.starts_with("native-")))
}

fn previous_hosts(current: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(current.parent().unwrap())? {
        let entry = entry?;
        if previous_host(&entry.file_name().to_string_lossy()) && entry.file_type()?.is_socket() {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn host_command() -> io::Result<std::process::Command> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .arg("--session-host")
        // The host outlives this window and starts every local harness.
        .env("PATH", crate::discovery::search_path())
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
    Ok(command)
}

async fn connect(path: &Path, legacy: bool) -> io::Result<UnixStream> {
    if legacy {
        return UnixStream::connect(path).await;
    }
    if let Ok(stream) = UnixStream::connect(path).await {
        return Ok(stream);
    }
    let mut child = host_command()?.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(30)).await;
        if let Ok(stream) = UnixStream::connect(path).await {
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
// Old hosts may still own live pipes. They accept reattachments only; all
// launches (including a resume after disconnect) belong to this build.
pub(super) struct Proxy {
    current: Channel,
    legacy: Vec<Channel>,
    legacy_viewers: Mutex<HashMap<(String, String), usize>>,
}

impl Proxy {
    pub fn start(
        sessions: Weak<Sessions>,
        emit: impl Fn(Vec<Value>) + Send + Sync + 'static,
    ) -> Self {
        let emit = Arc::new(emit);
        let path = endpoint();
        let legacy = path
            .as_ref()
            .ok()
            .and_then(|p| previous_hosts(p).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|p| Channel::start(sessions.clone(), emit.clone(), Ok(p), true))
            .collect();
        Self {
            current: Channel::start(sessions, emit, path, false),
            legacy,
            legacy_viewers: Mutex::default(),
        }
    }

    pub async fn call(&self, call: Call) -> Response {
        if self.legacy.is_empty() {
            return self.current.call(call).await;
        }
        match &call {
            Call::States => {
                let mut states = self.current.call(call).await?;
                for old in &self.legacy {
                    if let (Some(all), Ok(Value::Object(previous))) =
                        (states.as_object_mut(), old.call(Call::States).await)
                    {
                        all.extend(previous);
                    }
                }
                return Ok(states);
            }
            Call::Dispatch(client, command, _) if client == LOCAL && command == "acp_running" => {
                let mut running = self.current.call(call).await?;
                for old in &self.legacy {
                    let query = Call::Dispatch(LOCAL.into(), "acp_running".into(), Value::Null);
                    if let (Some(all), Ok(Value::Array(previous))) =
                        (running.as_array_mut(), old.call(query).await)
                    {
                        all.extend(previous);
                    }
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
                        for (index, old) in self.legacy.iter().enumerate() {
                            if let Ok(mut wire) = old
                                .call(Call::Dispatch(
                                    client.clone(),
                                    command.clone(),
                                    probe.clone(),
                                ))
                                .await
                            {
                                if client == LOCAL {
                                    wire["legacyHost"] = Value::Bool(true);
                                }
                                self.legacy_viewers.lock().unwrap().insert(key, index);
                                return Ok(wire);
                            }
                        }
                    } else {
                        let index = {
                            let mut viewers = self.legacy_viewers.lock().unwrap();
                            if command == "acp_disconnect" {
                                viewers.remove(&key)
                            } else {
                                viewers.get(&key).copied()
                            }
                        };
                        if let Some(index) = index {
                            return self.legacy[index].call(call).await;
                        }
                    }
                }
            }
            Call::Prune(_) | Call::Empty => unreachable!("channel-only requests"),
        }
        self.current.call(call).await
    }

    pub fn prune(&self, routes: Option<Routes>) {
        for old in &self.legacy {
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
        path: io::Result<PathBuf>,
        legacy: bool,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
        tokio::spawn(async move {
            let mut pending = HashMap::new();
            let mut id = 0u64;
            while let Some(first) = rx.recv().await {
                let path = match &path {
                    Ok(path) => path,
                    Err(error) => {
                        let _ = first.1.send(Err(error.to_string()));
                        continue;
                    }
                };
                let mut stream = match connect(path, legacy).await {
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
                let mut retire = interval(Duration::from_secs(30));
                retire.tick().await;
                let mut probe = None;
                let protocol = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .and_then(socket_protocol);
                let supports_empty = protocol.is_some_and(|n| n >= 3);
                let guard_sweeps = legacy && protocol.is_some_and(|n| n < 8);
                let mut sweep = None;
                let mut remote = false;
                loop {
                    if let Some((mut call, reply)) = next.take() {
                        if let Call::Dispatch(client, command, _) = &call {
                            remote |= client != LOCAL && command == "acp_connect";
                        }
                        // Old keepers prune *all* missing viewers at once. Defer
                        // that destructive call until the host reports no work
                        // or pending actions. Explicit mesh leave still applies.
                        if guard_sweeps && matches!(call, Call::Prune(Some(_))) {
                            if !pending.is_empty() {
                                continue;
                            }
                            sweep = Some((id + 1, call));
                            call = Call::States;
                        }
                        id += 1;
                        pending.insert(id, reply);
                        if write(&mut writer, (id, call)).await.is_err() {
                            break;
                        }
                    }
                    tokio::select! {
                        // Release drained sockets so the host's idle timeout can run.
                        // v1/v2 only enumerate local sessions, so keep their pipe
                        // open if a remote viewer could still be attached.
                        _ = retire.tick(), if legacy && pending.is_empty() && probe.is_none() && (supports_empty || !remote) => {
                            let query = if supports_empty { Call::Empty } else {
                                Call::Dispatch(LOCAL.into(), "acp_running".into(), Value::Null)
                            };
                            probe = Some(id);
                            if write(&mut writer, (0, query)).await.is_err() { break; }
                        }
                        request = rx.recv() => {
                            if request.is_none() { return; }
                            next = request;
                        }
                        line = lines.next_line() => match line.and_then(decode) {
                            Ok(Message::Reply(0, result)) => {
                                if probe.take() == Some(id) && result.is_ok_and(|v| v == true || v.as_array().is_some_and(Vec::is_empty)) {
                                    return;
                                }
                            }
                            Ok(Message::Reply(request, result)) => {
                                if let Some((_, call)) = sweep.take_if(|(probe, _)| *probe == request) {
                                    // A new request may have started a turn since the probe.
                                    if id == request && matches!(&result, Ok(Value::Object(states)) if states.is_empty()) {
                                        if write(&mut writer, (request, call)).await.is_err() { break; }
                                        continue;
                                    }
                                }
                                if let Some(reply) = pending.remove(&request) { let _ = reply.send(result); }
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
                Call::Empty => Value::Bool(sessions.empty()),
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
    crate::acp::management::launcher()?;
    serve_at(endpoint()?).await
}

async fn serve_at(path: PathBuf) -> io::Result<()> {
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
                // Losing the desktop socket is not an explicit mesh leave.
                // Give remote viewers the same reconnect window as a lost route.
                sessions.desktop_disconnected();
            }
            Err(_) if sessions.empty() => break,
            Err(_) => continue,
        }
    }
    fs::remove_file(&path)?;
    fs::remove_file(path.with_extension("lock"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detached_host_receives_the_harness_search_path() {
        let command = host_command().unwrap();
        let path = command.get_envs().find(|(key, _)| *key == "PATH").unwrap();
        assert_eq!(path.1, Some(crate::discovery::search_path().as_os_str()));
    }

    #[test]
    fn discovers_only_previous_protocols_in_the_same_namespace() {
        let current = endpoint().unwrap();
        assert_eq!(
            current.file_name().unwrap().to_str().unwrap(),
            format!("{PREFIX}v{HOST_PROTOCOL}.sock")
        );
        let previous = previous_host;
        assert!(!previous(current.file_name().unwrap().to_str().unwrap()));
        assert!(!previous(&format!("{PREFIX}v{}.sock", HOST_PROTOCOL + 1)));
        assert!(!previous(&format!("{PREFIX}v3.sock")));
        assert!(previous(&format!("{PREFIX}v4.sock")));
        assert!(previous(&format!("{PREFIX}v5.sock")));
        assert!(previous(&format!("{PREFIX}v7.sock")));
        assert!(previous(&format!("{PREFIX}v3-{}.sock", "b".repeat(32))));
        assert!(previous(&format!("{PREFIX}v1.sock")));
        assert!(previous(&format!("{PREFIX}v2.sock")));
        assert!(previous(&format!("native-{PREFIX}v{HOST_PROTOCOL}.sock")));
        assert!(!previous(&format!(
            "native-{PREFIX}v{}.sock",
            HOST_PROTOCOL + 1
        )));
        for prefix in ["", "dev-"] {
            assert_eq!(
                previous(&format!("native-{prefix}v2.sock")),
                prefix == PREFIX
            );
            assert_eq!(previous(&format!("{prefix}v2.sock")), prefix == PREFIX);
        }
        assert!(!previous(&format!("{PREFIX}v3-bad.sock")));
    }

    #[tokio::test]
    async fn legacy_sweeps_wait_for_idle_and_preserve_explicit_leave() {
        let dir = tempfile::tempdir_in(socket_dir().unwrap()).unwrap();
        let path = dir.path().join(format!("{PREFIX}v7.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let old = Channel::start(Weak::new(), Arc::new(|_| {}), Ok(path), true);
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            writer.write_u8(1).await.unwrap();
            for states in [json!({"a":"working"}), json!({"b":"attention"}), json!({})] {
                let (id, call): (u64, Call) = decode(lines.next_line().await.unwrap()).unwrap();
                assert!(matches!(call, Call::States));
                write(&mut writer, Message::Reply(id, Ok(states)))
                    .await
                    .unwrap();
            }
            for leave in [false, true] {
                let (id, call): (u64, Call) = decode(lines.next_line().await.unwrap()).unwrap();
                assert!(matches!(call, Call::Prune(routes) if routes.is_none() == leave));
                write(&mut writer, Message::Reply(id, Ok(Value::Null)))
                    .await
                    .unwrap();
            }
        };
        let client = async {
            for _ in 0..3 {
                old.call(Call::Prune(Some(Routes::new()))).await.unwrap();
            }
            old.call(Call::Prune(None)).await.unwrap();
        };
        timeout(Duration::from_secs(5), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn upgrade_reattaches_existing_sessions_and_only_launches_on_current_host() {
        fn channel(build: &'static str) -> Channel {
            let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
            tokio::spawn(async move {
                let mut live = true;
                while let Some((call, reply)) = rx.recv().await {
                    let Call::Dispatch(_, command, args) = call else {
                        panic!()
                    };
                    let result = match command.as_str() {
                        "acp_running" => Ok(json!([build])),
                        "acp_connect" if build != "current" => {
                            assert_eq!(args["reattachOnly"], true);
                            if live && args["sessionId"] == build {
                                Ok(json!({"owner":build}))
                            } else {
                                Err("absent".into())
                            }
                        }
                        "acp_connect" => Ok(json!({"owner":build})),
                        "acp_disconnect" => {
                            live = false;
                            Ok(json!(build))
                        }
                        _ => Ok(json!(build)),
                    };
                    let _ = reply.send(result);
                }
            });
            Channel(tx)
        }
        let proxy = Proxy {
            current: channel("current"),
            legacy: vec![channel("first"), channel("second")],
            legacy_viewers: Mutex::default(),
        };
        let request =
            |command: &str, args| proxy.call(Call::Dispatch(LOCAL.into(), command.into(), args));
        assert_eq!(
            request("acp_running", Value::Null).await.unwrap(),
            json!(["current", "first", "second"])
        );
        for (session, attach, owner) in [
            ("first", "resume", "first"),
            ("second", "resume", "second"),
            ("second", "resume", "current"),
            ("first", "resume", "current"),
            ("fresh", "new", "current"),
            ("branch", "fork", "current"),
        ] {
            let args = json!({"sessionId":session, "connectionId":session, "attach":attach});
            let wire = request("acp_connect", args).await.unwrap();
            assert_eq!(wire["owner"], owner);
            assert_eq!(wire["legacyHost"] == true, owner != "current");
            for command in ["acp_request", "acp_disconnect"] {
                assert_eq!(
                    request(command, json!({"connectionId":session}))
                        .await
                        .unwrap(),
                    owner
                );
            }
        }
        assert!(proxy.legacy_viewers.lock().unwrap().is_empty());
    }

    async fn viewer(sessions: Arc<Sessions>, relay: Relay) -> UnixStream {
        let (mut client, server) = UnixStream::pair().unwrap();
        tokio::spawn(async move {
            let _ = attached(server, &sessions, &relay).await;
            sessions.desktop_disconnected();
        });
        assert_eq!(client.read_u8().await.unwrap(), 1);
        client
    }

    async fn call(stream: &mut UnixStream, command: &str, args: Value) -> Response {
        call_as(stream, LOCAL, command, args).await
    }

    async fn call_as(
        stream: &mut UnixStream,
        client: &str,
        command: &str,
        args: Value,
    ) -> Response {
        let request = Call::Dispatch(client.into(), command.into(), args);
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
    async fn compatible_desktops_reuse_the_listening_host_and_its_exclusive_lock() {
        let directory = socket_dir()
            .unwrap()
            .join(uuid::Uuid::new_v4().simple().to_string());
        fs::create_dir(&directory).unwrap();
        let path = directory.join(endpoint().unwrap().file_name().unwrap());
        let host = tokio::spawn(serve_at(path.clone()));
        timeout(Duration::from_secs(3), async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            for _ in 0..2 {
                let mut desktop = connect(&path, false).await.unwrap();
                assert_eq!(desktop.read_u8().await.unwrap(), 1);
                assert_eq!(
                    call(&mut desktop, "acp_running", json!({})).await.unwrap(),
                    json!([])
                );
                assert!(serve_at(path.clone()).await.is_err());
            }
        })
        .await
        .unwrap();
        host.abort();
        let _ = host.await;
        fs::remove_file(&path).unwrap();
        fs::remove_file(path.with_extension("lock")).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[tokio::test]
    async fn remote_only_turn_survives_desktop_restart() {
        let directory = socket_dir()
            .unwrap()
            .join(uuid::Uuid::new_v4().simple().to_string());
        fs::create_dir(&directory).unwrap();
        let path = directory.join("host.sock");
        let host = tokio::spawn(serve_at(path.clone()));
        timeout(Duration::from_secs(5), async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let mut first = UnixStream::connect(&path).await.unwrap();
            assert_eq!(first.read_u8().await.unwrap(), 1);
            let mut launch = super::super::tests::test_launch();
            call_as(&mut first, "phone", "acp_connect", launch.clone())
                .await
                .unwrap();
            drop(first);
            let mut second = UnixStream::connect(&path).await.unwrap();
            assert_eq!(second.read_u8().await.unwrap(), 1);
            launch["attach"] = json!("resume");
            launch["sessionId"] = json!("same");
            launch["reattachOnly"] = json!(true);
            call_as(&mut second, "phone", "acp_connect", launch)
                .await
                .unwrap();
            call_as(
                &mut second,
                "phone",
                "acp_disconnect",
                json!({"connectionId":"A"}),
            )
            .await
            .unwrap();
        })
        .await
        .unwrap();
        host.abort();
        let _ = host.await;
        fs::remove_dir_all(directory).unwrap();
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
