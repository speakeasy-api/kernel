use super::*;
use crate::view::{button, workspace};
use gpui_kit::component::tooltip::Tooltip;
use palette::Command;

fn hint(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

const SHOW_FAMILIES: usize = 6;
/// Fades the mark of a session that is not running.
pub(super) const IDLE: f32 = 0.8;

struct SidebarRows {
    waiting: Vec<SidebarRow>,
    unread: Vec<SidebarRow>,
    workspaces: Vec<SidebarRow>,
    count: usize,
}

impl SidebarRows {
    /// The rows that sessions have, in the order of the sidebar.
    fn all(self, unread: usize) -> Vec<SidebarRow> {
        let mut rows = self.waiting;
        if !self.unread.is_empty() {
            rows.push(SidebarRow::Unread(unread));
        }
        rows.extend(self.unread);
        rows.extend(self.workspaces);
        rows
    }
}

/// Where a session row is, which decides what it has to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// Among the archived sessions. Where that list is narrow, a title gets two
    /// lines and the actions go below it.
    Found { narrow: bool },
    /// Under "Needs you".
    Waiting,
    /// Under "Unread".
    Unread,
    /// Under its project.
    Project,
}

/// A session opened from "Needs you" or "Unread". It keeps its place there, although it no
/// longer counts, until another session opens.
pub(super) struct Held {
    pub(super) key: String,
    rank: Activity,
    time: String,
}

enum SidebarRow {
    /// Above the unread sessions, with their count.
    Unread(usize),
    HiddenWorkspaces(usize),
    ShowWorkspace {
        id: String,
        template: String,
    },
    Workspace {
        id: String,
        template: String,
        /// A session to show, and a count or state, while the workspace is folded.
        live: Option<(Option<String>, String)>,
    },
    Session {
        key: String,
        child: bool,
        children: usize,
        place: Place,
    },
    More {
        id: String,
        hidden: usize,
        working: usize,
    },
}

impl SidebarRow {
    fn id(&self) -> (String, Place) {
        let id = match self {
            SidebarRow::Unread(_) => UNREAD.into(),
            SidebarRow::Session { key, place, .. } => return (key.clone(), *place),
            SidebarRow::HiddenWorkspaces(_) => "hidden".into(),
            SidebarRow::ShowWorkspace { id, .. } => format!("show {id}"),
            SidebarRow::Workspace { id, .. } => format!("workspace {id}"),
            SidebarRow::More { id, .. } => format!("more {id}"),
        };
        (id, Place::Project)
    }
}

/// `keep` names the children that a disclosure never hides. Families under
/// their project have no disclosure.
fn append_family(
    rows: &mut Vec<SidebarRow>,
    family: &[&Entry],
    place: Place,
    expanded: bool,
    keep: impl Fn(&Entry) -> bool,
) {
    let waiting = place != Place::Project;
    let foldable = family[1..].iter().filter(|e| waiting && !keep(e)).count();
    for (i, e) in family.iter().enumerate() {
        if i == 0 || !waiting || expanded || keep(e) {
            rows.push(SidebarRow::Session {
                key: e.key.clone(),
                child: i != 0,
                children: if i == 0 { foldable } else { 0 },
                place,
            });
        }
    }
}

/// The state of a session. The header, sidebar, palette, alerts and badge all
/// take it from [`Kernel::activity`], so they can never disagree.
/// The first ones matter most to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Activity {
    Attention,
    Failed,
    Disconnected,
    Unread,
    Connecting,
    Stopping,
    Compacting,
    Working,
    /// The main agent is done, but others that it started are not.
    Background,
    Ready,
    Offline,
    Idle,
}

impl Activity {
    fn name(self) -> &'static str {
        match self {
            Activity::Attention => "Needs you",
            Activity::Failed => "Failed",
            Activity::Disconnected => "Disconnected",
            Activity::Unread => "Unread",
            Activity::Connecting => "Connecting",
            Activity::Stopping => "Stopping",
            Activity::Compacting => "Compacting",
            Activity::Working => "Working",
            Activity::Background => "Others working",
            Activity::Ready => "Ready",
            Activity::Offline => "Offline",
            Activity::Idle => "Not running",
        }
    }

    pub(super) fn color(self) -> u32 {
        match self {
            Activity::Attention => AMBER,
            Activity::Failed | Activity::Disconnected => RED,
            Activity::Unread => GREEN,
            _ => MUTED,
        }
    }

    /// Something is going on that will end without the user.
    pub(super) fn busy(self) -> bool {
        matches!(
            self,
            Activity::Connecting
                | Activity::Stopping
                | Activity::Compacting
                | Activity::Working
                | Activity::Background
        )
    }
}

/// How a request reads as the state of its session.
pub(super) fn request_state(event: &Value) -> &'static str {
    if event["kind"] == "permission" {
        "Needs approval"
    } else {
        "Needs an answer"
    }
}

/// How long ago something happened in a session.
pub(super) fn last_active(e: &Entry) -> String {
    chrono::DateTime::parse_from_rfc3339(e.sort_time())
        .map(|date| palette::age(chrono::Utc::now().timestamp() - date.timestamp()))
        .unwrap_or_default()
}

fn row_height() -> Pixels {
    px(if cfg!(mobile) { 44. } else { 38. })
}
/// A row with a second line for its workspace or machine.
const TALL_ROW: f32 = if cfg!(mobile) { 58. } else { 50. };

/// What a session row shows besides its usual line.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Reveal {
    Nothing,
    /// The pointer is over it.
    Tools,
    /// The keyboard is on it. It shows the same tools, so nothing moves.
    Focused,
    /// Its actions are open on a touch screen, and its title is whole.
    All,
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
        .text_size(scaled(10.5))
        .font_weight(FontWeight::MEDIUM)
}

// Unlike desktop hover, touch expansion belongs to the session, not the
// virtual list index. Refreshing or reordering the catalog must not expose
// another session's controls.
struct TouchRows {
    expanded: Entity<HashSet<String>>,
    list: ListState,
}

/// The rows of the sidebar as one stop for the keyboard. Arrows move between
/// them, and Tab goes on to the actions of the row that has it.
pub(super) struct Rows {
    list: ListState,
    hovered: std::cell::Cell<Option<usize>>,
    inner: std::cell::RefCell<RowKeys>,
}

struct RowKeys {
    /// What each row is, in order, and the section it is in.
    ids: Vec<(String, Place)>,
    handles: HashMap<String, FocusHandle>,
    /// The row that the keyboard was on last.
    cursor: Option<String>,
    /// The row that Tab goes to: the cursor, unless it is out of view.
    stop: Option<String>,
    active: Option<String>,
    /// A row to bring into view, which can take until its height is known.
    reveal: Option<(String, u8)>,
    rem: Pixels,
    /// Whether the heading of the sessions that need the user is above the list.
    headed: bool,
}

impl RowKeys {
    fn find(&self, id: Option<&String>) -> Option<usize> {
        self.ids.iter().position(|(other, _)| Some(other) == id)
    }
    fn is_row(&self, i: usize) -> bool {
        self.ids.get(i).is_some_and(|(id, _)| id != UNREAD)
    }
    fn focused(&self, w: &Window, cx: &App) -> Option<usize> {
        w.focused(cx)?;
        self.ids.iter().position(|(id, _)| {
            let handle = self.handles.get(id);
            handle.is_some_and(|handle| handle.contains_focused(w, cx))
        })
    }
    fn go(&mut self, i: usize) {
        let id = self.ids.get(i).map(|(id, _)| id.clone());
        self.reveal = id.clone().map(|id| (id, 3));
        self.stop.clone_from(&id);
        self.cursor = id;
    }
}

/// The ID of the heading above the unread sessions.
const UNREAD: &str = "unread";

impl Rows {
    pub(super) fn new() -> std::rc::Rc<Self> {
        std::rc::Rc::new(Self {
            list: ListState::new(0, ListAlignment::Top, px(228.)),
            hovered: Default::default(),
            inner: std::cell::RefCell::new(RowKeys {
                ids: Vec::new(),
                handles: HashMap::new(),
                cursor: None,
                stop: None,
                active: None,
                reveal: None,
                rem: px(0.),
                headed: false,
            }),
        })
    }

    fn scrolled(&self) -> bool {
        let top = self.list.logical_scroll_top();
        top.item_ix > 0 || top.offset_in_item > px(0.)
    }

