//! The mesh transports only workspace identities and index watermarks. Native
//! directories, block exchange and offline reconciliation belong to Syncthing.
mod catalog;
mod engine;

use super::{address, Node, Response};
use catalog::{folders, Folder, Offer};
use engine::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{sync::Mutex, task::JoinSet};
use uuid::Uuid;

type Peers = BTreeMap<String, Offer>;

// Serialize service creation with explicit mesh departure, including across a
// listener replacement. Routine RPCs never take this lock.
static LIFECYCLE: Mutex<()> = Mutex::const_new(());

fn profile(key: &str) -> Result<PathBuf, String> {
    let mesh = format!("{:x}", Sha256::digest(key.as_bytes()));
    Ok(crate::data_dir()?.join("workspaces").join(mesh))
}

pub(super) async fn leave(key: &str) -> Result<(), String> {
    let _guard = LIFECYCLE.lock().await;
    Engine::stop_existing(&profile(key)?).await
}

#[derive(Default)]
struct State {
    engine: Option<Engine>,
    peers: Peers,
    error: Option<String>,
}

pub(super) struct Store {
    node: Arc<Node>,
    home: PathBuf,
    root: PathBuf,
    state: Mutex<State>,
    // Serving another host must not wait on our own outgoing requests.
    offer: RwLock<Offer>,
}

impl Store {
    pub(super) fn attach(node: Arc<Node>) -> Result<Arc<Self>, String> {
        let store = Arc::new(Self {
            home: profile(&node.key)?,
            root: std::env::home_dir()
                .ok_or("Missing home directory")?
                .join("Kernel Workspaces"),
            state: Mutex::default(),
            offer: RwLock::default(),
            node,
        });
        #[cfg(not(test))]
        tokio::spawn(store.clone().run());
        Ok(store)
    }

    pub(super) fn advertise(&self) -> Response {
        serde_json::to_value(&*self.offer.read().unwrap()).map_err(|e| e.to_string())
    }

    async fn discover(&self) -> Peers {
        let mut requests = JoinSet::new();
        for ip in self
            .node
            .graph
            .lock()
            .unwrap()
            .routes
            .keys()
            .filter(|id| address(id).is_ok())
        {
            let (node, ip) = (self.node.clone(), ip.clone());
            requests.spawn(async move {
                let reply = node
                    .call(ip.clone(), "workspace_catalog".into(), Value::Null)
                    .await
                    .ok()?;
                Some((ip, serde_json::from_value::<Offer>(reply).ok()?))
            });
        }
        let mut peers = Peers::new();
        while let Some(result) = requests.join_next().await {
            if let Ok(Some((ip, offer))) = result {
                if !offer.device.is_empty() {
                    peers.insert(ip, offer);
                }
            }
        }
        peers
    }

    async fn run(self: Arc<Self>) {
        let mut stop = self.node.stop.subscribe();
        while !*stop.borrow() {
            let peers =
                tokio::select! { _ = stop.changed()=>break, peers = self.discover()=>peers };
            {
                let mut state = self.state.lock().await;
                state.peers = peers;
                state.error = self
                    .update(&mut state, "reconcile", Value::Null)
                    .await
                    .err();
                if state.error.is_some() {
                    *self.offer.write().unwrap() = Offer::default();
                }
            }
            tokio::select! { _ = stop.changed()=>break, _ = tokio::time::sleep(Duration::from_secs(5))=>{} }
        }
    }

    pub(super) async fn command(&self, command: &str, args: Value) -> Response {
        let mut state = self.state.lock().await;
        let result = self.update(&mut state, command, args).await;
        if command == "workspace_list" {
            return Ok(match result {
                Ok(rows) => json!({"workspaces":rows,"error":state.error}),
                Err(error) => json!({"workspaces":[],"error":error}),
            });
        }
        result
    }

