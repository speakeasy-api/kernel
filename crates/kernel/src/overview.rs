//! What the sidebar can truthfully say about agents that are not on screen.
use super::*;
use dock::force;
use runtime::Message;
use sidebar::Activity;
use std::hash::{Hash, Hasher};

/// A working agent this long without any sign of life is worth a look. It can
/// still be fine: a long build says nothing either.
const QUIET: Duration = Duration::from_secs(5 * 60);
/// Long enough that an ordinary shortcut never flashes the numbers.
const REVEAL: Duration = Duration::from_millis(300);

/// What an attached agent is doing. Sampled, so rows do not follow every event.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Progress {
    pub(super) step: String,
    /// Empty when only the state is known.
    pub(super) time: String,
}

fn minutes(time: Duration) -> Option<String> {
    let minutes = time.as_secs() / 60;
    match minutes {
        0 => None,
        1..60 => Some(format!("{minutes}m")),
        _ => Some(format!("{}h {}m", minutes / 60, minutes % 60)),
    }
}

impl Progress {
    fn of(session: &Session, now: Instant) -> Self {
        let state = &session.state;
        // Background tools go on beside what the agent itself does.
        let tool = dock::running(session)
            .rev()
            .find(|tool| !tool.background())
            .and_then(|tool| tool.title.lines().map(str::trim).find(|l| !l.is_empty()));
        let since = |at: Option<Instant>| at.map(|at| now.saturating_duration_since(at));
        let quiet = since(state.heard).filter(|quiet| *quiet >= QUIET);
        // An agent that says nothing is not known to be writing.
        let doing = if quiet.is_some() { "" } else { state.doing };
        let step = tool.unwrap_or(doing).chars().take(120).collect();
        let time = match quiet {
            Some(quiet) => format!("Quiet for {}", minutes(quiet).unwrap_or_default()),
            _ => since(state.begun())
                .and_then(minutes)
                .map(|time| format!("Working · {time}"))
                .unwrap_or_default(),
        };
        Self { step, time }
    }
}

/// The sessions that the number keys open, fixed while their modifier is down.
#[derive(Default)]
pub(super) struct Numbers {
    keys: Option<Vec<String>>,
    pub(super) shown: bool,
    press: usize,
}

impl Kernel {
    pub(super) fn sample_progress(&mut self, cx: &mut Context<Self>) {
        if !self.sidebar {
            return;
        }
        let now = Instant::now();
        let progress = self
            .catalog
            .sessions
            .iter()
            .filter(|e| self.activity(e) == Activity::Working)
            .filter_map(|e| {
                let session = self.sessions.get(&e.key).filter(|s| s.connected())?;
                Some((e.key.clone(), Progress::of(session, now)))
            })
            .collect();
        if self.progress != progress {
            self.progress = progress;
            cx.notify();
        }
    }

    /// Whether the agent's requests are approved without the user. False when
    /// that is not known: a machine tells its rules, but not whether one session
    /// that this window has not opened got its own.
    pub(super) fn unattended(&self, e: &Entry) -> bool {
        if let Some(s) = self.sessions.get(&e.key).filter(|s| s.connected()) {
            return force(&s.state.approvals, &e.harness).is_some();
        }
        !self.offline(e)
            && matches!(self.reported(e), Some("working" | "attention" | "waiting"))
            && self.machine_rules(&e.host).is_some_and(|rules| {
                // An older session host applies rules of its own.
                let older = rules["older"].as_array().into_iter().flatten();
                force(rules, &e.harness).is_some()
                    || older
                        .filter(|o| {
                            let mut ids = o["sessions"].as_array().into_iter().flatten();
                            ids.any(|id| id.as_str() == e.session_id.as_deref())
                        })
                        .any(|o| force(o, &e.harness).is_some())
            })
    }

    // Updates

    /// Everything in the window that a session off screen can change.
    fn glance(&self) -> u64 {
        let mut hash = std::hash::DefaultHasher::new();
        for (key, s) in &self.sessions {
            key.hash(&mut hash);
            s.queued.len().hash(&mut hash);
            self.unsent.count(key).hash(&mut hash);
            if let Some(e) = self.catalog.get(key) {
                (self.activity(e) as u8, self.asks(e), self.unread_reply(e)).hash(&mut hash);
                self.background(key).hash(&mut hash);
                (s.state.pending.len(), self.unattended(e)).hash(&mut hash);
                (e.display_title(), e.sort_time(), e.archived).hash(&mut hash);
            }
        }
        self.notices.count().hash(&mut hash);
        self.catalog.sessions.len().hash(&mut hash);
        hash.finish()
    }

    /// Whether these events only report progress in sessions that are not open.
    fn off_screen(&self, name: &str, events: &Value) -> bool {
        (name == "acp-events" || name.starts_with("mesh-events-"))
            && events.as_array().is_some_and(|events| {
                events.iter().all(|event| {
                    matches!(
                        event["kind"].as_str(),
                        Some("update" | "runtime" | "permission-auto")
                    ) && event["connectionId"]
                        .as_str()
                        .and_then(|alias| self.aliases.get(alias))
                        .is_none_or(|key| self.active() != Some(key))
                })
            })
    }

    /// Agents that stream in the background must not redraw the whole window.
    pub(super) fn receive(
        &mut self,
        messages: impl Iterator<Item = Message>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.glance();
        let mut off_screen = true;
        for message in messages {
            match message {
                Message::Result(done, result) => {
                    off_screen = false;
                    done(self, result, w, cx);
                }
                Message::Event(name, data) => {
                    off_screen &= self.off_screen(&name, &data);
                    self.events(&name, data, w, cx);
                }
                Message::Error(error) => {
                    off_screen = false;
                    self.fail(None, "Could not save your sessions.", &error);
                }
            }
        }
        self.settle(w, cx);
        if !off_screen || self.glance() != before {
            cx.notify();
        }
    }

    // Number keys

    /// Rows move while agents work, so a number belongs to the row that had it
    /// when the modifier went down. Holding it shows the numbers.
    pub(super) fn modifiers(&mut self, modifiers: Modifiers, w: &Window, cx: &mut Context<Self>) {
        let held =
            modifiers == Modifiers::secondary_key(cx) && (w.is_window_active() || demo::active());
        if held == self.numbers.keys.is_some() {
            return;
        }
        self.numbers.press += 1;
        if !held {
            self.numbers.keys = None;
            if std::mem::take(&mut self.numbers.shown) {
                cx.notify();
            }
            return;
        }
        let mut keys = self.sidebar_order();
        keys.truncate(9);
        self.numbers.keys = Some(keys);
        let press = self.numbers.press;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REVEAL).await;
            let _ = this.update(cx, |app, cx| {
                if app.numbers.press == press && app.numbers.keys.is_some() {
                    app.numbers.shown = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn numbered(&self, index: usize) -> Option<String> {
        match &self.numbers.keys {
            Some(keys) => keys.get(index).cloned(),
            None => self.sidebar_order().into_iter().nth(index),
        }
    }

    /// The number to show on a row.
    pub(super) fn number(&self, key: &str) -> Option<usize> {
        let keys = self.numbers.keys.as_ref().filter(|_| self.numbers.shown)?;
        Some(keys.iter().position(|k| k == key)? + 1)
    }
}