    /// Take over new rows. The first one in view stays where it is, and the
    /// keyboard stays with its row, or with the next one when that is gone.
    fn sync(&self, rows: &[SidebarRow], active: Option<&String>, w: &mut Window, cx: &mut App) {
        let inner = &mut *self.inner.borrow_mut();
        let ids: Vec<_> = rows.iter().map(SidebarRow::id).collect();
        let focused = inner.focused(w, cx);
        if ids != inner.ids {
            let mut handles = std::mem::take(&mut inner.handles);
            inner.handles = ids
                .iter()
                .map(|(id, _)| {
                    let handle = handles.remove(id);
                    (id.clone(), handle.unwrap_or_else(|| cx.focus_handle()))
                })
                .collect();
            let old = std::mem::replace(&mut inner.ids, ids);
            let headed = matches!(inner.ids.first(), Some((_, Place::Waiting)));
            if std::mem::replace(&mut inner.headed, headed) != headed && self.scrolled() {
                // The heading takes a line from the list, or gives it back.
                let by = row_height();
                self.list.scroll_by(if headed { by } else { -by });
            }
            let top = self.list.logical_scroll_top();
            let anchor = self.scrolled().then(|| {
                old.iter()
                    .enumerate()
                    .skip(top.item_ix)
                    .find_map(|(i, id)| {
                        let item_ix = inner.ids.iter().position(|other| other == id)?;
                        let same = i == top.item_ix;
                        let offset_in_item = if same { top.offset_in_item } else { px(0.) };
                        Some(ListOffset {
                            item_ix,
                            offset_in_item,
                        })
                    })
            });
            let known = |id: &String| inner.handles.get(id).cloned();
            let handles: Vec<_> = inner.ids.iter().map(|(id, _)| known(id)).collect();
            self.list
                .splice_focusable(0..self.list.item_count(), handles);
            let _ = self.list.clone().with_uniform_item_height(px(38.));
            self.list.scroll_to(anchor.flatten().unwrap_or_default());
            // The row with the keyboard is gone.
            if let Some(at) = focused.filter(|i| !inner.handles.contains_key(&old[*i].0)) {
                let near = (0..inner.ids.len()).filter(|i| inner.is_row(*i));
                if let Some(i) = near.min_by_key(|i| i.abs_diff(at)) {
                    inner.go(i);
                    let handle = inner.handles[&inner.ids[i].0].clone();
                    w.focus(&handle, cx);
                }
            }
        }
        if std::mem::replace(&mut inner.rem, w.rem_size()) != w.rem_size() {
            self.list.remeasure();
        }
        // Follow the selected session, not its index: state changes reorder rows
        // and must not move the list under the pointer.
        if inner.active.as_ref() != active {
            inner.active = active.cloned();
            if let Some(i) = inner.find(active) {
                inner.go(i);
            }
        }
        if let Some(i) = inner.focused(w, cx) {
            let id = Some(inner.ids[i].0.clone());
            if inner.cursor != id {
                inner.cursor.clone_from(&id);
            }
            inner.stop = id;
        } else if inner.find(inner.cursor.as_ref()).is_none() {
            let i = inner.find(active);
            let i = i.or_else(|| (0..inner.ids.len()).find(|i| inner.is_row(*i)));
            inner.cursor = i.map(|i| inner.ids[i].0.clone());
            inner.stop.clone_from(&inner.cursor);
        }
    }

    /// Runs after layout. Whether something has changed for the next frame.
    fn settle(&self, w: &Window, cx: &App) -> bool {
        let inner = &mut *self.inner.borrow_mut();
        let view = self.list.viewport_bounds();
        if view.size.height <= px(0.) {
            return false;
        }
        if let Some((id, tries)) = inner.reveal.take()
            && let Some(i) = inner.find(Some(&id))
        {
            // A row brings its heading along.
            let first = if i == 1 && !inner.is_row(0) { 0 } else { i };
            let inside = |i| {
                let bounds: Option<Bounds<Pixels>> = self.list.bounds_for_item(i);
                bounds.is_some_and(|b| {
                    b.top() >= view.top() - px(1.) && b.bottom() <= view.bottom() + px(1.)
                })
            };
            if (!inside(i) || !inside(first)) && tries > 0 {
                self.list.scroll_to_reveal_item(i);
                if first < self.list.logical_scroll_top().item_ix {
                    self.list.scroll_to_reveal_item(first);
                }
                inner.reveal = Some((id, tries - 1));
                return true;
            }
        }
        // Tab must find a row, so it cannot wait on one that is out of view.
        let shown = |i: usize| {
            let bounds: Option<Bounds<Pixels>> = self.list.bounds_for_item(i);
            bounds.is_some_and(|b| b.bottom() > view.top() && b.top() < view.bottom())
        };
        let cursor = inner.find(inner.cursor.as_ref());
        let stop = if inner.focused(w, cx).is_some() || cursor.is_some_and(shown) {
            cursor
        } else {
            let top = self.list.logical_scroll_top().item_ix;
            (top..inner.ids.len()).find(|i| inner.is_row(*i))
        };
        let stop = stop.map(|i| inner.ids[i].0.clone());
        let changed = inner.stop != stop;
        inner.stop = stop;
        changed
    }
}

/// How the keyboard gets to a row.
pub(super) struct RowFocus {
    handle: FocusHandle,
    /// It is the one that Tab stops at, and so are its actions.
    stop: bool,
}

#[derive(gpui_kit::IntoElement)]
struct CatalogList {
    kernel: Entity<Kernel>,
    state: std::rc::Rc<Rows>,
    rows: Vec<SidebarRow>,
    active: Option<String>,
}

impl RenderOnce for CatalogList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = self.state;
        state.sync(&self.rows, self.active.as_ref(), window, cx);
        // Rows are virtual siblings. Share hover across each workspace section,
        // including its conversation rows, just like section:hover in Sidebar.
        let over = state.hovered.get();
        let current = over.and_then(|i| {
            self.rows
                .get(..=i)?
                .iter()
                .rposition(|row| matches!(row, SidebarRow::Workspace { .. }))
        });
        let touch = cfg!(mobile).then(|| TouchRows {
            expanded: window.use_state(cx, |_, _| HashSet::new()),
            list: state.list.clone(),
        });
        let kernel = self.kernel.clone();
        let entity = self.kernel.entity_id();
        let (rows, shared) = (self.rows, state.clone());
        let render = move |i: usize, w: &mut Window, cx: &mut App| {
            let focus = {
                let inner = shared.inner.borrow();
                let (id, _) = &inner.ids[i];
                RowFocus {
                    handle: inner.handles[id].clone(),
                    stop: inner.stop.as_ref() == Some(id),
                }
            };
            // A click also focuses the row, but must not move what is under the pointer.
            let focused = w.last_input_was_keyboard() && focus.handle.contains_focused(w, cx);
            kernel.update(cx, |app, cx| {
                let session = matches!(rows[i], SidebarRow::Session { .. });
                let reveal = if focused {
                    Reveal::Focused
                } else if over == Some(i) || !session && current == Some(i) {
                    Reveal::Tools
                } else {
                    Reveal::Nothing
                };
                let item = app.catalog_row(&rows[i], i, reveal, &focus, touch.as_ref(), cx);
                if touch.is_some() {
                    return item;
                }
                let shared = shared.clone();
                div()
                    .id(("section-row", i))
                    .w_full()
                    .child(item)
                    .on_hover(cx.listener(move |_, over: &bool, _, cx| {
                        if *over || shared.hovered.get() == Some(i) {
                            shared.hovered.set(over.then_some(i));
                            cx.notify();
                        }
                    }))
                    .into_any_element()
            })
        };
        let rows = list(state.list.clone(), render).pb(px(12.)).size_full();
        let kernel = self.kernel;
        let settled = state.clone();
        div()
            .on_children_prepainted(move |_, w, cx| {
                if settled.settle(w, cx) {
                    cx.defer(move |cx| cx.notify(entity));
                }
            })
            .id("sessions")
            .role(Role::Group)
            .aria_label("Sessions")
            .flex()
            .flex_col()
            .min_h_0()
            .flex_1()
            .w_full()
            .on_key_down(move |event, w, cx| {
                kernel.update(cx, |app, cx| app.row_key(&event.keystroke, w, cx));
            })
            .child(
                view::virtual_list(&state.list.clone(), px(38.), rows)
                    .min_h_0()
                    .flex_1()
                    .w_full(),
            )
    }
}

