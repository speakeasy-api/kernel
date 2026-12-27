use super::*;

const HOST_RETRIES: u8 = 2;

/// The main conversation and its child agents see the same immutable snapshot.
/// Build both on the service worker and discard the raw events there.
pub(super) struct PreparedReplay {
    state: Transcript,
    live: dock::Live,
}

impl PreparedReplay {
    fn new(alias: String, wire: &Value) -> Self {
        let mut state = Transcript::default();
        state.connected(wire);
        let live = dock::Live::connected(alias, wire);
        Self { state, live }
    }
}

pub(super) fn prepare_replay(
    alias: String,
    remote: bool,
    wire: &mut Value,
    done: runtime::Callback,
) -> runtime::Callback {
    if !valid_identity(None, wire) || !wire["meshReplay"].is_array() {
        return done;
    }
    wire["connectionId"] = json!(alias);
    wire["remote"] = json!(remote);
    let replay = Box::new(PreparedReplay::new(alias.clone(), wire));
    wire.as_object_mut().unwrap().remove("meshReplay");
    Box::new(move |app, result, w, cx| {
        // A disconnect or a new attempt can overtake preparation. Only this
        // attempt's callback may consume the snapshot, after identity checks.
        if let Some(key) = app.aliases.get(&alias)
            && let Some(session) = app.sessions.get_mut(key)
            && session.alias == alias
        {
            session.prepared_replay = Some(replay);
        }
        done(app, result, w, cx);
    })
}

// These failures precede dispatch. A disconnect can mean only the reply was lost.
pub(super) fn host_rejected(error: &str) -> bool {
    matches!(
        error,
        "Kernel session host stopped" | "Session is not attached on this device"
    )
}

fn resume_after_crash(entry: &Entry) -> bool {
    entry.host.is_empty()
        && !entry.archived
        && !entry.workspace_draft
        && entry.session_id.as_ref().is_some_and(|id| !id.is_empty())
        && entry.resume_after_crash == entry.session_id
        && entry.features.as_ref().is_some_and(|f| f["resume"] == true)
}

fn recover_local(entry: &Entry) -> bool {
    entry.host.is_empty() && !entry.archived && (entry.running || resume_after_crash(entry))
}

fn attach_args(entry: &Entry, alias: &str, attach: Value, only: bool) -> Value {
    let h = &entry.harness;
    json!({"executable":h["executable"],"args":h["args"],"cwd":h["cwd"],
        "additionalDirectories":h["additionalDirectories"].as_array().cloned().unwrap_or_default(),
        "connectionId":alias,"sessionId":entry.session_id,"attach":attach,"reattachOnly":only})
}

pub(super) fn prompt_title(text: &str) -> String {
    if text.trim().is_empty() {
        "Attachment".into()
    } else {
        first_line(&editor::brief(text))
    }
}

fn first_line(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    if line.chars().count() > 80 {
        format!("{}…", line.chars().take(79).collect::<String>().trim_end())
    } else {
        line.to_owned()
    }
}

// A root title wins over a saved name, which wins over the
// first prompt. Branches share a local name independent of the agent title.
pub(super) fn root_title<'a>(entry: &Entry, state: &'a Transcript) -> Option<&'a str> {
    if entry.branch.is_some() || entry.session_id != state.root {
        return None;
    }
    state
        .title
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

fn update_title(entry: &mut Entry, state: &Transcript) -> bool {
    if entry.branch.is_some() || entry.session_id.is_none() || entry.session_id != state.root {
        return false;
    }
    let agent = root_title(entry, state);
    let saved = !entry.title.is_empty()
        && entry.title != "New session"
        && Some(&entry.title) != entry.session_id.as_ref();
    let first = || {
        state.turns.iter().find(|turn| {
            (!turn.prompt.trim().is_empty()
                || !turn.prompt_media.is_empty()
                || turn.message_id.is_some())
                && timeline::agent_notice(&turn.prompt).is_none()
        })
    };
    if entry.workspace_draft && first().is_none() {
        return false;
    }
    let next = if let Some(name) = agent {
        if !entry.workspace_draft && name == entry.title {
            return false;
        }
        name.to_owned()
    } else if saved {
        if !entry.workspace_draft {
            return false;
        }
        entry.title.clone()
    } else if let Some(turn) = first() {
        prompt_title(&turn.prompt)
    } else {
        return false;
    };
    if !entry.workspace_draft && next == entry.title {
        return false;
    }
    if entry.workspace_draft {
        entry.saved_at = chrono::Utc::now().to_rfc3339();
    }
    entry.workspace_draft = false;
    entry.title = next;
    entry.listed_title = None;
    true
}

fn valid_identity(expected: Option<&str>, wire: &Value) -> bool {
    wire["sessionId"]
        .as_str()
        .is_some_and(|id| !id.is_empty() && expected.is_none_or(|original| id == original))
}

fn prompt(wire: &Value, blocks: &[Value], steer: bool) -> Option<Value> {
    let id = &wire["sessionId"];
    let caps = &wire["capabilities"]["session"];
    if !steer || caps["prompt"]["delivery"]["steer"].is_object() {
        let mut params = json!({"sessionId":id,"prompt":blocks});
        if steer {
            params["delivery"] = json!("steer");
        }
        Some(json!({"method":"session/prompt","params":params}))
    } else if caps["inject"]["modes"]
        .as_array()?
        .iter()
        .any(|m| m == "steer")
        && caps["inject"]["steerInStream"]
            .as_array()?
            .iter()
            .any(|m| m == "finish")
    {
        Some(
            json!({"method":"session/inject","params":{"sessionId":id,"mode":"steer","content":blocks}}),
        )
    } else {
        None
    }
}

/// A message that follows a refusal, in place of a reason that no agent reads.
pub(super) struct Redirect {
    request: String,
    pub(super) message: unsent::Message,
    /// The host has passed the refusal on.
    refused: bool,
    /// What went out with the message in it, until the agent has taken it.
    pub(super) sent: Option<String>,
    /// The refusal ended the turn before the agent took the message.
    pub(super) after_turn: bool,
}
impl Redirect {
    /// Whether the queue has to stay as it is for now.
    pub(super) fn waits(&self, running: bool) -> bool {
        !self.refused || self.after_turn && running
    }
    pub(super) fn active(&self, queue: &unsent::Queue) -> bool {
        !self.refused || self.sent.is_some() || queue.contains(&self.message)
    }
}

