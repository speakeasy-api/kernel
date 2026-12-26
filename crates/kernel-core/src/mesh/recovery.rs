//! Membership outlives individual listeners, TCP links and interface changes.
use super::*;
use membership::Meshes;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Retry {
    attempts: u32,
    after: Option<Instant>,
}

impl Retry {
    /// Whether it is time. If so, no other attempt starts until this one is over.
    pub(super) fn start(&mut self) -> bool {
        let now = Instant::now();
        let due = self.after.is_none_or(|at| now >= at);
        if due {
            self.after = Some(now + Duration::from_secs(24 * 60 * 60));
        }
        due
    }

    pub(super) fn failed(&mut self) {
        let delay = 1u64 << self.attempts.min(5);
        self.attempts = self.attempts.saturating_add(1);
        let jitter = (Uuid::new_v4().as_u128() % 1000) as u64;
        self.after = Some(Instant::now() + Duration::from_millis(delay * 1000 + jitter));
    }
}

impl Graph {
    #[cfg(desktop)]
    pub(super) fn connected_clients(&self) -> BTreeSet<String> {
        self.links
            .values()
            .filter_map(|link| link.client_ip.clone())
            .collect()
    }

    pub(super) fn due(&mut self, me: &str, now: Instant) -> Vec<String> {
        let mut due = Vec::new();
        for host in &self.seeds {
            if self.dialing.len() >= 8 {
                break;
            }
            if host != me
                && !self.links.contains_key(host)
                && !self
                    .retries
                    .get(host)
                    .and_then(|r| r.after)
                    .is_some_and(|at| now < at)
                && self.dialing.insert(host.clone())
            {
                due.push(host.clone());
            }
        }
        due
    }
}

pub(super) async fn interface() -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(tailnet::local_ip)
        .await
        .map_err(|e| e.to_string())
}

/// Whether a machine of this mesh is reachable from here.
async fn answers(member: &Membership, local: &str) -> bool {
    let try_one = |host: String| {
        let key = member.key.clone();
        async move {
            let ip = address(&host).ok()?;
            let mut stream = TcpStream::connect((ip, PORT)).await.ok()?;
            tokio::io::AsyncWriteExt::write_u8(&mut stream, pair::LINK)
                .await
                .ok()?;
            wire::authenticate(&mut stream, key.as_bytes(), true)
                .await
                .ok()
        }
    };
    let mut tries = tokio::task::JoinSet::new();
    for host in member.peers.iter().filter(|ip| *ip != local).take(8) {
        tries.spawn(timeout(Duration::from_secs(3), try_one(host.clone())));
    }
    while let Some(result) = tries.join_next().await {
        if matches!(result, Ok(Ok(Some(())))) {
            return true;
        }
    }
    false
}

// Desktop recovery continues even when the window is hidden.
pub(crate) async fn supervise(app: AppHandle) {
    let mut tick = interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let client = &app.client;
        let Ok(local) = interface().await else {
            continue;
        };
        let mut runtime = client.runtime.lock().await;
        runtime.reconcile(&app, client, local.as_deref()).await;
    }
}

/// How long an answer about the tailnet holds while the address stays the same.
const TAILNET: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Runtime {
    loaded: bool,
    interrupted: BTreeSet<String>,
    saved: Meshes,
    meshes: Meshes,
    /// The key of the mesh for this tailnet, which comes first in `meshes`.
    active: Option<String>,
    pub(super) node: Option<Arc<Node>>,
    local: Option<String>,
    tailnet: Option<Tailnet>,
    hostname: Arc<Mutex<Option<String>>>,
    asked: Option<Instant>,
    failures: u8,
    pub(super) warning: Option<String>,
}

impl Runtime {
    pub(super) async fn restore(&mut self, app: &AppHandle) -> Result<(), String> {
        if !self.loaded {
            self.saved = membership::load(app.identifier).await?;
            self.meshes = self.saved.clone();
            self.loaded = true;
        }
        Ok(())
    }

    pub(super) fn member(&self) -> Option<&Membership> {
        let key = self.active.as_ref()?;
        self.meshes.meshes.iter().find(|m| m.key == *key)
    }

    pub(super) fn tailnet(&self) -> Option<&Tailnet> {
        self.tailnet.as_ref()
    }

    /// Connected to a tailnet that has no mesh yet. Until the first look, that
    /// isn't known.
    #[cfg(desktop)]
    pub(super) fn unpaired(&self) -> bool {
        self.local.is_some() && self.asked.is_some() && self.active.is_none()
    }

    pub(super) fn disconnect(&mut self) {
        if let Some(node) = self.node.take() {
            node.stop.send_replace(true);
            let mut graph = node.graph.lock().unwrap();
            self.interrupted.extend(graph.seeds.iter().cloned());
            graph.pending.clear();
        }
    }

