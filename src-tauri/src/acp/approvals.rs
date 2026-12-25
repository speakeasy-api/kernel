use super::{Backend, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex, Weak},
};

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct SessionKey {
    harness: String,
    cwd: String,
    session_id: String,
}

impl SessionKey {
    fn from_connection(c: &Connection) -> Option<Self> {
        // Child permission requests follow the root session, including during replay.
        let session_id = c.session.lock().unwrap().clone()?;
        if session_id.trim().is_empty() {
            return None;
        }
        Some(Self {
            harness: c.harness_key.clone(),
            cwd: c.cwd.clone(),
            session_id,
        })
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Rules {
    global: bool,
    harnesses: BTreeSet<String>,
    #[serde(default)]
    sessions: BTreeSet<SessionKey>,
}

impl Rules {
    fn session_enabled(&self, c: &Connection) -> bool {
        SessionKey::from_connection(c).is_some_and(|key| self.sessions.contains(&key))
    }

    fn load(path: &Path) -> io::Result<Self> {
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path.parent().unwrap())?;
        let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temp)?;
        let result = (|| {
            file.write_all(&serde_json::to_vec(self)?)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

struct Policy {
    path: Result<PathBuf, String>,
    rules: Rules,
    listeners: Vec<Weak<Connection>>,
}

/// The direct Tauri backend and the mesh session registry share this host's rules.
#[derive(Clone)]
pub(super) struct Approvals(Arc<Mutex<Policy>>);

impl Default for Approvals {
    fn default() -> Self {
        #[cfg(all(not(test), desktop))]
        {
            static HOST: std::sync::OnceLock<Approvals> = std::sync::OnceLock::new();
            HOST.get_or_init(|| Self::open(crate::data_dir().map(|dir| dir.join("approvals.json"))))
                .clone()
        }
        #[cfg(all(not(test), not(desktop)))]
        {
            Self::open(Err("Persistent approvals are disabled".into()))
        }
        #[cfg(test)]
        Self::open(Ok(
            std::env::temp_dir().join(format!("kernel-{}.json", uuid::Uuid::new_v4()))
        ))
    }
}

impl Approvals {
    fn open(path: Result<PathBuf, String>) -> Self {
        let mut rules = Rules::default();
        let path = path.and_then(|path| {
            rules = Rules::load(&path).map_err(|e| format!("Cannot read approval rules: {e}"))?;
            Ok(path)
        });
        Self(Arc::new(Mutex::new(Policy {
            path,
            rules,
            listeners: vec![],
        })))
    }

    pub(super) fn register(&self, connection: &Arc<Connection>) {
        let mut policy = self.0.lock().unwrap();
        policy.listeners.retain(|weak| weak.strong_count() > 0);
        policy.listeners.push(Arc::downgrade(connection));
        let _ = connection.approvals.set(self.clone());
    }

    pub(super) fn should_approve(&self, c: &Connection) -> bool {
        let policy = self.0.lock().unwrap();
        if !c.seen_permission.swap(true, Ordering::Relaxed) {
            policy.emit(c);
        }
        policy.rules.global
            || policy.rules.harnesses.contains(&c.harness_key)
            || policy.rules.session_enabled(c)
    }

    pub(super) fn set(
        &self,
        scope: &str,
        enabled: bool,
        c: Option<&Connection>,
        key: Option<String>,
    ) -> Result<(), String> {
        let mut policy = self.0.lock().unwrap();
        let mut rules = policy.rules.clone();
        match scope {
            "session" => {
                let c = c.ok_or("Missing connection for session approval")?;
                let key = SessionKey::from_connection(c).ok_or("Missing session identity")?;
                if enabled {
                    rules.sessions.insert(key);
                } else {
                    rules.sessions.remove(&key);
                }
            }
            "global" => rules.global = enabled,
            "harness" => {
                let key = key
                    .or_else(|| c.map(|c| c.harness_key.clone()))
                    .ok_or("Missing harness")?;
                if enabled {
                    serde_json::from_str::<(String, Vec<String>)>(&key)
                        .map_err(|_| "Invalid harness key")?;
                    rules.harnesses.insert(key);
                } else {
                    rules.harnesses.remove(&key);
                }
            }
            _ => return Err("Unknown approval scope".into()),
        }
        rules
            .save(policy.path.as_ref().map_err(Clone::clone)?)
            .map_err(|e| format!("Cannot save approval rules: {e}"))?;
        policy.rules = rules;
        for c in policy.listeners.iter().filter_map(Weak::upgrade) {
            if !c.closed.load(Ordering::SeqCst) {
                policy.emit(&c);
            }
        }
        Ok(())
    }
}

impl Policy {
    fn snapshot(&self, c: Option<&Connection>) -> Value {
        let mut state = json!({"global": self.rules.global, "harnesses": self.rules.harnesses});
        if let Some(c) = c {
            state["session"] = json!(self.rules.session_enabled(c));
            state["seen"] = json!(c.seen_permission.load(Ordering::Relaxed));
        }
        state
    }

    fn emit(&self, c: &Connection) {
        (c.emit)("approval-state", self.snapshot(Some(c)));
    }
}

impl Backend {
    pub fn approvals(&self, id: Option<String>) -> Result<Value, String> {
        let c = id.map(|id| self.get(&id)).transpose()?;
        let policy = self.approvals.0.lock().unwrap();
        policy.path.as_ref().map_err(Clone::clone)?;
        Ok(policy.snapshot(c.as_deref()))
    }

    pub fn set_approval(
        &self,
        scope: String,
        enabled: bool,
        id: Option<String>,
        key: Option<String>,
    ) -> Result<(), String> {
        let c = id.map(|id| self.get(&id)).transpose()?;
        self.approvals.set(&scope, enabled, c.as_deref(), key)
    }
}

// Never infer consent from display text, ordering or a reusable allow_always grant.
pub(super) fn allow_once(options: &Value) -> Option<&str> {
    let options = options.as_array()?;
    let mut eligible = options.iter().filter(|o| o["kind"] == "allow_once");
    let id = eligible.next()?["optionId"].as_str()?;
    if id.trim().is_empty()
        || eligible.next().is_some()
        || options.iter().filter(|o| o["optionId"] == id).count() != 1
    {
        return None;
    }
    Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_options_cannot_enable_force_approval() {
        let once = json!({"optionId":"yes", "kind":"allow_once"});
        for options in [
            json!([once, {"optionId":"yes", "kind":"reject_once"}]),
            json!([once, {"optionId":"ok", "kind":"allow_once"}]),
            json!([{"optionId":" ", "kind":"allow_once"}]),
            json!([{"optionId":"allow_once", "kind":"allow_always"}]),
        ] {
            assert!(allow_once(&options).is_none());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_approval_survives_reconnect_and_restart_only_for_the_same_identity() {
        let path = std::env::temp_dir().join(format!("kernel-{}.json", uuid::Uuid::new_v4()));
        fs::write(&path, br#"{"global":false,"harnesses":[]}"#).unwrap();
        let open = || Approvals::open(Ok(path.clone()));
        let connect = |policy: &Approvals, cwd: &str, script: &str, session: &str| {
            let c = super::super::spawn(
                uuid::Uuid::new_v4().to_string(),
                "/bin/sh",
                &["-c".into(), script.into()],
                cwd,
                Arc::new(|_, _| {}),
            )
            .unwrap();
            policy.register(&c);
            *c.session.lock().unwrap() = Some(session.into());
            c
        };
        let rules = open();
        let original = connect(&rules, "/tmp", "read line", "s");
        assert!(!rules.should_approve(&original));
        rules.set("session", true, Some(&original), None).unwrap();
        original.stop();

        let rules = open();
        let resumed = connect(&rules, "/tmp", "read line", "s");
        let state = rules.0.lock().unwrap().snapshot(Some(&resumed));
        assert_eq!(
            state,
            json!({"session":true,"seen":false,"global":false,"harnesses":[]})
        );
        assert!(rules.should_approve(&resumed));
        for other in [
            connect(&rules, "/tmp", "read line", "fork"),
            connect(&rules, "/", "read line", "s"),
            connect(&rules, "/tmp", "read other", "s"),
        ] {
            assert!(!rules.should_approve(&other));
            other.stop();
        }
        rules.set("session", false, Some(&resumed), None).unwrap();
        assert!(!open().should_approve(&resumed));
        resumed.stop();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn global_rule_preserves_harness_grants_across_restart() {
        let backend = Backend::default();
        let key = json!(["agy", ["acp"]]).to_string();
        backend
            .set_approval("harness".into(), true, None, Some(key.clone()))
            .unwrap();
        backend
            .set_approval("global".into(), true, None, None)
            .unwrap();
        let path = backend.approvals.0.lock().unwrap().path.clone().unwrap();
        let reloaded = Backend {
            approvals: Approvals::open(Ok(path.clone())),
            ..Default::default()
        };
        assert_eq!(
            reloaded.approvals(None).unwrap(),
            json!({"global":true,"harnesses":[key]})
        );
        reloaded
            .set_approval("global".into(), false, None, None)
            .unwrap();
        assert_eq!(
            reloaded.approvals(None).unwrap(),
            json!({"global":false,"harnesses":[key]})
        );
        reloaded
            .set_approval("harness".into(), false, None, Some(key))
            .unwrap();
        assert_eq!(
            reloaded.approvals(None).unwrap(),
            json!({"global":false,"harnesses":[]})
        );
        fs::remove_file(path).unwrap();
    }
}
