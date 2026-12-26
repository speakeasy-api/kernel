use super::sessions::Sessions;
use super::*;
use membership::Meshes;
use serde_json::json;
use std::path::PathBuf;
use tokio::net::TcpListener;

async fn directories(args: Value) -> Response {
    let path = args["path"].as_str().ok_or("Missing path")?;
    let base = if path.is_empty() {
        std::env::home_dir().ok_or("No home directory")?
    } else {
        PathBuf::from(path)
    };
    let path = tokio::fs::canonicalize(base)
        .await
        .map_err(|e| e.to_string())?;
    let mut entries = tokio::fs::read_dir(&path)
        .await
        .map_err(|e| e.to_string())?;
    let mut directories = vec![];
    while let Some(entry) = entries.next_entry().await.map_err(|e| e.to_string())? {
        if entry.file_type().await.is_ok_and(|kind| kind.is_dir()) {
            if let Ok(name) = entry.file_name().into_string() {
                directories.push(name);
            }
        }
    }
    directories.sort();
    Ok(json!({"path":path,"directories":directories}))
}

// The device, not the ephemeral mesh key, owns its history and display name.
#[derive(Clone, Default, Serialize, serde::Deserialize, PartialEq)]
pub(super) struct Metadata {
    pub name: String,
    // Null is a tombstone: bootstrapping from a stale client must not resurrect a deletion.
    pub catalog: BTreeMap<String, Value>,
    // Conversation -> archived version. A restore blocks stale archive seeds.
    #[serde(default)]
    pub archives: BTreeMap<String, Option<String>>,
}

#[cfg(not(test))]
fn metadata_path() -> Result<PathBuf, String> {
    Ok(crate::data_dir()?.join("mesh-host.json"))
}

#[cfg(test)]
fn metadata_path() -> Result<PathBuf, String> {
    Ok(std::env::temp_dir().join(format!("kernel-mesh-{}.json", Uuid::new_v4())))
}

impl Metadata {
    // Keep the override separate so a Tailscale rename follows through to clients.
    pub(super) fn name(&self, hostname: &Mutex<Option<String>>, id: &str) -> String {
        if self.name.is_empty() {
            let hostname = hostname.lock().unwrap().clone();
            hostname.unwrap_or_else(|| id.into())
        } else {
            self.name.clone()
        }
    }

    async fn load(path: &std::path::Path) -> Result<Self, String> {
        match tokio::fs::read(path).await {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("Invalid host metadata: {e}"))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("Could not read host metadata: {e}")),
        }
    }

    async fn save(&self, path: &std::path::Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self)?;
        tokio::fs::create_dir_all(path.parent().unwrap()).await?;
        let temp = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
        let mut options = tokio::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temp).await?;
        use tokio::io::AsyncWriteExt;
        let result = async {
            file.write_all(&bytes).await?;
            file.sync_all().await?;
            drop(file);
            tokio::fs::rename(&temp, path).await
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&temp).await;
        }
        result
    }

    async fn update(
        &mut self,
        path: &std::path::Path,
        command: &str,
        args: &Value,
    ) -> Result<(), String> {
        let mut next = self.clone();
        if command == "mesh_info" {
            let name = args["name"]
                .as_str()
                .ok_or("Expected a device name")?
                .trim();
            if name.chars().count() > 64 || name.chars().any(char::is_control) {
                return Err("Device name must be a single line of at most 64 characters".into());
            }
            next.name = name.into();
        } else {
            if let Some(seed) = args["seed"].as_array() {
                for item in seed {
                    let key = item["key"].as_str().ok_or("Missing seed key")?;
                    if !item["value"].is_object() {
                        return Err("Invalid session seed".into());
                    }
                    next.catalog
                        .entry(key.into())
                        .or_insert_with(|| item["value"].clone());
                }
            }
            if let Some(seed) = args["archiveSeed"].as_object() {
                for (key, value) in seed {
                    let id = value.as_str().ok_or("Invalid archive seed")?;
                    next.archives
                        .entry(key.clone())
                        .or_insert_with(|| Some(id.into()));
                }
            }
            if let Some(changes) = args["archiveChanges"].as_object() {
                for (key, value) in changes {
                    let id = serde_json::from_value(value.clone())
                        .map_err(|_| "Invalid archive change")?;
                    next.archives.insert(key.clone(), id);
                }
            }
            if let Some(changes) = args["changes"].as_object() {
                for (key, value) in changes {
                    next.catalog.insert(key.clone(), value.clone());
                }
            }
        }
        if next != *self {
            next.save(path)
                .await
                .map_err(|e| format!("Could not save host metadata: {e}"))?;
            *self = next;
        }
        Ok(())
    }
}

