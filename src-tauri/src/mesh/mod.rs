#[cfg(desktop)]
pub mod daemon;
#[cfg(desktop)]
pub mod discovery;
#[cfg(desktop)]
pub mod provision;
#[cfg(desktop)]
pub mod requests;
#[cfg(desktop)]
use requests::outgoing;
mod membership;
mod recovery;
pub(crate) use recovery::supervise;
mod pair;
use membership::Membership;
#[cfg(all(desktop, unix))]
pub(crate) mod keeper;
#[cfg(desktop)]
mod sessions;
mod tailnet;
mod wire;
#[cfg(desktop)]
mod workspaces;

#[cfg(native_gpui)]
use crate::AppHandle;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
#[cfg(not(native_gpui))]
use tauri::{AppHandle, Emitter, Manager, State};
#[cfg(native_gpui)]
type State<'a, T> = &'a T;
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot, watch},
    time::{interval, timeout},
};
use uuid::Uuid;
use wire::{address, Body, Frame, Routes, PORT};

fn client_state(app: &AppHandle) -> State<'_, Client> {
    #[cfg(native_gpui)]
    return &app.client;
    #[cfg(not(native_gpui))]
    app.state()
}

fn identifier(app: &AppHandle) -> &str {
    #[cfg(native_gpui)]
    return app.identifier;
    #[cfg(not(native_gpui))]
    &app.config().identifier
}

#[cfg(not(native_gpui))]
fn event_sink(app: &AppHandle) -> AppHandle {
    app.clone()
}

#[cfg(native_gpui)]
fn event_sink(app: &AppHandle) -> crate::Events {
    app.events.clone()
}

const DEPTH: usize = 12;
const CONNECT: Duration = Duration::from_secs(5);
type Response = Result<Value, String>;
type Pending = HashMap<String, (String, oneshot::Sender<Response>)>;

struct Link {
    tx: mpsc::Sender<Frame>,
    routes: Routes,
    outgoing: bool,
}

#[derive(Default)]
struct Graph {
    links: BTreeMap<String, Link>,
    routes: Routes,
    seeds: BTreeSet<String>,
    dialing: BTreeSet<String>,
    retries: HashMap<String, recovery::Retry>,
    interrupted: BTreeSet<String>,
    pending: Pending,
}

impl Graph {
    // Advertise complete paths, so a bridge never learns a route back through
    // itself. Recompute from live neighbors on withdrawal, including ties.
    fn update(&mut self, me: &str) {
        let mut routes = Routes::new();
        for (peer, link) in &self.links {
            routes.insert(peer.clone(), vec![peer.clone()]);
            for (dest, path) in &link.routes {
                if path.is_empty()
                    || path.len() >= DEPTH
                    || path.last() != Some(dest)
                    || dest == me
                    || path.iter().any(|hop| hop == me || hop == peer)
                {
                    continue;
                }
                if routes
                    .get(dest)
                    .is_some_and(|old| old.len() <= path.len() + 1)
                {
                    continue;
                }
                let mut via = vec![peer.clone()];
                via.extend_from_slice(path);
                routes.insert(dest.clone(), via);
            }
        }
        if self.routes != routes {
            // Retain every advertised computer even if the bridge goes away
            // before our first direct dial succeeds. Client UUIDs cannot listen.
            self.seeds
                .extend(routes.keys().filter(|id| address(id).is_ok()).cloned());
            self.interrupted.extend(
                self.routes
                    .keys()
                    .filter(|id| address(id).is_ok() && !routes.contains_key(*id))
                    .cloned(),
            );
            self.routes = routes;
            self.pending
                .retain(|_, (dest, _)| self.routes.contains_key(dest));
            for link in self.links.values() {
                let _ = link.tx.try_send(Frame::Routes(self.routes.clone()));
            }
        }
    }

    fn next(&self, to: &str) -> Result<mpsc::Sender<Frame>, String> {
        self.routes
            .get(to)
            .and_then(|path| self.links.get(&path[0]))
            .map(|link| link.tx.clone())
            .ok_or_else(|| "Host offline".into())
    }
}

struct Node {
    id: String,
    key: String,
    graph: Mutex<Graph>,
    inbox: mpsc::Sender<(String, Body)>,
    stop: watch::Sender<bool>,
    #[cfg(desktop)]
    hosting: std::sync::OnceLock<(String, Arc<pair::Invitations>)>,
}