    pub(super) fn take_interruptions(&mut self) -> BTreeSet<String> {
        if let Some(node) = &self.node {
            self.interrupted
                .append(&mut node.graph.lock().unwrap().interrupted);
        }
        std::mem::take(&mut self.interrupted)
    }

    pub(super) fn enter(&mut self, member: Membership) {
        self.disconnect();
        self.active = Some(member.key.clone());
        self.meshes.enter(member);
    }

    /// Forget a mesh. Returns whether it was the current one.
    pub(super) async fn leave(
        &mut self,
        app: &AppHandle,
        network: Option<&str>,
    ) -> Result<bool, String> {
        self.restore(app).await?;
        self.remember();
        let active = self.member().map(Membership::network);
        let Some(network) = network.or(active.as_deref()) else {
            return Ok(false);
        };
        let mut rest = self.meshes.clone();
        rest.meshes.retain(|m| m.network() != network);
        if active.as_deref() == Some(network) {
            self.disconnect();
        }
        membership::save(app.identifier, &rest).await?;
        self.saved = rest;
        Ok(self.forget(network))
    }

    pub(super) fn forget(&mut self, network: &str) -> bool {
        let current = self.member().is_some_and(|m| m.network() == network);
        if current {
            self.disconnect();
            self.active = None;
            self.interrupted.clear();
        }
        self.meshes.meshes.retain(|m| m.network() != network);
        current
    }

    pub(super) fn remember(&mut self) {
        let (Some(node), Some(key)) = (&self.node, &self.active) else {
            return;
        };
        if let Some(member) = self.meshes.meshes.iter_mut().find(|m| m.key == *key) {
            member.guests = node.guests.book();
            member.peers.extend(
                node.graph
                    .lock()
                    .unwrap()
                    .seeds
                    .iter()
                    .filter(|id| self.local.as_ref() != Some(*id))
                    .cloned(),
            );
        }
    }

    /// Find out which tailnet this device is on and switch to its mesh.
    pub(super) async fn locate(
        &mut self,
        app: &AppHandle,
        local: Option<&str>,
    ) -> Result<(), String> {
        self.restore(app).await?;
        self.remember();
        if self.local.as_deref() != local {
            self.disconnect();
            self.local = local.map(str::to_owned);
            self.tailnet = None;
            self.hostname = Default::default();
            self.asked = None;
        }
        let mut probe = false;
        if let Some(local) = local.filter(|_| self.asked.is_none_or(|at| at.elapsed() >= TAILNET)) {
            match tailnet::lookup(local).await {
                tailnet::Lookup::Known(tailnet, hostname) => {
                    *self.hostname.lock().unwrap() = hostname;
                    self.tailnet = Some(tailnet);
                    self.failures = 0;
                    self.asked = Some(Instant::now());
                }
                tailnet::Lookup::Unavailable => {
                    probe = true;
                    self.asked = Some(Instant::now());
                }
                // It can fail for a moment during a switch, or always.
                tailnet::Lookup::Failed => {
                    self.failures += 1;
                    if self.failures >= 3 {
                        self.failures = 0;
                        probe = true;
                        self.asked = Some(Instant::now());
                    }
                }
            }
        }
        let mut current = self.meshes.current(self.tailnet.as_ref(), local);
        // Tailscale gave this device another address, and there is nothing to
        // ask about the tailnet. The mesh whose machines answer is the one.
        if let Some(local) = local.filter(|_| probe && current.is_none()) {
            for (i, member) in self.meshes.meshes.iter().enumerate() {
                if answers(member, local).await {
                    current = Some(i);
                    break;
                }
            }
        }
        let Some(i) = current else {
            self.disconnect();
            self.active = None;
            return Ok(());
        };
        let mut member = self.meshes.meshes[i].clone();
        if self.active.as_ref() != Some(&member.key) {
            self.disconnect();
            self.active = Some(member.key.clone());
        }
        if let Some(local) = local {
            member.peers.remove(local);
            member.address = Some(local.into());
            if self.tailnet.is_some() {
                member.tailnet.clone_from(&self.tailnet);
            }
        }
        self.meshes.enter(member);
        Ok(())
    }

    /// Save now what usually waits for the next round.
    pub(super) async fn store(&mut self, app: &AppHandle) -> Result<(), String> {
        self.remember();
        if self.saved != self.meshes {
            membership::save(app.identifier, &self.meshes).await?;
            self.saved = self.meshes.clone();
        }
        Ok(())
    }

