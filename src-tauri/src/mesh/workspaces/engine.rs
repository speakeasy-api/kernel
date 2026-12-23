//! Kernel owns a separate Syncthing profile per mesh. The GUI/API never binds TCP;
//! only the data listener is reachable over Tailscale. Closing the UI does not
//! stop replication. Leaving the mesh explicitly shuts down this profile.
use reqwest::{Client, Method};
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::time::sleep;

pub(super) struct Engine {
    client: Client,
}

impl Engine {
    #[cfg(not(unix))]
    pub(super) async fn start(_home: &Path, _ip: &str) -> Result<Self, String> {
        Err("Workspace hosting requires macOS or Linux.".into())
    }

    #[cfg(unix)]
    pub(super) async fn start(home: &Path, ip: &str) -> Result<Self, String> {
        let addr = std::net::SocketAddrV4::new(super::super::wire::address(ip)?, 47633);
        Self::start_on(home, addr).await
    }

    #[cfg(unix)]
    async fn start_on(home: &Path, addr: std::net::SocketAddrV4) -> Result<Self, String> {
        let listener = format!("tcp://{addr}");
        let profile = home.join("syncthing-v2");
        let engine = unix::open(&profile, Some(&listener))?;
        if !engine.running().await {
            let mut process = unix::launch(&profile)?;
            let mut ready = false;
            for _ in 0..100 {
                sleep(Duration::from_millis(100)).await;
                if engine.running().await {
                    ready = true;
                    break;
                }
                if let Ok(Some(_)) = process.try_wait() {
                    return Err(
                        "Workspace service exited. Check Syncthing 2.2 or newer is installed."
                            .into(),
                    );
                }
            }
            // Reap the detached monitor when it exits, without tying its lifetime
            // to the GUI process or its async runtime.
            std::thread::spawn(move || {
                let _ = process.wait();
            });
            if !ready {
                return Err("Workspace service is still starting. Try again shortly.".into());
            }
        }
        let mut options = engine.get("/rest/config/options").await?;
        let addresses = serde_json::json!([listener]);
        if options["listenAddresses"] != addresses {
            options["listenAddresses"] = addresses;
            engine.put("/rest/config/options", &options).await?;
        }
        Ok(engine)
    }

    /// Leaving a mesh may happen offline or before the first catalog exchange,
    /// when an engine from a previous Kernel process can still be serving files.
    #[cfg(unix)]
    pub(super) async fn stop_existing(home: &Path) -> Result<(), String> {
        let profile = home.join("syncthing-v2");
        if !profile.try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        let path = Path::new(&unix::socket_dir(&profile)).join("api");
        let stop = async {
            if !unix::listening(&path).await? {
                return Ok(());
            }
            let engine = unix::open(&profile, None)?;
            engine.shutdown().await;
            if unix::listening(&path).await? {
                return Err("Workspace service did not stop. Try leaving again.".into());
            }
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(12), stop)
            .await
            .map_err(|_| "Timed out stopping the workspace service. Try leaving again.")?
    }

    #[cfg(not(unix))]
    pub(super) async fn stop_existing(_home: &Path) -> Result<(), String> {
        Ok(())
    }

    async fn request(
        &self,
        method: Method,
        route: &str,
        body: Option<&Value>,
    ) -> Result<reqwest::Response, String> {
        let mut req = self
            .client
            .request(method, format!("http://localhost{route}"));
        if let Some(body) = body {
            req = req.json(body);
        }
        let response = req
            .send()
            .await
            .map_err(|_| "Workspace service is unavailable.")?;
        if !response.status().is_success() {
            return Err(format!("Workspace service returned {}.", response.status()));
        }
        Ok(response)
    }

    pub(super) async fn get(&self, route: &str) -> Result<Value, String> {
        self.request(Method::GET, route, None)
            .await?
            .json()
            .await
            .map_err(|_| "Invalid workspace service reply.".into())
    }

    pub(super) async fn put(&self, route: &str, body: &Value) -> Result<(), String> {
        self.request(Method::PUT, route, Some(body))
            .await
            .map(|_| ())
    }

    pub(super) async fn post(&self, route: &str) -> Result<(), String> {
        self.request(Method::POST, route, None).await.map(|_| ())
    }

    async fn running(&self) -> bool {
        self.get("/rest/system/ping").await.is_ok()
    }

    pub(super) async fn shutdown(&self) {
        for attempt in 0..50 {
            if attempt % 10 == 0 {
                let _ = self.post("/rest/system/shutdown").await;
            }
            sleep(Duration::from_millis(100)).await;
            if !self.running().await {
                // The REST socket closes before the data listener and database.
                // Allow the monitor to finish before an immediate re-enrollment.
                sleep(Duration::from_millis(1200)).await;
                break;
            }
        }
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderValue};
    use sha2::{Digest, Sha256};
    use std::{
        env, fs, io,
        os::unix::{
            fs::{DirBuilderExt, MetadataExt},
            process::CommandExt,
        },
        process::{Child, Command, Stdio},
    };

