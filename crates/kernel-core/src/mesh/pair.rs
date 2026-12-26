//! Invitations travel outside the mesh (QR). Only the short-lived random
//! invitation is visible to the UI. The membership key stays in the backend.
use super::*;
use chacha20poly1305::{aead::Aead, ChaCha20Poly1305, KeyInit};
#[cfg(desktop)]
use chacha20poly1305::{aead::OsRng, AeadCore};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const PREFIX: &str = "kernel:pair:v2:";
const MAX_WELCOME: usize = 4096;
pub const JOIN: u8 = 1;
pub const LINK: u8 = 2;
const INVALID: &str = "Not a Kernel pairing code. Scan the QR code in Machines.";
const EXPIRED: &str =
    "This pairing code expired or was already used. Show a new code on the other computer.";

/// What a new device receives.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub(super) struct Welcome {
    pub key: String,
    /// A phone can't ask Tailscale which tailnet it is on, so the host says it.
    pub tailnet: Option<Tailnet>,
}

#[cfg(desktop)]
pub(crate) fn random_key() -> String {
    use std::fmt::Write;
    let bytes = ChaCha20Poly1305::generate_key(&mut OsRng);
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        write!(&mut hex, "{byte:02x}").unwrap();
    }
    hex
}

pub(super) fn parse(code: &str) -> Result<(&str, &str), String> {
    let (ip, token) = code
        .trim()
        .strip_prefix(PREFIX)
        .and_then(|s| s.split_once(':'))
        .ok_or(INVALID)?;
    address(ip).map_err(|_| INVALID)?;
    if token.len() != 64 || !token.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(INVALID.into());
    }
    Ok((ip, token))
}

fn cipher(token: &str) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(&Sha256::digest(token.as_bytes()))
}

#[cfg(desktop)]
#[derive(Default)]
pub(super) struct Invitations(Mutex<Option<(String, std::time::Instant)>>);

#[cfg(desktop)]
impl Invitations {
    pub fn issue(&self, ip: &str) -> String {
        let token = random_key();
        let code = format!("{PREFIX}{ip}:{token}");
        *self.0.lock().unwrap() =
            Some((token, std::time::Instant::now() + Duration::from_secs(120)));
        code
    }

    pub fn cancel(&self) {
        self.0.lock().unwrap().take();
    }

    pub fn cancel_if_current(&self, code: &str) {
        if let Ok((_, token)) = parse(code) {
            self.0
                .lock()
                .unwrap()
                .take_if(|(current, _)| current == token);
        }
    }

    pub fn active(&self) -> bool {
        self.token().is_some()
    }

    fn token(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(_, expires)| std::time::Instant::now() < *expires)
            .map(|(token, _)| token.clone())
    }

    pub async fn redeem(
        &self,
        io: &mut (impl AsyncRead + AsyncWrite + Unpin),
        welcome: &Welcome,
    ) -> io::Result<()> {
        let token = self.token().ok_or_else(|| io::Error::other(EXPIRED))?;
        wire::authenticate(io, token.as_bytes(), false).await?;
        // Two scanners can finish authentication concurrently. Only one wins.
        self.0
            .lock()
            .unwrap()
            .take_if(|(current, expires)| *current == token && std::time::Instant::now() < *expires)
            .ok_or_else(|| io::Error::other(EXPIRED))?;
        seal(io, &token, welcome).await
    }
}

#[cfg(desktop)]
pub(super) async fn seal(
    io: &mut (impl AsyncWrite + Unpin),
    token: &str,
    welcome: &impl Serialize,
) -> io::Result<()> {
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let sealed = cipher(token)
        .encrypt(&nonce, serde_json::to_vec(welcome)?.as_slice())
        .map_err(|_| io::Error::other("Could not seal invitation"))?;
    io.write_all(&nonce).await?;
    io.write_u16(sealed.len() as u16).await?;
    io.write_all(&sealed).await
}

async fn receive(
    io: &mut (impl AsyncRead + AsyncWrite + Unpin),
    token: &str,
) -> Result<Welcome, String> {
    let welcome: Welcome = open(io, token).await?;
    if !valid_key(&welcome.key) {
        return Err(INVALID.into());
    }
    Ok(welcome)
}

/// Prove to have the invitation and read what `seal` wrote.
pub(super) async fn open<T: serde::de::DeserializeOwned>(
    io: &mut (impl AsyncRead + AsyncWrite + Unpin),
    token: &str,
) -> Result<T, String> {
    wire::authenticate(io, token.as_bytes(), true)
        .await
        .map_err(|_| EXPIRED)?;
    let mut nonce = [0; 12];
    io.read_exact(&mut nonce).await.map_err(|_| EXPIRED)?;
    let size = io.read_u16().await.map_err(|_| EXPIRED)? as usize;
    if size > MAX_WELCOME {
        return Err(INVALID.into());
    }
    let mut sealed = vec![0; size];
    io.read_exact(&mut sealed).await.map_err(|_| EXPIRED)?;
    let bytes = cipher(token)
        .decrypt((&nonce).into(), sealed.as_slice())
        .map_err(|_| INVALID)?;
    serde_json::from_slice(&bytes).map_err(|_| INVALID.into())
}

pub(super) async fn join(code: &str) -> Result<(String, Welcome), String> {
    let (host, token) = parse(code)?;
    let ip = address(host)?;
    let welcome = timeout(CONNECT, async {
        let mut stream = TcpStream::connect((ip, PORT)).await.map_err(|_| {
            "Cannot reach the other computer. Check Tailscale and make sure Kernel is hosting there."
        })?;
        stream
            .write_u8(JOIN)
            .await
            .map_err(|_| "Connection interrupted")?;
        receive(&mut stream, token).await
    })
    .await
    .map_err(|_| "Pairing timed out. Check Tailscale and the other computer’s firewall.")??;
    Ok((host.into(), welcome))
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn invitations_require_proof_and_are_single_use() {
        let invites = Invitations::default();
        let key = Welcome {
            key: random_key(),
            tailnet: Some(Tailnet {
                id: "T1".into(),
                name: "work.example".into(),
            }),
        };
        let code = invites.issue("100.64.1.2");
        assert!(!code.contains(&key.key));
        let (_, token) = parse(&code).unwrap();
        let (mut a, mut b) = tokio::io::duplex(256);
        let wrong = random_key();
        let (client, server) = tokio::join!(receive(&mut a, &wrong), invites.redeem(&mut b, &key));
        assert!(client.is_err() && server.is_err() && invites.active());
        let (client, server) = tokio::join!(receive(&mut a, token), invites.redeem(&mut b, &key));
        server.unwrap();
        assert_eq!(client.unwrap(), key);
        assert!(invites.redeem(&mut b, &key).await.is_err());
        invites.issue("100.64.1.2");
        invites.0.lock().unwrap().as_mut().unwrap().1 = std::time::Instant::now();
        assert!(invites.redeem(&mut b, &key).await.is_err());
        invites.issue("100.64.1.2");
        invites.cancel();
        assert!(!invites.active());
        assert!(parse(&code.replace("100.64.1.2", "127.0.0.1")).is_err());
        assert!(parse("https://example.org").is_err());
    }
}
