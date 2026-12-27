//! Durable references only. Transcripts and running state come from the owning ACP service.
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const FILE: &str = "gpui-sessions.json";
const BACKUP: &str = "gpui-sessions.previous.json";

/// How a session's work ended while the user was looking elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Finished,
    Failed,
    Disconnected,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Entry {
    pub key: String,
    pub host: String,
    pub network: String,
    pub harness: Value,
    pub session_id: Option<String>,
    pub title: String,
    pub archived: bool,
    pub draft: String,
    pub pinned: bool,
    pub saved_at: String,
    pub branch: Option<Value>,
    pub features: Option<Value>,
    pub workspace_draft: bool,
    // The files themselves are in the unsent store.
    pub draft_files: usize,
    /// Kept until the user opens the session, even across a restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unseen: Option<Outcome>,
    /// Reviewed files by full path, and what they held at the time.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub viewed: BTreeMap<String, String>,
    #[serde(skip)]
    pub running: bool,
    // A successful local attachment, never inferred from selection or history.
    // Cleared on orderly shutdown, connection failure or agent exit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_after_crash: Option<String>,
    // session/list only enriches known references; never sync these fields back.
    #[serde(skip)]
    pub listed_at: Option<String>,
    #[serde(skip)]
    pub listed_title: Option<String>,
    #[serde(skip)]
    pub listed_child: bool,
    // Preserve local renames/archive changes when polling a stale host.
    shared_title: Option<String>,
    shared_archive: Option<bool>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    #[serde(default)]
    pub settings: crate::settings::Settings,
    #[serde(default)]
    web_sidebar_width: Option<f32>,
    #[serde(default)]
    web_inline: Option<bool>,
    #[serde(default)]
    web_collapse: Option<bool>,
    #[serde(skip)]
    recent_web: Option<String>,
    pub sessions: Vec<Entry>,
    pub active: Option<String>,
    // Older catalogs had only on and off. Off was also the untouched default.
    #[serde(default, skip_serializing)]
    reduced_motion: bool,
    #[serde(default)]
    pub management_enabled: bool,
    #[serde(default)]
    pub history: BTreeMap<String, Vec<String>>,
    #[serde(skip)]
    root: PathBuf,
    #[serde(skip)]
    network: String,
}

// The same ACP session ID can exist in multiple checkouts or harnesses.
// Index each incoming snapshot within its own (network, host) namespace.
type Reference = (String, String, String);

fn identity(harness: &Value, id: &str) -> Option<Reference> {
    Some((
        harness["cwd"].as_str()?.into(),
        harness["executable"].as_str()?.into(),
        id.into(),
    ))
}

impl Entry {
    pub(super) fn display_title(&self) -> &str {
        if self.branch.is_none()
            && (self.title.is_empty() || self.shared_title.as_ref() == Some(&self.title))
        {
            self.listed_title.as_deref().unwrap_or(&self.title)
        } else {
            &self.title
        }
    }
    pub(super) fn sort_time(&self) -> &str {
        self.listed_at.as_deref().unwrap_or(&self.saved_at)
    }
    pub(super) fn archive_root(&self) -> String {
        let root = self
            .branch
            .as_ref()
            .and_then(|b| b["root"].as_str())
            .or(self.session_id.as_deref());
        json!([self.harness["cwd"], self.harness["executable"], root]).to_string()
    }

    fn matches(&self, host: &str, network: &str) -> bool {
        self.host == host && (host.is_empty() || self.network == network)
    }
}

impl Catalog {
    pub fn load(root: PathBuf) -> Result<Self, String> {
        let native = Self::load_native(&root)?;
        let refresh = native.is_some();
        let mut catalog = native.unwrap_or_default();
        catalog.root = root;
        if catalog
            .root
            .ends_with("Application Support/com.inlucent.kernel")
            && let Some(library) = catalog.root.parent().and_then(Path::parent)
        {
            let website = library.join("WebKit/com.danielkov.kernel/WebsiteData");
            // A locked WebKit store must not prevent native recovery.
            match web_storage(&website) {
                Ok(storage) => {
                    catalog.import(&storage, refresh);
                    let imported =
                        super::preferences::import_storage(&catalog.root, &storage, refresh);
                    if !refresh {
                        imported?;
                    }
                }
                Err(e) if !refresh => return Err(e),
                Err(_) => {}
            }
        }
        Ok(catalog)
    }

