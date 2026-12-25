//! Read-only, bounded previews. Review never applies a patch or updates a checkout.
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
};

const STATUS_LIMIT: usize = 256 * 1024;
const PATCH_LIMIT: usize = 1024 * 1024;
/// How much of one new file, and of all of them, the first reply carries.
const NEW_FILE_LIMIT: usize = 256 * 1024;
const NEW_FILES_LIMIT: usize = 1024 * 1024;
/// How much is read to tell whether files changed. Others go by size and time.
const STAMP_LIMIT: u64 = 1024 * 1024;
const STAMPS_LIMIT: u64 = 64 * 1024 * 1024;
/// Files that a session remembers as changed before it started.
const START_LIMIT: usize = 200;
/// Sessions whose start is remembered.
const STARTS_LIMIT: usize = 1000;
/// A session that started before the first commit, or before the repository.
const UNBORN: &str = "unborn";
const CANCELLED: &str = "Review cancelled.";

/// A review in progress. Cancelling it ends the Git process that it waits for.
#[derive(Default)]
pub(super) struct Job {
    cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
}

static JOBS: LazyLock<Mutex<HashMap<String, Arc<Job>>>> = LazyLock::new(Default::default);

impl Job {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::SeqCst) {
            Err(CANCELLED.into())
        } else {
            Ok(())
        }
    }
}

/// Whether [`command`] answers this, rather than the workspace transfers.
pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "workspace_review" | "workspace_review_cancel" | "workspace_start"
    )
}

/// Runs on a thread that may block. `base` is where a copied workspace began.
pub(super) fn command(
    name: &str,
    args: &Value,
    root: impl FnOnce(&Value) -> Result<(PathBuf, Option<String>), String>,
) -> Result<Value, String> {
    let id = args["id"].as_str();
    if name == "workspace_review_cancel" {
        let job = id.and_then(|id| JOBS.lock().unwrap().get(id).cloned());
        if let Some(job) = job {
            job.cancel();
        }
        return Ok(Value::Null);
    }
    let (root, base) = root(args)?;
    if name == "workspace_start" && args["start"].is_object() {
        return Start::save(args).map(|_| Value::Null);
    }
    let job = Arc::<Job>::default();
    if let Some(id) = id {
        JOBS.lock().unwrap().insert(id.into(), job.clone());
    }
    let result = if name == "workspace_start" {
        start(&root, &job)
    } else if let Some(file) = args["file"].as_str() {
        one(&root, args, file, &job)
    } else {
        let begun = Start::load(args);
        let start = begun.as_ref().map(|start| start.commit.as_str());
        review(&root, base.as_deref(), start, &job).map(|mut review| {
            // Paths mean something else in another worktree.
            let home = args["home"].as_str().map(Path::new);
            let home = home.and_then(|home| home.canonicalize().ok());
            if let Some(start) = begun.filter(|_| home.is_none_or(|home| home == root)) {
                review["dirty"] = json!(start.dirty);
                review["dirtyMore"] = json!(start.more);
            }
            review
        })
    };
    if let Some(id) = id {
        JOBS.lock().unwrap().remove(id);
    }
    result
}

/// Where a session started. It is kept on the machine that runs the session, so
/// that every device which reviews it sees the same.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Start {
    commit: String,
    /// Files that already differed from that commit, and their content.
    dirty: Map<String, Value>,
    more: bool,
}

impl Start {
    fn path(session: &str, home: &str) -> Result<PathBuf, String> {
        let digest = Sha256::digest(json!([session, home]).to_string());
        let folder = crate::data_dir()?.join("reviews");
        Ok(folder.join(format!("{digest:x}.json")))
    }

    fn save(args: &Value) -> Result<(), String> {
        let (Some(session), Some(home)) = (args["session"].as_str(), args["home"].as_str()) else {
            return Err("Missing session.".into());
        };
        let start: Self =
            serde_json::from_value(args["start"].clone()).map_err(|e| e.to_string())?;
        if start.commit != UNBORN && !oid(&start.commit) || start.dirty.len() > START_LIMIT {
            return Err("Invalid starting revision.".into());
        }
        let path = Self::path(session, home)?;
        // Only the first time counts. Later work belongs to the session.
        if path.exists() {
            return Ok(());
        }
        let folder = path.parent().unwrap();
        super::private_dir(folder)?;
        let bytes = serde_json::to_vec(&start).map_err(|e| e.to_string())?;
        let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.persist(&path).map_err(|e| e.to_string())?;
        Self::prune(folder);
        Ok(())
    }

    /// Forget the oldest sessions.
    fn prune(folder: &Path) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        let mut files: Vec<_> = entries
            .flatten()
            .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
            .collect();
        files.sort();
        let extra = files.len().saturating_sub(STARTS_LIMIT);
        for (_, path) in &files[..extra] {
            let _ = fs::remove_file(path);
        }
    }

    /// Of this session, or of the conversation that it branched off.
    fn load(args: &Value) -> Option<Self> {
        let home = args["home"].as_str()?;
        ["session", "root"].into_iter().find_map(|key| {
            let bytes = fs::read(Self::path(args[key].as_str()?, home).ok()?).ok()?;
            serde_json::from_slice(&bytes).ok()
        })
    }
}

/// Git, unable to run anything the repository configures or to write to it.
struct Git<'a> {
    root: &'a Path,
    job: &'a Job,
    overrides: Vec<String>,
}