struct Server {
    listener: TcpListener,
    invites: Arc<pair::Invitations>,
    node: Arc<Node>,
    rx: mpsc::Receiver<(String, Body)>,
    sessions: Arc<Sessions>,
    metadata: Metadata,
    /// The same, for the connections of guests.
    published: Arc<Mutex<Metadata>>,
    path: PathBuf,
    hostname: Arc<Mutex<Option<String>>>,
    tailnet: Option<Tailnet>,
}

impl Server {
    async fn bind(
        bind: String,
        key: String,
        seeds: Vec<String>,
        tailnet: Option<Tailnet>,
        hostname: Arc<Mutex<Option<String>>>,
        guests: Arc<Guests>,
        sessions: Arc<Sessions>,
    ) -> Result<Self, String> {
        let ip = address(&bind)?;
        let (tx, rx) = mpsc::channel(128);
        let node = Node::with_guests(bind, key, tx, guests)?;
        for seed in seeds {
            address(&seed)?;
            node.graph.lock().unwrap().seeds.insert(seed);
        }
        let listener = TcpListener::bind((ip, PORT))
            .await
            .map_err(|e| format!("Cannot host on {ip}:{PORT}: {e}"))?;
        let path = metadata_path()?;
        let metadata = Metadata::load(&path).await?;
        Ok(Self {
            listener,
            invites: Default::default(),
            sessions,
            node,
            rx,
            published: Arc::new(Mutex::new(metadata.clone())),
            metadata,
            path,
            hostname,
            tailnet,
        })
    }

    fn sweep(&mut self) {
        let mut routes = self.node.graph.lock().unwrap().routes.clone();
        for guest in self.node.guests.clients() {
            routes.insert(guest.clone(), vec![guest]);
        }
        self.sessions.sweep(&routes);
    }

    async fn metadata(&mut self, command: &str, args: &Value) -> Response {
        if args.get("name").is_some()
            || args.get("seed").is_some()
            || args.get("changes").is_some()
            || args["archiveSeed"].is_object()
            || args["archiveChanges"].is_object()
        {
            self.metadata.update(&self.path, command, args).await?;
            *self.published.lock().unwrap() = self.metadata.clone();
        }
        if command == "mesh_info" {
            let name = self.metadata.name(&self.hostname, &self.node.id);
            Ok(json!({"name": name, "states": self.sessions.status().await?}))
        } else {
            let sessions = Value::Array(
                self.metadata
                    .catalog
                    .values()
                    .filter(|v| !v.is_null())
                    .cloned()
                    .collect(),
            );
            if args["includeArchives"] == true {
                Ok(json!({"sessions": sessions, "archives": self.metadata.archives}))
            } else {
                Ok(sessions)
            }
        }
    }