    async fn update(&self, state: &mut State, command: &str, args: Value) -> Response {
        if *self.node.stop.borrow() {
            return Err("Host stopped".into());
        }
        if state.engine.is_none() {
            if command != "workspace_add"
                && !self.home.exists()
                && state.peers.values().all(|p| p.folders.is_empty())
            {
                return match command {
                    "workspace_list" | "reconcile" => Ok(json!([])),
                    _ => Err("Workspace not found.".into()),
                };
            }
            let _guard = LIFECYCLE.lock().await;
            if *self.node.stop.borrow() {
                return Err("Host stopped".into());
            }
            state.engine = Some(Engine::start(&self.home, &self.node.id).await?);
        }
        let api = state.engine.as_ref().unwrap();
        let mut config = match api.get("/rest/config").await {
            Ok(config) => config,
            Err(e) => {
                state.engine = None;
                return Err(e);
            }
        };
        folders(&config)?;
        match command {
            "workspace_add" => {
                let path = Path::new(args["path"].as_str().ok_or("Missing workspace directory")?);
                let path =
                    catalog::validate_source(path, &crate::data_dir()?, &self.root, &config)?;
                let name = args["name"].as_str().ok_or("Missing workspace name")?;
                let id = Uuid::new_v4();
                catalog::register(&mut config, id, name, &path)?;
                self.mark_ready(id)?;
                api.put("/rest/config", &config).await?;
                Ok(json!(id))
            }
            "workspace_limits" => {
                catalog::set_limits(&mut config, &args)?;
                api.put("/rest/config", &config).await?;
                Ok(Value::Null)
            }
            "workspace_pause" | "workspace_scan" => {
                let id = args["id"]
                    .as_str()
                    .ok_or("Missing workspace ID")?
                    .parse::<Uuid>()
                    .map_err(|e| e.to_string())?
                    .to_string();
                let folder = config["folders"]
                    .as_array_mut()
                    .ok_or("Missing workspace list")?
                    .iter_mut()
                    .find(|f| f["id"] == id)
                    .ok_or("Unknown workspace")?;
                if command == "workspace_pause" {
                    folder["paused"] =
                        json!(args["paused"].as_bool().ok_or("Expected a pause setting")?);
                    api.put(&format!("/rest/config/folders/{id}"), folder)
                        .await?;
                } else {
                    api.post(&format!("/rest/db/scan?folder={id}")).await?;
                }
                Ok(Value::Null)
            }
            "workspace_list" | "reconcile" => {
                if command == "reconcile" {
                    self.reconcile(api, &mut config, &state.peers).await?;
                }
                self.status(api, &config, &state.peers).await
            }
            _ => Err("Unknown workspace action".into()),
        }
    }

    async fn reconcile(
        &self,
        api: &Engine,
        config: &mut Value,
        peers: &Peers,
    ) -> Result<(), String> {
        let mut changed = false;
        for (ip, peer) in peers {
            changed |= catalog::add_device(config, ip, &peer.device)?;
            for folder in &peer.folders {
                if folders(config)?
                    .iter()
                    .any(|f| f["id"] == folder.id.to_string())
                {
                    continue;
                }
                catalog::label(&folder.name)?;
                let path = catalog::destination(&self.root, folder)?;
                catalog::register(config, folder.id, &folder.name, &path)?;
                // Keep the initial watermark even if the supplying host goes
                // offline between the last file transfer and our next poll.
                let watermark = json!([peer.device, folder.sequence]);
                std::fs::write(
                    self.home.join(format!("{}.seed", folder.id)),
                    watermark.to_string(),
                )
                .map_err(|e| e.to_string())?;
                changed = true;
            }
        }
        if changed {
            api.put("/rest/config", config).await?;
        }
        Ok(())
    }

