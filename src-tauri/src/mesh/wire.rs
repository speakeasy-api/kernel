use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::{collections::BTreeMap, io, net::Ipv4Addr};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

pub const PORT: u16 = 47631;
// Includes base64 media; bound allocations before deserializing a frame.
const MAX_FRAME: usize = 64 * 1024 * 1024;
pub type Routes = BTreeMap<String, Vec<String>>;

pub fn address(s: &str) -> Result<Ipv4Addr, String> {
    s.parse::<Ipv4Addr>()
        .ok()
        .filter(|ip| u32::from(*ip) >> 22 == 0x191)
        .ok_or_else(|| "Use a Tailscale IPv4 address (100.64.0.0/10)".into())
}

#[derive(Serialize, Deserialize, Debug)]
pub enum Frame {
    Routes(Routes),
    Data {
        from: String,
        to: String,
        hops: u8,
        body: Body,
    },
}

#[derive(Serialize, Deserialize, Debug)]
pub enum Body {
    Call {
        id: String,
        command: String,
        args: Value,
    },
    Reply {
        id: String,
        result: Result<Value, String>,
    },
    Events(Value),
}

pub async fn write(w: &mut (impl AsyncWrite + Unpin), frame: &Frame) -> io::Result<()> {
    let bytes = serde_json::to_vec(frame)?;
    if bytes.len() > MAX_FRAME {
        return Err(io::Error::other("Frame too large"));
    }
    w.write_u32(bytes.len() as u32).await?;
    w.write_all(&bytes).await
}

pub async fn read(r: &mut (impl AsyncRead + Unpin)) -> io::Result<Frame> {
    let len = r.read_u32().await? as usize;
    if len > MAX_FRAME {
        return Err(io::Error::other("Frame too large"));
    }
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

// Tailscale supplies link encryption. Prove membership in this particular
// trusted mesh in both directions without sending the mesh key over the wire.
pub async fn authenticate(
    io: &mut (impl AsyncRead + AsyncWrite + Unpin),
    key: &[u8],
    dialer: bool,
) -> io::Result<()> {
    let local = Uuid::new_v4();
    io.write_all(local.as_bytes()).await?;
    let mut peer = [0; 16];
    io.read_exact(&mut peer).await?;
    let proof = |role: bool| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        mac.update(b"kernel-mesh-v1");
        mac.update(&[role as u8]);
        let (client, server) = if dialer {
            (local.as_bytes(), &peer)
        } else {
            (&peer, local.as_bytes())
        };
        mac.update(client);
        mac.update(server);
        mac
    };
    io.write_all(&proof(dialer).finalize().into_bytes()).await?;
    let mut tag = [0; 32];
    io.read_exact(&mut tag).await?;
    proof(!dialer)
        .verify_slice(&tag)
        .map_err(|_| io::Error::other("Mesh key mismatch"))
}