impl<'a> Git<'a> {
    fn new(root: &'a Path, job: &'a Job) -> Result<Self, String> {
        let mut git = Self {
            root,
            job,
            overrides: [
                "core.fsmonitor=false",
                "core.hooksPath=/dev/null",
                // `git diff` rewrites the index to refresh it, even without
                // optional locks. Files that were only touched then appear as a
                // header without changes, which viewers leave out.
                "diff.autoRefreshIndex=false",
            ]
            .map(str::to_owned)
            .into(),
        };
        // Git runs clean filters on changed files to compare them. No option
        // turns filters off, so each configured one is replaced by nothing. Git
        // itself lists them, so included and per-worktree files count too.
        let names = ["config", "--name-only", "-z", "--get-regexp", r"^filter\."];
        let (names, truncated, code) = git.output(&names, STATUS_LIMIT)?;
        // One means that there are none. Anything else leaves them unknown.
        if !truncated && !matches!(code, Some(0 | 1)) {
            return Err("Git couldn’t read this repository’s configuration.".into());
        }
        let mut filters: Vec<_> = names
            .split_terminator('\0')
            .filter_map(|name| name.rsplit_once('.').map(|(filter, _)| filter))
            .collect();
        filters.sort_unstable();
        filters.dedup();
        // `-c` ends a name at the first equals sign.
        if truncated || filters.iter().any(|name| name.contains('=')) {
            return Err("Kernel can’t safely turn off this repository’s Git filters, so it doesn’t show its changes.".into());
        }
        for name in filters {
            for setting in ["clean=", "process=", "required=false"] {
                git.overrides.push(format!("{name}.{setting}"));
            }
        }
        Ok(git)
    }

    fn run(&self, args: &[&str], limit: usize) -> Result<(String, bool), String> {
        let (text, truncated, code) = self.output(args, limit)?;
        if !truncated && code != Some(0) {
            return Err("Git couldn't compare this checkout with its starting revision.".into());
        }
        Ok((text, truncated))
    }