    fn seed_received(&self, id: Uuid, db: &Value) -> bool {
        let Ok(bytes) = std::fs::read(self.home.join(format!("{id}.seed"))) else {
            return false;
        };
        let Ok((device, sequence)) = serde_json::from_slice::<(String, u64)>(&bytes) else {
            return false;
        };
        db["remoteSequence"][&device].as_u64().unwrap_or_default() >= sequence
    }

    fn mark_ready(&self, id: Uuid) -> Result<(), String> {
        std::fs::write(self.home.join(format!("{id}.ready")), []).map_err(|e| e.to_string())
    }

    async fn status(&self, api: &Engine, config: &Value, peers: &Peers) -> Response {
        let system = api.get("/rest/system/status").await?;
        let mut offer = Offer {
            device: system["myID"]
                .as_str()
                .ok_or("Missing workspace device identity")?
                .to_owned(),
            folders: vec![],
        };
        let mut rows = Vec::new();
        for folder in folders(config)? {
            let id = folder["id"]
                .as_str()
                .ok_or("Missing folder ID")?
                .parse::<Uuid>()
                .map_err(|e| e.to_string())?;
            let name = folder["label"].as_str().unwrap_or_default();
            let paused = folder["paused"] == true;
            let db = if paused {
                Value::Null
            } else {
                api.get(&format!("/rest/db/status?folder={id}")).await?
            };
            let hydrated = self.home.join(format!("{id}.ready")).exists();
            let seeded = hydrated || self.seed_received(id, &db);
            let state = progress(&db, id, peers, paused, seeded);
            let ready = state == "Ready";
            if ready {
                if !hydrated {
                    self.mark_ready(id)?;
                }
                offer.folders.push(Folder {
                    id,
                    name: name.into(),
                    sequence: db["sequence"].as_u64().unwrap_or(0),
                });
            }
            let online = peers
                .values()
                .filter(|peer| peer.folders.iter().any(|f| f.id == id))
                .count();
            rows.push(json!({
                "id": id, "name": name, "path": folder["path"],
                "ready": ready, "state": state, "paused": paused,
                "files": db["globalFiles"].as_u64().unwrap_or_default(),
                "bytes": db["globalBytes"].as_u64().unwrap_or_default(),
                "neededBytes": db["needBytes"].as_u64().unwrap_or_default(),
                "replicas": folder["devices"].as_array().map_or(1,Vec::len),
                "otherReady": online,
                "limits": {
                    "reserve":folder["minDiskFree"]["value"],
                    "days":folder["versioning"]["params"]["cleanoutDays"].as_str().and_then(|s|s.parse::<u64>().ok()).unwrap_or(0),
                    "upload":config["options"]["maxSendKbps"],
                    "download":config["options"]["maxRecvKbps"],
                }
            }));
        }
        *self.offer.write().unwrap() = offer;
        Ok(Value::Array(rows))
    }
}

// A brand-new, empty destination can report idle before it has seen even one
// remote index. Require evidence of a complete index before the first launch.
// After that, an up-to-date replica must remain usable without its creator.
fn progress(db: &Value, id: Uuid, peers: &Peers, paused: bool, hydrated: bool) -> String {
    if paused {
        return "Paused".into();
    }
    if let Some(error) = db["error"].as_str().filter(|s| !s.is_empty()) {
        return error.to_owned();
    }
    if db["errors"].as_u64().unwrap_or(0) > 0 {
        return "Some files could not sync".into();
    }
    if db["state"] != "idle" || db["needTotalItems"] != 0 {
        return "Syncing".into();
    }
    let mut indexed = hydrated;
    for peer in peers.values() {
        if let Some(folder) = peer.folders.iter().find(|f| f.id == id) {
            if db["remoteSequence"][&peer.device]
                .as_u64()
                .unwrap_or_default()
                < folder.sequence
            {
                return "Waiting for peer index".into();
            }
            indexed = true;
        }
    }
    if !indexed {
        return "Waiting for first sync".into();
    }
    "Ready".into()
}

#[cfg(test)]
mod tests;
