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
mod guests;
mod pair;
use guests::Guests;
use membership::Membership;
use tailnet::Tailnet;
#[cfg(desktop)]
mod attachments;
#[cfg(all(desktop, unix))]
pub(crate) mod keeper;
#[cfg(desktop)]
mod sessions;
mod tailnet;
mod wire;
#[cfg(desktop)]
mod workspaces;
#[cfg(desktop)]
pub(crate) use workspaces::review_local as workspace_review;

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
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot, watch},
    time::{interval, timeout},
};
use uuid::Uuid;
use wire::{address, Body, Frame, Routes, PORT};

const DEPTH: usize = 12;
const CONNECT: Duration = Duration::from_secs(5);
fn valid_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())
}

type Response = Result<Value, String>;
type Pending = HashMap<String, (String, oneshot::Sender<Response>)>;

struct Link {
    client_ip: Option<String>,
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
            let old = std::mem::replace(&mut self.routes, routes);
            // Requests to a machine shared with us have no route, and end with
            // its connection.
            self.pending
                .retain(|_, (dest, _)| self.routes.contains_key(dest) || !old.contains_key(dest));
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
    guests: Arc<Guests>,
    #[cfg(desktop)]
    hosting: std::sync::OnceLock<(Arc<Node>, Arc<pair::Invitations>)>,
}

impl Node {
    #[cfg(test)]
    fn new(
        id: String,
        key: String,
        inbox: mpsc::Sender<(String, Body)>,
    ) -> Result<Arc<Self>, String> {
        Self::with_guests(id, key, inbox, Arc::default())
    }