    pub(super) async fn reconcile(
        &mut self,
        app: &AppHandle,
        client: &Client,
        local: Option<&str>,
    ) {
        self.warning = None;
        if let Err(error) = self.locate(app, local).await {
            self.warning = Some(error);
            return;
        }
        if self.saved != self.meshes {
            match membership::save(app.identifier, &self.meshes).await {
                Ok(()) => self.saved = self.meshes.clone(),
                Err(e) => self.warning = Some(format!("Could not remember this mesh: {e}")),
            }
        }
        let Some(local) = local.filter(|_| self.active.is_some()) else {
            return;
        };
        if let Err(error) = self.connect(app, client, local).await {
            self.warning = Some(error);
        }
    }

    async fn connect(
        &mut self,
        app: &AppHandle,
        _client: &Client,
        _local: &str,
    ) -> Result<(), String> {
        let member = self.member().ok_or("Join a mesh first")?.clone();
        if self.node.is_none() {
            let (tx, mut rx) = mpsc::channel(128);
            let guests = Arc::new(Guests::new(member.guests.clone()));
            let id = Uuid::new_v4().to_string();
            let node = Node::with_guests(id, member.key.clone(), tx, guests)?;
            node.graph.lock().unwrap().seeds.clone_from(&member.peers);
            let sink = app.events.clone();
            tokio::spawn(async move {
                while let Some((from, body)) = rx.recv().await {
                    if let Body::Events(batch) = body {
                        if address(&from).is_ok() {
                            sink.emit(&format!("mesh-events-{}", from.replace('.', "-")), batch);
                        }
                    }
                }
            });
            node.start();
            self.node = Some(node);
        }
        #[cfg(desktop)]
        if member.hosting {
            let node = self.node.as_ref().unwrap();
            if node.hosting.get().is_none() {
                let sessions = _client.sessions(app);
                daemon::start_local(
                    node,
                    _local.into(),
                    member.tailnet,
                    self.hostname.clone(),
                    sessions,
                )
                .await?;
            } else if !node.graph.lock().unwrap().links.contains_key(_local) {
                // The listener exited. A fresh node owns the replacement listener.
                self.disconnect();
            }
        }
        Ok(())
    }

    pub(super) fn status(&self, local: Option<String>) -> Status {
        let mut hosts = self
            .node
            .as_ref()
            .map(|n| n.graph.lock().unwrap().routes.clone())
            .unwrap_or_default();
        hosts.retain(|k, _| address(k).is_ok());
        #[cfg(desktop)]
        let hosted = self.node.as_ref().and_then(|node| node.hosting.get());
        let member = self.member();
        let known = member.map(|m| m.peers.clone()).unwrap_or_default();
        let reconnecting = member.is_some_and(|m| {
            local.is_none()
                || known.iter().any(|id| !hosts.contains_key(id))
                || (m.hosting && !local.as_ref().is_some_and(|ip| hosts.contains_key(ip)))
        });
        // What is shared stays known while there is no connection.
        let guests = match &self.node {
            Some(node) => node.guests.clone(),
            None => Arc::new(Guests::new(
                member.map(|m| m.guests.clone()).unwrap_or_default(),
            )),
        };
        let mut shared = guests.hosts();
        shared.retain(|ip, _| !known.contains(ip) && !hosts.contains_key(ip));
        for (ip, _) in shared.iter().filter(|(_, host)| host.online()) {
            hosts.insert(ip.clone(), vec![ip.clone()]);
        }
        Status {
            shared,
            guests: guests.guests(),
            #[cfg(desktop)]
            offering: guests.offering(),
            #[cfg(mobile)]
            offering: false,
            mobile: cfg!(mobile),
            local,
            hosts,
            known,
            reconnecting,
            warning: self.warning.clone(),
            network: member.map(Membership::network),
            joined: member.is_some(),
            tailnet: self
                .tailnet
                .as_ref()
                .or(member.and_then(|m| m.tailnet.as_ref()))
                .map(|t| t.name.clone()),
            paused: self
                .meshes
                .meshes
                .iter()
                .filter(|m| self.active.as_ref() != Some(&m.key))
                .map(|m| Paused {
                    network: m.network(),
                    tailnet: m.tailnet.as_ref().map(|t| t.name.clone()),
                    machines: m.peers.len(),
                })
                .collect(),
            #[cfg(desktop)]
            hosting: hosted.map(|(host, _)| host.id.clone()),
            #[cfg(desktop)]
            connected_clients: hosted
                .map(|(host, _)| host.graph.lock().unwrap().connected_clients())
                .unwrap_or_default(),
            #[cfg(mobile)]
            connected_clients: BTreeSet::new(),
            #[cfg(desktop)]
            inviting: hosted.is_some_and(|(_, invites)| invites.active()),
            #[cfg(mobile)]
            hosting: None,
            #[cfg(mobile)]
            inviting: false,
        }
    }
}