    // WebKit persists savedAt, not the selected tab. Suggest a titled local conversation.
    pub fn recent_web_session(&self) -> Option<String> {
        self.recent_web.clone()
    }

    fn load_native(root: &Path) -> Result<Option<Self>, String> {
        for name in [FILE, BACKUP] {
            let path = root.join(name);
            match fs::read(path) {
                Ok(bytes) => {
                    if let Ok(mut catalog) = serde_json::from_slice::<Self>(&bytes) {
                        if std::mem::take(&mut catalog.reduced_motion) {
                            catalog.settings.motion = crate::settings::Motion::Reduce;
                        }
                        return Ok(Some(catalog));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        if root.join(FILE).exists() || root.join(BACKUP).exists() {
            return Err("Could not recover the native session catalog".into());
        }
        Ok(None)
    }

    pub fn save(&self) -> Result<(), String> {
        fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let target = self.root.join(FILE);
        if let Ok(previous) = fs::read(&target) {
            if previous == bytes && self.root.join(BACKUP).exists() {
                return Ok(());
            }
            if serde_json::from_slice::<Self>(&previous).is_ok() {
                atomic_write(&self.root, BACKUP, &previous).map_err(|e| e.to_string())?;
            }
        }
        atomic_write(&self.root, FILE, &bytes).map_err(|e| e.to_string())
    }

    pub fn set_network(&mut self, network: &str) {
        self.network = network.to_owned();
        if let Some(active) = self.active.as_deref().and_then(|key| self.get(key))
            && !active.host.is_empty()
            && active.network != network
        {
            self.active = None;
        }
    }

    pub fn visible(&self) -> Vec<&Entry> {
        self.sessions
            .iter()
            .filter(|e| e.host.is_empty() || e.network == self.network)
            .collect()
    }

    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.sessions.iter().find(|e| e.key == key)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Entry> {
        self.sessions.iter_mut().find(|e| e.key == key)
    }

    /// Every version of a conversation. They are archived together.
    pub(super) fn family(&self, key: &str) -> Vec<String> {
        let Some(entry) = self.get(key) else {
            return Vec::new();
        };
        let root = entry.archive_root();
        self.sessions
            .iter()
            .filter(|e| {
                e.key == key
                    // Sessions that never started have no conversation to share.
                    || (entry.session_id.is_some()
                        && e.session_id.is_some()
                        && e.host == entry.host
                        && e.network == entry.network
                        && e.archive_root() == root)
            })
            .map(|e| e.key.clone())
            .collect()
    }

    pub(super) fn remove_version(&mut self, key: &str) {
        if self.active.as_deref() == Some(key) {
            self.active = None;
        }
        self.sessions.retain(|entry| entry.key != key);
    }

    pub(super) fn workspace_draft(&self, host: &str, harness: &Value) -> Option<&Entry> {
        fn directories(harness: &Value) -> &[Value] {
            harness["additionalDirectories"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
        }

        self.sessions.iter().find(|entry| {
            entry.matches(host, &self.network)
                && entry.workspace_draft
                && !entry.archived
                && (!entry.draft.is_empty() || entry.draft_files > 0)
                && entry.harness["cwd"] == harness["cwd"]
                && entry.harness["executable"] == harness["executable"]
                && entry.harness["args"] == harness["args"]
                && directories(&entry.harness) == directories(harness)
        })
    }

    pub fn create(&mut self, host: String, harness: Value) -> String {
        let key = Uuid::new_v4().to_string();
        self.sessions.insert(
            0,
            Entry {
                key: key.clone(),
                network: self.scope(&host),
                host,
                harness,
                ..Entry::default()
            },
        );
        self.active = Some(key.clone());
        key
    }

    fn scope(&self, host: &str) -> String {
        if host.is_empty() {
            String::new()
        } else {
            self.network.clone()
        }
    }

    fn index(&self, host: &str) -> HashMap<Reference, usize> {
        self.sessions
            .iter()
            .enumerate()
            .filter(|(_, e)| e.matches(host, &self.network))
            .filter_map(|(i, e)| Some((identity(&e.harness, e.session_id.as_deref()?)?, i)))
            .collect()
    }

    #[cfg(any(desktop, test))]
    #[cfg(any(desktop, test))]
    pub(super) fn refresh_metadata(&mut self, source: &Value, rows: &[Value]) {
        let by_id: HashMap<_, _> = rows
            .iter()
            .filter_map(|r| Some((r["sessionId"].as_str()?, r)))
            .collect();
        for entry in &mut self.sessions {
            if !entry.host.is_empty()
                || !["executable", "args", "cwd"]
                    .iter()
                    .all(|k| entry.harness[*k] == source[*k])
            {
                continue;
            }
            let Some(row) = entry.session_id.as_deref().and_then(|id| by_id.get(id)) else {
                continue;
            };
            entry.listed_child = row["_meta"]["dev.kit.subagent"] == true;
            entry.listed_title = row["title"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(String::from);
            entry.listed_at = row["updatedAt"].as_str().map(String::from);
        }
    }

    #[cfg(any(desktop, test))]
    pub fn merge_running(&mut self, host: &str, running: &Value) {
        let Some(rows) = running.as_array() else {
            return;
        };
        for entry in &mut self.sessions {
            if entry.matches(host, &self.network) {
                entry.running = false;
            }
        }
        let mut index = self.index(host);
        for row in rows {
            if let Some(entry) = self.reference(host, row, &mut index) {
                entry.running = true;
            }
        }
    }

    pub fn merge_remote(&mut self, host: &str, catalog: &Value) {
        let Some(rows) = catalog
            .as_array()
            .or_else(|| catalog["sessions"].as_array())
        else {
            return;
        };
        let mut ordered: Vec<_> = rows.iter().collect();
        ordered.sort_by_key(|s| std::cmp::Reverse(s["savedAt"].as_str()));
        let mut index = self.index(host);
        for row in ordered {
            let Some(entry) = self.reference(host, row, &mut index) else {
                continue;
            };
            let title = row["title"].as_str().unwrap_or_default();
            if entry.title == entry.shared_title.as_deref().unwrap_or_default()
                || entry.session_id.as_deref() == Some(entry.title.as_str())
            {
                entry.title = title.into();
            }
            entry.shared_title = Some(title.into());
            entry.saved_at = row["savedAt"].as_str().unwrap_or_default().into();
            entry.workspace_draft = row["draft"] == true;
            entry.branch = row.get("branch").cloned();
            entry.features = row.get("features").cloned();
            if let Some(archives) = catalog["archives"].as_object() {
                let archived = archives
                    .get(&entry.archive_root())
                    .is_some_and(Value::is_string);
                if entry.shared_archive.unwrap_or(false) == entry.archived {
                    entry.archived = archived;
                }
                entry.shared_archive = Some(archived);
            }
        }
    }

    // The keeper omits workspace metadata. Overlay only the fields present on the wire,
    // never host routing or arbitrary serialized launch options from the peer.
    fn reference(
        &mut self,
        host: &str,
        row: &Value,
        index: &mut HashMap<Reference, usize>,
    ) -> Option<&mut Entry> {
        let id = row["sessionId"].as_str().filter(|id| !id.is_empty())?;
        let key = identity(row, id)?;
        if !row["args"].as_array()?.iter().all(Value::is_string) {
            return None;
        }
        let position = index.entry(key).or_insert_with(|| {
            self.sessions.push(Entry {
                key: Uuid::new_v4().to_string(),
                host: host.into(),
                network: self.scope(host),
                session_id: Some(id.into()),
                harness: json!({}),
                ..Entry::default()
            });
            self.sessions.len() - 1
        });
        let entry = &mut self.sessions[*position];
        for field in [
            "cwd",
            "executable",
            "args",
            "additionalDirectories",
            "workspaceId",
            "workspaceName",
            "environmentId",
            "parentKey",
            "harnessId",
        ] {
            if let Some(value) = row.get(field).filter(|v| !v.is_null()) {
                entry.harness[field] = value.clone();
            }
        }
        Some(entry)
    }

    fn import(&mut self, storage: &BTreeMap<String, String>, refresh: bool) {
        let existing = self.sessions.len();
        // Only follow changes while the setting still matches the last import
        // (or the original native defaults for pre-migration catalogs).
        if let Some(width) = storage
            .get("kernel.sidebar.width.v1")
            .and_then(|raw| raw.parse::<f32>().ok())
            .filter(|width| (256.0..=520.0).contains(width))
        {
            if !refresh || self.settings.sidebar_width == self.web_sidebar_width.unwrap_or(264.) {
                self.settings.sidebar_width = width;
            }
            self.web_sidebar_width = Some(width);
        }
        if let Some(raw) = storage.get("kernel.settings.v1")
            && let Ok(value) = serde_json::from_str::<Value>(raw)
        {
            if !refresh {
                self.settings.import(&value);
            }
            if let Some(collapse) = value["collapseActivity"].as_bool() {
                if !refresh || self.settings.collapse_activity == self.web_collapse.unwrap_or(false)
                {
                    self.settings.collapse_activity = collapse;
                }
                self.web_collapse = Some(collapse);
            }
            if let Some(placement @ ("inline" | "inspector")) = value["diffPlacement"].as_str() {
                let inline = placement == "inline";
                if !refresh || self.settings.inline == self.web_inline.unwrap_or(false) {
                    self.settings.inline = inline;
                }
                self.web_inline = Some(inline);
            }
        }
        let mut scopes = BTreeSet::new();
        for (key, value) in storage {
            let (prefix, local) = key.split_at(key.find("kernel.").unwrap_or(0));
            if let Some(cwd) = local.strip_prefix("kernel.history.v1:") {
                if let Ok(history) = serde_json::from_str(value) {
                    self.history
                        .entry(format!("{prefix}{cwd}"))
                        .or_insert(history);
                }
            } else if local.starts_with("kernel.acp.") {
                scopes.insert(prefix);
            }
        }
        for prefix in scopes {
            let host = if prefix.is_empty() {
                ""
            } else {
                let Some((network, host)) = prefix
                    .strip_prefix("mesh:")
                    .and_then(|s| s.strip_suffix(':'))
                    .and_then(|s| s.split_once(':'))
                else {
                    continue;
                };
                if host.is_empty() {
                    continue;
                }
                self.network = network.into();
                host
            };
            let read = |name: &str| {
                storage
                    .get(&format!("{prefix}kernel.acp.{name}"))
                    .and_then(|v| serde_json::from_str::<Vec<Value>>(v).ok())
            };
            let mut sessions = read("sessions.v2").unwrap_or_else(|| {
                let mut legacy = read("sessions.v1").unwrap_or_default();
                for row in &mut legacy {
                    if row["executable"] == "kit" {
                        row["args"] =
                            json!(["acp", "--protocol-version", "2", "--root", row["cwd"]]);
                    }
                }
                legacy
            });
            // Archive snapshots may predate the current title or launch arguments.
            let known: BTreeSet<_> = sessions
                .iter()
                .filter_map(|row| identity(row, row["sessionId"].as_str()?))
                .collect();
            let archive_rows = read("archive.v1");
            let mut archives = if refresh && archive_rows.is_none() {
                Value::Null
            } else {
                json!({})
            };
            for row in archive_rows.unwrap_or_default() {
                let root = row["branch"].get("root").unwrap_or(&row["sessionId"]);
                archives[json!([row["cwd"], row["executable"], root]).to_string()] =
                    row["sessionId"].clone();
                if let Some(id) = row["sessionId"].as_str().and_then(|id| identity(&row, id))
                    && !known.contains(&id)
                {
                    sessions.push(row);
                }
            }
            self.merge_remote(host, &json!({"sessions": sessions, "archives": archives}));
            if host.is_empty() {
                self.recent_web = self
                    .sessions
                    .iter()
                    .filter(|entry| {
                        entry.host.is_empty()
                            && !entry.archived
                            && !entry.workspace_draft
                            && !entry.title.trim().is_empty()
                            && !entry.saved_at.is_empty()
                            && entry
                                .session_id
                                .as_deref()
                                .and_then(|id| identity(&entry.harness, id))
                                .is_some_and(|key| known.contains(&key))
                    })
                    .max_by_key(|entry| &entry.saved_at)
                    .map(|entry| entry.key.clone());
            }
            // A native draft can be intentionally empty after sending or clearing it.
            for entry in &mut self.sessions[existing..] {
                if !entry.matches(host, &self.network) {
                    continue;
                }
                let Some(id) = entry.session_id.as_deref() else {
                    continue;
                };
                let executable = &entry.harness["executable"];
                let cwd = &entry.harness["cwd"];
                let key = if entry.workspace_draft {
                    format!("kernel.workspace-draft.v1:{}", json!([executable, cwd]))
                } else if entry.harness["harnessId"].is_string() {
                    format!(
                        "kernel.draft.v1:{}\n{}\n{id}",
                        executable.as_str().unwrap(),
                        cwd.as_str().unwrap()
                    )
                } else {
                    format!("kernel.draft.v1:{id}")
                };
                if let Some(draft) = storage.get(&format!("{prefix}{key}")) {
                    entry.draft.clone_from(draft);
                }
            }
        }
        self.network.clear();
    }
}

fn atomic_write(root: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temp = root.join(format!(".{name}.{}", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.create_new(true).write(true).open(&temp)?;
    let result = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&temp, root.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

// WebKit hashes the top-level and frame origins under WebsiteData/Default.
fn find_storage(dir: &Path, depth: usize, paths: &mut Vec<PathBuf>) -> io::Result<()> {
    if !dir.try_exists()? {
        return Ok(());
    }
    for item in fs::read_dir(dir)? {
        let item = item?;
        let kind = item.file_type()?;
        if kind.is_dir() && depth > 0 {
            find_storage(&item.path(), depth - 1, paths)?;
        } else if kind.is_file()
            && item.file_name() == "localstorage.sqlite3"
            && dir.ends_with("LocalStorage")
        {
            paths.push(item.path());
        }
    }
    Ok(())
}

fn web_storage(website: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut paths = Vec::new();
    find_storage(website, 4, &mut paths).map_err(|e| e.to_string())?;
    paths.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
    let mut storage = BTreeMap::new();
    for path in paths {
        storage.extend(read_storage(&path).map_err(|e| e.to_string())?);
    }
    Ok(storage)
}

fn read_storage(path: &Path) -> rusqlite::Result<BTreeMap<String, String>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query = db.prepare("SELECT key, value FROM ItemTable WHERE
        key GLOB 'kernel.acp.sessions.v[12]' OR key = 'kernel.acp.archive.v1'
        OR key = 'kernel.profiles.v1' OR key GLOB 'kernel.session-options.v1:*'
        OR key GLOB 'mesh:*:*:kernel.profiles.v1' OR key GLOB 'mesh:*:*:kernel.session-options.v1:*'
        OR key = 'kernel.sidebar.width.v1' OR key = 'kernel.settings.v1' OR key GLOB 'kernel.draft.v1:*' OR key GLOB 'kernel.workspace-draft.v1:*' OR key GLOB 'kernel.history.v1:*'
        OR key GLOB 'mesh:*:*:kernel.acp.sessions.v[12]' OR key GLOB 'mesh:*:*:kernel.acp.archive.v1'
        OR key GLOB 'mesh:*:*:kernel.draft.v1:*' OR key GLOB 'mesh:*:*:kernel.workspace-draft.v1:*' OR key GLOB 'mesh:*:*:kernel.history.v1:*'")?;
    let mut result = BTreeMap::new();
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let value = match row.get_ref(1)? {
            ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            ValueRef::Blob(bytes) => String::from_utf16_lossy(
                &bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_le_bytes(*pair))
                    .collect::<Vec<_>>(),
            ),
            _ => continue,
        };
        result.insert(row.get(0)?, value);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Value {
        json!({"sessionId":"42", "cwd":"/demo", "executable":"kit", "args":["acp"], "additionalDirectories":null})
    }

    #[test]
    fn old_reduce_motion_choice_becomes_an_explicit_setting() {
        use crate::settings::Motion;
        let dir = tempfile::tempdir().unwrap();
        for (old, motion) in [(true, Motion::Reduce), (false, Motion::System)] {
            let bytes = json!({"sessions":[], "active":null, "reducedMotion":old}).to_string();
            fs::write(dir.path().join(FILE), bytes).unwrap();
            let catalog = Catalog::load_native(dir.path()).unwrap().unwrap();
            assert_eq!(catalog.settings.motion, motion);
            let saved = serde_json::to_value(&catalog).unwrap();
            assert!(saved.get("reducedMotion").is_none());
            let again: Catalog = serde_json::from_value(saved).unwrap();
            assert_eq!(again.settings.motion, motion);
        }
    }

    #[test]
    fn reopening_a_workspace_finds_only_its_unsent_message() {
        let mut catalog = Catalog::default();
        catalog.set_network("home");
        let harness = json!({"cwd":"/demo", "executable":"kit", "args":["acp"]});
        let key = catalog.create("peer".into(), harness.clone());
        let entry = catalog.get_mut(&key).unwrap();
        entry.workspace_draft = true;
        entry.session_id = Some("already-connected".into());
        entry.draft = "unfinished\nmessage".into();
        catalog.create("peer".into(), harness.clone());

        let mut launch = harness.clone();
        launch["additionalDirectories"] = json!([]);
        let restored = catalog.workspace_draft("peer", &launch).unwrap();
        assert_eq!(restored.key, key);
        assert_eq!(restored.draft, "unfinished\nmessage");
        let entry = catalog.get_mut(&key).unwrap();
        (entry.draft, entry.draft_files) = (String::new(), 1);
        assert_eq!(catalog.workspace_draft("peer", &launch).unwrap().key, key);
        catalog.get_mut(&key).unwrap().draft = "unfinished".into();
        assert!(catalog.workspace_draft("other", &launch).is_none());
        for (field, value) in [
            ("cwd", json!("/other")),
            ("executable", json!("other")),
            ("args", json!(["other"])),
            ("additionalDirectories", json!(["/extra"])),
        ] {
            let mut different = launch.clone();
            different[field] = value;
            assert!(catalog.workspace_draft("peer", &different).is_none());
        }
        catalog.set_network("away");
        assert!(catalog.workspace_draft("peer", &launch).is_none());
        catalog.set_network("home");
        catalog.get_mut(&key).unwrap().archived = true;
        assert!(catalog.workspace_draft("peer", &launch).is_none());
        let entry = catalog.get_mut(&key).unwrap();
        entry.archived = false;
        entry.workspace_draft = false;
        assert!(catalog.workspace_draft("peer", &launch).is_none());
    }

    #[test]
    fn a_family_shares_one_conversation_on_one_host() {
        let mut catalog = Catalog::default();
        let mut edit = row();
        edit["sessionId"] = json!("edit");
        edit["branch"] = json!({"root":"42","path":[[0,1]]});
        let mut other = row();
        other["sessionId"] = json!("43");
        for host in ["", "peer"] {
            catalog.merge_remote(host, &json!([row(), edit, other]));
        }
        let key = |catalog: &Catalog, id: &str| {
            let mut found = catalog.sessions.iter();
            found
                .find(|e| e.host.is_empty() && e.session_id.as_deref() == Some(id))
                .unwrap()
                .key
                .clone()
        };
        let mut family = catalog.family(&key(&catalog, "42"));
        family.sort();
        let mut expected = vec![key(&catalog, "42"), key(&catalog, "edit")];
        expected.sort();
        assert_eq!(family, expected);
        // Two blank sessions in one checkout are not versions of each other.
        let blank = catalog.create(String::new(), row());
        catalog.create(String::new(), row());
        assert_eq!(catalog.family(&blank), [blank]);
        assert!(catalog.family("missing").is_empty());
    }

    #[test]
    fn removing_a_missing_version_preserves_archive_state_and_other_hosts() {
        for archived in [false, true] {
            let mut catalog = Catalog::default();
            let mut edit = row();
            edit["sessionId"] = json!("edit");
            edit["branch"] = json!({"root":"42","path":[[0,1]]});
            let rows = json!([row(), edit]);
            for host in ["", "peer"] {
                catalog.merge_remote(host, &rows);
            }
            for entry in &mut catalog.sessions {
                entry.archived = archived;
            }
            let key = |host: &str, id: &str| {
                catalog
                    .sessions
                    .iter()
                    .find(|e| e.host == host && e.session_id.as_deref() == Some(id))
                    .unwrap()
                    .key
                    .clone()
            };
            let local = key("", "42");
            let remote = key("peer", "42");
            let branch = key("peer", "edit");
            catalog.active = Some(local.clone());
            catalog.remove_version(&remote);
            assert_eq!(catalog.active.as_ref(), Some(&local));
            assert!(catalog.get(&remote).is_none());
            let remaining = catalog.get(&branch).unwrap();
            assert_eq!(remaining.archived, archived);
            assert_eq!(
                remaining.archive_root(),
                catalog.get(&local).unwrap().archive_root()
            );
            catalog.active = Some(branch.clone());
            catalog.remove_version(&branch);
            assert!(catalog.active.is_none());
            assert_eq!(catalog.sessions.len(), 2);
            assert!(
                catalog
                    .sessions
                    .iter()
                    .all(|e| e.host.is_empty() && e.archived == archived)
            );
        }
    }

    #[test]
    fn harness_listing_enriches_only_known_local_references() {
        let mut catalog = Catalog::default();
        let source = row();
        catalog.merge_remote("", &json!([source]));
        let id = source["sessionId"].clone();
        catalog.refresh_metadata(
            &source,
            &[
                json!({"sessionId":id,"title":"Known","updatedAt":"today"}),
                json!({"sessionId":"unknown","title":"Other"}),
            ],
        );
        assert_eq!(catalog.sessions.len(), 1);
        let entry = &mut catalog.sessions[0];
        assert_eq!(entry.display_title(), "Known");
        assert_eq!(entry.sort_time(), "today");
        entry.title = "Manual".into();
        assert_eq!(entry.display_title(), "Manual");
    }

    #[test]
    fn detached_recovery_preserves_workspace_and_user_edits() {
        let mut catalog = Catalog::default();
        let shared = json!({"sessions":[{
            "sessionId":"42", "cwd":"/demo", "executable":"kit", "args":[], "title":"Original",
            "harnessId":"kit", "workspaceId":"project", "parentKey":"parent", "branch":{"root":"first","path":[]}, "host":"ignored"
        }],"archives":{"[\"/demo\",\"kit\",\"first\"]":"42"}});
        catalog.merge_remote("", &shared);
        let entry = &mut catalog.sessions[0];
        assert!(entry.archived);
        entry.title = "Renamed".into();
        entry.archived = false;
        entry.pinned = true;
        entry.draft = "next prompt".into();
        catalog.merge_remote("", &shared);
        catalog.merge_running("", &json!([row(), row(), {}]));
        assert_eq!(catalog.sessions.len(), 1);
        let entry = &catalog.sessions[0];
        assert!(entry.running && entry.pinned && !entry.archived);
        assert_eq!(entry.draft, "next prompt");
        assert_eq!(entry.title, "Renamed");
        assert_eq!(entry.harness["workspaceId"], "project");
        assert_eq!(entry.harness["parentKey"], "parent");
        assert_eq!(entry.harness["args"], json!(["acp"]));
        catalog.merge_running("", &json!([]));
        assert!(!catalog.sessions[0].running);
    }

    #[test]
    fn workspace_draft_and_archive_do_not_overwrite_newer_references() {
        let mut current = row();
        current["title"] = json!("Edited");
        current["draft"] = json!(true);
        let mut catalog = Catalog::default();
        catalog.import(
            &BTreeMap::from([
                (
                    "kernel.acp.sessions.v2".into(),
                    json!([current]).to_string(),
                ),
                ("kernel.acp.archive.v1".into(), json!([row()]).to_string()),
                (
                    r#"kernel.workspace-draft.v1:["kit","/demo"]"#.into(),
                    "idea".into(),
                ),
            ]),
            false,
        );
        assert_eq!(catalog.sessions.len(), 1);
        let entry = &catalog.sessions[0];
        assert!(entry.workspace_draft && entry.archived);
        assert_eq!(entry.title, "Edited");
        assert_eq!(entry.draft, "idea");
    }

    #[test]
    fn refresh_webkit_preserves_native_overrides() {
        let temp = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let root = temp.join("Application Support/com.inlucent.kernel");
        let mut catalog = Catalog::load(root.clone()).unwrap();
        catalog.merge_remote("", &json!([row()]));
        let key = catalog.sessions[0].key.clone();
        catalog.sessions[0].title = "42".into();
        catalog.settings.sidebar_width = 264.;
        catalog.save().unwrap();

        let dir = temp.join("WebKit/com.danielkov.kernel/WebsiteData/Default/one/two/LocalStorage");
        fs::create_dir_all(&dir).unwrap();
        let db = Connection::open(dir.join("localstorage.sqlite3")).unwrap();
        db.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB)")
            .unwrap();
        let mut current = row();
        current["title"] = json!("Recent");
        current["savedAt"] = json!("2026-01-01");
        let mut archived = current.clone();
        archived["sessionId"] = json!("43");
        archived["savedAt"] = json!("2026-01-02");
        for (name, value) in [
            ("kernel.acp.sessions.v2", json!([archived, current])),
            ("kernel.acp.archive.v1", json!([archived])),
            (
                "kernel.settings.v1",
                json!({"diffPlacement":"inline","collapseActivity":true}),
            ),
            ("kernel.sidebar.width.v1", json!(320)),
        ] {
            db.execute(
                "INSERT INTO ItemTable VALUES (?1,?2)",
                (name, value.to_string()),
            )
            .unwrap();
        }
        drop(db);
        let mut refreshed = Catalog::load(root.clone()).unwrap();
        assert_eq!(refreshed.sessions.len(), 2);
        assert_eq!(refreshed.recent_web_session().as_ref(), Some(&key));
        assert_eq!(refreshed.get(&key).unwrap().title, "Recent");
        assert!(refreshed.sessions[1].archived);
        assert!(refreshed.settings.inline && refreshed.settings.collapse_activity);
        assert_eq!(refreshed.settings.sidebar_width, 320.);
        refreshed.settings.inline = false;
        refreshed.settings.sidebar_width = 370.;
        refreshed.get_mut(&key).unwrap().title = "Renamed".into();
        refreshed.sessions[1].archived = false;
        refreshed.save().unwrap();

        let reopened = Catalog::load(root).unwrap();
        assert!(!reopened.settings.inline);
        assert_eq!(reopened.settings.sidebar_width, 370.);
        assert_eq!(reopened.get(&key).unwrap().title, "Renamed");
        assert!(!reopened.sessions[1].archived);
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn webkit_import_and_native_recovery() {
        let temp = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let root = temp.join("Application Support/com.inlucent.kernel");
        let dir = temp.join("WebKit/com.danielkov.kernel/WebsiteData/Default/one/two/LocalStorage");
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("localstorage.sqlite3");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB)")
            .unwrap();
        let mut reference = row();
        reference["harnessId"] = json!("kit");
        let rows = json!([reference]).to_string();
        for (key, value) in [
            ("kernel.acp.sessions.v1", rows.as_str()),
            ("kernel.history.v1:/demo", "[\"hello\"]"),
            ("kernel.draft.v1:kit\n/demo\n42", "✨ draft"),
            ("mesh:one:desktop:kernel.acp.sessions.v2", rows.as_str()),
            ("mesh:one:desktop:kernel.acp.archive.v1", rows.as_str()),
        ] {
            let bytes: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
            db.execute("INSERT INTO ItemTable VALUES (?1,?2)", (key, bytes))
                .unwrap();
        }
        drop(db);
        let before = fs::read(&db_path).unwrap();
        let mut catalog = Catalog::load(root.clone()).unwrap();
        assert_eq!(before, fs::read(&db_path).unwrap());
        assert_eq!(catalog.visible().len(), 1);
        assert_eq!(catalog.visible()[0].draft, "✨ draft");
        assert_eq!(catalog.visible()[0].harness["args"][2], "2");
        assert_eq!(catalog.history["/demo"], ["hello"]);
        catalog.set_network("one");
        assert_eq!(catalog.visible().len(), 2);
        assert!(
            catalog
                .visible()
                .iter()
                .any(|e| e.host == "desktop" && e.archived)
        );
        catalog.set_network("two");
        catalog.merge_remote("desktop", &json!([row()]));
        assert_eq!(catalog.visible().len(), 2);
        assert_eq!(catalog.sessions.len(), 3);
        let key = catalog.create(String::new(), row());
        catalog.get_mut(&key).unwrap().pinned = true;
        catalog.save().unwrap();
        catalog.save().unwrap();
        fs::write(root.join(FILE), b"corrupt").unwrap();
        let recovered = Catalog::load(root).unwrap();
        assert_eq!(recovered.active.as_ref(), Some(&key));
        assert!(recovered.get(&key).unwrap().pinned);
        fs::remove_dir_all(temp).unwrap();
    }
}
