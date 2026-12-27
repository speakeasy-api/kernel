//! Kernel backend and CLI entry points for the native app.
#[cfg(desktop)]
mod acp;
#[cfg(desktop)]
pub use acp::management::management_stdio;
pub mod auth;
#[cfg(desktop)]
mod discovery;
pub mod elicitation;
#[cfg(desktop)]
mod host;
#[cfg(desktop)]
mod lifecycle;
mod mesh;
pub mod recall;

#[cfg(desktop)]
mod startup;
#[cfg(desktop)]
pub use startup::adopt_data;
#[cfg(desktop)]
use startup::data_dir;

/// The bundle identifier, which also names the data folder and credentials.
pub const IDENTIFIER: &str = "com.inlucent.kernel";

use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::sync::Arc;

pub fn file_uri(path: &str) -> String {
    use std::fmt::Write;
    let mut uri = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~!()*'".contains(&b) {
            uri.push(b as char);
        } else {
            write!(uri, "%{b:02X}").unwrap();
        }
    }
    uri
}

fn has_uploads(args: &Value) -> bool {
    ["prompt", "content"].iter().any(|field| {
        args["params"][*field].as_array().is_some_and(|blocks| {
            blocks
                .iter()
                .any(|b| b["type"] == "resource_link" && b["data"].is_string())
        })
    })
}

/// Run before starting the UI or its runtime: child modes own their runtime.
#[cfg(desktop)]
pub fn bootstrap() -> bool {
    let result = match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("Kernel {}", env!("CARGO_PKG_VERSION"));
            return true;
        }
        Some("--management-stdio") => management_stdio().map_err(|e| e.to_string()),
        #[cfg(all(desktop, unix))]
        Some("--session-host") => {
            adopt_data();
            lifecycle::run_host(startup::session_host).map_err(|e| e.to_string())
        }
        Some("--daemon") => {
            adopt_data();
            startup::daemon()
        }
        _ => {
            #[cfg(all(desktop, unix))]
            {
                startup::raise_descriptor_limit();
                startup::probe_shell_path();
            }
            return false;
        }
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
    true
}

#[cfg(mobile)]
pub fn bootstrap() -> bool {
    false
}

// Forwarders hold only this sink, never a strong reference back to the client.
#[derive(Clone)]
struct Events(Arc<dyn Fn(String, Value) + Send + Sync>);

impl Events {
    fn emit(&self, name: &str, payload: impl Into<Value>) {
        (self.0)(name.to_owned(), payload.into());
    }
}

#[derive(Clone)]
struct AppHandle {
    client: Arc<mesh::Client>,
    events: Events,
    identifier: &'static str,
    #[cfg(desktop)]
    version: &'static str,
}

pub struct Service {
    app: AppHandle,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

fn take<T: DeserializeOwned>(args: &mut Value, key: &str) -> Result<T, String> {
    let value = args
        .get_mut(key)
        .ok_or_else(|| format!("Missing argument: {key}"))?;
    serde_json::from_value(value.take()).map_err(|e| format!("Invalid argument {key}: {e}"))
}

fn value(data: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(data).map_err(|e| e.to_string())
}

// The host and both client subprocesses must use the same private namespace.
#[cfg(all(desktop, unix, debug_assertions))]
fn test_session_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("KERNEL_TEST_SESSION_DIR").map(Into::into)
}

impl Service {
    /// Construct inside the Tokio runtime that owns the service.
    pub fn new(emit: impl Fn(String, Value) + Send + Sync + 'static) -> Self {
        let app = AppHandle {
            client: Arc::default(),
            events: Events(Arc::new(emit)),
            identifier: IDENTIFIER,
            #[cfg(desktop)]
            version: env!("CARGO_PKG_VERSION"),
        };
        // Mesh recovery reads the OS keychain, which a temporary HOME cannot isolate.
        #[cfg(all(desktop, unix, debug_assertions))]
        if test_session_dir().is_some() {
            return Self {
                app,
                tasks: Vec::new(),
            };
        }
        let tasks = vec![
            #[cfg(desktop)]
            tokio::spawn(mesh::requests::listen(app.clone())),
            tokio::spawn(mesh::supervise(app.clone())),
        ];
        Self { app, tasks }
    }

