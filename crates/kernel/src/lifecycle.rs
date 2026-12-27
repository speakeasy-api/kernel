//! Ending work: archiving and closing sessions, leaving a view and quitting.
//! Reversible steps happen at once and offer an undo. Anything that would stop
//! an agent or lose a conversation asks first.
use super::*;
use dock::Background;
use notices::Severity;
use ui::Kind;
use unsent::Message;

// The detached session host only exists on Unix desktops.
const QUIT_ENDS_AGENTS: bool = cfg!(not(unix));
const STOP_GRACE: Duration = Duration::from_secs(8);
const NOTICE_TIME: Duration = Duration::from_secs(12);
// Archive changes and remote activity arrive in separate polls. Wait for them to
// agree before undoing an archive made on another device.
const REMOTE_SETTLE: Duration = Duration::from_secs(12);
const LIVE_SETTLE: Duration = Duration::from_secs(2);

#[derive(Clone, PartialEq)]
pub(super) enum Action {
    Archive(String),
    Close(String),
    Quit,
}
impl Action {
    pub(super) fn heading(&self) -> &'static str {
        match self {
            Action::Archive(_) => "Archive this session?",
            Action::Close(_) => "End agent process?",
            Action::Quit => "Quit Kernel?",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Work {
    Idle,
    Background,
    Working,
    Question,
    Approval,
}
impl Work {
    fn of(session: &Session, background: Background) -> Self {
        if let Some(request) = session.state.pending.first() {
            if request["kind"] == "permission" {
                Work::Approval
            } else {
                Work::Question
            }
        } else if session.state.running || session.state.compacting {
            Work::Working
        } else if background.total() > 0 {
            Work::Background
        } else {
            Work::Idle
        }
    }
    fn reported(state: Option<&str>) -> Self {
        match state {
            Some("attention" | "waiting") => Work::Question,
            Some("working") => Work::Working,
            _ => Work::Idle,
        }
    }
    fn says(self, background: Background) -> String {
        match self {
            Work::Idle => "is idle",
            Work::Background => return format!("still has {} working", background.count()),
            Work::Working => "is still working",
            Work::Question => "is waiting for your answer",
            Work::Approval => "is waiting for your approval",
        }
        .into()
    }
}

// Agents that cannot resume keep their conversation only while they run.
fn resumable(entry: &Entry, session: Option<&Session>) -> bool {
    match session.filter(|s| s.connected()) {
        Some(s) => s.wire["capabilities"]["session"]["resume"].is_object(),
        None => entry
            .features
            .as_ref()
            .is_none_or(|features| features["resume"] != false),
    }
}

struct Stop {
    waiting: HashSet<String>,
    ending: HashSet<String>,
    archive: bool,
    // The machine went offline before the agent confirmed that it stopped.
    lost: bool,
    // The user was looking at one of these sessions.
    reopen: bool,
    deadline: Instant,
}

#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    Done,
    End,
    Fail,
}

// `work` is `None` once the process has gone.
fn step(work: Option<Work>, archive: bool, ending: bool, late: bool) -> Step {
    match work {
        None => Step::Done,
        Some(_) if ending => Step::Wait,
        // Archiving stops the work. The process stays, as it does for idle sessions.
        Some(Work::Idle) if archive => Step::Done,
        Some(_) if archive && late => Step::Fail,
        Some(_) if archive => Step::Wait,
        Some(work) if work > Work::Background && !late => Step::Wait,
        Some(_) => Step::End,
    }
}

// Something is really lost only if Kernel cannot bring it back next time.
#[derive(Debug, Default, PartialEq)]
struct Losses {
    working: usize,
    conversations: usize,
    messages: usize,
    drafts: usize,
    reports: usize,
}
impl Losses {
    fn lines(&self) -> Vec<String> {
        let line = |n: usize, one: &str, many: &str| match n {
            0 => None,
            1 => Some(one.to_owned()),
            n => Some(many.replace("{n}", &n.to_string())),
        };
        [
            line(
                self.working,
                "1 session is still working. Quitting stops it.",
                "{n} sessions are still working. Quitting stops them.",
            ),
            line(
                self.conversations,
                "1 conversation cannot be reopened after its agent stops.",
                "{n} conversations cannot be reopened after their agents stop.",
            ),
            line(
                self.messages,
                "1 queued message could not be saved and will be lost.",
                "{n} queued messages could not be saved and will be lost.",
            ),
            line(
                self.drafts,
                "1 draft could not be saved and will be lost.",
                "{n} drafts could not be saved and will be lost.",
            ),
            line(
                self.reports,
                "1 message between agents has not been delivered and will be lost.",
                "{n} messages between agents have not been delivered and will be lost.",
            ),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

fn local_losses<'a>(
    sessions: impl Iterator<Item = (&'a Session, Work)>,
    ends_agents: bool,
) -> Losses {
    let mut losses = Losses::default();
    for (session, work) in sessions {
        if !ends_agents || !session.route.is_empty() || !session.connected() {
            continue;
        }
        losses.working += usize::from(work > Work::Idle);
        losses.conversations += usize::from(
            !session.state.turns.is_empty()
                && !session.wire["capabilities"]["session"]["resume"].is_object(),
        );
    }
    losses
}

pub(super) fn unsent_label(n: usize) -> String {
    if n == 1 {
        "1 unsent message".into()
    } else {
        format!("{n} unsent messages")
    }
}

/// What the button on a notice does.
pub(super) enum Offer {
    Unarchive {
        key: String,
        before: Vec<(String, bool)>,
        reopen: bool,
    },
    Open(String),
    Restore(String, usize, Message),
}
impl Offer {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Offer::Open(_) => "Open",
            _ => "Undo",
        }
    }
}

#[derive(Default)]
pub(super) struct Lifecycle {
    stops: HashMap<String, Stop>,
    woken: HashMap<String, Instant>,
    // Activity of local agents that this window has not attached to.
    local: Value,
    polling: bool,
    pub(super) recovering_local: bool,
    focus: Option<FocusHandle>,
    // How many other devices have the session open whose end is being asked about.
    others: Option<u64>,
}

/// From this version, a host ends a process that other devices still view, and
/// can say how many those are.
const ENDS_FOR_ALL: u64 = 9;

impl Kernel {
    // The second value is whether this window can stop the work itself.
    fn work(&self, entry: &Entry) -> (Work, bool) {
        if let Some(s) = self.sessions.get(&entry.key).filter(|s| s.connected()) {
            return (Work::of(s, self.background(&entry.key)), true);
        }
        (Work::reported(self.reported(entry)), false)
    }

    /// The state of a local agent that this window has not attached to.
    pub(super) fn local_state(&self, entry: &Entry) -> Option<&str> {
        let id = entry.session_id.as_ref()?;
        let local = &self.lifecycle.local;
        local[id].as_str().filter(|_| entry.host.is_empty())
    }

    /// Whether the conversation can go on after its agent process ends.
    pub(super) fn resumes(&self, key: &str) -> bool {
        let entry = self.catalog.get(key);
        entry.is_some_and(|e| resumable(e, self.sessions.get(key)))
    }

    fn named(&self, key: &str) -> String {
        self.catalog
            .get(key)
            .map(|e| self.session_title(e))
            .unwrap_or_else(|| "This session".into())
    }

    /// Queued messages wait for the user instead of the agent.
    pub(super) fn hold_queue(&mut self, key: &str) {
        self.edit_moved(key, self.unsent.count(key));
        if let Some(s) = self.sessions.get_mut(key)
            && !s.queued.is_empty()
        {
            let queued = std::mem::take(&mut s.queued);
            self.unsent.hold(key, queued);
        }
    }

    pub(super) fn is_stopping(&self, key: &str) -> bool {
        self.lifecycle
            .stops
            .values()
            .any(|s| s.waiting.contains(key))
    }

    pub(super) fn ending_process(&self, key: &str) -> bool {
        self.lifecycle
            .stops
            .get(key)
            .is_some_and(|stop| !stop.archive)
    }

    fn ask(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        self.show(Panel::Confirm(action), w, cx);
        // Start on the safe answer, so Enter never stops anything by default.
        let focus = cx.focus_handle();
        w.focus(&focus, cx);
        self.lifecycle.focus = Some(focus);
    }

    // Archive

    fn busy_family(&self, key: &str) -> Vec<(String, Work, bool)> {
        self.catalog
            .family(key)
            .into_iter()
            .filter_map(|key| {
                let (work, attached) = self.work(self.catalog.get(&key)?);
                (work > Work::Idle).then_some((key, work, attached))
            })
            .collect()
    }

    /// A session whose only work goes on until its process ends.
    fn unstoppable(&self, busy: &[(String, Work, bool)]) -> Option<String> {
        busy.iter()
            .find(|(key, work, _)| *work == Work::Background && !self.background_stoppable(key))
            .map(|(key, ..)| key.clone())
    }

    pub(super) fn archive_session(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy_family(key).is_empty() {
            self.archive_now(key, w, cx);
        } else {
            self.ask(Action::Archive(key.into()), w, cx);
        }
    }

    fn archive_now(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        if self.archive_family(key, "Archived “{}”.", false) {
            self.show(Panel::Workspace, w, cx);
        }
        self.sync(w, cx);
    }

    /// Returns whether the session on screen was archived.
    fn archive_family(&mut self, key: &str, by: &'static str, reopen: bool) -> bool {
        let title = self.named(key);
        let before: Vec<_> = self
            .catalog
            .family(key)
            .into_iter()
            .filter_map(|key| Some((key.clone(), self.catalog.get(&key)?.archived)))
            .collect();
        for (key, _) in &before {
            self.hold_queue(key);
        }
        self.set_archived(key, true);
        let left = self.current().is_some_and(|entry| entry.archived);
        if left {
            self.catalog.active = None;
        }
        let waiting: usize = before.iter().map(|(key, _)| self.unsent.count(key)).sum();
        let text = if waiting == 0 {
            by.replace("{}", &title)
        } else {
            let said = by.replace("{}", &title);
            format!("{said} {} kept with it.", unsent_label(waiting))
        };
        let offer = Offer::Unarchive {
            key: key.into(),
            before,
            reopen: reopen || left,
        };
        let notices = &mut self.notices;
        notices.offer(Severity::Info, text, offer, Some(NOTICE_TIME));
        left
    }