impl Node {
    fn new(
        id: String,
        key: String,
        inbox: mpsc::Sender<(String, Body)>,
    ) -> Result<Arc<Self>, String> {
        if key.len() != 64 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("Enter a 64-digit hexadecimal mesh key".into());
        }
        Ok(Arc::new(Self {
            id,
            key: key.to_ascii_lowercase(),
            graph: Mutex::default(),
            inbox,
            stop: watch::channel(false).0,
            #[cfg(desktop)]
            hosting: Default::default(),
        }))
    }

    async fn forward(&self, from: String, to: String, hops: u8, body: Body) -> Result<(), String> {
        if hops == 0 {
            return Err("Mesh hop limit reached".into());
        }
        let tx = self.graph.lock().unwrap().next(&to)?;
        let frame = Frame::Data {
            from,
            to,
            hops: hops - 1,
            body,
        };
        timeout(Duration::from_secs(30), tx.send(frame))
            .await
            .map_err(|_| "Mesh connection busy")?
            .map_err(|_| "Mesh connection closed".into())
    }

    #[cfg(desktop)]
    async fn send(&self, to: String, body: Body) -> Result<(), String> {
        self.forward(self.id.clone(), to, DEPTH as u8, body).await
    }

    async fn call(&self, to: String, command: String, args: Value) -> Response {
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.graph
            .lock()
            .unwrap()
            .pending
            .insert(id.clone(), (to.clone(), tx));
        let limit = match command.as_str() {
            "mesh_info"
            | "mesh_catalog"
            | "workspace_progress"
            | "workspace_cancel"
            | "workspace_export_info" => 12,
            "acp_request" => 3600,
            _ => 360,
        };
        let body = Body::Call {
            id: id.clone(),
            command,
            args,
        };
        let result = async {
            self.forward(self.id.clone(), to, DEPTH as u8, body).await?;
            timeout(Duration::from_secs(limit), rx)
                .await
                .map_err(|_| "Remote request timed out")?
                .map_err(|_| "Host disconnected")?
        }
        .await;
        self.graph.lock().unwrap().pending.remove(&id);
        result
    }

    fn start(self: &Arc<Self>) {
        let node = self.clone();
        let mut stop = self.stop.subscribe();
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! { _ = stop.changed() => break, _ = tick.tick() => {} }
                if *stop.borrow() {
                    break;
                }
                let mut graph = node.graph.lock().unwrap();
                for host in graph.due(&node.id, std::time::Instant::now()) {
                    let n = node.clone();
                    tokio::spawn(async move {
                        let connected = n.dial(&host).await.is_ok();
                        let mut graph = n.graph.lock().unwrap();
                        graph.dialing.remove(&host);
                        if connected || graph.links.contains_key(&host) {
                            graph.retries.remove(&host);
                        } else {
                            graph.retries.entry(host).or_default().failed();
                        }
                    });
                }
            }
        });
    }

    async fn dial(self: &Arc<Self>, host: &str) -> Result<(), String> {
        let ip = address(host)?;
        if host == self.id {
            return Err("Already on this host".into());
        }
        let mut stream = timeout(CONNECT, TcpStream::connect((ip, PORT)))
            .await
            .map_err(|_| "Tailscale connection timed out")?
            .map_err(|e| e.to_string())?;
        let _ = stream.set_nodelay(true);
        tokio::io::AsyncWriteExt::write_u8(&mut stream, pair::LINK)
            .await
            .map_err(|e| e.to_string())?;
        self.link(stream, Some(host))
            .await
            .map_err(|e| e.to_string())
    }

    async fn link(
        self: &Arc<Self>,
        mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        expected: Option<&str>,
    ) -> io::Result<()> {
        let outgoing = expected.is_some();
        let peer = timeout(CONNECT, async {
            wire::authenticate(&mut stream, self.key.as_bytes(), outgoing).await?;
            wire::write(
                &mut stream,
                &Frame::Routes(BTreeMap::from([(self.id.clone(), vec![])])),
            )
            .await?;
            let Frame::Routes(hello) = wire::read(&mut stream).await? else {
                return Err(io::Error::other("Invalid hello"));
            };
            hello
                .into_keys()
                .next()
                .ok_or(io::Error::other("Missing peer ID"))
        })
        .await.map_err(|_| io::Error::new(io::ErrorKind::TimedOut,"No handshake from Kernel. Check the host firewall and Tailscale access to TCP 47631."))??;
        if peer == self.id
            || expected.is_some_and(|id| peer != id)
            || (address(&peer).is_err() && Uuid::parse_str(&peer).is_err())
        {
            return Err(io::Error::other("Wrong peer identity"));
        }
        let mut stop = self.stop.subscribe();
        if *stop.borrow() {
            return Err(io::Error::other("Mesh stopped"));
        }
        let (tx, mut rx) = mpsc::channel(128);
        {
            let mut g = self.graph.lock().unwrap();
            // Simultaneous dials must retain the same socket on both ends.
            if let Some(old) = g.links.get(&peer) {
                if old.outgoing == outgoing || outgoing != (self.id < peer) {
                    return Ok(());
                }
            }
            g.retries.remove(&peer);
            g.links.insert(
                peer.clone(),
                Link {
                    tx: tx.clone(),
                    routes: Routes::new(),
                    outgoing,
                },
            );
            g.update(&self.id);
            let _ = tx.try_send(Frame::Routes(g.routes.clone()));
        }
        let node = self.clone();
        tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(stream);
            let reader = async {
                loop {
                    let frame = timeout(Duration::from_secs(35), wire::read(&mut r)).await??;
                    match frame {
                        Frame::Routes(routes) => {
                            let mut g = node.graph.lock().unwrap();
                            let Some(link) =
                                g.links.get_mut(&peer).filter(|l| l.tx.same_channel(&tx))
                            else {
                                break;
                            };
                            link.routes = routes;
                            g.update(&node.id);
                        }
                        Frame::Data {
                            from,
                            to,
                            hops,
                            body,
                        } if to != node.id => {
                            let _ = node.forward(from, to, hops, body).await;
                        }
                        Frame::Data {
                            from,
                            body: Body::Reply { id, result },
                            ..
                        } => {
                            let mut g = node.graph.lock().unwrap();
                            if g.pending.get(&id).is_some_and(|(dest, _)| dest == &from) {
                                if let Some((_, sender)) = g.pending.remove(&id) {
                                    let _ = sender.send(result);
                                }
                            }
                        }
                        Frame::Data { from, body, .. } => {
                            if node.inbox.send((from, body)).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                Ok::<_, io::Error>(())
            };
            let writer = async {
                let mut tick = interval(Duration::from_secs(10));
                loop {
                    let frame = tokio::select! {
                        Some(frame) = rx.recv() => frame,
                        _ = tick.tick() => Frame::Routes(node.graph.lock().unwrap().routes.clone()),
                    };
                    timeout(Duration::from_secs(30), wire::write(&mut w, &frame)).await??;
                }
                #[allow(unreachable_code)]
                Ok::<_, io::Error>(())
            };
            tokio::select! { _ = stop.changed()=>(), _ = reader=>(), _ = writer=>() }
            let mut g = node.graph.lock().unwrap();
            if g.links
                .get(&peer)
                .is_some_and(|link| link.tx.same_channel(&tx))
            {
                g.links.remove(&peer);
                g.update(&node.id);
            }
        });
        Ok(())
    }
}
#[derive(Default)]
pub struct Client {
    #[cfg(desktop)]
    approval: Mutex<Option<(String, oneshot::Sender<bool>)>>,
    runtime: tokio::sync::Mutex<recovery::Runtime>,
    #[cfg(desktop)]
    sessions: std::sync::OnceLock<Arc<sessions::Sessions>>,
}

