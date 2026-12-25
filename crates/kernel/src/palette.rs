use super::*;
use settings::Appearance;
use sidebar::listed;

#[derive(Clone)]
pub(super) enum Command {
    Panel(Panel),
    Launch(String),
    Select(String),
    Theme(Appearance),
    Sidebar,
    Diffs,
    Next,
    Copy,
    Thoughts,
    Roster,
    Model,
    Browse,
    Disconnect,
    Changes,
    Transfer,
}
const RESULT_LIMIT: usize = 60;

struct Match {
    action: Command,
    group: String,
    label: String,
    hint: String,
}

fn matches_query(query: &str, label: &str, detail: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let haystack = format!("{label} {detail}").to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(word))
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
                && matches_query(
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
        });
        entries.sort_by(|a, b| b.saved_at.cmp(&a.saved_at));
        entries.into_iter().map(|e| e.key.clone()).collect()
    }

    fn session_hint(&self, e: &Entry) -> String {
        if self.active() == Some(&e.key) {
            return "open".into();
        }
        let session = self.sessions.get(&e.key);
        let host = if e.host.is_empty() {
            local_host(&self.mesh).unwrap_or_default()
        } else {
            &e.host
        };
        let state = self.hosts.get(host).and_then(|h| {
            e.session_id
                .as_ref()
                .and_then(|id| h["states"][id].as_str())
        });
        if session.is_some_and(|s| !s.state.pending.is_empty())
            || matches!(state, Some("waiting" | "attention"))
        {
            return "attention".into();
        }
        if session.is_some_and(|s| s.unread) {
            return "unread".into();
        }
        if session.is_some_and(|s| s.state.running || s.connecting) || state == Some("working") {
            return "working".into();
        }
        if session.is_some_and(Session::connected) || state == Some("ready") {
            return "ready".into();
        }
        chrono::DateTime::parse_from_rfc3339(e.sort_time())
            .map(|date| age(chrono::Utc::now().timestamp() - date.timestamp()))
            .unwrap_or_default()
    }

    fn palette(&self, narrow: bool, cx: &App) -> Vec<Match> {
        use Command::*;
        let query = self.search.read(cx).value().to_lowercase();
        let mut rows = Vec::new();
        let mut add = |action, label: &str, hint: &str| {
            if rows.len() < RESULT_LIMIT && matches_query(&query, label, "Actions") {
                rows.push(Match {
                    action,
                    group: "Actions".into(),
                    label: label.into(),
                    hint: hint.into(),
                });
            }
        };
        let mut entries = self.catalog_rows();
        entries.sort_by(|a, b| {
            listed(b)
                .cmp(&listed(a))
                .then_with(|| b.sort_time().cmp(a.sort_time()))
        });
        add(Panel(super::Panel::Archive), "Archived sessions", "");
        add(Panel(super::Panel::Workspace), "New session…", "⌘N");
        for entry in templates(&entries, &self.host) {
            add(
                Launch(entry.key.clone()),
                &format!("New session in {}", view::workspace(entry)),
                "",
            );
        }
        if let Some(s) = self.session().filter(|s| s.connected()) {
            if s.state.config.iter().any(|c| {
                c["category"] == "model" || (c["category"].is_null() && c["configId"] == "model")
            }) {
                add(Model, "Choose model", "");
            }
            add(Browse, "Browse this workspace's sessions", "");
            if s.wire["info"]["name"] == "kit"
                || s.wire["capabilities"]["session"]["subagents"].is_object()
                || !s.state.agents.is_empty()
            {
                add(Roster, "Show or hide the agent roster", "⌃R");
            }
            add(Thoughts, "Expand or fold thoughts", "⌃T");
            add(Copy, "Copy the last reply", "⌃Y");
            add(Disconnect, "Disconnect", "");
        }
        if self.sessions.values().any(|s| !s.state.pending.is_empty()) {
            add(Next, "Next session waiting on you", "⌘J");
        }
        add(
            Sidebar,
            if self.sidebar {
                "Hide sidebar"
            } else {
                "Show sidebar"
            },
            "⌘\\",
        );
        if !narrow {
            add(
                Diffs,
                if self.catalog.settings.inline {
                    "Show diffs in the inspector"
                } else {
                    "Show diffs inline"
                },
                "",
            );
        }
        for (mode, label) in [
            (Appearance::System, "Theme: system"),
            (Appearance::Dark, "Theme: dark"),
            (Appearance::Light, "Theme: light"),
        ] {
            if mode != self.catalog.settings.theme {
                add(Theme(mode), label, "");
            }
        }
        if self.session().is_some_and(Session::connected) && self.online().len() > 1 {
            add(Transfer, "New environment", "");
        }
        if self
            .current()
            .is_some_and(|e| !e.host.is_empty() || self.mesh["hosting"].is_string())
        {
            add(Changes, "Review environment changes", "");
        }
        for entry in entries.into_iter().filter(|e| listed(e)) {
            if rows.len() == RESULT_LIMIT {
                break;
            }
            let group = view::workspace(entry);
            let label = view::title(entry);
            let host = self
                .hosts
                .get(&entry.host)
                .and_then(|v| v["name"].as_str())
                .unwrap_or(&entry.host);
            let detail = format!(
                "{} {} {} {}",
                group,
                host,
                workspace::harness_name(&entry.harness),
                entry.harness["cwd"].as_str().unwrap_or_default()
            );
            if matches_query(&query, &label, &detail) {
                rows.push(Match {
                    action: Select(entry.key.clone()),
                    group,
                    label,
                    hint: self.session_hint(entry),
                });
            }
        }
        rows
    }

    pub(super) fn palette_key(&mut self, key: &Keystroke, w: &mut Window, cx: &mut Context<Self>) {
        if self.search.read(cx).is_composing() {
            return;
        }
        match key.key.as_str() {
            "escape" => self.show(Panel::None, w, cx),
            "k" if key.modifiers.platform || key.modifiers.control => self.show(Panel::None, w, cx),
            "up" | "down" | "enter" => {
                let rows = self.palette(w.viewport_size().width < px(1024.), cx);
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
        let items = self.palette(narrow, cx);
        self.selected = self.selected.min(items.len().saturating_sub(1));
        let row_height = if narrow || cfg!(mobile) { 44. } else { 34. };
        // One direct child per command, including its optional group caption.
        // The shared archive scroll handle receives selection and query resets.
        let mut handle = self.palette_scroll.0.borrow_mut();
        let scroll = handle.base_handle.clone();
        if let Some(request) = handle.deferred_scroll_to_item.take() {
            scroll.scroll_to_item(request.item_index);
        }
        drop(handle);
        let mut list = col()
            .id("palette-results")
            .w_full()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&scroll);
        if items.is_empty() {
            list = list.child(
                div()
                    .p(px(14.))
                    .text_color(rgb(DIM))
                    .text_size(px(12.5))
                    .child("Nothing matches."),
            );
        }
        let mut previous = None;
        for (i, item) in items.into_iter().enumerate() {
            let active = i == self.selected;
            let mut group = col().flex_none().w_full();
            if previous.as_ref() != Some(&item.group) {
                group = group.child(
                    row()
                        .h(px(33.))
                        .pt(px(6.))
                        .px(px(14.))
                        .overflow_hidden()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(10.5))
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
                        .h(px(row_height))
                        .px(px(14.))
                        .gap(px(16.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(rgb(if active { TX } else { MUTED }))
                        .when(active, |s| s.bg(rgb(HOVER)))
                        .child(div().flex_1().min_w_0().truncate().child(item.label))
                        .child(
                            mono()
                                .flex_none()
                                .text_color(rgb(if active { MUTED } else { DIM }))
                                .child(item.hint),
                        )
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
                            .text_size(px(12.5))
                            .px(px(14.)),
                    ),
            )
            .child(list)
            .when_else(
                narrow,
                |pane| {
                    pane.child(
                        row()
                            .id("close-palette")
                            .justify_center()
                            .h(px(44.))
                            .flex_none()
                            .cursor_pointer()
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
                            .text_size(px(10.5))
                            .text_color(rgb(DIM))
                            .child("↑↓ to move · ↵ to run · esc to close"),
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
    pub(super) fn execute(&mut self, command: Command, w: &mut Window, cx: &mut Context<Self>) {
        if let Command::Select(key) = command {
            self.choose_result(&key, w, cx);
            return;
        }
        if self.panel != Panel::None {
            self.show(Panel::None, w, cx);
        }
        match command {
            Command::Panel(panel) => self.show(panel, w, cx),
            Command::Launch(k) => {
                if let Some(e) = self.catalog.get(&k).cloned() {
                    self.open_session(e.host, e.harness, None, String::new(), w, cx)
                }
            }
            Command::Theme(mode) => self.set_theme(mode, w, cx),
            Command::Sidebar => self.toggle(w, cx),
            Command::Diffs => {
                self.catalog.settings.inline = !self.catalog.settings.inline;
                self.dirty = true;
                self.sync(w, cx);
            }
            Command::Next => {
                let rows = self.catalog.visible();
                let start = rows
                    .iter()
                    .position(|e| self.active() == Some(&e.key))
                    .map_or(0, |i| i + 1);
                if let Some(key) = rows
                    .iter()
                    .cycle()
                    .skip(start)
                    .take(rows.len())
                    .find(|e| {
                        self.sessions
                            .get(&e.key)
                            .is_some_and(|s| !s.state.pending.is_empty())
                    })
                    .map(|e| e.key.clone())
                {
                    self.select(&key, w, cx);
                }
            }
            Command::Copy => {
                if let Some(turn) = self
                    .session()
                    .and_then(|s| s.state.turns.iter().rev().find(|t| !t.reply.is_empty()))
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(turn.reply.clone()));
                }
            }
            Command::Thoughts => {
                if let Some(v) = self.session().and_then(|s| s.views.as_ref()) {
                    v.timeline.update(cx, |t, cx| t.toggle_thoughts(cx));
                }
            }
            Command::Roster => self.show_dock(w, cx),
            Command::Model => {
                if let Some(v) = self.session().and_then(|s| s.views.as_ref()) {
                    v.editor.update(cx, |e, cx| e.choose_model(w, cx));
                }
            }
            Command::Disconnect => {
                if let Some(k) = self.catalog.active.clone() {
                    self.close_session(&k)
                }
            }
            Command::Changes => self.open_environment(w, cx),
            Command::Transfer => {
                self.show(Panel::Workspace, w, cx);
                if self.panel == Panel::Workspace {
                    self.workspace.update(cx, |p, cx| p.new_environment(cx));
                }
            }
            Command::Browse => self.browse_sessions(w, cx),
            Command::Select(_) => unreachable!(),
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
    use super::matches_query;
    #[test]
    fn finds_terms_across_workspace_and_title() {
        assert!(matches_query(
            "kernel fix",
            "Fix picker",
            "/projects/Kernel"
        ));
        assert!(!matches_query(
            "kernel agents",
            "Fix picker",
            "/projects/Kernel"
        ));
    }
}