    async fn dispatch(
        &mut self,
        from: String,
        body: Body,
        store: &Result<Arc<workspaces::Store>, String>,
    ) {
        let Body::Call { id, command, args } = body else {
            return;
        };
        if command.starts_with("workspace_export_") && address(&from).is_ok() {
            let node = self.node.clone();
            let store = store.clone();
            tokio::spawn(async move {
                let result = match store {
                    Ok(store) => store.export(from.clone(), command, args).await,
                    Err(error) => Err(error),
                };
                let _ = node.send(from, Body::Reply { id, result }).await;
            });
            return;
        }
        // Sent by our other hosts as well as by clients.
        if command == "mesh_guests" {
            let result = self.node.guests.exchange(args);
            let node = self.node.clone();
            tokio::spawn(async move {
                let _ = node.send(from, Body::Reply { id, result }).await;
            });
            return;
        }
        // `from` may have been forwarded, so checking hello IDs alone is insufficient.
        if Uuid::parse_str(&from).is_err() {
            return;
        }
        let node = self.node.clone();
        if matches!(command.as_str(), "mesh_catalog" | "mesh_info") {
            let mut result = self.metadata(&command, &args).await;
            let identities = store.clone().ok().filter(|_| command == "mesh_catalog");
            tokio::spawn(async move {
                if let Some(store) = identities {
                    result = tokio::task::spawn_blocking(move || {
                        if let Ok(value) = &mut result {
                            store.identify(value);
                        }
                        result
                    })
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()));
                }
                let _ = node.send(from, Body::Reply { id, result }).await;
            });
            return;
        }
        let sessions = self.sessions.clone();
        let store = store.clone();
        // A prompt can wait for a permission response on this same stream.
        tokio::spawn(async move {
            let result = if command == "mesh_directories" {
                directories(args).await
            } else if command == "session_search" {
                crate::recall::search(args).await
            } else if command.starts_with("workspace_") {
                match store {
                    Ok(store) => store.command(&command, args).await,
                    Err(error) => Err(error),
                }
            } else {
                sessions.dispatch(from.clone(), &command, args).await
            };
            let _ = node.send(from, Body::Reply { id, result }).await;
        });
    }

    async fn run(mut self, stop: impl std::future::Future<Output = ()>) -> Result<(), String> {
        let store = workspaces::Store::attach(self.node.clone()).await;
        self.sessions.attach_host(self.node.clone());
        self.node.start();
        let desk = guests::Desk {
            node: self.node.clone(),
            sessions: self.sessions.clone(),
            store: store.clone(),
            metadata: self.published.clone(),
            hostname: self.hostname.clone(),
        };
        let mut sweep = interval(Duration::from_secs(15));
        tokio::pin!(stop);
        let result = loop {
            tokio::select! {
                _ = &mut stop => break Ok(()),
                accepted = self.listener.accept() => {
                    let (mut socket, source) = match accepted {
                        Ok(pair) => pair,
                        Err(error) => break Err(error.to_string()),
                    };
                    if address(&source.ip().to_string()).is_err() { continue; }
                    let node = self.node.clone();
                    let invites = self.invites.clone();
                    let welcome = pair::Welcome { key: node.key.clone(), tailnet: self.tailnet.clone() };
                    let desk = desk.clone();
                    tokio::spawn(async move {
                        use tokio::io::AsyncReadExt;
                        let caller = tailnet::login(source.ip().to_string());
                        match timeout(CONNECT, socket.read_u8()).await {
                            Ok(Ok(pair::LINK)) => { let _ = node.link_from(socket, None, Some(source.ip().to_string())).await; }
                            Ok(Ok(guests::LINK)) => {
                                let _ = socket.set_nodelay(true);
                                let _ = desk.serve(socket, caller).await;
                            }
                            Ok(Ok(guests::JOIN)) => {
                                let owner = tailnet::login(node.id.clone());
                                let _ = timeout(CONNECT * 2, node.guests.redeem(&mut socket, owner, caller)).await;
                            }
                            Ok(Ok(pair::JOIN)) => { let _ = timeout(CONNECT,invites.redeem(&mut socket, &welcome)).await; }
                            _ => (),
                        }
                    });
                }
                _ = sweep.tick() => { self.sweep(); if let Ok(store) = &store { store.sweep(); } },
                Some((from, body)) = self.rx.recv() => self.dispatch(from, body, &store).await,
            }
        };
        self.node.stop.send_replace(true);
        self.sessions.detach_host(&self.node);
        result
    }
}

// An explicitly managed daemon never reads or changes the desktop's membership.
const SERVICE: &str = "com.inlucent.kernel.daemon";

/// Receive the single-use invitation on stdin, never in argv or a service file.
pub async fn enroll() -> Result<(), String> {
    use std::io::Read;
    let mut code = String::new();
    std::io::stdin()
        .take(257)
        .read_to_string(&mut code)
        .map_err(|e| e.to_string())?;
    if code.len() > 256 {
        return Err("Invitation too long".into());
    }
    pair::parse(&code)?;
    let mut saved = membership::load(SERVICE).await?;
    let local = recovery::interface().await?;
    let (tailnet, _) = known(local.as_deref()).await;
    if local.is_some() && saved.current(tailnet.as_ref(), local.as_deref()).is_some() {
        return Err(
            "Daemon is already enrolled on this tailnet. Stop it and use --daemon --forget before changing meshes."
                .into(),
        );
    }
    let (host, welcome) = pair::join(&code).await?;
    let mut member = Membership::new(welcome.key, true);
    member.peers.insert(host);
    member.tailnet = tailnet.or(welcome.tailnet);
    member.address = local;
    saved.enter(member);
    membership::save(SERVICE, &saved).await
}

async fn known(local: Option<&str>) -> (Option<Tailnet>, Option<String>) {
    let Some(local) = local else {
        return (None, None);
    };
    match tailnet::lookup(local).await {
        tailnet::Lookup::Known(tailnet, hostname) => (Some(tailnet), hostname),
        _ => (None, None),
    }
}

