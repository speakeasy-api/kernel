//! Native folder snapshots. No project-specific exclusions or VCS assumptions.
//! An archive starts with its hex SHA-256, then newline-delimited JSON entries
//! interleaved with each file's exact byte length. A cache hit sends just the hash.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
    path::{Component, Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
enum Entry {
    Directory(PathBuf),
    File(PathBuf, u64, u32),
    Link(PathBuf, PathBuf),
}

fn validate_root(root: &Path) -> io::Result<()> {
    let system = matches!(
        root.to_str(),
        Some(
            "/Applications"
                | "/Library"
                | "/System"
                | "/Volumes"
                | "/Users"
                | "/bin"
                | "/boot"
                | "/dev"
                | "/etc"
                | "/home"
                | "/opt"
                | "/private"
                | "/private/etc"
                | "/private/tmp"
                | "/private/var"
                | "/proc"
                | "/root"
                | "/run"
                | "/sbin"
                | "/sys"
                | "/tmp"
                | "/usr"
                | "/var"
        )
    );
    let home = std::env::home_dir().and_then(|p| p.canonicalize().ok());
    if !root.is_dir()
        || root.parent().is_none()
        || home.is_some_and(|p| p.starts_with(root))
        || system
    {
        return Err(io::Error::other(
            "Choose a project folder, not a home or system directory.",
        ));
    }
    Ok(())
}

// Leading .. components can climb to the root, but never beyond it. After
// following a link we cannot safely infer how deep the target is anymore.
fn validate_link(path: &Path, target: &Path) -> io::Result<()> {
    let mut depth = path.components().count().saturating_sub(1);
    for part in target.components() {
        match part {
            Component::ParentDir if depth > 0 => depth -= 1,
            Component::Normal(_) => depth = 0,
            Component::CurDir => (),
            _ => {
                return Err(io::Error::other(format!(
                    "Unsafe workspace link: {}",
                    path.display()
                )))
            }
        }
    }
    Ok(())
}

fn archive(root: &Path, dir: &Path, out: &mut impl Write) -> io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let relative = path.strip_prefix(root).unwrap().to_owned();
        let metadata = entry.metadata()?;
        let record = if metadata.is_dir() {
            Entry::Directory(relative)
        } else if metadata.is_symlink() {
            let target = fs::read_link(&path)?;
            validate_link(&relative, &target)?;
            Entry::Link(relative, target)
        } else if metadata.is_file() {
            #[cfg(unix)]
            let mode = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o777;
            #[cfg(not(unix))]
            let mode = 0;
            Entry::File(relative, metadata.len(), mode)
        } else {
            return Err(io::Error::other(format!(
                "Unsupported workspace entry: {}",
                relative.display()
            )));
        };
        serde_json::to_writer(&mut *out, &record)?;
        out.write_all(b"\n")?;
        match record {
            Entry::Directory(_) => archive(root, &path, out)?,
            Entry::File(_, len, _) => {
                let mut options = File::options();
                options.read(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
                let mut file = options.open(&path)?;
                if io::copy(&mut file, out)? != len
                    || file.metadata()?.modified()? != metadata.modified()?
                {
                    return Err(io::Error::other(format!(
                        "{} changed while copying. Try again.",
                        path.display()
                    )));
                }
            }
            Entry::Link(_, _) => (),
        }
    }
    Ok(())
}

// Hash bytes as they are written, without rereading the temporary snapshot.
struct SnapshotWriter<'a> {
    file: &'a mut File,
    hash: Sha256,
}

impl Write for SnapshotWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn capture_folder(root: &Path, output: &Path, have: Option<&str>) -> io::Result<Value> {
    let root = root.canonicalize()?;
    validate_root(&root)?;
    if output
        .parent()
        .ok_or_else(|| io::Error::other("Missing transfer folder"))?
        .canonicalize()?
        .starts_with(&root)
    {
        return Err(io::Error::other(
            "The project contains Kernel's transfer folder.",
        ));
    }
    let mut file = File::create_new(output)?;
    if let Some(have) = have {
        // On a repeat launch the sender needs no additional disk space.
        let mut hash = Sha256::new();
        archive(&root, &root, &mut hash)?;
        let head = format!("{:x}", hash.finalize());
        if have == head {
            file.write_all(head.as_bytes())?;
            return Ok(json!({"head": head, "reuse": true}));
        }
    }
    file.write_all(&[0; 64])?;
    let mut writer = BufWriter::new(SnapshotWriter {
        file: &mut file,
        hash: Sha256::new(),
    });
    archive(&root, &root, &mut writer)?;
    let hash = writer.into_inner().map_err(|e| e.into_error())?.hash;
    let head = format!("{:x}", hash.finalize());
    file.rewind()?;
    file.write_all(head.as_bytes())?;
    Ok(json!({"head": head, "reuse": false}))
}

pub(super) fn capture(root: &Path, output: &Path, have: Option<&str>) -> Result<Value, String> {
    capture_folder(root, output, have).map_err(|e| e.to_string())
}

pub(super) fn cached(cache: &Path) -> Option<String> {
    let mut hash = [0; 64];
    File::open(cache.join("snapshot"))
        .ok()?
        .read_exact(&mut hash)
        .ok()?;
    hash.iter()
        .all(u8::is_ascii_hexdigit)
        .then(|| String::from_utf8_lossy(&hash).into_owned())
}

