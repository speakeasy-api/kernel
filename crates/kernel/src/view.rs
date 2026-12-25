use super::*;
use gpui_kit::base::SelectableText;
use palette::Command;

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
pub(super) fn dialog_close(cx: &Context<Kernel>) -> Stateful<Div> {
    row()
        .id("dismiss-dialog")
        .flex_none()
        .justify_center()
        .size(px(if cfg!(mobile) { 44. } else { 30. }))
        .cursor_pointer()
        .hover(|el| el.bg(rgb(EDGE)))
        .child(icon("x", 16., MUTED))
        .on_click(cx.listener(|app, _, w, cx| {
            cx.stop_propagation();
            app.show(Panel::None, w, cx);
        }))
}
pub(super) fn button(id: &'static str, label: impl Into<SharedString>) -> Stateful<Div> {
    row()
        .id(id)
        .cursor_pointer()
        .flex_none()
        .h(px(if cfg!(mobile) { 44. } else { 38. }))
        .px(px(12.))
        .gap(px(9.))
        .hover(|s| s.bg(rgb(EDGE)))
        .child(label.into())
}
fn progress(since: Instant, duration: f32, w: &mut Window) -> f32 {
    let t = (since.elapsed().as_secs_f32() / duration).min(1.);
    if t < 1. {
        w.request_animation_frame();
    }
    1. - (1. - t).powi(3)
}
impl Kernel {
    pub(super) fn show(&mut self, panel: Panel, w: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::File && panel != Panel::File {
            self.close_file(cx);
        }
        if self.panel == Panel::Environment && panel != Panel::Environment {
            self.cancel_environment();
        }
        if self.panel == Panel::Machines && panel != Panel::Machines {
            self.machines.update(cx, |m, cx| m.dismiss(cx));
        }
        if self.panel == Panel::Workspace && panel != Panel::Workspace {
            self.workspace.update(cx, |p, cx| p.cancel(cx));
        }
        if self.panel == Panel::Dock && panel != Panel::Dock {
            self.dock_closed(cx);
        }
        self.drawer_drag = None;
        if self.panel == Panel::Configuration {
            self.preferences.sheet = Default::default();
        }
        self.panel = panel;
        self.selected = 0;
        self.palette_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.modal_start = Instant::now();
        match self.panel {
            Panel::None => {
                if cfg!(desktop) {
                    self.focus(w, cx)
                } else {
                    w.blur(cx)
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
                            _ => "Search sessions and commands",
                        },
                        w,
                        cx,
                    );
                    s.set_value(value, w, cx);
                    s.focus(w, cx);
                });
            }
            Panel::Machines => {
                w.blur(cx);
                self.refresh_mesh();
            }
            Panel::Workspace => {
                self.cancel_preparation(cx);
                if self.online().is_empty() {
                    self.show(Panel::Machines, w, cx);
                    return;
                }
                if cfg!(mobile) {
                    self.sidebar = false;
                }
                self.prepare_workspace(w, cx);
            }
            _ => w.blur(cx),
        }
        cx.notify();
    }
    fn prepare_workspace(&mut self, w: &mut Window, cx: &mut Context<Self>) {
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
        let cwd = self
            .current()
            .filter(|e| e.host == host)
            .and_then(|e| e.harness["cwd"].as_str())
            .or_else(|| recent.first().map(String::as_str))
            .map(str::to_owned)
            .unwrap_or_default();
        let closable = self.session().is_some();
        let template = self
            .current()
            .filter(|e| e.host == host)
            .map(|e| e.harness.clone())
            .unwrap_or_else(|| json!({"cwd":cwd}));
        self.workspace.update(cx, |p, cx| {
            p.epoch = self.network_epoch;
            p.network = network;
            p.recent = recent;
            p.closable = closable;
            p.open(host, hosts, template, w, cx);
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
        if cfg!(desktop) {
            self.catalog.settings.sidebar_hidden = !self.sidebar;
            self.dirty = true;
        }
        if cfg!(mobile) {
            w.blur(cx);
        }
        cx.notify();
    }
    pub(super) fn choose_result(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Archive {
            self.set_archived(key, false);
        }
        self.select(key, w, cx);
    }
    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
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
        let key = &e.keystroke;
        let command = key.modifiers.platform
            || (!cfg!(target_os = "macos") && !cfg!(mobile) && key.modifiers.control);
        match key.key.as_str() {
            "j" if command => self.execute(Command::Next, w, cx),
            "r" | "g" if key.modifiers.control => {
                if self.panel == Panel::Dock {
                    self.show(Panel::None, w, cx)
                } else {
                    self.execute(Command::Roster, w, cx)
                }
            }
            "t" if key.modifiers.control => self.execute(Command::Thoughts, w, cx),
            "y" if key.modifiers.control => self.execute(Command::Copy, w, cx),
            "home" | "end" | "pageup" | "pagedown"
                if self.panel == Panel::None
                    && (key.modifiers.control || key.key.starts_with("page")) =>
            {
                if let Some(v) = self.session().and_then(|s| s.views.as_ref()) {
                    v.timeline.update(cx, |t, cx| {
                        t.list.pause_following_tail();
                        match key.key.as_str() {
                            "end" => t.bottom(cx),
                            "home" => t.top(cx),
                            other => {
                                let height = t.list.viewport_bounds().size.height;
                                // A bottom-aligned replay anchors past the final item.
                                let at_end =
                                    t.list.logical_scroll_top().item_ix == t.list.item_count();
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
            }
            "q" | "w" if key.modifiers.platform => cx.quit(),
            "\\" if command => self.toggle(w, cx),
            "k" if command || key.modifiers.control => self.show(Panel::Search, w, cx),
            "n" if command => self.show(Panel::Workspace, w, cx),
            "escape" if self.panel != Panel::None => self.show(Panel::None, w, cx),
            "escape" if self.cancel_preview(w, cx) => {}
            "escape" if cfg!(mobile) && self.sidebar => self.toggle(w, cx),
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
                            self.choose_result(k, w, cx)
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

    fn header(&self, width: f32, narrow: bool, cx: &mut Context<Self>) -> Div {
        let (Some(entry), Some(session)) = (self.current(), self.session()) else {
            return div();
        };
        let status = if session.connecting {
            "Connecting"
        } else if !session.connected() {
            "Disconnected"
        } else if let Some(event) = session.state.pending.first() {
            if event["kind"] == "permission" {
                "Awaiting approval"
            } else {
                "Question waiting"
            }
        } else if session.state.compacting {
            "Compacting"
        } else if session.state.running {
            "Working"
        } else {
            "Ready"
        };
        let attention = !session.state.pending.is_empty();
        let dot = div().size(px(6.)).flex_none().bg(rgb(if attention {
            AMBER
        } else if session.state.running {
            TX
        } else if session.connected() {
            GREEN
        } else {
            DIM
        }));
        let indicator = mono()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_color(rgb(if attention { AMBER } else { MUTED }))
            .child(
                if !self.reduced_motion && session.state.running && !attention {
                    dot.with_animation(
                        "working-status",
                        Animation::new(Duration::from_millis(1200))
                            .repeat_synced()
                            .with_steps(2),
                        |dot, phase| dot.opacity(if phase < 0.5 { 1. } else { 0.25 }),
                    )
                    .into_any_element()
                } else {
                    dot.into_any_element()
                },
            )
            .child(if narrow {
                format!("{status} · {}", workspace(entry))
            } else {
                status.to_owned()
            });
        let heading = div()
            .id("timeline-title")
            .min_w_0()
            .max_w_full()
            .truncate()
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(14.))
            .when(!narrow, |el| el.flex_none())
            .child(self.session_title(entry))
            .when_some(session.views.as_ref(), |label, views| {
                let timeline = views.timeline.clone();
                label
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| timeline.update(cx, |t, cx| t.top(cx)))
            });
        let mut metadata = format!(
            "{} · {}",
            workspace::harness_name(&entry.harness),
            workspace(entry)
        );
        if !entry.host.is_empty() {
            let name = self
                .hosts
                .get(&entry.host)
                .and_then(|host| host["name"].as_str())
                .unwrap_or(&entry.host);
            metadata.push_str(&format!(" · {name}"));
        }
        let info = row()
            .flex_1()
            .min_w_0()
            .gap(px(5.))
            .child(mono().text_color(rgb(DIM)).truncate().child(metadata))
            .when_some(entry.session_id.as_ref(), |info, id| {
                let copy = if session.wire["info"]["name"] == "kit"
                    && session.wire["capabilities"]["session"]["resume"].is_object()
                {
                    format!(
                        "kit tui --root {} --resume {id}",
                        entry.harness["cwd"].as_str().unwrap_or_default()
                    )
                } else {
                    id.clone()
                };
                info.child(
                    mono()
                        .id("session-id")
                        .text_color(rgb(DIM))
                        .cursor_pointer()
                        .truncate()
                        .child(format!("· {}", id.chars().take(12).collect::<String>()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                )
            });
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
            .h(px(if narrow { 54. } else { 52. }))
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
            .when(!self.sidebar, |el| {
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
                        .child(info),
                )
                .child(indicator);
        }
        if !entry.workspace_draft
            && (!entry.host.is_empty() || entry.harness["environmentId"].is_string())
        {
            header = header.child(
                button("changes", "Changes")
                    .text_color(rgb(MUTED))
                    .on_click(cx.listener(|a, _, w, cx| a.open_environment(w, cx))),
            );
        }
        if narrow {
            return header.child(
                control("search").on_click(cx.listener(|a, _, w, cx| a.show(Panel::Search, w, cx))),
            );
        }
        header
            .child(
                control("panel-right")
                    .size(px(26.))
                    .when(!self.catalog.settings.inline, |b| b.bg(rgb(HOVER)))
                    .on_click(cx.listener(|a, _, w, cx| a.execute(Command::Diffs, w, cx))),
            )
            .child(
                mono()
                    .id("disconnect")
                    .flex_none()
                    .text_color(rgb(DIM))
                    .child("Disconnect")
                    .when(session.connected(), |b| {
                        b.cursor_pointer()
                            .hover(|s| s.text_color(rgb(TX)))
                            .on_click(
                                cx.listener(|a, _, w, cx| a.execute(Command::Disconnect, w, cx)),
                            )
                    })
                    .when(!session.connected(), |b| b.opacity(0.5)),
            )
    }
    pub(super) fn has_inspector(&self, w: &Window) -> bool {
        cfg!(desktop)
            && w.viewport_size().width >= px(1024.)
            && !self.catalog.settings.inline
            && self.session().is_some_and(Session::connected)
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
                return body.items_center().justify_center().child(
                    row()
                        .gap(px(10.))
                        .child(harness_icon(
                            workspace::harness_id(&entry.harness),
                            16.,
                            MUTED,
                        ))
                        .child(mono().text_color(rgb(MUTED)).child("Restoring session…")),
                );
            }
        }
        if self.dock_child_active() {
            return body.child(self.dock_panel(w, cx));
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
                    !self.has_inspector(w),
                    self.catalog.settings.collapse_activity,
                    self.reduced_motion,
                    cx,
                );
            });
            body = body.child(v.timeline.clone());
            if !s.connected() && !s.connecting {
                body = body.child(button("resume", "Reconnect session").on_click(cx.listener(
                    |a, _, w, cx| {
                        if let Some(key) = a.catalog.active.clone() {
                            a.select(&key, w, cx)
                        }
                    },
                )));
            }
            if self.question.is_some() {
                body = body.child(self.questions.clone());
            }
            return body
                .children(dock)
                .children(branches)
                .children(preferences)
                .child(v.editor.clone());
        }
        if cfg!(mobile) && self.online().is_empty() {
            let joined = self.mesh["joined"] == true;
            let instruction = if joined {
                "Bring a paired computer online to start or resume a session."
            } else {
                "Connect both devices to the same tailnet. Open Machines on your computer to show its pairing code."
            };
            return body
                .items_center()
                .justify_center()
                .px(px(28.))
                .gap(px(16.))
                .child(div().text_size(px(22.)).child(if joined {
                    "No machines online"
                } else {
                    "Connect a computer"
                }))
                .child(
                    div()
                        .max_w(px(320.))
                        .text_center()
                        .text_color(rgb(MUTED))
                        .line_height(px(22.))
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
            self.prepare_workspace(w, cx);
        }
        body.child(self.workspace.clone())
    }
}
impl Render for Kernel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let insets = w.insets().effective();
        let size = w.viewport_size();
        let available = f32::from(size.width - insets.left - insets.right);
        // The unpaired phone uses MachineList directly, before the session shell.
        if cfg!(mobile) && !self.benchmarking && self.host.is_empty() && self.panel == Panel::None {
            return div()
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
                );
        }
        if cfg!(mobile) {
            self.width = available.min(420.);
        } else {
            self.width = self.width.min((available - 410.).max(256.));
        }
        if let Some((start, _)) = self.slide {
            if start.elapsed() < Duration::from_millis(190) {
                w.request_animation_frame()
            } else {
                self.slide = None;
            }
        }
        let inspector = self.panel != Panel::Workspace && self.has_inspector(w);
        let width = if inspector {
            self.side_width().min(available - 720.)
        } else {
            self.side_width()
        };
        let t = if self.reduced_motion || self.benchmarking {
            1.
        } else {
            progress(self.transition, 0.18, w)
        };
        let launching = self.panel == Panel::Workspace || self.session().is_none();
        let mut body = col()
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
                el.child(self.header(width, available < 1024., cx))
            })
            .when(self.benchmarking && cfg!(desktop), |el| el.pt(px(52.)))
            .child(
                self.main_view(w, cx)
                    .relative()
                    .top(px(7. * (1. - t)))
                    .opacity(t),
            );
        if let Some(error) = &self.error {
            body = body.child(
                row()
                    .bg(rgb(PANEL))
                    .p(px(10.))
                    .flex_none()
                    .child(div().text_color(rgb(RED)).flex_1().child(error.clone()))
                    .child(control("x").on_click(cx.listener(|a, _, _, cx| {
                        a.error = None;
                        cx.notify()
                    }))),
            );
        }
        let mut layout = div().relative().flex().size_full().overflow_hidden();
        if cfg!(desktop) && width > 0. {
            layout = layout.child(self.sidebar(width, cx));
        }
        layout = layout.child(body);
        if inspector && let Some(views) = self.session().and_then(|s| s.views.as_ref()) {
            let panel_width = if self.sidebar {
                (available * 0.32).clamp(340., 520.)
            } else {
                (available * 0.38).clamp(340., 600.)
            };
            layout = layout.child(
                div()
                    .flex_none()
                    .w(px(panel_width))
                    .h_full()
                    .child(views.inspector.clone()),
            );
        }
        if cfg!(mobile) && (width > 0. || self.sidebar) {
            layout = layout.child(
                div()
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
                    ),
            );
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
        if let Some(toasts) = self.toasts(cx) {
            layout = layout.child(toasts);
        }
        if !matches!(self.panel, Panel::None | Panel::Workspace)
            && !self.dock_child_active()
            && !(cfg!(mobile) && self.sidebar && matches!(self.panel, Panel::Rename(_)))
        {
            layout = layout.child(self.overlay(
                available,
                f32::from(size.height - insets.top - insets.bottom),
                w,
                cx,
            ));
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
            .text_size(px(if cfg!(mobile) { 15. } else { 13. }))
            .when(
                cfg!(mobile)
                    && !self.sidebar
                    && matches!(self.panel, Panel::None | Panel::Workspace),
                |el| el.on_back_gesture(cx.listener(Self::drawer_gesture)),
            )
            .capture_key_down(cx.listener(Self::key))
            .on_mouse_move(cx.listener(|a, e: &MouseMoveEvent, w, cx| {
                if a.resizing {
                    a.width = f32::from(e.position.x).clamp(
                        256.,
                        (f32::from(w.viewport_size().width) - 410.).clamp(256., 520.),
                    );
                    a.catalog.settings.sidebar_width = a.width;
                    a.dirty = true;
                    cx.notify()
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
        let heading = match self.panel {
            Panel::Archive => "Archived · Select to restore",
            Panel::Rename(_) => "Rename session",
            Panel::Delete(_) => "Delete archived session?",
            Panel::RemoveWorkspace { .. } => "Remove workspace from sidebar?",
            Panel::Dock => "Agents and tasks",
            Panel::Environment => "Environment changes",
            Panel::Preferences => "Session preferences",
            Panel::Settings => "Settings",
            Panel::Report(ref title, _) => title,
            Panel::Model(..) => "Switch model?",
            _ => "Session actions",
        };
        if !matches!(
            self.panel,
            Panel::Machines | Panel::Workspace | Panel::Environment
        ) {
            pane = pane.child(
                row()
                    .flex_none()
                    .justify_between()
                    .h(px(50.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(div().flex_1().truncate().child(heading.to_owned()))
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
            Panel::Dock => pane = pane.h(px(limit)).child(self.dock_panel(w, cx)),
            Panel::Environment => {
                pane = pane
                    .w(px(width.min(820.)))
                    .max_h(px((height - 32.).max(80.)))
                    .child(self.environment_panel(cx))
            }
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
                                    .map(|i| a.session_row(&ids[i], i, true, false, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.palette_scroll)
                        .w_full()
                        .h(px((limit - 120.).clamp(48., 360.))),
                    );
                }
            }
            Panel::Rename(_) => {
                pane = pane.child(button("save", "Save name").on_click(cx.listener(
                    |a, _, w, cx| {
                        a.rename(cx);
                        a.show(Panel::None, w, cx)
                    },
                )))
            }
            Panel::RemoveWorkspace { id, name } => {
                let id = id.clone();
                pane = pane
                    .child(content.child(format!(
                        "Removing “{name}” keeps its files and sessions intact. You can restore it from Hidden workspaces."
                    )))
                    .child(
                        row()
                            .justify_end()
                            .child(button("cancel-remove-workspace", "Cancel").on_click(
                                cx.listener(|app, _, w, cx| app.show(Panel::None, w, cx)),
                            ))
                            .child(button("confirm-remove-workspace", "Remove").on_click(
                                cx.listener(move |app, _, w, cx| {
                                    app.catalog.settings.hidden_workspaces.insert(id.clone());
                                    app.show_hidden_workspaces = false;
                                    app.dirty = true;
                                    app.show(Panel::None, w, cx);
                                }),
                            )),
                    );
            }
            Panel::Delete(key) => {
                let key = key.clone();
                if let Some(e) = self.catalog.get(&key) {
                    let note = if e.features.as_ref().is_some_and(|f| f["delete"] == true) {
                        "This will delete the session from the harness."
                    } else {
                        "This harness does not advertise deletion. Only the saved reference will be removed."
                    };
                    pane = pane
                        .child(div().p(px(14.)).child(title(e)))
                        .child(div().px(px(14.)).text_color(rgb(MUTED)).child(note));
                }
                pane = pane.child(
                    row()
                        .justify_end()
                        .child(
                            button("cancel-delete", "Cancel")
                                .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Archive, w, cx))),
                        )
                        .child(
                            button("delete", "Delete session")
                                .text_color(rgb(RED))
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    a.show(Panel::None, w, cx);
                                    a.delete(&key);
                                })),
                        ),
                )
            }
            Panel::Settings => pane = pane.child(content.child(self.settings_controls(cx))),
            Panel::Report(_, text) => {
                pane = pane.child(
                    content.child(SelectableText::new("report", text.clone()).in_paint_order()),
                )
            }
            Panel::Model(_, _, warning) => {
                content = content.child(format!(
                    "The conversation uses {} tokens. The new model has a {} token window.",
                    warning["guarded_tokens"].as_str().unwrap_or("unknown"),
                    warning["target_window"]
                ));
                for (action, label) in [
                    ("compact", "Compact first"),
                    ("continue", "Continue anyway"),
                ] {
                    content = content.child(button(action, label).on_click(cx.listener(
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
                pane = pane.child(content);
            }
            Panel::Actions => {
                let pinned = self.current().is_some_and(|e| e.pinned);
                let live = self.session().is_some_and(Session::connected);
                for (action, label) in [
                    ("rename", "Rename"),
                    ("pin", if pinned { "Unpin" } else { "Pin" }),
                    ("fork", "Fork session"),
                    ("archive", "Archive"),
                    ("disconnect", if live { "Disconnect" } else { "Reconnect" }),
                    ("agents", "Agents and tasks"),
                    ("browse", "Browse workspace sessions"),
                ] {
                    if action == "archive"
                        && !self.current().is_some_and(|e| {
                            e.features.as_ref().is_some_and(|f| f["resume"] == true)
                        })
                    {
                        continue;
                    }
                    if action == "fork"
                        && !self
                            .current()
                            .is_some_and(|e| e.features.as_ref().is_some_and(|f| f["fork"] == true))
                    {
                        continue;
                    }
                    content = content.child(button(action, label).on_click(cx.listener(
                        move |a, _, w, cx| {
                            let Some(key) = a.catalog.active.clone() else {
                                return;
                            };
                            a.show(Panel::None, w, cx);
                            match action {
                                "rename" => a.show(Panel::Rename(key), w, cx),
                                "agents" => a.show_dock(w, cx),
                                "browse" => a.browse_sessions(w, cx),
                                "fork" => a.fork(&key, w, cx),
                                "disconnect" => {
                                    if live {
                                        a.close_session(&key)
                                    } else {
                                        a.select(&key, w, cx)
                                    }
                                }
                                _ => {
                                    if let Some(e) = a.catalog.get_mut(&key) {
                                        if action == "pin" {
                                            e.pinned = !e.pinned;
                                        } else {
                                            a.archive_session(&key, w, cx);
                                        }
                                        a.dirty = true;
                                    }
                                }
                            }
                        },
                    )));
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
                matches!(self.panel, Panel::Machines | Panel::Environment) && width <= 600.
                    || self.panel == Panel::Preferences,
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