pub async fn serve(
    addresses: Vec<String>,
    key: Option<String>,
    pair: bool,
    forget: bool,
) -> Result<(), String> {
    if forget {
        return membership::save(SERVICE, &Meshes::default()).await;
    }
    for id in &addresses {
        address(id)?;
    }
    let fixed = addresses.first().cloned();
    let managed = key.is_none();
    let mut meshes = if let Some(key) = key {
        if !valid_key(&key) {
            return Err("Set KERNEL_MESH_KEY to 32 random bytes in hex".into());
        }
        Meshes {
            meshes: vec![Membership::new(key, true)],
        }
    } else {
        membership::load(SERVICE).await?
    };
    if meshes.meshes.is_empty() && !pair {
        return Err("Use --pair once or set KERNEL_MESH_KEY".into());
    }
    let seeds: Vec<_> = addresses.into_iter().skip(1).collect();
    let sessions = Sessions::start(|_| {});
    let mut invite = pair;
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    loop {
        let Some(bind) = recovery::interface()
            .await?
            .filter(|ip| fixed.as_ref().is_none_or(|wanted| wanted == ip))
        else {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = tokio::time::sleep(Duration::from_secs(3)) => continue,
            }
        };
        let (tailnet, hostname) = known(Some(&bind)).await;
        // A key from the environment is for whichever tailnet this is.
        let current = if managed {
            meshes.current(tailnet.as_ref(), Some(&bind))
        } else {
            Some(0)
        };
        let mut member = match current {
            Some(i) => meshes.meshes[i].clone(),
            None if invite => Membership::new(pair::random_key(), true),
            // Wait for a tailnet that has a mesh.
            None => {
                tokio::select! {
                    _ = &mut shutdown => break,
                    _ = tokio::time::sleep(Duration::from_secs(10)) => continue,
                }
            }
        };
        member.peers.extend(seeds.iter().cloned());
        member.peers.remove(&bind);
        member.address = Some(bind.clone());
        member.tailnet = tailnet.or(member.tailnet);
        meshes.enter(member.clone());
        if managed {
            membership::save(SERVICE, &meshes).await?;
        }
        let server = Server::bind(
            bind.clone(),
            member.key.clone(),
            member.peers.iter().cloned().collect(),
            member.tailnet.clone(),
            Arc::new(Mutex::new(hostname)),
            Arc::new(Guests::new(member.guests.clone())),
            sessions.clone(),
        )
        .await?;
        eprintln!("Kernel listening on {bind}:{PORT}");
        if invite {
            let code = server.invites.issue(&bind);
            let qr = qrcode::QrCode::new(code.as_bytes()).map_err(|e| e.to_string())?;
            eprintln!(
                "Scan within two minutes to join this mesh:\n{}",
                qr.render::<qrcode::render::unicode::Dense1x2>()
                    .dark_color(qrcode::render::unicode::Dense1x2::Light)
                    .light_color(qrcode::render::unicode::Dense1x2::Dark)
                    .build()
            );
            invite = false;
        }
        let node = server.node.clone();
        let mut exit = false;
        server
            .run(async {
                loop {
                    tokio::select! {
                        _ = &mut shutdown => { exit = true; break; },
                        _ = tokio::time::sleep(Duration::from_secs(5)) => (),
                    }
                    let peers = node.graph.lock().unwrap().seeds.clone();
                    let guests = node.guests.book();
                    if peers != member.peers || guests != member.guests {
                        let mut updated = meshes.clone();
                        updated.meshes[0].peers.clone_from(&peers);
                        updated.meshes[0].guests.clone_from(&guests);
                        if !managed || membership::save(SERVICE, &updated).await.is_ok() {
                            meshes = updated;
                            member.peers = peers;
                            member.guests = guests;
                        }
                    }
                    if recovery::interface().await.ok().flatten().as_ref() != Some(&bind) {
                        break;
                    }
                }
            })
            .await?;
        if exit {
            break;
        }
    }
    sessions.shutdown().await;
    Ok(())
}

