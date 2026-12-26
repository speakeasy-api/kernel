use super::*;
use settings::Appearance;
use sidebar::{Activity, listed};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SessionAction {
    Pin,
    Rename,
    Fork,
    Archive,
    Connection,
}

#[derive(Clone, PartialEq)]
pub(super) enum Command {
    Panel(Panel),
    Launch(String),
    Select(String),
    /// Open a session at the message that contains `text`.
    Message {
        key: String,
        query: String,
        text: String,
    },
    /// Without a key, act on the open session.
    Session(SessionAction, Option<String>),
    Theme(Appearance),
    Sidebar,
    /// Take the keyboard to the next part of the window, or the one before it.
    Region(bool),
    Diffs,
    /// The next session that needs the user, and after those the next unread one.
    Waiting,
    /// The open session's request, or the next one of several.
    Answer,
    /// Forwards or backwards in sidebar order.
    Step(bool),
    /// The session with this number, counted from zero.
    Jump(usize),
    Copy,
    Find,
    /// The next match, or the one before it.
    FindStep(bool),
    Thoughts,
    Roster,
    Model,
    Browse,
    Changes,
    Transfer,
    Hide,
    HideOthers,
    ShowAll,
    Minimize,
    Zoom,
    FullScreen,
    CloseView,
    Quit,
    /// Take back the last archive or removed message.
    TakeBack,
}
// Rows are not virtual. More than this is not useful to scan by eye.
const SESSION_LIMIT: usize = 60;
const MESSAGE_LIMIT: usize = 40;
const RECENT_LIMIT: usize = 8;
const WORKSPACE_LIMIT: usize = 5;

struct Match {
    action: Command,
    group: &'static str,
    label: String,
    detail: String,
    hint: String,
    /// A line of the matching message, who said it, and where the match is.
    snippet: Option<(String, std::ops::Range<usize>)>,
}

fn boundary(text: &[char], index: usize) -> bool {
    text[index].is_alphanumeric() && (index == 0 || !text[index - 1].is_alphanumeric())
}

// Match word fragments in order: "nsk" or "newker" finds "New session in kernel".
// Each fragment must start a word, so long titles do not match everything.
// Work grows with word length times title length, whatever the text is.
fn fragments(word: &str, text: &[char]) -> bool {
    let mut ends: Option<Vec<bool>> = None;
    for ch in word.chars() {
        let mut next = vec![false; text.len()];
        let mut earlier = ends.is_none();
        for i in 0..text.len() {
            let previous = i > 0 && ends.as_ref().is_some_and(|ends| ends[i - 1]);
            earlier |= previous;
            next[i] = text[i] == ch && (previous || earlier && boundary(text, i));
        }
        if !next.contains(&true) {
            return false;
        }
        ends = Some(next);
    }
    true
}

/// Rank a lowercase query against a label and its supporting detail. Every word
/// must match. Titles beat details, and word starts beat the middle of words.
fn score(query: &str, label: &str, detail: &str) -> Option<usize> {
    let query = query.trim();
    if query.is_empty() {
        return Some(0);
    }
    let label = label.to_lowercase();
    let detail = detail.to_lowercase();
    let starts_word = |text: &str, at: usize| {
        !text[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    };
    let mut letters = None;
    let mut total = 0;
    let mut words = 0;
    for word in query.split_whitespace() {
        words += 1;
        total += if label.starts_with(word) {
            100
        } else if label
            .match_indices(word)
            .any(|(at, _)| starts_word(&label, at))
        {
            80
        } else if label.contains(word) {
            50
        } else if word.chars().nth(1).is_some()
            && fragments(
                word,
                letters.get_or_insert_with(|| label.chars().take(160).collect::<Vec<_>>()),
            )
        {
            40
        } else {
            let at = detail.find(word)?;
            if starts_word(&detail, at) { 30 } else { 20 }
        };
    }
    let phrase = if label == query {
        60
    } else if words > 1 && label.contains(query) {
        30
    } else {
        0
    };
    Some(total / words + phrase)
}

fn step<'a>(keys: &'a [String], active: Option<&str>, forward: bool) -> Option<&'a str> {
    let next = match keys.iter().position(|key| active == Some(key)) {
        Some(i) if forward => (i + 1) % keys.len(),
        Some(i) => (i + keys.len() - 1) % keys.len(),
        None if forward => 0,
        None => keys.len().checked_sub(1)?,
    };
    keys.get(next)
        .map(String::as_str)
        .filter(|key| active != Some(*key))
}

