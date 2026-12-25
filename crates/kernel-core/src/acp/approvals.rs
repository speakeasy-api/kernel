use super::{Backend, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_MINUTES: u64 = 24 * 60;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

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
    // Unix seconds. Kept apart from `global` so that a Kernel version that does
    // not know about time limits reads a temporary grant as off, not permanent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    global_until: Option<u64>,
    harnesses: BTreeSet<String>,
    #[serde(default)]
    sessions: BTreeSet<SessionKey>,
    // Temporary grants, kept apart from the lasting ones for the same reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    harnesses_until: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sessions_until: Vec<(SessionKey, u64)>,
}

/// A deadline beyond the longest allowed grant means the clock moved back, so it
/// no longer counts.
fn lasts(until: u64, now: u64) -> bool {
    until > now && until - now <= MAX_MINUTES * 60
}

impl Rules {
    /// The end of a temporary grant for everything while it lasts.
    fn deadline(&self, now: u64) -> Option<u64> {
        self.global_until.filter(|until| lasts(*until, now))
    }

    fn harness_deadline(&self, key: &str, now: u64) -> Option<u64> {
        let until = self.harnesses_until.get(key).copied();
        until.filter(|until| lasts(*until, now))
    }

    fn session_deadline(&self, key: &SessionKey, now: u64) -> Option<u64> {
        let grant = self.sessions_until.iter().find(|(k, _)| k == key);
        grant
            .map(|(_, until)| *until)
            .filter(|until| lasts(*until, now))
    }

    fn deadlines(&self) -> impl Iterator<Item = u64> + '_ {
        self.global_until
            .into_iter()
            .chain(self.harnesses_until.values().copied())
            .chain(self.sessions_until.iter().map(|(_, until)| *until))
    }

    /// Drop temporary grants that ended. Returns whether there were any.
    fn expire(&mut self, now: u64) -> bool {
        let before = self.deadlines().count();
        self.global_until = self.deadline(now);
        self.harnesses_until.retain(|_, until| lasts(*until, now));
        self.sessions_until.retain(|(_, until)| lasts(*until, now));
        self.deadlines().count() != before
    }

    fn global_enabled(&self) -> bool {
        self.global || self.deadline(now()).is_some()
    }

    fn session_enabled(&self, c: &Connection) -> bool {
        SessionKey::from_connection(c).is_some_and(|key| {
            self.sessions.contains(&key) || self.session_deadline(&key, now()).is_some()
        })
    }

    fn harness_enabled(&self, key: &str) -> bool {
        self.harnesses.contains(key) || self.harness_deadline(key, now()).is_some()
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
    watching: bool,
}

/// Local and remote sessions share this host's rules.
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
        let approvals = Self(Arc::new(Mutex::new(Policy {
            path,
            rules,
            listeners: vec![],
            watching: false,
        })));
        approvals.watch(&mut approvals.0.lock().unwrap());
        approvals
    }

    // `approving` enforces the deadline. This only tells viewers when a
    // temporary grant ends. Short sleeps follow the wall clock across suspend.
    fn watch(&self, policy: &mut Policy) {
        if policy.watching || policy.rules.deadlines().next().is_none() {
            return;
        }
        policy.watching = true;
        let weak = Arc::downgrade(&self.0);
        std::thread::spawn(move || loop {
            let Some(shared) = weak.upgrade() else { return };
            let mut policy = shared.lock().unwrap();
            let now = now();
            if policy.rules.expire(now) {
                policy.broadcast();
            }
            let Some(until) = policy.rules.deadlines().min() else {
                policy.watching = false;
                return;
            };
            drop(policy);
            drop(shared);
            std::thread::sleep(Duration::from_secs((until - now).min(5)));
        });
    }

    pub(super) fn register(&self, connection: &Arc<Connection>) {
        let mut policy = self.0.lock().unwrap();
        policy.listeners.retain(|weak| weak.strong_count() > 0);
        policy.listeners.push(Arc::downgrade(connection));
        let _ = connection.approvals.set(self.clone());
    }

    #[cfg(test)]
    pub(super) fn should_approve(&self, c: &Connection) -> bool {
        self.approving(c).is_some()
    }

    /// The widest rule that approves this connection's requests, if any does.
    pub(super) fn approving(&self, c: &Connection) -> Option<&'static str> {
        let policy = self.0.lock().unwrap();
        if !c.seen_permission.swap(true, Ordering::Relaxed) {
            policy.emit(c);
        }
        if policy.rules.global_enabled() {
            Some("global")
        } else if policy.rules.harness_enabled(&c.harness_key) {
            Some("harness")
        } else {
            policy.rules.session_enabled(c).then_some("session")
        }
    }

    pub(super) fn set(
        &self,
        scope: &str,
        enabled: bool,
        c: Option<&Connection>,
        key: Option<String>,
        minutes: Option<u64>,
    ) -> Result<(), String> {
        if minutes.is_some_and(|m| !(1..=MAX_MINUTES).contains(&m) || !enabled) {
            return Err("Invalid approval time limit".into());
        }
        let until = minutes.map(|m| now() + m * 60);
        let mut policy = self.0.lock().unwrap();
        let mut rules = policy.rules.clone();
        match scope {
            "session" => {
                let c = c.ok_or("Missing connection for session approval")?;
                let key = SessionKey::from_connection(c).ok_or("Missing session identity")?;
                // The latest choice replaces any earlier one, lasting or not.
                rules.sessions.remove(&key);
                rules.sessions_until.retain(|(k, _)| *k != key);
                if let Some(until) = until {
                    rules.sessions_until.push((key, until));
                } else if enabled {
                    rules.sessions.insert(key);
                }
            }
            "global" => {
                rules.global = enabled && minutes.is_none();
                rules.global_until = until;
            }
            "harness" => {
                let key = key
                    .or_else(|| c.map(|c| c.harness_key.clone()))
                    .ok_or("Missing harness")?;
                if enabled {
                    serde_json::from_str::<(String, Vec<String>)>(&key)
                        .map_err(|_| "Invalid harness key")?;
                }
                rules.harnesses.remove(&key);
                rules.harnesses_until.remove(&key);
                if let Some(until) = until {
                    rules.harnesses_until.insert(key, until);
                } else if enabled {
                    rules.harnesses.insert(key);
                }
            }
            _ => return Err("Unknown approval scope".into()),
        }
        rules
            .save(policy.path.as_ref().map_err(Clone::clone)?)
            .map_err(|e| format!("Cannot save approval rules: {e}"))?;
        policy.rules = rules;
        policy.broadcast();
        self.watch(&mut policy);
        Ok(())
    }
}

