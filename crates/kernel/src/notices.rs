//! App-level feedback. A notice belongs to the session it describes, or to the
//! whole window. Raw backend errors are explained first and kept as details.
use super::*;
use gpui_kit::{base::SelectableText, component::live_region::LiveRegion};
use lifecycle::Offer;

const SHOWN: usize = 2;

/// Something in the stack that goes away by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Timed {
    Notice(usize),
    Toast(usize),
}

/// What the user could read when the window was last drawn.
#[derive(Default)]
pub(super) struct Screen {
    pub shown: HashSet<Timed>,
    /// The whole list is open to be read.
    pub reading: bool,
}

/// Time left to read a message. It runs only while the message is on screen, and
/// starts again when it comes back.
#[derive(Default)]
pub(super) struct Clock {
    lifetime: Option<Duration>,
    seen: Option<Instant>,
    running: Option<Instant>,
    /// The pointer is on it.
    pub held: bool,
}
impl Clock {
    /// `None` stays until it is dismissed or no longer applies.
    pub(super) fn new(lifetime: Option<Duration>) -> Self {
        Self {
            lifetime,
            ..Self::default()
        }
    }
    /// Whether the time is up.
    pub(super) fn tick(&mut self, now: Instant, id: Timed, screen: &Screen) -> bool {
        if !screen.shown.contains(&id) {
            self.running = None;
            self.held = false;
            return false;
        }
        self.seen.get_or_insert(now);
        if self.held || screen.reading {
            self.running = None;
            return false;
        }
        let since = *self.running.get_or_insert(now);
        self.lifetime
            .is_some_and(|t| now.saturating_duration_since(since) >= t)
    }
}
const KEPT: usize = 12;
// A click that opens another view also acknowledges what was already on screen.
const SEEN: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Severity {
    /// Something worked or is in progress.
    Info,
    /// The app refused an action. Nothing broke.
    Warning,
    /// Something failed. It stays until dismissed or superseded.
    Error,
}