    /// What Git printed, whether it was cut, and the exit code.
    fn output(&self, args: &[&str], limit: usize) -> Result<(String, bool, Option<i32>), String> {
        let mut child = Command::new("git")
            .current_dir(self.root)
            .env_clear()
            // Git refuses a configuration with paths like ~/x without a home.
            .envs(std::env::home_dir().map(|home| ("HOME", home)))
            .env("PATH", crate::discovery::search_path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            // Older versions of Git fetch missing objects anyway. Allow no transport.
            .env("GIT_ALLOW_PROTOCOL", "none")
            .arg("--no-optional-locks")
            .args(self.overrides.iter().flat_map(|value| ["-c", value]))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // Git diagnostics can include remote URLs and credentials.
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Couldn't start Git on the session machine.")?;
        let mut bytes = Vec::new();
        let stdout = child.stdout.take().unwrap();
        *self.job.child.lock().unwrap() = Some(child);
        // A cancellation from before the process was there to be ended.
        if self.job.check().is_err() {
            self.job.cancel();
        }
        let read = stdout.take(limit as u64 + 1).read_to_end(&mut bytes);
        let mut child = self.job.child.lock().unwrap().take().unwrap();
        let truncated = bytes.len() > limit;
        if truncated || read.is_err() {
            let _ = child.kill();
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        self.job.check()?;
        read.map_err(|e| e.to_string())?;
        bytes.truncate(limit);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Ok((text, truncated, status.code()))
    }

    /// A read-only `git diff` in a form that settings can't change.
    fn diff(&self, form: &[&str], paths: &[&str], limit: usize) -> Result<(String, bool), String> {
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-relative",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--ignore-submodules=all",
        ];
        args.extend(form);
        args.push("--");
        args.extend(paths);
        self.run(&args, limit)
    }

    fn commit(&self, name: &str) -> Option<String> {
        let name = format!("{name}^{{commit}}");
        self.line(&["rev-parse", "--verify", "--quiet", &name]).ok()
    }

    fn empty_tree(&self) -> Result<String, String> {
        self.line(&["hash-object", "-t", "tree", "--stdin"])
    }

    fn line(&self, args: &[&str]) -> Result<String, String> {
        let (text, _) = self.run(args, STATUS_LIMIT)?;
        Ok(text.trim_end_matches(['\r', '\n']).to_owned())
    }
}

/// The records of `status -z`, the untracked paths relative to `prefix`, and all
/// paths relative to the repository.
fn status_lines(
    records: &str,
    truncated: bool,
    prefix: &str,
) -> (String, Vec<String>, Vec<String>) {
    let mut fields: Vec<_> = records.split('\0').collect();
    // What follows the last separator is empty, or a path that was cut short.
    debug_assert!(truncated || fields.last() == Some(&""));
    fields.pop();
    let mut fields = fields.into_iter();
    let (mut lines, mut untracked, mut paths) = (Vec::new(), Vec::new(), Vec::new());
    while let Some(field) = fields.next() {
        let Some((state, path)) = field.split_at_checked(3) else {
            continue;
        };
        if state == "?? " {
            untracked.push(path.strip_prefix(prefix).unwrap_or(path).to_owned());
        }
        paths.push(path.to_owned());
        // In the index or, for a file added with `add -N`, in the folder.
        if state.contains(['R', 'C']) {
            let from = fields.next().unwrap_or_default();
            lines.push(format!("{state}{from} -> {path}"));
            paths.push(from.to_owned());
        } else {
            lines.push(field.to_owned());
        }
    }
    (lines.join("\n"), untracked, paths)
}

fn oid(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Read a file without following a link or waiting for a pipe.
fn read(path: &Path, limit: usize) -> Option<(Vec<u8>, bool)> {
    let meta = path.symlink_metadata().ok()?;
    if meta.is_symlink() {
        let target = fs::read_link(path).ok()?;
        return Some((target.to_string_lossy().into_owned().into_bytes(), false));
    }
    if !meta.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    Some((bytes, truncated))
}

/// Changes whenever the content of a file does. A large file also changes it by
/// being written again, which is the safe mistake.
fn stamp(path: &Path, budget: &mut u64) -> String {
    let Ok(meta) = path.symlink_metadata() else {
        return "gone".into();
    };
    if meta.is_dir() {
        return "folder".into();
    }
    let size = meta.len();
    #[cfg(unix)]
    let run = {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let run = false;
    let mark = if run { "x" } else { "" };
    if size <= STAMP_LIMIT && size <= *budget {
        if let Some((bytes, false)) = read(path, STAMP_LIMIT as usize) {
            *budget -= size;
            let digest = Sha256::digest(&bytes);
            let hex: String = digest[..10].iter().map(|b| format!("{b:02x}")).collect();
            return hex + mark;
        }
    }
    let time = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |t| t.as_nanos());
    format!("{size}@{time}{mark}")
}

/// Records of `diff --raw --numstat -z`, which lists all files twice: how each
/// changed, then how many lines. A cut list ends with its last whole record.
fn changed(records: &str, truncated: bool) -> Vec<Map<String, Value>> {
    let mut fields: Vec<_> = records.split('\0').collect();
    fields.pop();
    let mut fields = fields.into_iter();
    let mut files: Vec<Map<String, Value>> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    // Files that Git names only because something touched them.
    let mut touched = HashSet::new();
    while let Some(field) = fields.next() {
        if let Some(raw) = field.strip_prefix(':') {
            let parts: Vec<_> = raw.split(' ').collect();
            let [old, new, _, _, status] = parts[..] else {
                continue;
            };
            let status = &status[..status.len().min(1)];
            let Some(mut path) = fields.next() else { break };
            let mut file = Map::new();
            if matches!(status, "R" | "C") {
                let Some(to) = fields.next() else { break };
                file.insert("from".into(), json!(path));
                path = to;
            }
            // A conflict comes with a second record for the file on disk.
            if let Some(&at) = index.get(path) {
                if status == "U" {
                    files[at].insert("status".into(), json!("U"));
                }
                touched.remove(path);
                continue;
            }
            if status == "M" && old == new {
                touched.insert(path.to_owned());
            }
            file.insert("path".into(), json!(path));
            file.insert("status".into(), json!(status));
            index.insert(path.to_owned(), files.len());
            files.push(file);
            continue;
        }
        let mut parts = field.splitn(3, '\t');
        let (Some(added), Some(removed), Some(mut path)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if path.is_empty() {
            fields.next();
            let Some(to) = fields.next() else { break };
            path = to;
        }
        let Some(&at) = index.get(path) else { continue };
        let counts = added.parse::<u64>().ok().zip(removed.parse::<u64>().ok());
        if counts != Some((0, 0)) {
            touched.remove(path);
        }
        match counts {
            Some((added, removed)) => {
                files[at].insert("added".into(), json!(added));
                files[at].insert("removed".into(), json!(removed));
            }
            None => {
                files[at].insert("binary".into(), json!(true));
            }
        }
    }
    // Without the second half, nothing says which files were only touched.
    if !truncated {
        files.retain(|f| !touched.contains(f["path"].as_str().unwrap_or_default()));
    }
    files
}

/// The text of a file that Git doesn't track, for a view of all its lines.
fn new_file(file: &mut Map<String, Value>, path: &Path, limit: usize) -> usize {
    let Some((bytes, truncated)) = read(path, limit) else {
        return 0;
    };
    // Git calls a file binary for the same reason.
    if bytes[..bytes.len().min(8000)].contains(&0) {
        file.insert("binary".into(), json!(true));
        return 0;
    }
    let text = String::from_utf8_lossy(&bytes);
    if truncated {
        file.insert("partial".into(), json!(true));
    } else {
        file.insert("added".into(), json!(text.lines().count()));
        file.insert("removed".into(), json!(0));
    }
    file.insert("content".into(), json!(text));
    bytes.len()
}

fn in_repository(root: &Path) -> bool {
    // A session can start in a folder inside a checkout.
    root.ancestors().any(|dir| dir.join(".git").exists())
}

/// Where the repository is, seen from a folder inside it.
fn top(root: &Path, prefix: &str) -> PathBuf {
    let depth = prefix.split('/').filter(|part| !part.is_empty()).count();
    root.ancestors().nth(depth).unwrap_or(root).to_owned()
}

/// What a session needs to remember to tell its own work from what was there.
fn start(root: &Path, job: &Job) -> Result<Value, String> {
    if !root.is_dir() {
        return Err("The session folder is unavailable.".into());
    }
    if !in_repository(root) {
        return Ok(json!({"commit":UNBORN}));
    }
    let git = Git::new(root, job)?;
    let top = top(root, &git.line(&["rev-parse", "--show-prefix"])?);
    let commit = git.commit("HEAD").unwrap_or_else(|| UNBORN.into());
    let (records, truncated) = git.run(&STATUS, STATUS_LIMIT)?;
    let (_, _, paths) = status_lines(&records, truncated, "");
    let mut budget = STAMPS_LIMIT;
    let mut dirty = Map::new();
    for path in paths.iter().take(START_LIMIT) {
        job.check()?;
        dirty.insert(path.clone(), json!(stamp(&top.join(path), &mut budget)));
    }
    let more = truncated || paths.len() > START_LIMIT;
    Ok(json!({"commit":commit, "dirty":dirty, "more":more}))
}

const STATUS: [&str; 7] = [
    "status",
    "--porcelain=v1",
    "-z",
    "--untracked-files=all",
    "--ignore-submodules=all",
    "--",
    ".",
];

/// One file that the review of everything had no room for.
fn one(root: &Path, args: &Value, file: &str, job: &Job) -> Result<Value, String> {
    let inside = |path: &str| {
        let mut parts = Path::new(path).components();
        !path.is_empty() && parts.all(|part| matches!(part, Component::Normal(_)))
    };
    let from = args["from"].as_str();
    let against = args["against"].as_str().unwrap_or_default();
    if !inside(file) || !from.is_none_or(inside) || !oid(against) {
        return Err("This file can’t be shown.".into());
    }
    if !root.is_dir() || !in_repository(root) {
        return Err("The session folder is unavailable.".into());
    }
    let git = Git::new(root, job)?;
    let path = top(root, &git.line(&["rev-parse", "--show-prefix"])?).join(file);
    let mut reply = Map::new();
    reply.insert("stamp".into(), json!(stamp(&path, &mut { STAMPS_LIMIT })));
    if args["untracked"] == true {
        new_file(&mut reply, &path, PATCH_LIMIT);
    } else {
        let paths: Vec<_> = [Some(file), from]
            .into_iter()
            .flatten()
            .map(|path| format!(":(top,literal){path}"))
            .collect();
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        let form = ["--patch", "--find-renames", against];
        let (patch, truncated) = git.diff(&form, &paths, PATCH_LIMIT)?;
        reply.insert("patch".into(), json!(patch));
        reply.insert("partial".into(), json!(truncated));
    }
    Ok(Value::Object(reply))
}

/// Everything that differs from where the session started, or else from where a
/// copied workspace did, or else from the last commit.
fn review(
    root: &Path,
    base: Option<&str>,
    start: Option<&str>,
    job: &Job,
) -> Result<Value, String> {
    if !root.is_dir() {
        return Err("The session folder is unavailable.".into());
    }
    if !in_repository(root) {
        return Ok(json!({"git":false}));
    }
    for id in base.iter().chain(start.iter().filter(|id| **id != UNBORN)) {
        if !oid(id) {
            return Err("Invalid starting revision.".into());
        }
    }
    let git = Git::new(root, job)?;
    // NUL-separated records preserve spaces, tabs and newlines in paths.
    let worktrees = git
        .run(&["worktree", "list", "--porcelain", "-z"], STATUS_LIMIT)
        .ok()
        .filter(|(_, truncated)| !truncated)
        .map(|(listing, _)| {
            listing
                .split('\0')
                .filter_map(|field| field.strip_prefix("worktree "))
                .filter(|path| Path::new(path).is_dir())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let prefix = git.line(&["rev-parse", "--show-prefix"])?;
    let top = top(root, &prefix);
    let (records, status_truncated) = git.run(&STATUS, STATUS_LIMIT)?;
    let (status, untracked, _) = status_lines(&records, status_truncated, &prefix);
    // `git diff` shows a conflict as an ordinary change.
    let conflicts: HashSet<_> = records
        .split_terminator('\0')
        .filter_map(|field| field.split_at_checked(3))
        .filter(|(state, _)| {
            matches!(
                *state,
                "UU " | "AA " | "DD " | "AU " | "UA " | "DU " | "UD "
            )
        })
        .map(|(_, path)| path)
        .collect();
    let head = git.commit("HEAD");
    // "since" compares with the start itself. "diverged" compares with the last
    // commit that the start and the branch share. "lost" can only use HEAD.
    let (against, since) = match (start.or(base), &head) {
        (Some(UNBORN), _) => (git.empty_tree()?, "since"),
        (Some(id), Some(head)) => match git.commit(id) {
            Some(id) => match git.line(&["merge-base", &id, head]) {
                Ok(shared) if shared == id => (id, "since"),
                Ok(shared) => (shared, "diverged"),
                Err(_) => (head.clone(), "lost"),
            },
            None => (head.clone(), "lost"),
        },
        (Some(_), None) => (git.empty_tree()?, "lost"),
        (None, Some(head)) => (head.clone(), "head"),
        // Before the first commit, everything added so far is new.
        (None, None) => (git.empty_tree()?, "head"),
    };
    job.check()?;
    // What the branch already holds, which `status` no longer mentions.
    let (mut committed, mut commits) = (HashSet::new(), 0);
    if let Some(head) = head.as_ref().filter(|head| **head != against) {
        let form = ["--name-only", "-z", "--no-renames", &against, head];
        let (names, _) = git.diff(&form, &["."], STATUS_LIMIT * 4)?;
        committed = names.split_terminator('\0').map(str::to_owned).collect();
        let range = if start == Some(UNBORN) {
            head.clone()
        } else {
            format!("{against}..{head}")
        };
        let count = git.line(&["rev-list", "--count", &range, "--", "."])?;
        commits = count.parse().unwrap_or(0);
    }
    // Git's diff includes committed, staged and unstaged tracked changes
    // against the same tree.
    let form = ["--raw", "--numstat", "-z", "--find-renames", &against];
    let (list, list_truncated) = git.diff(&form, &["."], STATUS_LIMIT * 4)?;
    let mut changes = changed(&list, list_truncated);
    let form = ["--patch", "--find-renames", &against];
    let (mut patch, patch_truncated) = git.diff(&form, &["."], PATCH_LIMIT)?;
    let files = patch_truncated.then_some(changes.len());
    if patch_truncated {
        // Whole files only. The viewer asks for the others one by one.
        let cut = patch.rfind("\ndiff --git ").map_or(0, |at| at + 1);
        patch.truncate(cut);
    }
    let mut budget = STAMPS_LIMIT;
    let mut room = NEW_FILES_LIMIT;
    let tracked = changes.len();
    for path in &untracked {
        let mut file = Map::new();
        file.insert("path".into(), json!(format!("{prefix}{path}")));
        file.insert("status".into(), json!("A"));
        file.insert("untracked".into(), json!(true));
        changes.push(file);
    }
    for (index, file) in changes.iter_mut().enumerate() {
        job.check()?;
        let name = file["path"].as_str().unwrap_or_default().to_owned();
        let path = top.join(&name);
        file.insert("stamp".into(), json!(stamp(&path, &mut budget)));
        if index >= tracked {
            // Git lists a repository inside this one as a folder.
            if !name.ends_with('/') && room > 0 {
                room -= new_file(file, &path, NEW_FILE_LIMIT.min(room));
                // Better all of it on request than an arbitrary piece now.
                if file.get("partial").is_some() && room == 0 {
                    file.remove("content");
                    file.remove("partial");
                }
            }
        } else {
            if committed.contains(&name) {
                file.insert("committed".into(), json!(true));
            }
            if conflicts.contains(name.as_str()) {
                file.insert("status".into(), json!("U"));
            }
        }
    }
    Ok(json!({
        "git":true, "worktrees":worktrees, "base":base,
        "unborn":head.is_none() && base.is_none(),
        "status":status, "untracked":untracked, "patch":patch, "files":files,
        "truncated": status_truncated || patch_truncated,
        "untrackedTruncated": status_truncated,
        "changes":changes, "changesTruncated":status_truncated || list_truncated,
        "against":against, "since":since, "session":start.is_some(), "commits":commits,
        "root":top, "prefix":prefix,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(root: &Path, base: Option<&str>) -> Result<Value, String> {
        super::review(root, base, None, &Job::default())
    }

    fn since(root: &Path, start: &str) -> Value {
        super::review(root, None, Some(start), &Job::default()).unwrap()
    }

    /// One listed file, by its path in the repository.
    fn file<'a>(result: &'a Value, path: &str) -> &'a Value {
        let files = result["changes"].as_array().unwrap();
        let found = files.iter().find(|f| f["path"] == path);
        found.unwrap_or_else(|| panic!("{path} is not in {files:?}"))
    }

    fn repository() -> (tempfile::TempDir, PathBuf) {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path().canonicalize().unwrap();
        run(&dir, &["init", "-q"]);
        (fixture, dir)
    }

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn text<'a>(result: &'a Value, key: &str) -> &'a str {
        result[key].as_str().unwrap()
    }

    #[test]
    fn compares_to_start_including_commits_and_bounds_large_previews() {
        let (_fixture, dir) = repository();
        fs::write(dir.join("tracked"), "start\n").unwrap();
        run(&dir, &["add", "tracked"]);
        run(&dir, &["commit", "-qm", "initial"]);
        let base = run(&dir, &["rev-parse", "HEAD"]);
        fs::write(dir.join("tracked"), "committed\n").unwrap();
        run(&dir, &["commit", "-qam", "changed"]);
        fs::write(dir.join("new file"), "not for preview").unwrap();
        let result = review(&dir, Some(base.trim())).unwrap();
        assert!(text(&result, "patch").contains("+committed"));
        assert_eq!(result["untracked"], json!(["new file"]));
        assert_eq!(result["status"], "?? new file");
        assert_eq!(result["files"], Value::Null);
        assert_eq!(file(&result, "new file")["content"], "not for preview");
        assert_eq!(file(&result, "tracked")["committed"], true);
        assert!(review(&dir, Some("--stat")).is_err());
        assert_eq!(review(&dir, None).unwrap()["patch"], "");
        fs::write(dir.join("tracked"), "x".repeat(PATCH_LIMIT + 1)).unwrap();
        let result = review(&dir, None).unwrap();
        assert_eq!(result["truncated"], true);
        assert_eq!(result["files"], 1);
        // A file that doesn't fit is listed, and shown when asked for.
        assert_eq!(text(&result, "patch"), "");
        assert_eq!(file(&result, "tracked")["added"], 1);
        let args = json!({"against":result["against"]});
        let one = one(&dir, &args, "tracked", &Job::default()).unwrap();
        assert_eq!(one["partial"], true);
        assert_eq!(text(&one, "patch").len(), PATCH_LIMIT);
    }

    /// cargo test --release -p kernel-core time_400 -- --ignored --nocapture
    #[test]
    #[ignore = "a measurement, not a check"]
    fn time_400_changed_files() {
        let (_fixture, dir) = repository();
        let lines = |file: usize, word: &str| -> String {
            (0..120)
                .map(|line| format!("line {line} of file {file} {word}\n"))
                .collect()
        };
        for file in 0..2000 {
            let folder = dir.join(format!("src/part_{}", file % 40));
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(format!("{file}.rs")), lines(file, "old")).unwrap();
        }
        run(&dir, &["add", "."]);
        run(&dir, &["commit", "-qm", "initial"]);
        for file in 0..300 {
            let path = dir.join(format!("src/part_{}/{file}.rs", file % 40));
            fs::write(path, lines(file, "new")).unwrap();
        }
        for file in 0..100 {
            fs::write(dir.join(format!("new_{file}.rs")), lines(file, "added")).unwrap();
        }
        for _ in 0..7 {
            let start = std::time::Instant::now();
            let result = review(&dir, None).unwrap();
            let took = start.elapsed();
            assert_eq!(result["changes"].as_array().unwrap().len(), 400);
            let bytes = result.to_string().len();
            println!("{:.0} ms, {} KiB", took.as_secs_f64() * 1000., bytes / 1024);
        }
    }

    #[test]
    fn a_rename_that_is_not_staged_keeps_both_paths() {
        let (_fixture, dir) = repository();
        let body: String = (0..30).map(|n| format!("{n}\n")).collect();
        fs::write(dir.join("source.txt"), body).unwrap();
        run(&dir, &["add", "."]);
        run(&dir, &["commit", "-qm", "initial"]);
        fs::rename(dir.join("source.txt"), dir.join("target.txt")).unwrap();
        run(&dir, &["add", "-N", "target.txt"]);
        let begun = start(&dir, &Job::default()).unwrap();
        let mut dirty: Vec<_> = begun["dirty"].as_object().unwrap().keys().collect();
        dirty.sort();
        assert_eq!(dirty, ["source.txt", "target.txt"]);
    }

    #[test]
    fn plain_folders_new_repositories_and_subfolders_can_be_reviewed() {
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(review(plain.path(), None).unwrap()["git"], false);
        assert!(review(&plain.path().join("gone"), None).is_err());

        let (_fixture, dir) = repository();
        let inner = dir.join("inner");
        fs::create_dir(&inner).unwrap();
        fs::write(inner.join("first"), "one\n").unwrap();
        fs::write(dir.join("outside"), "two\n").unwrap();
        run(&dir, &["add", "."]);
        let result = review(&dir, None).unwrap();
        assert_eq!(result["unborn"], true);
        assert!(text(&result, "patch").contains("+one"));
        run(&dir, &["commit", "-qm", "initial"]);

        run(&dir, &["mv", "inner/first", "inner/moved é"]);
        fs::write(inner.join("binary"), b"\0\x01").unwrap();
        run(&dir, &["add", "inner/binary"]);
        fs::write(inner.join("loose"), "").unwrap();
        fs::write(dir.join("outside"), "changed\n").unwrap();
        let result = review(&inner, None).unwrap();
        assert_eq!(result["unborn"], false);
        assert_eq!(result["untracked"], json!(["loose"]));
        let patch = text(&result, "patch");
        assert!(patch.contains("rename from inner/first"), "{patch}");
        assert!(patch.contains("Binary files /dev/null and b/inner/binary differ"));
        assert!(!patch.contains("outside"));
        assert!(text(&result, "status").contains("R  inner/first -> inner/moved é"));
    }

    #[test]
    fn unknown_filters_are_never_ignored() {
        let (_fixture, dir) = repository();
        run(&dir, &["config", "filter.a=b.clean", "cat"]);
        assert!(review(&dir, None).unwrap_err().contains("filters"));
        fs::write(dir.join(".git/config"), "[broken").unwrap();
        assert!(review(&dir, None).is_err());
    }

    #[test]
    fn status_records_survive_odd_paths_and_truncation() {
        let records = " M in/a b\0R  in/new\0in/old\0?? in/line\nbreak\0?? in/cu";
        let (lines, untracked, paths) = status_lines(records, true, "in/");
        assert_eq!(lines, " M in/a b\nR  in/old -> in/new\n?? in/line\nbreak");
        assert_eq!(untracked, ["line\nbreak"]);
        assert_eq!(paths, ["in/a b", "in/new", "in/old", "in/line\nbreak"]);
        assert_eq!(status_lines("", false, ""), (String::new(), vec![], vec![]));
    }

    #[cfg(unix)]
    #[test]
    fn reading_runs_nothing_from_the_repository_and_writes_nothing() {
        const FILES: [&str; 6] = [
            "filtered",
            "processed",
            "converted",
            "included",
            "specific",
            "elsewhere",
        ];
        let (_fixture, dir) = repository();
        let ran = dir.join("ran");
        fs::write(
            dir.join(".gitattributes"),
            "filtered filter=evil\nprocessed filter=evil.two\nconverted diff=evil\n\
             included filter=Included\nspecific filter=worktree\n",
        )
        .unwrap();
        fs::write(dir.join(".git/info/exclude"), "ran\nextra-*\n").unwrap();
        for name in FILES.into_iter().chain(["touched"]) {
            fs::write(dir.join(name), "before\n").unwrap();
        }
        // A submodule has settings of its own.
        let (_library, library) = repository();
        fs::write(library.join(".gitattributes"), "code filter=inner\n").unwrap();
        fs::write(library.join("code"), "before\n").unwrap();
        run(&library, &["add", "."]);
        run(&library, &["commit", "-qm", "initial"]);
        let source = library.display().to_string();
        let allow = "protocol.file.allow=always";
        run(
            &dir,
            &["-c", allow, "submodule", "add", "-q", &source, "module"],
        );
        run(&dir, &["add", "."]);
        run(&dir, &["commit", "-qm", "initial"]);
        // Work that is committed since the start, and a new file.
        let first = run(&dir, &["rev-parse", "HEAD"]);
        fs::write(dir.join("later"), "later\n").unwrap();
        run(&dir, &["add", "later"]);
        run(&dir, &["commit", "-qm", "later", "--", "later"]);
        fs::write(dir.join("loose"), "loose\n").unwrap();
        let program = |name: &str| format!("sh -c 'echo {name} >> \"{}\"; cat'", ran.display());
        for key in [
            "filter.evil.clean",
            "filter.evil.two.process",
            "diff.external",
            "diff.evil.textconv",
            "diff.evil.command",
            "core.fsmonitor",
            "core.pager",
            "core.sshCommand",
            "gpg.program",
        ] {
            run(&dir, &["config", key, &program(key)]);
        }
        run(&dir, &["config", "filter.evil.required", "true"]);
        run(&dir, &["config", "filter.evil.two.required", "true"]);
        run(&dir, &["config", "log.showSignature", "true"]);
        run(&dir, &["config", "color.diff", "always"]);
        run(&dir, &["config", "diff.noprefix", "true"]);
        // Settings that live outside the repository's own file.
        fs::write(dir.join("extra-attributes"), "elsewhere filter=elsewhere\n").unwrap();
        let attributes = dir.join("extra-attributes").display().to_string();
        run(&dir, &["config", "core.attributesFile", &attributes]);
        run(
            &dir,
            &["config", "filter.elsewhere.clean", &program("elsewhere")],
        );
        run(&dir, &["config", "include.path", "~/does-not-exist"]);
        let extra = dir.join("extra-config").display().to_string();
        for (key, name) in [
            ("filter.Included.clean", "included"),
            ("core.fsmonitor", "included fsmonitor"),
        ] {
            run(&dir, &["config", "--file", &extra, key, &program(name)]);
        }
        run(&dir, &["config", "--add", "include.path", &extra]);
        run(&dir, &["config", "extensions.worktreeConfig", "true"]);
        let own = program("worktree");
        run(
            &dir,
            &["config", "--worktree", "filter.worktree.clean", &own],
        );
        let module = dir.join("module");
        for key in ["filter.inner.clean", "core.fsmonitor", "diff.external"] {
            run(&module, &["config", key, &program("submodule")]);
        }
        // As long as before, so Git has to read it, and filter it, to compare.
        fs::write(module.join("code"), "behind\n").unwrap();
        let hook = dir.join(".git/hooks/post-index-change");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(
            &hook,
            format!("#!/bin/sh\necho hook >> '{}'\n", ran.display()),
        )
        .unwrap();
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        for name in FILES {
            fs::write(dir.join(name), "after\n").unwrap();
        }
        // Only its time differs, which tempts Git into refreshing the index.
        let touched = fs::File::options()
            .write(true)
            .open(dir.join("touched"))
            .unwrap();
        touched
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let snapshot = || {
            let mut files = Vec::new();
            let mut folders = vec![dir.join(".git")];
            while let Some(folder) = folders.pop() {
                for entry in fs::read_dir(folder).unwrap() {
                    let entry = entry.unwrap();
                    let meta = entry.metadata().unwrap();
                    if meta.is_dir() {
                        folders.push(entry.path());
                    } else {
                        let time = (meta.mtime(), meta.mtime_nsec());
                        files.push((entry.path(), meta.ino(), meta.len(), time));
                    }
                }
            }
            files.sort();
            files
        };
        let before = snapshot();
        // Setting up may have run some of these. Only the review counts.
        let _ = fs::remove_file(&ran);
        let result = review(&dir, None).unwrap();
        let started = start(&dir, &Job::default()).unwrap();
        let all = since(&dir, first.trim());
        // Compares with an empty tree, which Git must not store to name it.
        let unborn = since(&dir, UNBORN);
        let args = json!({"against":all["against"]});
        let single = one(&dir, &args, "converted", &Job::default()).unwrap();
        let loose = json!({"against":all["against"], "untracked":true});
        let loose = one(&dir, &loose, "loose", &Job::default()).unwrap();
        assert!(!ran.exists(), "{}", fs::read_to_string(&ran).unwrap());
        assert_eq!(before, snapshot());
        assert!(started["dirty"]["filtered"].is_string());
        assert_eq!(all["commits"], 1);
        assert_eq!(unborn["commits"], 2);
        assert_eq!(file(&all, "later")["committed"], true);
        assert!(text(&single, "patch").contains("+after\n"));
        assert_eq!(loose["content"], "loose\n");
        let names = result["changes"].as_array().unwrap();
        assert!(!names.iter().any(|f| f["path"] == "touched"), "{names:?}");
        let patch = text(&result, "patch");
        for name in FILES {
            assert!(patch.contains(&format!("+++ b/{name}\n")), "{patch}");
        }
        assert_eq!(patch.matches("+after\n").count(), FILES.len());
    }

    #[test]
    fn committed_work_stays_in_view_and_a_changed_branch_is_reported() {
        let (_fixture, dir) = repository();
        assert_eq!(start(&dir, &Job::default()).unwrap()["commit"], UNBORN);
        fs::write(dir.join("first"), "one\n").unwrap();
        fs::write(dir.join("mine"), "mine\n").unwrap();
        run(&dir, &["add", "."]);
        run(&dir, &["commit", "-qm", "initial"]);
        // A session that began before the first commit sees everything.
        let result = since(&dir, UNBORN);
        assert_eq!(result["commits"], 1);
        assert_eq!(file(&result, "first")["committed"], true);

        fs::write(dir.join("mine"), "edited\n").unwrap();
        fs::write(dir.join("note"), "note\n").unwrap();
        let begun = start(&dir, &Job::default()).unwrap();
        let commit = text(&begun, "commit").to_owned();
        assert_eq!(begun["more"], false);
        assert_eq!(begun["dirty"].as_object().unwrap().len(), 2);
        fs::write(dir.join("first"), "two\n").unwrap();
        run(&dir, &["commit", "-qm", "work", "--", "first"]);
        let result = since(&dir, &commit);
        assert_eq!(result["since"], "since");
        assert_eq!(file(&result, "first")["committed"], true);
        assert_eq!(file(&result, "mine")["committed"], Value::Null);
        assert!(text(&result, "patch").contains("+two"));
        // Untouched since the start, and later not.
        for name in ["mine", "note"] {
            assert_eq!(file(&result, name)["stamp"], begun["dirty"][name]);
        }
        fs::write(dir.join("note"), "other\n").unwrap();
        let result = since(&dir, &commit);
        assert_ne!(file(&result, "note")["stamp"], begun["dirty"]["note"]);

        run(&dir, &["commit", "-qam", "more"]);
        run(&dir, &["checkout", "-q", "-b", "side", "HEAD~2"]);
        fs::write(dir.join("side"), "side\n").unwrap();
        run(&dir, &["add", "side"]);
        run(&dir, &["commit", "-qm", "side"]);
        let tip = run(&dir, &["rev-parse", "HEAD"]);
        run(&dir, &["checkout", "-q", "-"]);
        let result = since(&dir, tip.trim());
        assert_eq!(result["since"], "diverged");
        assert_eq!(result["against"], commit.as_str());
        assert_eq!(since(&dir, &"0".repeat(40))["since"], "lost");

        run(&dir, &["checkout", "-qf", "side"]);
        fs::write(dir.join("first"), "three\n").unwrap();
        run(&dir, &["commit", "-qam", "clash"]);
        let merge = Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(["merge", "-q", "-"])
            .output();
        assert!(!merge.unwrap().status.success());
        let result = review(&dir, None).unwrap();
        assert_eq!(file(&result, "first")["status"], "U");
    }

    #[test]
    fn new_files_show_their_text_but_never_what_a_link_points_to() {
        let (outside, elsewhere) = repository();
        fs::write(elsewhere.join("secret"), "secret\n").unwrap();
        let (_fixture, dir) = repository();
        fs::write(dir.join("text"), "a\nb").unwrap();
        fs::write(dir.join("empty"), "").unwrap();
        fs::write(dir.join("binary"), b"a\0b").unwrap();
        fs::write(dir.join("large"), "line\n".repeat(NEW_FILE_LIMIT)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(elsewhere.join("secret"), dir.join("link")).unwrap();
        let result = review(&dir, None).unwrap();
        assert_eq!(file(&result, "text")["content"], "a\nb");
        assert_eq!(file(&result, "text")["added"], 2);
        assert_eq!(file(&result, "empty")["added"], 0);
        assert_eq!(file(&result, "binary")["binary"], true);
        assert_eq!(file(&result, "binary")["content"], Value::Null);
        assert_eq!(file(&result, "large")["partial"], true);
        #[cfg(unix)]
        {
            let link = text(file(&result, "link"), "content");
            assert!(link.ends_with("/secret"), "{link}");
        }
        for path in ["../secret", "/etc/hosts", "", "a/../../b"] {
            let args = json!({"against":result["against"], "untracked":true});
            assert!(one(&dir, &args, path, &Job::default()).is_err(), "{path}");
        }
        drop(outside);
    }

    #[test]
    fn lists_conflicts_renames_and_modes_once() {
        let zero = "0".repeat(40);
        let records = format!(
            ":000000 000000 {zero} {zero} U\0both\0:100644 100644 {zero} {zero} M\0both\0\
             :100644 100644 {zero} {zero} M\0touched\0:100644 100755 {zero} {zero} M\0mode\0\
             :100644 100644 {zero} {zero} R090\0old\0new\0:100644 100644 {zero} {zero} M\0logo\0\
             3\t1\tboth\x000\t0\tmode\x002\t0\t\0old\0new\0-\t-\tlogo\0"
        );
        let files = changed(&records, false);
        let names: Vec<_> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert_eq!(names, ["both", "mode", "new", "logo"]);
        assert_eq!(
            (&files[0]["status"], &files[0]["added"]),
            (&json!("U"), &json!(3))
        );
        assert_eq!(files[2]["from"], "old");
        assert_eq!(files[3]["binary"], true);
        for end in 0..records.len() {
            changed(&records[..end], true);
        }
    }

    #[test]
    fn a_cancelled_review_stops_before_it_reads_more() {
        let (_fixture, dir) = repository();
        let job = Job::default();
        job.cancel();
        let result = super::review(&dir, None, None, &job);
        assert_eq!(result.unwrap_err(), CANCELLED);
        let none = |_: &Value| -> Result<(PathBuf, Option<String>), String> { unreachable!() };
        let args = json!({"id":"gone"});
        assert!(command("workspace_review_cancel", &args, none).is_ok());
    }

    #[test]
    fn the_start_of_a_session_is_kept_once_and_found_by_its_branches() {
        let (_fixture, dir) = repository();
        fs::write(dir.join("a"), "a\n").unwrap();
        run(&dir, &["add", "."]);
        run(&dir, &["commit", "-qm", "initial"]);
        fs::write(dir.join("a"), "mine\n").unwrap();
        let call = |name: &str, args: &Value| {
            command(name, args, |args| {
                Ok((PathBuf::from(args["path"].as_str().unwrap()), None))
            })
        };
        let begun = call("workspace_start", &json!({"path":dir})).unwrap();
        // The folder is new for each test, so the session can't be known yet.
        let mut args = json!({"path":dir, "home":dir, "session":"one"});
        assert_eq!(call("workspace_review", &args).unwrap()["since"], "head");
        args["start"] = begun.clone();
        call("workspace_start", &args).unwrap();
        run(&dir, &["commit", "-qam", "work"]);
        args["start"] = call("workspace_start", &json!({"path":dir})).unwrap();
        call("workspace_start", &args).unwrap();
        let branch = json!({"path":dir, "home":dir, "session":"two", "root":"one"});
        let result = call("workspace_review", &branch).unwrap();
        assert_eq!(result["against"], begun["commit"]);
        assert_eq!(result["session"], true);
        assert_eq!(result["dirty"], begun["dirty"]);
        assert_eq!(file(&result, "a")["stamp"], begun["dirty"]["a"]);
        args["start"] = json!({"commit":"--output=x"});
        assert!(call("workspace_start", &args).is_err());
    }
}