// Keep the first (most recent) position even when an original checkout later
// replaces a transferred environment as the launch target.
fn templates<'a>(entries: &[&'a Entry], selected: &str) -> Vec<&'a Entry> {
    let location = |e: &'a Entry| {
        (
            e.host.as_str(),
            e.harness["cwd"].as_str().unwrap_or_default(),
        )
    };
    let project = |e: &'a Entry| e.harness["workspaceId"].as_str().filter(|s| !s.is_empty());
    let mut projects = HashMap::new();
    for &entry in entries {
        if let Some(id) = project(entry) {
            let tracked = projects.entry(location(entry)).or_insert(Some(id));
            if *tracked != Some(id) {
                *tracked = None;
            }
        }
    }
    let mut seen = HashMap::new();
    let mut result = Vec::new();
    let priority = |e: &Entry| {
        (
            e.harness["environmentId"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            !e.host.is_empty(),
            e.host != selected,
        )
    };
    for &entry in entries {
        let (host, cwd) = location(entry);
        if cwd.is_empty() {
            continue;
        }
        let key = match project(entry).or_else(|| projects.get(&(host, cwd)).copied().flatten()) {
            Some(id) => (id, "", ""),
            None => ("", host, cwd),
        };
        match seen.entry(key) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(result.len());
                result.push(entry);
            }
            std::collections::hash_map::Entry::Occupied(slot) => {
                let previous = &mut result[*slot.get()];
                if priority(entry) < priority(previous) {
                    *previous = entry;
                }
            }
        }
    }
    result
}

pub(super) fn age(seconds: i64) -> String {
    match seconds {
        ..60 => "now".into(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        86400..604800 => format!("{}d", seconds / 86400),
        _ => format!("{}w", seconds / 604800),
    }
}

// .dialog and .dialog-backdrop are shared by command and workspace session search.
pub(super) fn dialog(width: f32, height: f32) -> Div {
    let narrow = width < 1024.;
    col()
        .w(px(if narrow {
            width.min(560.)
        } else {
            (width - 48.).min(560.)
        }))
        .max_w_full()
        .max_h(px(if narrow {
            (height - 36.).max(100.)
        } else {
            height * 0.60
        }))
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(EDGE))
        .overflow_hidden()
        .shadow_lg()
        .occlude()
}
pub(super) fn backdrop(width: f32, height: f32) -> Div {
    col()
        .absolute()
        .inset_0()
        .items_center()
        .when_else(
            width < 1024.,
            |s| s.justify_end(),
            |s| s.pt(px(height * 0.12)),
        )
        .bg(rgba(0x00000059))
        .occlude()
}

impl Kernel {
    pub(super) fn archive_matches(&self, cx: &App) -> Vec<String> {
        let query = self.search.read(cx).value().to_lowercase();
        let mut entries = self.catalog.visible();
        entries.retain(|e| {
            e.archived
                && score(
                    &query,
                    &view::title(e),
                    &format!(
                        "{} {} {} {} {}",
                        view::workspace(e),
                        e.host,
                        e.harness["cwd"],
                        e.harness["executable"],
                        e.session_id.as_deref().unwrap_or_default()
                    ),
                )
                .is_some()
        });
        entries.sort_by(|a, b| b.saved_at.cmp(&a.saved_at));
        entries.into_iter().map(|e| e.key.clone()).collect()
    }

    pub(super) fn unsent_mark(&self, key: &str) -> Option<String> {
        Some(format!("{} unsent", self.unsent.held(key)?.len()))
    }

    /// The state or age shown beside a session, and its color.
    pub(super) fn session_status(&self, e: &Entry) -> (String, u32) {
        let (label, color) = self.state_label(e);
        match self.activity(e) {
            // Paused messages wait for the user, who may not remember where.
            Activity::Ready | Activity::Offline | Activity::Idle
                if let Some(unsent) = self.unsent_mark(&e.key) =>
            {
                (unsent, AMBER)
            }
            Activity::Ready | Activity::Idle => (sidebar::last_active(e), DIM),
            _ => (label, color),
        }
    }

