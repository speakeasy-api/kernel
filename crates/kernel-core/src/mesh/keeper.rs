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
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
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
// Through v8 a host keeps its own copy of the approval rules and writes all of
// it back; v9 reads them again for each request.
// From v9 a host can say who else views a session, and ends it for all of them.
// From v10 a host tells the desktop which ACP version an agent speaks, and steers
// any v2 agent.
// Through v10 a host uses the data folder of the old app identifier.
// From v12 a host says which guest sent a message or answered.
// Drain existing child hosts rather than binding new turns to the UI coalition.
pub(super) const HOST_PROTOCOL: u32 = if cfg!(target_os = "macos") { 13 } else { 12 };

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

/// Whether a host still runs that started with the old data folder.
pub(crate) fn uses_old_data() -> bool {
    // A development build doesn't see the hosts of the installed app.
    if cfg!(debug_assertions) {
        return true;
    }
    let hosts = endpoint().and_then(|path| previous_hosts(&path));
    hosts.map_or(true, |paths| {
        paths
            .iter()
            .filter(|path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                socket_protocol(&name).is_some_and(|n| n <= 10)
            })
            .any(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
    })
}

#[cfg(target_os = "macos")]
mod launchd;

#[cfg(not(target_os = "macos"))]
fn host_command() -> io::Result<std::process::Command> {
    use std::{os::unix::process::CommandExt, process::Stdio};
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
    #[cfg(target_os = "macos")]
    tokio::task::spawn_blocking(launchd::start).await??;
    #[cfg(not(target_os = "macos"))]
    {
        let mut child = host_command()?.spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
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

/// Why a host gave no answer of its own.
#[derive(Debug)]
enum Lost {
    /// Nothing listens there any more, so its sessions ended too.
    Gone,
    Unreachable(String),
}
type Reply = Result<Response, Lost>;
type Request = (Call, oneshot::Sender<Reply>);

/// How long an old host may take to answer about approval.
const ANSWER: Duration = Duration::from_secs(4);
const RETRY: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });

/// A host of an earlier version. It may still own live pipes, but accepts
/// reattachments only; all launches (including a resume after disconnect)
/// belong to this build.
struct Older {
    channel: Channel,
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    /// The sessions it last reported, with their harness and folder if known.
    sessions: BTreeMap<String, (Option<String>, String)>,
    /// Rules that were turned off here, but that this host has not confirmed.
    ending: Vec<Value>,
}

fn harness_key(args: &Value) -> String {
    serde_json::json!([args["executable"], args["args"]]).to_string()
}

fn approves(rules: &Value, scope: &str, key: &Value) -> bool {
    match scope {
        "global" => rules["global"] == true,
        _ => rules["harnesses"]
            .as_array()
            .is_some_and(|keys| keys.contains(key)),
    }
}

impl Older {
    fn new(channel: Channel) -> Arc<Self> {
        Arc::new(Self {
            channel,
            known: Mutex::default(),
        })
    }

    async fn ask(&self, command: &str, args: Value) -> Reply {
        let call = Call::Dispatch(LOCAL.into(), command.into(), args);
        timeout(ANSWER, self.channel.ask(call))
            .await
            .unwrap_or_else(|_| Err(Lost::Unreachable("Kernel session host is busy".into())))
    }

    fn learn(&self, running: &[Value]) {
        let mut known = self.known.lock().unwrap();
        known.sessions = running
            .iter()
            .filter_map(|s| {
                let folder = s["cwd"].as_str().unwrap_or_default().to_owned();
                Some((
                    s["sessionId"].as_str()?.to_owned(),
                    (Some(harness_key(s)), folder),
                ))
            })
            .collect();
    }