// The desktop client uses the same protocol without needing Tailscale to
// route a TCP connection to its own address. Leaving the mesh stops hosting.
pub(super) async fn start_local(
    client: &Arc<Node>,
    bind: String,
    tailnet: Option<Tailnet>,
    hostname: Arc<Mutex<Option<String>>>,
    sessions: Arc<Sessions>,
) -> Result<(), String> {
    let server = Server::bind(
        bind.clone(),
        client.key.clone(),
        vec![],
        tailnet,
        hostname,
        client.guests.clone(),
        sessions,
    )
    .await?;
    let (a, b) = tokio::io::duplex(256 * 1024);
    let (local, remote) = tokio::join!(client.link(a, Some(&bind)), server.node.link(b, None));
    local.and(remote).map_err(|e| e.to_string())?;
    client
        .hosting
        .set((server.node.clone(), server.invites.clone()))
        .map_err(|_| "Already hosting")?;
    let mut stop = client.stop.subscribe();
    tokio::spawn(server.run(async move {
        let _ = stop.changed().await;
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catalog_and_rpc_on_an_embedded_host() {
        let (tx, rx) = mpsc::channel(32);
        let key = "c".repeat(64);
        let address = "100.64.0.1".to_string();
        let node = Node::new(address.clone(), key.clone(), tx).unwrap();
        let sessions = Sessions::start(|_| {});
        let path = metadata_path().unwrap();
        let server = Server {
            node: node.clone(),
            sessions,
            rx,
            invites: Default::default(),
            listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
            metadata: Metadata::default(),
            published: Arc::default(),
            path: path.clone(),
            hostname: Arc::new(Mutex::new(Some("work-mac".into()))),
            tailnet: None,
        };
        let (stop, done) = oneshot::channel();
        let task = tokio::spawn(server.run(async {
            let _ = done.await;
        }));
        let (tx, _rx) = mpsc::channel(8);
        let desktop = Node::new(Uuid::new_v4().to_string(), key.clone(), tx.clone()).unwrap();
        let phone = Node::new(Uuid::new_v4().to_string(), key, tx).unwrap();
        for client in [&desktop, &phone] {
            let (a, b) = tokio::io::duplex(256 * 1024);
            let (x, y) = tokio::join!(client.link(a, Some(&address)), node.link(b, None));
            x.unwrap();
            y.unwrap();
        }
        timeout(Duration::from_secs(3), async {
            let discovery = desktop
                .call(
                    address.clone(),
                    "discover_harnesses".into(),
                    json!({"names":[]}),
                )
                .await
                .unwrap();
            assert_eq!(discovery, json!({}));
            let name = "ø".repeat(64);
            assert!(desktop
                .call(
                    address.clone(),
                    "mesh_info".into(),
                    json!({"name": "ø".repeat(65)})
                )
                .await
                .is_err());
            desktop
                .call(address.clone(), "mesh_info".into(), json!({"name": name}))
                .await
                .unwrap();
            assert_eq!(
                phone
                    .call(address.clone(), "mesh_info".into(), json!({}))
                    .await
                    .unwrap(),
                json!({"name":name,"states":{}})
            );
            let reset = desktop.call(address.clone(), "mesh_info".into(), json!({"name":""})).await.unwrap();
            assert_eq!(reset["name"], "work-mac");
            let info = phone.call(address.clone(), "mesh_info".into(), json!({})).await.unwrap();
            assert_eq!(info["name"], "work-mac");
            let changes = json!({"changes":{"session":{"title":"From desktop"}}, "archiveChanges":{"root":"session"}});
            desktop
                .call(address.clone(), "mesh_catalog".into(), changes)
                .await
                .unwrap();
            let entries = phone
                .call(address.clone(), "mesh_catalog".into(), json!({}))
                .await
                .unwrap();
            assert_eq!(entries[0]["title"], "From desktop");
            let shared = phone.call(address, "mesh_catalog".into(), json!({"includeArchives":true})).await.unwrap();
            assert_eq!(shared["sessions"], entries);
            assert_eq!(shared["archives"]["root"], "session");
        })
        .await
        .unwrap();
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
        let reloaded = Metadata::load(&path).await.unwrap();
        assert!(reloaded.name.is_empty());
        assert_eq!(reloaded.catalog["session"]["title"], "From desktop");
        tokio::fs::remove_file(path).await.unwrap();
    }

    #[tokio::test]
    async fn stale_seed_cannot_overwrite_or_resurrect_sessions() {
        let path = metadata_path().unwrap();
        let mut metadata = Metadata::default();
        let seed = json!({"archiveSeed":{"root":"b"},"seed":[{"key":"a","value":{"title":"Original"}},{"key":"b","value":{"title":"Other"}}]});
        metadata.update(&path, "mesh_catalog", &seed).await.unwrap();
        assert_eq!(metadata.catalog["a"]["title"], "Original");
        assert_eq!(metadata.archives["root"].as_deref(), Some("b"));
        metadata
            .update(
                &path,
                "mesh_catalog",
                &json!({"archiveChanges":{"root":null},"changes":{"a":null,"b":{"title":"Edited"}}}),
            )
            .await
            .unwrap();
        let mut reloaded = Metadata::load(&path).await.unwrap();
        reloaded.update(&path, "mesh_catalog", &seed).await.unwrap();
        assert!(reloaded.catalog["a"].is_null());
        assert_eq!(reloaded.archives["root"], None);
        assert_eq!(reloaded.catalog["b"]["title"], "Edited");
        tokio::fs::remove_file(path).await.unwrap();
    }
}