impl Severity {
    fn lifetime(self) -> Option<Duration> {
        match self {
            Self::Info => Some(Duration::from_secs(6)),
            Self::Warning => Some(Duration::from_secs(15)),
            Self::Error => None,
        }
    }
    fn mark(self) -> (&'static str, u32) {
        match self {
            Self::Info => ("info", MUTED),
            Self::Warning => ("warning", AMBER),
            Self::Error => ("error", RED),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Explained {
    pub text: String,
    pub details: Option<String>,
    /// Machines is where this can be fixed.
    pub machines: bool,
}

fn short(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.chars().count() > 180 {
        format!("{}…", line.chars().take(179).collect::<String>().trim_end())
    } else {
        line.to_owned()
    }
}

// JSON-RPC errors often hide the useful sentence behind "Internal error".
fn agent_message(raw: &str) -> Option<String> {
    let json = raw.split_once("Agent error:")?.1.trim();
    let error = serde_json::from_str::<Value>(json).ok()?;
    let data = &error["data"];
    let message = error["message"].as_str().unwrap_or_default().trim();
    let generic = matches!(
        message.trim_end_matches('.').to_ascii_lowercase().as_str(),
        "" | "internal error" | "invalid params" | "invalid request" | "server error"
    );
    let specific = [data, &data["message"], &data["details"], &data["error"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !s.trim().is_empty());
    let text = specific.filter(|_| generic).unwrap_or(message);
    (!text.is_empty()).then(|| short(text))
}

/// Say what happened and what to do next. Unrecognized text is kept as it is.
pub(super) fn explain(raw: &str) -> Explained {
    let raw = raw.trim();
    let lower = raw.to_lowercase();
    let has = |phrases: &[&str]| phrases.iter().any(|p| lower.contains(p));
    let word = |word: &str| {
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == word)
    };
    let mut machines = false;
    let text = if let Some((lead, _)) = raw
        .split_once("\nAgent error:")
        .filter(|(lead, _)| !lead.is_empty() && !lead.starts_with(kernel_core::auth::REQUIRED))
    {
        // Already explained for this harness, with the original after it.
        short(lead)
    } else if let Some(rest) = raw.strip_prefix("Cannot launch ") {
        let program = rest.split(": ").next().unwrap_or(rest);
        format!(
            "Kernel could not start {program}. Install it where the session runs, or correct its path in Manage harnesses."
        )
    } else if raw.starts_with(kernel_core::auth::REQUIRED)
        || kernel_core::auth::asks_to_sign_in(raw)
    {
        "The agent needs you to sign in. Sign in with its command-line tool (for Kit, run kit auth login), then try again.".into()
    } else if has(&["session is actively locked"]) {
        "This session is open in another app or terminal. Close it there, then try again.".into()
    } else if has(&["session not found", "no conversation found"])
        || lower.contains("session") && has(&["does not exist", "no longer exists"])
    {
        "The agent no longer has this session. Start a new one to continue.".into()
    } else if has(&[
        "rate limit",
        "rate_limit",
        "too many requests",
        "usage limit",
    ]) || word("429")
    {
        "The model provider is limiting requests. Wait a few minutes, then try again.".into()
    } else if has(&["remote request timed out", "host disconnected"]) {
        // The reply was lost, so it is unknown whether the action ran.
        machines = true;
        "The other machine stopped answering. The action may still have finished there, so check before you repeat it.".into()
    } else if has(&[
        "host offline",
        "mesh connection",
        "tailscale connection timed out",
        "that machine is offline",
        "this machine is offline",
    ]) {
        machines = true;
        "That machine is offline. Check that it is awake and connected to Tailscale, then try again.".into()
    } else if lower.ends_with(" is offline.") && !raw.contains('\n') {
        machines = true;
        format!("{raw} Check that it is awake and connected to Tailscale.")
    } else if has(&[
        "agent exited",
        "agent connection",
        "connection is closed or unknown",
        "agent closed protocol",
        "agent stdin",
    ]) {
        "The agent stopped unexpectedly. Reconnect the session to continue.".into()
    } else if has(&[
        "connection refused",
        "connection reset",
        "network is unreachable",
        "network error",
        "dns error",
        "could not resolve",
        "error sending request",
        "fetch failed",
        "econnrefused",
        "enotfound",
        "etimedout",
    ]) {
        "The agent could not reach the network. Check your connection, then try again.".into()
    } else if lower.ends_with(" timed out") && !lower.contains(". ") {
        "The agent did not answer in time. Try again, or reconnect the session if it keeps happening.".into()
    } else if let Some(message) = agent_message(raw) {
        format!("The agent reported a problem: {message}")
    } else {
        short(raw)
    };
    let text = if text.is_empty() {
        "Something went wrong, and no reason was given.".into()
    } else {
        text
    };
    let details = (!raw.is_empty() && !text.starts_with(raw)).then(|| raw.to_owned());
    Explained {
        text,
        details,
        machines,
    }
}

struct Notice {
    id: usize,
    severity: Severity,
    scope: Option<String>,
    explained: Explained,
    // One button that follows up on the message.
    offer: Option<Offer>,
    clock: Clock,
}

#[derive(Default)]
pub(super) struct Notices {
    // Oldest first.
    items: VecDeque<Notice>,
    next: usize,
    /// The user asked to see all of them.
    open: std::cell::Cell<bool>,
    /// The cards in the current frame.
    drawn: std::cell::RefCell<HashSet<Timed>>,
}

impl Notices {
    fn push(&mut self, severity: Severity, scope: Option<&str>, explained: Explained) {
        // A repeat refreshes the notice instead of stacking another one.
        let same = self
            .items
            .iter()
            .position(|n| {
                n.offer.is_none()
                    && n.scope.as_deref() == scope
                    && n.explained.text == explained.text
            })
            .and_then(|i| self.items.remove(i));
        let id = same.map_or_else(
            || {
                self.next += 1;
                self.next
            },
            |n| n.id,
        );
        self.add(Notice {
            id,
            severity,
            scope: scope.map(str::to_owned),
            explained,
            offer: None,
            clock: Clock::new(severity.lifetime()),
        });
    }

    fn add(&mut self, notice: Notice) {
        if self.items.len() == KEPT {
            let drop = self
                .items
                .iter()
                .position(|n| n.severity != Severity::Error)
                .unwrap_or(0);
            self.items.remove(drop);
        }
        self.items.push_back(notice);
    }

    /// `lifetime` is `None` when the message must be answered.
    pub(super) fn offer(
        &mut self,
        severity: Severity,
        text: String,
        offer: Offer,
        lifetime: Option<Duration>,
    ) {
        // Every removed message keeps its own Undo, even if two read the same.
        if !matches!(offer, Offer::Restore(..)) {
            self.items
                .retain(|n| n.offer.is_none() || n.explained.text != text);
        }
        self.next += 1;
        self.add(Notice {
            id: self.next,
            severity,
            scope: None,
            explained: Explained {
                text,
                details: None,
                machines: false,
            },
            offer: Some(offer),
            clock: Clock::new(lifetime),
        });
    }
    /// Drop offers that no longer apply.
    pub(super) fn retain_offers(&mut self, valid: impl Fn(&Offer) -> bool) -> bool {
        let count = self.items.len();
        self.items.retain(|n| n.offer.as_ref().is_none_or(&valid));
        self.items.len() != count
    }
    pub(super) fn take_offer(&mut self, id: usize) -> Option<Offer> {
        let index = self.items.iter().position(|n| n.id == id)?;
        self.items.remove(index)?.offer
    }
    pub(super) fn count(&self) -> usize {
        self.items.len()
    }
    pub(super) fn latest_offer(&self, wanted: impl Fn(&Offer) -> bool) -> Option<(usize, &Offer)> {
        let mut items = self.items.iter().rev();
        items.find_map(|n| Some((n.id, n.offer.as_ref().filter(|o| wanted(o))?)))
    }

    /// Window-wide notices and those of the open session. The most serious come
    /// first, so a passing note never covers one, then the newest.
    fn visible(&self, active: Option<&str>) -> Vec<&Notice> {
        let mut shown: Vec<_> = self
            .items
            .iter()
            .rev()
            .filter(|n| n.scope.is_none() || n.scope.as_deref() == active)
            .collect();
        shown.sort_by_key(|n| std::cmp::Reverse(n.severity));
        shown
    }

    /// The session got past its problems, or a new attempt replaces them.
    pub(super) fn clear(&mut self, session: &str) {
        self.items
            .retain(|n| n.severity == Severity::Info || n.scope.as_deref() != Some(session));
    }

    /// A machine came back.
    pub(super) fn machine_restored(&mut self) {
        self.items.retain(|n| !n.explained.machines);
    }

    pub(super) fn navigated(&mut self, now: Instant) {
        self.items.retain(|n| {
            let unread = |at| now.saturating_duration_since(at) < SEEN;
            n.scope.is_some() || n.offer.is_some() || n.clock.seen.is_none_or(unread)
        });
    }

    // Time runs only while a notice can be read, so messages behind "Show more"
    // or of a background session are still there later.
    pub(super) fn tick(
        &mut self,
        now: Instant,
        screen: &Screen,
        exists: impl Fn(&str) -> bool,
    ) -> bool {
        let count = self.items.len();
        self.items.retain_mut(|n| {
            !n.clock.tick(now, Timed::Notice(n.id), screen)
                && n.scope.as_deref().is_none_or(&exists)
        });
        self.items.len() != count
    }

    fn dismiss(&mut self, id: usize) {
        self.items.retain(|n| n.id != id);
    }

    fn hold(&mut self, id: usize, held: bool) {
        if let Some(n) = self.items.iter_mut().find(|n| n.id == id) {
            n.clock.held = held;
        }
    }

    /// A new frame is about to say what it shows.
    pub(super) fn redraw(&self) {
        self.drawn.borrow_mut().clear();
    }
}

/// The terminal command that an error asks the user to run.
fn command(text: &str) -> Option<&str> {
    let (command, _) = text.split_once("Run `")?.1.split_once('`')?;
    (!command.is_empty()).then_some(command)
}

/// A command stands out by its copy button, not by the marks around it.
pub(super) fn plain(text: &str) -> String {
    match command(text) {
        Some(_) => text.replace('`', ""),
        None => text.to_owned(),
    }
}

/// The cause and the command of an agent that wants the user to sign in, and
/// what to do with it.
pub(super) fn sign_in(raw: &str) -> Option<(String, String, String)> {
    let text = explain(raw).text;
    let command = command(&text)?.to_owned();
    let (cause, rest) = text.split_once(". Run `")?;
    if !cause.ends_with("isn’t signed in") {
        return None;
    }
    let (_, place) = rest.split_once("` ")?;
    let place = place.split_once(',').map_or(place, |(place, _)| place);
    let step = format!("Run this {place}, then reconnect.");
    Some((cause.to_owned(), command, step))
}

/// Copies just that command. Kernel never runs it.
pub(super) fn copy_command(text: &str) -> Option<impl IntoElement + use<>> {
    let command = command(text)?.to_owned();
    Some(
        row().ml(px(-4.)).text_size(scaled(12.)).child(
            content::CopyButton::icon(
                "copy-command",
                format!("Copy command: {command}"),
                command.into(),
            )
            .words("Copy command"),
        ),
    )
}

/// The original text of an explained error, closed until asked for.
#[derive(IntoElement)]
pub(super) struct Details {
    id: ElementId,
    raw: SharedString,
}

impl Details {
    fn new(id: impl Into<ElementId>, raw: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            raw: raw.into(),
        }
    }
}

impl RenderOnce for Details {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        w.with_id(self.id.clone(), |w| {
            let open = w.use_keyed_state("open", cx, |_, _| false);
            let copied = w.use_keyed_state("copied", cx, |_, _| None::<Instant>);
            let expanded = *open.read(cx);
            let done = copied.read(cx).is_some();
            let raw = self.raw.clone();
            let label = if expanded { "Hide details" } else { "Details" };
            col()
                .id(self.id)
                .min_w_0()
                .child(
                    row()
                        .ml(px(-8.))
                        .text_size(scaled(12.))
                        .child(
                            ui::button("toggle-details", label, ui::Kind::Quiet)
                                .aria_expanded(expanded)
                                .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 26. }))
                                .px(px(8.))
                                .text_color(rgb(MUTED))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    open.update(cx, |open, cx| {
                                        *open = !*open;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            ui::button(
                                "copy-details",
                                if done { "Copied" } else { "Copy details" },
                                ui::Kind::Quiet,
                            )
                            .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 26. }))
                            .px(px(8.))
                            .text_color(rgb(MUTED))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(raw.to_string()));
                                let token = Some(Instant::now());
                                copied.update(cx, |copied, cx| {
                                    *copied = token;
                                    cx.notify();
                                    cx.spawn(async move |this, cx| {
                                        cx.background_executor()
                                            .timer(Duration::from_millis(1500))
                                            .await;
                                        let _ = this.update(cx, |copied, cx| {
                                            if *copied == token {
                                                *copied = None;
                                                cx.notify();
                                            }
                                        });
                                    })
                                    .detach();
                                });
                            }),
                        ),
                )
                .when(expanded, |el| {
                    el.child(
                        div()
                            .id("raw")
                            .mt(px(4.))
                            .p(px(8.))
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .bg(rgb(BG))
                            .text_color(rgb(MUTED))
                            .font_family(MONO)
                            .text_size(scaled(11.))
                            .line_height(scaled(17.))
                            .child(SelectableText::new("text", self.raw).in_paint_order()),
                    )
                })
        })
    }
}