    /// End one rule on this host. Returns whether it is certain that the host no
    /// longer approves by it. An old host saves all its rules with each change,
    /// so it is only asked to change one that it still has.
    async fn end(&self, rule: &Value) -> bool {
        let (scope, key) = (
            rule["scope"].as_str().unwrap_or_default(),
            &rule["harnessKey"],
        );
        let off = match self.ask("acp_approvals", Value::Null).await {
            Ok(Ok(rules)) if approves(&rules, scope, key) => {
                match self.ask("acp_set_approval", rule.clone()).await {
                    Ok(result) => result.is_ok(),
                    Err(lost) => matches!(lost, Lost::Gone),
                }
            }
            // A host without rules, or without readable ones, always asks.
            Ok(_) | Err(Lost::Gone) => true,
            Err(Lost::Unreachable(_)) => false,
        };
        let mut known = self.known.lock().unwrap();
        known.ending.retain(|r| r != rule);
        if !off {
            known.ending.push(rule.clone());
        }
        off
    }

    fn reopen(&self, scope: &Value) {
        let mut known = self.known.lock().unwrap();
        known.ending.retain(|rule| rule["scope"] != *scope);
    }

    /// Try again until the host confirms, is gone or this app closes.
    fn keep_ending(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RETRY).await;
                let Some(old) = weak.upgrade() else { return };
                let ending = old.known.lock().unwrap().ending.clone();
                if ending.is_empty() {
                    return;
                }
                for rule in ending {
                    old.end(&rule).await;
                }
            }
        });
    }

    /// Which of its sessions approve by themselves because of a rule for all
    /// sessions or for a harness. None when no session does.
    async fn unattended(&self) -> Option<Value> {
        let rules = match self.ask("acp_approvals", Value::Null).await {
            Ok(Ok(rules)) => rules,
            Ok(Err(_)) | Err(Lost::Gone) => return None,
            Err(Lost::Unreachable(_)) => {
                return Some(
                    serde_json::json!({"unknown":true, "global":false, "harnesses":[],
                    "sessions":self.known.lock().unwrap().sessions.keys().collect::<Vec<_>>()}),
                );
            }
        };
        if rules["global"] != true && rules["harnesses"].as_array().is_none_or(Vec::is_empty) {
            return None;
        }
        if matches!(
            timeout(ANSWER, self.channel.ask(Call::Empty)).await,
            Ok(Ok(Ok(Value::Bool(true))))
        ) {
            return None;
        }
        if let Ok(Ok(Value::Array(running))) = self.ask("acp_running", Value::Null).await {
            self.learn(&running);
        }
        let known = self.known.lock().unwrap();
        let sessions: Vec<_> = known
            .sessions
            .iter()
            .filter(|(_, (key, _))| {
                key.as_ref().is_none_or(|key| {
                    approves(&rules, "global", &Value::Null)
                        || approves(&rules, "harness", &Value::String(key.clone()))
                })
            })
            .map(|(id, _)| id)
            .collect();
        // It has sessions for other devices that it does not list.
        (!sessions.is_empty() || known.sessions.is_empty()).then(|| {
            serde_json::json!({"global":rules["global"] == true,
                "harnesses":rules["harnesses"], "sessions":sessions})
        })
    }
}

struct Attached {
    /// Index of the old host that owns the session.
    older: Option<usize>,
    harness: String,
}