#[cfg(desktop)]
impl Client {
    fn sessions(&self, app: &AppHandle) -> Arc<sessions::Sessions> {
        self.sessions
            .get_or_init(|| {
                let app = event_sink(app);
                #[cfg(unix)]
                let start = sessions::Sessions::desktop;
                #[cfg(not(unix))]
                let start = sessions::Sessions::start;
                start(move |events| {
                    let _ = app.emit("acp-events", events);
                })
            })
            .clone()
    }

    pub async fn shutdown(&self) {
        if let Some(sessions) = self.sessions.get() {
            sessions.shutdown().await;
        }
    }
}

#[cfg(desktop)]
#[cfg_attr(not(native_gpui), tauri::command)]
pub async fn local_session(
    app: AppHandle,
    client: State<'_, Client>,
    command: String,
    args: Value,
) -> Response {
    client
        .sessions(&app)
        .dispatch(sessions::LOCAL.into(), &command, args)
        .await
}

#[derive(Serialize)]
pub struct Status {
    mobile: bool,
    joined: bool,
    hosts: Routes,
    known: BTreeSet<String>,
    reconnecting: bool,
    warning: Option<String>,
    network: Option<String>,
    local: Option<String>,
    hosting: Option<String>,
    inviting: bool,
}

#[cfg_attr(not(native_gpui), tauri::command)]
pub async fn mesh_status(app: AppHandle, client: State<'_, Client>) -> Result<Status, String> {
    let local = recovery::interface().await?;
    let mut runtime = client.runtime.lock().await;
    runtime.reconcile(&app, &client, local.as_deref()).await;
    let mut status = runtime.status(local);
    // A host can go down and come back between polls, especially during iOS
    // suspension. Deliver the withdrawal once so stale viewer IDs are retired.
    for id in runtime.take_interruptions() {
        if status.hosting.as_ref() != Some(&id) && status.hosts.remove(&id).is_some() {
            status.reconnecting = true;
        }
    }
    Ok(status)
}
#[cfg(desktop)]
#[cfg_attr(not(native_gpui), tauri::command)]
pub async fn mesh_invite(client: State<'_, Client>, show: bool) -> Result<Option<String>, String> {
    let current = client.runtime.lock().await;
    let (ip, invites) = current
        .node
        .as_ref()
        .and_then(|node| node.hosting.get())
        .ok_or("Start hosting first")?;
    if show {
        Ok(Some(invites.issue(ip)))
    } else {
        invites.cancel();
        Ok(None)
    }
}