fn unpack(file: File, dest: &Path) -> io::Result<()> {
    let mut reader = BufReader::new(file);
    let mut header = Vec::new();
    loop {
        header.clear();
        if reader.by_ref().take(65536).read_until(b'\n', &mut header)? == 0 {
            return Ok(());
        }
        if header.last() != Some(&b'\n') {
            return Err(io::Error::other("Invalid snapshot entry"));
        }
        let entry: Entry = serde_json::from_slice(&header)?;
        let relative = match &entry {
            Entry::Directory(p) | Entry::File(p, ..) | Entry::Link(p, _) => p,
        };
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(io::Error::other("Invalid snapshot path"));
        }
        // Never follow an archive-created symlink, even in a grandparent.
        let mut path = dest.to_owned();
        for part in relative.components() {
            if !path.symlink_metadata()?.is_dir() {
                return Err(io::Error::other("Unsafe snapshot parent"));
            }
            path.push(part);
        }
        match entry {
            Entry::Directory(_) => fs::create_dir(path)?,
            Entry::Link(name, target) => {
                validate_link(&name, &target)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, path)?;
                #[cfg(not(unix))]
                return Err(io::Error::other("Links require a Unix destination"));
            }
            Entry::File(_, size, mode) => {
                let mut file = File::create_new(path)?;
                if io::copy(&mut reader.by_ref().take(size), &mut file)? != size {
                    return Err(io::Error::other("Incomplete snapshot file"));
                }
                #[cfg(unix)]
                file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode & 0o777))?;
                #[cfg(not(unix))]
                let _ = mode;
            }
        }
    }
}

fn prepare_folder(cache: &Path, dest: &Path, input: &Path, meta: &Value) -> io::Result<()> {
    let reuse = meta["reuse"] == true;
    let snapshot = cache.join("snapshot");
    let mut file = File::open(if reuse { &snapshot } else { input })?;
    let mut hash = [0; 64];
    file.read_exact(&mut hash)?;
    let mut digest = Sha256::new();
    io::copy(&mut file, &mut digest)?;
    let head = format!("{:x}", digest.finalize());
    if head.as_bytes() != hash || meta["head"] != head {
        if reuse && head.as_bytes() != hash {
            // A corrupt cached archive must not force every retry to reuse it.
            let _ = fs::remove_file(&snapshot);
        }
        return Err(io::Error::other(
            "Folder snapshot does not match the requested revision.",
        ));
    }
    file.seek(io::SeekFrom::Start(64))?;
    fs::create_dir(dest)?;
    if let Err(error) = unpack(file, dest) {
        let _ = fs::remove_dir_all(dest);
        return Err(error);
    }
    // Cache publication is best-effort. Never edit the previous snapshot
    // in place: another session may already be reading it.
    if !reuse && fs::create_dir_all(cache).is_ok() {
        let tmp = cache.join(uuid::Uuid::new_v4().to_string());
        if fs::copy(input, &tmp)
            .and_then(|_| fs::rename(&tmp, snapshot))
            .is_err()
        {
            let _ = fs::remove_file(tmp);
        }
    }
    Ok(())
}

pub(super) fn prepare(cache: &Path, dest: &Path, input: &Path, meta: &Value) -> Result<(), String> {
    prepare_folder(cache, dest, input, meta).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_snapshots_are_independent_and_repeat_transfers_reuse_cached_content() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path();
        let root = tmp.join("src");
        let cache = tmp.join("cache");
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join(".hidden"), [0, 255, b'\n']).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../.hidden", root.join("empty/link")).unwrap();
        let first = tmp.join("first");
        let full = tmp.join("full");
        let meta = capture(&root, &full, None).unwrap();
        prepare(&cache, &first, &full, &meta).unwrap();
        assert!(first.join("empty").is_dir());
        #[cfg(unix)]
        assert_eq!(fs::read(first.join("empty/link")).unwrap(), [0, 255, b'\n']);
        fs::write(first.join(".hidden"), b"edited").unwrap();
        let short = tmp.join("short");
        let hit = capture(&root, &short, cached(&cache).as_deref()).unwrap();
        assert_eq!(hit["reuse"], true);
        assert_eq!(short.metadata().unwrap().len(), 64);
        assert!(prepare(&cache, &first, &short, &hit).is_err());
        assert_eq!(fs::read(first.join(".hidden")).unwrap(), b"edited");
        let second = tmp.join("second");
        prepare(&cache, &second, &short, &hit).unwrap();
        assert_eq!(fs::read(second.join(".hidden")).unwrap(), [0, 255, b'\n']);
        fs::write(root.join(".hidden"), b"updated").unwrap();
        let changed = capture(&root, &tmp.join("changed"), cached(&cache).as_deref()).unwrap();
        assert_eq!(changed["reuse"], false);
        assert_ne!(changed["head"], meta["head"]);
    }

    #[test]
    fn refuses_system_roots_and_escaping_paths_even_with_a_valid_digest() {
        assert!(validate_root(Path::new("/")).is_err());
        assert!(validate_root(&std::env::home_dir().unwrap().canonicalize().unwrap()).is_err());
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path();
        let input = tmp.join("transfer");
        let dest = tmp.join("checkout");
        for data in [
            "{\"Directory\":\"../escape\"}\n",
            "{\"Link\":[\"link\",\"../escape\"]}\n",
            "{\"Link\":[\"link\",\".\"]}\n{\"Directory\":\"link/escape\"}\n",
            "{\"File\":[\"truncated\",5,420]}\nx",
        ] {
            let head = format!("{:x}", Sha256::digest(data.as_bytes()));
            fs::write(&input, format!("{head}{data}")).unwrap();
            assert!(prepare(&tmp.join("cache"), &dest, &input, &json!({"head":head})).is_err());
            assert!(!dest.exists());
            assert!(!tmp.join("escape").exists());
        }
    }
}
