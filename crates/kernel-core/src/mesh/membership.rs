//! Keep the entire enrollment in one device-local credential. A locked or
//! unavailable keyring must never be mistaken for an unpaired device.
use keyring_core::{api::CredentialStoreApi, Entry, Error};
use serde::{Deserialize, Serialize};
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

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Membership {
    pub key: String,
    pub hosting: bool,
    pub peers: BTreeSet<String>,
}

// Keychain access can block on user interaction. Keep it off the async executor.
async fn access<T: Send + 'static>(
    service: &str,
    operation: impl FnOnce(Entry) -> keyring_core::Result<T> + Send + 'static,
) -> Result<T, String> {
    let service = service.to_owned();
    tokio::task::spawn_blocking(move || {
        let entry = Store::new()?.build(&service, "mesh-membership-v1", None)?;
        operation(entry)
    })
    .await
    .map_err(|_| "The secure storage task failed".to_string())?
    .map_err(|_| {
        "Could not access Kernel’s mesh membership in the system credential store".to_string()
    })
}

pub async fn load(service: &str) -> Result<Option<Membership>, String> {
    let bytes = access(service, |entry| match entry.get_secret() {
        Ok(bytes) => Ok(Some(bytes)),
        Err(Error::NoEntry) => Ok(None),
        Err(err) => Err(err),
    })
    .await?;
    bytes.map(|data| decode(&data)).transpose()
}

fn decode(bytes: &[u8]) -> Result<Membership, String> {
    let invalid = "Invalid stored mesh membership";
    let membership: Membership = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    if membership.key.len() != 64
        || !membership.key.bytes().all(|c| c.is_ascii_hexdigit())
        || membership
            .peers
            .iter()
            .any(|ip| super::address(ip).is_err())
    {
        return Err(invalid.into());
    }
    Ok(membership)
}

pub async fn save(service: &str, value: &Membership) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|_| "Could not encode mesh membership")?;
    access(service, move |entry| entry.set_secret(&bytes)).await
}

pub async fn clear(service: &str) -> Result<(), String> {
    access(service, |entry| match entry.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(err) => Err(err),
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "exercises an isolated temporary entry in the system credential store"]
    async fn enrollment_round_trip() {
        let service = format!("com.danielkov.kernel.test.{}", uuid::Uuid::new_v4());
        let mut member = Membership {
            key: super::super::pair::random_key(),
            hosting: true,
            peers: BTreeSet::from(["100.64.0.7".into()]),
        };
        assert!(load(&service).await.unwrap().is_none());
        save(&service, &member).await.unwrap();
        member.peers.insert("100.64.0.8".into());
        let updated = save(&service, &member).await;
        let restored = load(&service).await;
        clear(&service).await.unwrap();
        updated.unwrap();
        assert!(restored.unwrap() == Some(member));
        assert!(load(&service).await.unwrap().is_none());
    }

    #[test]
    fn restores_only_valid_membership() {
        let mut value = Membership {
            key: "ac".repeat(32),
            hosting: true,
            peers: BTreeSet::from(["100.70.0.1".to_owned()]),
        };
        let roundtrip = |v: &Membership| decode(&serde_json::to_vec(v).unwrap());
        assert!(roundtrip(&value).unwrap() == value);
        value.peers.insert("192.168.1.1".into());
        assert!(roundtrip(&value).is_err());
        value.peers.clear();
        value.key.truncate(63);
        assert!(roundtrip(&value).is_err());
    }
}