    pub async fn call(&self, host: &str, command: &str, mut args: Value) -> Result<Value, String> {
        let app = &self.app;
        let client = app.client.as_ref();
        // A separate command makes older hosts reject the request instead of
        // passing raw attachment bytes or an incomplete link to the harness.
        let command = if command == "acp_request" && has_uploads(&args) {
            "acp_request_with_files"
        } else {
            command
        };
        // A remote invocation must never fall through to local control commands.
        if !host.is_empty() {
            return mesh::mesh_call(client, host.into(), command.into(), args).await;
        }
        match command {
            "mesh_status" => value(mesh::mesh_status(app.clone(), client).await?),
            "mesh_join" => {
                let code = if args.get("code").is_some() {
                    take(&mut args, "code")?
                } else {
                    None
                };
                value(mesh::mesh_join(app.clone(), client, code).await?)
            }
            "mesh_leave" => {
                let network = args["network"].as_str().map(str::to_owned);
                value(mesh::mesh_leave(app.clone(), client, network).await?)
            }
            "mesh_call" => {
                mesh::mesh_call(
                    client,
                    take(&mut args, "host")?,
                    take(&mut args, "command")?,
                    take(&mut args, "args")?,
                )
                .await
            }
            #[cfg(desktop)]
            "mesh_invite" => value(mesh::mesh_invite(client, take(&mut args, "show")?).await?),
            #[cfg(desktop)]
            "mesh_share" => value(mesh::mesh_share(client, take(&mut args, "terms")?).await?),
            "mesh_guest" => {
                let (id, terms) = (take(&mut args, "id")?, take(&mut args, "terms")?);
                value(mesh::mesh_guest(app.clone(), client, id, terms).await?)
            }
            "mesh_unlink" => {
                value(mesh::mesh_unlink(app.clone(), client, take(&mut args, "id")?).await?)
            }
            "mesh_accept" => {
                value(mesh::mesh_accept(app.clone(), client, take(&mut args, "code")?).await?)
            }
            #[cfg(desktop)]
            "mesh_discover" => value(mesh::discovery::mesh_discover().await?),
            #[cfg(desktop)]
            "mesh_request" => {
                value(mesh::requests::mesh_request(client, take(&mut args, "ip")?).await?)
            }
            #[cfg(desktop)]
            "mesh_respond" => value(mesh::requests::mesh_respond(
                client,
                take(&mut args, "id")?,
                take(&mut args, "allow")?,
            )?),
            #[cfg(desktop)]
            "mesh_provision" => value(
                mesh::provision::mesh_provision(
                    app.clone(),
                    client,
                    take(&mut args, "ip")?,
                    take(&mut args, "user")?,
                    take(&mut args, "action")?,
                )
                .await?,
            ),
            #[cfg(desktop)]
            "discover_harnesses" => {
                let refresh = args["refresh"] == true;
                value(discovery::discover_harnesses(take(&mut args, "names")?, refresh).await?)
            }
            #[cfg(desktop)]
            "session_search" => recall::search(args).await,
            // Reading this machine's own checkouts needs no mesh.
            #[cfg(desktop)]
            "workspace_review" | "workspace_review_cancel" | "workspace_start" => {
                mesh::workspace_review(command.into(), args).await
            }
            #[cfg(desktop)]
            "kit_cli" => acp::kit_cli(take(&mut args, "executable")?, take(&mut args, "args")?)
                .await
                .map(Value::String),
            #[cfg(desktop)]
            "local_session" => {
                mesh::local_session(
                    app.clone(),
                    client,
                    take(&mut args, "command")?,
                    take(&mut args, "args")?,
                )
                .await
            }
            #[cfg(desktop)]
            cmd if cmd.starts_with("acp_") => {
                mesh::local_session(app.clone(), client, cmd.into(), args).await
            }
            _ => Err(format!("Unsupported command: {command}")),
        }
    }

    /// Drop client-side connections without revoking membership or stopping the keeper.
    pub async fn shutdown(&self) {
        for task in &self.tasks {
            task.abort();
        }
        self.app.client.stop().await;
    }
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn remote_calls_never_dispatch_local_commands() {
        let service = Service::new(|_, _| {});
        // Keep recovery and keyring access out of this routing test.
        for task in &service.tasks {
            task.abort();
        }
        let args = json!({"names": []});
        let command = "discover_harnesses";
        assert_eq!(
            service.call("", command, args.clone()).await.unwrap(),
            json!({})
        );
        assert!(service
            .call("127.0.0.1", command, args.clone())
            .await
            .unwrap_err()
            .contains("Tailscale"));
        assert_eq!(
            service.call("100.64.0.1", command, args).await.unwrap_err(),
            "Join a mesh first"
        );
        assert!(service
            .call("", "mesh_join", json!({"code": false}))
            .await
            .unwrap_err()
            .starts_with("Invalid argument code"));
        service.shutdown().await;
    }
}