pub(super) struct Proxy {
    current: Channel,
    legacy: Vec<Arc<Older>>,
    viewers: Mutex<HashMap<(String, String), Attached>>,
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
            .map(|p| Older::new(Channel::start(sessions.clone(), emit.clone(), Ok(p), true)))
            .collect();
        Self {
            current: Channel::start(sessions, emit, path, false),
            legacy,
            viewers: Mutex::default(),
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
                        (states.as_object_mut(), old.channel.call(Call::States).await)
                    {
                        let mut known = old.known.lock().unwrap();
                        for id in previous.keys() {
                            known.sessions.entry(id.clone()).or_default();
                        }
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
                        (running.as_array_mut(), old.channel.call(query).await)
                    {
                        old.learn(&previous);
                        all.extend(previous);
                    }
                }
                return Ok(running);
            }
            // Each host applies its own copy of the rules. New sessions belong to
            // the current one, so its answer comes first.
            Call::Dispatch(_, command, args)
                if command == "acp_approvals" && args["connectionId"].is_null() =>
            {
                let mut rules = self.current.call(call).await?;
                let mut older = Vec::new();
                for old in &self.legacy {
                    older.extend(old.unattended().await);
                }
                if !older.is_empty() {
                    rules["older"] = Value::Array(older);
                }
                return Ok(rules);
            }
            Call::Dispatch(client, command, args)
                if command == "acp_set_approval"
                    && args["enabled"] == false
                    && matches!(args["scope"].as_str(), Some("global" | "harness")) =>
            {
                let mut rule = serde_json::json!({"scope":args["scope"], "enabled":false});
                if args["scope"] == "harness" {
                    rule["harnessKey"] = match args["connectionId"].as_str() {
                        Some(alias) if args["harnessKey"].is_null() => {
                            let viewers = self.viewers.lock().unwrap();
                            let viewer = viewers.get(&(client.clone(), alias.to_owned()));
                            viewer
                                .ok_or("Session is not attached on this device")?
                                .harness
                                .clone()
                                .into()
                        }
                        _ => args["harnessKey"].clone(),
                    };
                }
                return self.end(rule).await;
            }
            Call::Dispatch(client, command, args) => {
                if let Some(alias) = args["connectionId"].as_str() {
                    let key = (client.clone(), alias.to_owned());
                    if command == "acp_connect" {
                        let attached = |older| Attached {
                            older,
                            harness: harness_key(args),
                        };
                        self.viewers
                            .lock()
                            .unwrap()
                            .insert(key.clone(), attached(None));
                        if args["attach"] != "resume" {
                            return self.current.call(call).await;
                        }
                        let mut probe = args.clone();
                        probe["reattachOnly"] = Value::Bool(true);
                        for (index, old) in self.legacy.iter().enumerate() {
                            if let Ok(mut wire) = old
                                .channel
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
                                if let Some(id) = args["sessionId"].as_str() {
                                    let folder = args["cwd"].as_str().unwrap_or_default();
                                    let about = (Some(harness_key(args)), folder.to_owned());
                                    let mut known = old.known.lock().unwrap();
                                    known.sessions.insert(id.into(), about);
                                }
                                self.viewers
                                    .lock()
                                    .unwrap()
                                    .insert(key, attached(Some(index)));
                                return Ok(wire);
                            }
                        }
                    } else {
                        let index = {
                            let mut viewers = self.viewers.lock().unwrap();
                            if command == "acp_disconnect" {
                                viewers.remove(&key).and_then(|v| v.older)
                            } else {
                                viewers.get(&key).and_then(|v| v.older)
                            }
                        };
                        if let Some(index) = index {
                            let old = &self.legacy[index];
                            // The user turned a rule on again there. Do not end it later.
                            let on = if command == "acp_set_approval" {
                                &args["scope"]
                            } else {
                                &args["forceScope"]
                            };
                            old.reopen(on);
                            return old.channel.call(call).await;
                        }
                    }
                }
            }
            Call::Prune(_) | Call::Empty => unreachable!("channel-only requests"),
        }
        self.current.call(call).await
    }

    /// Turn a rule off on every host. A host that does not confirm is named in the
    /// error and asked again later.
    async fn end(&self, rule: Value) -> Response {
        let call = Call::Dispatch(LOCAL.into(), "acp_set_approval".into(), rule.clone());
        let current = self.current.call(call).await;
        let mut unsure = false;
        let mut folders = BTreeSet::new();
        for old in &self.legacy {
            if old.end(&rule).await {
                continue;
            }
            unsure = true;
            old.keep_ending();
            for (key, folder) in old.known.lock().unwrap().sessions.values() {
                let applies = rule["scope"] == "global"
                    || key.as_ref().is_none_or(|key| rule["harnessKey"] == **key);
                if let Some(name) = Path::new(folder).file_name().filter(|_| applies) {
                    folders.insert(name.to_string_lossy().into_owned());
                }
            }
        }
        current?;
        if !unsure {
            return Ok(Value::Null);
        }
        let folders = folders.into_iter().collect::<Vec<_>>().join(", ");
        let which = if folders.is_empty() {
            String::new()
        } else {
            format!(" in {folders}")
        };
        Err(format!(
            "Off for new sessions, but sessions{which} from an older version of Kernel did not confirm and may still approve by themselves."
        ))
    }

    pub fn prune(&self, routes: Option<Routes>) {
        for old in &self.legacy {
            old.channel.prune(routes.clone());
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
                        let _ = first.1.send(Err(Lost::Unreachable(error.to_string())));
                        continue;
                    }
                };
                let mut stream = match connect(path, legacy).await {
                    Ok(stream) => stream,
                    Err(e) => {
                        use io::ErrorKind::{ConnectionRefused, NotFound};
                        let gone = legacy && matches!(e.kind(), ConnectionRefused | NotFound);
                        if !gone {
                            let mut event =
                                crate::lifecycle::io_event("host_connect_failed", Some(&e));
                            event["desktopPid"] = std::process::id().into();
                            crate::lifecycle::record(event);
                        }
                        let _ = first.1.send(Err(if gone {
                            Lost::Gone
                        } else {
                            Lost::Unreachable(e.to_string())
                        }));
                        continue;
                    }
                };
                // A second desktop must not wait indefinitely behind the first.
                if !matches!(timeout(CONNECT, stream.read_u8()).await, Ok(Ok(1))) {
                    let _ = first.1.send(Err(Lost::Unreachable(
                        "Kernel session host is already in use".into(),
                    )));
                    continue;
                }
                let host_pid = stream.peer_cred().ok().and_then(|cred| cred.pid());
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
                // Only this pipe receives updates for these viewer aliases. If
                // it closes without an agent exit, their last state is stale.
                let mut attached = std::collections::HashSet::new();
                let mut retired = false;
                loop {
                    if let Some((mut call, reply)) = next.take() {
                        let mut attaching = None;
                        if let Call::Dispatch(client, command, args) = &call {
                            remote |= client != LOCAL && command == "acp_connect";
                            if let Some(alias) = args["connectionId"].as_str() {
                                match command.as_str() {
                                    "acp_connect" => {
                                        attaching = Some((client.clone(), alias.to_owned()))
                                    }
                                    "acp_disconnect" => {
                                        attached.remove(&(client.clone(), alias.to_owned()));
                                    }
                                    _ => (),
                                }
                            }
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
                        pending.insert(id, (reply, attaching));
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
                                    retired = true;
                                    break;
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
                                if let Some((reply, attaching)) = pending.remove(&request) {
                                    if let (Ok(_), Some(viewer)) = (&result, attaching) {
                                        attached.insert(viewer);
                                    }
                                    let _ = reply.send(Ok(result));
                                }
                            }
                            Ok(Message::Events(client, events)) => {
                                for event in &events {
                                    if event["kind"] == "exit" {
                                        if let Some(alias) = event["connectionId"].as_str() {
                                            attached.remove(&(client.clone(), alias.to_owned()));
                                        }
                                    }
                                }
                                if client == LOCAL { emit(events); }
                                else if let Some(registry) = sessions.upgrade() {
                                    registry.send_remote(client, events).await;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                if !retired {
                    crate::lifecycle::record(serde_json::json!({
                        "event": "host_connection_lost", "hostPid": host_pid,
                        "desktopPid": std::process::id(), "protocol": protocol,
                        "viewers": attached.len(), "pending": pending.len(),
                    }));
                }
                // Never retry a possibly delivered prompt.
                pending.clear();
                for (client, alias) in attached {
                    let events = vec![serde_json::json!({"kind":"exit", "connectionId":alias,
                        "data":{"hostDisconnected":true,"message":"Kernel session host disconnected"}})];
                    if client == LOCAL {
                        emit(events);
                    } else if let Some(registry) = sessions.upgrade() {
                        registry.send_remote(client, events).await;
                    }
                }
                if retired {
                    return;
                }
            }
        });
        Self(tx)
    }

    async fn ask(&self, call: Call) -> Reply {
        let (tx, rx) = oneshot::channel();
        // Gone guarantees the request never reached the host. A dropped
        // reply is ambiguous, even if the channel has since closed.
        self.0.send((call, tx)).map_err(|_| Lost::Gone)?;
        rx.await
            .unwrap_or_else(|_| Err(Lost::Unreachable("Kernel session host disconnected".into())))
    }

    pub async fn call(&self, call: Call) -> Response {
        self.ask(call).await.unwrap_or_else(|lost| {
            Err(match lost {
                Lost::Gone => "Kernel session host stopped".into(),
                Lost::Unreachable(error) => error,
            })
        })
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
    crate::lifecycle::record(serde_json::json!({"event":"host_ready", "protocol":HOST_PROTOCOL}));
    let relay = Relay::default();
    let sessions = Sessions::keeper(relay.clone());
    loop {
        match timeout(Duration::from_secs(30), listener.accept()).await {
            Ok(result) => {
                let (stream, _) = result?;
                crate::lifecycle::record(serde_json::json!({"event":"desktop_attached"}));
                let result = attached(stream, &sessions, &relay).await;
                crate::lifecycle::record(crate::lifecycle::io_event(
                    "desktop_disconnected",
                    result.as_ref().err(),
                ));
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

    #[cfg(not(target_os = "macos"))]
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
    async fn stopped_host_distinguishes_rejected_calls_from_lost_replies() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let channel = Channel(tx);
        let (reply, ()) = tokio::join!(channel.ask(Call::States), async move {
            let request = rx.recv().await.unwrap();
            drop(rx);
            drop(request);
        });
        assert!(matches!(reply, Err(Lost::Unreachable(_))));
        assert!(matches!(channel.ask(Call::States).await, Err(Lost::Gone)));
    }

    #[tokio::test]
    async fn stopped_host_notifies_attached_viewers_on_socket_loss() {
        let dir = tempfile::tempdir_in(socket_dir().unwrap()).unwrap();
        let path = dir.path().join(format!("{PREFIX}v7.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit = Arc::new(move |events| tx.send(events).unwrap());
        let channel = Channel::start(Weak::new(), emit, Ok(path), true);
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            writer.write_u8(1).await.unwrap();
            let mut lines = BufReader::new(reader).lines();
            let (id, _): (u64, Call) = decode(lines.next_line().await.unwrap()).unwrap();
            write(
                &mut writer,
                Message::Reply(id, Ok(json!({"sessionId":"a"}))),
            )
            .await
            .unwrap();
            // Abrupt EOF, no final agent event.
        };
        let client = async {
            let args = json!({"connectionId":"view","attach":"resume"});
            channel
                .call(Call::Dispatch(LOCAL.into(), "acp_connect".into(), args))
                .await
                .unwrap();
            let events = rx.recv().await.unwrap();
            assert_eq!(events[0]["kind"], "exit");
            assert_eq!(events[0]["connectionId"], "view");
        };
        timeout(Duration::from_secs(5), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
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

    /// A host with its own rules, like the ones before protocol 9.
    fn old_host(rules: Value, running: Value, stuck: Arc<Mutex<bool>>) -> Channel {
        let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
        tokio::spawn(async move {
            let mut rules = rules;
            while let Some((call, reply)) = rx.recv().await {
                if *stuck.lock().unwrap() {
                    let _ = reply.send(Err(Lost::Unreachable("busy".into())));
                    continue;
                }
                let result = match call {
                    Call::Empty => json!(running == json!([])),
                    Call::Dispatch(_, command, args) => match command.as_str() {
                        "acp_running" => running.clone(),
                        "acp_approvals" => rules.clone(),
                        "acp_connect" if args["sessionId"] == running[0]["sessionId"] => json!({}),
                        "acp_connect" => {
                            let _ = reply.send(Ok(Err("absent".into())));
                            continue;
                        }
                        // It would not know a connection of another host.
                        "acp_set_approval" => {
                            assert!(args["connectionId"].is_null());
                            assert_eq!(args["enabled"], false);
                            if args["scope"] == "global" {
                                rules["global"] = json!(false);
                            } else {
                                let keys = rules["harnesses"].as_array_mut().unwrap();
                                keys.retain(|key| *key != args["harnessKey"]);
                            }
                            Value::Null
                        }
                        _ => panic!("{command}"),
                    },
                    _ => panic!(),
                };
                let _ = reply.send(Ok(Ok(result)));
            }
        });
        Channel(tx)
    }

    #[tokio::test]
    async fn turning_approval_off_reaches_old_hosts_or_says_which_sessions_remain() {
        let kit = json!(["kit", ["acp"]]).to_string();
        let on = json!({"global":true, "harnesses":[kit]});
        let running = |id: &str| json!([{"sessionId":id, "executable":"kit", "args":["acp"], "cwd":format!("/code/{id}")}]);
        let stuck = Arc::new(Mutex::new(false));
        let free = || Arc::new(Mutex::new(false));
        let (gone, _) = mpsc::unbounded_channel::<Request>();
        let proxy = Proxy {
            current: old_host(on.clone(), json!([]), free()),
            legacy: vec![
                Older::new(old_host(on.clone(), running("site"), free())),
                Older::new(old_host(on, running("shop"), stuck.clone())),
                Older::new(Channel(gone)),
            ],
            viewers: Mutex::default(),
        };
        let call =
            |command: &str, args| proxy.call(Call::Dispatch(LOCAL.into(), command.into(), args));
        // A host that never answered can still be named by what is attached to it.
        let shop = json!({"connectionId":"b", "sessionId":"shop", "attach":"resume", "executable":"kit", "args":["acp"], "cwd":"/code/shop"});
        call("acp_connect", shop).await.unwrap();
        assert!(proxy.legacy[1]
            .known
            .lock()
            .unwrap()
            .sessions
            .contains_key("shop"));
        let rules = call("acp_approvals", json!({})).await.unwrap();
        assert_eq!(rules["older"][0]["sessions"], json!(["site"]));
        assert_eq!(rules["older"][1]["global"], true);

        // From a session, for its harness. Every host has to hear about it.
        let args = json!({"connectionId":"a", "sessionId":"site", "attach":"resume", "executable":"kit", "args":["acp"]});
        call("acp_connect", args).await.unwrap();
        let args = json!({"connectionId":"a", "scope":"harness", "enabled":false});
        call("acp_set_approval", args).await.unwrap();
        let rules = call("acp_approvals", json!({})).await.unwrap();
        for rules in [&rules, &rules["older"][0], &rules["older"][1]] {
            assert_eq!(
                (&rules["global"], &rules["harnesses"]),
                (&json!(true), &json!([]))
            );
        }

        *stuck.lock().unwrap() = true;
        let off = json!({"scope":"global", "enabled":false});
        let error = call("acp_set_approval", off).await.unwrap_err();
        assert!(error.contains("shop") && !error.contains("site"), "{error}");
        let rules = call("acp_approvals", json!({})).await.unwrap();
        assert_eq!(rules["global"], false);
        assert_eq!(
            rules["older"],
            json!([{"unknown":true, "global":false, "harnesses":[], "sessions":["shop"]}])
        );

        // It is asked again as soon as it answers.
        *stuck.lock().unwrap() = false;
        tokio::time::sleep(RETRY * 6).await;
        let rules = call("acp_approvals", json!({})).await.unwrap();
        assert!(rules["older"].is_null(), "{rules}");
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
                    let _ = reply.send(Ok(result));
                }
            });
            Channel(tx)
        }
        let proxy = Proxy {
            current: channel("current"),
            legacy: vec![Older::new(channel("first")), Older::new(channel("second"))],
            viewers: Mutex::default(),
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
        assert!(proxy.viewers.lock().unwrap().is_empty());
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