/// An error in place: a plain sentence, with the original behind Details.
#[derive(IntoElement)]
pub(super) struct Problem {
    id: SharedString,
    explained: Explained,
}

impl Problem {
    pub(super) fn new(id: impl Into<SharedString>, raw: &str) -> Self {
        Self {
            id: id.into(),
            explained: explain(raw),
        }
    }
}

impl RenderOnce for Problem {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Explained { text, details, .. } = self.explained;
        let copy = copy_command(&text);
        let text = plain(&text);
        div()
            .id(self.id.clone())
            .flex()
            .items_start()
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .child(div().flex_none().pt(px(2.)).child(icon("error", 14., RED)))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        LiveRegion::new("message", text)
                            .assertive()
                            .text_color(rgb(RED)),
                    )
                    .children(copy)
                    .when_some(details, |el, raw| el.child(Details::new("details", raw))),
            )
    }
}

impl Kernel {
    /// Something failed. `lead` says what was attempted and may be empty.
    pub(super) fn fail(&mut self, scope: Option<&str>, lead: &str, raw: &str) {
        let mut explained = explain(raw);
        if !lead.is_empty() {
            explained.text = format!("{lead} {}", explained.text);
        }
        if let Some(key) = scope
            && self.active() != Some(key)
            && let Some(session) = self.sessions.get_mut(key)
        {
            session.flagged = true;
        }
        self.notices.push(Severity::Error, scope, explained);
    }
    /// An action was refused. Say what to do instead.
    pub(super) fn warn(&mut self, scope: Option<&str>, text: impl Into<String>) {
        self.tell(Severity::Warning, scope, text.into());
    }
    /// Confirm something whose result is not visible by itself.
    pub(super) fn inform(&mut self, scope: Option<&str>, text: impl Into<String>) {
        self.tell(Severity::Info, scope, text.into());
    }
    fn tell(&mut self, severity: Severity, scope: Option<&str>, text: String) {
        let explained = Explained {
            text,
            details: None,
            machines: false,
        };
        self.notices.push(severity, scope, explained);
    }

