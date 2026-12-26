//! What the user sees while a session has no live agent: why it is
//! disconnected, whether its history is safe, and what to do.
use super::*;
use gpui_kit::component::live_region::LiveRegion;

/// When to explain a connection that is taking its time.
const SLOW: Duration = Duration::from_secs(8);

struct Outage {
    title: String,
    /// The raw failure, explained by [`notices::Problem`].
    error: Option<String>,
    /// What to run before reconnecting can work.
    command: Option<String>,
    note: String,
    offline: bool,
    /// Reconnecting cannot bring the conversation back.
    ended: bool,
}

/// `offline` names the machine that runs the session if it is unreachable.
fn outage(entry: &Entry, offline: Option<&str>, error: Option<&str>) -> Outage {
    let resume = entry.features.as_ref().and_then(|f| f["resume"].as_bool());
    let gone = error.is_some_and(|e| {
        dispatch::session_gone(e, entry.session_id.as_deref().unwrap_or_default())
    });
    let started = entry.session_id.is_some() && !entry.workspace_draft;
    let ended = started && offline.is_none() && (gone || resume == Some(false));
    let note = match (started, offline.is_some(), resume) {
        (false, true, _) => "No conversation has started. Anything you typed is kept.",
        (false, false, _) => "No conversation has started. Anything you typed is kept.",
        _ if ended => "It can’t be resumed. Messages shown here stay until you close Kernel.",
        (true, true, Some(false)) => {
            "Kernel reconnects when it is back. Messages you write now wait here."
        }
        (true, true, _) => {
            "Kernel reconnects when it is back. Your history is saved on that machine, and messages you write now wait here."
        }
        (true, false, Some(true)) => "Your history is saved by the agent.",
        (true, false, _) => "Reconnecting loads the history the agent has saved.",
    };
    if offline.is_none()
        && let Some((title, command, note)) = error.and_then(notices::sign_in)
    {
        // Nothing else matters, or helps, until the user has signed in.
        return Outage {
            title,
            error: None,
            command: Some(command),
            note,
            offline: false,
            ended: false,
        };
    }
    Outage {
        command: None,
        title: offline.map_or_else(
            || {
                if gone {
                    "This session no longer exists".into()
                } else if started {
                    "Session disconnected".into()
                } else {
                    "The agent didn’t start".into()
                }
            },
            |name| format!("{name} is offline"),
        ),
        error: error
            .filter(|_| offline.is_none() && !gone)
            .map(str::to_owned),
        note: note.into(),
        offline: offline.is_some(),
        ended,
    }
}

impl Kernel {
    fn agent_place(&self, entry: &Entry) -> String {
        let agent = workspace::harness_name(&entry.harness);
        if entry.host.is_empty() {
            agent.to_string()
        } else {
            format!("{agent} on {}", self.machine_label(&entry.host))
        }
    }

    fn unreachable_machine(&self, entry: &Entry) -> Option<String> {
        let missing = if entry.host.is_empty() {
            cfg!(mobile)
        } else {
            self.mesh["hosts"].get(&entry.host).is_none()
                || self.mesh["network"].as_str().unwrap_or_default() != entry.network
        };
        missing.then(|| self.machine_label(&entry.host))
    }

    /// What the composer allows. Nothing is held for a session that cannot go on.
    pub(super) fn gate(&self, entry: &Entry, session: &Session) -> editor::Gate {
        let gate = editor::Gate::new(session, self.preferences_blocked(&entry.key));
        if self.over(entry, session) {
            gate.ended()
        } else if self.read_only(entry) {
            gate.read_only()
        } else {
            gate
        }
    }

    fn over(&self, entry: &Entry, session: &Session) -> bool {
        let offline = self.unreachable_machine(entry);
        !session.connected()
            && !session.connecting
            && outage(entry, offline.as_deref(), session.state.error.as_deref()).ended
    }

    /// When messages that wait here can go out. The connection bar says the same.
    pub(super) fn waits_for(&self, entry: &Entry, session: &Session) -> String {
        const CHOICE: &str = "Nothing is sent until you choose.";
        if session.connected() {
            CHOICE.into()
        } else if session.connecting {
            format!("You can send once the agent is ready. {CHOICE}")
        } else if self.unreachable_machine(entry).is_some() {
            // The bar right above says when that can be.
            CHOICE.into()
        } else if self.over(entry, session) {
            "This session can’t be resumed. Edit a message to copy it into a new one.".into()
        } else if entry.session_id.is_some() {
            format!("Reconnect to send. {CHOICE}")
        } else {
            format!("Try again to start the agent. {CHOICE}")
        }
    }

