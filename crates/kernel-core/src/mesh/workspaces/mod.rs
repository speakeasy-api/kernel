//! Point-in-time transfers. Only the two hosts exchange content; the controller
//! can be a phone. No listener, watcher or background writes to a checkout.
mod folder;
mod git;
mod legacy;
mod review;

use super::{address, Node, Response};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

const CHUNK: usize = 2 * 1024 * 1024;
const BLOCK: usize = 128 * 1024;
const PROJECTS: &str = "projects.json";

// Git negotiates objects itself. For directory snapshots, the receiver offers
// hashes from its previous archive at the same offsets. A null block copies
// local bytes; the provider verifies the complete archive before extraction.
fn fingerprints(bytes: &[u8]) -> Vec<String> {
    bytes
        .chunks(BLOCK)
        .map(|block| STANDARD.encode(Sha256::digest(block)))
        .collect()
}

fn encode_blocks(bytes: &[u8], known: &Value) -> Value {
    let blocks = bytes
        .chunks(BLOCK)
        .enumerate()
        .map(|(index, block)| {
            if known
                .get(index)
                .is_some_and(|hash| *hash == STANDARD.encode(Sha256::digest(block)))
            {
                Value::Null
            } else {
                Value::String(STANDARD.encode(block))
            }
        })
        .collect();
    Value::Array(blocks)
}

fn decode_blocks(reply: Value, previous: &[u8], expected: usize) -> Result<Vec<u8>, String> {
    let blocks = reply.as_array().ok_or("Missing snapshot data")?;
    if blocks.len() != expected.div_ceil(BLOCK) {
        return Err("Incomplete workspace transfer".into());
    }
    let mut bytes = Vec::with_capacity(expected);
    for block in blocks {
        let start = bytes.len();
        let end = (start + BLOCK).min(expected);
        if block.is_null() {
            bytes.extend_from_slice(
                previous
                    .get(start..end)
                    .ok_or("Missing cached snapshot data")?,
            );
        } else {
            STANDARD
                .decode_vec(block.as_str().ok_or("Invalid snapshot data")?, &mut bytes)
                .map_err(|e| e.to_string())?;
        }
        if bytes.len() != end {
            return Err("Incomplete workspace transfer".into());
        }
    }
    Ok(bytes)
}

