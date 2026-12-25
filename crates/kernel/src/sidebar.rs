use super::*;
use crate::view::{button, workspace};
use gpui_kit::component::tooltip::Tooltip;

fn hint(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

const SHOW_FAMILIES: usize = 6;

enum SidebarRow {
    Active(usize),
    HiddenWorkspaces(usize),
    RestoreWorkspace {
        id: String,
        template: String,
    },
    Workspace {
        id: String,
        template: String,
        live: Option<String>,
    },
    Session {
        key: String,
        child: bool,
    },
    More {
        id: String,
        hidden: usize,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Activity {
    Attention,
    Unread,
    Working,
    Ready,
    Idle,
}

fn row_height() -> Pixels {
    px(if cfg!(mobile) { 44. } else { 38. })
}

pub(super) fn listed(entry: &Entry) -> bool {
    !entry.workspace_draft
        && !entry.listed_child
        && !entry.archived
        && !entry.display_title().trim().is_empty()
        && entry.session_id.as_deref() != Some(entry.display_title().trim())
}

// GPUI has no CSS letter-spacing. Keep the label in one clipped line.
fn tracked(text: &str, spacing: f32) -> Div {
    row().overflow_hidden().children(
        text.chars()
            .map(|ch| div().flex_none().mr(px(spacing)).child(ch.to_string())),
    )
}

pub(super) fn heading(text: &str) -> Div {
    tracked(text, 10.5 * 0.14)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
}

// Unlike desktop hover, touch expansion belongs to the session, not the
// virtual list index. Refreshing or reordering the catalog must not expose
// another session's controls.
struct TouchRows {
    expanded: Entity<HashSet<String>>,
    list: ListState,
}

fn has_more(entry: &Entry) -> bool {
    !entry.host.is_empty() || row_actions(entry).into_iter().any(|action| action)
}

#[derive(gpui_kit::IntoElement)]
struct CatalogList {
    kernel: Entity<Kernel>,
    rows: Vec<SidebarRow>,
    active: Option<usize>,
}

impl RenderOnce for CatalogList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let count = self.rows.len();
        let state = window.use_state(cx, |_, _| {
            (
                ListState::new(count, ListAlignment::Top, px(228.)),
                std::cell::Cell::new(None),
            )
        });
        let (list_state, previous_active) = state.read(cx);
        let state = list_state.clone();
        let previous = state.item_count();
        if previous != count {
            state.splice(
                count.min(previous)..previous,
                count.saturating_sub(previous),
            );
            state.remeasure();
        }
        if previous_active.replace(self.active) != self.active
            && let Some(index) = self.active
        {
            // Show the selected conversation with its workspace and nearby siblings.
            state.scroll_to(ListOffset {
                item_ix: index.saturating_sub(5),
                offset_in_item: px(5.),
            });
        }
        // Rows are virtual siblings. Share hover across each workspace section,
        // including its conversation rows, just like section:hover in Sidebar.
        let hovered = window.use_state(cx, |_, _| std::cell::Cell::new(None::<usize>));
        let over = hovered.read(cx).get();
        let current = over.and_then(|i| {
            self.rows
                .get(..=i)?
                .iter()
                .rposition(|row| matches!(row, SidebarRow::Workspace { .. }))
        });
        let touch = cfg!(mobile).then(|| TouchRows {
            expanded: window.use_state(cx, |_, _| HashSet::new()),
            list: state.clone(),
        });
        let rows = list(state.clone(), move |i, _, cx| {
            self.kernel.update(cx, |app, cx| {
                let session = matches!(self.rows[i], SidebarRow::Session { .. });
                let tools = over == Some(i);
                let item = app.catalog_row(
                    &self.rows[i],
                    i,
                    if session { tools } else { current == Some(i) },
                    touch.as_ref(),
                    cx,
                );
                if touch.is_some() {
                    return item;
                }
                let hovered = hovered.clone();
                div()
                    .id(("section-row", i))
                    .w_full()
                    .child(item)
                    .on_hover(cx.listener(move |_, over: &bool, _, cx| {
                        let row = hovered.read(cx);
                        if *over || row.get() == Some(i) {
                            row.set(over.then_some(i));
                            cx.notify();
                        }
                    }))
                    .into_any_element()
            })
        })
        .pt(px(2.))
        .pb(px(12.))
        .size_full();
        view::virtual_list(&state, px(38.), rows)
            .min_h_0()
            .flex_1()
            .w_full()
    }
}

// Match catalogFeatures for references saved before capability negotiation.
fn row_actions(entry: &Entry) -> [bool; 3] {
    if entry.session_id.is_none() {
        return [false; 3];
    }
    if let Some(features) = &entry.features {
        return [
            features["rename"] == true,
            features["fork"] == true,
            features["resume"] == true,
        ];
    }
    let kit = entry.harness["executable"]
        .as_str()
        .and_then(|path| path.rsplit(['/', '\\']).next())
        .is_some_and(|exe| exe.eq_ignore_ascii_case("kit") || exe.eq_ignore_ascii_case("kit.exe"));
    [kit, kit, true]
}

fn checkout(entry: &Entry) -> (&str, &str) {
    (
        &entry.host,
        entry.harness["cwd"].as_str().unwrap_or_default(),
    )
}

fn workspace_id(entry: &Entry) -> Option<&str> {
    entry.harness["workspaceId"]
        .as_str()
        .filter(|id| !id.is_empty())
}

// Only merge a local reference with a route back to this very machine.
// Identical paths or IDs on independent hosts are different sessions.
fn remove_mirrors(entries: &mut Vec<&Entry>, local_host: Option<&str>, active: Option<&str>) {
    let Some(own) = local_host.filter(|host| !host.is_empty()) else {
        return;
    };
    let mut preferred = HashMap::new();
    for &e in entries.iter() {
        if !e.host.is_empty() && e.host != own {
            continue;
        }
        let (Some(id), Some(cwd), Some(exe)) = (
            e.session_id.as_deref().filter(|id| !id.is_empty()),
            e.harness["cwd"].as_str(),
            e.harness["executable"].as_str(),
        ) else {
            continue;
        };
        let pair = preferred.entry((id, cwd, exe)).or_insert((None, None));
        if e.host.is_empty() {
            pair.0 = Some(e.key.as_str());
        } else {
            pair.1 = Some(e.key.as_str());
        }
    }
    let hidden: HashSet<_> = preferred
        .into_values()
        .filter_map(|(local, remote)| {
            let (local, remote) = (local?, remote?);
            Some(if Some(remote) == active {
                local
            } else {
                remote
            })
        })
        .collect();
    entries.retain(|entry| !hidden.contains(entry.key.as_str()));
}

fn is_child(parent: &Entry, session: &Entry) -> bool {
    let Some(key) = session.harness["parentKey"].as_str() else {
        return false;
    };
    if parent.host != session.host || parent.network != session.network {
        return false;
    }
    let Some((exe, cwd, id)) = key
        .split_once('\n')
        .and_then(|(exe, rest)| rest.rsplit_once('\n').map(|(cwd, id)| (exe, cwd, id)))
    else {
        return false;
    };
    parent.harness["executable"] == exe
        && parent.harness["cwd"] == cwd
        && (parent.session_id.as_deref() == Some(id)
            || parent
                .branch
                .as_ref()
                .is_some_and(|branch| branch["root"] == id))
}

fn groups<'a>(entries: Vec<&'a Entry>) -> Vec<(String, Vec<Vec<&'a Entry>>)> {
    // A tagged checkout may identify legacy history unless the path was reused.
    let mut projects = HashMap::new();
    for &e in &entries {
        if let Some(id) = workspace_id(e) {
            let project = projects.entry(checkout(e)).or_insert(Some(id));
            if *project != Some(id) {
                *project = None;
            }
        }
    }
    let mut groups = HashMap::<String, Vec<Vec<&Entry>>>::new();
    let mut family = Vec::<&Entry>::new();
    let mut flush = |family: &mut Vec<&'a Entry>| {
        let Some(&e) = family.first() else { return };
        let location = checkout(e);
        let id = workspace_id(e).or_else(|| projects.get(&location).copied().flatten());
        let key = match id {
            Some(id) => format!("workspace:{id}"),
            None if e.host.is_empty() => location.1.to_owned(),
            None => json!(location).to_string(),
        };
        groups.entry(key).or_default().push(std::mem::take(family));
    };
    for e in entries {
        if family.first().is_some_and(|parent| !is_child(parent, e)) {
            flush(&mut family);
        }
        family.push(e);
    }
    flush(&mut family);
    let mut result: Vec<_> = groups.into_iter().collect();
    result.sort_by_cached_key(|(id, list)| (workspace(list[0][0]).to_lowercase(), id.clone()));
    result
}