impl Policy {
    fn snapshot(&self, c: Option<&Connection>) -> Value {
        let now = now();
        let mut ends = self.rules.harnesses_until.clone();
        ends.retain(|_, until| lasts(*until, now));
        let harnesses: BTreeSet<_> = self.rules.harnesses.iter().chain(ends.keys()).collect();
        // `timed` tells viewers that this host enforces time limits for all
        // sessions, and `timedScopes` for one session or harness too. Older hosts
        // ignore the limit and would keep the grant on.
        let mut state = json!({
            "global": self.rules.global_enabled(),
            "harnesses": harnesses,
            "timed": true,
            "timedScopes": true,
        });
        if let Some(until) = self.rules.deadline(now).filter(|_| !self.rules.global) {
            state["globalUntil"] = json!(until);
        }
        if !ends.is_empty() {
            state["harnessesUntil"] = json!(ends);
        }
        if let Some(c) = c {
            state["session"] = json!(self.rules.session_enabled(c));
            if let Some(until) = SessionKey::from_connection(c)
                .and_then(|key| self.rules.session_deadline(&key, now))
            {
                state["sessionUntil"] = json!(until);
            }
            state["seen"] = json!(c.seen_permission.load(Ordering::Relaxed));
        }
        state
    }

    fn emit(&self, c: &Connection) {
        (c.emit)("approval-state", self.snapshot(Some(c)));
    }