/// Copies and project IDs belong to this machine. Earlier builds kept them in a
/// folder for each mesh, where pairing again would lose them.
async fn adopt(home: &Path) -> Result<(), String> {
    let folders: Vec<PathBuf> = match fs::read_dir(home) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(_) => return Ok(()),
    };
    for old in folders {
        let name = old.file_name().unwrap_or_default().to_string_lossy();
        if name.len() != 64 || !name.bytes().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        legacy::stop(&old).await?;
        for kind in ["environments", "cache"] {
            let Ok(entries) = fs::read_dir(old.join(kind)) else {
                continue;
            };
            private_dir(&home.join(kind))?;
            for entry in entries.flatten() {
                let to = home.join(kind).join(entry.file_name());
                if !to.exists() {
                    fs::rename(entry.path(), to).map_err(io)?;
                }
            }
            let _ = fs::remove_dir(old.join(kind));
        }
        // Anything else in there stays.
        let _ = fs::remove_dir(&old);
    }
    Ok(())
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Provider {
    Git,
    Folder,
}
impl Provider {
    fn detect(root: &Path) -> Self {
        if root.join(".git").exists() {
            Self::Git
        } else {
            Self::Folder
        }
    }
    fn capture(self, root: &Path, output: &Path, have: Option<&str>) -> Response {
        match self {
            Self::Git => git::capture(root, output, have),
            Self::Folder => folder::capture(root, output, have),
        }
    }
    fn cached(self, cache: &Path) -> Option<String> {
        match self {
            Self::Git => git::cached(cache),
            Self::Folder => folder::cached(cache),
        }
    }
    fn prepare(self, cache: &Path, dest: &Path, input: &Path, meta: &Value) -> Result<(), String> {
        match self {
            Self::Git => git::prepare(cache, dest, input, meta),
            Self::Folder => folder::prepare(cache, dest, input, meta),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    workspace_id: Uuid,
    workspace_name: String,
    provider: Provider,
}
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    project: Project,
    root: PathBuf,
    base: Option<String>,
    environment: Uuid,
}
struct Export {
    dir: tempfile::TempDir,
    owner: String,
    used: Instant,
}

pub(super) struct Store {
    node: Arc<Node>,
    home: PathBuf,
    root: PathBuf,
    /// Project IDs by folder. An ID never changes, not even with the address
    /// or the mesh, because copies on other machines refer to it.
    projects: Mutex<HashMap<String, Uuid>>,
    records: Mutex<Vec<Record>>,
    exports: Mutex<HashMap<Uuid, Export>>,
    jobs: Mutex<HashMap<Uuid, String>>,
    install: tokio::sync::Mutex<()>,
}
fn io(e: std::io::Error) -> String {
    e.to_string()
}
fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|e| e.to_string())
}
fn directory(args: &Value) -> Result<PathBuf, String> {
    let path = Path::new(args["path"].as_str().ok_or("Missing workspace path")?);
    if !path.is_absolute() {
        return Err("Choose an absolute project directory.".into());
    }
    let path = path.canonicalize().map_err(io)?;
    let home = std::env::home_dir().ok_or("Missing home directory")?;
    let storage = crate::data_dir()?;
    if !path.is_dir()
        || home.starts_with(&path)
        || storage.starts_with(&path)
        || path.starts_with(&storage)
        || home.join("Kernel Environments").starts_with(&path)
    {
        return Err("Choose a project directory outside Kernel storage.".into());
    }
    Ok(path)
}
// Reading is safe anywhere, including folders that must never be copied.
fn readable(args: &Value) -> Result<PathBuf, String> {
    let path = Path::new(args["path"].as_str().ok_or("Missing workspace path")?);
    if !path.is_absolute() {
        return Err("Choose an absolute project directory.".into());
    }
    path.canonicalize()
        .map_err(|_| "The session folder is unavailable.".into())
}
/// Review a checkout on this machine without a mesh.
pub(crate) async fn review_local(command: String, args: Value) -> Response {
    tokio::task::spawn_blocking(move || {
        review::command(&command, &args, |args| Ok((readable(args)?, None)))
    })
    .await
    .map_err(|e| e.to_string())?
}
fn private_dir(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path).map_err(io)?;
    if !path.symlink_metadata().map_err(io)?.is_dir() {
        return Err("Expected a private workspace directory.".into());
    }
    Ok(())
}
impl Store {
    pub(super) async fn attach(node: Arc<Node>) -> Result<Arc<Self>, String> {
        let home = crate::data_dir()?.join("workspaces");
        adopt(&home).await?;
        let root = std::env::home_dir()
            .ok_or("Missing home directory")?
            .join("Kernel Environments");
        Self::open(node, home, root)
    }
    pub(super) fn open(node: Arc<Node>, home: PathBuf, root: PathBuf) -> Result<Arc<Self>, String> {
        let mut records = vec![];
        let index = home.join("environments");
        if index.exists() {
            for entry in fs::read_dir(index).map_err(io)? {
                let path = entry.map_err(io)?.path();
                if path.extension().is_some_and(|s| s == "json") {
                    records.push(
                        serde_json::from_slice(&fs::read(path).map_err(io)?)
                            .map_err(|e| e.to_string())?,
                    );
                }
            }
        }
        let projects = match fs::read(home.join(PROJECTS)) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("Invalid project list: {e}"))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(io(e)),
        };
        Ok(Arc::new(Self {
            projects: Mutex::new(projects),
            home,
            root,
            node,
            records: Mutex::new(records),
            exports: Mutex::default(),
            jobs: Mutex::default(),
            install: tokio::sync::Mutex::new(()),
        }))
    }
    // A linked Git worktree can live outside the checkout's parent directory.
    // Resolve only a real gitdir pointing back to this worktree, never a name.
    fn main_checkout(path: &Path) -> Option<PathBuf> {
        let marker = path.join(".git");
        let metadata = marker.symlink_metadata().ok()?;
        if !metadata.is_file() || metadata.len() > 8192 {
            return None;
        }
        let pointer = fs::read_to_string(&marker).ok()?;
        let admin = path
            .join(pointer.trim_end().strip_prefix("gitdir: ")?)
            .canonicalize()
            .ok()?;
        let worktrees = admin.parent()?;
        if worktrees.file_name()? != "worktrees" || worktrees.parent()?.file_name()? != ".git" {
            return None;
        }
        let backlink = admin.join("gitdir");
        let metadata = backlink.symlink_metadata().ok()?;
        if !metadata.is_file() || metadata.len() > 8192 {
            return None;
        }
        let back = fs::read_to_string(backlink).ok()?;
        if admin.join(back.trim_end()).canonicalize().ok()? != marker.canonicalize().ok()? {
            return None;
        }
        Some(worktrees.parent()?.parent()?.to_owned())
    }

    fn record(&self, path: &Path) -> Option<Record> {
        let id = path
            .strip_prefix(&self.root)
            .ok()?
            .iter()
            .next()?
            .to_str()?
            .parse::<Uuid>()
            .ok()?;
        self.records
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.environment == id)
            .cloned()
    }

    fn project(&self, path: &Path) -> (Project, Option<Record>) {
        let main = Self::main_checkout(path);
        let root = main.as_deref().unwrap_or(path);
        if let Some(record) = self.record(root) {
            return (record.project.clone(), Some(record));
        }
        (
            Project {
                workspace_id: self.project_id(root),
                workspace_name: root
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                provider: Provider::detect(path),
            },
            None,
        )
    }

    fn project_id(&self, root: &Path) -> Uuid {
        let mut projects = self.projects.lock().unwrap();
        let key = root.to_string_lossy();
        if let Some(id) = projects.get(key.as_ref()) {
            return *id;
        }
        // Earlier builds worked it out like this every time, so copies made
        // with them still match.
        let mut digest = Sha256::new();
        digest.update(self.node.id.as_bytes());
        digest.update([0]);
        digest.update(root.as_os_str().as_encoded_bytes());
        let id = Uuid::from_slice(&digest.finalize()[..16]).unwrap();
        projects.insert(key.into_owned(), id);
        if let Err(error) = self.save_projects(&projects) {
            eprintln!("Could not save the project list: {error}");
        }
        id
    }

    fn save_projects(&self, projects: &HashMap<String, Uuid>) -> Result<(), String> {
        private_dir(&self.home)?;
        let temp = self.home.join(format!("{PROJECTS}.tmp"));
        fs::write(
            &temp,
            serde_json::to_vec(projects).map_err(|e| e.to_string())?,
        )
        .map_err(io)?;
        fs::rename(temp, self.home.join(PROJECTS)).map_err(io)
    }

    pub(super) fn identify(&self, value: &mut Value) {
        let rows = if value.is_array() {
            value
        } else {
            &mut value["sessions"]
        };
        let Some(rows) = rows.as_array_mut() else {
            return;
        };
        let mut projects = HashMap::new();
        for row in rows {
            if let Some(cwd) = row["cwd"].as_str() {
                let (project, record) = projects.entry(cwd.to_owned()).or_insert_with(|| {
                    let path = Path::new(cwd);
                    self.project(&path.canonicalize().unwrap_or_else(|_| path.to_owned()))
                });
                if let Some(record) = record {
                    row["environmentId"] = json!(record.environment);
                }
                row["workspaceId"] = json!(project.workspace_id);
                row["workspaceName"] = json!(project.workspace_name);
            }
        }
    }
    pub(super) async fn export(
        self: Arc<Self>,
        from: String,
        command: String,
        args: Value,
    ) -> Response {
        tokio::task::spawn_blocking(move || self.export_blocking(from, &command, args))
            .await
            .map_err(|e| e.to_string())?
    }
    fn export_blocking(self: &Arc<Self>, from: String, command: &str, args: Value) -> Response {
        match command {
            "workspace_export_info" => Ok(json!(self.project(&directory(&args)?).0)),
            "workspace_export_begin" => {
                let path = directory(&args)?;
                let project = self.project(&path).0;
                if json!(project) != args["project"] {
                    return Err("Workspace changed. Try again.".into());
                }
                let dir = tempfile::tempdir().map_err(io)?;
                let output = dir.path().join("snapshot");
                let meta = project
                    .provider
                    .capture(&path, &output, args["have"].as_str())?;
                let size = output.metadata().map_err(io)?.len();
                let token = Uuid::new_v4();
                self.exports.lock().unwrap().insert(
                    token,
                    Export {
                        owner: from,
                        dir,
                        used: Instant::now(),
                    },
                );
                Ok(json!({"token":token,"size":size,"meta":meta}))
            }
            "workspace_export_read" | "workspace_export_end" => {
                let token = decode::<Uuid>(&args["token"])?;
                let mut exports = self.exports.lock().unwrap();
                let entry = exports
                    .get_mut(&token)
                    .filter(|e| e.owner == from)
                    .ok_or("Workspace transfer expired.")?;
                if command == "workspace_export_end" {
                    exports.remove(&token);
                    return Ok(Value::Null);
                }
                entry.used = Instant::now();
                let mut file = fs::File::open(entry.dir.path().join("snapshot")).map_err(io)?;
                drop(exports);
                file.seek(SeekFrom::Start(
                    args["offset"].as_u64().ok_or("Missing offset")?,
                ))
                .map_err(io)?;
                let mut buf = Vec::new();
                file.take(CHUNK as u64).read_to_end(&mut buf).map_err(io)?;
                Ok(encode_blocks(&buf, &args["known"]))
            }
            _ => Err("Unknown workspace request".into()),
        }
    }
    pub(super) fn sweep(&self) {
        self.exports
            .lock()
            .unwrap()
            .retain(|_, entry| entry.used.elapsed() < Duration::from_secs(600));
    }
    fn progress(&self, id: Uuid, text: &str) -> Result<(), String> {
        let mut jobs = self.jobs.lock().unwrap();
        let job = jobs
            .get_mut(&id)
            .ok_or("Workspace preparation cancelled.")?;
        *job = text.to_owned();
        Ok(())
    }
    pub(super) async fn command(self: Arc<Self>, command: &str, args: Value) -> Response {
        if review::handles(command) {
            let command = command.to_owned();
            return tokio::task::spawn_blocking(move || {
                review::command(&command, &args, |args| {
                    let path = readable(args)?;
                    let base = self.project(&path).1.and_then(|record| record.base);
                    Ok((path, base))
                })
            })
            .await
            .map_err(|e| e.to_string())?;
        }
        let id = decode::<Uuid>(&args["id"])?;
        match command {
            "workspace_progress" => Ok(json!(self.jobs.lock().unwrap().get(&id))),
            "workspace_cancel" => {
                self.jobs.lock().unwrap().remove(&id);
                Ok(Value::Null)
            }
            "workspace_prepare" => {
                let source = args["host"].as_str().ok_or("Missing source host")?;
                address(source)?;
                if source == self.node.id {
                    return Err("Choose a different machine.".into());
                }
                self.jobs
                    .lock()
                    .unwrap()
                    .insert(id, "Checking workspace…".into());
                let result = self.prepare(id, source, &args["path"]).await;
                self.jobs.lock().unwrap().remove(&id);
                result
            }
            _ => Err("Unknown workspace action".into()),
        }
    }
    async fn prepare(self: &Arc<Self>, id: Uuid, source: &str, path: &Value) -> Response {
        let info = self
            .node
            .call(
                source.into(),
                "workspace_export_info".into(),
                json!({"path":path}),
            )
            .await?;
        let project = decode::<Project>(&info)?;
        let name = &project.workspace_name;
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
            return Err("Invalid project name".into());
        }
        let provider = project.provider;
        let cache = self
            .home
            .join("cache")
            .join(project.workspace_id.to_string());
        private_dir(cache.parent().unwrap())?;
        self.progress(id, "Checking cached revision…")?;
        let lookup = cache.clone();
        let have = tokio::task::spawn_blocking(move || provider.cached(&lookup))
            .await
            .map_err(|e| e.to_string())?;
        self.progress(id, "Capturing working changes…")?;
        let export = self
            .node
            .call(
                source.into(),
                "workspace_export_begin".into(),
                json!({"project":info,"path":path,"have":have}),
            )
            .await?;
        let token = &export["token"];
        let temp = tempfile::tempdir().map_err(io)?;
        let input = temp.path().join("snapshot");
        let previous = if matches!(provider, Provider::Folder)
            && have.is_some()
            && export["meta"]["reuse"] != true
        {
            tokio::fs::File::open(cache.join("snapshot")).await.ok()
        } else {
            None
        };
        let transfer = self
            .download(
                id,
                source,
                token,
                &input,
                previous,
                export["size"].as_u64().ok_or("Missing snapshot size")?,
            )
            .await;
        let _ = self
            .node
            .call(
                source.into(),
                "workspace_export_end".into(),
                json!({"token":token}),
            )
            .await;
        transfer?;
        self.progress(id, "Preparing independent checkout…")?;
        let _lock = self.install.lock().await;
        self.progress(id, "Creating working directory…")?;
        private_dir(&self.root)?;
        let environment = Uuid::new_v4();
        let parent = self.root.join(environment.to_string());
        fs::create_dir(&parent).map_err(io)?;
        let dest = parent.join(name);
        let record = Record {
            project: project.clone(),
            root: dest.clone(),
            base: export["meta"]["head"].as_str().map(str::to_owned),
            environment,
        };
        let index = self.home.join("environments");
        let install = tokio::task::spawn_blocking(move || {
            let _temp = temp;
            provider.prepare(&cache, &dest, &input, &export["meta"])?;
            private_dir(&index)?;
            let temp = index.join(format!("{environment}.tmp"));
            fs::write(
                &temp,
                serde_json::to_vec(&record).map_err(|e| e.to_string())?,
            )
            .map_err(io)?;
            fs::rename(temp, index.join(format!("{environment}.json"))).map_err(io)?;
            Ok::<_, String>(record)
        })
        .await
        .map_err(|e| e.to_string())?;
        let record = match install {
            Ok(r) => r,
            Err(e) => {
                let _ = fs::remove_dir_all(parent);
                return Err(e);
            }
        };
        let mut result = json!(project);
        result["cwd"] = json!(record.root);
        result["environmentId"] = json!(environment);
        self.records.lock().unwrap().push(record);
        Ok(result)
    }
    async fn download(
        &self,
        id: Uuid,
        source: &str,
        token: &Value,
        input: &Path,
        mut previous: Option<tokio::fs::File>,
        size: u64,
    ) -> Result<(), String> {
        let mut file = tokio::fs::File::create(input).await.map_err(io)?;
        let mut offset = 0;
        while offset < size {
            self.progress(
                id,
                &format!(
                    "Transferring {:.1} / {:.1} MiB",
                    offset as f64 / 1048576.,
                    size as f64 / 1048576.
                ),
            )?;
            let mut cached = Vec::new();
            if let Some(file) = previous.as_mut() {
                file.take(CHUNK as u64)
                    .read_to_end(&mut cached)
                    .await
                    .map_err(io)?;
            }
            let known = fingerprints(&cached);
            let bytes = self
                .node
                .call(
                    source.into(),
                    "workspace_export_read".into(),
                    json!({"token":token,"offset":offset,"known":known}),
                )
                .await?;
            let bytes = decode_blocks(bytes, &cached, (size - offset).min(CHUNK as u64) as usize)?;
            file.write_all(&bytes).await.map_err(io)?;
            offset += bytes.len() as u64;
        }
        file.flush().await.map_err(io)
    }
}

#[cfg(test)]
mod tests;
