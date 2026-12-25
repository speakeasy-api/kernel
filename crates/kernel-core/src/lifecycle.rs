//! Best-effort session diagnostics. Never log ACP bodies, command lines or stderr.
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::{mpsc, OnceLock},
    time::SystemTime,
};

const LIMIT: u64 = 2 * 1024 * 1024;

pub(crate) fn record(mut event: Value) {
    if cfg!(test) {
        return;
    }
    // Session callbacks can hold the registry lock. Neither disk I/O nor a
    // stalled log consumer should delay a prompt, cancellation or reconnect.
    static LOG: OnceLock<mpsc::SyncSender<Value>> = OnceLock::new();
    let tx = LOG.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(256);
        let _ = std::thread::Builder::new()
            .name("session-log".into())
            .spawn(move || {
                let Ok(dir) = crate::data_dir() else { return };
                if fs::create_dir_all(&dir).is_err() {
                    return;
                }
                for event in rx {
                    let _ = append(&dir, event);
                }
            });
        tx
    });
    event["atMs"] = (SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64)
        .into();
    event["hostPid"] = std::process::id().into();
    let _ = tx.try_send(event);
}

fn append(dir: &Path, event: Value) -> io::Result<()> {
    let path = dir.join("session-lifecycle.jsonl");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= LIMIT) {
        fs::rename(&path, dir.join("session-lifecycle.previous.jsonl"))?;
    }
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut line = serde_json::to_vec(&event)?;
    line.push(b'\n');
    options
        .create(true)
        .append(true)
        .open(path)?
        .write_all(&line)
}

#[test]
fn rotates_whole_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-lifecycle.jsonl");
    fs::File::create(&path).unwrap().set_len(LIMIT).unwrap();
    append(dir.path(), serde_json::json!({"event":"exit"})).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "{\"event\":\"exit\"}\n");
    assert!(dir.path().join("session-lifecycle.previous.jsonl").exists());
}
