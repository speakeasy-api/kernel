//! One approval at a time, over a direct Tailscale connection. No membership
//! data travels on this socket: redeem the invitation via the normal host.
use super::*;
use tauri::Manager;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const REQUEST_PORT: u16 = PORT + 1;
const HELLO: &[u8] = b"kernel-request-v1";
const APPROVAL: Duration = Duration::from_secs(90);

pub(super) struct Outgoing {
    invitations: Arc<pair::Invitations>,
    code: String,
}

impl Outgoing {
    pub(super) fn as_bytes(&self) -> &[u8] {
        self.code.as_bytes()
    }
}

// An SSH failure or cancelled request should allow an immediate retry without
// invalidating a newer QR code opened while we waited for the other machine.
impl Drop for Outgoing {
    fn drop(&mut self) {
        self.invitations.cancel_if_current(&self.code);
    }
}

pub(super) async fn outgoing(client: &Client) -> Result<Outgoing, String> {
    let runtime = client.runtime.lock().await;
    let (ip, invites) = runtime
        .node
        .as_ref()
        .and_then(|node| node.hosting.get())
        .ok_or("Start hosting first.")?;
    if invites.active() {
        return Err("Close the open invitation or wait for it to expire.".into());
    }
    Ok(Outgoing {
        invitations: invites.clone(),
        code: invites.issue(ip),
    })
}

async fn peer_name(ip: &str) -> Result<String, String> {
    discovery::mesh_discover()
        .await?
        .into_iter()
        .find(|peer| peer.ip == ip)
        .map(|peer| peer.name)
        .ok_or_else(|| "This machine isn't in your Tailscale device list.".into())
}

#[tauri::command]
pub async fn mesh_request(client: tauri::State<'_, Client>, ip: String) -> Result<String, String> {
    let target = address(&ip)?;
    let name = peer_name(&ip).await?;
    let mut stream = timeout(CONNECT, TcpStream::connect((target, REQUEST_PORT)))
        .await
        .map_err(|_| "Pairing timed out. Check Tailscale access to TCP 47632.")?
        .map_err(|_| {
            "Open Kernel on the other computer and check that it hasn't already joined a mesh."
        })?;
    let failed = "The other machine closed the pairing request.";
    stream.write_all(HELLO).await.map_err(|_| failed)?;
    let approved = timeout(APPROVAL + CONNECT, stream.read_u8())
        .await
        .map_err(|_| "Pairing request expired.")?
        .map_err(|_| failed)?;
    if approved != 1 {
        return Err("Pairing declined or expired.".into());
    }
    let code = outgoing(&client).await?;
    stream
        .write_all(code.as_bytes())
        .await
        .map_err(|_| failed)?;
    stream.shutdown().await.map_err(|_| failed)?;
    let result = timeout(CONNECT * 4, stream.read_u8())
        .await
        .map_err(|_| "Check the other machine for pairing status.")?
        .map_err(|_| failed)?;
    if result != 1 {
        return Err(
            "Couldn't start hosting on the other machine. Check its Tailscale and Keychain access."
                .into(),
        );
    }
    Ok(format!("{name} is hosting."))
}

#[tauri::command]
pub fn mesh_respond(
    client: tauri::State<'_, Client>,
    id: String,
    allow: bool,
) -> Result<(), String> {
    let (_, send) = client
        .approval
        .lock()
        .unwrap()
        .take_if(|(pending, _)| *pending == id)
        .ok_or("Pairing request expired.")?;
    send.send(allow)
        .map_err(|_| "Pairing request expired.".into())
}

fn check_source(code: &str, source: &str) -> Result<(), String> {
    if pair::parse(code)?.0 != source {
        return Err("Invitation doesn't match the requesting computer.".into());
    }
    Ok(())
}

async fn accept(app: &tauri::AppHandle, mut stream: TcpStream, ip: String) -> Result<(), String> {
    let client = app.state::<Client>();
    address(&ip)?;
    let mut hello = [0; HELLO.len()];
    timeout(CONNECT, stream.read_exact(&mut hello))
        .await
        .map_err(|_| "Timeout")?
        .map_err(|_| "Closed")?;
    if hello != HELLO {
        return Err("Unknown request".into());
    }
    let name = peer_name(&ip).await?;
    let id = Uuid::new_v4().to_string();
    let (send, receive) = oneshot::channel();
    *client.approval.lock().unwrap() = Some((id.clone(), send));
    let event = serde_json::json!({"ip":ip,"name":name,"id":id});
    let allowed = app.emit("mesh-request", event).is_ok()
        && matches!(timeout(APPROVAL, receive).await, Ok(Ok(true)));
    client.approval.lock().unwrap().take();
    stream.write_u8(allowed as u8).await.map_err(|_| "Closed")?;
    if !allowed {
        return Ok(());
    }
    let mut code = String::new();
    timeout(CONNECT, (&mut stream).take(257).read_to_string(&mut code))
        .await
        .map_err(|_| "Timeout")?
        .map_err(|_| "Invalid invitation")?;
    if code.len() > 256 {
        return Err("Invalid invitation".into());
    }
    check_source(&code, &ip)?;
    let hosted = join(app.clone(), app.state(), Some(code), true)
        .await
        .is_ok();
    let _ = stream.write_u8(hosted as u8).await;
    Ok(())
}

pub fn listen(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut listener: Option<TcpListener> = None;
        loop {
            let client = app.state::<Client>();
            let available = {
                let mut runtime = client.runtime.lock().await;
                runtime.restore(&app).await.is_ok() && runtime.member.is_none()
            };
            let local = if available {
                recovery::interface().await.ok().flatten()
            } else {
                None
            };
            let Some(addr) = local.and_then(|s| address(&s).ok()) else {
                listener = None;
                tokio::time::sleep(CONNECT).await;
                continue;
            };
            if listener
                .as_ref()
                .and_then(|l| l.local_addr().ok())
                .map(|a| a.ip())
                != Some(addr.into())
            {
                listener = TcpListener::bind((addr, REQUEST_PORT)).await.ok();
            }
            let Some(socket) = &listener else {
                tokio::time::sleep(CONNECT).await;
                continue;
            };
            if let Ok(result) = timeout(CONNECT, socket.accept()).await {
                if let Ok((stream, remote)) = result {
                    let _ = accept(&app, stream, remote.ip().to_string()).await;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_request_only_cancels_its_own_invitation() {
        let invitations = Arc::new(pair::Invitations::default());
        let issue = || Outgoing {
            invitations: invitations.clone(),
            code: invitations.issue("100.64.1.2"),
        };
        drop(issue());
        assert!(!invitations.active());
        let first = issue();
        let _second = issue();
        drop(first);
        assert!(invitations.active());
    }

    #[test]
    fn invitation_must_belong_to_requester() {
        let code = pair::Invitations::default().issue("100.64.1.2");
        assert!(check_source(&code, "100.64.1.2").is_ok());
        assert!(check_source(&code, "100.64.1.3").is_err());
        assert!(check_source("invalid", "100.64.1.2").is_err());
    }
}