    fn with_guests(
        id: String,
        key: String,
        inbox: mpsc::Sender<(String, Body)>,
        guests: Arc<Guests>,
    ) -> Result<Arc<Self>, String> {
        if !valid_key(&key) {
            return Err("Enter a 64-digit hexadecimal mesh key".into());
        }
        Ok(Arc::new(Self {
            id,
            key: key.to_ascii_lowercase(),
            graph: Mutex::default(),
            inbox,
            stop: watch::channel(false).0,
            guests,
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
            | "mesh_guests"
            | "workspace_progress"
            | "workspace_cancel"
            | "workspace_review_cancel"
            | "workspace_export_info" => 12,
            "acp_request" | "acp_request_with_files" => 3600,
            _ => 360,
        };
        let body = Body::Call {
            id: id.clone(),
            command,
            args,
        };
        let result = async {
            // Only for our own requests. What others in the mesh send through
            // this device must never reach a machine that is shared with us.
            let own = self.graph.lock().unwrap().routes.contains_key(&to);
            if let Some(tx) = self.guests.next(&to).filter(|_| !own) {
                let frame = Frame::Data {
                    from: String::new(),
                    to,
                    hops: 0,
                    body,
                };
                timeout(Duration::from_secs(30), tx.send(frame))
                    .await
                    .map_err(|_| "Mesh connection busy")?
                    .map_err(|_| "Host offline")?;
            } else {
                self.forward(self.id.clone(), to, DEPTH as u8, body).await?;
            }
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
        guests::start(self);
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
            return Err("The session is already on this machine".into());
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
        stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        expected: Option<&str>,
    ) -> io::Result<()> {
        self.link_from(stream, expected, None).await
    }

    async fn link_from(
        self: &Arc<Self>,
        mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        expected: Option<&str>,
        source: Option<String>,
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
        .await.map_err(|_| io::Error::new(io::ErrorKind::TimedOut,"No handshake from Kernel. Check that machine’s firewall and Tailscale access to TCP 47631."))??;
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
                    // UUID clients have no routable host ID. Match them to discovery
                    // by the accepted socket address for the lifetime of this link.
                    client_ip: source.filter(|_| Uuid::parse_str(&peer).is_ok()),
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
                let sink = app.events.clone();
                #[cfg(unix)]
                let start = sessions::Sessions::desktop;
                #[cfg(not(unix))]
                let start = sessions::Sessions::start;
                start(move |events| {
                    sink.emit("acp-events", events);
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
pub async fn local_session(
    app: AppHandle,
    client: &Client,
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
    connected_clients: BTreeSet<String>,
    known: BTreeSet<String>,
    reconnecting: bool,
    warning: Option<String>,
    network: Option<String>,
    local: Option<String>,
    hosting: Option<String>,
    inviting: bool,
    /// The connected tailnet, where it is known.
    tailnet: Option<String>,
    /// The meshes of other tailnets. They wait until this device is back there.
    paused: Vec<Paused>,
    /// Who can see something of this mesh.
    guests: Vec<guests::Guest>,
    /// The machines that others share with us, by address.
    shared: BTreeMap<String, guests::Host>,
    /// Whether a guest invitation is open.
    offering: bool,
}

#[derive(Serialize)]
pub struct Paused {
    network: String,
    tailnet: Option<String>,
    machines: usize,
}

pub async fn mesh_status(app: AppHandle, client: &Client) -> Result<Status, String> {
    let local = recovery::interface().await?;
    let mut runtime = client.runtime.lock().await;
    runtime.reconcile(&app, client, local.as_deref()).await;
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
pub async fn mesh_invite(client: &Client, show: bool) -> Result<Option<String>, String> {
    let current = client.runtime.lock().await;
    let (host, invites) = current
        .node
        .as_ref()
        .and_then(|node| node.hosting.get())
        .ok_or("Start hosting first")?;
    if show {
        Ok(Some(invites.issue(&host.id)))
    } else {
        invites.cancel();
        Ok(None)
    }
}

pub async fn mesh_join(
    app: AppHandle,
    client: &Client,
    code: Option<String>,
) -> Result<String, String> {
    join(app, client, code, false).await
}

async fn join(
    app: AppHandle,
    client: &Client,
    code: Option<String>,
    host_after_pairing: bool,
) -> Result<String, String> {
    let local = recovery::interface()
        .await?
        .ok_or("Connect Tailscale to use the device mesh.")?;
    let mut runtime = client.runtime.lock().await;
    runtime.locate(&app, Some(&local)).await?;
    let (host, mut desired) = if let Some(code) = code {
        if runtime.member().is_some() {
            return Err(
                "Disconnect this device in Machines before you pair it with another group.".into(),
            );
        }
        let (host, welcome) = pair::join(&code).await?;
        let mut member = Membership::new(welcome.key, host_after_pairing);
        member.peers.insert(host.clone());
        member.tailnet = welcome.tailnet;
        (host, member)
    } else {
        #[cfg(mobile)]
        return Err("Scan a Kernel pairing code.".into());
        #[cfg(desktop)]
        {
            let mut desired = runtime
                .member()
                .cloned()
                .unwrap_or_else(|| Membership::new(pair::random_key(), true));
            desired.hosting = true;
            (local.clone(), desired)
        }
    };
    // A redeemed invitation is single-use. Keep the membership even if the
    // network drops before the authenticated link can be established.
    if let Some(tailnet) = runtime.tailnet() {
        desired.tailnet = Some(tailnet.clone());
    }
    desired.address = Some(local.clone());
    runtime.enter(desired);
    runtime.reconcile(&app, client, Some(&local)).await;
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
/// Invite a colleague, or without terms, withdraw the open invitation.
#[cfg(desktop)]
pub async fn mesh_share(
    client: &Client,
    terms: Option<guests::Terms>,
) -> Result<Option<String>, String> {
    let current = client.runtime.lock().await;
    let (host, _) = (current.node.as_ref())
        .and_then(|node| node.hosting.get())
        .ok_or("Start hosting first")?;
    host.guests.offer(&host.id, terms)
}

/// Change what a guest can do, or without terms, stop sharing with them.
pub async fn mesh_guest(
    app: AppHandle,
    client: &Client,
    id: Uuid,
    terms: Option<guests::Terms>,
) -> Result<(), String> {
    let mut runtime = client.runtime.lock().await;
    let node = runtime.node.clone().ok_or("Join a mesh first")?;
    node.guests.update(id, terms)?;
    runtime.store(&app).await
}

/// Forget a colleague's mesh on all of our devices.
pub async fn mesh_unlink(app: AppHandle, client: &Client, id: Uuid) -> Result<(), String> {
    let mut runtime = client.runtime.lock().await;
    let node = runtime.node.clone().ok_or("Join a mesh first")?;
    node.guests.unlink(id);
    runtime.store(&app).await
}

/// Accept a colleague's invitation.
pub async fn mesh_accept(app: AppHandle, client: &Client, code: String) -> Result<String, String> {
    if guests::parse(&code).is_none() {
        return Err("Not a Kernel guest invitation.".into());
    }
    let local = recovery::interface()
        .await?
        .ok_or("Connect Tailscale to open the invitation.")?;
    let mut runtime = client.runtime.lock().await;
    runtime.locate(&app, Some(&local)).await?;
    if runtime.member().is_none() {
        #[cfg(mobile)]
        return Err("Pair this phone with your own computer first.".into());
        // The link needs a mesh of ours to live in. This one has no machines yet.
        #[cfg(desktop)]
        {
            let mut member = Membership::new(pair::random_key(), false);
            member.tailnet = runtime.tailnet().cloned();
            member.address = Some(local.clone());
            runtime.enter(member);
        }
    }
    runtime.reconcile(&app, client, Some(&local)).await;
    let node = runtime.node.clone().ok_or("Connect Tailscale first")?;
    let host = guests::accept(&node, &code).await?;
    runtime.store(&app).await?;
    drop(runtime);
    let _ = timeout(CONNECT, async {
        while node.guests.next(&host).is_none() {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await;
    Ok(host)
}

/// Leave the current mesh, or a paused one by its network.
pub async fn mesh_leave(
    app: AppHandle,
    client: &Client,
    network: Option<String>,
) -> Result<(), String> {
    let mut runtime = client.runtime.lock().await;
    let current = runtime.leave(&app, network.as_deref()).await?;
    #[cfg(desktop)]
    if let Some(sessions) = client.sessions.get().filter(|_| current) {
        sessions.leave();
    }
    let _ = current;
    Ok(())
}
pub async fn mesh_call(client: &Client, host: String, command: String, args: Value) -> Response {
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

impl Client {
    pub(crate) async fn stop(&self) {
        self.runtime.lock().await.disconnect();
        #[cfg(desktop)]
        self.shutdown().await;
    }
}

#[cfg(test)]
mod tests;