    fn broadcast(&self) {
        for c in self.listeners.iter().filter_map(Weak::upgrade) {
            if !c.closed.load(Ordering::SeqCst) {
                self.emit(&c);
            }
        }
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
        minutes: Option<u64>,
    ) -> Result<(), String> {
        let c = id.map(|id| self.get(&id)).transpose()?;
        self.approvals
            .set(&scope, enabled, c.as_deref(), key, minutes)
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

    #[test]
    fn temporary_grant_expires_and_reads_as_off_to_older_versions() {
        let rules = Rules {
            global_until: Some(1000),
            ..Default::default()
        };
        assert_eq!(rules.deadline(999), Some(1000));
        assert_eq!(rules.deadline(1000), None);
        // A clock that moved back must not extend the grant.
        assert_eq!(
            Rules {
                global_until: Some(MAX_MINUTES * 60 + 2),
                ..Default::default()
            }
            .deadline(1),
            None
        );

        let backend = Backend::default();
        for (scope, enabled, minutes) in [
            ("global", true, 0),
            ("global", true, MAX_MINUTES + 1),
            ("global", false, 60),
            ("session", true, MAX_MINUTES + 1),
            ("harness", false, 60),
        ] {
            assert!(backend
                .set_approval(scope.into(), enabled, None, None, Some(minutes))
                .is_err());
        }
        backend
            .set_approval("global".into(), true, None, None, Some(60))
            .unwrap();
        let state = backend.approvals(None).unwrap();
        assert_eq!(state["global"], true);
        assert!(state["globalUntil"].as_u64().unwrap() > now());
        let path = backend.approvals.0.lock().unwrap().path.clone().unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["global"], false);
        assert!(Approvals::open(Ok(path.clone()))
            .0
            .lock()
            .unwrap()
            .rules
            .global_enabled());

        backend
            .set_approval("global".into(), true, None, None, None)
            .unwrap();
        assert!(backend.approvals(None).unwrap()["globalUntil"].is_null());
        backend
            .set_approval("global".into(), true, None, None, Some(60))
            .unwrap();
        backend
            .set_approval("global".into(), false, None, None, None)
            .unwrap();
        assert_eq!(backend.approvals(None).unwrap()["global"], false);
        fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn viewers_hear_when_a_temporary_grant_ends() {
        let (tx, rx) = std::sync::mpsc::channel();
        let rules = Approvals::open(Err("unused".into()));
        let c = super::super::spawn(
            "a".into(),
            "/bin/sh",
            &["-c".into(), "read line".into()],
            "/tmp",
            Arc::new(move |kind, data| {
                if kind == "approval-state" {
                    let _ = tx.send(data);
                }
            }),
        )
        .unwrap();
        rules.register(&c);
        {
            let mut policy = rules.0.lock().unwrap();
            policy.rules.global_until = Some(now() + 2);
            rules.watch(&mut policy);
        }
        assert!(rules.should_approve(&c));
        assert_eq!(rx.recv().unwrap()["global"], true);
        let ended = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(ended["global"], false);
        assert!(!rules.should_approve(&c));
        c.stop();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_session_or_harness_can_be_approved_for_a_limited_time() {
        let rules = Approvals::default();
        let c = super::super::spawn(
            "a".into(),
            "/bin/sh",
            &["-c".into(), "read line".into()],
            "/tmp",
            Arc::new(|_, _| {}),
        )
        .unwrap();
        *c.session.lock().unwrap() = Some("s".into());
        for scope in ["session", "harness"] {
            rules.set(scope, true, Some(&c), None, None).unwrap();
            // A limit replaces the lasting grant instead of hiding behind it.
            rules.set(scope, true, Some(&c), None, Some(60)).unwrap();
            assert!(rules.should_approve(&c));
            let mut policy = rules.0.lock().unwrap();
            let state = policy.snapshot(Some(&c));
            let until = if scope == "session" {
                assert_eq!(state["session"], true);
                &state["sessionUntil"]
            } else {
                assert_eq!(state["harnesses"], json!([c.harness_key]));
                &state["harnessesUntil"][&c.harness_key]
            };
            assert!(until.as_u64().unwrap() > now());
            // Versions without these limits must read the file as no grant.
            let saved: Value =
                serde_json::from_slice(&fs::read(policy.path.as_ref().unwrap()).unwrap()).unwrap();
            assert_eq!(
                (&saved["harnesses"], &saved["sessions"]),
                (&json!([]), &json!([]))
            );
            let end = now() + 60 * 60 + 1;
            assert!(policy.rules.expire(end));
            assert!(!policy.rules.expire(end));
            drop(policy);
            assert!(!rules.should_approve(&c));
        }
        c.stop();
        let path = rules.0.lock().unwrap().path.clone().unwrap();
        fs::remove_file(path).unwrap();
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
        rules
            .set("session", true, Some(&original), None, None)
            .unwrap();
        original.stop();

        let rules = open();
        let resumed = connect(&rules, "/tmp", "read line", "s");
        let state = rules.0.lock().unwrap().snapshot(Some(&resumed));
        assert_eq!(
            state,
            json!({"session":true,"seen":false,"global":false,"harnesses":[],"timed":true,"timedScopes":true})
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
        rules
            .set("session", false, Some(&resumed), None, None)
            .unwrap();
        assert!(!open().should_approve(&resumed));
        resumed.stop();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn global_rule_preserves_harness_grants_across_restart() {
        let backend = Backend::default();
        let key = json!(["agy", ["acp"]]).to_string();
        backend
            .set_approval("harness".into(), true, None, Some(key.clone()), None)
            .unwrap();
        backend
            .set_approval("global".into(), true, None, None, None)
            .unwrap();
        let path = backend.approvals.0.lock().unwrap().path.clone().unwrap();
        let reloaded = Backend {
            approvals: Approvals::open(Ok(path.clone())),
            ..Default::default()
        };
        assert_eq!(
            reloaded.approvals(None).unwrap(),
            json!({"global":true,"harnesses":[key],"timed":true,"timedScopes":true})
        );
        reloaded
            .set_approval("global".into(), false, None, None, None)
            .unwrap();
        assert_eq!(
            reloaded.approvals(None).unwrap(),
            json!({"global":false,"harnesses":[key],"timed":true,"timedScopes":true})
        );
        reloaded
            .set_approval("harness".into(), false, None, Some(key), None)
            .unwrap();
        assert_eq!(
            reloaded.approvals(None).unwrap(),
            json!({"global":false,"harnesses":[],"timed":true,"timedScopes":true})
        );
        fs::remove_file(path).unwrap();
    }
}