    /// An agent may tidy up its own sessions, but never the user's open work.
    pub(super) fn archive_managed(&mut self, key: &str) -> Result<(), String> {
        for key in self.catalog.family(key) {
            let Some(entry) = self.catalog.get(&key) else {
                continue;
            };
            if self.work(entry).0 > Work::Idle {
                return Err("A version of this session is still working.".into());
            }
            if self.unsent.count(&key) > 0
                || self
                    .sessions
                    .get(&key)
                    .is_some_and(|s| !s.queued.is_empty())
                || !entry.draft.trim().is_empty()
                || entry.draft_files > 0
            {
                return Err("The user has an unsent message in this session.".into());
            }
        }
        self.archive_family(key, "An agent archived “{}”.", false);
        Ok(())
    }

    fn unarchive(
        &mut self,
        key: &str,
        before: Vec<(String, bool)>,
        reopen: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (key, archived) in before {
            if let Some(entry) = self.catalog.get_mut(&key) {
                entry.archived = archived;
            }
        }
        self.dirty = true;
        self.publish(key);
        // Return to it only if the user has not opened something else.
        if reopen && self.active().is_none() {
            self.select(key, w, cx);
        }
        self.sync(w, cx);
    }

    /// Work must stay visible, whoever started it.
    pub(super) fn resurface(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.catalog.get(key).filter(|e| e.archived) else {
            return;
        };
        let text = format!(
            "Restored “{}” from the archive because it {}.",
            self.session_title(entry),
            self.work(entry).0.says(self.background(key))
        );
        self.set_archived(key, false);
        let offer = Offer::Open(key.into());
        self.notices
            .offer(Severity::Info, text, offer, Some(NOTICE_TIME));
        cx.notify();
    }

    fn watch_archive(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut woken = std::mem::take(&mut self.lifecycle.woken);
        let mut ready = Vec::new();
        let mut seen = HashSet::new();
        for entry in self.catalog.visible().into_iter().filter(|e| e.archived) {
            let (work, attached) = self.work(entry);
            if work == Work::Idle {
                continue;
            }
            seen.insert(entry.key.clone());
            let since = *woken.entry(entry.key.clone()).or_insert(now);
            let settle = if attached { LIVE_SETTLE } else { REMOTE_SETTLE };
            if now - since >= settle {
                ready.push(entry.key.clone());
            }
        }
        woken.retain(|key, _| seen.contains(key));
        self.lifecycle.woken = woken;
        for key in ready {
            self.resurface(&key, cx);
        }
    }

    // End the process

    /// Ends the agent process with everything it runs, for every device that has
    /// the session open.
    pub(super) fn close_session(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let (Some(entry), Some(s)) = (self.catalog.get(key), self.sessions.get(key)) else {
            return;
        };
        if self.foreign(&entry.host) {
            // Its agent is the owner's to end.
            self.close_now(key, false, false);
        } else if s.connecting {
            self.warn(
                Some(key),
                "This session is still connecting. Try again in a moment.",
            );
        } else if !s.connected() {
            self.drop_session(key, cx);
        } else if self.work(entry).0 > Work::Idle || !resumable(entry, Some(s)) {
            self.ask_to_end(key, None, w, cx);
            if self.ends_for_all(key) {
                self.rpc(key, "acp_viewers", json!({}), |app, key, others, _, cx| {
                    if app.panel == Panel::Confirm(Action::Close(key)) {
                        app.lifecycle.others = others.ok().and_then(|n| n.as_u64());
                        cx.notify();
                    }
                });
            }
        } else if self.ends_for_all(key) {
            // Nothing is lost here, but another device may be using it.
            self.rpc(key, "acp_viewers", json!({}), |app, key, others, w, cx| {
                if others.as_ref().is_err_and(|e| sessions::host_rejected(e)) {
                    app.drop_session(&key, cx);
                    cx.notify();
                    return;
                }
                let others = others.ok().and_then(|n| n.as_u64());
                let idle = |e| app.work(e).0 == Work::Idle;
                if others == Some(0) && app.catalog.get(&key).is_some_and(idle) {
                    app.close_now(&key, true, false);
                } else {
                    app.ask_to_end(&key, others, w, cx);
                }
                cx.notify();
            });
        } else {
            self.close_now(key, true, false);
        }
        cx.notify();
    }

    fn ask_to_end(
        &mut self,
        key: &str,
        others: Option<u64>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lifecycle.others = others;
        self.ask(Action::Close(key.into()), w, cx);
    }

    fn ends_for_all(&self, key: &str) -> bool {
        let s = self.sessions.get(key);
        s.is_some_and(|s| s.wire["hostProtocol"].as_u64() >= Some(ENDS_FOR_ALL))
    }

    /// Without other machines, nobody else can have a session open.
    fn shared(&self) -> bool {
        self.mesh["network"].as_str().is_some_and(|n| !n.is_empty())
    }

    /// What ending the process means for other devices.
    fn others_lose(&self, key: &str) -> Option<String> {
        if !self.ends_for_all(key) {
            return self.shared().then(|| "It runs in an older version of Kernel. If another device has it open, the agent goes on until you end it there too.".into());
        }
        match self.lifecycle.others {
            Some(0) => None,
            Some(1) => Some("Another device has this session open and loses it too.".into()),
            Some(n) => Some(format!(
                "{n} other devices have this session open and lose it too."
            )),
            None => self
                .shared()
                .then(|| "Any other device that has it open loses it too.".into()),
        }
    }

    /// Leaves the session, which ends its process unless another device has it
    /// open. With `end`, which only the user may confirm, it ends in any case.
    pub(super) fn close_now(&mut self, key: &str, announce: bool, end: bool) {
        self.hold_queue(key);
        let known = self.ends_for_all(key);
        if let Some(s) = self.sessions.get_mut(key) {
            s.closing = true;
        }
        self.rpc(
            key,
            "acp_disconnect",
            if end && known {
                json!({"end":true})
            } else {
                json!({})
            },
            move |app, key, result, w, cx| match result {
                Ok(reply) => {
                    let title = app.named(&key);
                    // The host tells ending the process from only leaving it.
                    let ended = reply["ended"] == true || !known && !app.shared();
                    if announce && !ended {
                        let why = if known {
                            "Its agent goes on, because another device has it open."
                        } else {
                            "It runs in an older version of Kernel, so its agent goes on if another device has it open."
                        };
                        app.inform(None, format!("Closed “{title}” on this device. {why}"));
                    }
                    app.drop_session(&key, cx);
                    if announce
                        && ended
                        && let Some(entry) = app.catalog.get(&key)
                        && resumable(entry, None)
                    {
                        let mut text =
                            format!("Ended the agent of “{title}”. The conversation is saved.");
                        let waiting = app.unsent.count(&key);
                        if waiting > 0 {
                            text = format!("{text} {} kept.", unsent_label(waiting));
                        }
                        let offer = Offer::Open(key);
                        app.notices
                            .offer(Severity::Info, text, offer, Some(NOTICE_TIME));
                    }
                    app.advance_stops(w, cx);
                }
                Err(e) if sessions::host_rejected(&e) => {
                    // There is no attached process to close on this route.
                    app.drop_session(&key, cx);
                    app.advance_stops(w, cx);
                }
                Err(e) => {
                    app.sessions.get_mut(&key).unwrap().closing = false;
                    app.lifecycle.stops.retain(|_, s| !s.waiting.contains(&key));
                    app.fail(Some(&key), "Could not end the agent process.", &e);
                }
            },
        );
    }

    /// Forget a connection but keep everything the user has not sent.
    pub(super) fn drop_session(&mut self, key: &str, cx: &App) {
        self.leave_preview(key);
        self.hold_undelivered(key);
        self.hold_queue(key);
        self.stash_draft_files(key, cx);
        if let Some(s) = self.sessions.remove(key) {
            self.aliases.remove(&s.alias);
        }
        if let Some(entry) = self.catalog.get_mut(key) {
            self.dirty |= entry.resume_after_crash.take().is_some();
            entry.unseen = None;
        }
        // The last poll can still describe the process that just ended.
        if let Some(entry) = self.catalog.get(key)
            && let Some(id) = &entry.session_id
        {
            let states = if entry.host.is_empty() {
                Some(&mut self.lifecycle.local)
            } else {
                self.hosts
                    .get_mut(&entry.host)
                    .and_then(|host| host.get_mut("states"))
            };
            if let Some(states) = states.and_then(Value::as_object_mut) {
                states.remove(id);
            }
        }
        if self.active() == Some(key) {
            self.catalog.active = None;
            self.dirty = true;
        }
    }

    // Stop first, then close or archive

    pub(super) fn begin_stop(
        &mut self,
        key: &str,
        busy: Vec<String>,
        archive: bool,
        cx: &mut Context<Self>,
    ) {
        if self.lifecycle.stops.contains_key(key) {
            return;
        }
        for key in &busy {
            // An idle agent would otherwise start on the next queued message.
            self.hold_queue(key);
            if self
                .sessions
                .get(key)
                .is_some_and(|s| s.state.running || !s.state.pending.is_empty())
            {
                self.cancel(key, cx);
            }
            if archive {
                self.stop_background(key, cx);
            }
        }
        self.lifecycle.stops.insert(
            key.into(),
            Stop {
                reopen: self
                    .active()
                    .is_some_and(|active| busy.iter().any(|key| key == active)),
                waiting: busy.into_iter().collect(),
                ending: HashSet::new(),
                archive,
                lost: false,
                deadline: Instant::now() + STOP_GRACE,
            },
        );
    }

    /// A session that is out of reach did not necessarily stop.
    pub(super) fn lose_stop(&mut self, key: &str) {
        for stop in self.lifecycle.stops.values_mut() {
            stop.lost |= stop.waiting.contains(key);
        }
    }

    pub(super) fn advance_stops(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut end = Vec::new();
        let mut stopped = Vec::new();
        for (origin, mut stop) in std::mem::take(&mut self.lifecycle.stops) {
            if stop.lost {
                let title = self.named(&origin);
                let but = if stop.archive {
                    ", so it was not archived"
                } else {
                    ""
                };
                self.warn(
                    None,
                    format!("The machine of “{title}” went offline before the agent stopped{but}. It may still be running."),
                );
                continue;
            }
            let mut failed = false;
            for key in stop.waiting.clone() {
                let session = self.sessions.get(&key).filter(|s| s.connected());
                let work = session.map(|s| Work::of(s, self.background(&key)));
                let ending = stop.ending.contains(&key);
                match step(work, stop.archive, ending, now >= stop.deadline) {
                    Step::Wait => (),
                    Step::Done => {
                        stop.waiting.remove(&key);
                    }
                    Step::End => {
                        stop.ending.insert(key.clone());
                        end.push(key);
                    }
                    Step::Fail => failed = true,
                }
            }
            if failed {
                let title = self.named(&origin);
                self.warn(
                    None,
                    format!("“{title}” did not stop, so it was not archived. You can end its agent process in the session actions."),
                );
            } else if !stop.waiting.is_empty() {
                self.lifecycle.stops.insert(origin, stop);
            } else if stop.archive {
                stopped.push((origin, stop.reopen));
            }
        }
        for key in end {
            self.close_now(&key, true, true);
        }
        for (key, reopen) in stopped {
            let left = self.archive_family(&key, "Stopped and archived “{}”.", reopen);
            if left && self.panel == Panel::None {
                self.show(Panel::Workspace, w, cx);
            }
            cx.notify();
        }
    }