/// The whole title beside a row that cuts it off.
fn whole_title(title: &str, right: f32) -> impl IntoElement {
    let title = SharedString::from(title.replace('\n', " "));
    canvas(
        move |bounds, w, cx| {
            let style = w.text_style();
            let size = style.font_size.to_pixels(w.rem_size());
            let run = style.to_run(title.len());
            let line = w
                .text_system()
                .shape_line(title.clone(), size, &[run], None);
            if line.width <= bounds.size.width {
                return;
            }
            let label = div()
                .max_w(px(360.))
                .px(px(10.))
                .py(px(6.))
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(EDGE))
                .text_color(rgb(TX))
                .whitespace_normal()
                .child(title);
            let mut label = anchored()
                .position(point(px(right + 6.), bounds.top() - px(7.)))
                .snap_to_window_with_margin(px(8.))
                .child(label)
                .into_any_element();
            label.layout_as_root(AvailableSpace::min_size(), w, cx);
            w.defer_draw(label, point(px(0.), px(0.)), 1, None);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

// Match catalogFeatures for references saved before capability negotiation.
pub(super) fn row_actions(entry: &Entry) -> [bool; 3] {
    // Its agent never started. The message that waits in it can still be put away.
    if entry.session_id.is_none() {
        return [false, false, !entry.workspace_draft];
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
pub(super) fn remove_mirrors(
    entries: &mut Vec<&Entry>,
    local_host: Option<&str>,
    active: Option<&str>,
) {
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

pub(super) fn is_child(parent: &Entry, session: &Entry) -> bool {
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

// Split a workspace into the families to list and those behind "Show more".
// Kept sessions are always listed. The flag says whether folding would hide any.
fn fold<'a>(
    families: Vec<Vec<&'a Entry>>,
    expanded: bool,
    keep: impl Fn(&Entry) -> bool,
) -> (Vec<Vec<&'a Entry>>, Vec<Vec<&'a Entry>>, bool) {
    let (mut shown, mut hidden, mut foldable) = (Vec::new(), Vec::new(), false);
    for (index, family) in families.into_iter().enumerate() {
        let extra = index >= SHOW_FAMILIES && !family.iter().any(|e| keep(e));
        foldable |= extra && expanded;
        if extra && !expanded {
            hidden.push(family);
        } else {
            shown.push(family);
        }
    }
    (shown, hidden, foldable)
}

impl Kernel {
    pub(super) fn activity(&self, e: &Entry) -> Activity {
        let s = self.sessions.get(&e.key);
        // While attached, the conversation knows better than any poll.
        if let Some(s) = s.filter(|s| s.connected()) {
            return if !s.state.pending.is_empty() {
                Activity::Attention
            } else if s.state.running && s.stopping.is_some() {
                Activity::Stopping
            } else if s.state.compacting {
                Activity::Compacting
            } else if s.state.running {
                Activity::Working
            } else if s.flagged {
                Activity::Attention
            } else if s.state.error.is_some() || e.unseen == Some(Outcome::Failed) {
                Activity::Failed
            } else if self.background(&e.key).total() > 0 {
                Activity::Background
            } else if e.unseen == Some(Outcome::Finished) {
                Activity::Unread
            } else {
                Activity::Ready
            };
        }
        if s.is_some_and(|s| s.connecting) {
            return Activity::Connecting;
        }
        if self.offline(e) {
            return Activity::Offline;
        }
        let remote = self.reported(e);
        let lost = s.is_some_and(|s| s.state.error.is_some());
        match (e.unseen, remote) {
            (_, Some("waiting" | "attention")) => Activity::Attention,
            (Some(Outcome::Failed), _) => Activity::Failed,
            (Some(Outcome::Disconnected), _) => Activity::Disconnected,
            _ if lost => Activity::Disconnected,
            (_, Some("working")) => Activity::Working,
            _ if s.is_some_and(|s| s.flagged) => Activity::Attention,
            (Some(Outcome::Finished), _) => Activity::Unread,
            _ if s.is_some() && self.active() == Some(&e.key) => Activity::Disconnected,
            (_, Some("ready")) => Activity::Ready,
            _ => Activity::Idle,
        }
    }

    /// What the session's machine last said about it. Sessions that this window
    /// is attached to know better.
    pub(super) fn reported(&self, e: &Entry) -> Option<&str> {
        let id = e.session_id.as_ref()?;
        let host = if e.host.is_empty() {
            super::local_host(&self.mesh).unwrap_or("")
        } else {
            &e.host
        };
        self.hosts
            .get(host)
            .and_then(|host| host["states"][id].as_str())
            .or_else(|| self.local_state(e))
    }

    /// Whether an agent process is known to be alive for this session.
    pub(super) fn has_process(&self, e: &Entry) -> bool {
        let attached = self.sessions.get(&e.key).is_some_and(|s| s.connected());
        attached || !self.offline(e) && self.reported(e).is_some()
    }

    /// Whether the agent cannot go on without an answer. None while this is not
    /// known, because its machine is away or still being reached.
    pub(super) fn blocked(&self, e: &Entry) -> Option<bool> {
        match self.sessions.get(&e.key) {
            Some(s) if s.connected() => Some(!s.state.pending.is_empty()),
            Some(s) if s.connecting => None,
            _ if self.offline(e) => None,
            _ => {
                let waits = |state| matches!(state, "waiting" | "attention");
                Some(self.reported(e).is_some_and(waits))
            }
        }
    }

    /// Whether the session needs the user: for a decision, or because it failed.
    /// Its state stays visible after it was looked at, but it no longer asks. Putting a session away settles what happened to it, but
    /// never a question that its agent still waits on.
    pub(super) fn asks(&self, e: &Entry) -> bool {
        if self.foreign(&e.host) && !self.takes_part(e) {
            return false;
        }
        match self.activity(e) {
            Activity::Attention => listed(e) || self.blocked(e) == Some(true),
            // Still waiting while this window attaches to it.
            Activity::Connecting => matches!(self.reported(e), Some("waiting" | "attention")),
            Activity::Failed | Activity::Disconnected => e.unseen.is_some() && listed(e),
            _ => false,
        }
    }

    /// Whether a reply came that the user has not seen, and nothing worse.
    pub(super) fn unread_reply(&self, e: &Entry) -> bool {
        e.unseen == Some(Outcome::Finished)
            && listed(e)
            && (!self.foreign(&e.host) || self.takes_part(e))
            && matches!(self.activity(e), Activity::Unread | Activity::Background)
    }

    /// Whether the user drives someone else's session from here. The others
    /// are for their owner to look after.
    fn takes_part(&self, e: &Entry) -> bool {
        !self.read_only(e) && self.sessions.get(&e.key).is_some_and(|s| s.connected())
    }

    pub(super) fn waits(&self, e: &Entry) -> bool {
        self.asks(e) || self.unread_reply(e)
    }

    /// Every session that needs the user, most urgent first, then most
    /// recent. The sidebar, its count, the badge, the alerts, the palette and the
    /// next-session shortcut all use this list, so they cannot disagree. Nothing
    /// that hides sessions elsewhere removes one from here.
    pub(super) fn needs_you(&self) -> Vec<&Entry> {
        self.gather(|e| self.asks(e))
    }

    /// Every session with a reply to read. These wait too, but hold up nothing,
    /// so they are apart from those above and in no count.
    pub(super) fn unread(&self) -> Vec<&Entry> {
        self.gather(|e| self.unread_reply(e))
    }

    fn gather(&self, wanted: impl Fn(&Entry) -> bool) -> Vec<&Entry> {
        let mut rows = self.catalog.visible();
        remove_mirrors(&mut rows, self.own_host(), self.active());
        let mut rows: Vec<_> = rows
            .into_iter()
            .filter(|e| wanted(e))
            .map(|e| (self.urgency(e), e))
            .collect();
        rows.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| y.sort_time().cmp(x.sort_time())));
        rows.into_iter().map(|(_, e)| e).collect()
    }

    fn urgency(&self, e: &Entry) -> Activity {
        match self.activity(e) {
            Activity::Connecting if self.asks(e) => Activity::Attention,
            _ if self.unread_reply(e) => Activity::Unread,
            activity => activity,
        }
    }

    fn own_host(&self) -> Option<&str> {
        super::local_host(&self.mesh).or_else(|| self.mesh["local"].as_str())
    }

    pub(super) fn hold(&self, e: &Entry) -> Held {
        Held {
            key: e.key.clone(),
            rank: self.urgency(e),
            time: e.sort_time().to_owned(),
        }
    }

    /// The open session needs the user. Answering it must not move its row.
    pub(super) fn hold_open(&mut self) {
        if let Some(e) = self.current()
            && self
                .held
                .as_ref()
                .is_none_or(|held| held.key != e.key || held.rank >= Activity::Unread)
            && self.asks(e)
        {
            self.held = Some(self.hold(e));
        }
    }

    /// What to call the state of a session, the same way everywhere.
    pub(super) fn state_label(&self, e: &Entry) -> (String, u32) {
        let activity = self.activity(e);
        let pending = self
            .sessions
            .get(&e.key)
            .and_then(|s| s.state.pending.first());
        let label = match pending.filter(|_| activity == Activity::Attention) {
            Some(event) => request_state(event).into(),
            None if activity == Activity::Background => self.background(&e.key).state(),
            // Another machine only reports that it is waiting.
            None => activity.name().into(),
        };
        (label, activity.color())
    }

    /// Whether naming the machine tells the user something. On a phone every
    /// session is on another machine, so there it does only when that machine is
    /// away, or when the project is on several.
    pub(super) fn machine_helps(&self, e: &Entry, phone: bool) -> bool {
        self.remote(e)
            && (!phone
                || self.offline(e)
                || self.catalog.visible().into_iter().any(|other| {
                    other.host != e.host && !other.archived && workspace(other) == workspace(e)
                }))
    }

    fn sidebar_mark(&self, e: &Entry, size: f32) -> AnyElement {
        let activity = self.activity(e);
        let name = workspace::harness_id(&e.harness);
        if activity.busy() && !self.reduced_motion {
            return pulse(name, size).into_any_element();
        }
        let mark = match activity {
            _ if activity.busy() => TX,
            Activity::Ready | Activity::Offline | Activity::Idle => DIM,
            _ => activity.color(),
        };
        harness_icon(name, size, mark)
            .when(
                matches!(activity, Activity::Offline | Activity::Idle),
                |el| el.opacity(IDLE),
            )
            .into_any_element()
    }

    fn remote(&self, e: &Entry) -> bool {
        !e.host.is_empty() && super::local_host(&self.mesh) != Some(e.host.as_str())
    }

    pub(super) fn offline(&self, e: &Entry) -> bool {
        self.remote(e) && self.mesh["hosts"].get(&e.host).is_none()
    }

    pub(super) fn machine_label(&self, host: &str) -> String {
        if host.is_empty() {
            return "This computer".into();
        }
        self.hosts
            .get(host)
            .and_then(|h| h["name"].as_str())
            .unwrap_or(host)
            .to_owned()
    }

    fn session_tools(&self, entry: &Entry, stop: bool, cx: &mut Context<Self>) -> Div {
        let mut buttons = row().gap(px(2.));
        if cfg!(mobile) {
            buttons = buttons
                .w_full()
                .pl(px(8.))
                .bg(rgb(HOVER))
                .border_t_1()
                .border_color(rgb(LINE))
                .justify_end();
            if !entry.host.is_empty() {
                let name = self.machine_label(&entry.host);
                let device = if self.offline(entry) {
                    format!("{name} (offline)")
                } else {
                    name
                };
                buttons = buttons.child(
                    mono()
                        .min_w_0()
                        .flex_1()
                        .p(px(8.))
                        .text_size(scaled(12.))
                        .line_height(scaled(16.8))
                        .text_color(rgb(MUTED))
                        .child(device),
                );
            }
        } else {
            buttons = buttons.flex_none();
        }
        for (action, tip, name) in self.session_actions(entry) {
            let target = entry.key.clone();
            buttons = buttons.child(
                ui::icon_button(name, name, tip)
                    .stop(stop)
                    .size(px(if cfg!(mobile) { ui::TOUCH } else { 26. }))
                    .on_click(cx.listener(move |app, _, w, cx| {
                        cx.stop_propagation();
                        app.execute(Command::Session(action, Some(target.clone())), w, cx);
                    })),
            );
        }
        buttons
    }

    fn touch_session(
        &self,
        key: &str,
        i: usize,
        place: Place,
        focus: &RowFocus,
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
                            .text_size(scaled(15.)),
                    ),
                )
                .on_mouse_down_out(cx.listener(|app, _, w, cx| app.show(Panel::None, w, cx)))
                .into_any_element();
        }
        let active = self.active() == Some(key);
        let show_more = self.remote(entry) || !self.session_actions(entry).is_empty();
        let expanded = show_more && touch.expanded.read(cx).contains(key);
        let reveal = if expanded {
            Reveal::All
        } else {
            Reveal::Nothing
        };
        let open = self.session_row(key, i, place, reveal, Some(focus), cx);
        let mut line = row().w_full().child(div().min_w_0().flex_1().child(open));
        if show_more {
            let key = key.to_owned();
            let state = touch.expanded.clone();
            let list = touch.list.clone();
            line = line.child(
                ui::control(
                    ("more-actions", i),
                    Role::Button,
                    format!("Actions for {}", self.session_title(entry)),
                )
                .stop(focus.stop)
                .aria_expanded(expanded)
                .flex_none()
                .size(px(ui::TOUCH))
                .justify_center()
                .child(icon("more", 16., MUTED))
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
                el.child(self.session_tools(entry, focus.stop, cx))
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
        place: Place,
        reveal: Reveal,
        focus: Option<&RowFocus>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(e) = self.catalog.get(key) else {
            return div().into_any_element();
        };
        let narrow = place == Place::Found { narrow: true };
        let search = narrow || place == Place::Found { narrow: false };
        let stop = focus.is_none_or(|focus| focus.stop);
        let active = if search {
            i == self.selected
        } else {
            self.active() == Some(key)
        };
        let remote = self.remote(e);
        let offline = self.offline(e);
        let (mut status, mut color) = self.session_status(e);
        if place == Place::Unread && self.activity(e) == Activity::Unread {
            // Its heading says so already.
            (status, color) = (last_active(e), DIM);
        }
        // It stays under its heading so that it doesn't move, but no longer counts.
        let settled = place == Place::Waiting && !self.asks(e);
        // A state such as "Working" would cost a single line most of its title.
        let stated = settled || !status.is_empty() && color != DIM;
        let activity = self.activity(e);
        let progress = self
            .progress
            .get(key)
            .filter(|_| activity == Activity::Working);
        if let Some(time) = progress.map(|p| &p.time).filter(|time| !time.is_empty()) {
            status.clone_from(time);
        }
        let step = progress.map(|p| p.step.as_str()).filter(|s| !s.is_empty());
        let machine = self
            .machine_helps(e, cfg!(mobile))
            .then(|| self.machine_label(&e.host));
        // Archiving keeps the agent process, which the user may want to end.
        let process = search && e.archived && self.has_process(e);
        // Outside its workspace a session is known by its project.
        let mut parts = Vec::new();
        if place != Place::Project {
            parts.push(workspace(e));
            parts.extend(machine);
            if process {
                parts.push("process running".into());
            }
        } else {
            parts.extend(machine);
            if let Some(step) = step {
                parts.push(step.to_owned());
            } else if stated && parts.is_empty() {
                parts.push(workspace::harness_name(&e.harness).to_owned());
            }
        }
        let label = parts.join(" · ");
        if settled {
            status = "Settled".into();
        }
        let unattended = self.unattended(e);
        let key = key.to_owned();
        let name = self.session_title(e);
        let rename = row_actions(e)[0] && !search;
        let mut spoken = vec![
            name.clone(),
            workspace::harness_name(&e.harness).to_owned(),
            self.spoken_state(e),
        ];
        if let Some(progress) = progress {
            spoken.push(progress.time.to_lowercase());
            spoken.extend(step.map(str::to_owned));
            spoken.retain(|text| !text.is_empty());
        }
        if unattended {
            spoken.push("approves its requests by itself".into());
        }
        if e.pinned {
            spoken.push("pinned".into());
        }
        if let Some(unsent) = self.unsent_mark(&e.key) {
            spoken.push(unsent);
        } else if matches!(activity, Activity::Ready | Activity::Idle) && !status.is_empty() {
            spoken.push(format!("last active {status}"));
        }
        if place != Place::Project {
            spoken.push(workspace(e));
        }
        if settled {
            spoken.push("settled, no longer needs you".into());
        }
        if process {
            spoken.push("process running".into());
        }
        if remote {
            spoken.push(format!("on {}", self.machine_label(&e.host)));
        }
        let full = reveal == Reveal::All;
        let tools = cfg!(desktop)
            && !search
            && matches!(reveal, Reveal::Tools | Reveal::Focused)
            && !self.session_actions(e).is_empty();
        let two_lines = !label.is_empty();
        // One line has no room for the title, the tools and an age.
        let status = if tools && !two_lines && activity >= Activity::Ready && color == DIM {
            String::new()
        } else {
            status
        };
        // The title comes first, so a state sits on the second line.
        let state = (!status.is_empty()).then(|| {
            mono()
                .when(cfg!(mobile), |el| el.text_size(scaled(12.)))
                .flex_none()
                .text_color(rgb(if settled { MUTED } else { color }))
                .when(settled, |el| {
                    el.child(
                        row()
                            .gap(px(4.))
                            .child(icon("check", 11., GREEN))
                            .child(status.clone()),
                    )
                })
                .when(!settled, |el| el.child(status))
        });
        let (state, state_below) = if stated || narrow {
            (None, state)
        } else {
            (state, None)
        };
        let line = row()
            .w_full()
            .gap(px(10.))
            .when(full, |el| el.items_start())
            .child(
                div()
                    .id("session-title")
                    .flex_1()
                    .min_w_0()
                    .map(|el| match (narrow, full) {
                        (true, _) => el.line_clamp(2).text_ellipsis().line_height(scaled(20.)),
                        (_, true) => el,
                        _ => el.truncate(),
                    })
                    .relative()
                    .child(name.clone())
                    .when(reveal == Reveal::Focused && cfg!(desktop), |el| {
                        el.child(whole_title(&name, self.width))
                    })
                    .when(cfg!(desktop), |row| {
                        let mut description = format!(
                            "{name}\n{} · {}{}",
                            workspace::harness_name(&e.harness),
                            self.spoken_state(e),
                            if e.pinned { " · pinned" } else { "" }
                        );
                        if let Some(unsent) = self.unsent_mark(&e.key) {
                            description.push_str(" · ");
                            description.push_str(&unsent);
                        }
                        if unattended {
                            description.push_str(" · approves its requests by itself");
                        }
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
            .when(unattended, |s| {
                s.child(approval_bolt(true).size(px(11.)).text_color(rgb(MUTED)))
            })
            .when(e.pinned && !search, |s| s.child(icon("pin", 11., MUTED)))
            .children(state)
            .when(tools && !two_lines, |el| {
                el.child(self.session_tools(e, stop, cx))
            });
        let second = two_lines.then(|| {
            row()
                .w_full()
                .gap(px(10.))
                .child(
                    mono()
                        .when(cfg!(mobile), |el| el.text_size(scaled(12.)))
                        .flex_1()
                        .min_w_0()
                        .when(!full, |el| el.truncate())
                        .text_color(rgb(MUTED))
                        .child(label),
                )
                .children(state_below)
                // Higher than the line, which must not push the title up.
                .when(tools, |el| {
                    el.child(self.session_tools(e, stop, cx).my(px(-6.)))
                })
        });
        let actions = (self.panel == Panel::Archive && search).then(|| {
            let (id, restored) = (key.clone(), key.clone());
            row()
                .flex_none()
                .gap(px(8.))
                .child(button("restore-archived", "Restore").on_click(cx.listener(
                    move |a, _, w, cx| {
                        cx.stop_propagation();
                        a.set_archived(&restored, false);
                        a.sync(w, cx);
                    },
                )))
                .child(
                    button("remove-archived", "Delete…")
                        .label(format!("Delete {name}"))
                        .text_color(rgb(RED))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            cx.stop_propagation();
                            a.show(Panel::Delete(id.clone()), w, cx);
                        })),
                )
        });
        let (actions, actions_below) = if narrow {
            (None, actions)
        } else {
            (actions, None)
        };
        ui::control(("session", i), Role::Button, spoken.join(", "))
            .stop(stop)
            .when_some(focus, |el, focus| el.handle(&focus.handle))
            .aria_selected(active)
            .blocked(offline.then(|| {
                format!(
                    "{} is offline. Reconnect it to open this session.",
                    self.machine_label(&e.host)
                )
            }))
            .unfaded()
            .relative()
            // The list gives every row the height of the first one.
            .when(narrow, |el| el.items_start().py(px(10.)))
            .map(|el| match (full, two_lines) {
                _ if narrow => el,
                (true, _) => el.min_h(row_height()).py(px(8.)),
                (_, true) => el.h(scaled(TALL_ROW)),
                _ => el.h(row_height()),
            })
            .w_full()
            .flex_none()
            .px(px(16.))
            .when(cfg!(mobile) && !search, |el| el.pr(px(4.)))
            .gap(px(10.))
            .text_size(scaled(if cfg!(mobile) { 15. } else { 13. }))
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
            .child(match self.number(&key).filter(|_| !search) {
                Some(number) => mono()
                    .w(px(16.))
                    .flex_none()
                    .text_center()
                    .text_size(scaled(13.))
                    .text_color(rgb(TX))
                    .child(number.to_string())
                    .into_any_element(),
                None => self.sidebar_mark(e, 16.),
            })
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(line.when(narrow, |el| el.h(scaled(40.)).items_start()))
                    .map(|el| match actions_below {
                        Some(actions) => el.child(
                            row()
                                .w_full()
                                .gap(px(8.))
                                .child(col().flex_1().min_w_0().children(second))
                                .child(actions),
                        ),
                        None => el.children(second),
                    }),
            )
            .when(
                self.audio.as_ref().is_some_and(|t| t.playing_in(&key)),
                |row| row.child(content::file_icon("music", audio::color())),
            )
            .children(actions)
            .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(TX)))
            .on_click(cx.listener(move |a, event: &ClickEvent, w, cx| {
                if active && rename && event.click_count() == 2 {
                    a.show(Panel::Rename(key.clone()), w, cx);
                } else {
                    a.select(&key, w, cx);
                }
            }))
            .into_any_element()
    }

    pub(super) fn catalog_rows(&self) -> Vec<&Entry> {
        let mut entries = self.all_rows();
        entries.retain(|e| self.machine_visible(&e.host));
        entries
    }

    /// The sessions of every machine, whichever one the sidebar shows.
    fn all_rows(&self) -> Vec<&Entry> {
        let mut entries = self.catalog.visible();
        remove_mirrors(&mut entries, self.own_host(), self.active());
        // Keep workspace templates (including blank drafts) for their + action,
        // but never count them or render an ID in the conversation list.
        entries.retain(|e| listed(e) || e.workspace_draft || e.host == self.host);
        self.branch_rows(entries)
    }

    /// Session keys in the order the sidebar shows them.
    pub(super) fn sidebar_order(&self) -> Vec<String> {
        let rows = self.sidebar_rows().all(0).into_iter();
        rows.filter_map(|row| match row {
            SidebarRow::Session { key, .. } => Some(key),
            _ => None,
        })
        .collect()
    }

    #[cfg(test)]
    pub(super) fn waiting_rows(&self) -> Vec<String> {
        keys(self.sidebar_rows().waiting)
    }
    /// The row with the keyboard, and whether it is on the row itself.
    #[cfg(test)]
    pub(super) fn focused_row(&self, w: &Window, cx: &App) -> Option<(String, bool)> {
        let inner = self.rows.inner.borrow();
        let id = &inner.ids[inner.focused(w, cx)?].0;
        Some((id.clone(), inner.handles[id].is_focused(w)))
    }
    /// Where a row is, if it is in view.
    #[cfg(test)]
    pub(super) fn row_bounds(&self, id: &str) -> Option<Bounds<Pixels>> {
        let i = self.rows.inner.borrow().find(Some(&id.into()))?;
        let (row, view) = (
            self.rows.list.bounds_for_item(i)?,
            self.rows.list.viewport_bounds(),
        );
        let slack = px(1.);
        (row.top() >= view.top() - slack && row.bottom() <= view.bottom() + slack).then_some(row)
    }
    #[cfg(test)]
    pub(super) fn unread_rows(&self) -> Vec<String> {
        keys(self.sidebar_rows().unread)
    }

    // The open session stays where it is, so selecting one never moves it.
    fn belongs_in_waiting(&self, e: &Entry) -> bool {
        self.waits(e) || self.holding(e).is_some()
    }

    fn holding(&self, e: &Entry) -> Option<&Held> {
        let held = self.held.as_ref()?;
        (held.key == e.key && self.active() == Some(&e.key)).then_some(held)
    }

    /// Where a waiting session sorts. A held one keeps the place that it had when
    /// it was opened, unless it needs the user since.
    fn place(&self, e: &Entry) -> (Activity, String) {
        match self.holding(e) {
            Some(held) if self.asks(e) => (held.rank.min(self.urgency(e)), held.time.clone()),
            Some(held) => (held.rank, held.time.clone()),
            None => (self.urgency(e), e.sort_time().to_owned()),
        }
    }

    fn spoken_state(&self, e: &Entry) -> String {
        let rest = self.background(&e.key);
        let state = match self.activity(e) {
            Activity::Background => format!("main agent idle, {}", rest.state()),
            Activity::Attention => self.state_label(e).0.to_lowercase(),
            Activity::Failed if rest.total() > 0 => format!("failed, {}", rest.state()),
            activity => activity.name().to_lowercase(),
        };
        if self.unread_reply(e) && !state.starts_with("unread") {
            return format!("unread, {state}");
        }
        state
    }

    /// Put the keyboard on the session list, at the row that it was on last.
    pub(super) fn focus_rows(&self, w: &mut Window, cx: &mut Context<Self>) {
        let mut inner = self.rows.inner.borrow_mut();
        let Some(i) = inner.find(inner.cursor.as_ref()) else {
            return w.focus(&self.regions.sidebar, cx);
        };
        inner.go(i);
        w.focus(&inner.handles[&inner.ids[i].0], cx);
        cx.notify();
    }

    fn fold_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        let folded = &mut self.catalog.settings.folded_workspaces;
        if !folded.remove(id) {
            folded.insert(id.into());
        }
        self.dirty = true;
        cx.notify();
    }

    fn fold_family(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded_waiting.remove(key) {
            self.expanded_waiting.insert(key.into());
        }
        cx.notify();
    }

    fn row_key(&mut self, key: &Keystroke, w: &mut Window, cx: &mut Context<Self>) {
        if key.modifiers.modified() {
            return;
        }
        let rows = self.sidebar_rows().all(0);
        let ids: Vec<_> = rows.iter().map(|row| row.id().0).collect();
        let at = {
            let inner = self.rows.inner.borrow();
            ids.iter().position(|id| Some(id) == inner.cursor.as_ref())
        };
        let Some(at) = at else { return };
        let row = |i: &usize| !matches!(rows[*i], SidebarRow::Unread(_));
        let to = match key.key.as_str() {
            "up" => (0..at).rev().find(row),
            "down" => (at + 1..rows.len()).find(row),
            "home" => (0..rows.len()).find(row),
            "end" => (0..rows.len()).rev().find(row),
            side @ ("left" | "right") => {
                let open = match &rows[at] {
                    SidebarRow::Workspace { id, live, .. } => {
                        if live.is_none() == (side == "left") {
                            self.fold_workspace(id, cx);
                        }
                        None
                    }
                    SidebarRow::Session { key, children, .. }
                        if *children > 0
                            && self.expanded_waiting.contains(key) == (side == "left") =>
                    {
                        self.fold_family(key, cx);
                        None
                    }
                    // On to the parent, or the project.
                    SidebarRow::Session { child, place, .. } if side == "left" => {
                        (0..at).rev().find(|i| match &rows[*i] {
                            SidebarRow::Session {
                                child: false,
                                place: other,
                                ..
                            } => *child && other == place,
                            SidebarRow::Workspace { .. } => !*child,
                            _ => false,
                        })
                    }
                    _ => None,
                };
                open.filter(|_| side == "left")
            }
            _ => return,
        };
        cx.stop_propagation();
        if let Some(i) = to {
            let mut inner = self.rows.inner.borrow_mut();
            inner.cursor = Some(ids[i].clone());
            drop(inner);
            self.focus_rows(w, cx);
        }
    }

    fn sidebar_rows(&self) -> SidebarRows {
        let settings = &self.catalog.settings;
        let mut placed = HashSet::new();
        let mut count = 0;
        let mut rows = Vec::new();
        let mut waiting = Vec::new();
        let urgent = |e: &Entry| self.place(e).0 < Activity::Unread;
        let mut removed = Vec::new();
        for (id, mut families) in groups(self.all_rows()) {
            for family in &mut families {
                // Move the whole family before filtering individual children. Otherwise
                // the first remaining sibling becomes the apparent parent.
                if self.belongs_in_waiting(family[0]) {
                    // What needs the user is never below a family that is only unread.
                    if !urgent(family[0]) {
                        for e in family.iter().filter(|e| self.asks(e)) {
                            placed.insert(e.key.as_str());
                            waiting.push(vec![*e]);
                        }
                    }
                    family.retain(|e| !placed.contains(e.key.as_str()));
                    family.retain(|e| listed(e) || self.belongs_in_waiting(e));
                    placed.extend(family.iter().map(|e| e.key.as_str()));
                    waiting.push(family.clone());
                } else {
                    for e in family.iter().filter(|e| self.belongs_in_waiting(e)) {
                        placed.insert(e.key.as_str());
                        waiting.push(vec![*e]);
                    }
                }
            }
            families.retain(|family| self.machine_visible(&family[0].host));
            if families.is_empty() {
                continue;
            }
            if settings.hidden_workspaces.contains(&id) {
                removed.push(SidebarRow::ShowWorkspace {
                    id,
                    template: families[0][0].key.clone(),
                });
                continue;
            }
            let closed = settings.folded_workspaces.contains(&id);
            let expanded = settings.expanded_workspaces.contains(&id);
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
                family.retain(|e| !placed.contains(e.key.as_str()));
            }
            families.retain(|family| !family.is_empty());
            let working = |families: &[Vec<&Entry>]| {
                families
                    .iter()
                    .flatten()
                    .filter(|e| self.activity(e).busy())
                    .count()
            };
            let live = closed.then(|| {
                let shown = families.iter().flatten();
                let busy = working(&families);
                if busy > 0 {
                    let key = shown
                        .clone()
                        .find(|e| self.activity(e).busy())
                        .map(|e| e.key.clone());
                    (key, format!("{busy} working"))
                } else if let Some(e) = shown.clone().find(|e| self.unsent.held(&e.key).is_some()) {
                    let held = shown.map(|e| self.unsent.count(&e.key)).sum::<usize>();
                    (Some(e.key.clone()), format!("{held} unsent"))
                } else if let Some(e) = shown.clone().find(|e| self.active() == Some(&e.key)) {
                    (Some(e.key.clone()), "Open".into())
                } else {
                    (None, shown.count().to_string())
                }
            });
            rows.push(SidebarRow::Workspace {
                id: id.clone(),
                template: template.key.clone(),
                live,
            });
            if closed {
                continue;
            }
            let (shown, hidden, foldable) = fold(families, expanded, |e| {
                e.pinned || self.active() == Some(&e.key) || self.unsent.held(&e.key).is_some()
            });
            for family in shown {
                append_family(&mut rows, &family, Place::Project, true, |_| true);
            }
            if foldable || !hidden.is_empty() {
                rows.push(SidebarRow::More {
                    id,
                    hidden: hidden.iter().map(Vec::len).sum(),
                    working: working(&hidden),
                });
            }
        }
        // Archived sessions, earlier versions and sessions without a name have no
        // row of their own below.
        let open = self.current().filter(|e| self.holding(e).is_some());
        let rest = self.needs_you().into_iter().chain(self.unread());
        for e in rest.chain(open) {
            if placed.insert(&e.key) {
                waiting.push(vec![e]);
            }
        }
        waiting.sort_by_cached_key(|family| {
            let (rank, time) = self.place(family[0]);
            (rank, std::cmp::Reverse(time))
        });
        let (mut waiting_rows, mut unread) = (Vec::new(), Vec::new());
        for family in waiting {
            let expanded = self.expanded_waiting.contains(&family[0].key);
            let (rows, place) = if urgent(family[0]) {
                (&mut waiting_rows, Place::Waiting)
            } else {
                (&mut unread, Place::Unread)
            };
            append_family(rows, &family, place, expanded, |e| {
                self.belongs_in_waiting(e) || self.active() == Some(&e.key)
            });
        }
        if !removed.is_empty() {
            rows.push(SidebarRow::HiddenWorkspaces(removed.len()));
            if self.show_hidden_workspaces {
                rows.extend(removed);
            }
        }
        SidebarRows {
            waiting: waiting_rows,
            unread,
            workspaces: rows,
            count,
        }
    }

    fn catalog_row(
        &self,
        item: &SidebarRow,
        i: usize,
        reveal: Reveal,
        focus: &RowFocus,
        touch: Option<&TouchRows>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match item {
            SidebarRow::Unread(count) => row()
                .id("unread")
                .role(Role::Heading)
                .aria_label(format!("Unread, {count}"))
                .w_full()
                .h(row_height())
                .px(px(16.))
                .justify_between()
                .text_color(rgb(MUTED))
                .child(heading("UNREAD"))
                .when(*count > 0, |el| el.child(mono().child(count.to_string())))
                .into_any_element(),
            SidebarRow::Session {
                key,
                child,
                children,
                place,
            } => {
                let session = match touch {
                    Some(touch) => self.touch_session(key, i, *place, focus, touch, cx),
                    None => self.session_row(key, i, *place, reveal, Some(focus), cx),
                };
                let gutter = if cfg!(mobile) { 44. } else { 24. };
                if *children > 0 {
                    let expanded = self.expanded_waiting.contains(key);
                    let key = key.clone();
                    let toggle = ui::control(
                        ("fold-family", i),
                        Role::Button,
                        format!("Child sessions ({children})"),
                    )
                    .stop(focus.stop)
                    .aria_expanded(expanded)
                    .w(px(gutter))
                    // Beside the middle of the row, which has two lines here.
                    .h(scaled(TALL_ROW))
                    .flex_none()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)))
                    .child(icon(
                        if expanded {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        10.,
                        MUTED,
                    ))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.fold_family(&key, cx);
                    }));
                    row()
                        .w_full()
                        .items_start()
                        .child(toggle)
                        .child(div().flex_1().min_w_0().child(session))
                        .into_any_element()
                } else if *child {
                    div()
                        .ml(px(23. + if *place == Place::Project { 0. } else { gutter }))
                        .border_l_1()
                        .border_color(rgb(EDGE))
                        .child(session)
                        .into_any_element()
                } else {
                    session
                }
            }
            SidebarRow::HiddenWorkspaces(count) => ui::control(
                "hidden-workspaces",
                Role::Button,
                format!("Hidden workspaces, {count}"),
            )
            .stop(focus.stop)
            .handle(&focus.handle)
            .aria_expanded(self.show_hidden_workspaces)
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
            SidebarRow::ShowWorkspace { id, template } => {
                let Some(entry) = self.catalog.get(template) else {
                    return div().into_any_element();
                };
                let id = id.clone();
                ui::control(
                    ("show-workspace", i),
                    Role::Button,
                    format!("Show {} in the sidebar", workspace(entry)),
                )
                .stop(focus.stop)
                .handle(&focus.handle)
                .h(row_height())
                .px(px(18.))
                .gap(px(8.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(HOVER)))
                .when(cfg!(desktop), |s| {
                    s.tooltip(hint(checkout(entry).1.to_owned()))
                })
                .child(div().flex_1().min_w_0().truncate().child(workspace(entry)))
                .child(div().text_color(rgb(DIM)).child("Show"))
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.catalog.settings.hidden_workspaces.remove(&id);
                    app.dirty = true;
                    cx.notify();
                }))
                .into_any_element()
            }
            SidebarRow::More {
                id,
                hidden,
                working,
            } => {
                let id = id.clone();
                let expand = *hidden > 0;
                let mut label = if expand {
                    format!("Show {hidden} more")
                } else {
                    "Show fewer".into()
                };
                if *working > 0 {
                    label.push_str(&format!(" · {working} working"));
                }
                ui::control(("more", i), Role::Button, label.clone())
                    .stop(focus.stop)
                    .handle(&focus.handle)
                    .h(row_height())
                    .px(px(42.))
                    .cursor_pointer()
                    .text_color(rgb(MUTED))
                    .hover(|s| s.text_color(rgb(TX)))
                    .child(label)
                    .on_click(cx.listener(move |app, event: &ClickEvent, w, cx| {
                        if expand && event.is_keyboard() {
                            // The rows to come follow the last one.
                            let up = Keystroke::parse("up").unwrap();
                            app.row_key(&up, w, cx);
                        }
                        let expanded = &mut app.catalog.settings.expanded_workspaces;
                        if expand {
                            expanded.insert(id.clone());
                        } else {
                            expanded.remove(&id);
                        }
                        app.dirty = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }
            SidebarRow::Workspace { id, template, live } => {
                let Some(entry) = self.catalog.get(template) else {
                    return div().into_any_element();
                };
                let hovered = reveal != Reveal::Nothing;
                let id = id.clone();
                let closed = self.catalog.settings.folded_workspaces.contains(&id);
                let h = entry.harness.clone();
                let host = entry.host.clone();
                let name = workspace(entry);
                let cwd = checkout(entry).1.to_owned();
                let hide = Panel::HideWorkspace {
                    id: id.clone(),
                    name: name.clone(),
                };
                let action = |action: &'static str, label: String| {
                    ui::control(action, Role::Button, label.clone())
                        .stop(focus.stop)
                        .group(action)
                        .size(px(if cfg!(mobile) { ui::TOUCH } else { 26. }))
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
                ui::control(
                    ("group", i),
                    Role::Button,
                    match live {
                        Some((_, status)) => format!("{name}, folded, {status}"),
                        None => name.clone(),
                    },
                )
                .stop(focus.stop)
                .handle(&focus.handle)
                .aria_expanded(!closed)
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
                        .when_some(live.clone(), |s, (key, status)| {
                            s.when_some(key.and_then(|key| self.catalog.get(&key)), |s, e| {
                                s.child(self.sidebar_mark(e, 12.))
                            })
                            .child(mono().flex_none().text_color(rgb(DIM)).child(status))
                        }),
                )
                .child(
                    action("hide-workspace", format!("Hide {name} from the sidebar"))
                        .child(
                            icon("eye-off", 14., DIM)
                                .group_hover("hide-workspace", |s| s.text_color(rgb(TX))),
                        )
                        .on_click(cx.listener(move |app, _, w, cx| {
                            cx.stop_propagation();
                            app.show(hide.clone(), w, cx);
                        })),
                )
                .when(!self.foreign(&host), |el| {
                    el.child(
                        action("new-in-workspace", format!("New session in {name}"))
                            .child(
                                icon("plus", 14., DIM)
                                    .group_hover("new-in-workspace", |s| s.text_color(rgb(TX))),
                            )
                            .on_click(cx.listener(move |a, _, w, cx| {
                                cx.stop_propagation();
                                if !host.is_empty() && a.mesh["hosts"].get(&host).is_none() {
                                    let name = a.machine_label(&host);
                                    a.fail(None, "", &format!("{name} is offline."));
                                    cx.notify();
                                    return;
                                }
                                a.start_in(host.clone(), h.clone(), w, cx);
                            })),
                    )
                })
                .on_click(cx.listener(move |a, _, _, cx| {
                    a.fold_workspace(&id, cx);
                }))
                .into_any_element()
            }
        }
    }

    pub(super) fn sidebar(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let rows = self.sidebar_rows();
        let (count, waiting) = (rows.count, !rows.waiting.is_empty());
        let total = self.needs_you().len();
        let unread = |row: &&SidebarRow| match row {
            SidebarRow::Session { key, .. } => {
                self.catalog.get(key).is_some_and(|e| self.unread_reply(e))
            }
            _ => false,
        };
        let unread = rows.unread.iter().filter(unread).count();
        // Above the rows and not one of them, so the count is in view however far
        // they scroll. Then it leads back to them.
        let needs_you = waiting.then(|| {
            let line = |el: Div| {
                el.w_full()
                    .h(row_height())
                    .px(px(16.))
                    .gap(px(8.))
                    .text_color(rgb(if total > 0 { AMBER } else { DIM }))
                    .child(heading("NEEDS YOU").flex_1())
            };
            let number = (total > 0).then(|| mono().child(total.to_string()));
            if !self.rows.scrolled() {
                return line(row())
                    .id("needs-you")
                    .flex_none()
                    .role(Role::Heading)
                    .aria_label(format!("Needs you, {total}"))
                    .children(number)
                    .into_any_element();
            }
            let list = self.rows.list.clone();
            ui::control(
                "back-to-needs-you",
                Role::Button,
                format!("Needs you, {total}. Scroll up to them"),
            )
            .flex_none()
            .w_full()
            .border_b_1()
            .border_color(rgb(LINE))
            .hover(|s| s.bg(rgb(HOVER)))
            .child(
                line(row())
                    .children(number)
                    .child(icon("arrow-up", 12., MUTED)),
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                list.scroll_to(ListOffset::default());
                cx.notify();
            }))
            .into_any_element()
        });
        let rows = rows.all(unread);
        let active = |row: &&SidebarRow| {
            let key = self.active();
            matches!(row, SidebarRow::Session { key: other, .. } if Some(other.as_str()) == key)
        };
        let list = CatalogList {
            kernel: cx.entity(),
            state: self.rows.clone(),
            active: rows.iter().find(active).map(|row| row.id().0),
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
            .track_focus(&self.regions.sidebar)
            .tab_group()
            .tab_index(1)
            .tab_stop(false)
            .focus_visible(ui::focus_ring)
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
                                el.child(div().size(px(6.)).bg(amber_fill()))
                            })
                            .child(
                                div()
                                    .text_size(scaled(if cfg!(mobile) { 20. } else { 16. }))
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
                                    .when(cfg!(desktop), |s| s.size(px(26.)))
                                    .shortcut(shortcuts::keys(&Command::Sidebar))
                                    .on_click(cx.listener(|a, _, w, cx| a.toggle(w, cx))),
                            ),
                    )
                    .child(
                        ui::control(
                            "machines",
                            Role::Button,
                            format!("Showing {machine}. Machines, {summary}"),
                        )
                        .px(px(14.))
                        .h(px(44.))
                        .gap(px(10.))
                        .text_size(scaled(13.))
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
                                .child(mono().text_color(rgb(MUTED)).child(format!("{summary} ⌄"))),
                        )
                        .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Machines, w, cx))),
                    )
                    .child(
                        row()
                            .flex_none()
                            .px(px(6.))
                            .py(px(2.))
                            .child(
                                ui::control("new", Role::Button, "New session")
                                    .shortcut(shortcuts::keys(&Command::Panel(Panel::Workspace)))
                                    .when(cfg!(desktop), |s| {
                                        s.tooltip(hint(shortcuts::tip(
                                            "New session",
                                            &Command::Panel(Panel::Workspace),
                                        )))
                                    })
                                    .text_size(scaled(13.))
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
                                ui::icon_button("search", "search", "Search sessions and commands")
                                    .shortcut(shortcuts::keys(&Command::Panel(Panel::Search)))
                                    .w(px(44.))
                                    .h(px(if cfg!(mobile) { ui::TOUCH } else { 40. }))
                                    .on_click(
                                        cx.listener(|a, _, w, cx| a.show(Panel::Search, w, cx)),
                                    ),
                            )
                            .child(
                                ui::icon_button("archive", "archive", "Archived sessions")
                                    .w(px(44.))
                                    .h(px(if cfg!(mobile) { ui::TOUCH } else { 40. }))
                                    .on_click(
                                        cx.listener(|a, _, w, cx| a.show(Panel::Archive, w, cx)),
                                    ),
                            ),
                    )
                    .children(needs_you)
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
                                ui::control("settings", Role::Button, "Settings")
                                    .shortcut(shortcuts::keys(&Command::Panel(Panel::Settings)))
                                    .when(cfg!(desktop), |s| {
                                        s.tooltip(hint(shortcuts::tip(
                                            "Settings",
                                            &Command::Panel(Panel::Settings),
                                        )))
                                    })
                                    .h(px(if cfg!(mobile) { ui::TOUCH } else { 26. }))
                                    .px(px(6.))
                                    .mr(px(-6.))
                                    .font_family(MONO)
                                    .text_size(scaled(11.))
                                    .text_color(rgb(DIM))
                                    .hover(|s| s.text_color(rgb(TX)))
                                    .child("Settings")
                                    .on_click(
                                        cx.listener(|a, _, w, cx| a.show(Panel::Settings, w, cx)),
                                    ),
                            ),
                    ),
            )
            // Over the page it has no neighbour to share the width with.
            .when(!self.compact, |el| {
                el.child(
                    ui::control("resize-sidebar", Role::Splitter, "Sidebar width")
                        .aria_orientation(accesskit::Orientation::Vertical)
                        .aria_numeric_value(self.width.into())
                        .aria_min_numeric_value(view::SIDEBAR.start.into())
                        .aria_max_numeric_value(view::SIDEBAR.end.into())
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
                                    a.resize_sidebar(320., cx);
                                } else {
                                    a.resizing = true
                                }
                            }),
                        )
                        .on_key_down(cx.listener(|a, e: &KeyDownEvent, _, cx| {
                            let width = match e.keystroke.key.as_str() {
                                _ if e.keystroke.modifiers.modified() => return,
                                "left" => a.width - 16.,
                                "right" => a.width + 16.,
                                "home" => 320.,
                                _ => return,
                            };
                            a.resize_sidebar(width, cx);
                            cx.stop_propagation();
                        })),
                )
            })
    }
}

