use super::*;
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, fs};

// Only catalog metadata may be retried. A lost response for a prompt, permission,
// pairing request or SSH action doesn't tell us whether the operation ran.
#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
struct Changes {
    sessions: HashMap<String, Value>,
    archives: HashMap<String, Value>,
}

fn scope(network: &str, host: &str) -> String {
    // The embedded host shares the unscoped desktop catalog across memberships.
    if host.is_empty() {
        String::new()
    } else {
        json!([network, host]).to_string()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    pending: HashMap<String, Changes>,
    names: HashMap<String, String>,
    /// Machines of other people. Their sessions are never ours to edit.
    #[serde(default)]
    shared: HashSet<String>,
}

impl Cache {
    fn load() -> Result<Self, String> {
        match fs::read(storage_root()?.join("gpui-mesh.json")) {
            Ok(data) => serde_json::from_slice(&data).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn save(&self) -> Result<(), String> {
        let root = storage_root()?;
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let tmp = root.join(format!(".mesh-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)
            .and_then(|_| fs::write(&tmp, bytes))
            .and_then(|_| fs::rename(&tmp, root.join("gpui-mesh.json")))
            .map_err(|e| {
                let _ = fs::remove_file(tmp);
                e.to_string()
            })
    }
    fn acknowledge(&mut self, key: &str, snapshot: &Option<Changes>, legacy: bool) -> bool {
        if self.pending.get(key) != snapshot.as_ref() {
            return false;
        }
        if let Some(pending) = self.pending.get_mut(key) {
            pending.sessions.clear();
            if !legacy || pending.archives.is_empty() {
                self.pending.remove(key);
            }
        }
        true
    }
}

#[derive(Default)]
pub(super) struct MeshSync {
    cache: RefCell<Option<Cache>>,
    storage_error: RefCell<Option<String>>,
    reported_error: Option<String>,
    last_status: Option<Instant>,
    status_again: bool,
    interrupted: bool,
    tried_viewer: bool,
    filter: Option<String>,
    seeded: HashSet<String>,
    archived: RefCell<HashMap<String, HashSet<String>>>,
    catalog: RefCell<HashMap<String, Uuid>>,
    info: HashMap<String, Uuid>,
    /// Which requests each machine approves by itself, for sessions that are not open.
    rules: HashMap<String, Value>,
    recovery: HashMap<String, RemoteRecovery>,
}

// One pass per new route, not a subscription to every future turn on the peer.
// Info and catalog arrive independently. Start with saved references and check
// for newly learned sessions when the fresh catalog arrives.
#[derive(Default)]
struct RemoteRecovery {
    catalog_ready: bool,
    attempted: HashSet<String>,
}

impl RemoteRecovery {
    fn candidate(&self, entry: &Entry, peer: &str, network: &str, states: &Value) -> bool {
        entry.host == peer
            && entry.network == network
            && !entry.archived
            && !entry.workspace_draft
            && !self.attempted.contains(&entry.key)
            && entry.session_id.as_deref().is_some_and(|id| {
                matches!(
                    states[id].as_str(),
                    Some("working" | "attention" | "waiting")
                )
            })
    }
}

impl MeshSync {
    fn cache(&self) -> std::cell::RefMut<'_, Cache> {
        std::cell::RefMut::map(self.cache.borrow_mut(), |c| {
            c.get_or_insert_with(|| {
                Cache::load().unwrap_or_else(|e| {
                    self.storage_error.replace(Some(e));
                    Cache::default()
                })
            })
        })
    }
    fn persist(&self) {
        if self.storage_error.borrow().is_some() {
            return;
        }
        if let Err(e) = self.cache().save() {
            self.storage_error.replace(Some(e));
        }
    }
}

// A second desktop may own the listener. The authenticated route back to
// this device is still local, even when this process did not bind the port.
pub(super) fn local_host(status: &Value) -> Option<&str> {
    status["hosting"].as_str().or_else(|| {
        let local = status["local"].as_str()?;
        (status["mobile"] != true && status["hosts"].get(local).is_some()).then_some(local)
    })
}

fn reachable(status: &Value, id: &str) -> bool {
    status["hosts"].get(id).is_some() && local_host(status) != Some(id)
}

fn route_reset(previous: &Value, next: &Value, elapsed: Duration) -> bool {
    previous["local"] != next["local"] || elapsed > Duration::from_secs(30)
}

// Seeds are applied before a keeper returns its snapshot. Missing keys after a
// successful seed therefore represent deletions. Never prune on malformed data.
fn remote_keys(data: &Value) -> Option<HashSet<String>> {
    data["sessions"]
        .as_array()?
        .iter()
        .map(|row| {
            let id = row["sessionId"].as_str().filter(|id| !id.is_empty())?;
            Some(json!([row["cwd"].as_str()?, row["executable"].as_str()?, id]).to_string())
        })
        .collect()
}

fn reference(e: &Entry) -> Option<(String, Value, String)> {
    let id = e.session_id.as_ref()?;
    let mut reference = e.harness.clone();
    let key = json!([reference["cwd"], reference["executable"], id]).to_string();
    let archive = e.archive_root();
    reference["sessionId"] = json!(id);
    reference["title"] = json!(e.title);
    reference["savedAt"] = json!(e.saved_at);
    if let Some(branch) = &e.branch {
        reference["branch"] = branch.clone();
    }
    if let Some(features) = &e.features {
        reference["features"] = features.clone();
    }
    if e.workspace_draft {
        reference["draft"] = json!(true);
    }
    Some((key, reference, archive))
}
impl Kernel {
    pub(super) fn machine_visible(&self, host: &str) -> bool {
        self.mesh_sync.filter.as_deref().is_none_or(|id| id == host)
    }
    #[cfg(test)]
    pub(super) fn show_machine(&mut self, id: Option<&str>) {
        self.mesh_sync.filter = id.map(str::to_owned);
    }
    /// Whether the machine belongs to someone who shares it with us.
    pub(super) fn foreign(&self, host: &str) -> bool {
        !host.is_empty() && self.mesh["shared"].get(host).is_some()
    }
    /// Who shares the machine of this session, if it isn't ours.
    pub(super) fn owner(&self, host: &str) -> Option<&str> {
        self.mesh["shared"].get(host)?["owner"].as_str()
    }
    /// Whether the session belongs to someone who only lets us read it.
    pub(super) fn read_only(&self, entry: &Entry) -> bool {
        self.foreign(&entry.host) && self.mesh["shared"][&entry.host]["access"] != "write"
    }
    /// The machine whose settings apply, and where new work starts.
    pub(super) fn own_machine(&self) -> &str {
        if self.foreign(&self.host) {
            ""
        } else {
            &self.host
        }
    }
    /// Forget the sessions of machines that are no longer shared with us.
    fn sync_shared(&mut self, status: &Value, cx: &App) {
        let Some(network) = status["network"].as_str() else {
            return;
        };
        let shared = status["shared"].as_object();
        let now: HashSet<_> = shared
            .into_iter()
            .flat_map(|hosts| hosts.keys())
            .map(|host| scope(network, host))
            .collect();
        let gone: HashSet<_> = {
            let cache = self.mesh_sync.cache();
            let here = |key: &&String| {
                serde_json::from_str::<(String, String)>(key).is_ok_and(|(n, _)| n == network)
            };
            let old = cache.shared.iter().filter(here);
            old.filter(|key| !now.contains(*key)).cloned().collect()
        };
        if gone.is_empty() && now.is_subset(&self.mesh_sync.cache().shared) {
            return;
        }
        let lost: Vec<_> = (self.catalog.sessions.iter())
            .filter(|e| gone.contains(&scope(&e.network, &e.host)))
            .map(|e| e.key.clone())
            .collect();
        for key in &lost {
            self.drop_session(key, cx);
        }
        self.catalog.sessions.retain(|e| !lost.contains(&e.key));
        {
            let mut cache = self.mesh_sync.cache();
            cache.shared.retain(|key| !gone.contains(key));
            cache.names.retain(|key, _| !gone.contains(key));
            cache.pending.retain(|key, _| !now.contains(key));
            cache.shared.extend(now);
        }
        self.dirty = true;
        self.mesh_sync.persist();
    }
    /// The machines of this mesh that are within reach.
    pub(super) fn online(&self) -> Vec<String> {
        let mut hosts: Vec<String> = self.mesh["hosts"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
            .filter(|k| local_host(&self.mesh) != Some(k.as_str()) && !self.foreign(k))
            .cloned()
            .collect();
        if cfg!(desktop) {
            hosts.insert(0, String::new());
        }
        hosts
    }
    pub(super) fn machine_event(
        &mut self,
        evt: &MachineEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match evt {
            MachineEvent::Call {
                host,
                command,
                args,
            } => {
                if command == "mesh_status" {
                    self.refresh_after_operation();
                    return;
                }
                let name = command.clone();
                self.call(host, command, args.clone(), move |app, r, _, cx| {
                    app.machines.update(cx, |m, cx| m.result(&name, r, cx));
                    if name == "mesh_respond" {
                        app.refresh_after_operation();
                    }
                });
            }
            MachineEvent::All => {
                self.mesh_sync.filter = None;
                self.show(Panel::None, w, cx);
            }
            MachineEvent::Select(host) => {
                self.mesh_sync.filter = Some(host.clone());
                if self.current().is_some_and(|e| e.host != *host) {
                    self.catalog.active = None;
                    self.dirty = true;
                }
                self.host = host.clone();
                self.show(Panel::None, w, cx);
                if self.current().is_none() {
                    self.sidebar = true;
                }
            }
            MachineEvent::Close => self.show(Panel::None, w, cx),
            MachineEvent::Inform(text) => {
                self.inform(None, text.clone());
                cx.notify();
            }
        }
    }
    pub(super) fn workspace_event(
        &mut self,
        evt: &WorkspaceEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match evt {
            WorkspaceEvent::Prepared(id, result) => {
                self.prepared(*id, result.clone(), cx);
                self.sync(w, cx);
            }
            WorkspaceEvent::Open {
                host,
                harness,
                session_id,
                title,
                profile,
            } => {
                if session_id.is_none() {
                    let used = &mut self.catalog.settings.last_profiles;
                    match profile {
                        Some(name) => used.insert(host.clone(), name.clone()),
                        None => used.remove(host),
                    };
                }
                self.open_session(
                    host.clone(),
                    harness.clone(),
                    session_id.clone(),
                    title.clone(),
                    w,
                    cx,
                );
            }
            WorkspaceEvent::Call {
                token,
                host,
                command,
                args,
            } => {
                let token = *token;
                let epoch = self.network_epoch;
                if !host.is_empty() && self.mesh["hosting"] != *host && !reachable(&self.mesh, host)
                {
                    self.workspace.update(cx, |p, cx| {
                        p.result(token, Err("That machine is offline.".into()), w, cx)
                    });
                    return;
                }
                self.call(host, command, args.clone(), move |app, r, w, cx| {
                    if epoch == app.network_epoch {
                        app.workspace.update(cx, |p, cx| p.result(token, r, w, cx))
                    }
                });
            }
            WorkspaceEvent::Error(e) => {
                self.fail(None, "", e);
                cx.notify();
            }
            WorkspaceEvent::Close => self.show(Panel::None, w, cx),
        }
    }
    // A response requested before a join, invite or leave cannot describe that
    // operation. Coalesce user refreshes without starving a slow periodic poll.
    fn refresh_after_operation(&mut self) {
        if self.syncing.contains("") {
            self.mesh_sync.status_again = true;
        } else {
            self.refresh_mesh();
        }
    }

    pub(super) fn refresh_mesh(&mut self) {
        if !self.syncing.insert(String::new()) {
            return;
        }
        self.call("", "mesh_status", json!({}), |app, r, w, cx| {
            app.syncing.remove("");
            if std::mem::take(&mut app.mesh_sync.status_again) {
                if r.as_ref().is_ok_and(|s| s["reconnecting"] == true) {
                    // mesh_status consumes transient route withdrawals once.
                    app.mesh_sync.interrupted = true;
                }
                app.refresh_mesh();
                return;
            }
            app.machines
                .update(cx, |m, cx| m.result("mesh_status", r.clone(), cx));
            if let Ok(status) = r {
                app.apply_status(status, w, cx);
            }
        });
    }

    pub(super) fn apply_status(&mut self, status: Value, w: &mut Window, cx: &mut Context<Self>) {
        let first = self.mesh.is_null();
        let reset = first
            || self.mesh["network"] != status["network"]
            || self.mesh["joined"] != status["joined"];
        let elapsed = self
            .mesh_sync
            .last_status
            .replace(Instant::now())
            .map_or(Duration::ZERO, |t| t.elapsed());
        let interrupted = std::mem::take(&mut self.mesh_sync.interrupted);
        let stale = reset || interrupted || route_reset(&self.mesh, &status, elapsed);
        let network = status["network"].as_str().unwrap_or_default();
        self.sync_shared(&status, cx);
        if reset {
            self.cancel_preparation(cx);
            self.network_epoch += 1;
            self.dirty = true;
            self.hosts.clear();
            self.mesh_sync.seeded.clear();
            self.mesh_sync.filter = None;
            self.catalog.set_network(network);
            let archived = self.mesh_sync.archived.get_mut();
            archived.clear();
            for e in self.catalog.visible().into_iter().filter(|e| e.archived) {
                archived
                    .entry(scope(&e.network, &e.host))
                    .or_default()
                    .insert(e.archive_root());
            }
            if self.panel == Panel::Workspace {
                self.show(Panel::None, w, cx);
            }
            // A successful join can select its target before status arrives.
            if !first && self.mesh["joined"] == true {
                self.host.clear();
            }
            if let Some(entry) = self.current() {
                self.host = entry.host.clone();
            }
        }
        if let Some(current) = self
            .current()
            .filter(|e| Some(e.host.as_str()) == local_host(&status))
        {
            // Old versions persisted the same session twice. Never resume via
            // the loopback route: the local keeper owns the existing process.
            self.catalog.active = self
                .catalog
                .sessions
                .iter()
                .find(|e| {
                    e.host.is_empty()
                        && e.session_id.is_some()
                        && e.session_id == current.session_id
                        && e.harness["executable"] == current.harness["executable"]
                        && e.harness["cwd"] == current.harness["cwd"]
                        && e.running
                })
                .map(|e| e.key.clone());
            self.host.clear();
            self.dirty = true;
        }
        let invalid = |id: &str| {
            stale
                || status["hosts"].get(id).is_none()
                || self.mesh["hosts"][id] != status["hosts"][id]
                || self.mesh["shared"][id]["access"] != status["shared"][id]["access"]
                || (self.mesh["hosting"] == id) != (status["hosting"] == id)
        };
        let restored = self
            .current()
            .is_some_and(|e| !e.host.is_empty() && invalid(&e.host) && reachable(&status, &e.host));
        self.mesh_sync.info.retain(|id, _| !invalid(id));
        self.mesh_sync.recovery.retain(|id, _| !invalid(id));
        self.mesh_sync
            .catalog
            .get_mut()
            .retain(|id, _| !invalid(id));
        self.hosts.retain(|id, _| !invalid(id));
        let mut lost = Vec::new();
        for (key, s) in &mut self.sessions {
            if s.route.is_empty() || !invalid(&s.route) {
                continue;
            }
            self.aliases.remove(&s.alias);
            s.alias.clear();
            s.connecting = false;
            s.stopping = None;
            s.attaching.clear();
            lost.push(key.clone());
            if self.catalog.active.as_ref() == Some(key)
                && self.catalog.get(key).is_some_and(|e| e.host.is_empty())
            {
                self.mesh_sync.tried_viewer = false;
            }
        }
        let ids: Vec<_> = status["hosts"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
            .cloned()
            .collect();
        for id in &ids {
            // The transcripts of others are only read when asked for.
            if invalid(id) && reachable(&status, id) && status["shared"].get(id).is_none() {
                self.mesh_sync
                    .recovery
                    .insert(id.clone(), RemoteRecovery::default());
            }
        }
        for key in lost {
            // Replaying a remote transcript must not submit an old queue.
            self.hold_undelivered(&key);
            self.hold_queue(&key);
            self.lose_stop(&key);
        }
        if cfg!(mobile) && self.host.is_empty() {
            self.host = ids
                .iter()
                .find(|id| status["shared"].get(id.as_str()).is_none())
                .cloned()
                .or_else(|| status["known"][0].as_str().map(String::from))
                .unwrap_or_default();
            self.sidebar = !self.host.is_empty();
        }
        let known = status["known"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        for id in ids.iter().map(String::as_str).chain(known) {
            if !self.hosts.contains_key(id)
                && let Some(name) = self.mesh_sync.cache().names.get(&scope(network, id))
            {
                self.hosts.insert(id.into(), json!({"name":name}));
                self.machines
                    .update(cx, |m, _| m.cache_name(id.into(), &self.hosts[id]));
            }
        }
        self.mesh = status;
        if self.panel == Panel::Machines {
            let mut projects = machines::Projects::new();
            for e in self.catalog.visible() {
                let (id, name) = (&e.harness["workspaceId"], &e.harness["workspaceName"]);
                if e.archived || self.foreign(&e.host) {
                    continue;
                }
                // The host only knows projects by their ID.
                if let Some(id) = id
                    .as_str()
                    .filter(|id| demo::active() || Uuid::parse_str(id).is_ok())
                {
                    let name = name
                        .as_str()
                        .map_or_else(|| view::workspace(e), str::to_owned);
                    let project = projects
                        .entry(id.to_owned())
                        .or_insert_with(|| (name, Default::default()));
                    project.1.insert(e.host.clone());
                }
            }
            self.machines.update(cx, |m, _| m.projects = projects);
        }
        for id in ids {
            self.sync_info(&id);
            self.sync_catalog(&id);
        }
        // Report once. Every status poll sees the same stored error.
        let storage_error = self.mesh_sync.storage_error.borrow().clone();
        if storage_error != self.mesh_sync.reported_error {
            if let Some(error) = &storage_error {
                self.fail(
                    None,
                    "Changes to sessions on other machines won’t be kept after you close Kernel.",
                    error,
                );
            }
            self.mesh_sync.reported_error = storage_error;
        }
        if let Some(entry) = self
            .current()
            .filter(|e| !e.host.is_empty() && reachable(&self.mesh, &e.host))
        {
            let key = entry.key.clone();
            // Even harnesses without persisted resume may still be running.
            let known = entry.session_id.is_some();
            let peer = entry.host.clone();
            self.mount(&key, w, cx);
            let session = &self.sessions[&key];
            if restored && known && !session.connected() && !session.connecting {
                if let Some(pass) = self.mesh_sync.recovery.get_mut(&peer) {
                    pass.attempted.insert(key.clone());
                }
                self.notices.machine_restored();
                self.connect(&key, json!("resume"), true);
            }
        }
    }

    // A replay can be several megabytes. Request at most one at a time per
    // peer; route invalidation drops both its recovery pass and old aliases.
    pub(super) fn recover_remote(&mut self, peer: &str) {
        let Some(pass) = self.mesh_sync.recovery.get_mut(peer) else {
            return;
        };
        let Some(states) = self.hosts.get(peer).and_then(|host| host.get("states")) else {
            return;
        };
        if self
            .sessions
            .values()
            .any(|s| s.route == peer && s.connecting)
        {
            return;
        }
        let network = self.mesh["network"].as_str().unwrap_or_default();
        let next = self.catalog.sessions.iter().find(|entry| {
            pass.candidate(entry, peer, network, states)
                && !self.deleting.contains(&entry.key)
                && !self
                    .sessions
                    .get(&entry.key)
                    .is_some_and(Session::connected)
        });
        if let Some(entry) = next {
            let key = entry.key.clone();
            pass.attempted.insert(key.clone());
            self.connect(&key, json!("resume"), true);
        } else if pass.catalog_ready {
            self.mesh_sync.recovery.remove(peer);
        }
    }

    fn sync_info(&mut self, id: &str) {
        if self.mesh_sync.info.contains_key(id) {
            return;
        }
        let token = Uuid::new_v4();
        self.mesh_sync.info.insert(id.into(), token);
        let peer = id.to_owned();
        self.call(id, "mesh_info", json!({}), move |app, r, w, cx| {
            if app.mesh_sync.info.get(&peer) != Some(&token) {
                return;
            }
            app.mesh_sync.info.remove(&peer);
            if let Ok(info) = r {
                app.machines
                    .update(cx, |m, _| m.cache_name(peer.clone(), &info));
                if let (Some(network), Some(name)) =
                    (app.mesh["network"].as_str(), info["name"].as_str())
                {
                    let key = scope(network, &peer);
                    if app.mesh_sync.cache().names.get(&key).map(String::as_str) != Some(name) {
                        app.mesh_sync.cache().names.insert(key, name.into());
                        app.mesh_sync.persist();
                    }
                }
                let local_viewer = cfg!(desktop)
                    && app.mesh["hosting"].is_null()
                    && local_host(&app.mesh) == Some(peer.as_str());
                app.hosts.insert(peer.clone(), info);
                app.recover_remote(&peer);
                if !app.foreign(&peer) {
                    app.sync_rules(&peer);
                }
                if local_viewer && !app.mesh_sync.tried_viewer {
                    app.mesh_sync.tried_viewer = true;
                    app.recover_viewer(w, cx);
                }
            }
        });
    }

    fn sync_rules(&mut self, id: &str) {
        let active = |state: &Value| matches!(state.as_str(), Some("working" | "attention"));
        let states = self.hosts.get(id).and_then(|h| h["states"].as_object());
        if !states.is_some_and(|states| states.values().any(active)) {
            self.mesh_sync.rules.remove(id);
            return;
        }
        let peer = id.to_owned();
        self.call(id, "acp_approvals", json!({}), move |app, result, _, cx| {
            // Unknown is better than out of date.
            let rules = result.unwrap_or_default();
            if app.mesh_sync.rules.insert(peer, rules.clone()) != Some(rules) {
                cx.notify();
            }
        });
    }
    pub(super) fn machine_rules(&self, host: &str) -> Option<&Value> {
        let host = if host.is_empty() {
            local_host(&self.mesh)?
        } else {
            host
        };
        self.mesh_sync.rules.get(host)
    }

    fn sync_catalog(&self, id: &str) {
        if self.mesh_sync.catalog.borrow().contains_key(id) {
            return;
        }
        let host = if local_host(&self.mesh) == Some(id) {
            String::new()
        } else {
            id.into()
        };
        let key = scope(self.mesh["network"].as_str().unwrap_or_default(), &host);
        let foreign = self.foreign(id);
        let snapshot = self.mesh_sync.cache().pending.get(&key).cloned();
        let mut args = json!({"includeArchives":true});
        if let Some(changes) = &snapshot {
            if !changes.sessions.is_empty() {
                args["changes"] = json!(changes.sessions);
            }
            if !changes.archives.is_empty() {
                args["archiveChanges"] = json!(changes.archives);
            }
        }
        if !foreign && !self.mesh_sync.seeded.contains(id) {
            let mut seed = vec![];
            let mut archive = json!({});
            for entry in self
                .catalog
                .visible()
                .into_iter()
                .filter(|e| e.host == host)
            {
                if let Some((key, value, root)) = reference(entry) {
                    if entry.archived {
                        archive[root] = json!(entry.session_id);
                    }
                    seed.push(json!({"key":key,"value":value}));
                }
            }
            args["seed"] = json!(seed);
            args["archiveSeed"] = archive;
        }
        let token = Uuid::new_v4();
        self.mesh_sync.catalog.borrow_mut().insert(id.into(), token);
        let peer = id.to_owned();
        self.call(id, "mesh_catalog", args, move |app, r, _, _| {
            let inflight = app.mesh_sync.catalog.get_mut();
            if inflight.get(&peer) != Some(&token) {
                return;
            }
            inflight.remove(&peer);
            let Ok(data) = r else {
                return;
            };
            if !data.is_array() && !data["sessions"].is_array() {
                return;
            }
            let legacy = !data["archives"].is_object();
            if !app.mesh_sync.cache().acknowledge(&key, &snapshot, legacy) {
                // A local edit overtook this poll. Send the newest delta before merging.
                app.sync_catalog(&peer);
                return;
            }
            if snapshot
                .as_ref()
                .is_some_and(|s| !legacy || !s.sessions.is_empty())
            {
                app.mesh_sync.persist();
            }
            app.mesh_sync.seeded.insert(peer.clone());
            if let Some(markers) = data["archives"].as_object()
                && let Some(keys) = remote_keys(&data)
            {
                let roots = markers
                    .iter()
                    .filter(|(_, v)| v.is_string())
                    .map(|(k, _)| k.clone())
                    .collect();
                app.mesh_sync.archived.get_mut().insert(key.clone(), roots);
                let active = app.catalog.active.as_ref();
                app.catalog.sessions.retain(|entry| {
                    entry.host != host
                        || scope(&entry.network, &entry.host) != key
                        || entry.running
                        || !entry.draft.is_empty()
                        || entry.draft_files > 0
                        || app.unsent.keeps(&entry.key)
                        || active == Some(&entry.key)
                        || app.sessions.contains_key(&entry.key)
                        || entry.session_id.as_ref().is_none_or(|id| {
                            keys.contains(
                                &json!([entry.harness["cwd"], entry.harness["executable"], id])
                                    .to_string(),
                            )
                        })
                });
            }
            app.catalog.merge_remote(&host, &data);
            if let Some(pass) = app.mesh_sync.recovery.get_mut(&peer) {
                pass.catalog_ready = true;
                app.recover_remote(&peer);
            }
            app.dirty = true;
        });
    }
    pub(super) fn publish(&self, key: &str) {
        if let Some(e) = self.catalog.get(key) {
            self.publish_entry(e, false);
        }
    }
    pub(super) fn publish_entry(&self, e: &Entry, remove: bool) {
        if self.service.is_none()
            || self
                .mesh_sync
                .cache()
                .shared
                .contains(&scope(&e.network, &e.host))
        {
            return;
        }
        let Some((id, value, root)) = reference(e) else {
            return;
        };
        let key = scope(&e.network, &e.host);
        {
            let mut cache = self.mesh_sync.cache();
            let changes = cache.pending.entry(key.clone()).or_default();
            changes
                .sessions
                .insert(id, if remove { Value::Null } else { value });
            let marker = if e.archived && remove {
                self.catalog
                    .sessions
                    .iter()
                    .filter(|other| {
                        other.key != e.key && other.host == e.host && other.network == e.network
                    })
                    .find(|other| other.archive_root() == root)
                    .and_then(|other| other.session_id.as_ref())
            } else if e.archived {
                e.session_id.as_ref()
            } else {
                None
            };
            // Ordinary title and timestamp writes must not undo an archive
            // change made concurrently on a different machine.
            let mut archived = self.mesh_sync.archived.borrow_mut();
            let roots = archived.entry(key).or_default();
            let changed = if marker.is_some() {
                roots.insert(root.clone())
            } else {
                roots.remove(&root)
            };
            if changed || (remove && e.archived) {
                changes.archives.insert(root, json!(marker));
            }
        }
        self.mesh_sync.persist();
        if e.host.is_empty() {
            if let Some(id) = local_host(&self.mesh) {
                self.sync_catalog(id);
            }
        } else if self.mesh["network"] == e.network && reachable(&self.mesh, &e.host) {
            self.sync_catalog(&e.host);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui_kit::{TestAppContext, component::Root};

    #[gpui_kit::test]
    fn reconnect_recovers_background_work_without_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.add_window(|w, cx| {
            let app = cx.new(|cx| Kernel::build(true, w, cx));
            app.update(cx, |app, cx| {
                let online = json!({"network":"net", "hosts":{"peer":["peer"]}});
                app.apply_status(online.clone(), w, cx);
                // The live snapshot arrives before the catalog.
                let info = json!({"states":{"working":"working", "waiting":"attention"}});
                app.hosts.insert("peer".into(), info.clone());
                app.recover_remote("peer");
                assert!(app.mesh_sync.recovery.contains_key("peer"));
                let rows = json!([
                    {"sessionId":"idle", "cwd":"/a", "executable":"agent", "args":[]},
                    {"sessionId":"working", "cwd":"/a", "executable":"agent", "args":[]},
                    {"sessionId":"waiting", "cwd":"/a", "executable":"agent", "args":[]}
                ]);
                app.catalog.merge_remote("peer", &rows);
                app.mesh_sync
                    .recovery
                    .get_mut("peer")
                    .unwrap()
                    .catalog_ready = true;
                app.recover_remote("peer");
                let first = app.catalog.sessions[1].key.clone();
                let second = app.catalog.sessions[2].key.clone();
                assert_eq!(app.sessions.len(), 1);
                let s = app.sessions.get_mut(&first).unwrap();
                assert!(s.connecting);
                let stale = s.alias.clone();
                s.queued.push_back(("later".into(), vec![]));
                // A withdrawal invalidates both RPC callbacks and buffered sends.
                app.apply_status(json!({"network":"net", "hosts":{}}), w, cx);
                assert!(!app.aliases.contains_key(&stale));
                assert_eq!(app.unsent.count(&first), 1);
                app.apply_status(online, w, cx);
                app.hosts.insert("peer".into(), info);
                app.recover_remote("peer");
                let s = app.sessions.get_mut(&first).unwrap();
                assert_ne!(s.alias, stale);
                assert!(s.queued.is_empty());
                s.connecting = false;
                s.wire = json!({"sessionId":"working"});
                app.recover_remote("peer");
                assert!(app.sessions[&second].connecting);
                assert_eq!(app.sessions.len(), 2);
                assert!(app.active().is_none());
            });
            Root::new(app, w, cx)
        });
    }

    #[test]
    fn pending_changes_survive_restart_and_reject_stale_polls() {
        let mut cache = Cache::default();
        let key = scope("one", "peer");
        let mut change = Changes::default();
        change.sessions.insert("x".into(), json!({"title":"v1"}));
        cache.pending.insert(key.clone(), change);
        let snapshot = cache.pending.get(&key).cloned();
        cache
            .pending
            .get_mut(&key)
            .unwrap()
            .sessions
            .insert("x".into(), json!(null));
        let mut reloaded: Cache =
            serde_json::from_slice(&serde_json::to_vec(&cache).unwrap()).unwrap();
        assert!(!reloaded.acknowledge(&key, &snapshot, false));
        assert!(reloaded.pending[&key].sessions["x"].is_null());
        assert!(!reloaded.pending.contains_key(&scope("two", "peer")));
        assert_eq!(scope("one", ""), scope("two", ""));
        let latest = reloaded.pending.get(&key).cloned();
        assert!(reloaded.acknowledge(&key, &latest, false));
        assert!(reloaded.pending.is_empty());
    }

    #[test]
    fn legacy_hosts_cannot_acknowledge_archive_edits() {
        let mut cache = Cache::default();
        let mut change = Changes::default();
        change.sessions.insert("session".into(), json!(null));
        change.archives.insert("root".into(), json!("branch"));
        cache.pending.insert("peer".into(), change.clone());
        assert!(cache.acknowledge("peer", &Some(change), true));
        assert!(cache.pending["peer"].sessions.is_empty());
        assert_eq!(cache.pending["peer"].archives["root"], "branch");
    }

    #[test]
    fn remote_keys_distinguish_checkout_and_branch_from_archive_root() {
        let mut entry = Entry::default();
        entry.session_id = Some("v2".into());
        entry.harness = json!({"cwd":"/data","executable":"kit","args":[]});
        entry.branch = Some(json!({"root":"v1"}));
        let (key, row, archive) = reference(&entry).unwrap();
        assert_eq!(archive, json!(["/data", "kit", "v1"]).to_string());
        let keys = remote_keys(
            &json!({"sessions":[row,{"sessionId":"v2","cwd":"/other","executable":"kit"}]}),
        )
        .unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&key));
        assert!(!keys.contains(&archive));
        assert!(remote_keys(&json!({"sessions":[{}]})).is_none());
    }

    #[test]
    fn local_listener_owned_by_another_window_is_not_a_remote_machine() {
        let mut status = json!({"local":"a","hosts":{"a":["a"],"b":["b"]}});
        assert_eq!(super::local_host(&status), Some("a"));
        assert!(!reachable(&status, "a"));
        assert!(reachable(&status, "b"));
        status["mobile"] = json!(true);
        assert_eq!(super::local_host(&status), None);
    }
    #[test]
    fn stale_viewers_are_replaced_even_when_the_route_reappears_unchanged() {
        let status =
            json!({"local":"a","hosting":"a","hosts":{"a":["a"],"b":["c","b"]},"known":["d"]});
        assert!(reachable(&status, "b"));
        assert!(!reachable(&status, "a"));
        assert!(!reachable(&status, "d"));
        assert!(!route_reset(&status, &status, Duration::from_secs(4)));
        assert!(route_reset(&status, &status, Duration::from_secs(31)));
        assert!(route_reset(
            &status,
            &json!({"local":"other"}),
            Duration::ZERO
        ));
    }
}