    // Leave and quit

    /// Step back one view. The agent keeps working.
    pub(super) fn leave_view(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        match self.panel {
            Panel::None if self.reviewing() => self.close_environment(w, cx),
            Panel::None => {
                if self.cancel_preview(w, cx) || self.close_roster() || self.active().is_none() {
                    return;
                }
                self.catalog.active = None;
                self.restore_key = None;
                self.dirty = true;
                self.show(Panel::Workspace, w, cx);
                self.sync(w, cx);
            }
            Panel::Workspace if self.session().is_none() => (),
            Panel::File => self.leave_file(w, cx),
            _ => self.show(Panel::None, w, cx),
        }
    }

    fn losses(&self, cx: &App) -> Losses {
        let mut losses = local_losses(
            self.sessions
                .iter()
                .map(|(key, s)| (s, Work::of(s, self.background(key)))),
            QUIT_ENDS_AGENTS,
        );
        losses.messages = self.unsent.unsaved(&self.sessions);
        losses.drafts = self
            .catalog
            .sessions
            .iter()
            .filter(|e| {
                let files = || {
                    let views = self.sessions.get(&e.key).and_then(|s| s.views.as_ref());
                    views.is_some_and(|v| v.editor.read(cx).draft_stamp() != 0)
                };
                !self.can_save && !e.draft.trim().is_empty()
                    || !self.unsent.saves(&e.key) && files()
            })
            .count();
        losses.reports = self.dispatch.undelivered();
        losses
    }

    // On a normal quit only surviving processes should be reattached. In
    // particular, let the keeper retire idle agents while Kernel is closed.
    fn clean_quit(&mut self) {
        for entry in &mut self.catalog.sessions {
            self.dirty |= entry.resume_after_crash.take().is_some();
        }
        self.flush();
    }

    /// Whether the window may close now. Otherwise asks the user first.
    pub(super) fn may_quit(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.benchmarking || self.losses(cx) == Losses::default() {
            self.clean_quit();
            return true;
        }
        // Holding the shortcut repeats it, so asking again is not an answer.
        if self.panel != Panel::Confirm(Action::Quit) {
            self.ask(Action::Quit, w, cx);
            cx.notify();
        }
        false
    }

    // Periodic work

    pub(super) fn lifecycle_tick(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.benchmarking {
            return;
        }
        if self.tick % 4 == 0 {
            self.open_unsent(cx);
        }
        self.check_offers(cx);
        self.advance_stops(w, cx);
        self.watch_archive(cx);
        // Restored sessions stay watched until they are attached or done.
        let watched = |e: &Entry| {
            e.host.is_empty()
                && !self.sessions.get(&e.key).is_some_and(Session::connected)
                && (e.archived || self.local_state(e).is_some())
        };
        if cfg!(desktop)
            && self.tick % 8 == 0
            && !self.lifecycle.polling
            && self.catalog.sessions.iter().any(watched)
        {
            self.lifecycle.polling = true;
            self.call("", "acp_states", json!({}), |app, result, _, _| {
                app.lifecycle.polling = false;
                app.lifecycle.local = result.unwrap_or_default();
            });
        }
        self.save_unsent(cx);
    }

    // Notices

    fn check_offers(&mut self, cx: &mut Context<Self>) {
        let catalog = &self.catalog;
        let open = self.session().and(self.active()).map(str::to_owned);
        let changed = self.notices.retain_offers(|offer| match offer {
            Offer::Unarchive { key, .. } => catalog.get(key).is_some_and(|e| e.archived),
            Offer::Open(key) => open.as_ref() != Some(key) && catalog.get(key).is_some(),
            Offer::Restore(key, ..) => catalog.get(key).is_some(),
        });
        if changed {
            cx.notify();
        }
    }

    pub(super) fn unsent_notice(&mut self, restored: &[(String, usize)]) {
        let Some((key, _)) = restored.first() else {
            return;
        };
        let total = restored.iter().map(|(_, n)| n).sum();
        let place = if restored.len() == 1 {
            format!("“{}”", self.named(key))
        } else {
            format!("{} sessions", restored.len())
        };
        let text = format!(
            "{} from last time in {place}. Nothing is sent until you choose.",
            unsent_label(total)
        );
        let offer = Offer::Open(key.clone());
        self.notices.offer(Severity::Warning, text, offer, None);
    }

    pub(super) fn accept(&mut self, id: usize, w: &mut Window, cx: &mut Context<Self>) {
        match self.notices.take_offer(id) {
            Some(Offer::Unarchive {
                key,
                before,
                reopen,
            }) => self.unarchive(&key, before, reopen, w, cx),
            Some(Offer::Open(key)) => self.select(&key, w, cx),
            Some(Offer::Restore(key, index, message)) => self.unsent.insert(&key, index, message),
            None => (),
        }
        cx.notify();
    }

    fn undoable(&self) -> Option<(usize, &Offer)> {
        self.notices
            .latest_offer(|offer| !matches!(offer, Offer::Open(_)))
    }
    pub(super) fn undo_label(&self) -> Option<&'static str> {
        Some(match self.undoable()?.1 {
            Offer::Restore(..) => "Undo removing the message",
            _ => "Undo archive",
        })
    }
    pub(super) fn undo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.undoable().map(|(id, _)| id) {
            self.accept(id, w, cx);
        }
    }

