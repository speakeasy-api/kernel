use super::{Backend, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex, Weak},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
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

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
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
    /// When the user made the temporary grants, by their end.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    granted: BTreeMap<u64, u64>,
}

/// Clocks are corrected by a few seconds all the time.
const SKEW: u64 = 60;

impl Rules {
    fn session_deadline(&self, key: &SessionKey) -> Option<u64> {
        let grant = self.sessions_until.iter().find(|(k, _)| k == key);
        grant.map(|(_, until)| *until)
    }

    fn deadlines(&self) -> impl Iterator<Item = u64> + '_ {
        self.global_until
            .into_iter()
            .chain(self.harnesses_until.values().copied())
            .chain(self.sessions_until.iter().map(|(_, until)| *until))
    }

    /// Whether a grant still counts. A time before the grant means that the clock
    /// moved back, and then nothing tells how much of it is left.
    fn lasts(&self, until: u64, now: u64) -> bool {
        let since = self.granted.get(&until).copied();
        let since = since.unwrap_or(until.saturating_sub(MAX_MINUTES * 60));
        now < until && since <= now + SKEW
    }

    /// Drop temporary grants that ended. Returns whether there were any.
    fn expire(&mut self, now: u64, ended: impl Fn(u64) -> bool) -> bool {
        let left: BTreeSet<_> = self
            .deadlines()
            .filter(|until| self.lasts(*until, now) && !ended(*until))
            .collect();
        let before = self.deadlines().count();
        self.global_until = self.global_until.filter(|until| left.contains(until));
        self.harnesses_until.retain(|_, until| left.contains(until));
        self.sessions_until
            .retain(|(_, until)| left.contains(until));
        self.granted.retain(|until, _| left.contains(until));
        self.deadlines().count() != before
    }

    fn global_enabled(&self) -> bool {
        self.global || self.global_until.is_some()
    }

    fn session_enabled(&self, c: &Connection) -> bool {
        SessionKey::from_connection(c).is_some_and(|key| {
            self.sessions.contains(&key) || self.session_deadline(&key).is_some()
        })
    }

    fn harness_enabled(&self, key: &str) -> bool {
        self.harnesses.contains(key) || self.harnesses_until.contains_key(key)
    }

    fn load(path: &Path) -> io::Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Only what both allow.
    fn and(mut self, other: &Self) -> Self {
        self.global &= other.global;
        self.global_until = self.global_until.filter(|_| other.global_until.is_some());
        self.harnesses.retain(|key| other.harnesses.contains(key));
        self.sessions.retain(|key| other.sessions.contains(key));
        self.harnesses_until
            .retain(|key, _| other.harnesses_until.contains_key(key));
        self.sessions_until
            .retain(|(key, _)| other.sessions_until.iter().any(|(k, _)| k == key));
        self
    }

    /// Replace one rule. The latest choice replaces any earlier one, lasting or not.
    fn change(&mut self, rule: &Rule, enabled: bool, until: Option<u64>) {
        let lasting = enabled && until.is_none();
        if let Some(until) = until {
            self.granted.insert(until, now());
        }
        match rule {
            Rule::Global => {
                self.global = lasting;
                self.global_until = until;
            }
            Rule::Harness(key) => {
                self.harnesses.remove(key);
                self.harnesses_until.remove(key);
                if let Some(until) = until {
                    self.harnesses_until.insert(key.clone(), until);
                } else if lasting {
                    self.harnesses.insert(key.clone());
                }
            }
            Rule::Session(key) => {
                self.sessions.remove(key);
                self.sessions_until.retain(|(k, _)| k != key);
                if let Some(until) = until {
                    self.sessions_until.push((key.clone(), until));
                } else if lasting {
                    self.sessions.insert(key.clone());
                }
            }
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

enum Rule {
    Global,
    Harness(String),
    Session(SessionKey),
}

/// Several hosts can run at once, and those before protocol 9 write back all the
/// rules that they read when they started. So a rule counts only while two files
/// agree: `path`, which every version uses, and `own`, which old hosts never
/// touch. An old host can then end a rule but never bring one back.
struct Store {
    path: PathBuf,
    own: PathBuf,
}

impl Store {
    fn open(path: PathBuf) -> io::Result<Self> {
        let own = path.with_extension("v2.json");
        let store = Self { path, own };
        let _lock = store.lock()?;
        // Taken over once. From then on, only a choice made here can add a rule.
        if !store.own.try_exists()? {
            Rules::load(&store.path)?
                .unwrap_or_default()
                .save(&store.own)?;
        }
        Ok(store)
    }

    fn lock(&self) -> io::Result<fs::File> {
        fs::create_dir_all(self.path.parent().unwrap())?;
        let lock = fs::File::create(self.path.with_extension("lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn load(&self) -> io::Result<Rules> {
        let own = Rules::load(&self.own)?.unwrap_or_default();
        Ok(own.and(&Rules::load(&self.path)?.unwrap_or_default()))
    }

    /// Change one rule in the files as they are now, not as they were read once.
    fn change(&self, rule: &Rule, enabled: bool, until: Option<u64>) -> io::Result<()> {
        let _lock = self.lock()?;
        let mut rules = self.load()?;
        rules.change(rule, enabled, until);
        // The private file comes first when a rule ends, so that a failure in
        // between leaves it off.
        let mut shared = Rules::load(&self.path)?.unwrap_or_default();
        shared.change(rule, enabled, until);
        rules.save(&self.own)?;
        shared.save(&self.path)?;
        Ok(())
    }

    /// Keep a grant that ended from coming back when the clock moves.
    fn forget(&self, left: &BTreeSet<u64>) -> io::Result<()> {
        let _lock = self.lock()?;
        let mut rules = self.load()?;
        if rules.expire(now(), |until| !left.contains(&until)) {
            rules.save(&self.own)?;
        }
        Ok(())
    }
}

struct Policy {
    #[cfg(test)]
    dir: Option<tempfile::TempDir>,
    store: Result<Store, String>,
    rules: Rules,
    /// When each temporary grant ends by a clock that nobody can set. It may stand
    /// still while the computer sleeps, so the time of day counts as well.
    ends: BTreeMap<u64, Instant>,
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
        {
            let dir = tempfile::tempdir().unwrap();
            let approvals = Self::open(Ok(dir.path().join("approvals.json")));
            approvals.0.lock().unwrap().dir = Some(dir);
            approvals
        }
    }
}

impl Approvals {
    fn open(path: Result<PathBuf, String>) -> Self {
        let mut policy = Policy {
            #[cfg(test)]
            dir: None,
            store: path.and_then(|path| {
                Store::open(path).map_err(|e| format!("Cannot read approval rules: {e}"))
            }),
            rules: Rules::default(),
            ends: BTreeMap::new(),
            listeners: vec![],
            watching: false,
        };
        policy.refresh();
        let approvals = Self(Arc::new(Mutex::new(policy)));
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
            if policy.refresh() {
                policy.broadcast();
            }
            let now = now();
            let Some(until) = policy.rules.deadlines().min() else {
                policy.watching = false;
                return;
            };
            drop(policy);
            drop(shared);
            std::thread::sleep(Duration::from_secs((until.saturating_sub(now)).clamp(1, 5)));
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
        let mut policy = self.0.lock().unwrap();
        // Another host or another version may have ended a rule since.
        if policy.refresh() {
            policy.broadcast();
        }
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
        let rule = match scope {
            "session" => {
                let c = c.ok_or("Missing connection for session approval")?;
                Rule::Session(SessionKey::from_connection(c).ok_or("Missing session identity")?)
            }
            "global" => Rule::Global,
            "harness" => {
                let key = key
                    .or_else(|| c.map(|c| c.harness_key.clone()))
                    .ok_or("Missing harness")?;
                if enabled {
                    serde_json::from_str::<(String, Vec<String>)>(&key)
                        .map_err(|_| "Invalid harness key")?;
                }
                Rule::Harness(key)
            }
            _ => return Err("Unknown approval scope".into()),
        };
        let mut policy = self.0.lock().unwrap();
        let store = policy.store.as_ref().map_err(Clone::clone)?;
        store
            .change(&rule, enabled, until)
            .map_err(|e| format!("Cannot save approval rules: {e}"))?;
        policy.refresh();
        policy.broadcast();
        self.watch(&mut policy);
        Ok(())
    }
}

impl Policy {
    /// Read the rules again. Returns whether they changed. Without readable rules
    /// nothing is approved.
    fn refresh(&mut self) -> bool {
        let mut rules = match &self.store {
            Ok(store) => store.load().unwrap_or_default(),
            Err(_) => self.rules.clone(),
        };
        let now = now();
        let ended = |ends: &BTreeMap<u64, Instant>, until| {
            ends.get(&until).is_some_and(|end| *end <= Instant::now())
        };
        if rules.expire(now, |until| ended(&self.ends, until)) {
            if let Ok(store) = &self.store {
                let _ = store.forget(&rules.deadlines().collect());
            }
        }
        for until in rules.deadlines() {
            let left = Duration::from_secs(until - now);
            self.ends
                .entry(until)
                .or_insert_with(|| Instant::now() + left);
        }
        let changed = rules != self.rules;
        self.rules = rules;
        changed
    }

    fn snapshot(&self, c: Option<&Connection>) -> Value {
        let ends = &self.rules.harnesses_until;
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
        if let Some(until) = self.rules.global_until {
            state["globalUntil"] = json!(until);
        }
        if !ends.is_empty() {
            state["harnessesUntil"] = json!(ends);
        }
        if let Some(c) = c {
            state["session"] = json!(self.rules.session_enabled(c));
            if let Some(until) =
                SessionKey::from_connection(c).and_then(|key| self.rules.session_deadline(&key))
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
        let mut policy = self.approvals.0.lock().unwrap();
        if let Err(error) = &policy.store {
            return Err(error.clone());
        }
        if policy.refresh() {
            policy.broadcast();
        }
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

    impl Policy {
        fn file(&self) -> PathBuf {
            self.store.as_ref().unwrap().path.clone()
        }
    }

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

    fn allowed(rules: &Approvals) -> Value {
        let mut policy = rules.0.lock().unwrap();
        policy.refresh();
        json!([
            policy.rules.global_enabled(),
            policy.snapshot(None)["harnesses"]
        ])
    }

    #[test]
    fn a_copy_saved_by_an_old_host_ends_rules_but_never_brings_one_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approvals.json");
        let [a, b] = ["a", "b"].map(|name| json!([name, []]).to_string());
        // Old hosts read the rules once and save all of them with each change.
        let mut old = Rules {
            global: true,
            ..Default::default()
        };
        old.save(&path).unwrap();
        let new = Approvals::open(Ok(path.clone()));
        let other = Approvals::open(Ok(path.clone()));
        assert_eq!(allowed(&new), json!([true, []]));
        new.set("harness", true, None, Some(a.clone()), None)
            .unwrap();
        new.set("global", false, None, None, None).unwrap();
        assert_eq!(allowed(&other), json!([false, [a]]));

        old.harnesses.insert(b.clone());
        old.save(&path).unwrap();
        for host in [&new, &other, &Approvals::open(Ok(path.clone()))] {
            assert_eq!(allowed(host), json!([false, []]));
        }
        // A new choice still counts, and does not take the copy's rules along.
        new.set("harness", true, None, Some(a.clone()), None)
            .unwrap();
        assert_eq!(allowed(&other), json!([false, [a]]));

        // An earlier version reads what is chosen here, and may turn it off.
        let shared = Rules::load(&path).unwrap().unwrap();
        assert!(shared.harnesses.contains(&a));
        Rules::default().save(&path).unwrap();
        assert_eq!(allowed(&other), json!([false, []]));
    }

    #[test]
    fn hosts_that_write_at_once_keep_each_others_choices() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approvals.json");
        Rules {
            global: true,
            ..Default::default()
        }
        .save(&path)
        .unwrap();
        std::thread::scope(|threads| {
            for host in 0..4 {
                let path = path.clone();
                threads.spawn(move || {
                    let rules = Approvals::open(Ok(path));
                    if host == 0 {
                        rules.set("global", false, None, None, None).unwrap();
                    }
                    for n in 0..10 {
                        let key = json!([format!("{host}-{n}"), []]).to_string();
                        rules.set("harness", true, None, Some(key), None).unwrap();
                    }
                });
            }
        });
        let state = allowed(&Approvals::open(Ok(path)));
        assert_eq!(state[0], false);
        assert_eq!(state[1].as_array().unwrap().len(), 40);
    }

    #[test]
    fn nothing_is_approved_without_readable_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approvals.json");
        let rules = Approvals::open(Ok(path.clone()));
        rules.set("global", true, None, None, None).unwrap();
        assert_eq!(allowed(&rules), json!([true, []]));
        for file in [path.with_extension("v2.json"), path.clone()] {
            let saved = fs::read(&file).unwrap();
            fs::write(&file, "{").unwrap();
            assert_eq!(allowed(&rules), json!([false, []]));
            assert!(rules
                .set("harness", true, None, Some(r#"["a",[]]"#.into()), None)
                .is_err());
            fs::remove_file(&file).unwrap();
            assert_eq!(allowed(&rules), json!([false, []]));
            fs::write(&file, saved).unwrap();
        }
        assert_eq!(allowed(&rules), json!([true, []]));
    }

    #[test]
    fn a_grant_never_outlasts_its_limit_when_the_clock_moves() {
        const HOUR: u64 = 3600;
        let granted = 1_000_000;
        let lasts = |now| {
            let rules = Rules {
                global_until: Some(granted + HOUR),
                granted: [(granted + HOUR, granted)].into(),
                ..Default::default()
            };
            rules.lasts(granted + HOUR, now)
        };
        assert!(lasts(granted) && lasts(granted + HOUR - 1) && !lasts(granted + HOUR));
        assert!(lasts(granted - 5), "an ordinary correction");
        for back in [HOUR, 20 * HOUR, 30 * HOUR] {
            assert!(!lasts(granted - back), "set back by {back} s");
        }

        // The end that this process measured counts even if the time of day, set
        // back within the hour, says that the grant still lasts. It stays ended.
        let rules = Approvals::default();
        rules.set("global", true, None, None, Some(60)).unwrap();
        assert_eq!(allowed(&rules)[0], true);
        let path = {
            let mut policy = rules.0.lock().unwrap();
            for end in policy.ends.values_mut() {
                *end = Instant::now();
            }
            policy.file()
        };
        assert_eq!(allowed(&rules)[0], false);
        assert_eq!(allowed(&Approvals::open(Ok(path)))[0], false);
    }

    #[test]
    fn temporary_grant_expires_and_reads_as_off_to_older_versions() {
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
        let path = backend.approvals.0.lock().unwrap().file();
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
            let saved: Value = serde_json::from_slice(&fs::read(policy.file()).unwrap()).unwrap();
            assert_eq!(
                (&saved["harnesses"], &saved["sessions"]),
                (&json!([]), &json!([]))
            );
            let end = now() + 60 * 60 + 1;
            assert!(policy.rules.expire(end, |_| false));
            assert!(!policy.rules.expire(end, |_| false));
            assert!(
                !policy.rules.session_enabled(&c) && !policy.rules.harness_enabled(&c.harness_key)
            );
            drop(policy);
            rules.set(scope, false, Some(&c), None, None).unwrap();
            assert!(!rules.should_approve(&c));
        }
        c.stop();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_approval_survives_reconnect_and_restart_only_for_the_same_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approvals.json");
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
        let path = backend.approvals.0.lock().unwrap().file();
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
    }
}