#[cfg_attr(not(native_gpui), tauri::command)]
pub async fn mesh_join(
    app: AppHandle,
    client: State<'_, Client>,
    code: Option<String>,
) -> Result<String, String> {
    join(app, client, code, false).await
}

async fn join(
    app: AppHandle,
    client: State<'_, Client>,
    code: Option<String>,
    host_after_pairing: bool,
) -> Result<String, String> {
    let local = recovery::interface()
        .await?
        .ok_or("Connect Tailscale to use the device mesh.")?;
    let mut runtime = client.runtime.lock().await;
    runtime.restore(&app).await?;
    let (host, desired) = if let Some(code) = code {
        if runtime.member.is_some() {
            return Err("Leave your current mesh before joining another.".into());
        }
        let (host, key) = pair::join(&code).await?;
        (
            host.clone(),
            Membership {
                key,
                hosting: host_after_pairing,
                peers: BTreeSet::from([host]),
            },
        )
    } else {
        #[cfg(mobile)]
        return Err("Scan a Kernel pairing code.".into());
        #[cfg(desktop)]
        {
            let mut desired = runtime.member.clone().unwrap_or_else(|| Membership {
                key: pair::random_key(),
                hosting: true,
                peers: BTreeSet::new(),
            });
            desired.hosting = true;
            (local.clone(), desired)
        }
    };
    // A redeemed invitation is single-use. Keep the membership even if the
    // network drops before the authenticated link can be established.
    runtime.member = Some(desired);
    runtime.reconcile(&app, &client, Some(&local)).await;
    if (host_after_pairing || host == local) && runtime.status(Some(local)).hosting.is_none() {
        return Err(runtime
            .warning
            .clone()
            .unwrap_or_else(|| "Waiting for Tailscale".into()));
    }
    // The pairing form may immediately set a host name. Give the first dial
    // time to publish its route, without making enrollment depend on it.
    let node = runtime.node.clone();
    drop(runtime);
    if let Some(node) = node {
        let _ = timeout(CONNECT, async {
            while !node.graph.lock().unwrap().routes.contains_key(&host) {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await;
    }
    Ok(host)
}
#[cfg_attr(not(native_gpui), tauri::command)]
pub async fn mesh_leave(app: AppHandle, client: State<'_, Client>) -> Result<(), String> {
    let mut runtime = client.runtime.lock().await;
    #[cfg(desktop)]
    {
        runtime.restore(&app).await?;
        if let Some(key) = runtime
            .member
            .as_ref()
            .filter(|m| m.hosting)
            .map(|m| m.key.clone())
        {
            runtime.disconnect();
            workspaces::leave(&key).await?;
        }
    }
    membership::clear(identifier(&app)).await?;
    runtime.forget();
    #[cfg(desktop)]
    if let Some(sessions) = client.sessions.get() {
        sessions.leave();
    }
    Ok(())
}
#[cfg_attr(not(native_gpui), tauri::command)]
pub async fn mesh_call(
    client: State<'_, Client>,
    host: String,
    command: String,
    args: Value,
) -> Response {
    address(&host)?;
    let node = client
        .runtime
        .lock()
        .await
        .node
        .clone()
        .ok_or("Join a mesh first")?;
    node.call(host, command, args).await
}

#[cfg(native_gpui)]
impl Client {
    pub(crate) async fn stop(&self) {
        self.runtime.lock().await.disconnect();
        #[cfg(desktop)]
        self.shutdown().await;
    }
}

#[cfg(test)]
mod tests;