    /// The one set of session actions, for the palette, the actions dialog and the sidebar.
    pub(super) fn session_actions(
        &self,
        e: &Entry,
    ) -> Vec<(SessionAction, &'static str, &'static str)> {
        let mut actions = Vec::new();
        if e.archived {
            return actions;
        }
        let [rename, fork, archive] = sidebar::row_actions(e);
        let online = !self.offline(e);
        if listed(e) {
            actions.push((
                SessionAction::Pin,
                if e.pinned { "Unpin" } else { "Pin to top" },
                "pin",
            ));
        }
        // The rest is up to the owner.
        if self.foreign(&e.host) {
            return actions;
        }
        if rename && online {
            actions.push((SessionAction::Rename, "Rename", "pencil"));
        }
        if fork && online {
            actions.push((SessionAction::Fork, "Fork into a new session", "fork"));
        }
        // Without its process, a conversation that cannot be resumed has nothing
        // left to lose.
        let over = !self
            .sessions
            .get(&e.key)
            .is_some_and(|s| s.connected() || s.connecting);
        if (archive || over && !e.workspace_draft) && online {
            actions.push((SessionAction::Archive, "Archive", "archive"));
        }
        actions
    }

    fn run_session(
        &mut self,
        action: SessionAction,
        key: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = key.or_else(|| self.catalog.active.clone()) else {
            return;
        };
        let Some(entry) = self.catalog.get(&key) else {
            return;
        };
        // The menu bar offers every action. Ignore those this session lacks.
        if action != SessionAction::Connection
            && !self
                .session_actions(entry)
                .iter()
                .any(|(available, ..)| *available == action)
        {
            self.warn(None, "That isn’t available for this session.");
            return;
        }
        match action {
            SessionAction::Pin => {
                let pinned = !entry.pinned;
                self.set_pinned(&key, pinned);
            }
            SessionAction::Rename => self.show(Panel::Rename(key), w, cx),
            SessionAction::Fork => self.fork(&key, w, cx),
            SessionAction::Archive => self.archive_session(&key, w, cx),
            SessionAction::Connection => {
                if self.sessions.get(&key).is_some_and(Session::connected) {
                    self.close_session(&key, w, cx)
                } else {
                    self.select(&key, w, cx)
                }
            }
        }
    }

    fn session_match(&self, entry: &Entry, group: &'static str) -> Match {
        let mut detail = view::workspace(entry);
        if !entry.host.is_empty() && local_host(&self.mesh) != Some(entry.host.as_str()) {
            detail = format!("{detail} · {}", self.machine_label(&entry.host));
        }
        Match {
            action: Command::Select(entry.key.clone()),
            group,
            label: self.session_title(entry),
            detail,
            hint: if self.active() == Some(&entry.key) {
                "Open".into()
            } else if entry.archived {
                "Archived".into()
            } else {
                self.session_status(entry).0
            },
            snippet: None,
        }
    }

    /// What the open session offers, in groups with the everyday ones first.
    pub(super) fn session_commands(&self) -> Vec<(&'static str, Vec<(Command, String)>)> {
        use Command::*;
        let (mut talk, mut keep, mut agent) = (Vec::new(), Vec::new(), Vec::new());
        let add = |list: &mut Vec<_>, action, label: &str| list.push((action, label.to_owned()));
        if let Some(entry) = self.current() {
            for (action, label, _) in self.session_actions(entry) {
                let label = match action {
                    SessionAction::Pin if entry.pinned => "Unpin session",
                    SessionAction::Pin => "Pin session to top",
                    SessionAction::Rename => "Rename session",
                    SessionAction::Archive => "Archive session",
                    _ => label,
                };
                let everyday = action == SessionAction::Archive;
                let place = if everyday { 0 } else { keep.len() };
                keep.insert(place, (Session(action, None), label.to_owned()));
            }
        }
        if let Some(s) = self.session() {
            let connected = s.connected();
            if self.question.is_some() {
                add(&mut talk, Answer, "Go to the request");
            }
            let connection = Session(SessionAction::Connection, None);
            if !connected && !s.connecting {
                add(&mut talk, connection.clone(), "Reconnect session");
            }
            let own = self.current().is_none_or(|e| !self.foreign(&e.host));
            let writes = self.current().is_none_or(|e| !self.read_only(e));
            if self.current().is_some_and(|e| !e.workspace_draft) && writes {
                add(&mut talk, Changes, "Review workspace changes");
            }
            if connected
                && (s.wire["info"]["name"] == "kit"
                    || s.wire["capabilities"]["session"]["subagents"].is_object()
                    || !s.state.agents.is_empty())
            {
                add(&mut talk, Roster, "Show or hide agents and tasks");
            }
            if !s.state.turns.is_empty() {
                add(&mut talk, Find, "Find in conversation");
            }
            if connected {
                add(&mut talk, Copy, "Copy the last reply");
                add(&mut talk, Thoughts, "Expand or fold thoughts");
                if writes
                    && s.state.config.iter().any(|c| {
                        c["category"] == "model"
                            || (c["category"].is_null() && c["configId"] == "model")
                    })
                {
                    add(&mut agent, Model, "Choose model");
                }
                let settings = Panel(super::Panel::Configuration);
                if writes {
                    add(&mut agent, settings, "Session settings");
                }
                if own {
                    add(&mut agent, Browse, "Browse this workspace’s sessions");
                }
                if own && self.online().len() > 1 {
                    add(&mut agent, Transfer, "Copy workspace to another machine");
                }
                if own {
                    add(&mut agent, connection, "End agent process");
                }
            }
        }
        let mut groups = vec![("Conversation", talk), ("Session", keep), ("Agent", agent)];
        groups.retain(|(_, commands)| !commands.is_empty());
        groups
    }