    pub(super) fn stopping(&self) -> impl Iterator<Item = String> + '_ {
        self.lifecycle.stops.keys().map(|key| self.named(key))
    }

    // Confirmation

    pub(super) fn confirm_body(&self, action: &Action, cx: &mut Context<Self>) -> Div {
        let mut lines = Vec::new();
        let mut kind = Kind::Danger;
        let (keep, go) = match action {
            Action::Archive(key) => {
                let busy = self.busy_family(key);
                for (key, work, _) in &busy {
                    lines.push(format!(
                        "“{}” {}.",
                        self.named(key),
                        work.says(self.background(key))
                    ));
                }
                if busy.is_empty() {
                    kind = Kind::Primary;
                    lines.push("It has finished. You can restore it from Archived.".into());
                    ("Keep", "Archive")
                } else if busy.iter().any(|(_, _, attached)| !attached) {
                    kind = Kind::Primary;
                    lines.push(
                        "Kernel is not connected to it. Open it to stop it before archiving."
                            .into(),
                    );
                    ("Cancel", "Open session")
                } else if self.unstoppable(&busy).is_some() {
                    lines.push("Its background work can’t be stopped separately. End the agent process to stop it, then archive the session.".into());
                    ("Keep working", "End agent process…")
                } else {
                    lines.push("Stopping interrupts the work. The conversation and any unsent messages are kept, and you can restore it from Archived.".into());
                    ("Keep working", "Stop and archive")
                }
            }
            Action::Close(key) => {
                let entry = self.catalog.get(key);
                let work = entry.map_or(Work::Idle, |e| self.work(e).0);
                let title = self.named(key);
                if work > Work::Idle {
                    lines.push(format!("“{title}” {}.", work.says(self.background(key))));
                    lines.push("Ending the process stops all of its work.".into());
                } else {
                    lines.push(format!("This ends the agent process of “{title}”."));
                }
                lines.extend(self.others_lose(key));
                lines.push(
                    if self.resumes(key) {
                        "The conversation is saved. Select it in the sidebar to resume."
                    } else {
                        "This agent cannot resume conversations. You will not be able to continue this one."
                    }
                    .into(),
                );
                let queued = self.sessions.get(key).map_or(0, |s| s.queued.len());
                let waiting = self.unsent.count(key) + queued;
                if waiting > 0 {
                    lines.push(format!("{} will be kept.", unsent_label(waiting)));
                }
                if work > Work::Idle {
                    ("Keep working", "Stop and end process")
                } else {
                    ("Keep running", "End process")
                }
            }
            Action::Quit => {
                lines = self.losses(cx).lines();
                if lines.is_empty() {
                    kind = Kind::Primary;
                    lines.push("Nothing will be lost.".into());
                }
                ("Cancel", "Quit")
            }
        };
        let action = action.clone();
        col()
            .child(view::dialog_text().children(lines.into_iter().map(|line| div().child(line))))
            .child(
                view::dialog_actions()
                    .child(
                        ui::button("keep", keep, Kind::Secondary)
                            .when_some(self.lifecycle.focus.as_ref(), |el, focus| {
                                el.track_focus(focus)
                            })
                            .on_click(cx.listener(|app, _, w, cx| app.show(Panel::None, w, cx))),
                    )
                    .child(ui::button("confirm", go, kind).on_click(
                        cx.listener(move |app, _, w, cx| app.confirmed(action.clone(), w, cx)),
                    )),
            )
    }

    // The agent may have finished while the question was open. Decide again.
    fn confirmed(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        self.show(Panel::None, w, cx);
        match action {
            Action::Archive(key) => {
                let busy = self.busy_family(&key);
                if let Some((other, _, _)) = busy.iter().find(|(_, _, attached)| !attached) {
                    self.select(other, w, cx);
                } else if busy.is_empty() {
                    self.archive_now(&key, w, cx);
                } else if let Some(other) = self.unstoppable(&busy) {
                    // It asks for itself, because it can lose the conversation.
                    self.close_session(&other, w, cx);
                } else {
                    let busy = busy.into_iter().map(|(key, _, _)| key).collect();
                    self.begin_stop(&key, busy, true, cx);
                }
            }
            Action::Close(key) => {
                let busy = |e| self.work(e).0 > Work::Idle;
                if self.catalog.get(&key).is_some_and(busy) {
                    self.begin_stop(&key, vec![key.clone()], false, cx);
                } else {
                    self.close_now(&key, true, true);
                }
            }
            Action::Quit => {
                self.clean_quit();
                cx.quit();
            }
        }
        self.advance_stops(w, cx);
        cx.notify();
    }

    // Held messages

    pub(super) fn held_view(&self, w: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let key = self.active()?.to_owned();
        let session = self.session()?;
        let agents = if session.halted {
            self.dispatch.waiting(&session.alias)
        } else {
            0
        };
        let empty = unsent::Queue::default();
        let held = self.unsent.held(&key).unwrap_or(&empty);
        if held.is_empty() && agents == 0 {
            return None;
        }
        let editing = self.edited_held(&key);
        let ending = self.is_stopping(&key);
        let ready = session.connected() && !ending && session.stopping.is_none();
        let says = if session.stopping.is_some() || ending {
            "You can send once the agent has stopped.".into()
        } else {
            self.waits_for(self.current()?, session)
        };
        let all = key.clone();
        let certain = held.iter().filter(|m| !unsent::doubted(&m.1)).count();
        let mut list = col()
            .id("held")
            .role(Role::Group)
            .aria_label("Messages that were not sent")
            .w_full()
            .max_w(px(780.))
            .max_h(waiting_height(w))
            .overflow_y_scroll()
            .px(px(14.))
            .py(px(6.))
            .border_t_1()
            .border_l_1()
            .border_r_1()
            .border_color(rgb(EDGE))
            .text_size(scaled(12.5))
            .when(agents > 0, |el| {
                let text = if agents == 1 {
                    "1 message from another agent waits until you send something.".into()
                } else {
                    format!("{agents} messages from other agents wait until you send something.")
                };
                el.child(
                    row()
                        .flex_none()
                        .min_h(px(28.))
                        .text_color(rgb(MUTED))
                        .child(text),
                )
            });
        if held.is_empty() {
            return Some(held_frame(w, list));
        }
        list =
            list.child(
                row()
                    .flex_none()
                    .min_h(px(28.))
                    // The explanation gets its own line where there is no room beside it.
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        mono()
                            .flex_none()
                            .text_color(rgb(AMBER))
                            .child(format!("{} · paused", unsent_label(held.len()))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .text_color(rgb(MUTED))
                            .child(says),
                    )
                    .when(ready && certain > 1 && editing.is_none(), |el| {
                        el.child(ui::button("send-all", "Send all", Kind::Quiet).on_click(
                            cx.listener(move |app, _, _, cx| {
                                app.send_held(&all, cx);
                                cx.notify();
                            }),
                        ))
                    }),
            );
        for (index, (text, blocks)) in held.iter().enumerate() {
            // Stop came while this message was being edited.
            if editing == Some(index) {
                list = list.children(self.edit_form(&key, cx));
                continue;
            }
            let files = blocks.iter().filter(|b| b["type"] != "text").count();
            let files = match files {
                0 => String::new(),
                1 => "1 attachment".into(),
                n => format!("{n} attachments"),
            };
            let tool = |id: &'static str, label: &'static str, run: Run| {
                let (key, text) = (key.clone(), text.clone());
                ui::button(id, label, Kind::Quiet).on_click(cx.listener(move |app, _, w, cx| {
                    if let Some(message) = app.unsent.take(&key, index, &text) {
                        run(app, &key, index, message, w, cx);
                    }
                    cx.notify();
                }))
            };
            let doubted = unsent::doubted(blocks);
            let note = (doubted || !files.is_empty()).then(|| {
                row()
                    .flex_wrap()
                    .gap_x(px(8.))
                    .when(doubted, |el| {
                        el.child(
                            div()
                                .text_color(rgb(AMBER))
                                .child("May have reached the agent"),
                        )
                    })
                    .when(!files.is_empty(), |el| {
                        el.child(mono().text_color(rgb(MUTED)).child(files))
                    })
                    .into_any_element()
            });
            let mut tools = Vec::new();
            if ready {
                let send: Run =
                    |app, key, _, message, _, cx| app.send(key, message.0, message.1, cx);
                tools.push(tool("send", "Send", send));
            }
            // One at a time, or the words typed in the other would be lost.
            if editing.is_none() {
                tools.push(tool("edit", "Edit", Self::edit_held));
            }
            tools.push(tool("remove", "Remove", Self::remove_held));
            list = list
                .child(waiting_message(w, text.trim(), note, tools).id(("held-message", index)));
        }
        Some(held_frame(w, list))
    }

    /// Send every held message together, as queued ones are. One by one, the first
    /// would start a turn and the others would wait for its end.
    fn send_held(&mut self, key: &str, cx: &mut Context<Self>) {
        // One that may have arrived needs a decision of its own.
        let mut certain = unsent::Queue::default();
        let mut doubted = Vec::new();
        for message in self.unsent.take_all(key) {
            if unsent::doubted(&message.1) {
                doubted.push(message);
            } else {
                certain.push_back(message);
            }
        }
        self.unsent.hold(key, doubted);
        if let Some((text, blocks)) = certain.take_batch() {
            self.send(key, text, blocks, cx);
        }
    }

    fn remove_held(
        &mut self,
        key: &str,
        index: usize,
        message: Message,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        let title = sessions::prompt_title(&message.0);
        let text = if unsent::doubted(&message.1) {
            format!("Removed “{title}”.")
        } else {
            format!("Removed “{title}”. It was not sent.")
        };
        let offer = Offer::Restore(key.into(), index, message);
        self.notices
            .offer(Severity::Info, text, offer, Some(NOTICE_TIME));
    }

    pub(super) fn edit_held(
        &mut self,
        key: &str,
        index: usize,
        message: Message,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A draft would look as if the agent never had it.
        if unsent::doubted(&message.1) {
            let text = message.0.clone();
            self.unsent.insert(key, index, message);
            self.start_edit(key, true, index, text, w, cx);
            return;
        }
        let (text, blocks) = message.clone();
        let views = self.sessions.get(key).and_then(|s| s.views.as_ref());
        let restored = views.and_then(|views| {
            views
                .editor
                .update(cx, |ed, cx| ed.restore_prompt(text.clone(), blocks, w, cx))
        });
        let Some(text) = restored else {
            self.unsent.insert(key, index, message);
            self.warn(
                Some(key),
                "Send or clear the current draft before editing this one.",
            );
            return;
        };
        if let Some(entry) = self.catalog.get_mut(key) {
            entry.draft = text;
            self.dirty = true;
        }
        self.focus(w, cx);
    }
}

/// Room for two such messages with their actions, before the list scrolls.
pub(super) fn waiting_height(w: &Window) -> Pixels {
    let size = w.viewport_size();
    let room = scaled(240.).to_pixels(w.rem_size());
    room.min(size.height * 0.38)
}

/// A message that has not reached the agent. Its text comes first at every size.
/// Where one line cannot hold everything, the rest moves below the text.
pub(super) fn waiting_message(
    w: &Window,
    text: &str,
    note: Option<AnyElement>,
    tools: Vec<ui::Control>,
) -> Div {
    let text = if text.is_empty() {
        "(attachments)".to_owned()
    } else {
        editor::brief(text).into_owned()
    };
    let note = note.map(|note| div().min_w_0().child(note));
    if cfg!(desktop) && w.viewport_size().width > scaled(760.).to_pixels(w.rem_size()) {
        return row()
            .flex_none()
            .w_full()
            .min_h(px(32.))
            .gap(px(8.))
            .child(div().flex_1().min_w_0().truncate().child(text))
            .children(note)
            .children(tools);
    }
    let tools = row().flex_wrap().justify_end().ml_auto().children(tools);
    col()
        .flex_none()
        .w_full()
        .pt(px(6.))
        .child(
            div()
                .w_full()
                .min_w_0()
                .line_clamp(2)
                .text_ellipsis()
                .child(text),
        )
        .child(
            row()
                .w_full()
                .flex_wrap()
                .justify_between()
                .gap_x(px(8.))
                .children(note)
                .child(tools),
        )
}

fn held_frame(w: &Window, list: Stateful<Div>) -> Div {
    col()
        .w_full()
        .flex_none()
        .items_center()
        .px(editor::composer_edge(w))
        .child(list)
}