    /// Why an existing conversation is empty. It must not look like a new one.
    pub(super) fn missing_history(
        &self,
        entry: &Entry,
        session: &Session,
    ) -> Option<timeline::Missing> {
        // A first message can still wait for the settings of a new session.
        if entry.session_id.is_none()
            || entry.workspace_draft
            || !session.queued.is_empty()
            || !session.state.turns.is_empty()
        {
            return None;
        }
        let agent = workspace::harness_name(&entry.harness);
        let offline = self.unreachable_machine(entry);
        let signed_out = !session.connecting
            && offline.is_none()
            && !session.connected()
            && outage(entry, None, session.state.error.as_deref())
                .command
                .is_some();
        if signed_out {
            // The bar below names the agent and the command.
            return Some(timeline::Missing {
                heading: "Sign in to open this conversation",
                reason: String::new(),
            });
        }
        let reason = if session.connecting {
            format!("Loading it from {}…", self.agent_place(entry))
        } else if let Some(machine) = &offline {
            format!(
                "It is stored on {machine}, which is offline. It loads here when {machine} is back."
            )
        } else if !session.connected() {
            if outage(entry, None, session.state.error.as_deref()).ended {
                format!(
                    "{agent} can’t reopen this conversation, and there is no copy on this device."
                )
            } else {
                "There is no copy on this device. Reconnect to load it from the agent.".into()
            }
        } else if session.state.truncated {
            "Earlier messages weren’t included when this session opened. You can continue here."
                .into()
        } else {
            format!("{agent} sent no earlier messages. You can continue here.")
        };
        let reason = match self.missed_message(&entry.key) {
            Some(text) if !session.connecting => {
                format!("{reason} Search found this in it: “{text}”")
            }
            _ => reason,
        };
        let heading = if session.connecting {
            "Loading conversation"
        } else {
            "Conversation history unavailable"
        };
        Some(timeline::Missing { heading, reason })
    }

    /// Sits between the conversation and the composer while disconnected.
    pub(super) fn connection_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let entry = self.current()?;
        let session = self.session()?;
        if session.connected() {
            return None;
        }
        let elapsed = session.since.map_or(Duration::ZERO, |t| t.elapsed());
        let bar = col()
            .flex_none()
            .w_full()
            .items_center()
            .px(px(if cfg!(mobile) { 12. } else { 20. }))
            .py(px(10.))
            .border_t_1()
            .border_color(rgb(LINE))
            .text_size(scaled(if cfg!(mobile) { 14. } else { 13. }))
            .line_height(scaled(if cfg!(mobile) { 21. } else { 19. }));
        let content = row()
            .id("connection-status")
            .role(Role::Status)
            .w_full()
            .max_w(px(780.))
            .flex_wrap()
            .gap(px(10.));
        if session.connecting {
            // A new or quick connection needs no more than the header status.
            if session.state.turns.is_empty() && elapsed < Duration::from_secs(4) {
                return None;
            }
            let text = format!("Connecting to {}…", self.agent_place(entry));
            return Some(
                bar.child(
                    content
                        .child(self.activity_mark(entry))
                        .child(
                            col()
                                .flex_1()
                                .min_w(px(180.))
                                .child(LiveRegion::new("connecting", text))
                                .child(div().text_color(rgb(MUTED)).child(if elapsed < SLOW {
                                    "What you see here stays while it connects."
                                } else {
                                    "Still waiting for the agent. You can open another session and come back."
                                })),
                        )
                        .when(elapsed >= SLOW, |el| el.child(seconds(elapsed))),
                )
                .into_any_element(),
            );
        }
        let offline = self.unreachable_machine(entry);
        let outage = outage(entry, offline.as_deref(), session.state.error.as_deref());
        let mut actions = row().flex_none().flex_wrap().gap(px(8.));
        if outage.offline {
            actions = actions.child(
                ui::button("outage-machines", "Open Machines", ui::Kind::Secondary)
                    .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Machines, w, cx))),
            );
        } else if outage.ended {
            actions = actions.child(
                ui::button("outage-new", "New session here", ui::Kind::Primary).on_click(
                    cx.listener(|a, _, w, cx| {
                        if let Some(e) = a.current().cloned() {
                            a.start_in(e.host, e.harness, w, cx);
                        }
                    }),
                ),
            );
        } else {
            let label = if entry.session_id.is_some() {
                "Reconnect"
            } else {
                "Try again"
            };
            // With a command to run first, that is the main step.
            let kind = match outage.command {
                Some(_) => ui::Kind::Secondary,
                None => ui::Kind::Primary,
            };
            actions = actions.child(ui::button("resume", label, kind).on_click(cx.listener(
                |a, _, w, cx| {
                    if let Some(key) = a.catalog.active.clone() {
                        a.select(&key, w, cx)
                    }
                },
            )));
        }
        Some(
            bar.child(
                content
                    .aria_label(format!("{}. {}", outage.title, outage.note))
                    .child(
                        col()
                            .flex_1()
                            // The buttons move below before the text gets cramped.
                            .min_w(scaled(240.))
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap(px(8.))
                                    .child(icon("warning", 14., AMBER))
                                    .child(LiveRegion::new("outage", outage.title)),
                            )
                            .when_some(outage.error, |el, error| {
                                el.child(notices::Problem::new("outage-reason", &error))
                            })
                            .child(div().pl(px(22.)).text_color(rgb(MUTED)).child(outage.note))
                            .children(outage.command.map(|command| {
                                row()
                                    .ml(px(22.))
                                    .mt(px(4.))
                                    .gap(px(10.))
                                    .flex_wrap()
                                    .child(mono().text_color(rgb(TX)).child(command.clone()))
                                    .children(notices::copy_command(&format!("Run `{command}`")))
                            })),
                    )
                    .child(actions),
            )
            .into_any_element(),
        )
    }

    fn activity_mark(&self, entry: &Entry) -> AnyElement {
        let id = workspace::harness_id(&entry.harness);
        if self.reduced_motion {
            harness_icon(id, 16., TX).into_any_element()
        } else {
            pulse(id, 16.).into_any_element()
        }
    }

    /// Replaces an empty conversation until the first replay arrives.
    pub(super) fn restoring_view(&self, entry: &Entry, cx: &mut Context<Self>) -> Div {
        let elapsed = self
            .session()
            .and_then(|s| s.since)
            .map_or(Duration::ZERO, |t| t.elapsed());
        let slow = elapsed >= SLOW;
        let text = if slow {
            "The agent is taking longer than usual to answer. You can work in another session while Kernel waits."
        } else {
            "Loading its history from the agent."
        };
        col()
            .id("restoring")
            .role(Role::Status)
            .aria_label("Restoring session")
            .max_w(px(420.))
            .px(px(20.))
            .items_center()
            .gap(px(12.))
            .child(
                row()
                    .gap(px(10.))
                    .child(self.activity_mark(entry))
                    .child(format!(
                        "Restoring session with {}…",
                        self.agent_place(entry)
                    )),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_center()
                    .text_color(rgb(MUTED))
                    .child(self.session_title(entry)),
            )
            .child(
                div()
                    .text_center()
                    .line_height(scaled(19.))
                    .text_color(rgb(MUTED))
                    .child(text),
            )
            .when(slow, |el| el.child(seconds(elapsed)))
            .child(
                row()
                    .gap(px(8.))
                    .child(
                        ui::button("restoring-new", "New session", ui::Kind::Secondary)
                            .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Workspace, w, cx))),
                    )
                    .child(
                        ui::button("restoring-search", "Open another", ui::Kind::Quiet)
                            .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Search, w, cx))),
                    ),
            )
            .map(|el| div().child(el))
    }
}

