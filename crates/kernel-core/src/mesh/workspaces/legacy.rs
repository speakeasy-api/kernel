//! Retire the detached service from earlier builds without touching any replicas.
#[cfg(unix)]
pub(super) async fn stop(home: &std::path::Path) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::time::Duration;
    use tokio::net::UnixStream;
    let profile = home.join("syncthing-v2");
    if !profile.exists() {
        return Ok(());
    }
    let digest = Sha256::digest(profile.as_os_str().as_encoded_bytes());
    let dir = format!("/tmp/kernel-workspaces-{digest:x}");
    let socket = format!("{dir}/api");
    if !std::path::Path::new(&socket).exists() {
        return Ok(());
    }
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("Expected a private workspace service directory.".into());
    }
    if let Err(e) = UnixStream::connect(&socket).await {
        if matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
        ) {
            return Ok(());
        }
        return Err(e.to_string());
    }
    let config = std::fs::read_to_string(profile.join("config.xml")).map_err(|e| e.to_string())?;
    let key = config
        .split_once("<apikey>")
        .and_then(|(_, tail)| tail.split_once("</apikey>"))
        .ok_or("Invalid legacy workspace profile.")?
        .0;
    let client = reqwest::Client::builder()
        .unix_socket(std::path::PathBuf::from(&socket))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let _ = client
        .post("http://localhost/rest/system/shutdown")
        .header("x-api-key", key)
        .send()
        .await;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if UnixStream::connect(&socket).await.is_err() {
            return Ok(());
        }
    }
    Err("Could not stop legacy folder synchronization.".into())
}
#[cfg(not(unix))]
pub(super) async fn stop(_: &std::path::Path) -> Result<(), String> {
    Ok(())
}