    // Commands for the open session, then for the app.
    pub(super) fn commands(&self, narrow: bool) -> [Vec<(Command, String)>; 2] {
        use Command::*;
        let session = self.session_commands();
        let session = session.into_iter().flat_map(|(_, list)| list).collect();
        let mut app = Vec::new();
        let mut add = |action, label: &str| app.push((action, label.to_owned()));
        if let Some(label) = self.undo_label() {
            add(TakeBack, label);
        }
        add(Panel(super::Panel::Workspace), "New session…");
        add(Waiting, "Next session that needs you");
        add(Step(true), "Next session in the sidebar");
        add(Step(false), "Previous session in the sidebar");
        add(Panel(super::Panel::Archive), "Archived sessions");
        add(Panel(super::Panel::Machines), "Machines");
        add(Panel(super::Panel::Settings), "Settings");
        add(Panel(super::Panel::Shortcuts), "Keyboard shortcuts");
        add(
            Sidebar,
            if self.sidebar {
                "Hide sidebar"
            } else {
                "Show sidebar"
            },
        );
        if !narrow && cfg!(desktop) {
            add(
                Diffs,
                if self.catalog.settings.inline {
                    "Show diffs in the inspector"
                } else {
                    "Show diffs inline"
                },
            );
        }
        for (mode, label) in [
            (Appearance::System, "Theme: system"),
            (Appearance::Dark, "Theme: dark"),
            (Appearance::Light, "Theme: light"),
        ] {
            if mode != self.catalog.settings.theme {
                add(Theme(mode), label);
            }
        }
        [session, app]
    }

