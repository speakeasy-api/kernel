use super::*;
use gpui_kit::base::SelectableText;
use gpui_kit::base::input::{MovePageDown, MovePageUp};
use palette::Command;
use sidebar::Activity;

// GPUI clears all height hints on first layout and on width changes. Without
// hints a pixel seek past the measured buffer can skip the entire gap between
// two visited regions. Seed that gap after layout, retaining actual sizes as
// hints. Ordinary scroll frames never rebuild the height index.
pub(super) fn virtual_list(state: &ListState, estimate: Pixels, list: impl IntoElement) -> Div {
    let previous_width = std::cell::Cell::new(state.viewport_bounds().size.width);
    let state = state.clone();
    div().child(list).on_children_prepainted(move |_, _, _| {
        let width = state.viewport_bounds().size.width;
        if width != previous_width.replace(width) && width > px(0.) {
            state.clone().with_uniform_item_height(estimate);
        }
    })
}

pub(super) fn title(e: &Entry) -> String {
    let title = e.display_title();
    if !title.trim().is_empty() && e.session_id.as_deref() != Some(title) {
        title.to_owned()
    } else {
        "New session".into()
    }
}
pub(super) fn workspace(e: &Entry) -> String {
    e.harness["workspaceName"]
        .as_str()
        .or_else(|| {
            e.harness["cwd"]
                .as_str()
                .and_then(|s| s.rsplit(['/', '\\']).next())
        })
        .unwrap_or("Workspace")
        .to_owned()
}
pub(super) fn dialog_close(cx: &Context<Kernel>) -> ui::Control {
    ui::icon_button("dismiss-dialog", "x", "Close").on_click(cx.listener(|app, _, w, cx| {
        cx.stop_propagation();
        app.show(Panel::None, w, cx);
    }))
}
pub(super) fn button(id: &'static str, label: impl Into<SharedString>) -> ui::Control {
    ui::button(id, label, ui::Kind::Quiet)
        .h(px(if cfg!(mobile) { ui::TOUCH } else { 38. }))
        .justify_start()
}
/// The buttons that end a dialog. The way out comes first and the action last.
pub(super) fn dialog_actions() -> Div {
    row()
        .flex_none()
        .justify_end()
        .flex_wrap()
        .p(px(14.))
        .pt_0()
        .gap(px(8.))
}
/// What a dialog says, spaced to match its title and [`dialog_actions`].
pub(super) fn dialog_text() -> Div {
    col().p(px(14.)).gap(px(8.)).line_height(scaled(20.))
}
fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}
fn progress(since: Instant, duration: f32, w: &mut Window) -> f32 {
    let t = (since.elapsed().as_secs_f32() / duration).min(1.);
    if t < 1. {
        w.request_animation_frame();
    }
    1. - (1. - t).powi(3)
}
fn cancel(cx: &Context<Kernel>) -> ui::Control {
    ui::button("cancel", "Cancel", ui::Kind::Secondary)
        .on_click(cx.listener(|app, _, w, cx| app.show(Panel::None, w, cx)))
}
/// A part of the window that the keyboard can go to directly.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Region {
    Sidebar,
    Conversation,
    Request,
    Composer,
    Changes,
}
/// What holds the keyboard for the parts without a control of their own.
pub(super) struct Regions {
    pub sidebar: FocusHandle,
    pub conversation: FocusHandle,
}
impl Regions {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            sidebar: cx.focus_handle(),
            conversation: cx.focus_handle(),
        }
    }
}
/// The narrowest window that shows the sidebar beside the page.
const DRAWER: f32 = 900.;
/// The widths the user can give the sidebar.
pub(super) const SIDEBAR: std::ops::Range<f32> = 256.0..520.0;
/// The width of a dialog that asks one question.
const CONFIRM: f32 = 460.;
impl Kernel {
    /// Whether a dialog covers the page. Workspace is a page of its own.
    pub(super) fn dialog_open(&self) -> bool {
        !matches!(self.panel, Panel::None | Panel::Workspace)
            && !self.dock_child_active()
            && !(cfg!(mobile) && self.sidebar && matches!(self.panel, Panel::Rename(_)))
    }
    fn dialog_title(&self) -> SharedString {
        match self.panel {
            Panel::Archive => "Archived sessions",
            Panel::Rename(_) => "Rename session",
            Panel::Delete(_) => "Delete archived session?",
            Panel::HideWorkspace { .. } => "Hide workspace?",
            Panel::Dock => "Agents",
            Panel::Preferences => "Session settings",
            Panel::Settings => "Settings",
            Panel::Shortcuts => "Keyboard shortcuts",
            Panel::Machines => "Machines",
            Panel::Search => "Search sessions, messages and commands",
            Panel::File => "File preview",
            Panel::Configuration => "Session settings",
            Panel::Report(ref title, _) => return title.clone().into(),
            Panel::Confirm(ref action) => action.heading(),
            Panel::Model(..) => "Switch model?",
            _ => "Session actions",
        }
        .into()
    }
    pub(super) fn show(&mut self, panel: Panel, w: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::File && panel != Panel::File {
            self.close_file(cx);
        }
        if self.panel == Panel::Machines && panel != Panel::Machines {
            self.machines.update(cx, |m, cx| m.dismiss(cx));
        }
        if self.panel == Panel::Workspace && panel != Panel::Workspace {
            self.workspace.update(cx, |p, cx| p.cancel(cx));
            self.start_at = None;
            // The form may have been looking at another machine.
            if let Some(entry) = self.current() {
                self.host = entry.host.clone();
            }
        }
        if self.panel == Panel::Dock && panel != Panel::Dock {
            self.dock_closed(cx);
        }
        if panel != Panel::Search {
            self.search_messages("", cx);
        }
        self.drawer_drag = None;
        if self.panel == Panel::Configuration {
            self.preferences.sheet = Default::default();
        }
        let covered = self.dialog_open();
        self.panel = panel;
        if self.dialog_open() && !covered {
            self.dialog.remember(w, cx);
        }
        if self.panel == Panel::Settings {
            self.find_editors();
        }
        self.selected = 0;
        self.palette_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.modal_start = Instant::now();
        match self.panel {
            Panel::None => {
                if cfg!(mobile) {
                    w.blur(cx)
                } else if !self.dialog.restore(&self.root, w, cx) {
                    self.focus(w, cx)
                }
            }
            Panel::Search | Panel::Rename(_) | Panel::Archive => {
                let value = if let Panel::Rename(key) = &self.panel {
                    self.catalog
                        .get(key)
                        .map(|e| e.display_title().to_owned())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                self.search.update(cx, |s, cx| {
                    s.set_placeholder(
                        match self.panel {
                            Panel::Rename(_) => "Empty restores the generated title",
                            Panel::Archive => "Search archived sessions…",
                            _ => "Search sessions, messages and commands",
                        },
                        w,
                        cx,
                    );
                    s.set_value(value, w, cx);
                    s.focus(w, cx);
                });
            }
            Panel::Machines => {
                w.focus(&self.dialog.handle, cx);
                self.refresh_mesh();
            }
            Panel::Workspace => {
                self.dialog.forget();
                self.cancel_preparation(cx);
                if self.online().is_empty() {
                    self.show(Panel::Machines, w, cx);
                    return;
                }
                self.close_drawer();
                self.workspace.update(cx, |p, _| p.origin = None);
                self.prepare_workspace(true, w, cx);
            }
            _ => {
                let target = if self.dialog_open() {
                    &self.dialog.handle
                } else {
                    &self.root
                };
                w.focus(target, cx)
            }
        }
        cx.notify();
    }
    /// Point the start form at another machine. The task stays, and the folder is
    /// the same project there if it has one.
    pub(super) fn move_start(
        &mut self,
        host: &str,
        folder: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = |path: &str| {
            path.rsplit(['/', '\\'])
                .find(|part| !part.is_empty())
                .map(str::to_owned)
        };
        let wanted = name(folder);
        let mut entries = self.catalog.visible();
        entries.retain(|e| e.host == host && sidebar::listed(e));
        entries.sort_by(|a, b| b.saved_at.cmp(&a.saved_at));
        let same = entries
            .iter()
            .find(|e| wanted.is_some() && e.harness["cwd"].as_str().and_then(name) == wanted)
            .map(|e| e.harness.clone());
        // Another project's folder would be a guess, so the form asks for one.
        let start = same.or_else(|| {
            let mut harness = entries.first()?.harness.clone();
            for field in [
                "cwd",
                "additionalDirectories",
                "workspaceId",
                "environmentId",
            ] {
                harness.as_object_mut()?.remove(field);
            }
            Some(harness)
        });
        self.start_at = start.map(|harness| (host.to_owned(), harness));
        self.host = host.to_owned();
        self.prepare_workspace(false, w, cx);
        cx.notify();
    }
    fn prepare_workspace(&mut self, focus: bool, w: &mut Window, cx: &mut Context<Self>) {
        let hosts = self.online();
        let Some(host) = hosts
            .iter()
            .find(|h| **h == self.host)
            .or_else(|| hosts.first())
            .cloned()
        else {
            return;
        };
        let network = self.mesh["network"].as_str().unwrap_or_default().to_owned();
        let mut entries = self.catalog.visible();
        entries.retain(|e| e.host == host && sidebar::listed(e));
        entries.sort_by(|a, b| b.saved_at.cmp(&a.saved_at));
        let last = entries.first().map(|e| e.harness.clone());
        let mut recent = Vec::new();
        for entry in entries {
            if let Some(path) = entry.harness["cwd"].as_str().filter(|p| !p.is_empty())
                && !recent.iter().any(|p| p == path)
            {
                recent.push(path.to_owned());
                if recent.len() == 6 {
                    break;
                }
            }
        }
        let closable = self.session().is_some();
        // The project the form was opened for, the open session, or the last one
        // here. Folder and harness go together.
        let template = self
            .start_at
            .as_ref()
            .filter(|(at, _)| *at == host)
            .map(|(_, harness)| harness.clone())
            .or_else(|| {
                self.current()
                    .filter(|e| e.host == host)
                    .map(|e| e.harness.clone())
            })
            .or(last)
            .unwrap_or_else(|| json!({"cwd":""}));
        let machines = hosts
            .iter()
            .map(|h| (h.clone(), self.machine_label(h)))
            .collect();
        let last_profile = self.catalog.settings.last_profiles.get(&host).cloned();
        let used = self
            .catalog
            .sessions
            .iter()
            .filter(|e| e.host == host && !e.workspace_draft)
            .map(|e| workspace::harness_id(&e.harness))
            .collect();
        let focus = focus && matches!(self.panel, Panel::None | Panel::Workspace);
        self.workspace.update(cx, |p, cx| {
            p.used = used;
            p.last_profile = last_profile;
            p.epoch = self.network_epoch;
            p.machine = self.machine_name(&host);
            p.network = network;
            p.machines = machines;
            p.recent = recent;
            p.closable = closable;
            p.open(host, hosts, template, w, cx);
            if focus {
                p.focus(w, cx);
            }
        });
    }
    fn drawer_gesture(&mut self, event: &BackGestureEvent, w: &mut Window, cx: &mut Context<Self>) {
        match event.phase {
            BackGesturePhase::Started => {
                self.slide = None;
                self.drawer_drag = Some(0.);
            }
            BackGesturePhase::Progressed => {
                if !self.reduced_motion && self.drawer_drag.is_some() {
                    self.drawer_drag =
                        Some((event.progress * f32::from(w.viewport_size().width)).min(self.width));
                }
            }
            BackGesturePhase::Committed | BackGesturePhase::Cancelled => {
                let Some(from) = self.drawer_drag.take() else {
                    return;
                };
                self.slide = (!self.reduced_motion).then(|| (Instant::now(), from));
                if event.phase == BackGesturePhase::Committed {
                    self.sidebar = true;
                    w.blur(cx);
                }
            }
        }
        cx.notify();
    }
    // GPUI axis-locks touch pans. Leave vertical pans with the virtual list;
    // only track a leftward pan that started inside the open drawer.
    fn drawer_return(&mut self, event: &ScrollEvent, w: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar || event.source != ScrollSource::Touch {
            return;
        }
        let ScrollDelta::Pixels(delta) = event.delta else {
            return;
        };
        if event.touch_phase == TouchPhase::Started {
            if delta.x >= px(0.)
                || delta.x.abs() <= delta.y.abs()
                || event.position.x > px(self.width)
            {
                return;
            }
            self.drawer_drag = Some(self.side_width());
            self.slide = None;
        }
        let Some(start) = self.drawer_drag else {
            return;
        };
        let width = (start + f32::from(delta.x)).clamp(0., self.width);
        self.drawer_drag = Some(width);
        if matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.drawer_drag = None;
            self.slide = (!self.reduced_motion).then(|| (Instant::now(), width));
            if event.touch_phase == TouchPhase::Ended && width <= self.width * 0.65 {
                self.sidebar = false;
                w.blur(cx);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }
    fn side_width(&self) -> f32 {
        if let Some(width) = self.drawer_drag {
            return if self.reduced_motion && self.sidebar {
                self.width
            } else {
                width
            };
        }
        let target = if self.sidebar { self.width } else { 0. };
        if let Some((start, from)) = self.slide {
            target + (from - target) * (1. - (start.elapsed().as_secs_f32() / 0.19).min(1.)).powi(3)
        } else {
            target
        }
    }
    pub(super) fn toggle(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.reduced_motion {
            self.slide = Some((Instant::now(), self.side_width()));
        }
        self.drawer_drag = None;
        self.sidebar = !self.sidebar;
        if cfg!(mobile) {
            w.blur(cx);
        } else if !self.compact {
            self.catalog.settings.sidebar_hidden = !self.sidebar;
            self.dirty = true;
        } else if self.sidebar {
            self.drawer.remember(w, cx);
            w.focus(&self.drawer.handle, cx);
        } else if !self.drawer.restore(&self.root, w, cx) {
            self.focus(w, cx);
        }
        cx.notify();
    }
    /// The user chose something in a sidebar that covers the page.
    pub(super) fn close_drawer(&mut self) {
        if self.compact {
            self.sidebar = false;
            self.drawer.forget();
        }
    }
    /// Below this width the sidebar opens over the page instead of beside it. The
    /// saved choice is for wide windows, and applies again when there is room.
    pub(super) fn fit_sidebar(&mut self, available: f32) {
        if cfg!(mobile) {
            self.width = available.min(420.);
            return;
        }
        let compact = available < DRAWER;
        if compact != std::mem::replace(&mut self.compact, compact) {
            self.sidebar = !compact && !self.benchmarking && !self.catalog.settings.sidebar_hidden;
            self.slide = None;
            self.drawer.forget();
        }
        self.width = self
            .catalog
            .settings
            .sidebar_width
            .clamp(SIDEBAR.start, SIDEBAR.end)
            .min(if compact {
                available - 80.
            } else {
                available - DRAWER + 320.
            });
    }
    pub(super) fn resize_sidebar(&mut self, width: f32, cx: &mut Context<Self>) {
        self.catalog.settings.sidebar_width = width.clamp(SIDEBAR.start, SIDEBAR.end).round();
        self.dirty = true;
        cx.notify();
    }
    /// The keys of the text field come first, so the field would keep these.
    fn page_from_composer(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let ours = (self.panel == Panel::None || self.dock_child_active())
            && self
                .composer()
                .is_some_and(|editor| !editor.read(cx).pages(w, cx));
        if !ours {
            cx.propagate();
            return;
        }
        self.scroll_conversation(key, cx);
        cx.stop_propagation();
        cx.notify();
    }
    fn scroll_conversation(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(timeline) = self.shown_timeline() else {
            return;
        };
        timeline.update(cx, |t, cx| {
            t.list.pause_following_tail();
            match key {
                "end" => t.bottom(cx),
                "home" => t.top(cx),
                other => {
                    let height = t.list.viewport_bounds().size.height;
                    // A bottom-aligned replay anchors past the final item.
                    let at_end = t.list.logical_scroll_top().item_ix == t.list.item_count();
                    if other == "pageup" {
                        t.list.scroll_by(height * if at_end { -1.8 } else { -0.8 });
                    } else if !at_end {
                        t.list.scroll_by(height * 0.8);
                    }
                }
            }
            cx.notify();
        });
    }
    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if ui::activates(&e.keystroke, w) {
            return;
        }
        if self.panel == Panel::Search {
            self.palette_key(&e.keystroke, w, cx);
            return;
        }
        if self.panel == Panel::Configuration && self.configuration_key(&e.keystroke, w, cx) {
            cx.stop_propagation();
            return;
        }
        if self.dock_key(e, w, cx) {
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.panel == Panel::None && self.review_key(&e.keystroke, w, cx) {
            cx.notify();
            cx.stop_propagation();
            return;
        }
        // Command shortcuts are actions. See shortcuts.rs.
        let key = &e.keystroke;
        // A request that has the keyboard scrolls itself.
        if key.key.starts_with("page")
            && self.question.is_some()
            && self.questions.read(cx).focused(w, cx)
        {
            return;
        }
        match key.key.as_str() {
            "g" if key.modifiers.control && self.panel != Panel::Search => {
                self.run(Command::Roster, w, cx)
            }
            "home" | "end" | "pageup" | "pagedown"
                if (self.panel == Panel::None || self.dock_child_active())
                    && (key.modifiers.control || key.key.starts_with("page")) =>
            {
                self.scroll_conversation(key.key.as_str(), cx);
            }
            "escape" if self.compact && self.sidebar && !self.dialog_open() => self.toggle(w, cx),
            "escape"
                if (self.panel == Panel::Workspace
                    || self.panel == Panel::None && self.session().is_none())
                    && self.workspace.update(cx, |p, cx| p.escape(w, cx)) => {}
            "escape" if self.panel == Panel::File => self.leave_file(w, cx),
            "escape"
                if self.dock_child_active()
                    && self
                        .shown_timeline()
                        .is_some_and(|t| t.read(cx).finding(w, cx)) =>
            {
                return;
            }
            "escape" if self.panel != Panel::None => self.show(Panel::None, w, cx),
            "escape" if self.cancel_preview(w, cx) => {}
            "enter" if matches!(self.panel, Panel::Rename(_)) => {
                self.rename(cx);
                self.show(Panel::None, w, cx);
            }
            "up" | "down" | "enter" if self.panel == Panel::Archive => {
                let ids = self.archive_matches(cx);
                match key.key.as_str() {
                    "up" => self.selected = self.selected.saturating_sub(1),
                    "down" => self.selected = (self.selected + 1).min(ids.len().saturating_sub(1)),
                    _ => {
                        if let Some(k) = ids.get(self.selected) {
                            self.select(k, w, cx)
                        }
                    }
                }
            }
            _ => return,
        }
        if self.panel == Panel::Archive {
            self.palette_scroll
                .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        }
        cx.stop_propagation();
        cx.notify();
    }
    pub(super) fn session_title(&self, entry: &Entry) -> String {
        self.sessions
            .get(&entry.key)
            .filter(|session| session.connected())
            .and_then(|session| sessions::root_title(entry, &session.state))
            .map(str::to_owned)
            .unwrap_or_else(|| title(entry))
    }

    /// The harness, workspace and machine of a session, and its ID to copy.
    fn session_info(&self, entry: &Entry, session: &Session) -> Div {
        let metadata = format!(
            "{} · {}",
            workspace::harness_name(&entry.harness),
            workspace(entry)
        );
        let mut machine = None;
        if !entry.host.is_empty() {
            let name = self
                .hosts
                .get(&entry.host)
                .and_then(|host| host["name"].as_str())
                .unwrap_or(&entry.host);
            machine = Some(name.to_owned());
        }
        row()
            .flex_1()
            .min_w_0()
            .gap(px(5.))
            .child(
                mono()
                    .min_w_0()
                    .text_color(rgb(DIM))
                    .truncate()
                    .child(metadata),
            )
            // Where commands run matters more than what runs them.
            .when_some(machine, |info, name| {
                info.child(
                    mono()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(MUTED))
                        .child(format!("on {name}")),
                )
            })
            .when_some(entry.session_id.as_ref(), |info, id| {
                let resume = session.wire["info"]["name"] == "kit"
                    && session.wire["capabilities"]["session"]["resume"].is_object();
                let (label, copy) = if resume {
                    let root = entry.harness["cwd"].as_str().unwrap_or_default();
                    (
                        "Copy the command that resumes this session in a terminal",
                        format!(
                            "kit tui --root {} --resume {}",
                            shell_word(root),
                            shell_word(id)
                        ),
                    )
                } else {
                    ("Copy this session’s ID", id.clone())
                };
                info.child(content::CopyButton::icon("session-id", label, copy.into()))
            })
    }

    fn header(&self, width: f32, narrow: bool, w: &Window, cx: &mut Context<Self>) -> Div {
        let (Some(entry), Some(session)) = (self.current(), self.session()) else {
            return div();
        };
        let agent = self.shown_agent();
        let (status, color, mark) = match &agent {
            Some(dock::Shown {
                asks: Some(ask), ..
            }) => (ask.to_string(), AMBER, AMBER),
            Some(agent) if agent.failed => (agent.status.into(), RED, RED),
            Some(agent) if agent.working => (agent.status.into(), MUTED, TX),
            Some(agent) => (agent.status.into(), MUTED, DIM),
            None => {
                let activity = self.activity(entry);
                let (mut status, color) = self.state_label(entry);
                let rest = self.background(&entry.key);
                if activity == Activity::Failed && rest.total() > 0 {
                    status = format!("{status} · {}", rest.state());
                }
                match activity {
                    Activity::Ready => (status, color, GREEN),
                    Activity::Offline | Activity::Idle => (status, color, DIM),
                    // The conversation shows the progress. This only names the state.
                    _ if activity.busy() => (status, MUTED, TX),
                    _ => (status, color, color),
                }
            }
        };
        let dot = div().size(px(6.)).flex_none().bg(rgb(mark));
        // A sentence of its own, unlike the details around it.
        let indicator = div()
            .font_family(SANS)
            .text_size(scaled(12.5))
            .id("session-state")
            .role(Role::Status)
            .aria_label(status.clone())
            .flex()
            .items_center()
            .min_w_0()
            .max_w_full()
            .when(!narrow, |el| el.flex_none())
            .gap(px(8.))
            .text_color(rgb(color))
            .child(dot)
            .child(div().min_w_0().truncate().child(if narrow {
                format!("{status} · {}", workspace(entry))
            } else {
                status
            }));
        let name = agent
            .as_ref()
            .map_or_else(|| self.session_title(entry), |agent| agent.name.clone());
        let timeline = match (&agent, &session.views) {
            (Some(agent), _) => Some(agent.timeline.clone()),
            (None, Some(views)) => Some(views.timeline.clone()),
            (None, None) => None,
        };
        let heading = div()
            .min_w_0()
            .max_w_full()
            .truncate()
            .font_weight(FontWeight::MEDIUM)
            .text_size(scaled(14.))
            .child(name.clone());
        let heading = match timeline {
            Some(timeline) => ui::control(
                "timeline-title",
                Role::Button,
                format!("{name}. Go to the start of the conversation"),
            )
            .min_w_0()
            .max_w_full()
            .when(!narrow, |el| el.flex_none())
            .child(heading)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| timeline.update(cx, |t, cx| t.top(cx)))
            .into_any_element(),
            None => heading.into_any_element(),
        };
        let labels = div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, w, _| {
                if cfg!(desktop) {
                    w.start_window_move()
                }
            });
        let mut header = row()
            .h(px(if cfg!(mobile) { 54. } else { 52. }))
            .flex_none()
            .pl(px(if cfg!(mobile) {
                8.
            } else if width < 80. {
                84. - width
            } else {
                32.
            }))
            .pr(px(if narrow { 8. } else { 14. }))
            .gap(px(if narrow { 8. } else { 14. }))
            .border_b_1()
            .border_color(rgb(LINE))
            .when(!self.sidebar || self.compact, |el| {
                el.child(
                    control("panel-left-open").on_click(cx.listener(|a, _, w, cx| a.toggle(w, cx))),
                )
            });
        if narrow {
            header = header.child(
                labels
                    .flex_col()
                    .justify_center()
                    .child(heading)
                    .child(indicator),
            );
        } else {
            header = header
                .child(
                    labels
                        .items_center()
                        .gap(px(12.))
                        .child(heading)
                        .child(self.session_info(entry, session)),
                )
                .child(indicator);
        }
        // The rest acts on the session, which is one step back.
        if agent.is_some() {
            return header;
        }
        let changes = !entry.workspace_draft;
        if changes && w.viewport_size().width >= px(560.) {
            header = header.child(
                button("changes", "Changes")
                    .shortcut(shortcuts::keys(&Command::Changes))
                    .aria_expanded(self.reviewing())
                    .text_color(rgb(MUTED))
                    .when(self.reviewing(), |b| b.bg(rgb(HOVER)).text_color(rgb(TX)))
                    .on_click(cx.listener(|a, _, w, cx| a.toggle_environment(w, cx))),
            );
        }
        if narrow {
            // There is room for one. Search is also in the sidebar.
            header = header.child(if changes && w.viewport_size().width < px(560.) {
                control("changes")
                    .shortcut(shortcuts::keys(&Command::Changes))
                    .aria_expanded(self.reviewing())
                    .on_click(cx.listener(|a, _, w, cx| a.toggle_environment(w, cx)))
            } else {
                control("search").on_click(cx.listener(|a, _, w, cx| a.show(Panel::Search, w, cx)))
            });
        }
        // The inspector preference is in Settings. This opens and closes it.
        let inspector = session
            .views
            .as_ref()
            .filter(|_| self.docks_inspector(w))
            .map(|views| {
                let timeline = views.timeline.read(cx);
                let (open, any) = (timeline.inspecting(), timeline.inspectable());
                let timeline = views.timeline.clone();
                control("panel-right")
                    .label(if open {
                        "Close inspector"
                    } else {
                        "Open inspector"
                    })
                    .aria_expanded(open)
                    .size(px(26.))
                    .when(open, |b| b.bg(rgb(HOVER)))
                    .blocked((!open && !any).then_some("There is no tool call to inspect yet"))
                    .on_click(move |_, _, cx| {
                        timeline.update(cx, |t, cx| t.toggle_inspector(cx));
                    })
            });
        let header = header.children(inspector);
        if narrow {
            return header.child(
                control("more")
                    .aria_expanded(self.panel == Panel::Actions)
                    .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Actions, w, cx))),
            );
        }
        let archive = palette::SessionAction::Archive;
        let available = self.session_actions(entry);
        header
            .when(available.iter().any(|(a, ..)| *a == archive), |el| {
                el.child(
                    button("archive-session", "Archive")
                        .label(format!("Archive {}", self.session_title(entry)))
                        .text_color(rgb(MUTED))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            a.execute(Command::Session(archive, None), w, cx)
                        })),
                )
            })
            .when(session.connected() && !session.closing, |el| {
                let key = entry.key.clone();
                el.child(
                    button("end-agent", "End agent")
                        .label(format!(
                            "End agent process for {}",
                            self.session_title(entry)
                        ))
                        .text_color(rgb(MUTED))
                        .on_click(cx.listener(move |a, _, w, cx| a.close_session(&key, w, cx))),
                )
            })
            .child(
                control("more")
                    .size(px(26.))
                    .aria_expanded(self.panel == Panel::Actions)
                    .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Actions, w, cx))),
            )
    }
    /// Whether tool details open beside the conversation instead of inside it.
    fn docks_inspector(&self, w: &Window) -> bool {
        // A review has that place while it is open.
        cfg!(desktop)
            && !self.reviewing()
            && w.viewport_size().width >= px(1024.)
            && !self.catalog.settings.inline
            && self.session().is_some_and(Session::connected)
    }
    pub(super) fn has_inspector(&self, w: &Window, cx: &App) -> bool {
        self.docks_inspector(w)
            && self
                .session()
                .and_then(|s| s.views.as_ref())
                .is_some_and(|v| v.timeline.read(cx).inspecting())
    }
    /// The part of the page that scrolls. It takes the keyboard as a whole, so
    /// that Tab from there goes to what is in it.
    pub(super) fn conversation(&self, timeline: Entity<Timeline>) -> Div {
        col()
            .track_focus(&self.regions.conversation)
            .focus_visible(ui::focus_ring)
            .flex_1()
            .min_h_0()
            .w_full()
            .child(timeline)
    }

    /// The parts of the window that the keyboard can go to, as they read.
    fn regions(&self, w: &Window) -> Vec<Region> {
        let mut regions = Vec::new();
        if self.sidebar && !self.compact {
            regions.push(Region::Sidebar);
        }
        // A review can take the place of the conversation and all that goes with it.
        if self.review_page(w) {
            regions.push(Region::Changes);
            return regions;
        }
        let agent = self.dock_child_active();
        if agent || self.panel == Panel::None && self.session().is_some() {
            regions.push(Region::Conversation);
            if self.question.is_some() {
                regions.push(Region::Request);
            }
        }
        regions.push(Region::Composer);
        if self.docks_review(w) {
            regions.push(Region::Changes);
        }
        regions
    }

    /// Take the keyboard to the next part of the window, or the one before it.
    pub(super) fn step_region(&mut self, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        // Over the page, the sidebar is the only part there is.
        if self.compact && self.sidebar {
            return self.focus_rows(w, cx);
        }
        let regions = self.regions(w);
        let here = if self.regions.sidebar.contains_focused(w, cx) {
            Region::Sidebar
        } else if self.regions.conversation.contains_focused(w, cx) {
            Region::Conversation
        } else if self.questions.read(cx).focused(w, cx) {
            Region::Request
        } else if self.review_focused(w, cx) || self.review_page(w) {
            Region::Changes
        } else {
            Region::Composer
        };
        let at = regions.iter().position(|r| *r == here);
        let at = at.unwrap_or(regions.len() - 1) as isize;
        let by = if forward { 1 } else { -1 };
        match regions[(at + by).rem_euclid(regions.len() as isize) as usize] {
            Region::Sidebar => self.focus_rows(w, cx),
            Region::Conversation => w.focus(&self.regions.conversation, cx),
            Region::Request => self.questions.update(cx, |q, cx| q.take_focus(w, cx)),
            Region::Changes => self.focus_review(w, cx),
            Region::Composer => {
                if !self.focus_agent(w, cx) {
                    self.focus(w, cx)
                }
            }
        }
        cx.notify();
    }

    fn main_view(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut body = col().min_h_0().flex_1().w_full();
        if self.panel == Panel::None && cfg!(desktop) {
            let waiting = self.session().is_none()
                && self.tick < 12
                && self.mesh["hosting"].is_null()
                && (self.mesh.is_null() || self.mesh["joined"] == true);
            let connecting = self
                .session()
                .is_some_and(|s| s.connecting && s.state.turns.is_empty());
            let restoring = if waiting {
                self.restore_key
                    .as_deref()
                    .and_then(|key| self.catalog.get(key))
            } else if connecting {
                self.current()
            } else {
                None
            };
            if let Some(entry) = restoring
                .filter(|e| !e.workspace_draft && !e.archived && !e.display_title().is_empty())
            {
                return body
                    .items_center()
                    .justify_center()
                    .child(self.restoring_view(entry, cx));
            }
        }
        if self.dock_child_active() {
            return self.agent_page(w, cx);
        }
        if self.review_page(w) {
            return body.child(self.environment_view(false, w, cx));
        }
        let dock = self.dock_view(w, cx);
        let branches = self.branch_bar(cx);
        let preferences = self.preferences_bar(cx);
        if self.panel != Panel::Workspace
            && let Some(s) = self.session()
            && let Some(v) = &s.views
        {
            // Resizing across the inspector breakpoint need not produce a session event.
            v.timeline.update(cx, |timeline, cx| {
                timeline.preferences(
                    !self.docks_inspector(w),
                    self.catalog.settings.collapse_activity,
                    self.reduced_motion,
                    cx,
                );
            });
            body = body.children(self.parent_bar(cx));
            if let Some(key) = self.current().filter(|e| e.archived).map(|e| e.key.clone()) {
                body = body.child(
                    row()
                        .flex_none()
                        .w_full()
                        .pl(px(if cfg!(mobile) { 16. } else { 32. }))
                        .pr(px(8.))
                        .border_b_1()
                        .border_color(rgb(LINE))
                        .bg(rgb(PANEL))
                        .text_color(rgb(MUTED))
                        .child(
                            div()
                                .flex_1()
                                .child("Archived. Sending a message restores it to the sidebar."),
                        )
                        .child(button("restore-session", "Restore").on_click(cx.listener(
                            move |a, _, w, cx| {
                                a.set_archived(&key, false);
                                a.sync(w, cx);
                            },
                        ))),
                );
            }
            // Takes the room that is left, however long the conversation is.
            body = body.child(self.conversation(v.timeline.clone()));
            body = body.children(self.connection_bar(cx));
            if self.question.is_some() {
                body = body.child(self.questions.clone());
            }
            // A short window has no room for a request, this list and the composer.
            // The request comes first.
            let held = if self.question.is_some() && w.viewport_size().height < px(820.) {
                None
            } else {
                self.held_view(w, cx)
            };
            return body
                .children(held)
                .children(dock)
                .children(branches)
                .children(preferences)
                .child(v.editor.clone());
        }
        if cfg!(mobile) && self.online().is_empty() {
            let joined = self.mesh["joined"] == true;
            let instruction = if joined {
                "Wake a paired computer and check that Kernel and Tailscale are running on it. It reconnects by itself."
            } else {
                "Coding agents run on your computer. Pair it with this phone to start, follow and answer them from here."
            };
            return body
                .items_center()
                .justify_center()
                .px(px(28.))
                .gap(px(16.))
                .child(div().text_size(scaled(22.)).child(if joined {
                    "No machines online"
                } else {
                    "Connect a computer"
                }))
                .child(
                    div()
                        .max_w(px(320.))
                        .text_center()
                        .text_color(rgb(MUTED))
                        .line_height(scaled(22.))
                        .child(instruction),
                )
                .child(
                    button("open-machines", "Open Machines")
                        .bg(rgb(EDGE))
                        .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Machines, w, cx))),
                );
        }
        if self.panel != Panel::Workspace
            && self
                .workspace
                .read(cx)
                .needs_open(&self.host, &self.mesh, self.network_epoch)
        {
            self.prepare_workspace(true, w, cx);
        }
        body.child(self.workspace.clone())
    }
}
impl Render for Kernel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Linux reports a change of the system preference at any time.
        self.reduced_motion = cx.reduce_motion();
        self.notices.redraw();
        let insets = w.insets().effective();
        let size = w.viewport_size();
        let available = f32::from(size.width - insets.left - insets.right);
        // The unpaired phone uses MachineList directly, before the session shell.
        if cfg!(mobile) && !self.benchmarking && self.host.is_empty() && self.panel == Panel::None {
            return div()
                .relative()
                .size_full()
                .flex()
                .justify_center()
                .items_center()
                .bg(rgb(BG))
                .font_family(SANS)
                .pt(insets.top.max(px(24.)))
                .pb(insets.bottom.max(px(24.)))
                .pl(insets.left + px(22.))
                .pr(insets.right + px(22.))
                .child(
                    col()
                        .w_full()
                        .max_w(px(448.))
                        .max_h_full()
                        .child(self.machines.clone()),
                )
                .children(
                    self.notices_view(0., 0., cx)
                        .map(|stack| stack.top(insets.top + px(12.))),
                );
        }
        self.fit_sidebar(available);
        let review = self.docks_review(w);
        if review {
            // Room for the changes and the conversation.
            self.width = self.width.min((available - 860.).max(SIDEBAR.start));
        }
        if let Some((start, _)) = self.slide {
            if start.elapsed() < Duration::from_millis(190) {
                w.request_animation_frame()
            } else {
                self.slide = None;
            }
        }
        let inspector = self.panel != Panel::Workspace && self.has_inspector(w, cx);
        let width = if inspector && !review {
            self.side_width().min(available - 720.)
        } else {
            self.side_width()
        };
        // What the sidebar takes from the page.
        let side = if self.compact { 0. } else { width };
        let t = if self.reduced_motion || self.benchmarking {
            1.
        } else {
            progress(self.transition, 0.18, w)
        };
        let launching = self.panel == Panel::Workspace || self.session().is_none();
        let inspector_width = if review {
            ((available - side) * 0.55).clamp(440., 900.)
        } else if !inspector {
            0.
        } else if self.sidebar {
            (available * 0.32).clamp(340., 520.)
        } else {
            (available * 0.38).clamp(340., 600.)
        };
        // The form has no header, so the strip or a full-width form clears the
        // window controls and the sidebar button itself.
        let top = if !launching || cfg!(mobile) {
            0.
        } else if side == 0. {
            48.
        } else {
            10.
        };
        let alerts = self.alerts(w, cx);
        let clear = alerts.is_none() && launching && cfg!(desktop) && self.compact;
        let alerts = alerts.map(|strip| div().flex_none().w_full().pt(px(top)).child(strip));
        // Tab starts on the page, where the work is, and reaches the sidebar last.
        let body = col()
            .tab_group()
            .tab_index(0)
            .tab_stop(false)
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .when(launching && cfg!(mobile), |el| {
                el.child(
                    row()
                        .h(px(48.))
                        .flex_none()
                        .justify_between()
                        .child(
                            control("panel-left-open")
                                .on_click(cx.listener(|a, _, w, cx| a.toggle(w, cx))),
                        )
                        .child("kernel")
                        .child(
                            control("search")
                                .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Search, w, cx))),
                        ),
                )
            })
            .when(!launching && (!self.benchmarking || cfg!(mobile)), |el| {
                let page = available - side - inspector_width;
                el.child(self.header(side, cfg!(mobile) || page < 760., w, cx))
            })
            .when(!launching, |el| el.children(self.approval_strip(cx)))
            .when(self.benchmarking && cfg!(desktop), |el| el.pt(px(52.)))
            .children(alerts)
            .when(clear, |el| el.pt(px(40.)))
            .child(
                self.main_view(w, cx)
                    .relative()
                    .top(px(7. * (1. - t)))
                    .opacity(t),
            );
        let mut layout = div().relative().flex().size_full().overflow_hidden();
        if side > 0. {
            layout = layout.child(self.sidebar(width, cx));
        }
        layout = layout.child(body);
        if review {
            layout = layout.child(
                col()
                    .tab_group()
                    .tab_index(0)
                    .tab_stop(false)
                    .flex_none()
                    .w(px(inspector_width))
                    .h_full()
                    .border_l_1()
                    .border_color(rgb(LINE))
                    .child(self.environment_view(true, w, cx)),
            );
        }
        if inspector && let Some(views) = self.session().and_then(|s| s.views.as_ref()) {
            layout = layout.child(
                div()
                    .flex_none()
                    .w(px(inspector_width))
                    .h_full()
                    .child(views.inspector.clone()),
            );
        }
        if self.compact && (width > 0. || self.sidebar) {
            let layer = div()
                .absolute()
                .inset_0()
                .flex()
                .when(self.sidebar || self.drawer_drag.is_none(), |el| {
                    el.occlude()
                })
                .when(
                    self.sidebar && matches!(self.panel, Panel::None | Panel::Workspace),
                    |el| el.on_scroll(cx.listener(Self::drawer_return)),
                )
                .bg(rgba(
                    (107. * (width / self.width.max(1.)).clamp(0., 1.)) as u32,
                ))
                .child(self.sidebar(width, cx))
                .child(
                    div()
                        .id("drawer-scrim")
                        .h_full()
                        .flex_1()
                        .on_click(cx.listener(|a, _, w, cx| a.toggle(w, cx))),
                );
            layout = if cfg!(desktop) && self.sidebar && !self.dialog_open() {
                layout.child(self.drawer.layer("Sidebar", layer))
            } else {
                layout.child(layer)
            };
        }
        if launching && cfg!(desktop) && !self.sidebar {
            layout = layout.child(
                control("panel-left-open")
                    .absolute()
                    .left(px(86.))
                    .top(px(10.))
                    .on_click(cx.listener(|a, _, w, cx| a.toggle(w, cx))),
            );
        }
        if self.dialog_open() {
            // Notices and pairing requests stay reachable from the dialog. They sit
            // beside it, or above it where there is no room.
            let dialog = match self.panel {
                Panel::Machines => 448.,
                Panel::Preferences | Panel::Configuration => 480.,
                Panel::Confirm(_) | Panel::Delete(_) | Panel::HideWorkspace { .. } => CONFIRM,
                Panel::Model(..) => CONFIRM,
                Panel::Search => 560.,
                Panel::File => available,
                _ => 590.,
            };
            let height = f32::from(size.height - insets.top - insets.bottom);
            let edge = (available + dialog) / 2.;
            let beside = available - edge >= 340.;
            let notices = self.notices_view(if beside { edge } else { 0. }, 0., cx);
            let above = notices.is_some() && !beside;
            if !above {
                self.notice_inset.set(0.);
            }
            let inset = self.notice_inset.get();
            let overlay = self
                .overlay(available, height - inset, w, cx)
                .when(above, |el| el.pt(px(inset)));
            let notices = notices.map(|stack| {
                if !above {
                    return stack.into_any_element();
                }
                let app = cx.weak_entity();
                let limit = height * 0.5;
                // The stack grows and shrinks, so the dialog follows its real height.
                stack
                    .on_children_prepainted(move |cards, _, cx| {
                        let (Some(first), Some(last)) = (cards.first(), cards.last()) else {
                            return;
                        };
                        let used = f32::from(last.bottom() - first.top()) + 20.;
                        let used = used.min(limit).round();
                        let app = app.clone();
                        cx.defer(move |cx| {
                            let _ = app.update(cx, |app, cx| {
                                if app.notice_inset.replace(used) != used {
                                    cx.notify();
                                }
                            });
                        });
                    })
                    .id("notices")
                    .max_h(px(limit - 10.))
                    .overflow_y_scroll()
                    .into_any_element()
            });
            let layer = div().absolute().inset_0().child(overlay).children(notices);
            layout = layout.child(self.dialog.layer(self.dialog_title(), layer));
        }
        div()
            .size_full()
            .pt(insets.top)
            .pb(insets.bottom)
            .pl(insets.left)
            .pr(insets.right)
            .bg(rgb(BG))
            .font_family(SANS)
            .text_color(rgb(TX))
            .text_size(scaled(if cfg!(mobile) { 15. } else { 13. }))
            .when(
                cfg!(mobile)
                    && !self.sidebar
                    && matches!(self.panel, Panel::None | Panel::Workspace),
                |el| el.on_back_gesture(cx.listener(Self::drawer_gesture)),
            )
            .track_focus(&self.root)
            .capture_key_down(cx.listener(Self::key))
            .on_key_down(cx.listener(Self::leave_child))
            .capture_action(
                cx.listener(|a, _: &MovePageUp, w, cx| a.page_from_composer("pageup", w, cx)),
            )
            .capture_action(
                cx.listener(|a, _: &MovePageDown, w, cx| a.page_from_composer("pagedown", w, cx)),
            )
            .on_modifiers_changed(
                cx.listener(|a, e: &ModifiersChangedEvent, w, cx| a.modifiers(e.modifiers, w, cx)),
            )
            .on_mouse_move(cx.listener(|a, e: &MouseMoveEvent, _, cx| {
                if a.resizing {
                    a.resize_sidebar(f32::from(e.position.x), cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|a, _, _, _| a.resizing = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|a, _, _, _| a.resizing = false),
            )
            .child(layout)
    }
}
impl Kernel {
    fn overlay(&mut self, width: f32, height: f32, w: &mut Window, cx: &mut Context<Self>) -> Div {
        if self.panel == Panel::Configuration {
            return self.configuration_overlay(width, height, w, cx);
        }
        if self.panel == Panel::Search {
            return self.search_overlay(width, height, cx);
        }
        if self.panel == Panel::File {
            return self.file_overlay(width, height, w, cx);
        }
        let progress = if self.reduced_motion {
            1.
        } else {
            progress(self.modal_start, 0.15, w)
        };
        let mut pane = col()
            .id("kernel-dialog")
            .relative()
            .top(px((1. - progress) * 10.))
            .opacity(progress)
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(EDGE))
            .overflow_hidden()
            .occlude()
            .w(px(width.min(590.)))
            .max_h(px(height))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let heading = self.dialog_title();
        if !matches!(self.panel, Panel::Machines | Panel::Workspace) {
            pane = pane.child(
                row()
                    .flex_none()
                    .justify_between()
                    .h(px(50.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(div().flex_1().truncate().child(heading))
                    .child(dialog_close(cx)),
            );
        }
        if matches!(self.panel, Panel::Rename(_) | Panel::Archive) {
            pane = pane.child(div().p(px(12.)).child(Input::new(&self.search)));
        }
        let limit = if cfg!(mobile) {
            height
        } else {
            (height - 60.).min(660.)
        };
        let mut content = col()
            .id("dialog-content")
            .overflow_y_scroll()
            .min_h_0()
            .max_h(px((limit - 60.).max(80.)))
            .p(px(10.))
            .gap(px(4.));
        match &self.panel {
            Panel::Dock => pane = pane.h(px(limit)).child(self.dock_panel(cx)),
            Panel::Preferences => {
                pane = pane
                    .w(px(width.min(480.)))
                    .max_h(px(height * 0.8))
                    .child(self.preferences_panel(w, cx))
            }
            Panel::Machines => {
                pane = pane
                    .w(px(if width <= 600. { width } else { 448. }))
                    .max_h(px((height - 32.).max(80.)))
                    .child(self.machines.clone())
            }
            Panel::File | Panel::Workspace | Panel::Configuration => {
                unreachable!("separate panel layout")
            }
            Panel::Search => unreachable!("palette has its own layout"),
            Panel::Archive => {
                let ids = self.archive_matches(cx);
                let narrow =
                    cfg!(mobile) || width < f32::from(scaled(560.).to_pixels(w.rem_size()));
                let most = if narrow { limit } else { 360. };
                if ids.is_empty() {
                    pane = pane.child(
                        div()
                            .p(px(20.))
                            .text_color(rgb(MUTED))
                            .child("No matching sessions"),
                    );
                } else {
                    pane = pane.child(
                        uniform_list(
                            "palette-results",
                            ids.len(),
                            cx.processor(move |a, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .map(|i| {
                                        a.session_row(
                                            &ids[i],
                                            i,
                                            sidebar::Place::Found { narrow },
                                            sidebar::Reveal::Nothing,
                                            None,
                                            cx,
                                        )
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.palette_scroll)
                        .w_full()
                        .h(px((limit - 120.).min(most).max(48.))),
                    );
                }
            }
            Panel::Rename(_) => {
                pane = pane.child(dialog_actions().child(cancel(cx)).child(
                    ui::button("save", "Save name", ui::Kind::Primary).on_click(cx.listener(
                        |a, _, w, cx| {
                            a.rename(cx);
                            a.show(Panel::None, w, cx)
                        },
                    )),
                ))
            }
            Panel::HideWorkspace { id, name } => {
                let id = id.clone();
                pane = pane
                    .w(px(width.min(CONFIRM)))
                    .child(dialog_text().child(format!(
                        "“{name}” leaves the sidebar. Its files and sessions stay, and sessions that need you still appear at the top. Show it again from Hidden workspaces."
                    )))
                    .child(
                        dialog_actions().child(cancel(cx)).child(
                            ui::button("confirm-hide-workspace", "Hide workspace", ui::Kind::Primary)
                                .on_click(cx.listener(move |app, _, w, cx| {
                                    app.catalog.settings.hidden_workspaces.insert(id.clone());
                                    app.show_hidden_workspaces = false;
                                    app.dirty = true;
                                    app.show(Panel::None, w, cx);
                                })),
                        ),
                    );
            }
            Panel::Delete(key) => {
                let key = key.clone();
                if let Some(e) = self.catalog.get(&key) {
                    let title = title(e);
                    let harness = workspace::harness_name(&e.harness);
                    let note = if e.features.as_ref().is_some_and(|f| f["delete"] == true) {
                        format!(
                            "{harness} deletes “{title}” and its conversation. You can’t undo this."
                        )
                    } else {
                        format!(
                            "Kernel forgets “{title}”. {harness} can’t delete sessions, so it keeps its own copy of the conversation."
                        )
                    };
                    pane = pane.child(dialog_text().child(note).when_some(
                        self.unsent.held(&key),
                        |el, held| {
                            el.child(format!(
                                "{} will be deleted too.",
                                lifecycle::unsent_label(held.len())
                            ))
                        },
                    ));
                }
                pane = pane.w(px(width.min(CONFIRM))).child(
                    dialog_actions()
                        .child(
                            ui::button("cancel", "Cancel", ui::Kind::Secondary)
                                .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Archive, w, cx))),
                        )
                        .child(
                            ui::button("delete", "Delete session", ui::Kind::Danger).on_click(
                                cx.listener(move |a, _, w, cx| {
                                    // Archived sessions can be open for reading.
                                    if a.active() == Some(&key) {
                                        a.catalog.active = None;
                                    }
                                    a.show(Panel::None, w, cx);
                                    a.delete(&key);
                                }),
                            ),
                        ),
                )
            }
            Panel::Confirm(action) => {
                pane = pane
                    .w(px(width.min(CONFIRM)))
                    .child(self.confirm_body(action, cx))
            }
            Panel::Settings => pane = pane.child(content.child(self.settings_controls(cx))),
            Panel::Shortcuts => pane = pane.child(content.child(shortcuts::list())),
            Panel::Report(_, text) => {
                pane = pane.child(
                    content.child(SelectableText::new("report", text.clone()).in_paint_order()),
                )
            }
            Panel::Model(_, _, warning) => {
                let mut buttons = dialog_actions().child(cancel(cx));
                for (action, label, kind) in [
                    ("continue", "Switch anyway", ui::Kind::Secondary),
                    ("compact", "Compact and switch", ui::Kind::Primary),
                ] {
                    buttons = buttons.child(ui::button(action, label, kind).on_click(cx.listener(
                        move |a, _, w, cx| {
                            if let Panel::Model(id, value, warning) = &a.panel
                                && let Some(key) = a.active()
                            {
                                a.configure(
                                    key,
                                    id,
                                    value,
                                    Some(json!({"token":warning["token"],"action":action})),
                                );
                            }
                            a.show(Panel::None, w, cx);
                        },
                    )));
                }
                pane = pane
                    .w(px(width.min(CONFIRM)))
                    .child(
                        dialog_text()
                            .child(format!(
                                "The conversation uses {} tokens. The new model has a {} token window.",
                                warning["guarded_tokens"].as_str().unwrap_or("unknown"),
                                warning["target_window"]
                            ))
                            .child("Compacting replaces older messages with a summary so that the rest fits."),
                    )
                    .child(buttons);
            }
            Panel::Actions => {
                if let (Some(entry), Some(session)) = (self.current(), self.session()) {
                    content = content.child(
                        div()
                            .pl(px(12.))
                            .pb(px(6.))
                            .child(self.session_info(entry, session)),
                    );
                }
                // The same commands as search shows for this session.
                let groups = self.session_commands();
                if groups.is_empty() {
                    content = content.child(
                        div()
                            .p(px(12.))
                            .text_color(rgb(MUTED))
                            .child("Open a session to see what you can do with it."),
                    );
                }
                let mut i = 0usize;
                for (command, label) in groups.into_iter().flat_map(|(caption, commands)| {
                    let caption = (None, caption.to_owned());
                    let commands = commands.into_iter().map(|(c, label)| (Some(c), label));
                    std::iter::once(caption).chain(commands)
                }) {
                    let Some(command) = command else {
                        content = content.child(
                            sidebar::heading(&label.to_uppercase())
                                .flex_none()
                                .px(px(12.))
                                .pt(px(if i == 0 { 6. } else { 14. }))
                                .pb(px(6.))
                                .text_color(rgb(DIM)),
                        );
                        continue;
                    };
                    i += 1;
                    let keys = shortcuts::keys(&command);
                    content = content.child(
                        ui::control(("session-action", i), Role::Button, label.clone())
                            .flex_none()
                            .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 34. }))
                            .px(px(12.))
                            .gap(px(12.))
                            .hover(|s| s.bg(rgb(HOVER)))
                            .child(div().flex_1().min_w_0().child(label))
                            .when(cfg!(desktop) && !keys.is_empty(), |el| {
                                el.shortcut(keys.clone())
                                    .child(mono().flex_none().text_color(rgb(DIM)).child(keys))
                            })
                            .on_click(
                                cx.listener(move |a, _, w, cx| a.execute(command.clone(), w, cx)),
                            ),
                    );
                }
                pane = pane.child(content);
            }
            Panel::None => {}
        }
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .when(
                self.panel == Panel::Machines && width <= 600. || self.panel == Panel::Preferences,
                |el| el.items_end(),
            )
            .justify_center()
            .bg(rgba(0x00000099))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|a, _, w, cx| a.show(Panel::None, w, cx)),
            )
            .child(pane)
    }
}

#[cfg(test)]
mod tests {
    #[::core::prelude::v1::test]
    fn resume_command_survives_spaces_and_quotes() {
        assert_eq!(super::shell_word("/a/b-1.0"), "/a/b-1.0");
        assert_eq!(super::shell_word("/a b/it's"), r"'/a b/it'\''s'");
        assert_eq!(super::shell_word(""), "''");
    }
}