type Run = fn(&mut Kernel, &str, usize, Message, &mut Window, &mut Context<Kernel>);

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    // GPUI's glob would shadow the standard attribute.
    use crate::state_tests::{serve, take};
    use ::core::prelude::v1::test;
    use gpui_kit::{KeyUpEvent, TestAppContext, VisualTestContext, component::Root};

    fn session(id: &str, resume: bool) -> Session {
        let mut session = Session {
            alias: format!("alias-{id}"),
            wire: json!({"sessionId":id,"capabilities":{"session":
                if resume { json!({"resume":{}}) } else { json!({}) }}}),
            ..Default::default()
        };
        session.state.connected(&json!({"sessionId":id}));
        session
    }
    pub(crate) fn message(text: &str) -> Message {
        (text.into(), vec![json!({"type":"text","text":text})])
    }

    // Rules

    #[test]
    fn work_reports_what_most_needs_the_user() {
        let mut s = session("a", true);
        let none = Background::default();
        let some = Background {
            agents: 2,
            tasks: 1,
        };
        assert_eq!(Work::of(&s, none), Work::Idle);
        assert_eq!(Work::of(&s, some), Work::Background);
        assert_eq!(
            Work::Background.says(some),
            "still has 2 agents and 1 background task working"
        );
        s.state.compacting = true;
        assert_eq!(Work::of(&s, some), Work::Working);
        s.state.running = true;
        s.state.pending = vec![json!({"kind":"elicitation"})];
        assert_eq!(Work::of(&s, none), Work::Question);
        s.state.pending = vec![json!({"kind":"permission"})];
        assert_eq!(Work::of(&s, none), Work::Approval);

        assert_eq!(Work::reported(Some("attention")), Work::Question);
        assert_eq!(Work::reported(Some("working")), Work::Working);
        assert_eq!(Work::reported(Some("ready")), Work::Idle);
        assert_eq!(Work::reported(None), Work::Idle);
    }

    #[test]
    fn stopping_waits_for_the_agent_and_never_loses_a_conversation() {
        use Work::*;
        // A gone process is finished, whatever else is true.
        assert_eq!(step(None, true, true, true), Step::Done);
        // Give the turn time to end, then end the process once.
        assert_eq!(step(Some(Working), false, false, false), Step::Wait);
        assert_eq!(step(Some(Approval), false, false, false), Step::Wait);
        assert_eq!(step(Some(Working), false, false, true), Step::End);
        assert_eq!(step(Some(Idle), false, false, false), Step::End);
        assert_eq!(step(Some(Background), false, false, false), Step::End);
        assert_eq!(step(Some(Idle), false, true, true), Step::Wait);
        // Archiving stops the work and never ends the process.
        assert_eq!(step(Some(Idle), true, false, false), Step::Done);
        for work in [Background, Working, Question, Approval] {
            assert_eq!(step(Some(work), true, false, false), Step::Wait);
            assert_eq!(step(Some(work), true, false, true), Step::Fail);
        }
    }

    #[test]
    fn quitting_counts_only_work_that_ends_with_the_app() {
        let mut lost = session("a", false);
        lost.state.submit("hello".into(), false);
        let busy = session("b", true);
        let mut remote = session("c", false);
        remote.route = "desk".into();
        let closed = Session::default();
        let rows = || {
            [
                (&lost, Work::Idle),
                (&busy, Work::Working),
                (&remote, Work::Working),
                (&closed, Work::Working),
            ]
            .into_iter()
        };
        assert_eq!(local_losses(rows(), false), Losses::default());
        let losses = local_losses(rows(), true);
        assert_eq!((losses.working, losses.conversations), (1, 1));
        assert_eq!(losses.lines().len(), 2);
        assert!(Losses::default().lines().is_empty());
    }

    // The app, without a service or saved state

    pub(crate) fn open(cx: &mut TestAppContext) -> (Entity<Kernel>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let mut kernel = None;
        let window = cx.add_window(|w, cx| {
            let app = cx.new(|cx| Kernel::build(true, w, cx));
            app.update(cx, |app, _| {
                app.benchmarking = false;
                app.can_save = true;
            });
            kernel = Some(app.clone());
            Root::new(app, w, cx)
        });
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        cx.run_until_parked();
        (kernel.unwrap(), cx)
    }
    pub(crate) fn add(
        app: &mut Kernel,
        id: &str,
        resume: bool,
        w: &mut Window,
        cx: &mut Context<Kernel>,
    ) -> String {
        let harness = json!({"executable":"agent","args":[],"cwd":format!("/work/{id}")});
        let key = app.catalog.create(String::new(), harness);
        let entry = app.catalog.get_mut(&key).unwrap();
        entry.title = format!("Task {id}");
        entry.session_id = Some(id.into());
        entry.features = Some(json!({"resume":resume}));
        app.sessions.insert(key.clone(), session(id, resume));
        app.aliases.insert(format!("alias-{id}"), key.clone());
        app.mount(&key, w, cx);
        app.sync(w, cx);
        key
    }
    pub(crate) fn event(
        app: &mut Kernel,
        id: &str,
        kind: &str,
        data: Value,
        w: &mut Window,
        cx: &mut Context<Kernel>,
    ) {
        let event = json!([{"connectionId":format!("alias-{id}"),"kind":kind,"data":data}]);
        app.events("acp-events", event, w, cx);
        app.sync(w, cx);
    }
    pub(crate) fn work_on(app: &mut Kernel, key: &str) {
        let s = app.sessions.get_mut(key).unwrap();
        s.state.submit("Do it".into(), false);
    }
    pub(crate) fn finish(app: &mut Kernel, key: &str) {
        let s = app.sessions.get_mut(key).unwrap();
        s.state.finish(Ok(json!({"stopReason":"cancelled"})));
        assert!(!s.state.running);
    }
    fn archived(app: &Kernel, key: &str) -> bool {
        app.catalog.get(key).unwrap().archived
    }
    pub(crate) fn held(app: &Kernel, key: &str) -> Vec<String> {
        let held = app.unsent.held(key);
        held.map(|q| q.iter().map(|m| m.0.clone()).collect())
            .unwrap_or_default()
    }
    fn asks(app: &Kernel) -> bool {
        matches!(app.panel, Panel::Confirm(_))
    }

    #[gpui_kit::test]
    fn a_first_task_waits_in_a_named_session_and_is_sent_once(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            let entry = app.catalog.get_mut(&key).unwrap();
            entry.workspace_draft = true;
            entry.session_id = None;
            entry.title = "New session".into();
            let alias = std::mem::take(&mut app.sessions.get_mut(&key).unwrap().alias);
            app.first_message(&key, "Fix the login page".into(), cx);
            // The agent has not started, and may never start.
            let entry = app.catalog.get(&key).unwrap();
            assert!(sidebar::listed(entry));
            assert_eq!(entry.title, "Fix the login page");
            assert_eq!(app.sessions[&key].queued.len(), 1);
            app.dequeue(&key, cx);
            assert_eq!(app.sessions[&key].queued.len(), 1);
            // Once it is there, the task goes out and does not wait any more.
            app.sessions.get_mut(&key).unwrap().alias = alias;
            app.dequeue(&key, cx);
            app.dequeue(&key, cx);
            let session = &app.sessions[&key];
            assert!(session.queued.is_empty());
            let sent = session.state.turns.iter();
            assert_eq!(sent.filter(|t| t.prompt == "Fix the login page").count(), 1);
        });
    }

    #[gpui_kit::test]
    fn a_narrow_window_opens_the_sidebar_over_the_page(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            app.fit_sidebar(1280.);
            app.sidebar = true;
            app.resize_sidebar(400., cx);
            app.fit_sidebar(680.);
            assert!(app.compact && !app.sidebar, "content gets the space");
            app.toggle(w, cx);
            assert!(app.sidebar);
            app.select(&key, w, cx);
            assert!(!app.sidebar, "a choice closes it");
            // None of this changes what the user chose for wide windows.
            app.fit_sidebar(1280.);
            assert!(!app.compact && app.sidebar && app.width == 400.);
            app.toggle(w, cx);
            app.fit_sidebar(680.);
            app.fit_sidebar(1280.);
            assert!(!app.sidebar);
            app.resize_sidebar(2000., cx);
            app.fit_sidebar(920.);
            assert!(920. - app.width >= 580.);
        });
    }

    #[gpui_kit::test]
    fn an_idle_archive_is_immediate_and_can_be_undone(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            app.archive_session(&key, w, cx);
            assert!(archived(app, &key) && !asks(app) && app.active().is_none());
            assert_eq!(app.undo_label(), Some("Undo archive"));
            app.undo(w, cx);
            assert!(!archived(app, &key));
            assert_eq!(app.active(), Some(key.as_str()));
            assert_eq!(app.undo_label(), None, "undo works once");
        });
    }

    #[gpui_kit::test]
    fn undo_does_not_leave_a_session_opened_since(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let first = add(app, "a", true, w, cx);
            app.archive_session(&first, w, cx);
            let second = add(app, "b", true, w, cx);
            app.undo(w, cx);
            assert!(!archived(app, &first));
            assert_eq!(app.active(), Some(second.as_str()));
        });
    }

    #[gpui_kit::test]
    fn archiving_a_working_session_asks_and_stops_it_first(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            work_on(app, &key);
            let s = app.sessions.get_mut(&key).unwrap();
            s.queued.push_back(message("next"));
            app.archive_session(&key, w, cx);
            assert!(asks(app) && !archived(app, &key));
            app.show(Panel::None, w, cx);
            assert!(!app.is_stopping(&key), "keeping it changes nothing");
            assert_eq!(app.sessions[&key].queued.len(), 1);

            app.confirmed(Action::Archive(key.clone()), w, cx);
            assert!(app.is_stopping(&key) && !archived(app, &key));
            assert_eq!(held(app, &key), ["next"]);
            app.send(&key, "late".into(), vec![], cx);
            assert_eq!(held(app, &key), ["next", "late"], "nothing restarts it");

            finish(app, &key);
            app.dequeue(&key, cx);
            app.advance_stops(w, cx);
            assert!(archived(app, &key) && !app.is_stopping(&key));
            // Like an idle session, it keeps its process.
            let s = &app.sessions[&key];
            assert!(s.connected() && !s.closing && !s.state.running);
            assert!(!app.asks(app.catalog.get(&key).unwrap()));
            assert_eq!(held(app, &key), ["next", "late"]);
            app.undo(w, cx);
            assert!(!archived(app, &key));
            assert_eq!(held(app, &key), ["next", "late"]);
        });
    }

    #[gpui_kit::test]
    fn archiving_never_ends_a_process_that_does_not_stop(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            // Ending it is not a way out, even if the agent says it can resume.
            let key = add(app, "a", true, w, cx);
            work_on(app, &key);
            app.confirmed(Action::Archive(key.clone()), w, cx);
            app.lifecycle.stops.get_mut(&key).unwrap().deadline = Instant::now();
            app.advance_stops(w, cx);
            assert!(!archived(app, &key) && !app.is_stopping(&key));
            assert!(app.sessions[&key].connected() && !app.sessions[&key].closing);
            assert!(app.has_notices());
            finish(app, &key);

            // Only the end of the process stops this agent, so that is asked.
            let wire = app.sessions[&key].wire.clone();
            app.dock_connected(&key, &wire);
            let data = json!({"event":"subagent_state_changed","id":"child","name":"Load","generation":1,"status":"working"});
            event(app, "a", "runtime", data, w, cx);
            app.archive_session(&key, w, cx);
            app.confirmed(Action::Archive(key.clone()), w, cx);
            assert!(app.panel == Panel::Confirm(Action::Close(key.clone())));
            assert!(!archived(app, &key) && app.sessions[&key].connected());
        });
    }

    #[gpui_kit::test]
    fn a_busy_version_of_the_same_conversation_blocks_archiving(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let old = add(app, "a", true, w, cx);
            let new = add(app, "b", true, w, cx);
            let harness = app.catalog.get(&old).unwrap().harness.clone();
            let version = app.catalog.get_mut(&new).unwrap();
            version.harness = harness;
            version.branch = Some(json!({"root":"a"}));
            assert_eq!(app.catalog.family(&new).len(), 2);
            work_on(app, &old);
            app.archive_session(&new, w, cx);
            assert!(asks(app) && !archived(app, &new) && !archived(app, &old));
            assert!(app.archive_managed(&new).is_err());
            assert!(!archived(app, &new) && !archived(app, &old));
            finish(app, &old);
            assert!(app.archive_managed(&new).is_ok());
            assert!(archived(app, &new) && archived(app, &old));
            app.undo(w, cx);
            assert!(!archived(app, &new) && !archived(app, &old));
        });
    }

    #[gpui_kit::test]
    fn an_agent_cannot_archive_unsent_user_work(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            app.catalog.get_mut(&key).unwrap().draft = "Wait".into();
            assert!(app.archive_managed(&key).is_err());
            app.catalog.get_mut(&key).unwrap().draft.clear();
            app.unsent.hold(&key, [message("Wait")]);
            assert!(app.archive_managed(&key).is_err());
            assert!(!archived(app, &key));
            app.unsent.take_all(&key);
            assert!(app.archive_managed(&key).is_ok());
        });
    }

    #[gpui_kit::test]
    fn an_archived_session_returns_when_it_becomes_active(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            app.set_archived(&key, true);
            let title = json!({"update":{"sessionUpdate":"session_info_update","title":"New"}});
            event(app, "a", "update", title, w, cx);
            assert!(archived(app, &key), "a title is not activity");
            event(app, "a", "turn-state", json!({"active":true}), w, cx);
            assert!(!archived(app, &key));

            app.set_archived(&key, true);
            event(app, "a", "permission", json!({"requestId":"1"}), w, cx);
            assert!(!archived(app, &key));
        });
    }

    #[gpui_kit::test]
    fn activity_seen_from_afar_must_last_before_it_undoes_an_archive(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            app.drop_session(&key, cx);
            app.set_archived(&key, true);
            app.lifecycle.local = json!({"a":"attention"});
            app.watch_archive(cx);
            assert!(archived(app, &key), "the poll may predate the archive");
            let since = app.lifecycle.woken.get_mut(&key).unwrap();
            *since = since.checked_sub(REMOTE_SETTLE).unwrap();
            app.lifecycle.local = json!({"a":"ready"});
            app.watch_archive(cx);
            assert!(archived(app, &key) && app.lifecycle.woken.is_empty());
            app.lifecycle.local = json!({"a":"working"});
            app.watch_archive(cx);
            let since = app.lifecycle.woken.get_mut(&key).unwrap();
            *since = since.checked_sub(REMOTE_SETTLE).unwrap();
            app.watch_archive(cx);
            assert!(!archived(app, &key));
        });
    }

    #[gpui_kit::test]
    fn closing_asks_only_when_something_stops_or_is_lost(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let idle = add(app, "a", true, w, cx);
            let s = app.sessions.get_mut(&idle).unwrap();
            s.queued.push_back(message("next"));
            app.close_session(&idle, w, cx);
            assert!(!asks(app));
            assert_eq!(held(app, &idle), ["next"], "queued messages are kept");

            let busy = add(app, "b", true, w, cx);
            work_on(app, &busy);
            app.close_session(&busy, w, cx);
            assert!(asks(app));
            app.show(Panel::None, w, cx);

            let fragile = add(app, "c", false, w, cx);
            app.close_session(&fragile, w, cx);
            assert!(asks(app), "its conversation cannot be resumed");
        });
    }

    /// A host that can end a session for everybody.
    fn hosted(app: &mut Kernel, key: &str) {
        app.mesh["network"] = json!("net");
        app.sessions.get_mut(key).unwrap().wire["hostProtocol"] = json!(ENDS_FOR_ALL);
    }

    #[gpui_kit::test]
    fn stopped_host_cannot_block_a_confirmed_end(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let mut jobs = serve(app);
            let key = add(app, "a", true, w, cx);
            hosted(app, &key);
            work_on(app, &key);
            app.confirmed(Action::Close(key.clone()), w, cx);
            let (_, cancel) = take(&mut jobs, "acp_cancel").remove(0);
            cancel(app, Err("Kernel session host stopped".into()), w, cx);
            assert!(!app.is_stopping(&key));
            assert!(!app.sessions.contains_key(&key));
            assert!(app.catalog.get(&key).is_some());
        });
    }

    #[gpui_kit::test]
    fn only_a_confirmed_end_takes_the_session_from_other_devices(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let mut jobs = serve(app);
            // Nobody else has it open, so nothing is asked and nobody is cut off.
            let key = add(app, "a", true, w, cx);
            hosted(app, &key);
            app.close_session(&key, w, cx);
            let (_, done) = take(&mut jobs, "acp_viewers").remove(0);
            done(app, Ok(json!(0)), w, cx);
            assert!(!asks(app));
            let (args, done) = take(&mut jobs, "acp_disconnect").remove(0);
            assert!(args["end"].is_null());
            // A device that opened it in the meantime keeps it.
            done(app, Ok(Value::Null), w, cx);
            assert!(!app.sessions.contains_key(&key) && app.has_notices());

            // Another device has the idle session open.
            let key = add(app, "b", true, w, cx);
            hosted(app, &key);
            app.close_session(&key, w, cx);
            let (_, done) = take(&mut jobs, "acp_viewers").remove(0);
            done(app, Ok(json!(1)), w, cx);
            assert!(asks(app));
            assert!(app.others_lose(&key).unwrap().contains("Another device"));
            app.show(Panel::None, w, cx);
            assert!(take(&mut jobs, "acp_disconnect").is_empty(), "kept");
            app.confirmed(Action::Close(key.clone()), w, cx);
            let (args, done) = take(&mut jobs, "acp_disconnect").remove(0);
            assert_eq!(args["end"], true);
            done(app, Ok(json!({"ended":true})), w, cx);
            assert!(!app.sessions.contains_key(&key));

            // Work that stops only with the process asks at once.
            let key = add(app, "c", true, w, cx);
            hosted(app, &key);
            work_on(app, &key);
            app.close_session(&key, w, cx);
            assert!(asks(app));
            assert!(app.others_lose(&key).unwrap().contains("Any other device"));
            let (_, done) = take(&mut jobs, "acp_viewers").remove(0);
            done(app, Ok(json!(2)), w, cx);
            assert!(app.others_lose(&key).unwrap().contains("2 other devices"));

            // An older host is not told what it would ignore.
            app.sessions.get_mut(&key).unwrap().wire["hostProtocol"] = Value::Null;
            assert!(app.others_lose(&key).unwrap().contains("older version"));
            app.close_now(&key, true, true);
            let (args, _) = take(&mut jobs, "acp_disconnect").remove(0);
            assert!(args["end"].is_null());
        });
    }

    #[gpui_kit::test]
    fn archiving_switching_and_reconnecting_never_end_a_process(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let mut jobs = serve(app);
            let online = json!({"network":"net", "hosts":{"peer":["peer"]}});
            app.apply_status(online.clone(), w, cx);
            let first = add(app, "a", true, w, cx);
            let second = add(app, "b", true, w, cx);
            for key in [&first, &second] {
                hosted(app, key);
            }
            app.select(&first, w, cx);
            app.select(&second, w, cx);
            app.archive_session(&first, w, cx);
            work_on(app, &second);
            app.confirmed(Action::Archive(second.clone()), w, cx);
            finish(app, &second);
            app.advance_stops(w, cx);
            assert!(archived(app, &first) && archived(app, &second));
            app.apply_status(json!({"network":"net", "hosts":{}}), w, cx);
            app.apply_status(online, w, cx);
            app.lifecycle_tick(w, cx);
            app.ask(Action::Quit, w, cx);
            assert!(take(&mut jobs, "acp_disconnect").is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_session_ended_elsewhere_is_never_started_again_by_itself(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let mut jobs = serve(app);
            let online = json!({"network":"net", "hosts":{"peer":["peer"]}});
            app.apply_status(online.clone(), w, cx);
            let key = add(app, "a", true, w, cx);
            let entry = app.catalog.get_mut(&key).unwrap();
            entry.host = "peer".into();
            entry.network = "net".into();
            app.sessions.get_mut(&key).unwrap().route = "peer".into();
            app.catalog.active = Some(key.clone());
            let s = app.sessions.get_mut(&key).unwrap();
            s.queued.push_back(message("next"));
            let gone =
                json!([{"connectionId":s.alias.clone(), "kind":"exit", "data":{"message":"gone"}}]);
            app.events("mesh-events-peer", gone, w, cx);
            assert!(!app.sessions[&key].connected());
            assert_eq!(held(app, &key), ["next"]);
            assert!(take(&mut jobs, "acp_connect").is_empty(), "it stays ended");

            // Coming back online only looks for a process that still runs.
            app.apply_status(json!({"network":"net", "hosts":{}}), w, cx);
            app.apply_status(online, w, cx);
            app.lifecycle_tick(w, cx);
            let tries = take(&mut jobs, "acp_connect");
            assert!(tries.iter().all(|(args, _)| args["reattachOnly"] == true));
            for (_, done) in tries {
                done(app, Err("Session is no longer running".into()), w, cx);
            }
            assert!(take(&mut jobs, "acp_connect").is_empty());
            assert!(!app.sessions[&key].connected());
        });
    }

    #[gpui_kit::test]
    fn every_way_to_close_a_working_session_asks(cx: &mut TestAppContext) {
        use palette::{Command, SessionAction};
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            work_on(app, &key);
            for (action, expected) in [
                (SessionAction::Connection, Action::Close(key.clone())),
                (SessionAction::Archive, Action::Archive(key.clone())),
            ] {
                for target in [None, Some(key.clone())] {
                    app.show(Panel::Actions, w, cx);
                    app.execute(Command::Session(action, target), w, cx);
                    assert!(app.panel == Panel::Confirm(expected.clone()));
                    app.show(Panel::None, w, cx);
                }
            }
            assert!(app.sessions[&key].state.running && !app.is_stopping(&key));
        });
    }

    #[gpui_kit::test]
    fn closing_the_view_leaves_the_agent_and_the_window(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            work_on(app, &key);
            app.show(Panel::Settings, w, cx);
            app.run(palette::Command::CloseView, w, cx);
            assert!(app.panel == Panel::None);
            assert_eq!(app.active(), Some(key.as_str()));
            for _ in 0..3 {
                app.run(palette::Command::CloseView, w, cx);
                assert!(app.active().is_none());
            }
            assert!(app.sessions[&key].state.running);
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
    }

    #[gpui_kit::test]
    fn quitting_asks_only_about_real_losses(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            assert!(app.may_quit(w, cx));
            // Without its file, this message exists only in memory.
            app.unsent.hold(&key, [message("next")]);
            assert!(!app.may_quit(w, cx) && asks(app));
            assert!(!app.may_quit(w, cx), "a held shortcut does not answer");
            app.unsent.take_all(&key);
            assert!(app.may_quit(w, cx));
        });
    }

    #[gpui_kit::test]
    fn an_agent_that_exits_leaves_its_queue_paused(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            work_on(app, &key);
            let s = app.sessions.get_mut(&key).unwrap();
            s.queued.push_back(message("next"));
            event(app, "a", "exit", json!({"message":"gone"}), w, cx);
            assert!(app.sessions[&key].queued.is_empty());
            assert_eq!(held(app, &key), ["next"]);
        });
    }

    #[gpui_kit::test]
    fn send_all_sends_every_held_message_in_one_turn(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let mut jobs = crate::state_tests::serve(app);
            let key = add(app, "a", true, w, cx);
            let image = json!({"type":"image","data":"YQ=="});
            let mut second = message("two");
            second.1.push(image.clone());
            let unsure = unsent::doubt(message("maybe"));
            app.unsent
                .hold(&key, [message("one"), unsure, second, message("three")]);
            app.send_held(&key, cx);
            let sent = crate::state_tests::take(&mut jobs, "session/prompt");
            assert_eq!(sent.len(), 1);
            let sent = sent[0].0.to_string();
            for text in ["one", "two", "three", &image.to_string()] {
                assert!(sent.contains(text), "{text} is missing from {sent}");
            }
            assert!(!sent.contains("maybe"));
            assert!(
                app.sessions[&key].queued.is_empty(),
                "nothing waits for the next turn"
            );
            assert_eq!(held(app, &key), ["maybe"]);
        });
    }

    #[gpui_kit::test]
    fn held_messages_can_be_edited_or_removed_without_losing_a_draft(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        let key = app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            app.unsent.hold(&key, [message("one"), message("two")]);
            let one = app.unsent.take(&key, 0, "one").unwrap();
            app.remove_held(&key, 0, one, w, cx);
            assert_eq!(held(app, &key), ["two"]);
            app.undo(w, cx);
            assert_eq!(held(app, &key), ["one", "two"], "back in its place");

            let image = json!({"type":"image","mimeType":"image/png","data":"YQ=="});
            let mut two = app.unsent.take(&key, 1, "two").unwrap();
            two.1.push(image);
            app.edit_held(&key, 1, two, w, cx);
            assert_eq!(held(app, &key), ["one"]);
            assert_eq!(app.catalog.get(&key).unwrap().draft, "two");
            let one = app.unsent.take(&key, 0, "one").unwrap();
            app.edit_held(&key, 0, one, w, cx);
            assert_eq!(held(app, &key), ["one"], "the draft is not replaced");
            assert!(app.has_notices());
            key
        });
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            let files = |app: &Kernel, cx: &App| {
                let views = app.sessions[&key].views.as_ref().unwrap();
                views.editor.read(cx).draft_files().count()
            };
            assert_eq!(files(app, cx), 1);
            // Closing and reopening rebuilds the composer.
            app.drop_session(&key, cx);
            app.mount(&key, w, cx);
            assert_eq!(files(app, cx), 1);
        });
    }

    #[gpui_kit::test]
    fn a_draft_that_follows_a_harness_switch_exists_once(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            app.catalog.get_mut(&key).unwrap().workspace_draft = true;
            let mut draft = message("look");
            draft
                .1
                .push(json!({"type":"image","mimeType":"image/png","data":"YQ=="}));
            app.edit_held(&key, 0, draft, w, cx);
            let other = json!({"executable":"other","args":[],"cwd":"/work/a"});
            app.switch_harness(other, w, cx);
            let next = app.active().unwrap().to_owned();
            assert_ne!(next, key);
            let files = |key: &str| {
                let views = app.sessions[key].views.as_ref().unwrap();
                views.editor.read(cx).draft_files().count()
            };
            assert_eq!((files(&key), files(&next)), (0, 1));
            assert!(app.catalog.get(&key).unwrap().draft.is_empty());
            assert_eq!(app.catalog.get(&next).unwrap().draft, "look");
        });
    }

    fn press(cx: &mut VisualTestContext, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke });
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn the_keyboard_starts_on_the_safe_answer(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        let key = app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            work_on(app, &key);
            key
        });
        for (keys, stops) in [
            (&["enter"][..], false),
            (&["escape"], false),
            (&["tab", "escape"], false),
            (&["tab", "enter"], true),
        ] {
            app.update_in(cx, |app, w, cx| {
                app.show(Panel::None, w, cx);
                app.close_session(&key, w, cx);
            });
            cx.run_until_parked();
            app.update_in(cx, |app, w, cx| {
                assert!(asks(app) && app.dialog.handle.contains_focused(w, cx));
            });
            for key in keys {
                press(cx, key);
            }
            app.update_in(cx, |app, _, _| {
                assert!(!asks(app), "{keys:?} did not answer");
                assert_eq!(app.is_stopping(&key), stops, "{keys:?}");
            });
        }
    }

    #[gpui_kit::test]
    fn offers_survive_moving_on_and_end_when_they_no_longer_apply(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let key = add(app, "a", true, w, cx);
            for _ in 0..2 {
                app.remove_held(&key, 0, message("same"), w, cx);
            }
            app.notices
                .navigated(Instant::now() + Duration::from_secs(60));
            app.undo(w, cx);
            app.undo(w, cx);
            assert_eq!(held(app, &key), ["same", "same"]);
            app.archive_session(&key, w, cx);
            app.set_archived(&key, false);
            app.check_offers(cx);
            assert_eq!(app.undo_label(), None);

            app.catalog.active = None;
            app.unsent_notice(&[(key.clone(), 2)]);
            app.check_offers(cx);
            assert!(app.has_notices(), "it waits for the user");
            app.select(&key, w, cx);
            app.check_offers(cx);
            assert!(!app.has_notices(), "the messages are on screen now");
        });
    }

    fn ask(id: &str) -> Value {
        json!({"requestId":id, "sessionId":"a", "subject":{"command":"ls"},
            "options":[{"kind":"allow_once","optionId":"o"},{"kind":"reject_once","optionId":"r"}]})
    }

    #[gpui_kit::test]
    fn a_first_approval_shows_the_rest_of_the_command_and_a_second_sends_it(
        cx: &mut TestAppContext,
    ) {
        let sent = |app: &Entity<Kernel>, cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| app.questions.read(cx).filled().2)
        };
        let scrolled = |app: &Entity<Kernel>, cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| app.questions.read(cx).scrolled())
        };
        let (app, cx) = open(cx);
        // Lines of the command, lines of the agent's note, the key, what it needs.
        for (id, (lines, note, key, steps)) in [
            (1, 1, "y", 1),
            // Only what the agent says about it is out of view.
            (1, 150, "y", 1),
            // However long the rest is, one more step is all it takes.
            (60, 1, "y", 2),
            (5000, 1, "y", 2),
            // Refusing never waits.
            (5000, 1, "n", 1),
        ]
        .into_iter()
        .enumerate()
        {
            app.update_in(cx, |app, w, cx| {
                let a = add(app, &format!("s{id}"), true, w, cx);
                app.select(&a, w, cx);
                let mut request = ask(&id.to_string());
                request["sessionId"] = json!(format!("s{id}"));
                request["subject"]["command"] = "ls\n".repeat(lines).into();
                request["description"] = "Because\n".repeat(note).into();
                event(app, &format!("s{id}"), "permission", request, w, cx);
                app.execute(palette::Command::Answer, w, cx);
            });
            cx.run_until_parked();
            for step in 1..=steps {
                assert!(!sent(&app, cx), "{id} before step {step}");
                app.update(cx, |app, cx| {
                    app.questions.update(cx, |q, _| q.settled());
                });
                cx.simulate_keystrokes(key);
                cx.run_until_parked();
                // A step that only shows more asks to wait again.
                cx.simulate_keystrokes(key);
                assert_eq!(scrolled(&app, cx), steps > 1, "{id}");
            }
            assert!(sent(&app, cx), "{id}");
        }
    }

    #[gpui_kit::test]
    fn the_end_of_a_long_command_is_one_step_away(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            app.select(&a, w, cx);
            for id in ["1", "2"] {
                let mut request = ask(id);
                request["subject"]["command"] = format!("{}rm x", "ls\n".repeat(300)).into();
                event(app, "a", "permission", request, w, cx);
            }
            app.execute(palette::Command::Answer, w, cx);
        });
        let settle = |cx: &mut VisualTestContext| {
            for _ in 0..4 {
                cx.run_until_parked();
                cx.update(|w, cx| {
                    w.simulate_next_frame(cx);
                    w.refresh();
                });
            }
            cx.run_until_parked();
            settle_down();
        };
        // What the card says, how many lines it counts, and whether it was sent.
        let state = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| {
                let q = app.questions.read(cx);
                let text = q.notice().map(|n| n.0).unwrap_or_default();
                let words = text.split_whitespace();
                let lines = words.filter_map(|w| w.parse::<usize>().ok()).next();
                (text, lines.unwrap_or(0), q.filled().2)
            })
        };
        settle(cx);
        let (text, below, _) = state(cx);
        assert!(text.contains("Approving shows the end first"), "{text}");
        assert!((200..301).contains(&below), "{text}");
        // An approval goes to the end, and says what was passed over.
        cx.simulate_keystrokes("y");
        settle(cx);
        let (text, between, sent) = state(cx);
        assert!(
            !sent && text.starts_with("Not approved yet. This is the end"),
            "{text}"
        );
        assert!(between > 100 && between < below, "{text}");
        // Also where the notice takes more lines than before.
        cx.simulate_resize(gpui_kit::size(px(420.), px(600.)));
        settle(cx);
        app.read_with(cx, |app, cx| assert!(app.questions.read(cx).end_in_view()));
        cx.simulate_keystrokes("y");
        assert!(state(cx).2);
        // Whoever looked at the end already approves in one step.
        app.update_in(cx, |app, w, cx| {
            event(app, "a", "action-resolved", json!({"requestId":"1"}), w, cx);
            app.execute(palette::Command::Answer, w, cx);
        });
        settle(cx);
        assert!(state(cx).0.contains("Approving shows the end first"));
        app.update_in(cx, |app, _, cx| {
            app.questions.update(cx, |q, cx| q.show_end(cx))
        });
        settle(cx);
        let (text, _, sent) = state(cx);
        assert!(
            !sent && text.starts_with("This is the end of the command"),
            "{text}"
        );
        cx.simulate_keystrokes("y");
        assert!(state(cx).2);
    }

    #[gpui_kit::test]
    fn no_key_in_the_composer_approves_what_a_first_approval_showed(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        let chord = if cfg!(target_vendor = "apple") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        };
        let a = app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            app.select(&a, w, cx);
            work_on(app, &a);
            let mut request = ask("1");
            request["subject"]["command"] = "ls\n".repeat(150).into();
            event(app, "a", "permission", request, w, cx);
            let views = app.sessions[&a].views.as_ref().unwrap();
            let editor = views.editor.clone();
            editor.update(cx, |ed, cx| ed.set_draft("no".into(), w, cx));
            app.execute(palette::Command::Answer, w, cx);
            a
        });
        cx.run_until_parked();
        let state = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| {
                let q = app.questions.read(cx);
                (q.scrolled(), q.filled().2, app.sessions[&a].queued.len())
            })
        };
        settle_down();
        cx.simulate_keystrokes("y");
        cx.run_until_parked();
        assert_eq!(state(cx), (true, false, 0), "shown, not approved");
        // On the card the chord means nothing, neither yes nor no.
        settle_down();
        cx.simulate_keystrokes(chord);
        assert_eq!(state(cx), (true, false, 0));
        // In the composer it refuses, and Enter alone does not decide.
        app.update_in(cx, |app, w, cx| app.focus(w, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(state(cx), (true, false, 0));
        cx.simulate_keystrokes(chord);
        cx.run_until_parked();
        assert_eq!(state(cx), (true, true, 1));
        // Pressed once more, nothing is left to refuse or to send.
        cx.simulate_keystrokes(chord);
        assert_eq!(state(cx), (true, true, 1));
    }

    #[gpui_kit::test]
    fn page_keys_scroll_the_request_that_has_the_keyboard(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            app.select(&a, w, cx);
            let mut request = ask("1");
            request["subject"]["command"] = "ls\n".repeat(150).into();
            event(app, "a", "permission", request, w, cx);
            app.execute(palette::Command::Answer, w, cx);
        });
        cx.run_until_parked();
        let scrolled = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| app.questions.read(cx).scrolled())
        };
        assert!(!scrolled(cx));
        cx.simulate_keystrokes("pagedown");
        assert!(scrolled(cx));
        cx.simulate_keystrokes("pageup");
        assert!(!scrolled(cx));
    }

    #[gpui_kit::test]
    fn the_shortcut_reaches_a_request_unless_a_draft_is_there(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        let on_request = |app: &Kernel, w: &Window, cx: &App| app.questions.read(cx).focused(w, cx);
        let (a, b) = app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            let b = add(app, "b", true, w, cx);
            app.select(&b, w, cx);
            event(app, "a", "permission", ask("1"), w, cx);
            event(app, "a", "permission", ask("2"), w, cx);
            (a, b)
        });
        app.update_in(cx, |app, w, cx| {
            app.execute(palette::Command::Waiting, w, cx)
        });
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            assert_eq!(app.active(), Some(a.as_str()));
            assert!(on_request(app, w, cx));
            // From there it goes through the others, and round.
            let shown =
                |app: &Kernel| app.question.as_ref().unwrap().1["data"]["requestId"].clone();
            assert_eq!(shown(app), "1");
            app.execute(palette::Command::Answer, w, cx);
            assert_eq!(shown(app), "2");
            // The one on screen stays when another is answered elsewhere.
            event(app, "a", "action-resolved", json!({"requestId":"1"}), w, cx);
            assert_eq!(shown(app), "2");
            event(app, "a", "permission", ask("3"), w, cx);
            assert_eq!(shown(app), "2");
        });
        app.update_in(cx, |app, w, cx| {
            app.select(&b, w, cx);
            let views = app.sessions[&a].views.as_ref().unwrap();
            let editor = views.editor.clone();
            editor.update(cx, |ed, cx| ed.set_draft("yes, and".into(), w, cx));
            app.execute(palette::Command::Waiting, w, cx);
        });
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            assert_eq!(app.active(), Some(a.as_str()));
            assert!(!on_request(app, w, cx), "a draft keeps the keyboard");
            // Asking for it by name still works.
            app.execute(palette::Command::Answer, w, cx);
        });
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            assert!(on_request(app, w, cx));
            event(app, "a", "action-resolved", json!({"requestId":"2"}), w, cx);
            event(app, "a", "action-resolved", json!({"requestId":"3"}), w, cx);
        });
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            assert!(app.question.is_none() && !on_request(app, w, cx));
        });
    }

    fn asked(app: &Kernel, key: &str) -> usize {
        app.sessions[key].state.pending.len()
    }
    fn draft(app: &Kernel, key: &str, cx: &App) -> bool {
        let views = app.sessions[key].views.as_ref().unwrap();
        views.editor.read(cx).has_input(cx)
    }
    fn settle_down() {
        // Longer than a new request takes to accept an answer.
        std::thread::sleep(Duration::from_millis(650));
    }
    /// A session on screen with a two-step question: a choice, then text.
    fn questioned(cx: &mut VisualTestContext, app: &Entity<Kernel>) -> (String, String) {
        let keys = app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            let b = add(app, "b", true, w, cx);
            app.select(&a, w, cx);
            let question = json!({"requestId":"q","sessionId":"a","message":"Ready?","requestedSchema":{"properties":{
                "db":{"type":"string","title":"Database","enum":["dev","prod"]},
                "notes":{"type":"string","title":"Notes"},
            },"required":["db"]}});
            event(app, "a", "elicitation", question, w, cx);
            app.execute(palette::Command::Answer, w, cx);
            (a, b)
        });
        cx.run_until_parked();
        settle_down();
        keys
    }

    #[gpui_kit::test]
    fn a_text_step_takes_typing_and_never_submits_unread(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        questioned(cx, &app);
        let answer = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| app.questions.read(cx).filled())
        };
        // The second Enter comes from a double press. It must not send blank notes.
        cx.simulate_keystrokes("1 enter enter");
        assert_eq!(answer(cx), (1, json!({"db":"dev"}), false));
        cx.simulate_keystrokes("m a y 1");
        assert_eq!(answer(cx), (1, json!({"db":"dev","notes":"may1"}), false));
        // From the card, or after going back, it is ready too.
        cx.simulate_keystrokes("escape");
        assert!(!answer(cx).2, "Esc leaves the text before it dismisses");
        cx.simulate_keystrokes("x");
        assert_eq!(answer(cx).1["notes"], "may1x");
        cx.simulate_keystrokes("shift-enter y");
        assert_eq!(answer(cx).1["notes"], "may1x\ny");
        settle_down();
        cx.simulate_keystrokes("enter");
        assert!(answer(cx).2);
    }

    #[gpui_kit::test]
    fn partial_answers_survive_leaving_until_the_question_is_gone(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        let (a, b) = questioned(cx, &app);
        cx.simulate_keystrokes("2 enter");
        cx.run_until_parked();
        cx.simulate_keystrokes("h i");
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            app.select(&b, w, cx);
            // The question of the other session replaces it on screen.
            let other = json!({"requestId":"r","sessionId":"b","message":"?","requestedSchema":{"properties":{"x":{"type":"string"}}}});
            event(app, "b", "elicitation", other, w, cx);
            app.select(&a, w, cx);
            assert_eq!(
                app.questions.read(cx).filled(),
                (1, json!({"db":"prod","notes":"hi"}), false)
            );
            // Looking at another request of the same session is no different.
            event(app, "a", "permission", ask("p"), w, cx);
            app.browse_requests(1, w, cx);
            app.browse_requests(1, w, cx);
            assert_eq!(app.questions.read(cx).filled().1["notes"], "hi");
            assert!(app.unsent.partial(&a, "q").is_some());
        });
    }

    #[gpui_kit::test]
    fn a_refusal_and_its_message_go_out_in_order_and_once(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        let a = app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            app.select(&a, w, cx);
            work_on(app, &a);
            event(app, "a", "permission", ask("1"), w, cx);
            app.focus(w, cx);
            a
        });
        cx.run_until_parked();
        let chord = if cfg!(target_vendor = "apple") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        };
        let state = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| {
                let s = &app.sessions[&a];
                let text: Vec<_> = s.queued.iter().map(|m| m.0.clone()).collect();
                (asked(app, &a), text, draft(app, &a, cx))
            })
        };
        let sent = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, _| {
                let turns = app.sessions[&a].state.turns.iter();
                turns.filter(|t| t.prompt == "no").count()
            })
        };
        // An empty composer refuses nothing, and neither does a new request.
        cx.simulate_keystrokes(chord);
        cx.simulate_keystrokes("n o enter");
        cx.simulate_keystrokes(chord);
        cx.run_until_parked();
        assert_eq!(state(cx), (1, vec![], true));
        settle_down();
        cx.simulate_keystrokes(chord);
        cx.run_until_parked();
        assert_eq!(state(cx), (1, vec!["no".to_owned()], false));
        assert_eq!(
            app.read_with(cx, |app, cx| app.questions.read(cx).sent_option()),
            Some(json!("r"))
        );
        app.update_in(cx, |app, w, cx| {
            // Even if the request is gone, the message waits for the reply.
            app.dequeue(&a, cx);
            assert_eq!(app.sessions[&a].queued.len(), 1);
            app.answer_settled(&a, "1", Err("expired".into()), w, cx);
            app.sync(w, cx);
        });
        // Nothing was refused, so the words are back in the composer.
        assert_eq!(state(cx), (1, vec![], true));
        settle_down();
        cx.simulate_keystrokes(chord);
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            app.answer_settled(&a, "1", Ok(()), w, cx);
            assert_eq!(asked(app, &a), 0);
        });
        assert_eq!(
            (state(cx).1.len(), sent(cx)),
            (1, 0),
            "this agent has no steering"
        );
        app.update_in(cx, |app, w, cx| {
            // Refusing made the agent stop. That is not the user stopping it.
            let idle = json!({"sessionId":"a","update":{"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"}});
            event(app, "a", "update", idle, w, cx);
            assert!(!app.sessions[&a].halted && held(app, &a).is_empty());
            app.dequeue(&a, cx);
        });
        assert_eq!((state(cx).1.len(), sent(cx)), (0, 1));
    }

    #[gpui_kit::test]
    fn stopping_takes_a_message_out_of_the_way_of_a_refusal(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            app.select(&a, w, cx);
            work_on(app, &a);
            event(app, "a", "permission", ask("1"), w, cx);
            let views = app.sessions[&a].views.as_ref().unwrap();
            let editor = views.editor.clone();
            editor.update(cx, |ed, cx| ed.set_draft("no".into(), w, cx));
            app.questions.update(cx, |q, _| q.settled());
            app.redirect(&a, w, cx);
            assert_eq!(app.sessions[&a].queued.len(), 1);
            // Stop means that nothing goes out by itself any more.
            app.cancel(&a, cx);
            app.answer_settled(&a, "1", Ok(()), w, cx);
            finish(app, &a);
            app.dequeue(&a, cx);
            assert_eq!(held(app, &a), ["no"]);
            let turns = &app.sessions[&a].state.turns;
            assert!(turns.iter().all(|t| t.prompt != "no"));
        });
    }

    #[gpui_kit::test]
    fn a_request_never_takes_the_keyboard_from_the_composer(cx: &mut TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let a = add(app, "a", true, w, cx);
            app.select(&a, w, cx);
        });
        cx.run_until_parked();
        app.update_in(cx, |app, w, cx| {
            event(app, "a", "permission", ask("1"), w, cx)
        });
        cx.run_until_parked();
        for key in ["y", "a", "n"] {
            press(cx, key);
        }
        app.update_in(cx, |app, w, cx| {
            assert!(!app.questions.read(cx).focused(w, cx));
            assert_eq!(app.sessions.values().next().unwrap().state.pending.len(), 1);
        });
    }
}