/// How long Stop waits for an agent to give back the messages that it has not read.
const CANCEL_DELAY: Duration = Duration::from_millis(500);

impl Kernel {
    // A second desktop must use its own viewer identity, never start a second
    // harness for a process that the other desktop is already running.
    pub(super) fn recover_viewer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.panel != Panel::None
            || self.current().is_some_and(|entry| !entry.host.is_empty())
            || self
                .session()
                .is_some_and(|s| s.connected() || s.connecting || s.route.is_empty())
        {
            return;
        }
        let Some(peer) = local_host(&self.mesh) else {
            return;
        };
        let Some(info) = self.hosts.get(peer) else {
            return;
        };
        let recent = self.catalog.recent_web_session();
        let previous = self.active().or(self.restore_key.as_deref());
        let candidate = self
            .catalog
            .sessions
            .iter()
            .filter(|e| {
                e.host.is_empty()
                    && !e.archived
                    && !e.workspace_draft
                    && !e.title.trim().is_empty()
                    && e.session_id.is_some()
            })
            .filter(|e| {
                info["states"]
                    .get(e.session_id.as_deref().unwrap())
                    .is_some()
                    || previous == Some(&e.key)
                    || recent.as_ref() == Some(&e.key)
            })
            .max_by_key(|e| {
                (
                    previous == Some(&e.key),
                    info["states"]
                        .get(e.session_id.as_deref().unwrap())
                        .is_some(),
                    &e.saved_at,
                )
            });
        if let Some(entry) = candidate {
            let key = entry.key.clone();
            let peer = peer.to_owned();
            self.restore_key = None;
            self.catalog.active = Some(key.clone());
            self.mount(&key, w, cx);
            self.connect_via(&key, json!("resume"), true, peer);
        }
    }
    #[cfg(desktop)]
    fn refresh_titles(&self) {
        self.call(
            "",
            "discover_harnesses",
            workspace::discovery_args(),
            |app, result, _, _| {
                let Ok(paths) = result else {
                    return;
                };
                let mut seen = HashSet::new();
                for entry in &app.catalog.sessions {
                    if !entry.host.is_empty()
                        || entry.archived
                        || entry.workspace_draft
                        || !entry.features.as_ref().is_some_and(|f| f["list"] == true)
                    {
                        continue;
                    }
                    let Some(source) = workspace::catalog_source(&entry.harness, &paths) else {
                        continue;
                    };
                    if !seen.insert(source.to_string()) {
                        continue;
                    }
                    app.call(
                        "",
                        "acp_list_sessions",
                        source.clone(),
                        move |app, result, _, _| {
                            if let Ok(Value::Array(rows)) = result {
                                app.catalog.refresh_metadata(&source, &rows);
                            }
                        },
                    );
                }
            },
        );
    }
    #[cfg(desktop)]
    pub(super) fn recover(&mut self) {
        self.refresh_titles();
        self.call("", "acp_running", json!({}), |app, r, w, cx| match r {
            Ok(running) if running.is_array() => {
                app.catalog.merge_running("", &running);
                app.recovering = app
                    .catalog
                    .visible()
                    .into_iter()
                    .filter(|e| recover_local(e))
                    .map(|e| e.key.clone())
                    .collect();
                if app.session().is_none()
                    && app.current().is_none_or(|entry| {
                        !recover_local(entry) && entry.host.is_empty()
                            || entry.workspace_draft
                            || entry.archived
                            || entry.title.trim().is_empty()
                    })
                {
                    app.catalog.active = app
                        .catalog
                        .sessions
                        .iter()
                        .filter(|e| {
                            recover_local(e) && !e.workspace_draft && !e.title.trim().is_empty()
                        })
                        .max_by_key(|e| &e.saved_at)
                        .map(|e| e.key.clone());
                    app.host.clear();
                }
                if let Some(key) = app.catalog.active.clone()
                    && app.current().is_some_and(|e| e.host.is_empty())
                {
                    app.mount(&key, w, cx);
                    if let Some(i) = app.recovering.iter().position(|k| k == &key) {
                        app.recovering.swap(0, i);
                    }
                }
                app.dirty = true;
                app.recover_next();
            }
            Ok(_) => (),
            Err(e) => app.fail(None, "Could not find running sessions.", &e),
        });
    }
    // Serialize keeper snapshots: one long session can have megabytes of replay.
    fn recover_next(&mut self) {
        if self.lifecycle.recovering_local {
            return;
        }
        while let Some(key) = self.recovering.pop_front() {
            if self.catalog.get(&key).is_some_and(recover_local)
                && !self.deleting.contains(&key)
                && !self.is_stopping(&key)
                && self.connect(&key, json!("resume"), true)
            {
                self.lifecycle.recovering_local = true;
                break;
            }
        }
    }
    pub(super) fn select(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.catalog.get(key) else {
            return;
        };
        if self.deleting.contains(key) {
            return;
        }
        let resume = entry.session_id.is_some();
        // Show what happened before offering to reconnect. Opening the session
        // once more, or its Reconnect button, brings the agent back.
        let lost = entry.unseen == Some(Outcome::Disconnected)
            && self
                .sessions
                .get(key)
                .is_some_and(|s| !s.connected() && !s.state.turns.is_empty());
        if self.held.as_ref().is_none_or(|held| held.key != key) {
            self.held = self.waits(entry).then(|| self.hold(entry));
        }
        self.restore_key = None;
        self.host = entry.host.clone();
        // Choosing a session means its conversation.
        if self.active() != Some(key) || self.review_page(w) {
            self.close_environment(w, cx);
        }
        self.cancel_preview(w, cx);
        self.catalog.active = Some(key.into());
        self.dirty = true;
        self.notices.navigated(Instant::now());
        self.show(Panel::None, w, cx);
        self.close_drawer();
        if cfg!(mobile) {
            w.blur(cx);
        }
        self.transition = Instant::now();
        self.mount(key, w, cx);
        self.sessions.get_mut(key).unwrap().flagged = false;
        self.catalog.get_mut(key).unwrap().unseen = None;
        if !lost {
            self.connect(key, json!(if resume { "resume" } else { "new" }), false);
        }
        self.sync(w, cx);
        if cfg!(desktop) {
            self.focus(w, cx);
        }
    }
    /// Open a blank session in this project, with its whole composer. One that is
    /// still blank comes back instead, with whatever was typed there.
    pub(super) fn start_in(
        &mut self,
        host: String,
        harness: Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_session(host, harness, None, String::new(), w, cx);
    }
    pub(super) fn open_session(
        &mut self,
        host: String,
        harness: Value,
        id: Option<String>,
        title: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if id.is_none()
            && let Some(owner) = self.owner(&host)
        {
            let text = format!("Only {owner} can start sessions on this machine.");
            self.warn(None, text);
            cx.notify();
            return;
        }
        let existing = if id.is_some() {
            self.catalog.visible().into_iter().find(|e| {
                e.session_id == id
                    && e.host == host
                    && e.harness["cwd"] == harness["cwd"]
                    && e.harness["executable"] == harness["executable"]
            })
        } else if harness["launchOptions"].is_null() {
            self.catalog.workspace_draft(&host, &harness)
        } else {
            // It may already run, with other settings than the ones chosen now.
            None
        }
        .map(|e| e.key.clone());
        let Some(key) = existing.or_else(|| {
            let id = id?;
            let key = self.catalog.create(host.clone(), harness.clone());
            let entry = self.catalog.get_mut(&key).unwrap();
            entry.session_id = Some(id);
            entry.title = title.clone();
            entry.saved_at = chrono::Utc::now().to_rfc3339();
            Some(key)
        }) else {
            self.new_session(host, harness, title, w, cx);
            return;
        };
        self.select(&key, w, cx);
    }
    /// Start an agent in a session of its own, blank until its first message.
    pub(super) fn new_session(
        &mut self,
        host: String,
        mut harness: Value,
        title: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(h) = harness.as_object_mut() {
            h.remove("parentKey");
        }
        let key = self.catalog.create(host, harness);
        let entry = self.catalog.get_mut(&key).unwrap();
        entry.workspace_draft = true;
        entry.title = title;
        entry.draft = std::mem::take(&mut self.unsent.leftover);
        entry.saved_at = chrono::Utc::now().to_rfc3339();
        self.select(&key, w, cx);
    }
    pub(super) fn fork(&mut self, source_key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.catalog.get(source_key).cloned() else {
            return;
        };
        let title = source.display_title().to_owned();
        let Some(id) = source.session_id else { return };
        let key = self.catalog.create(source.host, source.harness);
        let entry = self.catalog.get_mut(&key).unwrap();
        entry.title = format!("{title} · fork");
        // The source ID belongs only to this launch, never persist it as a new identity.
        entry.session_id = Some(id);
        self.connect(&key, json!("fork"), false);
        self.catalog.get_mut(&key).unwrap().session_id = None;
        self.mount(&key, w, cx);
        self.show(Panel::None, w, cx);
        self.transition = Instant::now();
        self.sync(w, cx);
    }
    pub(super) fn connect(&mut self, key: &str, attach: Value, only: bool) -> bool {
        let Some(entry) = self.catalog.get(key) else {
            return false;
        };
        let mut host = entry.host.clone();
        if host.is_empty()
            && attach == "resume"
            && !only
            && !entry.running
            && self.mesh["hosting"].is_null()
            && let Some(peer) = local_host(&self.mesh)
            && entry.session_id.is_some()
        {
            host = peer.to_owned();
        }
        self.connect_via(key, attach, only, host)
    }
    fn connect_via(&mut self, key: &str, attach: Value, only: bool, host: String) -> bool {
        let Some(entry) = self.catalog.get(key) else {
            return false;
        };
        let viewer = entry.host.is_empty() && !host.is_empty();
        let remote_recovery = only && !entry.host.is_empty();
        if (cfg!(mobile) && host.is_empty())
            || (!host.is_empty()
                && ((!viewer
                    && entry.network != self.mesh["network"].as_str().unwrap_or_default())
                    || self.mesh["hosts"].get(&host).is_none()))
        {
            // An open session already says this above its composer.
            if self.active() != Some(key) {
                self.fail(None, "", "That machine is offline.");
            }
            return false;
        }
        let session = self.sessions.entry(key.into()).or_default();
        if session.connecting || session.connected() {
            return false;
        }
        let alias = Uuid::new_v4().to_string();
        // Resume attaches to a surviving process first. Only a previously
        // attached local conversation absent from the snapshot may relaunch.
        let relaunch = only && host.is_empty() && !entry.running && resume_after_crash(entry);
        let mut args = attach_args(entry, &alias, attach.clone(), (only && !relaunch) || viewer);
        if host.is_empty() {
            args["management"] = self
                .management
                .connect_arg(true, entry.harness["parentKey"].as_str());
        }
        let expected = if attach == "resume" {
            entry.session_id.clone()
        } else {
            None
        };
        session.attaching.clear();
        session.route = host.clone();
        session.alias = alias.clone();
        session.connecting = true;
        session.since = Some(Instant::now());
        if session.wire["harness"].is_null() {
            // Name the agent even if it never answers.
            session.wire["harness"] = entry.harness.clone();
        }
        self.aliases.insert(alias.clone(), key.into());
        if attach == "new" || attach == "fork" {
            self.record_start(key);
        }
        self.call(&host.clone(), "acp_connect", args, move |app, r, w, cx| {
            if let Some(key) = app.aliases.get(&alias).cloned() {
                // Idle sessions are absent from mesh_info.states. Probe the
                // owner first; only an explicit miss permits a local resume.
                if viewer && !only && r.as_ref().is_err_and(|e| e == "Session is no longer running") {
                    app.aliases.remove(&alias);
                    if let Some(s) = app.sessions.get_mut(&key) {
                        s.alias.clear();
                        s.connecting = false;
                        app.connect_via(&key, attach, false, String::new());
                    }
                    return;
                }
                if let Err(error) = &r
                    && let Some(s) = app.sessions.get_mut(&key)
                    && s.host_retries < HOST_RETRIES
                    && (attach == "new" || s.host_retries > 0 && !s.queued.is_empty())
                    && !s.halted && !s.closing
                {
                    // Some agents persist a session only after its first prompt.
                    let missing = expected.as_deref().is_some_and(|id| dispatch::session_gone(error, id))
                        && s.state.turns.is_empty()
                        && app.catalog.get(&key).is_some_and(|e| e.branch.is_none());
                    if missing || host_rejected(error) {
                        s.host_retries += 1;
                        app.aliases.remove(&alias);
                        s.alias.clear();
                        s.connecting = false;
                        let retry = if missing { json!("new") } else { attach };
                        if app.connect_via(&key, retry, false, host.clone()) {
                            return;
                        }
                    }
                }
                let result = r.and_then(|wire| {
                    if !valid_identity(expected.as_deref(), &wire) {
                        app.call(&host, "acp_disconnect", json!({"connectionId":alias}), |_,_,_,_| {});
                        return Err("The harness returned a missing or unexpected session ID. The saved conversation was kept.".into());
                    }
                    Ok(wire)
                });
                app.connected(&key, result, only, w, cx);
                if remote_recovery {
                    app.recover_remote(&host);
                } else {
                    app.finish_preparation(&key, w, cx);
                }
            }
            if only && host.is_empty() {
                app.lifecycle.recovering_local = false;
                app.recover_next();
            }
        });
        true
    }
    fn connected(
        &mut self,
        key: &str,
        result: Response,
        only: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let machine = self.sign_in_place(key);
        let Some(session) = self.sessions.get_mut(key) else {
            return;
        };
        session.connecting = false;
        if session.queued.is_empty() {
            session.host_retries = 0;
        }
        let remote_recovery = only && self.catalog.get(key).is_some_and(|e| !e.host.is_empty());
        let prepared = session.prepared_replay.take();
        let early = std::mem::take(&mut session.attaching);
        let mut wire = match result {
            Ok(data) if data["sessionId"].is_string() => data,
            result => {
                self.aliases.remove(&session.alias);
                session.alias.clear();
                let retrying = std::mem::take(&mut session.host_retries) > 0;
                if remote_recovery {
                    // The process may have finished between discovery and
                    // subscription. Leave selection and saved history alone.
                    return;
                }
                if let Some(entry) = self.catalog.get_mut(key) {
                    self.dirty |= entry.resume_after_crash.take().is_some();
                }
                let error = result
                    .err()
                    .unwrap_or_else(|| "The harness did not return a session ID.".into());
                let error = match self.catalog.get(key) {
                    Some(entry) => workspace::sign_in_error(&entry.harness, &machine, error),
                    None => error,
                };
                if only {
                    if self.active() == Some(key) {
                        self.catalog.active = None;
                        self.dirty = true;
                        self.fail(
                            None,
                            "Could not reopen your last session. Select it in the sidebar to try again.",
                            &error,
                        );
                    }
                } else {
                    session.state.error = Some(error);
                    if retrying {
                        self.hold_queue(key);
                    }
                }
                return;
            }
        };
        let entry = self.catalog.get_mut(key).unwrap();
        entry.session_id = wire["sessionId"].as_str().map(String::from);
        wire["connectionId"] = json!(session.alias);
        for field in ["cwd", "args", "executable", "harnessId"] {
            wire[field] = entry.harness[field].clone();
        }
        let caps = &wire["capabilities"]["session"];
        let resume = caps["resume"].is_object();
        entry.resume_after_crash = if resume && entry.host.is_empty() && session.route.is_empty() {
            entry.session_id.clone()
        } else {
            None
        };
        entry.features = Some(json!({
            "resume":resume, "fork":resume && caps["fork"].is_object(),
            "list":caps["list"].is_object(), "delete":caps["delete"].is_object(),
            "rename":entry.harness["harnessId"] == "kit" && wire["info"]["name"] == "kit"
        }));
        wire["remote"] = json!(!session.route.is_empty());
        wire["harness"] = entry.harness.clone();
        wire["host"] = json!(session.route);
        wire["network"] = json!(entry.network);
        // Keep the last transcript visible until resume succeeds. The new
        // revision must also invalidate cached rows on a same-length replay.
        let revision = session.state.revision;
        let busy = session.state.running;
        session.stopping = None;
        session.redirect = None;
        session.closing = false;
        let PreparedReplay { mut state, live } = match prepared {
            Some(replay) => *replay,
            None => PreparedReplay::new(session.alias.clone(), &wire),
        };
        // Replay was built from zero. The existing rows can be newer than
        // when the connection started; rebase before applying live events.
        state.revision += revision;
        if revision != 0 {
            for turn in &mut state.turns {
                turn.revision += revision;
            }
        }
        session.state = state;
        for event in &early {
            session.state.event(event);
        }

        let renamed = update_title(entry, &session.state);
        // The turn may have ended while this window could not see it.
        if entry.unseen == Some(Outcome::Disconnected) {
            entry.unseen = None;
        }
        let ended = (busy && !session.state.running).then(|| session.state.outcome());
        self.install_dock(key, &wire, live);
        for event in &early {
            self.dock_event(key, event);
        }
        wire.as_object_mut().unwrap().remove("meshReplay");
        self.sessions.get_mut(key).unwrap().wire = wire;
        self.keep_start(key);
        self.refresh_review(key, cx);
        if !only {
            self.preferences_connected(key, w, cx);
        } else {
            self.preferences_reattached(key, cx);
            if !remote_recovery {
                self.dequeue(key, cx);
            }
        }
        if let Some(outcome) = ended {
            self.record(key, outcome, w, cx);
        }
        self.notices.clear(key);
        self.dirty = true;
        self.flush();
        if !only || renamed {
            self.publish(key);
        }
        if self.active() == Some(key) {
            self.mount(key, w, cx);
            if !remote_recovery && self.panel == Panel::None && cfg!(desktop) {
                self.focus(w, cx);
            }
        }
    }
    pub(super) fn events(
        &mut self,
        name: &str,
        data: Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if name == "mesh-request" {
            if let Some(name) = data["name"].as_str() {
                self.announce_pairing(name, w, cx);
            }
            self.machines.update(cx, |m, cx| m.request(data, cx));
            return;
        }
        let host = if name == "acp-events" {
            String::new()
        } else if let Some(s) = name.strip_prefix("mesh-events-") {
            s.replace('-', ".")
        } else {
            return;
        };
        self.session_events(&host, data, w, cx);
    }

    fn session_events(&mut self, host: &str, data: Value, w: &mut Window, cx: &mut Context<Self>) {
        let mut changed = HashSet::new();
        for event in data.as_array().into_iter().flatten() {
            let Some(alias) = event["connectionId"].as_str() else {
                continue;
            };
            let Some(key) = self.aliases.get(alias).cloned() else {
                continue;
            };
            let Some(s) = self.sessions.get_mut(&key).filter(|s| s.route == host) else {
                continue;
            };
            if event["kind"] == "management" {
                if host.is_empty() && s.alias == alias {
                    self.dispatch.enqueue(alias, &event["data"]);
                }
                continue;
            }
            if s.connecting && event["kind"] != "exit" {
                if event["kind"] == "update" {
                    self.branches.observe_update(&key);
                }
                s.attaching.push(event.clone());
                continue;
            }
            let busy = s.state.running;
            s.state.event(event);
            let exited = event["kind"] == "exit";
            let lost_host = exited
                && host.is_empty()
                && s.connected()
                && !s.closing
                && event["data"]["hostDisconnected"] == true;
            // Somebody stopped the turn. What follows is no result of a refusal.
            if event["kind"] == "action-resolved" && event["data"]["requestId"].is_null() {
                s.redirect = None;
            }
            if exited {
                s.redirect = None;
                self.aliases.remove(alias);
                s.alias.clear();
                s.connecting = false;
                s.stopping = None;
                s.host_retries = 0;
            }
            let closing = s.closing;
            let ended = busy && !s.state.running;
            let active = !s.state.pending.is_empty() || (!busy && s.state.running);
            if event["kind"] == "update" {
                self.branches.observe_update(&key);
                if event["data"]["update"]["sessionUpdate"] == "config_option_update" {
                    self.preferences_updated(&key);
                }
            }
            if exited {
                if let Some(entry) = self.catalog.get_mut(&key) {
                    entry.running = false;
                    if lost_host && resume_after_crash(entry) {
                        self.recovering.push_back(key.clone());
                    } else {
                        self.dirty |= entry.resume_after_crash.take().is_some();
                    }
                }
                // Reconnecting must not resend anything by itself.
                self.hold_undelivered(&key);
                self.hold_queue(&key);
            }
            self.dock_event(&key, event);
            if active {
                self.resurface(&key, cx);
            }
            if exited && !closing {
                self.record(&key, Some(Outcome::Disconnected), w, cx);
            } else if ended && !exited {
                self.turn_ended(&key, w, cx);
            }
            self.attend(&key, event, w, cx);
            changed.insert(key);
        }
        for key in changed {
            if let (Some(entry), Some(s)) = (self.catalog.get_mut(&key), self.sessions.get(&key))
                && s.connected()
                && update_title(entry, &s.state)
            {
                self.dirty = true;
                self.publish(&key);
            }
            self.dequeue(&key, cx);
        }
        self.recover_next();
    }
    /// The one place that decides what the end of a turn means.
    fn turn_ended(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.get_mut(key) else {
            return;
        };
        let ours = s.stopping.take().is_some();
        let outcome = s.state.outcome();
        // Some agents stop when a request is refused. The user has already said
        // what comes next, so that goes on.
        let waiting = |r: &Redirect| r.sent.is_some() || s.queued.contains(&r.message);
        let refused = outcome.is_none() && !ours && s.redirect.as_ref().is_some_and(waiting);
        // Another device can stop a turn too. Its queue waits just the same.
        if outcome.is_none() && !ours && !refused {
            s.halted = true;
        }
        if outcome != Some(Outcome::Finished) && !(ours && outcome.is_none()) && !refused {
            s.redirect = None;
            self.hold_all(key, cx);
        }
        self.record(key, outcome, w, cx);
        self.refresh_review(key, cx);
    }

    /// Remember an outcome until the user opens the session, and announce it.
    fn record(
        &mut self,
        key: &str,
        outcome: Option<Outcome>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active() != Some(key)
            && let Some(entry) = self.catalog.get_mut(key)
            && entry.unseen != outcome
        {
            entry.unseen = outcome;
            self.dirty = true;
        }
        if let Some(outcome) = outcome {
            self.announce(key, outcome, w, cx);
        }
    }

    /// The machine to sign in on, or nothing for this one.
    fn sign_in_place(&self, key: &str) -> String {
        self.catalog
            .get(key)
            .filter(|e| !e.host.is_empty())
            .map(|e| self.machine_label(&e.host))
            .unwrap_or_default()
    }

    /// Replace a generic sign-in failure with this harness's own command.
    fn explain(&self, key: &str, error: String) -> String {
        match self.catalog.get(key) {
            Some(entry) => {
                workspace::sign_in_error(&entry.harness, &self.sign_in_place(key), error)
            }
            None => error,
        }
    }
    pub(super) fn rpc(
        &self,
        key: &str,
        command: &str,
        mut args: Value,
        done: impl FnOnce(&mut Self, String, Response, &mut Window, &mut Context<Self>) + Send + 'static,
    ) {
        let Some(s) = self.sessions.get(key).filter(|s| s.connected()) else {
            return;
        };
        let alias = s.alias.clone();
        args["connectionId"] = json!(alias);
        self.call(&s.route, command, args, move |app, r, w, cx| {
            if let Some(key) = app.aliases.get(&alias).cloned() {
                let r = r.map_err(|error| app.explain(&key, error));
                done(app, key, r, w, cx);
            }
        });
    }
    pub(super) fn dequeue(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.is_stopping(key) {
            self.hold_queue(key);
            return;
        }
        if self.dock_dequeue(key, cx) {
            return;
        }
        if !self.preferences_blocked(key)
            && !self.dispatch.pending(key)
            && let Some(s) = self.sessions.get_mut(key)
            && s.connected()
            && !s.state.running
            && s.state.pending.is_empty()
            && s.state.error.is_none()
            && let Some((text, blocks)) = s.queued.take_batch()
        {
            self.send(key, text, blocks, cx);
        }
    }
    /// Keep a message until the turn ends, although the agent could take it now.
    pub(super) fn send_later(
        &mut self,
        key: &str,
        text: String,
        blocks: Vec<Value>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_stopping(key)
            && let Some(s) = self.sessions.get_mut(key)
            && s.state.running
            && s.stopping.is_none()
        {
            s.halted = false;
            s.queued.push_later((text, blocks));
            self.save_unsent(cx);
            cx.notify();
            return;
        }
        self.send(key, text, blocks, cx);
    }
    pub(super) fn send(
        &mut self,
        key: &str,
        text: String,
        mut blocks: Vec<Value>,
        cx: &mut Context<Self>,
    ) {
        if self.is_stopping(key) {
            self.unsent.hold(key, [(text, blocks)]);
            return;
        }
        unsent::settle(&mut blocks);
        if let Some(s) = self.sessions.get_mut(key) {
            s.halted = false;
            // Written after Stop, so it is meant for the next turn. Or a refusal
            // is on its way, and the message that belongs to it goes first.
            let running = s.state.running;
            if s.stopping.is_some() || s.redirect.as_ref().is_some_and(|r| r.waits(running)) {
                s.queued.push_now((text, blocks));
                self.save_unsent(cx);
                cx.notify();
                return;
            }
        }
        // A working session must be able to reach you, which archived ones cannot.
        if self.catalog.get(key).is_some_and(|e| e.archived) {
            self.set_archived(key, false);
        }
        // The user is still working here, so the agent may not archive it.
        if let Some(s) = self.sessions.get(key) {
            self.dispatch.cancel_archive(&s.alias);
        }
        // Record that this message left the composer or queue before it can
        // reach the agent. A crash must not offer to send it again.
        self.save_unsent(cx);
        self.flush();
        if !self.dock_submit(key, &text, &blocks, cx) {
            self.submit_prompt(key, text, blocks, false, cx);
        }
        self.save_unsent(cx);
    }

    /// A session that holds a message has to stay in the sidebar, even if its
    /// agent never starts.
    pub(super) fn name_draft(&mut self, key: &str, text: &str) {
        if let Some(entry) = self.catalog.get_mut(key).filter(|e| e.workspace_draft) {
            entry.workspace_draft = false;
            entry.title = prompt_title(text);
            self.dirty = true;
        }
    }

    /// Put the text that came with a new session into its queue, where it
    /// waits until the agent is ready. The session is named now, so that it stays
    /// in the sidebar with its message even if the agent never starts.
    pub(super) fn first_message(&mut self, key: &str, text: String, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get_mut(key) else {
            return;
        };
        let blocks = vec![json!({"type":"text", "text":text})];
        session.queued.push_back((text.clone(), blocks));
        session.halted = false;
        self.name_draft(key, &text);
        // The stored session comes first, then one write moves the task into it.
        // A crash can neither lose the task nor leave two copies.
        self.flush();
        self.save_unsent(cx);
        self.dequeue(key, cx);
        cx.notify();
    }

    pub(super) fn send_managed(&mut self, key: &str, text: String, cx: &mut Context<Self>) {
        let blocks = vec![json!({"type":"text", "text":text})];
        self.submit_prompt(key, text, blocks, true, cx);
    }

    fn submit_prompt(
        &mut self,
        key: &str,
        text: String,
        blocks: Vec<Value>,
        managed: bool,
        cx: &mut Context<Self>,
    ) {
        let restoring = self.preferences_blocked(key);
        let Some(s) = self.sessions.get_mut(key) else {
            return;
        };
        if managed && (s.halted || s.stopping.is_some()) {
            self.dispatch.queue_message(&s.alias, text);
            cx.notify();
            return;
        }
        let steer = s.state.running;
        let Some(args) = prompt(&s.wire, &blocks, steer).filter(|_| s.connected() && !restoring)
        else {
            if managed {
                self.dispatch.queue_message(&s.alias, text);
            } else {
                s.queued.push_now((text, blocks));
            }
            cx.notify();
            return;
        };
        self.notices.clear(key);
        s.redirect = None;
        s.state.submit_blocks(text.clone(), &blocks, steer);
        if let Some(view) = &s.views {
            view.timeline.update(cx, |t, cx| {
                t.sync(&s.state, cx);
                t.bottom(cx);
            });
        }
        if let Some(e) = self.catalog.get_mut(key) {
            update_title(e, &s.state);
            e.listed_at = None;
            e.saved_at = chrono::Utc::now().to_rfc3339();
            // The editor consumes its own draft on submit. A queued delivery
            // must not clear a newer draft.
            self.dirty = true;
        }
        self.publish(key);
        self.rpc(key, "acp_request", args, move |app, key, result, w, cx| {
            app.dock_sent(&key, &text, &result);
            // Some agents answer a stopped prompt with an error.
            let result = if dock::cancelled(&result) {
                Ok(json!({"stopReason":"cancelled"}))
            } else {
                result
            };
            let s = app.sessions.get_mut(&key).unwrap();
            let rejected = result.as_ref().is_err_and(|e| host_rejected(e));
            if rejected
                && !managed
                && !steer
                && !s.halted
                && !s.closing
                && s.stopping.is_none()
                && s.host_retries < HOST_RETRIES
                && app
                    .catalog
                    .get(&key)
                    .is_some_and(|e| e.session_id.is_some())
                && s.state.retract_undelivered()
            {
                app.aliases.remove(&s.alias);
                s.alias.clear();
                s.host_retries += 1;
                s.queued.put_now(0, (text, blocks));
                app.save_unsent(cx);
                // Resume through normal identity checks, history replay and
                // settings restoration before the queue can send again.
                if !app.connect(&key, json!("resume"), false) {
                    let s = app.sessions.get_mut(&key).unwrap();
                    s.host_retries = 0;
                    s.state.error = result.err();
                }
                cx.notify();
                return;
            }
            s.host_retries = 0;
            let busy = s.state.running;
            // Once the agent has done some of the work, the conversation holds
            // the prompt. Offering it as a draft too would invite a repeat.
            let returned = !managed && result.is_err() && (steer || !s.state.progressed());
            if returned && let Some(e) = app.catalog.get_mut(&key) {
                if e.draft.is_empty()
                    && let Some(view) = &s.views
                    && let Some(text) = view.editor.update(cx, |ed, cx| {
                        ed.restore_prompt(text.clone(), blocks.clone(), w, cx)
                    })
                {
                    e.draft = text;
                    app.dirty = true;
                } else {
                    // The composer holds something newer. Keep both.
                    let answered = result.as_ref().is_err_and(|e| dock::answered(e));
                    let message = (text, blocks);
                    let message = if answered {
                        message
                    } else {
                        unsent::doubt(message)
                    };
                    app.unsent.hold(&key, [message]);
                }
            }
            if rejected && returned && !steer && s.state.retract_undelivered() {
                app.aliases.remove(&s.alias);
                s.alias.clear();
                s.state.error = result.err();
                app.hold_queue(&key);
                cx.notify();
                return;
            }
            s.state.finish(result);
            s.state.returned = returned && !steer;
            if busy && !s.state.running {
                app.turn_ended(&key, w, cx);
            }
            app.dequeue(&key, cx);
        });
        cx.notify();
    }
    /// Stop the turn, and keep the session stopped: whatever has not reached
    /// the agent yet waits for the user.
    pub(super) fn cancel(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get_mut(key).filter(|s| s.connected()) else {
            return;
        };
        if session.state.running {
            session.stopping = Some(Instant::now());
        }
        session.cancelling = true;
        session.halted = true;
        session.redirect = None;
        let stopping = session.stopping;
        // Withdraw first. An agent could otherwise start on a waiting message
        // as soon as its turn is cancelled. One that is slow to answer must not
        // keep working because of that.
        self.hold_all_then(key, move |app, key| app.send_cancel(key, stopping), cx);
        if self.sessions[key].cancelling {
            let key = key.to_owned();
            cx.spawn(async move |app, cx| {
                cx.background_executor().timer(CANCEL_DELAY).await;
                let _ = app.update(cx, |app, _| app.send_cancel(&key, stopping));
            })
            .detach();
        }
        cx.notify();
    }

    /// Once for each Stop, and never for a turn that began after it.
    fn send_cancel(&mut self, key: &str, stopping: Option<Instant>) {
        let Some(session) = self.sessions.get_mut(key) else {
            return;
        };
        if session.stopping != stopping || !std::mem::take(&mut session.cancelling) {
            return;
        }
        let args = json!({"sessionId":session.wire["sessionId"]});
        self.rpc(key, "acp_cancel", args, |app, key, r, w, cx| {
            if let Err(e) = r {
                if host_rejected(&e) {
                    if app.ending_process(&key) {
                        app.drop_session(&key, cx);
                    } else {
                        let s = &app.sessions[&key];
                        let host = s.route.clone();
                        let exit =
                            json!([{"kind":"exit","connectionId":s.alias,"data":{"message":e}}]);
                        app.session_events(&host, exit, w, cx);
                    }
                    app.advance_stops(w, cx);
                    cx.notify();
                    return;
                }
                app.sessions.get_mut(&key).unwrap().stopping = None;
                app.fail(Some(&key), "Could not stop this turn.", &e);
                cx.notify();
            }
        });
    }
    pub(super) fn answer(&mut self, answer: &Answer, _cx: &mut Context<Self>) {
        let Some((key, event)) = &self.question else {
            return;
        };
        let request = event["data"]["requestId"].clone();
        // The prompt can change between the click and this call.
        if answer.args["requestId"] != request {
            return;
        }
        let key = key.clone();
        let id = request.as_str().unwrap_or_default().to_owned();
        let args = &answer.args;
        let mut decision = json!({"by":"you","action":args["response"]["action"],
            "content":args["response"]["content"]});
        for field in ["optionId", "forceScope", "forceMinutes"] {
            decision[field] = args[field].clone();
        }
        if let Some(s) = self.sessions.get_mut(&key) {
            s.state.answer(&id, decision);
        }
        self.rpc(
            &key,
            &answer.command,
            answer.args.clone(),
            move |app, key, r, w, cx| app.answer_settled(&key, &id, r.map(|_| ()), w, cx),
        );
    }

    /// The host passed an answer on to the agent, or could not.
    pub(super) fn answer_settled(
        &mut self,
        key: &str,
        request: &str,
        result: Result<(), String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = self.sessions.get_mut(key).unwrap();
        s.state.answered(request, result.is_ok());
        let redirect = s.redirect.as_mut().filter(|r| r.request == request);
        let ours = redirect.is_some();
        if let Err(e) = result {
            self.questions
                .update(cx, |q, cx| q.undelivered(&json!(request), cx));
            let what = if ours {
                self.take_back(key, w, cx);
                "Your refusal was not delivered, so your message was not sent."
            } else {
                "Your answer was not delivered."
            };
            self.fail(Some(key), what, &e);
        } else {
            if let Some(redirect) = redirect {
                redirect.refused = true;
            }
            self.dequeue(key, cx);
        }
        cx.notify();
    }

    /// Refuse the request on screen and send the draft as the next message. No
    /// supported agent reads a reason with a refusal. The message waits in the
    /// queue, which is saved, until the host confirms the refusal.
    pub(super) fn redirect(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let request = match &self.question {
            Some((k, event)) if k == key => event["data"]["requestId"].as_str(),
            _ => None,
        };
        let Some(request) = request.map(str::to_owned) else {
            return;
        };
        let session = self.sessions.get(key).filter(|s| s.connected());
        let Some(editor) = session
            .filter(|s| !s.redirecting())
            .and_then(|s| s.views.as_ref())
            .map(|v| v.editor.clone())
        else {
            return;
        };
        let Some(message) = editor.update(cx, |ed, cx| ed.message(cx)) else {
            return;
        };
        if !self.questions.update(cx, |q, cx| q.refuse(&request, cx)) {
            // It just changed, or has an answer already. The draft stays.
            editor.update(cx, |ed, cx| ed.not_refused(cx));
            return;
        }
        let s = self.sessions.get_mut(key).unwrap();
        s.halted = false;
        s.redirect = Some(Redirect {
            request,
            message: message.clone(),
            refused: false,
            sent: None,
            after_turn: false,
        });
        s.queued.push_back(message);
        editor.update(cx, |ed, cx| ed.sent(w, cx));
        self.save_unsent(cx);
        self.flush();
    }

    /// The refusal did not go through. Its message goes back to where it came from.
    fn take_back(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.get_mut(key) else {
            return;
        };
        let Some(message) = s.redirect.take().map(|r| r.message) else {
            return;
        };
        // It is gone if the user removed or edited it meanwhile.
        let Some(index) = s.queued.iter().rposition(|m| *m == message) else {
            return;
        };
        s.queued.take_at(index);
        let editor = s.views.as_ref().map(|v| v.editor.clone());
        let (text, blocks) = message.clone();
        if let Some(text) =
            editor.and_then(|ed| ed.update(cx, |ed, cx| ed.restore_prompt(text, blocks, w, cx)))
        {
            if let Some(entry) = self.catalog.get_mut(key) {
                entry.draft = text;
                self.dirty = true;
            }
        } else {
            self.unsent.hold(key, [message]);
        }
        self.save_unsent(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[gpui_kit::test]
    fn worker_replay_precedes_queued_updates_and_restores_children(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (app, cx) = lifecycle::tests::open(cx);
        app.update_in(cx, |app, w, cx| {
            let mut jobs = state_tests::serve(app);
            let key = lifecycle::tests::add(app, "root", true, w, cx);
            let s = app.sessions.get_mut(&key).unwrap();
            app.aliases.remove(&s.alias);
            s.alias.clear();
            s.state.revision = 100;
            assert!(app.connect(&key, json!("resume"), false));
            let (args, done) = state_tests::take(&mut jobs, "acp_connect").remove(0);
            let alias = args["connectionId"].as_str().unwrap().to_owned();
            let chunk = |text: &str| {
                json!({"connectionId":alias,"kind":"update","data":{
                    "sessionId":"root","update":{"sessionUpdate":"agent_message_chunk",
                    "messageId":"msg","content":{"text":text}}
                }})
            };
            let mut wire = json!({"sessionId":"root","meshReplayTruncated":true,"meshReplay":[
                chunk("A"),
                {"kind":"update","connectionId":alias,"data":{"sessionId":"child",
                    "update":{"sessionUpdate":"state_update","state":"running"}}}
            ]});
            let done = prepare_replay(alias.clone(), false, &mut wire, done);
            assert!(wire.get("meshReplay").is_none());
            app.events("acp-events", json!([chunk("B")]), w, cx);
            done(app, Ok(wire), w, cx);
            let s = &app.sessions[&key];
            assert!(s.prepared_replay.is_none());
            assert!(s.connected() && s.state.truncated);
            assert_eq!(s.state.turns[0].reply, "AB");
            assert!(s.state.turns[0].revision > 100);
            assert_eq!(app.background(&key).agents, 1);
        });
    }

    #[::core::prelude::v1::test]
    fn resumes_require_an_exact_identity_but_forks_get_a_new_one() {
        let wire = json!({"sessionId":"child"});
        assert!(!valid_identity(Some("parent"), &wire));
        assert!(valid_identity(Some("child"), &wire));
        assert!(valid_identity(None, &wire));
        assert!(!valid_identity(None, &json!({"sessionId":""})));
    }
    #[::core::prelude::v1::test]
    fn resumed_titles_ignore_ids_and_agent_notices_and_preserve_renames() {
        let mut entry = Entry::default();
        entry.session_id = Some("uuid".into());
        entry.title = "uuid".into();
        let mut state = Transcript::default();
        state.connected(&json!({"sessionId":"uuid"}));
        state.submit(
            "[Kernel message from agent \"child\"]\nnotice".into(),
            false,
        );
        state.submit("  Review this\nmore".into(), false);
        assert!(update_title(&mut entry, &state));
        assert_eq!(entry.title, "Review this");
        entry.title = "Manual".into();
        assert!(!update_title(&mut entry, &state));
        assert_eq!(first_line(&"🍎".repeat(90)).chars().count(), 80);
    }
    #[::core::prelude::v1::test]
    fn root_title_replaces_prompt_and_updates_again_without_reordering() {
        let mut e = Entry::default();
        e.session_id = Some("root".into());
        e.workspace_draft = true;
        let mut t = Transcript::default();
        t.connected(&json!({"sessionId":"root","connectionId":"viewer"}));
        let info = |session: &str, title: Value| json!({"kind":"update","connectionId":"viewer","data":{"sessionId":session,"update":{"sessionUpdate":"session_info_update","title":title}}});
        t.submit("first prompt".into(), false);
        assert!(update_title(&mut e, &t));
        assert_eq!(e.display_title(), "first prompt");
        let time = e.saved_at.clone();
        for name in ["Generated title", &"a".repeat(110)] {
            t.event(&info("root", json!(format!(" {name} "))));
            assert!(update_title(&mut e, &t));
            assert_eq!(view::title(&e), name);
            assert_eq!(e.saved_at, time);
            assert!(!update_title(&mut e, &t));
        }
        t.event(&info("child", json!("child")));
        assert!(!update_title(&mut e, &t));
        t.event(&info("root", Value::Null));
        assert!(!update_title(&mut e, &t));
        e.branch = Some(json!({"root":"parent"}));
        t.event(&info("root", json!("branch")));
        assert!(!update_title(&mut e, &t));
    }

    #[::core::prelude::v1::test]
    fn early_title_is_visible_but_does_not_publish_an_empty_draft() {
        let mut e = Entry::default();
        e.session_id = Some("root".into());
        e.workspace_draft = true;
        let mut t = Transcript::default();
        t.event(&json!({"kind":"update","data":{"sessionId":"root","update":{"sessionUpdate":"session_info_update","title":"Early"}}}));
        t.connected(&json!({"sessionId":"root"}));
        assert_eq!(root_title(&e, &t), Some("Early"));
        assert!(!update_title(&mut e, &t));
        assert!(e.workspace_draft);
        t.submit("hello".into(), false);
        assert!(update_title(&mut e, &t));
        assert_eq!(e.title, "Early");
        assert!(!e.workspace_draft);
    }

    #[::core::prelude::v1::test]
    fn negotiated_steering_only() {
        let mut wire = json!({"sessionId":"s"});
        assert!(prompt(&wire, &[], true).is_none());
        wire["capabilities"] =
            json!({"session":{"inject":{"modes":["steer"],"steerInStream":["finish"]}}});
        assert_eq!(
            prompt(&wire, &[], true).unwrap()["method"],
            "session/inject"
        );
        wire["capabilities"]["session"]["prompt"] = json!({"delivery":{"steer":{}}});
        assert_eq!(
            prompt(&wire, &[], true).unwrap()["params"]["delivery"],
            "steer"
        );
        assert!(prompt(&wire, &[], false).unwrap()["params"]["delivery"].is_null());
    }
}