#[cfg(test)]
fn keys(rows: Vec<SidebarRow>) -> Vec<String> {
    let key = |row| match row {
        SidebarRow::Session { key, .. } => Some(key),
        _ => None,
    };
    rows.into_iter().filter_map(key).collect()
}

#[cfg(test)]
mod tests {
    use super::{Entry, groups, json, listed, remove_mirrors};
    use crate::view::title;

    #[gpui_kit::test]
    fn waiting_parent_keeps_its_children(cx: &mut gpui_kit::TestAppContext) {
        use super::SidebarRow::Session;
        use crate::lifecycle::tests::{add, open};
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let parent = add(app, "parent", true, w, cx);
            for id in ["first", "second"] {
                let key = add(app, id, true, w, cx);
                app.catalog.get_mut(&key).unwrap().harness["parentKey"] =
                    json!("agent\n/work/parent\nparent");
            }
            app.catalog.active = Some(parent.clone());
            let mut held = app.hold(app.catalog.get(&parent).unwrap());
            held.rank = super::Activity::Attention;
            app.held = Some(held);
            let rows = app.sidebar_rows();
            assert_eq!(rows.count, 3);
            assert!(
                matches!(rows.waiting.as_slice(), [Session { key, children: 2, .. }] if key == &parent)
            );
            assert!(!rows.workspaces.iter().any(|row| matches!(row, Session { .. })));
            app.expanded_waiting.insert(parent);
            let rows = app.sidebar_rows();
            assert!(matches!(
                rows.waiting.as_slice(),
                [
                    Session { child: false, .. },
                    Session { child: true, .. },
                    Session { child: true, .. }
                ]
            ));
            app.held = None;
            let rows = app.sidebar_rows();
            assert!(rows.waiting.is_empty());
            assert_eq!(
                rows.workspaces.iter()
                    .filter(|r| matches!(r, Session { child: true, .. }))
                    .count(),
                2
            );
        });
    }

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
        assert_eq!(super::row_actions(&e), [false, false, true]);
        e.workspace_draft = true;
        assert_eq!(super::row_actions(&e), [false; 3]);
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
    fn show_more_keeps_pinned_sessions_and_can_be_reversed() {
        let mut entries: Vec<_> = (0..9).map(|i| entry("", &i.to_string())).collect();
        entries[8].pinned = true;
        let families = || entries.iter().map(|e| vec![e]).collect::<Vec<_>>();
        let (shown, hidden, foldable) = super::fold(families(), false, |e| e.pinned);
        assert_eq!((shown.len(), hidden.len(), foldable), (7, 2, false));
        assert_eq!(shown[6][0].key, "8");
        let (shown, hidden, foldable) = super::fold(families(), true, |e| e.pinned);
        assert_eq!((shown.len(), hidden.len(), foldable), (9, 0, true));
        // Nothing to fold away, so no "Show fewer".
        let (_, _, foldable) = super::fold(families(), true, |_| true);
        assert!(!foldable);
    }

    #[test]
    fn folded_and_expanded_workspaces_survive_reload() {
        let mut settings: crate::settings::Settings = serde_json::from_value(json!({})).unwrap();
        settings.folded_workspaces.insert("a".into());
        settings.expanded_workspaces.insert("b".into());
        let loaded: crate::settings::Settings = serde_json::from_value(json!(settings)).unwrap();
        assert!(loaded.folded_workspaces.contains("a"));
        assert!(loaded.expanded_workspaces.contains("b"));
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