impl Kernel {
    fn activity(&self, e: &Entry) -> Activity {
        let s = self.sessions.get(&e.key);
        let remote = self
            .hosts
            .get(if e.host.is_empty() {
                super::local_host(&self.mesh).unwrap_or("")
            } else {
                &e.host
            })
            .and_then(|h| e.session_id.as_ref().map(|id| &h["states"][id]));
        if s.is_some_and(|s| !s.state.pending.is_empty())
            || remote.is_some_and(|v| v == "waiting" || v == "attention")
        {
            Activity::Attention
        } else if s.is_some_and(|s| s.unread) {
            Activity::Unread
        } else if s.is_some_and(|s| s.state.running || s.connecting)
            || remote.is_some_and(|v| v == "working")
        {
            Activity::Working
        } else if s.is_some_and(Session::connected) || remote.is_some_and(|v| v == "ready") {
            Activity::Ready
        } else {
            Activity::Idle
        }
    }

    fn sidebar_mark(&self, e: &Entry, size: f32) -> AnyElement {
        let activity = self.activity(e);
        let name = workspace::harness_id(&e.harness);
        if activity == Activity::Working && !self.reduced_motion {
            return pulse(name, size).into_any_element();
        }
        let mark = match activity {
            Activity::Attention => AMBER,
            Activity::Unread => GREEN,
            Activity::Working => TX,
            Activity::Ready | Activity::Idle => DIM,
        };
        harness_icon(name, size, mark)
            .when(activity == Activity::Idle, |el| el.opacity(0.6))
            .into_any_element()
    }

