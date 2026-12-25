//! A batch stays private to the host and survives reconnects. Never use a
//! sender-supplied path, even for the session directory.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn directory(root: &Path, id: &str) -> PathBuf {
    root.join("attachments")
        .join(format!("{:x}", Sha256::digest(id.as_bytes())))
}

pub(super) fn remove(root: &Path, id: &str) -> Result<(), String> {
    match fs::remove_dir_all(directory(root, id)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not remove session attachments: {e}")),
    }
}

pub(super) fn stage(root: &Path, mut args: Value) -> Result<Value, String> {
    let field = match args["method"].as_str() {
        Some("session/prompt" | "kernel/steer") => "prompt",
        Some("session/inject") => "content",
        _ => return Err("Expected a prompt with attachments".into()),
    };
    let id = args["params"]["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing session ID")?;
    let dir = directory(root, id);
    let blocks = args["params"][field]
        .as_array_mut()
        .ok_or("Missing prompt")?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let batch = builder.tempdir_in(dir).map_err(|e| e.to_string())?;
    let mut total = 0;
    let mut files = 0;
    for block in blocks {
        let Some(data) = block["data"].as_str() else {
            continue;
        };
        if data.len() > (10usize * 1024 * 1024).div_ceil(3) * 4 {
            return Err("Files larger than 10 MiB cannot be attached.".into());
        }
        let bytes = STANDARD
            .decode(data)
            .map_err(|_| "Invalid attachment data")?;
        total += bytes.len();
        if bytes.len() > 10 * 1024 * 1024 || total > 20 * 1024 * 1024 {
            return Err("Attachment size limit exceeded".into());
        }
        if block["type"] != "resource_link" {
            continue;
        }
        files += 1;
        if files > 8 {
            return Err("Too many attachments".into());
        }
        let name = block["name"]
            .as_str()
            .filter(|n| !matches!(*n, "" | "." | "..") && !n.contains(['/', '\\', ':', '\0']))
            .ok_or("Invalid attachment name")?;
        let folder = batch.path().join(files.to_string());
        fs::create_dir(&folder).map_err(|e| e.to_string())?;
        let path = folder.join(name);
        fs::write(&path, bytes).map_err(|e| format!("Cannot save {name}: {e}"))?;
        let uri = crate::file_uri(path.to_str().ok_or("Invalid attachment path")?);
        *block = json!({"type":"resource_link", "name":name, "uri":uri});
    }
    if files == 0 {
        return Err("Missing file attachments".into());
    }
    // On validation or I/O failure TempDir removes the entire partial batch.
    let _ = batch.keep();
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steering_preserves_media_and_isolates_duplicate_names_until_deletion() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let id = "../session";
        let file = json!({"type":"resource_link","name":"a #.log","data":"AP8D"});
        let image = json!({"type":"image","data":"YWJj","mimeType":"image/png"});
        let args = json!({"method":"session/inject","params":{"sessionId":id,"content":[file,file,image]}});
        assert!(crate::has_uploads(&args));
        let sent = stage(root, args).unwrap();
        assert!(!crate::has_uploads(&sent));
        let blocks = &sent["params"]["content"];
        assert_eq!(blocks[2], image);
        let dir = directory(root, id);
        let batch = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        for i in 0..2 {
            let path = batch.join((i + 1).to_string()).join("a #.log");
            assert_eq!(fs::read(&path).unwrap(), [0, 255, 3]);
            assert_eq!(blocks[i]["uri"], crate::file_uri(path.to_str().unwrap()));
            assert!(blocks[i].get("data").is_none());
        }
        remove(root, "another").unwrap();
        assert!(batch.exists());
        remove(root, id).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn invalid_batch_leaves_no_partial_files() {
        let tmp = tempfile::tempdir().unwrap();
        let good = json!({"type":"resource_link","name":"ok","data":"YQ=="});
        for (name, data) in [("../escape", "YQ=="), ("/absolute", "YQ=="), ("bad", "???")] {
            let bad = json!({"type":"resource_link","name":name,"data":data});
            let args =
                json!({"method":"session/prompt","params":{"sessionId":"s","prompt":[good,bad]}});
            assert!(stage(tmp.path(), args).is_err());
            assert_eq!(fs::read_dir(directory(tmp.path(), "s")).unwrap().count(), 0);
        }
    }
}