    // Results, plus how many matching sessions are not shown.
    fn palette<'a>(&'a self, narrow: bool, cx: &App) -> (Vec<Match>, usize) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let mut entries = self.catalog_rows();
        entries.sort_by(|a, b| {
            listed(b)
                .cmp(&listed(a))
                .then_with(|| b.sort_time().cmp(a.sort_time()))
        });
        let mut startable = entries.clone();
        startable.retain(|e| !self.foreign(&e.host));
        let launch = |entry: &Entry| {
            (
                Command::Launch(entry.key.clone()),
                format!("New session in {}", view::workspace(entry)),
            )
        };
        let bindings = shortcuts::all();
        let command = |group, (action, label): (Command, String)| Match {
            hint: shortcuts::keys_in(&bindings, &action),
            action,
            group,
            label,
            detail: String::new(),
            snippet: None,
        };
        let [session, mut app] = self.commands(narrow);
        if query.is_empty() {
            let waiting: Vec<_> = self
                .needs_you()
                .into_iter()
                .map(|e| (e, "Needs you"))
                .chain(self.unread().into_iter().map(|e| (e, "Unread")))
                .filter(|(e, _)| self.active() != Some(&e.key))
                .take(RECENT_LIMIT)
                .collect();
            // The open session is left out. With nothing waiting, Enter goes back to
            // the previous one.
            let recent: Vec<_> = entries
                .iter()
                .filter(|e| listed(e) && self.active() != Some(&e.key))
                .filter(|e| !waiting.iter().any(|(w, _)| w.key == e.key))
                .take(RECENT_LIMIT)
                .collect();
            app.extend(
                templates(&startable, &self.host)
                    .into_iter()
                    .take(WORKSPACE_LIMIT)
                    .map(launch),
            );
            let rows = waiting
                .into_iter()
                .map(|(e, group)| self.session_match(e, group))
                .chain(recent.into_iter().map(|e| self.session_match(e, "Recent")))
                .chain(session.into_iter().map(|c| command("This session", c)))
                .chain(app.into_iter().map(|c| command("Actions", c)))
                .collect();
            return (rows, 0);
        }
        app.extend(templates(&startable, &self.host).into_iter().map(launch));
        let mut actions: Vec<_> = session
            .into_iter()
            .chain(app)
            .filter_map(|c| Some((score(&query, &c.1, "")?, c)))
            .collect();
        // Stable sorts keep recent sessions first among equal matches.
        actions.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        let ranked = |entries: Vec<&'a Entry>| {
            let mut found: Vec<_> = entries
                .into_iter()
                .filter_map(|e| {
                    let detail = format!(
                        "{} {} {} {}",
                        view::workspace(e),
                        self.machine_label(&e.host),
                        workspace::harness_name(&e.harness),
                        e.harness["cwd"].as_str().unwrap_or_default()
                    );
                    Some((score(&query, &self.session_title(e), &detail)?, e))
                })
                .collect();
            found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            found
        };
        entries.retain(|e| listed(e));
        let sessions = ranked(entries);
        let archived = ranked(self.archived_rows());
        let hits = &self.messages.hits;
        let hidden = sessions.len().saturating_sub(SESSION_LIMIT)
            + archived.len().saturating_sub(SESSION_LIMIT)
            + hits.len().saturating_sub(MESSAGE_LIMIT);
        let best = |score: Option<usize>| score.unwrap_or_default();
        let actions_first =
            best(actions.first().map(|(s, _)| *s)) > best(sessions.first().map(|(s, _)| *s));
        let sessions = sessions
            .into_iter()
            .take(SESSION_LIMIT)
            .map(|(_, e)| self.session_match(e, "Sessions"));
        let actions = actions.into_iter().map(|(_, c)| command("Actions", c));
        let mut rows: Vec<_> = if actions_first {
            actions.chain(sessions).collect()
        } else {
            sessions.chain(actions).collect()
        };
        rows.extend(
            archived
                .into_iter()
                .take(SESSION_LIMIT)
                .map(|(_, e)| self.session_match(e, "Archived")),
        );
        // Last, because they arrive while the rows above are already in use.
        rows.extend(hits.iter().take(MESSAGE_LIMIT).filter_map(|hit| {
            let entry = self.catalog.get(&hit.key)?;
            let who = if hit.found.mine { "You: " } else { "Agent: " };
            let (line, range) = messages::snippet(&hit.found.text, &query);
            Some(Match {
                action: self.message_command(hit),
                snippet: Some((
                    format!("{who}{line}"),
                    range.start + who.len()..range.end + who.len(),
                )),
                ..self.session_match(entry, "In messages")
            })
        }));
        (rows, hidden)
    }

    #[cfg(test)]
    pub(super) fn palette_rows(&self, cx: &App) -> Vec<(&'static str, String)> {
        let (rows, _) = self.palette(false, cx);
        rows.into_iter().map(|row| (row.group, row.label)).collect()
    }

    pub(super) fn palette_key(&mut self, key: &Keystroke, w: &mut Window, cx: &mut Context<Self>) {
        if self.search.read(cx).is_composing() {
            return;
        }
        match key.key.as_str() {
            "escape" => self.show(Panel::None, w, cx),
            "up" | "down" | "enter" => {
                let (rows, _) = self.palette(w.viewport_size().width < px(1024.), cx);
                let last = rows.len().saturating_sub(1);
                self.selected = self.selected.min(last);
                if key.key == "enter" {
                    if let Some(item) = rows.into_iter().nth(self.selected) {
                        self.execute(item.action, w, cx);
                    }
                } else {
                    self.selected = if key.key == "up" {
                        self.selected.saturating_sub(1)
                    } else {
                        (self.selected + 1).min(last)
                    };
                    self.palette_scroll
                        .scroll_to_item(self.selected, ScrollStrategy::Nearest);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        w.prevent_default();
        cx.notify();
    }

    pub(super) fn search_overlay(
        &mut self,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let narrow = width < 1024.;
        let (items, hidden) = self.palette(narrow, cx);
        self.selected = self.selected.min(items.len().saturating_sub(1));
        // Titles are what people look for, so other details go below them here.
        let stacked = cfg!(mobile) || width < 760.;
        let row_height = if narrow || cfg!(mobile) { 44. } else { 34. };
        // One direct child per command, including its optional group caption.
        // The shared archive scroll handle receives selection and query resets.
        let mut handle = self.palette_scroll.0.borrow_mut();
        let scroll = handle.base_handle.clone();
        if let Some(request) = handle.deferred_scroll_to_item.take() {
            scroll.scroll_to_item(request.item_index);
        }
        drop(handle);
        let count = items.len();
        let mut list = col()
            .id("palette-results")
            .role(Role::ListBox)
            .aria_label("Results")
            .w_full()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&scroll);
        if items.is_empty() {
            list = list.child(
                div()
                    .p(px(14.))
                    .text_color(rgb(DIM))
                    .text_size(scaled(12.5))
                    .child("No session, message or command matches."),
            );
        }
        let mut previous = None;
        for (i, item) in items.into_iter().enumerate() {
            let active = i == self.selected;
            let detail = (!item.detail.is_empty()).then(|| {
                mono()
                    .truncate()
                    .text_color(rgb(DIM))
                    .child(item.detail.clone())
            });
            let hint = mono()
                .flex_none()
                .text_color(rgb(if active { MUTED } else { DIM }))
                .child(item.hint.clone());
            let (below, beside) = if stacked && detail.is_some() {
                let line = row().w_full().justify_between().gap(px(12.));
                let detail = detail.map(|detail| detail.flex_1().min_w_0());
                (Some(line.children(detail).child(hint)), None)
            } else {
                let detail = detail.map(|detail| detail.max_w(relative(0.34)));
                (None, Some((detail, hint)))
            };
            let mut group = col().flex_none().w_full();
            if previous != Some(item.group) {
                group = group.child(
                    row()
                        .h(px(33.))
                        .pt(px(6.))
                        .px(px(14.))
                        .overflow_hidden()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(scaled(10.5))
                        .text_color(rgb(DIM))
                        .children(
                            item.group
                                .to_uppercase()
                                .chars()
                                .map(|ch| div().flex_none().mr(px(1.47)).child(ch.to_string())),
                        ),
                );
                previous = Some(item.group);
            }
            list = list.child(
                group.child(
                    row()
                        .id(("command", i))
                        .w_full()
                        .min_h(px(row_height))
                        .when(item.snippet.is_some() || below.is_some(), |s| s.py(px(6.)))
                        .px(px(14.))
                        .gap(px(16.))
                        .cursor_pointer()
                        .text_size(scaled(13.))
                        .text_color(rgb(if active { TX } else { MUTED }))
                        .when(active, |s| s.bg(rgb(HOVER)))
                        .role(Role::ListBoxOption)
                        .aria_label(
                            [&item.label, &item.detail, &item.hint]
                                .into_iter()
                                .chain(item.snippet.as_ref().map(|(line, _)| line))
                                .filter(|text| !text.is_empty())
                                .map(String::as_str)
                                .collect::<Vec<_>>()
                                .join(", "),
                        )
                        .aria_selected(active)
                        .aria_position_in_set(i + 1)
                        .aria_size_of_set(count)
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .when_else(
                                            stacked,
                                            |s| s.line_clamp(2).text_ellipsis(),
                                            |s| s.truncate(),
                                        )
                                        .child(item.label),
                                )
                                .when_some(item.snippet, |s, (line, range)| {
                                    let mark = HighlightStyle {
                                        color: Some(rgb(TX).into()),
                                        font_weight: Some(FontWeight::MEDIUM),
                                        underline: Some(UnderlineStyle {
                                            thickness: px(1.),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    };
                                    s.child(
                                        div()
                                            .truncate()
                                            .text_size(scaled(12.))
                                            .text_color(rgb(DIM))
                                            .child(StyledText::new(line).with_highlights(
                                                (!range.is_empty()).then_some((range, mark)),
                                            )),
                                    )
                                })
                                .children(below),
                        )
                        .when_some(beside, |s, (detail, hint)| s.children(detail).child(hint))
                        .on_mouse_move(cx.listener(move |app, _, _, cx| {
                            if app.selected != i {
                                app.selected = i;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |app, _, w, cx| {
                            app.execute(item.action.clone(), w, cx)
                        })),
                ),
            );
        }
        if hidden > 0 {
            list = list.child(
                div()
                    .flex_none()
                    .p(px(14.))
                    .text_size(scaled(12.5))
                    .text_color(rgb(MUTED))
                    .child(format!(
                        "{hidden} more {} Keep typing to narrow the list.",
                        if hidden == 1 {
                            "session matches."
                        } else {
                            "sessions match."
                        }
                    )),
            );
        }
        let pane = dialog(width, height)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                row()
                    .h(px(36.))
                    .w_full()
                    .flex_none()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(
                        Input::new(&self.search)
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false)
                            .font_family(MONO)
                            .text_size(scaled(12.5))
                            .px(px(14.)),
                    ),
            )
            .child(list)
            .children(self.messages.status().map(|status| {
                div()
                    .id("message-search")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .flex_none()
                    .px(px(14.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .text_size(scaled(12.))
                    .text_color(rgb(MUTED))
                    .child(status)
            }))
            .when_else(
                narrow,
                |pane| {
                    pane.child(
                        ui::control("close-palette", Role::Button, "Close")
                            .justify_center()
                            .h(px(44.))
                            .flex_none()
                            .hover(|s| s.bg(rgb(HOVER)))
                            .child("Close")
                            .on_click(cx.listener(|app, _, w, cx| app.show(Panel::None, w, cx))),
                    )
                },
                |pane| {
                    pane.child(
                        row()
                            .flex_none()
                            .h(px(30.))
                            .px(px(14.))
                            .border_t_1()
                            .border_color(rgb(LINE))
                            .font_family(MONO)
                            .text_size(scaled(10.5))
                            .text_color(rgb(DIM))
                            .child(format!(
                                "↑↓ to move · {} to open · {} to close",
                                shortcuts::format("enter"),
                                shortcuts::format("escape")
                            )),
                    )
                },
            );
        backdrop(width, height)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _, w, cx| app.show(Panel::None, w, cx)),
            )
            .child(pane)
    }
    /// Run a shortcut or menu command. Asking for an open panel again closes it.
    pub(super) fn run(&mut self, command: Command, w: &mut Window, cx: &mut Context<Self>) {
        let close = match &command {
            Command::Panel(panel @ (Panel::Search | Panel::Settings | Panel::Shortcuts)) => {
                self.panel == *panel
            }
            Command::Roster => self.panel == Panel::Dock,
            _ => false,
        };
        if close {
            self.show(Panel::None, w, cx);
        } else {
            self.execute(command, w, cx);
        }
    }
    pub(super) fn execute(&mut self, command: Command, w: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Select(key) => return self.select(&key, w, cx),
            Command::Message { key, query, text } => {
                return self.open_message(key, query, text, w, cx);
            }
            _ => {}
        }
        // These leave whatever is open alone.
        match command {
            Command::Sidebar => return self.toggle(w, cx),
            Command::Region(forward) => return self.step_region(forward, w, cx),
            Command::Hide => return cx.hide(),
            Command::HideOthers => return cx.hide_other_apps(),
            Command::ShowAll => return cx.unhide_other_apps(),
            Command::Minimize => return w.minimize_window(),
            Command::Zoom => return w.zoom_window(),
            Command::FullScreen => return w.toggle_fullscreen(),
            Command::CloseView => return self.leave_view(w, cx),
            Command::Quit => {
                if self.may_quit(w, cx) {
                    cx.quit()
                }
                return;
            }
            _ => {}
        }
        // These act on the conversation on screen, which may be a subagent's.
        let reads = matches!(
            command,
            Command::Find | Command::FindStep(_) | Command::Thoughts
        );
        if self.panel != Panel::None && !(reads && self.dock_child_active()) {
            self.show(Panel::None, w, cx);
        }
        match command {
            Command::Panel(panel) => self.show(panel, w, cx),
            Command::Launch(k) => {
                if let Some(e) = self.catalog.get(&k).cloned() {
                    self.start_in(e.host, e.harness, w, cx)
                }
            }
            Command::Theme(mode) => self.set_theme(mode, w, cx),
            Command::Session(action, key) => self.run_session(action, key, w, cx),
            Command::Diffs => {
                self.catalog.settings.inline = !self.catalog.settings.inline;
                self.dirty = true;
                self.sync(w, cx);
            }
            Command::Waiting => {
                let mut rows = self.needs_you();
                rows.extend(self.unread());
                let next = rows
                    .iter()
                    .position(|e| self.active() == Some(&e.key))
                    .map_or(0, |i| (i + 1) % rows.len());
                if let Some(key) = rows.get(next).map(|e| e.key.clone()) {
                    if self.active() != Some(&key) {
                        self.select(&key, w, cx);
                    }
                    self.reaching = Some(key);
                    self.reach_request(w, cx);
                }
            }
            Command::Answer => self.go_to_request(w, cx),
            Command::Step(forward) => {
                let keys = self.sidebar_order();
                if let Some(key) = step(&keys, self.active(), forward).map(str::to_owned) {
                    self.select(&key, w, cx);
                }
            }
            Command::Jump(index) => {
                if let Some(key) = self.numbered(index) {
                    self.select(&key, w, cx);
                }
            }
            Command::Copy => {
                if let Some(reply) = self.last_reply().map(str::to_owned) {
                    cx.write_to_clipboard(ClipboardItem::new_string(reply));
                    self.inform(None, "Copied the last reply.");
                } else {
                    self.warn(None, "There is no reply to copy yet.");
                }
            }
            Command::Find => {
                if let Some(timeline) = self.shown_timeline() {
                    timeline.update(cx, |t, cx| t.find(w, cx));
                }
            }
            Command::FindStep(forward) => {
                if let Some(timeline) = self.shown_timeline() {
                    timeline.update(cx, |t, cx| t.find_step(forward, w, cx));
                }
            }
            Command::Thoughts => {
                if let Some(timeline) = self.shown_timeline() {
                    timeline.update(cx, |t, cx| t.toggle_thoughts(cx));
                }
            }
            Command::Roster => self.show_dock(w, cx),
            Command::Model => {
                if let Some(v) = self.session().and_then(|s| s.views.as_ref()) {
                    v.editor.update(cx, |e, cx| e.choose_model(w, cx));
                }
            }
            Command::Changes => self.reach_environment(w, cx),
            Command::Transfer => {
                self.show(Panel::Workspace, w, cx);
                if self.panel == Panel::Workspace {
                    self.workspace.update(cx, |p, cx| p.new_environment(w, cx));
                }
            }
            Command::Browse => self.browse_sessions(w, cx),
            Command::TakeBack => self.undo(w, cx),
            Command::Select(_)
            | Command::Message { .. }
            | Command::Sidebar
            | Command::Region(_)
            | Command::Hide
            | Command::HideOthers
            | Command::ShowAll
            | Command::Minimize
            | Command::Zoom
            | Command::FullScreen
            | Command::CloseView
            | Command::Quit => unreachable!("handled above"),
        }
        cx.notify();
    }
    pub(super) fn browse_sessions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.show(Panel::Workspace, w, cx);
        if self.panel == Panel::Workspace {
            self.workspace
                .update(cx, |panel, cx| panel.browse_sessions(w, cx));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{score, step};

    #[test]
    fn finds_terms_across_workspace_and_title() {
        assert!(score("kernel fix", "Fix picker", "/projects/Kernel").is_some());
        assert!(score("kernel agents", "Fix picker", "/projects/Kernel").is_none());
        assert_eq!(score("  ", "Anything", ""), Some(0));
    }

    #[test]
    fn partial_titles_rank_above_incidental_matches() {
        let rank = |query: &str| {
            let mut rows = [
                ("Prefix cleanup", "/work/api"),
                ("Tidy the build", "/work/fixtures"),
                ("Please fix the picker", "/work/api"),
                ("Fix the model picker", "/work/api"),
            ]
            .into_iter()
            .filter_map(|(label, detail)| Some((score(query, label, detail)?, label)))
            .collect::<Vec<_>>();
            rows.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            rows.into_iter().map(|(_, label)| label).collect::<Vec<_>>()
        };
        assert_eq!(
            rank("fix"),
            [
                "Fix the model picker",
                "Please fix the picker",
                "Prefix cleanup",
                "Tidy the build"
            ]
        );
        assert_eq!(rank("fix pick")[0], "Fix the model picker");
        assert_eq!(rank("ftmp"), ["Fix the model picker"]);
        assert_eq!(rank("fixmod"), ["Fix the model picker"]);
        // Letters scattered inside words are not a match.
        assert!(rank("xmk").is_empty());
    }

    #[test]
    fn search_handles_unicode_and_hostile_repetition() {
        assert!(score("été", "Plan d’été", "").is_some());
        let label = "a ".repeat(200);
        assert!(score(&"a".repeat(60), &label, "").is_some());
        assert!(score(&"ab".repeat(60), &label, "").is_none());
    }

    #[test]
    fn stepping_wraps_and_enters_from_either_end() {
        let keys = ["a", "b", "c"].map(String::from);
        assert_eq!(step(&keys, Some("a"), true), Some("b"));
        assert_eq!(step(&keys, Some("c"), true), Some("a"));
        assert_eq!(step(&keys, Some("a"), false), Some("c"));
        assert_eq!(step(&keys, None, true), Some("a"));
        assert_eq!(step(&keys, None, false), Some("c"));
        assert_eq!(step(&keys[..1], Some("a"), true), None);
        assert_eq!(step(&[], None, true), None);
        assert_eq!(step(&[], None, false), None);
    }
}