fn seconds(elapsed: Duration) -> Div {
    mono()
        .flex_none()
        .text_color(rgb(MUTED))
        .child(format!("{}s", elapsed.as_secs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn a_disconnected_session_says_why_and_whether_history_is_safe() {
        let mut e = Entry::default();
        e.session_id = Some("s".into());
        e.features = Some(json!({"resume":true}));
        let o = outage(&e, None, Some("Agent exited: 1"));
        assert!(!o.ended && o.error.is_some() && o.note.contains("saved by the agent"));

        let o = outage(&e, Some("Linux"), Some("Agent exited: 1"));
        assert_eq!(o.title, "Linux is offline");
        assert!(
            o.offline && o.error.is_none(),
            "an old error is not the cause"
        );
        assert!(o.note.contains("saved on that machine"));
        assert!(o.note.contains("Kernel reconnects") && o.note.contains("wait here"));

        let gone = r#"Agent error: {"code":-32002,"message":"Session not found."}"#;
        assert!(outage(&e, None, Some(gone)).ended);

        e.features = Some(json!({"resume":false}));
        let o = outage(&e, None, None);
        assert!(o.ended && o.note.contains("can’t be resumed"));
        assert!(!outage(&e, Some("Linux"), None).note.contains("saved"));
    }

    #[::core::prelude::v1::test]
    fn a_failed_sign_in_shows_one_cause_and_one_command() {
        let mut e = Entry::default();
        e.session_id = Some("s".into());
        e.features = Some(json!({"resume":true}));
        let raw = format!(
            "{}\nAgent error: {{\"code\":-32000}}",
            kernel_core::auth::REQUIRED
        );
        let error = workspace::sign_in_error(&json!({"harnessId":"codex"}), "Studio", raw);
        let o = outage(&e, None, Some(&error));
        assert_eq!(o.title, "Codex isn’t signed in");
        assert_eq!(o.command.as_deref(), Some("codex login"));
        assert_eq!(o.note, "Run this in a terminal on Studio, then reconnect.");
        assert!(o.error.is_none() && !o.ended && !o.offline);
        // Without a command to run, the ordinary explanation stays.
        let raw = kernel_core::auth::REQUIRED.to_owned();
        let error = workspace::sign_in_error(&json!({"executable":"/bin/mine"}), "", raw);
        let o = outage(&e, None, Some(&error));
        assert!(o.command.is_none() && o.error.is_some());
        // A machine that is offline comes first.
        assert!(outage(&e, Some("Studio"), Some("x")).offline);
    }

    #[::core::prelude::v1::test]
    fn a_session_that_never_started_can_be_retried() {
        let mut e = Entry::default();
        e.workspace_draft = true;
        let o = outage(&e, None, Some("Cannot launch kit: missing."));
        assert!(!o.ended && o.error.is_some());
        assert_eq!(o.title, "The agent didn’t start");
        assert!(o.note.contains("kept"));
    }
}