    pub(super) fn machine_label(&self, host: &str) -> String {
        if host.is_empty() {
            return if cfg!(target_os = "macos") {
                "This Mac"
            } else {
                "This computer"
            }
            .into();
        }
        self.hosts
            .get(host)
            .and_then(|h| h["name"].as_str())
            .unwrap_or(host)
            .to_owned()
    }

    fn session_tools(&self, entry: &Entry, offline: bool, cx: &mut Context<Self>) -> Div {
        let mut buttons = row().pl(px(8.)).gap(px(2.)).bg(rgb(HOVER));
        if cfg!(mobile) {
            buttons = buttons
                .w_full()
                .border_t_1()
                .border_color(rgb(LINE))
                .justify_end();
            if !entry.host.is_empty() {
                let name = self.machine_label(&entry.host);
                let device = if offline {
                    format!("{name} (offline)")
                } else {
                    name
                };
                buttons = buttons.child(
                    mono()
                        .min_w_0()
                        .flex_1()
                        .p(px(8.))
                        .text_size(px(12.))
                        .line_height(px(16.8))
                        .text_color(rgb(MUTED))
                        .child(device),
                );
            }
        } else {
            buttons = buttons.absolute().right(px(4.)).top_0().h_full();
        }
        if !offline {
            let [rename, fork, archive] = row_actions(entry);
            for (enabled, name, tip) in [
                (rename, "pencil", "Rename"),
                (fork, "fork", "Fork into a new session"),
                (archive, "archive", "Archive"),
            ] {
                if !enabled {
                    continue;
                }
                let target = entry.key.clone();
                buttons = buttons.child(
                    row()
                        .id(name)
                        .group(name)
                        .justify_center()
                        .size(px(if cfg!(mobile) { 42. } else { 26. }))
                        .flex_none()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(EDGE)))
                        .when(cfg!(desktop), |s| s.tooltip(hint(tip.to_owned())))
                        .child(icon(name, 14., MUTED).group_hover(name, |s| s.text_color(rgb(TX))))
                        .on_click(cx.listener(move |app, _, w, cx| {
                            cx.stop_propagation();
                            match name {
                                "pencil" => app.show(Panel::Rename(target.clone()), w, cx),
                                "fork" => app.fork(&target, w, cx),
                                "archive" => app.archive_session(&target, w, cx),
                                _ => unreachable!(),
                            }
                        })),
                );
            }
        }
        buttons
    }

    fn touch_session(
        &self,
        key: &str,
        i: usize,
        touch: &TouchRows,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self.catalog.get(key) else {
            return div().into_any_element();
        };
        if matches!(&self.panel, Panel::Rename(target) if target == key) {
            return row()
                .id(("session-rename", i))
                .w_full()
                .h(px(44.))
                .px(px(16.))
                .border_b_1()
                .border_color(rgb(MUTED))
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.search)
                            .appearance(false)
                            .bordered(false)
                            .text_size(px(15.)),
                    ),
                )
                .on_mouse_down_out(cx.listener(|app, _, w, cx| app.show(Panel::None, w, cx)))
                .into_any_element();
        }
        let active = self.active() == Some(key);
        let open = self.session_row(key, i, false, false, cx);
        let mut line = row().w_full().child(div().min_w_0().flex_1().child(open));
        let show_more = has_more(entry);
        let expanded = show_more && touch.expanded.read(cx).contains(key);
        if show_more {
            let key = key.to_owned();
            let state = touch.expanded.clone();
            let list = touch.list.clone();
            line = line.child(
                row()
                    .id(("more-actions", i))
                    .flex_none()
                    .size(px(42.))
                    .justify_center()
                    .text_size(px(20.))
                    .text_color(rgb(MUTED))
                    .child("⋯")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        state.update(cx, |keys, _| {
                            if !keys.remove(&key) {
                                keys.insert(key.clone());
                            }
                        });
                        list.remeasure_items(i..i + 1);
                        cx.notify();
                    })),
            );
        }
        col()
            .id(("touch-session", i))
            .relative()
            .w_full()
            .when(active, |el| el.bg(rgb(HOVER)))
            .child(line)
            .when(expanded, |el| {
                let offline = !entry.host.is_empty()
                    && super::local_host(&self.mesh) != Some(entry.host.as_str())
                    && self.mesh["hosts"].get(&entry.host).is_none();
                el.child(self.session_tools(entry, offline, cx))
            })
            .when(active, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .w(px(2.))
                        .h_full()
                        .bg(rgb(if is_light() { AMBER } else { TX })),
                )
            })
            .into_any_element()
    }

    pub(super) fn session_row(
        &self,
        key: &str,
        i: usize,
        search: bool,
        tools: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(e) = self.catalog.get(key) else {
            return div().into_any_element();
        };
        let active = if search {
            i == self.selected
        } else {
            self.active() == Some(key)
        };
        let remote = !e.host.is_empty() && super::local_host(&self.mesh) != Some(e.host.as_str());
        let offline = remote && self.mesh["hosts"].get(&e.host).is_none();
        let label = if offline {
            format!("○ {}", self.machine_label(&e.host))
        } else if remote {
            self.machine_label(&e.host)
        } else if search {
            workspace(e)
        } else {
            String::new()
        };
        let key = key.to_owned();
        let name = self.session_title(e);
        let [rename, fork, archive] = row_actions(e);
        let rename = rename && !search;
        row()
            .id(("session", i))
            .relative()
            .h(row_height())
            .w_full()
            .flex_none()
            .px(px(16.))
            .when(cfg!(mobile) && !search, |el| el.pr(px(4.)))
            .gap(px(10.))
            .text_size(px(if cfg!(mobile) { 15. } else { 13. }))
            .text_color(rgb(if active { TX } else { MUTED }))
            .when(active, |s| {
                s.bg(rgb(HOVER)).font_weight(FontWeight::MEDIUM).when(
                    !search && cfg!(desktop),
                    |s| {
                        s.child(
                            div()
                                .absolute()
                                .left_0()
                                .w(px(2.))
                                .h_full()
                                .bg(rgb(if is_light() { AMBER } else { TX })),
                        )
                    },
                )
            })
            .when(offline, |s| s.opacity(0.55))
            .child(self.sidebar_mark(e, 16.))
            .child(
                div()
                    .id("session-title")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(name.clone())
                    .when(cfg!(desktop), |row| {
                        let mut description =
                            format!("{} · {}", workspace::harness_name(&e.harness), name);
                        if remote {
                            description.push_str(" · ");
                            description.push_str(&self.machine_label(&e.host));
                            if offline {
                                description.push_str(" (offline)");
                            }
                        }
                        row.tooltip(hint(format!(
                            "{description}\n{}\n{}",
                            checkout(e).1,
                            e.session_id.as_deref().unwrap_or_default()
                        )))
                    }),
            )
            .when(label.is_empty() && cfg!(desktop), |s| s.pr(px(26.)))
            .when(!label.is_empty(), |s| {
                s.child(
                    mono()
                        .when(cfg!(mobile), |el| el.text_size(px(12.)))
                        .max_w(relative(0.34))
                        .truncate()
                        .text_color(rgb(DIM))
                        .child(label),
                )
            })
            .when(
                self.audio.as_ref().is_some_and(|t| t.playing_in(&key)),
                |row| row.child(content::file_icon("music", audio::color())),
            )
            .when(self.panel == Panel::Archive && search, |row| {
                let id = key.clone();
                row.child(
                    button("remove-archived", "Delete…")
                        .text_color(rgb(RED))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            cx.stop_propagation();
                            a.show(Panel::Delete(id.clone()), w, cx);
                        })),
                )
            })
            .when(
                tools && !offline && !search && (rename || fork || archive),
                |s| s.child(self.session_tools(e, offline, cx)),
            )
            .when(!offline, |s| {
                s.cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(TX)))
                    .on_click(cx.listener(move |a, event: &ClickEvent, w, cx| {
                        if active && rename && event.click_count() == 2 {
                            a.show(Panel::Rename(key.clone()), w, cx);
                        } else {
                            a.choose_result(&key, w, cx);
                        }
                    }))
            })
            .into_any_element()
    }

    pub(super) fn catalog_rows(&self) -> Vec<&Entry> {
        let mut entries = self.catalog.visible();
        let own = super::local_host(&self.mesh).or_else(|| self.mesh["local"].as_str());
        entries.retain(|e| self.machine_visible(&e.host));
        remove_mirrors(&mut entries, own, self.active());
        // Keep workspace templates (including blank drafts) for their + action,
        // but never count them or render an ID in the conversation list.
        entries.retain(|e| listed(e) || e.workspace_draft || e.host == self.host);
        self.branch_rows(entries)
    }

    fn sidebar_rows(&self) -> (Vec<SidebarRow>, usize) {
        let entries = self.catalog_rows();
        let mut count = 0;
        let mut rows = Vec::new();
        let mut busy = Vec::new();
        let mut removed = Vec::new();
        for (id, mut families) in groups(entries) {
            if self.catalog.settings.hidden_workspaces.contains(&id) {
                removed.push(SidebarRow::RestoreWorkspace {
                    id,
                    template: families[0][0].key.clone(),
                });
                continue;
            }
            let closed = self.folded.contains(&id);
            let expanded = self.folded.contains(&format!("expanded:{id}"));
            let template = families
                .iter()
                .map(|f| f[0])
                .min_by_key(|e| {
                    (
                        e.harness["environmentId"].is_string(),
                        !e.host.is_empty(),
                        e.host != self.host,
                    )
                })
                .unwrap();
            for family in &mut families {
                family.retain(|entry| listed(entry));
                count += family.len();
            }
            families.retain(|family| !family.is_empty());
            let live = if closed {
                families
                    .iter()
                    .flatten()
                    .find(|e| self.activity(e) != Activity::Idle || self.active() == Some(&e.key))
                    .map(|e| e.key.clone())
            } else {
                None
            };
            rows.push(SidebarRow::Workspace {
                id: id.clone(),
                template: template.key.clone(),
                live,
            });
            let mut hidden = 0;
            for (index, family) in families.into_iter().enumerate() {
                if closed
                    || (!expanded
                        && index >= SHOW_FAMILIES
                        && !family.iter().any(|e| self.active() == Some(&e.key)))
                {
                    hidden += family.len();
                    for e in family {
                        let state = self.activity(e);
                        if state < Activity::Ready {
                            busy.push((state, e.key.clone()));
                        }
                    }
                } else {
                    rows.extend(
                        family
                            .into_iter()
                            .enumerate()
                            .map(|(i, e)| SidebarRow::Session {
                                key: e.key.clone(),
                                child: i != 0,
                            }),
                    );
                }
            }
            if !closed && hidden > 0 {
                rows.push(SidebarRow::More { id, hidden });
            }
        }
        if !busy.is_empty() {
            busy.sort_by_key(|(activity, _)| *activity);
            let mut active = vec![SidebarRow::Active(busy.len())];
            active.extend(
                busy.into_iter()
                    .map(|(_, key)| SidebarRow::Session { key, child: false }),
            );
            active.append(&mut rows);
            rows = active;
        }
        if !removed.is_empty() {
            rows.push(SidebarRow::HiddenWorkspaces(removed.len()));
            if self.show_hidden_workspaces {
                rows.extend(removed);
            }
        }
        (rows, count)
    }

    fn catalog_row(
        &self,
        item: &SidebarRow,
        i: usize,
        hovered: bool,
        touch: Option<&TouchRows>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match item {
            SidebarRow::Session { key, child } => {
                let session = match touch {
                    Some(touch) => self.touch_session(key, i, touch, cx),
                    None => self.session_row(key, i, false, hovered, cx),
                };
                if *child {
                    div()
                        .ml(px(23.))
                        .border_l_1()
                        .border_color(rgb(EDGE))
                        .child(session)
                        .into_any_element()
                } else {
                    session
                }
            }
            SidebarRow::HiddenWorkspaces(count) => row()
                .id("hidden-workspaces")
                .h(row_height())
                .px(px(14.))
                .gap(px(8.))
                .cursor_pointer()
                .text_color(rgb(DIM))
                .hover(|s| s.bg(rgb(HOVER)))
                .child(icon(
                    if self.show_hidden_workspaces {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    10.,
                    MUTED,
                ))
                .child(format!("Hidden workspaces ({count})"))
                .on_click(cx.listener(|app, _, _, cx| {
                    app.show_hidden_workspaces = !app.show_hidden_workspaces;
                    cx.notify();
                }))
                .into_any_element(),
            SidebarRow::RestoreWorkspace { id, template } => {
                let Some(entry) = self.catalog.get(template) else {
                    return div().into_any_element();
                };
                let id = id.clone();
                row()
                    .id(("restore-workspace", i))
                    .h(row_height())
                    .px(px(18.))
                    .gap(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)))
                    .when(cfg!(desktop), |s| {
                        s.tooltip(hint(checkout(entry).1.to_owned()))
                    })
                    .child(div().flex_1().min_w_0().truncate().child(workspace(entry)))
                    .child(div().text_color(rgb(DIM)).child("Restore"))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.catalog.settings.hidden_workspaces.remove(&id);
                        app.dirty = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }
            SidebarRow::Active(count) => row()
                .h(row_height())
                .px(px(16.))
                .justify_between()
                .text_size(px(10.5))
                .text_color(rgb(DIM))
                .child(heading("ACTIVE"))
                .child(count.to_string())
                .into_any_element(),
            SidebarRow::More { id, hidden } => {
                let id = id.clone();
                row()
                    .id(("more", i))
                    .h(row_height())
                    .px(px(34.))
                    .cursor_pointer()
                    .text_color(rgb(MUTED))
                    .hover(|s| s.text_color(rgb(TX)))
                    .child(format!("Show {hidden} more"))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.folded.insert(format!("expanded:{id}"));
                        cx.notify();
                    }))
                    .into_any_element()
            }
            SidebarRow::Workspace { id, template, live } => {
                let Some(entry) = self.catalog.get(template) else {
                    return div().into_any_element();
                };
                let id = id.clone();
                let closed = self.folded.contains(&id);
                let h = entry.harness.clone();
                let host = entry.host.clone();
                let name = workspace(entry);
                let cwd = checkout(entry).1.to_owned();
                let remove_id = id.clone();
                let action = |action: &'static str, label: String| {
                    row()
                        .id(action)
                        .group(action)
                        .size(px(if cfg!(mobile) { 42. } else { 26. }))
                        .flex_none()
                        .justify_center()
                        .when(cfg!(desktop), |s| {
                            s.tooltip(hint(label)).when(!hovered, |s| {
                                s.opacity(0.)
                                    .group_hover("workspace-header", |s| s.opacity(1.))
                            })
                        })
                        .hover(|s| s.bg(rgb(HOVER)))
                };
                row()
                    .id(("group", i))
                    .group("workspace-header")
                    .w_full()
                    .h(px(if cfg!(mobile) { 44. } else { 36. }))
                    .when(cfg!(desktop), |s| s.pt(px(8.)).pb(px(2.)))
                    .pl(px(6.))
                    .pr(px(10.))
                    .gap(px(4.))
                    .cursor_pointer()
                    .child(
                        row()
                            .id("fold")
                            .min_w_0()
                            .pl(px(8.))
                            .pr(px(10.))
                            .gap(px(8.))
                            .h_full()
                            .when(cfg!(desktop), |s| s.tooltip(hint(cwd)))
                            .flex_1()
                            .child(icon(
                                if closed {
                                    "chevron-right"
                                } else {
                                    "chevron-down"
                                },
                                10.,
                                MUTED,
                            ))
                            .child(
                                heading(&name.to_uppercase())
                                    .text_color(rgb(MUTED))
                                    .min_w_0(),
                            )
                            .when_some(
                                live.as_ref().and_then(|key| self.catalog.get(key)),
                                |s, e| s.child(self.sidebar_mark(e, 12.)),
                            ),
                    )
                    .child(
                        action("remove-workspace", format!("Remove {name} from sidebar"))
                            .child(
                                icon("x", 14., DIM)
                                    .group_hover("remove-workspace", |s| s.text_color(rgb(TX))),
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                cx.stop_propagation();
                                app.catalog
                                    .settings
                                    .hidden_workspaces
                                    .insert(remove_id.clone());
                                app.show_hidden_workspaces = false;
                                app.dirty = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        action("new-in-workspace", format!("New session in {name}"))
                            .child(
                                icon("plus", 14., DIM)
                                    .group_hover("new-in-workspace", |s| s.text_color(rgb(TX))),
                            )
                            .on_click(cx.listener(move |a, _, w, cx| {
                                cx.stop_propagation();
                                if !host.is_empty() && a.mesh["hosts"].get(&host).is_none() {
                                    a.error =
                                        Some(format!("{} is offline.", a.machine_label(&host)));
                                    cx.notify();
                                    return;
                                }
                                a.open_session(host.clone(), h.clone(), None, String::new(), w, cx);
                            })),
                    )
                    .on_click(cx.listener(move |a, _, _, cx| {
                        if !a.folded.remove(&id) {
                            a.folded.insert(id.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    pub(super) fn sidebar(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let (rows, count) = self.sidebar_rows();
        let list = CatalogList {
            kernel: cx.entity(),
            active: rows.iter().position(
                |row| matches!(row, SidebarRow::Session{key,..} if self.active() == Some(key)),
            ),
            rows,
        };
        let machine = if self.machine_visible("")
            && (self.hosts.is_empty() || self.hosts.keys().any(|host| self.machine_visible(host)))
        {
            "All machines".to_owned()
        } else {
            self.machine_label(&self.host)
        };
        let connected = self.online().len();
        let pending = connected == 0 || self.mesh["reconnecting"] == true;
        let connected_dot = self.mesh["joined"] == true && !pending;
        let summary = if self.mesh["joined"] != true {
            "Machines".to_owned()
        } else if pending {
            "Reconnecting…".to_owned()
        } else {
            format!("{connected} connected")
        };
        div()
            .relative()
            .flex_none()
            .w(px(width))
            .h_full()
            .overflow_hidden()
            .bg(rgb(PANEL))
            .child(
                col()
                    .absolute()
                    .right_0()
                    .w(px(self.width))
                    .h_full()
                    .border_r_1()
                    .border_color(rgb(LINE))
                    .when(cfg!(target_os = "macos"), |el| {
                        el.child(
                            div()
                                .h(px(30.))
                                .flex_none()
                                .on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move()),
                        )
                    })
                    .child(
                        row()
                            .pl(px(18.))
                            .pr(px(10.))
                            .h(px(if cfg!(target_os = "macos") { 44. } else { 52. }))
                            .flex_none()
                            .gap(px(8.))
                            .when(!cfg!(mobile), |el| {
                                el.child(div().size(px(6.)).bg(rgb(AMBER)))
                            })
                            .child(
                                div()
                                    .text_size(px(if cfg!(mobile) { 20. } else { 16. }))
                                    .flex_1()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if cfg!(mobile) {
                                        tracked("Sessions", -0.4)
                                    } else {
                                        tracked("kernel", -0.32)
                                    }),
                            )
                            .child(
                                control(if cfg!(mobile) { "x" } else { "panel-left" })
                                    .when(cfg!(desktop), |s| {
                                        s.size(px(26.)).tooltip(hint("Hide sidebar (⌘\\)"))
                                    })
                                    .on_click(cx.listener(|a, _, w, cx| a.toggle(w, cx))),
                            ),
                    )
                    .child(
                        row()
                            .id("machines")
                            .cursor_pointer()
                            .px(px(14.))
                            .h(px(44.))
                            .gap(px(10.))
                            .text_size(px(13.))
                            .flex_none()
                            .border_1()
                            .border_color(rgb(EDGE))
                            .text_color(rgb(MUTED))
                            .hover(|s| s.bg(rgb(HOVER)).border_color(rgb(DIM)).text_color(rgb(TX)))
                            .child(div().flex_1().truncate().child(machine))
                            .child(
                                row()
                                    .flex_none()
                                    .gap(px(7.))
                                    .when(connected_dot, |s| {
                                        s.child(div().size(px(6.)).bg(rgb(GREEN)))
                                    })
                                    .child(
                                        mono().text_color(rgb(MUTED)).child(format!("{summary} ⌄")),
                                    ),
                            )
                            .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Machines, w, cx))),
                    )
                    .child(
                        row()
                            .flex_none()
                            .px(px(6.))
                            .py(px(2.))
                            .child(
                                row()
                                    .id("new")
                                    .when(cfg!(desktop), |s| s.tooltip(hint("New session (⌘N)")))
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::NORMAL)
                                    .h(px(if cfg!(mobile) { 44. } else { 40. }))
                                    .px(px(10.))
                                    .gap(px(10.))
                                    .hover(|s| s.bg(rgb(HOVER)))
                                    .cursor_pointer()
                                    .flex_1()
                                    .child(icon("plus", 14., TX))
                                    .child("New session")
                                    .on_click(
                                        cx.listener(|a, _, w, cx| a.show(Panel::Workspace, w, cx)),
                                    ),
                            )
                            .child(
                                row()
                                    .id("search")
                                    .when(cfg!(desktop), |s| s.tooltip(hint("Search (⌘K)")))
                                    .cursor_pointer()
                                    .justify_center()
                                    .hover(|s| s.bg(rgb(HOVER)))
                                    .w(px(44.))
                                    .h(px(if cfg!(mobile) { 44. } else { 40. }))
                                    .child(icon("search", 14., MUTED))
                                    .on_click(
                                        cx.listener(|a, _, w, cx| a.show(Panel::Search, w, cx)),
                                    ),
                            )
                            .child(
                                row()
                                    .id("archive")
                                    .when(cfg!(desktop), |s| s.tooltip(hint("Archived")))
                                    .cursor_pointer()
                                    .justify_center()
                                    .hover(|s| s.bg(rgb(HOVER)))
                                    .w(px(44.))
                                    .h(px(if cfg!(mobile) { 44. } else { 40. }))
                                    .child(icon("archive", 14., MUTED))
                                    .on_click(
                                        cx.listener(|a, _, w, cx| a.show(Panel::Archive, w, cx)),
                                    ),
                            ),
                    )
                    .child(list)
                    .child(
                        row()
                            .h(px(if cfg!(mobile) { 50. } else { 34. }))
                            .px(px(18.))
                            .flex_none()
                            .border_t_1()
                            .border_color(rgb(LINE))
                            .child(mono().flex_1().text_color(rgb(DIM)).child(format!(
                                "{count} {}",
                                if count == 1 { "session" } else { "sessions" }
                            )))
                            .child(
                                mono()
                                    .id("settings")
                                    .when(cfg!(mobile), |el| el.flex().items_center().h(px(44.)))
                                    .cursor_pointer()
                                    .text_color(rgb(DIM))
                                    .hover(|s| s.text_color(rgb(TX)))
                                    .child("Settings")
                                    .on_click(
                                        cx.listener(|a, _, w, cx| a.show(Panel::Settings, w, cx)),
                                    ),
                            ),
                    ),
            )
            .when(cfg!(desktop), |el| {
                el.child(
                    div()
                        .absolute()
                        .right_0()
                        .h_full()
                        .w(px(6.))
                        .cursor(CursorStyle::ResizeLeftRight)
                        .hover(|s| s.bg(rgb(EDGE)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|a, e: &MouseDownEvent, _, cx| {
                                if e.click_count == 2 {
                                    a.width = 320.;
                                    a.catalog.settings.sidebar_width = 320.;
                                    a.dirty = true;
                                    cx.notify();
                                } else {
                                    a.resizing = true
                                }
                            }),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, groups, json, listed, remove_mirrors};
    use crate::view::title;

    fn entry(host: &str, key: &str) -> Entry {
        let mut e = Entry::default();
        e.key = key.into();
        e.host = host.into();
        e.session_id = Some("0123456789abcdef".into());
        e.harness = json!({"cwd":"/work", "executable":"/bin/acp"});
        e
    }

    #[test]
    fn session_actions_follow_capabilities_and_legacy_defaults() {
        let mut e = entry("", "old");
        e.harness["executable"] = json!("/bin/kit");
        assert_eq!(super::row_actions(&e), [true, true, true]);
        e.harness["executable"] = json!("/bin/other");
        assert_eq!(super::row_actions(&e), [false, false, true]);
        e.features = Some(json!({"rename":true,"fork":false,"resume":false}));
        assert_eq!(super::row_actions(&e), [true, false, false]);
        e.session_id = None;
        assert_eq!(super::row_actions(&e), [false; 3]);
    }

    #[test]
    fn touch_actions_show_for_device_details_even_without_session_actions() {
        let mut e = entry("", "row");
        e.features = Some(json!({"rename":false,"fork":false,"resume":false}));
        assert!(!super::has_more(&e));
        e.host = "100.64.1.1".into();
        assert!(super::has_more(&e));
        e.host.clear();
        for action in ["rename", "fork", "resume"] {
            e.features = Some(json!({(action):true}));
            assert!(super::has_more(&e));
        }
    }

    #[test]
    fn mirrors_require_local_host_and_exact_identity() {
        let local = entry("", "local");
        let own = entry("host", "own");
        let other = entry("peer", "peer");
        let mut checkout = entry("host", "other");
        checkout.harness["cwd"] = json!("/different");
        let mut entries = vec![&local, &own, &other, &checkout];
        remove_mirrors(&mut entries, None, None);
        assert_eq!(entries.len(), 4);
        let mut selected = entries.clone();
        let mesh = json!({
            "hosting": null, "local": "host", "hosts": {"host": [], "peer": []},
            "warning": "Address already in use"
        });
        remove_mirrors(&mut entries, super::local_host(&mesh), None);
        assert_eq!(
            entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            ["local", "peer", "other"]
        );
        remove_mirrors(&mut selected, Some("host"), Some("own"));
        assert_eq!(selected[0].key, "own");
    }

    #[test]
    fn hidden_workspace_survives_reload_and_can_be_restored() {
        let mut settings: crate::settings::Settings = serde_json::from_value(json!({})).unwrap();
        let mut tagged = entry("", "tagged");
        tagged.harness["workspaceId"] = json!("first");
        let legacy = entry("", "legacy");
        let peer = entry("peer", "peer");
        let id = groups(vec![&tagged]).pop().unwrap().0;
        settings.hidden_workspaces.insert(id.clone());

        let mut loaded: crate::settings::Settings =
            serde_json::from_value(json!(settings)).unwrap();
        let workspaces = groups(vec![&legacy, &tagged, &peer]);
        let visible = |settings: &crate::settings::Settings| {
            workspaces
                .iter()
                .filter(|(key, _)| !settings.hidden_workspaces.contains(key))
                .flat_map(|(_, families)| families.iter().flatten())
                .map(|entry| entry.key.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(visible(&loaded), ["peer"]);
        loaded.hidden_workspaces.remove(&id);
        assert_eq!(visible(&loaded).len(), 3);
    }

    #[test]
    fn group_legacy_sessions_only_when_checkout_is_unambiguous() {
        let local = entry("", "local");
        let other = entry("peer", "peer");
        let mut tagged = entry("", "tagged");
        tagged.harness["workspaceId"] = json!("first");
        assert_eq!(groups(vec![&local, &tagged, &other]).len(), 2);
        let mut conflict = entry("", "conflict");
        conflict.harness["workspaceId"] = json!("second");
        assert_eq!(groups(vec![&local, &tagged, &other, &conflict]).len(), 4);
    }

    #[test]
    fn workspace_draft_and_mirror_keep_one_group_and_one_conversation() {
        let mut session = entry("", "session");
        session.harness["workspaceId"] = json!("project");
        session.title = "Conversation".into();
        let mut mirror = session.clone();
        mirror.host = "host".into();
        mirror.key = "mirror".into();
        let mut draft = entry("", "draft");
        draft.session_id = Some("empty".into());
        draft.workspace_draft = true;
        let mut entries = vec![&draft, &session, &mirror];
        remove_mirrors(&mut entries, Some("host"), None);
        let rows = groups(entries);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "workspace:project");
        assert_eq!(rows[0].1.iter().flatten().filter(|e| listed(e)).count(), 1);
    }

    #[test]
    fn child_stays_with_parent() {
        let parent = entry("", "parent");
        let mut child = entry("", "child");
        child.harness["cwd"] = json!("/sub");
        child.harness["parentKey"] = json!("/bin/acp\n/work\n0123456789abcdef");
        child.session_id = Some("child-session".into());
        let list = groups(vec![&parent, &child]);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].1[0].len(), 2);
    }

    #[test]
    fn only_named_conversations_appear_in_the_list() {
        let mut e = entry("", "session");
        assert!(!listed(&e));
        e.title = e.session_id.clone().unwrap();
        assert!(!listed(&e));
        assert_eq!(title(&e), "New session");
        e.title = "A real title".into();
        assert!(listed(&e));
        e.workspace_draft = true;
        assert!(!listed(&e));
    }
}