    pub(super) fn screen(&self) -> Screen {
        // An open sidebar covers the strip in a narrow window.
        let covered = self.compact && self.sidebar && !self.dialog_open();
        Screen {
            shown: if covered {
                HashSet::new()
            } else {
                self.notices.drawn.borrow().clone()
            },
            reading: self.notices.open.get(),
        }
    }

    pub(super) fn feedback_tick(&mut self, cx: &mut Context<Self>) {
        let screen = self.screen();
        let changed = self.notices.tick(Instant::now(), &screen, |key| {
            self.catalog.sessions.iter().any(|e| e.key == key)
        });
        // Countdowns and slow-connection messages change without an event.
        if changed
            || self.machines.read(cx).counting()
            || self
                .session()
                .is_some_and(|s| s.connecting || s.stopping.is_some())
        {
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn has_notices(&self) -> bool {
        !self.notices.visible(self.active()).is_empty() || self.stopping().next().is_some()
    }

    /// The most urgent first: a pairing request, then what is stopping, then the rest.
    fn notice_cards(&self, cx: &mut Context<Self>) -> Vec<Card> {
        let request = self
            .machines
            .update(cx, |machines, cx| machines.approval(cx));
        let mut cards: Vec<Card> = request.into_iter().map(|card| (None, card)).collect();
        cards.extend(self.stopping().enumerate().map(|(i, title)| {
            let text = format!("Stopping “{title}”…");
            let card = card(("stopping", i))
                .role(Role::Status)
                .aria_label(text.clone())
                .p(px(12.))
                .child(LiveRegion::new("message", text));
            (None, card.into_any_element())
        }));
        for notice in self.notices.visible(self.active()) {
            let id = notice.id;
            let (mark, color) = notice.severity.mark();
            let text = plain(&notice.explained.text);
            cards.push((
                Some(Timed::Notice(id)),
                card(("notice", id))
                    .role(if notice.severity == Severity::Error {
                        Role::Alert
                    } else {
                        Role::Status
                    })
                    .aria_label(text.clone())
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .pl(px(12.))
                    .on_hover(cx.listener(move |app, held: &bool, _, _| {
                        app.notices.hold(id, *held);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .pt(px(if cfg!(mobile) { 15. } else { 12. }))
                            .child(icon(mark, 15., color)),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .py(px(if cfg!(mobile) { 12. } else { 10. }))
                            .gap(px(4.))
                            .child({
                                let region = LiveRegion::new("message", text.clone());
                                if notice.severity == Severity::Error {
                                    region.assertive()
                                } else {
                                    region
                                }
                            })
                            .when(
                                notice.explained.machines && self.panel != Panel::Machines,
                                |el| {
                                    el.child(
                                        row().child(
                                            ui::button(
                                                "notice-machines",
                                                "Open Machines",
                                                ui::Kind::Secondary,
                                            )
                                            .on_click(
                                                cx.listener(move |app, _, w, cx| {
                                                    app.notices.dismiss(id);
                                                    app.show(Panel::Machines, w, cx);
                                                }),
                                            ),
                                        ),
                                    )
                                },
                            )
                            .when_some(notice.offer.as_ref(), |el, offer| {
                                el.child(
                                    row().child(
                                        ui::button(
                                            "notice-offer",
                                            offer.label(),
                                            ui::Kind::Secondary,
                                        )
                                        .on_click(
                                            cx.listener(move |app, _, w, cx| app.accept(id, w, cx)),
                                        ),
                                    ),
                                )
                            })
                            .children(copy_command(&notice.explained.text))
                            .when_some(notice.explained.details.clone(), |el, raw| {
                                el.child(Details::new("details", raw))
                            }),
                    )
                    .child(
                        ui::icon_button("dismiss-notice", "x", "Dismiss")
                            .m(px(if cfg!(mobile) { 0. } else { 4. }))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.notices.dismiss(id);
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            ));
        }
        cards
    }

    /// The first few cards, and a button for the others.
    fn stack(&self, mut cards: Vec<Card>, limit: usize, cx: &mut Context<Self>) -> Option<Div> {
        let hidden = cards.len().saturating_sub(limit);
        if hidden == 0 {
            self.notices.open.set(false);
        }
        if cards.is_empty() {
            return None;
        }
        let pairing = self.machines.read(cx).asked();
        let open = self.notices.open.get();
        if !open {
            cards.truncate(limit);
        }
        let drawn = cards.iter().filter_map(|(id, _)| *id);
        self.notices.drawn.borrow_mut().extend(drawn);
        Some(
            col()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .children(cards.into_iter().map(|(_, card)| card))
                .when(hidden > 0, |stack| {
                    let label = if open {
                        "Show fewer".to_owned()
                    } else if limit > 0 {
                        format!("Show {hidden} more")
                    } else if pairing {
                        "Pairing request waiting. Show".to_owned()
                    } else if hidden == 1 {
                        "Show 1 alert".to_owned()
                    } else {
                        format!("Show {hidden} alerts")
                    };
                    stack.child(
                        ui::button("more-notices", label, ui::Kind::Quiet)
                            .aria_expanded(open)
                            .bg(rgb(PANEL))
                            .border_1()
                            .border_color(rgb(EDGE))
                            .occlude()
                            .text_color(rgb(if pairing && limit == 0 { AMBER } else { MUTED }))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.notices.open.set(!open);
                                cx.notify();
                            })),
                    )
                }),
        )
    }

    /// Notices over a dialog, where most actions are started.
    pub(super) fn notices_view(
        &self,
        left: f32,
        right: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let cards = self.notice_cards(cx);
        let stack = self.stack(cards, SHOWN, cx)?;
        Some(
            stack
                .absolute()
                .top(px(10.))
                .left(px(left))
                .right(px(right)),
        )
    }

    /// Notices and alerts about other sessions, laid over the top of the page. They
    /// take no space, so the page does not move when one comes or goes.
    pub(super) fn alerts(&self, w: &Window, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        // A dialog shows the notices itself. The rest waits until it closes.
        if self.dialog_open() {
            return None;
        }
        let (requests, outcomes) = self.toasts(cx);
        let mut cards = self.notice_cards(cx);
        let first = usize::from(!cards.is_empty()).min(cards.len());
        cards.splice(first..first, requests);
        cards.extend(outcomes);
        let height = w.viewport_size().height;
        // In a short window the stack must not reach the request or the composer.
        let asking = self.question.is_some();
        let small = cfg!(mobile) || height < px(760.);
        let short = asking || small;
        let limit = match (asking, small) {
            // Even one card could cover the request being answered.
            (true, true) => 0,
            (false, false) => SHOWN,
            _ => 1,
        };
        let stack = self.stack(cards, limit, cx)?;
        Some(
            stack
                .id("alerts")
                .py(px(8.))
                .max_h(height * if short { 0.3 } else { 0.45 })
                .overflow_y_scroll(),
        )
    }
}

/// A card in the stack, and its clock if it has one.
pub(super) type Card = (Option<Timed>, AnyElement);

/// The shared frame of notices and pairing requests.
pub(super) fn card(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .max_w(px(560.))
        .bg(rgb(PANEL))
        .text_color(rgb(TX))
        .text_size(scaled(if cfg!(mobile) { 14. } else { 13. }))
        .line_height(scaled(if cfg!(mobile) { 21. } else { 19. }))
        .border_1()
        .border_color(rgb(EDGE))
        .shadow_md()
        .occlude()
        // A notice over a dialog must not dismiss the dialog.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Explained {
        Explained {
            text: text.into(),
            details: None,
            machines: false,
        }
    }
    fn texts(n: &Notices, active: Option<&str>) -> Vec<String> {
        n.visible(active)
            .into_iter()
            .map(|n| n.explained.text.clone())
            .collect()
    }

    fn screen(n: &Notices, shown: &[&str], reading: bool) -> Screen {
        let items = n.items.iter();
        Screen {
            shown: items
                .filter(|n| shown.contains(&n.explained.text.as_str()))
                .map(|n| Timed::Notice(n.id))
                .collect(),
            reading,
        }
    }

    #[::core::prelude::v1::test]
    fn a_later_notice_does_not_replace_an_earlier_one_and_repeats_do_not_stack() {
        let mut n = Notices::default();
        n.push(Severity::Error, None, said("one"));
        n.push(Severity::Error, None, said("two"));
        let id = n.items[0].id;
        n.push(Severity::Error, None, said("one"));
        assert_eq!(texts(&n, None), ["one", "two"]);
        assert_eq!(n.items[1].id, id, "an expanded notice keeps its identity");
        n.push(Severity::Error, Some("a"), said("one"));
        assert_eq!(texts(&n, Some("a")).len(), 3);
    }

    #[::core::prelude::v1::test]
    fn session_notices_appear_only_over_their_session_and_wait_for_it() {
        let mut n = Notices::default();
        let now = Instant::now();
        n.push(Severity::Error, Some("a"), said("a failed"));
        n.push(Severity::Info, Some("a"), said("a note"));
        assert!(texts(&n, Some("b")).is_empty());
        let later = now + Duration::from_secs(60);
        let all = screen(&n, &["a failed", "a note"], false);
        assert!(!n.tick(now, &Screen::default(), |_| true));
        assert!(!n.tick(later, &all, |_| true), "it only just appeared");
        assert_eq!(texts(&n, Some("a")), ["a failed", "a note"]);
        assert!(n.tick(later + Duration::from_secs(7), &all, |_| true));
        assert_eq!(texts(&n, Some("a")), ["a failed"]);
        n.push(Severity::Info, Some("a"), said("sent as new"));
        n.clear("a");
        assert_eq!(texts(&n, Some("a")), ["sent as new"]);
        n.dismiss(n.items[0].id);
        n.push(Severity::Error, Some("gone"), said("x"));
        assert!(n.tick(now, &Screen::default(), |key| key != "gone"));
    }

    #[::core::prelude::v1::test]
    fn only_errors_stay_and_reading_pauses_the_clock() {
        let mut n = Notices::default();
        let now = Instant::now();
        for (s, text) in [
            (Severity::Info, "info"),
            (Severity::Warning, "warning"),
            (Severity::Error, "error"),
        ] {
            n.push(s, None, said(text));
        }
        let all = screen(&n, &["info", "warning", "error"], false);
        n.tick(now, &all, |_| true);
        let info = n.items[0].id;
        n.hold(info, true);
        n.tick(now + Duration::from_secs(20), &all, |_| true);
        assert_eq!(texts(&n, None), ["error", "info"]);
        n.hold(info, false);
        n.tick(now + Duration::from_secs(20), &all, |_| true);
        assert_eq!(texts(&n, None), ["error", "info"], "a full turn again");
        n.tick(now + Duration::from_secs(26), &all, |_| true);
        assert_eq!(texts(&n, None), ["error"]);
        // Moving on clears what was read, not what appeared under the click.
        n.navigated(now + Duration::from_secs(1));
        assert_eq!(n.items.len(), 1);
        n.navigated(now + SEEN);
        assert!(n.items.is_empty());
    }

    #[::core::prelude::v1::test]
    fn a_notice_behind_show_more_waits_until_it_was_on_screen() {
        let mut n = Notices::default();
        let at = |s| Instant::now() + Duration::from_secs(s);
        n.push(Severity::Info, None, said("hidden"));
        n.push(Severity::Info, None, said("shown"));
        let first = screen(&n, &["shown"], false);
        n.tick(at(0), &first, |_| true);
        n.tick(at(60), &first, |_| true);
        assert_eq!(texts(&n, None), ["hidden"]);
        n.navigated(at(60));
        assert_eq!(texts(&n, None), ["hidden"], "nobody could read it yet");
        // The open list holds still. The time starts when it closes.
        let open = screen(&n, &["hidden"], true);
        n.tick(at(100), &open, |_| true);
        n.tick(at(200), &open, |_| true);
        assert_eq!(texts(&n, None), ["hidden"]);
        let closed = screen(&n, &["hidden"], false);
        assert!(!n.tick(at(201), &closed, |_| true));
        assert!(n.tick(at(210), &closed, |_| true));
    }

    #[::core::prelude::v1::test]
    fn a_flood_keeps_the_newest_and_drops_notes_before_errors() {
        let mut n = Notices::default();
        n.push(Severity::Error, None, said("first error"));
        for i in 0..KEPT {
            n.push(Severity::Warning, None, said(&i.to_string()));
        }
        assert_eq!(n.items.len(), KEPT);
        assert_eq!(n.items[0].explained.text, "first error");
        n.push(Severity::Info, None, said("note"));
        assert_eq!(texts(&n, None)[..2], ["first error", "11"]);
        assert_eq!(texts(&n, None).last().unwrap(), "note");
    }

    #[::core::prelude::v1::test]
    fn common_backend_errors_lead_with_a_next_step_and_keep_the_original() {
        for (raw, expected) in [
            (
                "Agent authentication is required or failed. Sign in using the agent CLI outside Kernel (for Kit: kit auth login), then reconnect.",
                "sign in",
            ),
            (
                "Cannot launch codex-acp: No such file or directory (os error 2). Check the executable path and arguments.",
                "could not start codex-acp",
            ),
            (
                r#"Agent error: {"code":-32603,"message":"Internal error","data":"session is actively locked"}"#,
                "open in another",
            ),
            (
                r#"Agent error: {"code":-32002,"message":"Session not found."}"#,
                "no longer has this session",
            ),
            (
                r#"Agent error: {"code":-32603,"message":"HTTP 429 Too Many Requests"}"#,
                "limiting requests",
            ),
            (
                r#"Agent error: {"code":-32603,"message":"error sending request for url"}"#,
                "network",
            ),
            (
                "Agent exited: exit status: 1\nStderr (last 8 KiB): panic",
                "stopped unexpectedly",
            ),
            ("session/resume timed out", "did not answer in time"),
            ("Host offline", "That machine is offline"),
            ("Remote request timed out", "may still have finished"),
        ] {
            let e = explain(raw);
            assert!(e.text.contains(expected), "{raw} → {}", e.text);
            assert!(!e.text.contains('{') && !e.text.contains('\n'));
            assert_eq!(e.details.as_deref(), Some(raw));
        }
        assert!(explain("Host offline").machines);
        let raw = "Codex isn’t signed in. Run `codex login` in a terminal.\nAgent error: {\"code\":-32000}";
        let e = explain(raw);
        assert_eq!(
            e.text,
            "Codex isn’t signed in. Run `codex login` in a terminal."
        );
        assert_eq!(e.details.as_deref(), Some(raw));
        assert_eq!(command(&e.text), Some("codex login"));
        assert_eq!(command("Run it again, then `wait`."), None);
        assert!(
            explain("Linux is offline.")
                .text
                .starts_with("Linux is offline. ")
        );
    }

    #[::core::prelude::v1::test]
    fn unknown_errors_keep_their_words_without_the_protocol() {
        let e = explain(
            r#"Agent error: {"code":-32603,"message":"Internal error","data":{"details":"Model foo is retired"}}"#,
        );
        assert_eq!(e.text, "The agent reported a problem: Model foo is retired");
        assert!(e.details.unwrap().contains("-32603"));
        let plain = explain("Choose a folder first.");
        assert_eq!(plain, said("Choose a folder first."));
        let long = explain(&"x".repeat(400));
        assert_eq!(long.text.chars().count(), 180);
        assert_eq!(long.details.unwrap().len(), 400);
        // Ports and identifiers that contain 429 or 401 are not status codes.
        assert_eq!(explain("Job a4291 failed.").text, "Job a4291 failed.");
        assert!(!explain("").text.is_empty());
    }
}
