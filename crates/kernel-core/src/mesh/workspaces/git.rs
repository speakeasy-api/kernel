//! Each transfer is a Git pack rooted at two temporary commits:
//! HEAD <- staged tree <- working tree. The wrapper commits let Git prune
//! unchanged objects against the receiver's HEAD, even for a dirty checkout.
//! Neither commit is put on a user's branch.
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn git(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .env("PATH", crate::discovery::search_path())
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "gc.auto=0",
        ]);
    cmd
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let result = cmd
        .output()
        .map_err(|e| format!("Could not run Git: {e}"))?;
    if !result.status.success() {
        return Err(format!(
            "Git: {}",
            String::from_utf8_lossy(&result.stderr)
                .trim()
                .chars()
                .take(1024)
                .collect::<String>()
        ));
    }
    String::from_utf8(result.stdout)
        .map(|s| s.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| "Git returned an unsupported path or branch name.".into())
}

fn io_error(error: std::io::Error) -> String {
    format!("Git workspace: {error}")
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(super) fn cached(cache: &Path) -> Option<String> {
    if !cache.join("HEAD").is_file() {
        return None;
    }
    run(git(cache).args(["rev-parse", "--verify", "refs/heads/kernel^{commit}"]))
        .ok()
        .filter(|id| oid(id))
}

pub(super) fn capture(root: &Path, output: &Path, have: Option<&str>) -> Result<Value, String> {
    if !run(git(root).args(["rev-parse", "--show-prefix"]))?.is_empty() {
        return Err("Choose the root of the Git checkout.".into());
    }
    let head = run(git(root).args(["rev-parse", "--verify", "HEAD^{commit}"]))
        .map_err(|_| "The workspace must have an initial Git commit.".to_string())?;
    let branch = run(git(root).args(["symbolic-ref", "--quiet", "HEAD"])).ok();
    if run(git(root).args(["rev-parse", "--is-shallow-repository"]))? == "true" {
        return Err("This Git checkout has incomplete history. Fetch the full history before transferring it.".into());
    }
    let git_path =
        |name| run(git(root).args(["rev-parse", "--git-path", name])).map(|p| root.join(p));
    let scratch = tempfile::tempdir().map_err(io_error)?;
    let index = scratch.path().join("index");
    let objects = scratch.path().join("objects");
    fs::create_dir(&objects).map_err(io_error)?;
    let source_index = git_path("index")?;
    if source_index.try_exists().map_err(io_error)? {
        fs::copy(&source_index, &index).map_err(io_error)?;
    }
    let alternate =
        std::env::join_paths([git_path("objects")?.canonicalize().map_err(io_error)?])
            .map_err(|e| e.to_string())?;
    // Even the temporary blobs and trees stay out of the user's object store.
    let private = || {
        let mut cmd = git(root);
        cmd.env("GIT_INDEX_FILE", &index)
            .env("GIT_OBJECT_DIRECTORY", &objects)
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alternate)
            .args(["-c", "core.splitIndex=false", "-c", "commit.gpgSign=false"]);
        cmd
    };
    let snapshot = |parent: &str, message: &str| {
        let tree = run(private().arg("write-tree"))?;
        run(private()
            .env("GIT_AUTHOR_NAME", "Kernel")
            .env("GIT_COMMITTER_NAME", "Kernel")
            .env("GIT_AUTHOR_EMAIL", "snapshot@localhost")
            .env("GIT_COMMITTER_EMAIL", "snapshot@localhost")
            .args(["commit-tree", &tree, "-p", parent, "-m", message]))
    };
    let staged = snapshot(&head, "Index")?;
    run(private().args(["add", "-A", "--", "."]))?;
    let tip = snapshot(&staged, "Working tree")?;
    if run(git(root).args(["rev-parse", "HEAD"]))? != head
        || run(git(root).args(["symbolic-ref", "--quiet", "HEAD"])).ok() != branch
    {
        return Err("Git HEAD changed during capture. Try again.".into());
    }
    let mut revisions = format!("{tip}\n");
    if let Some(base) = have.filter(|s| oid(s)) {
        if run(private().args(["cat-file", "-t", base])).as_deref() == Ok("commit") {
            revisions.push_str(&format!("^{base}\n"));
        }
    }
    let mut pack = private()
        .args(["pack-objects", "--stdout", "--revs", "--quiet"])
        .stdin(Stdio::piped())
        .stdout(File::create(output).map_err(io_error)?)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(io_error)?;
    let sent = pack.stdin.take().unwrap().write_all(revisions.as_bytes());
    let result = pack.wait_with_output().map_err(io_error)?;
    if !result.status.success() {
        return Err(format!(
            "Git pack failed: {}",
            String::from_utf8_lossy(&result.stderr)
                .trim()
                .chars()
                .take(1024)
                .collect::<String>()
        ));
    }
    sent.map_err(io_error)?;
    Ok(json!({"head": head, "branch": branch, "tip": tip}))
}

