//! Keep every enrollment in one device-local credential. A locked or
//! unavailable keyring must never be mistaken for an unpaired device.
use super::tailnet::Tailnet;
use keyring_core::{api::CredentialStoreApi, Entry, Error};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[cfg(target_os = "android")]
use android_native_keyring_store::Store;
#[cfg(target_os = "macos")]
use apple_native_keyring_store::keychain::Store;
#[cfg(target_os = "ios")]
use apple_native_keyring_store::protected::Store;
#[cfg(target_os = "windows")]
use windows_native_keyring_store::Store;
#[cfg(target_os = "linux")]
use zbus_secret_service_keyring_store::Store;

/// This device's place in one mesh. A mesh belongs to one tailnet, because its
/// addresses mean nothing on another.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Membership {
    pub key: String,
    pub hosting: bool,
    pub peers: BTreeSet<String>,
    pub tailnet: Option<Tailnet>,
    /// This device's own address there. It identifies the tailnet where
    /// Tailscale can't be asked, as on iOS.
    pub address: Option<String>,
    #[serde(default)]
    pub guests: super::guests::Book,
}

impl Membership {
    pub fn new(key: String, hosting: bool) -> Self {
        Self {
            key,
            hosting,
            peers: BTreeSet::new(),
            tailnet: None,
            address: None,
            guests: Default::default(),
        }
    }

    /// Names the mesh to the app, which must never see the key.
    pub fn network(&self) -> String {
        format!("{:x}", Sha256::digest(self.key.as_bytes()))
    }
}

/// The one used last comes first.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Meshes {
    pub meshes: Vec<Membership>,
}

impl Meshes {
    /// The mesh for the connected tailnet. Without a connection, the last one
    /// stays, so that its machines show as offline instead of disappearing.
    pub fn current(&self, tailnet: Option<&Tailnet>, local: Option<&str>) -> Option<usize> {
        let Some(local) = local else {
            return (!self.meshes.is_empty()).then_some(0);
        };
        let here = |m: &Membership| m.address.as_deref() == Some(local);
        let Some(tailnet) = tailnet else {
            return self.meshes.iter().position(here);
        };
        let same = |m: &Membership| m.tailnet.as_ref().is_some_and(|t| t.same(tailnet));
        self.meshes.iter().position(same).or_else(|| {
            self.meshes
                .iter()
                .position(|m| m.tailnet.is_none() && here(m))
        })
    }

    /// Add a mesh, or update the one with the same key, and put it first.
    pub fn enter(&mut self, member: Membership) {
        self.meshes.retain(|m| m.key != member.key);
        self.meshes.insert(0, member);
    }
}

// Keychain access can block on user interaction. Keep it off the async executor.
async fn access<T: Send + 'static>(
    service: &str,
    operation: impl FnOnce(Entry) -> keyring_core::Result<T> + Send + 'static,
) -> Result<T, String> {
    let service = service.to_owned();
    tokio::task::spawn_blocking(move || {
        let entry = Store::new()?.build(&service, "meshes", None)?;
        operation(entry)
    })
    .await
    .map_err(|_| "The secure storage task failed".to_string())?
    .map_err(|_| {
        "Could not access Kernel’s mesh membership in the system credential store".to_string()
    })
}

pub async fn load(service: &str) -> Result<Meshes, String> {
    let bytes = access(service, |entry| match entry.get_secret() {
        Ok(bytes) => Ok(Some(bytes)),
        Err(Error::NoEntry) => Ok(None),
        Err(err) => Err(err),
    })
    .await?;
    bytes.map_or(Ok(Meshes::default()), |data| decode(&data))
}

fn decode(bytes: &[u8]) -> Result<Meshes, String> {
    let invalid = "Invalid stored mesh membership";
    let stored: Meshes = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    let valid = |m: &Membership| {
        super::valid_key(&m.key)
            && m.peers
                .iter()
                .chain(&m.address)
                .all(|ip| super::address(ip).is_ok())
    };
    if !stored.meshes.iter().all(valid) {
        return Err(invalid.into());
    }
    Ok(stored)
}

/// Saving no meshes removes the credential.
pub async fn save(service: &str, value: &Meshes) -> Result<(), String> {
    if value.meshes.is_empty() {
        return access(service, |entry| match entry.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(err) => Err(err),
        })
        .await;
    }
    let bytes = serde_json::to_vec(value).map_err(|_| "Could not encode mesh membership")?;
    access(service, move |entry| entry.set_secret(&bytes)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mesh(key: &str, tailnet: Option<&str>, address: &str) -> Membership {
        Membership {
            tailnet: tailnet.map(|id| Tailnet {
                id: id.into(),
                name: format!("{id}.example"),
            }),
            address: Some(address.into()),
            ..Membership::new(key.repeat(64), true)
        }
    }

    #[tokio::test]
    #[ignore = "exercises an isolated temporary entry in the system credential store"]
    async fn system_round_trip() {
        let service = format!("com.inlucent.kernel.test.{}", uuid::Uuid::new_v4());
        let mut expected = Meshes::default();
        assert!(load(&service).await.unwrap() == expected);
        expected.enter(mesh("a", Some("work"), "100.64.1.2"));
        save(&service, &expected).await.unwrap();
        let actual = load(&service).await;
        save(&service, &Meshes::default()).await.unwrap();
        assert!(actual.unwrap() == expected);
        assert!(load(&service).await.unwrap() == Meshes::default());
    }

    #[test]
    fn each_tailnet_has_its_own_mesh() {
        let mut all = Meshes::default();
        all.enter(mesh("a", Some("home"), "100.64.1.1"));
        all.enter(mesh("b", Some("work"), "100.64.2.2"));
        let net = |id: &str| Tailnet {
            id: id.into(),
            name: format!("{id}.example"),
        };
        let at = |tailnet: Option<&str>, local| {
            let tailnet = tailnet.map(net);
            all.current(tailnet.as_ref(), local)
        };
        assert_eq!(at(Some("home"), Some("100.64.1.1")), Some(1));
        assert_eq!(at(Some("work"), Some("100.64.2.2")), Some(0));
        // The address can change within a tailnet, and can repeat in another.
        assert_eq!(at(Some("home"), Some("100.64.9.9")), Some(1));
        assert_eq!(at(Some("other"), Some("100.64.1.1")), None);
        // A phone can't ask which tailnet it is on.
        assert_eq!(at(None, Some("100.64.1.1")), Some(1));
        assert_eq!(at(None, Some("100.64.9.9")), None);
        // Offline, the last one stays.
        assert_eq!(at(None, None), Some(0));
        assert_eq!(Meshes::default().current(None, None), None);
    }

    #[test]
    fn a_mesh_paired_again_replaces_itself() {
        let mut all = Meshes::default();
        all.enter(mesh("a", None, "100.64.1.1"));
        all.enter(mesh("b", None, "100.64.2.2"));
        all.enter(mesh("a", None, "100.64.3.3"));
        assert_eq!(all.meshes.len(), 2);
        assert_eq!(all.meshes[0].address.as_deref(), Some("100.64.3.3"));
    }

    #[test]
    fn stored_values_are_checked() {
        let good = Meshes {
            meshes: vec![mesh("a", Some("home"), "100.64.1.1")],
        };
        assert!(decode(&serde_json::to_vec(&good).unwrap()).is_ok());
        let mut bad = good.clone();
        bad.meshes[0].key.pop();
        assert!(decode(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = good;
        bad.meshes[0].peers.insert("127.0.0.1".into());
        assert!(decode(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
}