    fn private_dir(path: &Path) -> Result<(), String> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(|e| e.to_string())?;
        let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err("Workspace service requires a private profile directory.".into());
        }
        Ok(())
    }

    pub(super) async fn listening(path: &Path) -> Result<bool, String> {
        match tokio::net::UnixStream::connect(path).await {
            Ok(_) => Ok(true),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(format!("Could not contact the workspace service: {e}")),
        }
    }

    pub(super) fn socket_dir(profile: &Path) -> String {
        // Darwin's Unix socket paths are limited to 103 bytes. Application
        // Support paths containing the mesh id can exceed that limit.
        let digest = Sha256::digest(profile.as_os_str().as_encoded_bytes());
        format!("/tmp/kernel-workspaces-{digest:x}")
    }

    pub(super) fn open(profile: &Path, listener: Option<&str>) -> Result<Engine, String> {
        private_dir(profile)?;
        let dir = socket_dir(profile);
        private_dir(Path::new(&dir))?;
        let socket = format!("{dir}/api");
        let path = profile.join("config.xml");
        if !path.try_exists().map_err(|e| e.to_string())? {
            let listener = listener.ok_or("Workspace profile is missing.")?;
            // Seed privacy settings BEFORE first launch. Syncthing fills in
            // omitted defaults and creates the profile's own device identity.
            let key = uuid::Uuid::new_v4().simple();
            let config = format!(
                r#"<configuration version="52">
<gui enabled="true"><address>{socket}</address><unixSocketPermissions>0600</unixSocketPermissions><apikey>{key}</apikey></gui>
<options>
    <listenAddress>{listener}</listenAddress>
    <globalAnnounceEnabled>false</globalAnnounceEnabled>
    <localAnnounceEnabled>false</localAnnounceEnabled>
    <relaysEnabled>false</relaysEnabled>
    <natEnabled>false</natEnabled>
    <startBrowser>false</startBrowser>
    <autoUpgradeIntervalH>0</autoUpgradeIntervalH>
    <crashReportingEnabled>false</crashReportingEnabled>
    <urAccepted>-1</urAccepted>
</options>
</configuration>"#
            );
            let temp = path.with_extension("tmp");
            fs::write(&temp, config)
                .and_then(|_| fs::rename(temp, &path))
                .map_err(|e| e.to_string())?;
        }
        let config = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        if !config.contains(&format!("<address>{socket}</address>")) {
            return Err("This is not a Kernel workspace profile.".into());
        }
        let mut key = config
            .split_once("<apikey>")
            .and_then(|(_, tail)| tail.split_once("</apikey>"))
            .and_then(|(key, _)| HeaderValue::from_str(key).ok())
            .ok_or("Invalid workspace service profile.")?;
        key.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", key);
        let client = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .unix_socket(std::path::PathBuf::from(socket))
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Engine { client })
    }

    pub(super) fn launch(profile: &Path) -> Result<Child, String> {
        let mut cmd = Command::new("syncthing");
        cmd.env_clear().env("PATH", crate::discovery::search_path());
        for var in ["HOME", "TMPDIR", "LANG"] {
            if let Some(value) = env::var_os(var) {
                cmd.env(var, value);
            }
        }
        cmd.args([
            "serve",
            "--no-browser",
            "--no-restart",
            "--no-upgrade",
            "--home",
        ])
        .arg(profile)
        .current_dir(profile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.spawn().map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "Install Syncthing 2.2 or newer to sync workspaces.".into()
            } else {
                format!("Could not start workspace service: {e}")
            }
        })
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn stopping_without_a_profile_does_not_initialize_one() {
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    Engine::stop_existing(&home).await.unwrap();
    assert!(!home.exists());
    assert!(!Path::new(&unix::socket_dir(&home.join("syncthing-v2"))).exists());
}

#[cfg(all(test, unix))]
#[tokio::test]
#[ignore = "requires Syncthing 2.2+ and KERNEL_TEST_IP"]
async fn isolated_service_reconnect_and_shutdown() {
    let ip = std::env::var("KERNEL_TEST_IP").unwrap();
    let ip = super::super::wire::address(&ip).unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let address = std::net::SocketAddrV4::new(ip, port);
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let first = Engine::start_on(&home, address).await.unwrap();
    let config = first.get("/rest/config").await;
    drop(first);
    let reconnected = Engine::start_on(&home, address).await.is_ok();
    // No Engine survives, as when --forget runs from a separate process.
    Engine::stop_existing(&home).await.unwrap();
    Engine::stop_existing(&home).await.unwrap();
    drop(std::net::TcpListener::bind(address).unwrap());
    std::fs::remove_dir_all(&home).unwrap();
    let _ = std::fs::remove_dir(unix::socket_dir(&home.join("syncthing-v2")));
    let config = config.unwrap();
    assert!(reconnected);
    assert!(config["folders"].as_array().unwrap().is_empty());
    let options = &config["options"];
    for field in [
        "crashReportingEnabled",
        "globalAnnounceEnabled",
        "localAnnounceEnabled",
        "natEnabled",
        "relaysEnabled",
    ] {
        assert_eq!(options[field], false, "{field}");
    }
    assert_eq!(options["urAccepted"], -1);
    assert_eq!(options["autoUpgradeIntervalH"], 0);
    assert_eq!(
        options["listenAddresses"],
        serde_json::json!([format!("tcp://{address}")])
    );
}