fn init(path: &Path, bare: bool, hash_len: usize) -> Result<(), String> {
    let mut cmd = git(path);
    cmd.args(["init", "--quiet", "--template="]);
    if bare {
        cmd.arg("--bare");
    }
    if hash_len == 64 {
        cmd.arg("--object-format=sha256");
    }
    run(&mut cmd)?;
    Ok(())
}

pub(super) fn prepare(cache: &Path, dest: &Path, input: &Path, meta: &Value) -> Result<(), String> {
    let id = |key: &str| {
        meta[key]
            .as_str()
            .filter(|s| oid(s))
            .ok_or_else(|| format!("Invalid Git {key}."))
    };
    let head = id("head")?;
    let tip = id("tip")?;
    if dest.symlink_metadata().is_ok() {
        return Err("Destination already exists.".into());
    }
    fs::create_dir_all(cache).map_err(io_error)?;
    if !cache.join("HEAD").exists() {
        init(cache, true, head.len())?;
    }
    let cache = cache.canonicalize().map_err(io_error)?;
    run(git(&cache)
        .args(["index-pack", "--stdin", "--strict"])
        .stdin(File::open(input).map_err(io_error)?))?;
    if run(git(&cache).args(["rev-parse", "--verify", &format!("{tip}^^")]))? != head {
        return Err("Git snapshot does not match its base revision.".into());
    }
    run(git(&cache).args(["update-ref", "refs/heads/kernel", head]))?;
    // A local fetch copies only the closure of this snapshot: no shared
    // writable refs, alternates, cache remote, or older dirty snapshots.
    fs::create_dir(dest).map_err(io_error)?;
    init(dest, false, head.len())?;
    run(git(dest)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
        ])
        .arg(cache)
        .arg(tip))?;
    if let Some(branch) = meta["branch"].as_str() {
        if !branch.starts_with("refs/heads/") {
            return Err("Invalid Git branch.".into());
        }
        run(git(dest).args(["check-ref-format", branch]))?;
        run(git(dest).args(["symbolic-ref", "HEAD", branch]))?;
        run(git(dest).args(["update-ref", "HEAD", head]))?;
    } else {
        run(git(dest).args(["update-ref", "--no-deref", "HEAD", head]))?;
    }
    run(git(dest).args(["read-tree", "--reset", "-u", tip]))?;
    run(git(dest).args(["read-tree", &format!("{tip}^")]))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use uuid::Uuid;

    fn repository() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("original");
        fs::create_dir_all(&root).unwrap();
        init(&root, false, 40).unwrap();
        fs::write(root.join(".gitignore"), "generated/\n").unwrap();
        fs::write(root.join("edit"), "original").unwrap();
        fs::write(root.join("remove"), "original").unwrap();
        fs::write(
            root.join("binary"),
            (0..4096)
                .flat_map(|_| Uuid::new_v4().into_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        run(git(&root).args(["add", "."])).unwrap();
        commit(&root);
        (dir, root)
    }

    fn commit(root: &Path) {
        run(git(root).args([
            "-c",
            "user.name=Example",
            "-c",
            "user.email=example@localhost",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-qm",
            "test",
        ]))
        .unwrap();
    }

    #[test]
    fn dirty_checkout_is_independent_and_reuses_the_cached_base() {
        let (dir, root) = repository();
        let cache = dir.path().join("cache");
        let dest = dir.path().join("new");
        let pack = dir.path().join("pack");
        fs::create_dir(root.join("generated")).unwrap();
        fs::write(root.join("generated/ignored"), "ignored").unwrap();
        fs::write(root.join("edit"), "staged").unwrap();
        run(git(&root).args(["add", "edit"])).unwrap();
        fs::write(root.join("edit"), "unstaged").unwrap();
        fs::remove_file(root.join("remove")).unwrap();
        fs::write(root.join("new file"), b"\0\xFF").unwrap();
        let old_index = fs::read(root.join(".git/index")).unwrap();
        let meta = capture(&root, &pack, None).unwrap();
        assert_eq!(old_index, fs::read(root.join(".git/index")).unwrap());
        assert!(run(git(&root).args(["cat-file", "-t", meta["tip"].as_str().unwrap()])).is_err());
        prepare(&cache, &dest, &pack, &meta).unwrap();
        assert!(prepare(&cache, &dest, &pack, &meta).is_err());
        assert_eq!(cached(&cache).as_deref(), meta["head"].as_str());
        assert!(!dest.join("generated").exists());
        assert!(!dest.join("remove").exists());
        assert_eq!(fs::read(dest.join("new file")).unwrap(), b"\0\xFF");
        assert_eq!(fs::read(dest.join("edit")).unwrap(), b"unstaged");
        assert_eq!(run(git(&dest).args(["show", ":edit"])).unwrap(), "staged");
        let status = |path: &Path| run(git(path).args(["status", "--porcelain"])).unwrap();
        assert_eq!(status(&root), status(&dest));
        run(git(&dest).args(["worktree", "add", "-b", "another", "../sibling"])).unwrap();
        assert!(!root.join(".git/worktrees").exists());
        fs::write(dest.join("edit"), "agent change").unwrap();
        run(git(&dest).args(["add", "edit"])).unwrap();
        commit(&dest);
        let meta = capture(&dest, &pack, cached(&cache).as_deref()).unwrap();
        assert!(fs::metadata(&pack).unwrap().len() < 8192);
        let review = dir.path().join("review");
        prepare(&cache, &review, &pack, &meta).unwrap();
        fs::remove_dir_all(cache).unwrap();
        assert_eq!(fs::read(review.join("edit")).unwrap(), b"agent change");
        assert_eq!(fs::read(root.join("edit")).unwrap(), b"unstaged");
        assert_eq!(status(&dest), status(&review));
        run(git(&review).args(["fsck", "--full"])).unwrap();
    }

    #[test]
    fn captures_detached_linked_worktree_and_rejects_bad_packs() {
        let (dir, root) = repository();
        let cache = dir.path().join("cache");
        let src = dir.path().join("linked");
        let dest = dir.path().join("dest");
        let pack = dir.path().join("pack");
        run(git(&root).args(["worktree", "add", "--detach", "../linked"])).unwrap();
        fs::write(src.join("edit"), "linked edit").unwrap();
        let meta = capture(&src, &pack, None).unwrap();
        assert!(meta["branch"].is_null());
        prepare(&cache, &dest, &pack, &meta).unwrap();
        assert_eq!(fs::read(dest.join("edit")).unwrap(), b"linked edit");
        assert!(run(git(&dest).args(["symbolic-ref", "-q", "HEAD"])).is_err());
        let invalid = dir.path().join("invalid");
        fs::write(&pack, "corrupt").unwrap();
        assert!(prepare(&cache, &invalid, &pack, &meta).is_err());
        assert!(!invalid.exists());
    }
}
