//! Kernel exchanges logical workspace IDs, never the originating host's paths.
//! Syncthing owns the authoritative folder registry and block/version index.
use super::super::wire::address;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Offer {
    pub device: String,
    pub folders: Vec<Folder>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Folder {
    pub id: Uuid,
    pub name: String,
    pub sequence: u64,
}

pub(super) fn label(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err("Choose a workspace name of 1–128 characters.".into());
    }
    Ok(name.to_owned())
}

impl Folder {
    fn basename(&self) -> String {
        let prefix: String = self
            .name
            .chars()
            .filter(|c| c.is_alphanumeric() || "-_ ".contains(*c))
            .take(40)
            .collect();
        format!("{}-{}", prefix.trim(), &self.id.simple().to_string()[..12])
    }
}

pub(super) fn validate_source(
    path: &Path,
    storage: &Path,
    replicas: &Path,
    config: &Value,
) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("Choose an absolute directory path.".into());
    }
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    let overlaps = |other: &Path| {
        let real = other.canonicalize().unwrap_or_else(|_| other.to_owned());
        real.starts_with(&path) || path.starts_with(real)
    };
    if !path.is_dir()
        || path.parent().is_none()
        || path.to_str().is_none()
        || overlaps(storage)
        || overlaps(replicas)
        || std::env::home_dir().is_some_and(|home| home.starts_with(&path))
    {
        return Err(
            "Choose a project directory outside Kernel's storage and replica folders.".into(),
        );
    }
    if folders(config)?
        .iter()
        .filter_map(|f| f["path"].as_str())
        .any(|p| overlaps(Path::new(p)))
    {
        return Err("This directory overlaps an existing shared workspace.".into());
    }
    if path.join(".stversions").symlink_metadata().is_ok() {
        return Err("Choose a directory without a pre-existing .stversions folder.".into());
    }
    if path
        .ancestors()
        .any(|p| p.join(".stfolder").symlink_metadata().is_ok())
    {
        return Err("This directory is already inside a Syncthing folder.".into());
    }
    Ok(path)
}

pub(super) fn folders(config: &Value) -> Result<&[Value], String> {
    config["folders"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "Invalid workspace configuration.".into())
}

pub(super) fn register(
    config: &mut Value,
    id: Uuid,
    name: &str,
    path: &Path,
) -> Result<(), String> {
    let mut folder = config["defaults"]["folder"].clone();
    if !folder.is_object() {
        return Err("Missing folder defaults.".into());
    }
    folder["id"] = json!(id.to_string());
    folder["label"] = json!(label(name)?);
    folder["path"] = json!(path.to_str().ok_or("Unsupported folder path")?);
    folder["type"] = json!("sendreceive");
    folder["devices"] = config["devices"]
        .as_array()
        .ok_or("Missing sync devices")?
        .iter()
        .map(|d| json!({"deviceID":d["deviceID"]}))
        .collect();
    folder["fsWatcherEnabled"] = json!(true);
    folder["fsWatcherDelayS"] = json!(1);
    folder["rescanIntervalS"] = json!(300);
    folder["hashers"] = json!(2);
    folder["maxConflicts"] = json!(-1);
    folder["minDiskFree"] = json!({"value":5,"unit":"%"});
    // Keep remote overwrites/deletions out of the live tree. This isn't a backup
    // of local edits and it doesn't replace application-aware database snapshots.
    folder["versioning"] = retention(1);
    config["folders"]
        .as_array_mut()
        .ok_or("Missing sync folders")?
        .push(folder);
    Ok(())
}

pub(super) fn add_device(config: &mut Value, ip: &str, device: &str) -> Result<bool, String> {
    address(ip)?;
    if device.len() != 63
        || !device
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("Invalid sync device ID.".into());
    }
    let addresses = json!([format!("tcp://{ip}:47633")]);
    let mut new = config["defaults"]["device"].clone();
    let devices = config["devices"]
        .as_array_mut()
        .ok_or("Missing sync devices")?;
    if let Some(entry) = devices.iter_mut().find(|d| d["deviceID"] == device) {
        if entry["addresses"] == addresses {
            return Ok(false);
        }
        entry["addresses"] = addresses;
    } else {
        if !new.is_object() {
            return Err("Missing device defaults.".into());
        }
        new["deviceID"] = json!(device);
        new["addresses"] = addresses;
        new["name"] = json!(ip);
        devices.push(new);
        for f in config["folders"]
            .as_array_mut()
            .ok_or("Missing workspace list")?
        {
            f["devices"]
                .as_array_mut()
                .ok_or("Missing folder devices")?
                .push(json!({"deviceID":device}));
        }
    }
    Ok(true)
}

/// Never attach to pre-existing content, including a symlink or a colliding
/// directory left behind by a previous enrollment. Preserve it and choose anew.
pub(super) fn destination(root: &Path, folder: &Folder) -> Result<PathBuf, String> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if !root.exists() {
        builder.create(root).map_err(|e| e.to_string())?;
    }
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) || root.join(".stfolder").exists() {
        return Err("Expected a local Kernel Workspaces directory.".into());
    }
    let path = root.join(folder.basename());
    match builder.create(&path) {
        Ok(()) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let path = root.join(Uuid::new_v4().to_string());
            builder.create(&path).map_err(|e| e.to_string())?;
            Ok(path)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn retention(days: u64) -> Value {
    json!({
        "type": if days == 0 { "" } else { "trashcan" },
        "params": {"cleanoutDays":days.to_string()},
        "cleanupIntervalS":3600, "fsType":"basic", "fsPath":""
    })
}

pub(super) fn set_limits(config: &mut Value, args: &Value) -> Result<(), String> {
    let setting = |name: &str, min: u64, max: u64| {
        args[name]
            .as_u64()
            .filter(|v| (min..=max).contains(v))
            .ok_or_else(|| format!("Choose a whole number from {min} to {max} for {name}."))
    };
    let reserve = setting("reserve", 1, 90)?;
    let days = setting("days", 0, 365)?;
    let upload = setting("upload", 0, 10_000_000)?;
    let download = setting("download", 0, 10_000_000)?;
    let id = args["id"].as_str().ok_or("Missing workspace ID")?;
    let folder = config["folders"]
        .as_array_mut()
        .and_then(|folders| folders.iter_mut().find(|f| f["id"] == id))
        .ok_or("Workspace not found.")?;
    folder["minDiskFree"] = json!({"value":reserve,"unit":"%"});
    folder["versioning"] = retention(days);
    config["options"]["maxSendKbps"] = json!(upload);
    config["options"]["maxRecvKbps"] = json!(download);
    config["options"]["limitBandwidthInLan"] = json!(true);
    Ok(())
}
