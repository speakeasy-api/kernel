use super::*;
use crate::view::{button, workspace};
use gpui_kit::component::tooltip::Tooltip;
use palette::Command;

fn hint(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

const SHOW_FAMILIES: usize = 6;
const WAITING_ROWS: usize = 3;
/// Fades the mark of a session that is not running.
pub(super) const IDLE: f32 = 0.8;

struct SidebarRows {
    waiting: Vec<SidebarRow>,
    workspaces: Vec<SidebarRow>,
    count: usize,
}

/// A session opened from "Needs you". It keeps its place there, although it no
/// longer counts, until another session opens.
pub(super) struct Held {
    pub(super) key: String,
    rank: Activity,
    time: String,
}

enum SidebarRow {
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
        waiting: bool,
    },
    More {
        id: String,
        hidden: usize,
        working: usize,
    },
}

/// `keep` names the children that a disclosure never hides. Families outside
/// "Needs you" have no disclosure.
fn append_family(
    rows: &mut Vec<SidebarRow>,
    family: &[&Entry],
    waiting: bool,
    expanded: bool,
    keep: impl Fn(&Entry) -> bool,
) {
    let foldable = family[1..].iter().filter(|e| waiting && !keep(e)).count();
    for (i, e) in family.iter().enumerate() {
        if i == 0 || !waiting || expanded || keep(e) {
            rows.push(SidebarRow::Session {
                key: e.key.clone(),
                child: i != 0,
                children: if i == 0 { foldable } else { 0 },
                waiting,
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
            Activity::Connecting | Activity::Stopping | Activity::Compacting | Activity::Working
        )
    }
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
    /// It has keyboard focus, or its actions are open: the whole title, and tools
    /// on a line of their own.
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

#[derive(gpui_kit::IntoElement)]
struct CatalogList {
    kernel: Entity<Kernel>,
    rows: Vec<SidebarRow>,
    active: Option<(String, usize)>,
    /// All rows are in view, so the list is as high as they are.
    whole: bool,
}

impl RenderOnce for CatalogList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let count = self.rows.len();
        let state = window.use_state(cx, |window, _| {
            (
                ListState::new(count, ListAlignment::Top, px(228.)),
                std::cell::RefCell::new(None::<String>),
                std::cell::Cell::new(window.rem_size()),
            )
        });
        let (list_state, previous_active, rem_size) = state.read(cx);
        let state = list_state.clone();
        let previous = state.item_count();
        if previous != count {
            state.splice(
                count.min(previous)..previous,
                count.saturating_sub(previous),
            );
            state.remeasure();
        }
        if rem_size.replace(window.rem_size()) != window.rem_size() {
            state.remeasure();
        }
        // Follow the selected session, not its index: state changes reorder rows
        // and must not move the list under the pointer.
        let selected = self.active.as_ref().map(|(key, _)| key.clone());
        let last = previous_active.replace(selected.clone());
        if last != selected
            && let Some((_, index)) = self.active
        {
            if last.is_none() {
                // Stay at the top while the selected conversation fits. Otherwise show
                // it with its workspace, or with nearby siblings in a long one.
                let height = f32::from(window.viewport_size().height);
                let fits = ((height - 400.) / 38.).max(0.) as usize;
                let first = index.saturating_sub(5);
                let item_ix = if index <= fits {
                    0
                } else {
                    (first..index)
                        .find(|i| matches!(self.rows[*i], SidebarRow::Workspace { .. }))
                        .unwrap_or(first)
                };
                state.scroll_to(ListOffset {
                    item_ix,
                    offset_in_item: px(0.),
                });
            } else {
                state.scroll_to_reveal_item(index);
            }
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
        let whole = self.whole;
        let render = move |i: usize, w: &mut Window, cx: &mut App| {
            let focus = match &self.rows[i] {
                SidebarRow::Session { key, .. } => {
                    let id = SharedString::from(format!("row-focus:{key}"));
                    let handle = w.use_keyed_state(id, cx, |_, cx| cx.focus_handle());
                    Some(handle.read(cx).clone())
                }
                _ => None,
            };
            // A click also focuses the row, but must not move what is under the pointer.
            let focused = w.last_input_was_keyboard()
                && focus.as_ref().is_some_and(|f| f.contains_focused(w, cx));
            self.kernel.update(cx, |app, cx| {
                let session = matches!(self.rows[i], SidebarRow::Session { .. });
                let reveal = if focused {
                    Reveal::All
                } else if over == Some(i) || !session && current == Some(i) {
                    Reveal::Tools
                } else {
                    Reveal::Nothing
                };
                let item = app.catalog_row(&self.rows[i], i, reveal, touch.as_ref(), cx);
                if touch.is_some() {
                    return item;
                }
                let hovered = hovered.clone();
                div()
                    .id(("section-row", i))
                    .when_some(focus, |s, focus| s.track_focus(&focus))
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
        };
        if whole {
            let rows: Vec<_> = (0..count).map(|i| render(i, window, cx)).collect();
            return col().w_full().pt(px(2.)).pb(px(12.)).children(rows);
        }
        let rows = list(state.clone(), render)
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

    /// Whether the session waits for the user: for a decision, or to be looked
    /// at after its work ended. Its state stays visible after that, but it no
    /// longer asks. Putting a session away settles what happened to it, but
    /// never a question that its agent still waits on.
    pub(super) fn asks(&self, e: &Entry) -> bool {
        match self.activity(e) {
            Activity::Attention => listed(e) || self.blocked(e) == Some(true),
            // Still waiting while this window attaches to it.
            Activity::Connecting => matches!(self.reported(e), Some("waiting" | "attention")),
            Activity::Failed | Activity::Disconnected | Activity::Unread => {
                e.unseen.is_some() && listed(e)
            }
            _ => false,
        }
    }

    /// Every session that waits for the user, most urgent first, then most
    /// recent. The sidebar, its count, the badge, the alerts, the palette and the
    /// next-session shortcut all use this list, so they cannot disagree. Nothing
    /// that hides sessions elsewhere removes one from here.
    pub(super) fn needs_you(&self) -> Vec<&Entry> {
        let mut rows = self.catalog.visible();
        remove_mirrors(&mut rows, self.own_host(), self.active());
        let mut rows: Vec<_> = rows
            .into_iter()
            .filter(|e| self.asks(e))
            .map(|e| (self.urgency(e), e))
            .collect();
        rows.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| y.sort_time().cmp(x.sort_time())));
        rows.into_iter().map(|(_, e)| e).collect()
    }

    fn urgency(&self, e: &Entry) -> Activity {
        match self.activity(e) {
            Activity::Connecting if self.asks(e) => Activity::Attention,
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

    /// The open session joined "Needs you". Answering it must not move its row.
    pub(super) fn hold_open(&mut self) {
        if let Some(e) = self.current()
            && self.held.as_ref().is_none_or(|held| held.key != e.key)
            && self.asks(e)
        {
            self.held = Some(self.hold(e));
        }
    }

    pub(super) fn state_label(&self, e: &Entry) -> (&'static str, u32) {
        let activity = self.activity(e);
        let pending = self
            .sessions
            .get(&e.key)
            .and_then(|s| s.state.pending.first());
        let label = match pending.filter(|_| activity == Activity::Attention) {
            Some(event) if event["kind"] == "permission" => "Approve",
            Some(_) => "Answer",
            // Another machine only reports that it is waiting.
            None => activity.name(),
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

    fn session_tools(&self, entry: &Entry, cx: &mut Context<Self>) -> Div {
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
        waiting: bool,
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
        let open = self.session_row(key, i, false, waiting, reveal, cx);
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
            .when(expanded, |el| el.child(self.session_tools(entry, cx)))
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
        waiting: bool,
        reveal: Reveal,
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
        let remote = self.remote(e);
        let offline = self.offline(e);
        let (mut status, color) = self.session_status(e);
        // A state such as "Working" would cost a single line most of its title.
        let stated = !status.is_empty() && color != DIM;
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
        if search || waiting {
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
        let unattended = self.unattended(e);
        let key = key.to_owned();
        let name = self.session_title(e);
        let rename = row_actions(e)[0] && !search;
        let mut spoken = vec![
            name.clone(),
            workspace::harness_name(&e.harness).to_owned(),
            activity.name().to_lowercase(),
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
        if search || waiting {
            spoken.push(workspace(e));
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
            && reveal != Reveal::Nothing
            && !self.session_actions(e).is_empty();
        let two_lines = !label.is_empty() || full && tools;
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
                .text_color(rgb(color))
                .child(status)
        });
        let (state, state_below) = if stated { (None, state) } else { (state, None) };
        let line = row()
            .w_full()
            .gap(px(10.))
            .when(full, |el| el.items_start())
            .child(
                div()
                    .id("session-title")
                    .flex_1()
                    .min_w_0()
                    .when(!full, |el| el.truncate())
                    .child(name.clone())
                    .when(cfg!(desktop), |row| {
                        let mut description = format!(
                            "{name}\n{} · {}{}",
                            workspace::harness_name(&e.harness),
                            activity.name().to_lowercase(),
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
                el.child(self.session_tools(e, cx))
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
                .when(tools, |el| el.child(self.session_tools(e, cx)))
        });
        ui::control(("session", i), Role::Button, spoken.join(", "))
            .aria_selected(active)
            .blocked(offline.then(|| {
                format!(
                    "{} is offline. Reconnect it to open this session.",
                    self.machine_label(&e.host)
                )
            }))
            .relative()
            .map(|el| match (full, two_lines) {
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
            .child(col().flex_1().min_w_0().child(line).children(second))
            .when(
                self.audio.as_ref().is_some_and(|t| t.playing_in(&key)),
                |row| row.child(content::file_icon("music", audio::color())),
            )
            .when(self.panel == Panel::Archive && search, |row| {
                let id = key.clone();
                let restored = key.clone();
                row.child(button("restore-archived", "Restore").on_click(cx.listener(
                    move |a, _, w, cx| {
                        cx.stop_propagation();
                        a.set_archived(&restored, false);
                        a.sync(w, cx);
                    },
                )))
                .child(
                    button("remove-archived", "Delete…")
                        .text_color(rgb(RED))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            cx.stop_propagation();
                            a.show(Panel::Delete(id.clone()), w, cx);
                        })),
                )
            })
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
        let rows = self.sidebar_rows();
        rows.waiting
            .into_iter()
            .chain(rows.workspaces)
            .filter_map(|row| match row {
                SidebarRow::Session { key, .. } => Some(key),
                _ => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub(super) fn waiting_rows(&self) -> Vec<String> {
        let rows = self.sidebar_rows().waiting.into_iter();
        rows.filter_map(|row| match row {
            SidebarRow::Session { key, .. } => Some(key),
            _ => None,
        })
        .collect()
    }

    // The open session stays where it is, so selecting one never moves it.
    fn belongs_in_waiting(&self, e: &Entry) -> bool {
        self.asks(e) || self.holding(e).is_some()
    }

    fn holding(&self, e: &Entry) -> Option<&Held> {
        let held = self.held.as_ref()?;
        (held.key == e.key && self.active() == Some(&e.key)).then_some(held)
    }

    fn sidebar_rows(&self) -> SidebarRows {
        let settings = &self.catalog.settings;
        let needs_you = self.needs_you();
        let mut placed = HashSet::new();
        let mut count = 0;
        let mut rows = Vec::new();
        let mut waiting = Vec::new();
        let mut removed = Vec::new();
        for (id, mut families) in groups(self.all_rows()) {
            for family in &mut families {
                // Move the whole family before filtering individual children. Otherwise
                // the first remaining sibling becomes the apparent parent.
                if self.belongs_in_waiting(family[0]) {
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
                append_family(&mut rows, &family, false, true, |_| true);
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
        for e in needs_you.into_iter().chain(open) {
            if placed.insert(&e.key) {
                waiting.push(vec![e]);
            }
        }
        // A held session keeps the place that it had when it was opened.
        let place = |e: &Entry| match self.holding(e) {
            Some(held) => (held.rank, held.time.clone()),
            None => (self.urgency(e), e.sort_time().to_owned()),
        };
        waiting.sort_by_cached_key(|family| {
            let (rank, time) = place(family[0]);
            (rank, std::cmp::Reverse(time))
        });
        let mut waiting_rows = Vec::new();
        for family in waiting {
            let expanded = self.expanded_waiting.contains(&family[0].key);
            append_family(&mut waiting_rows, &family, true, expanded, |e| {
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
            workspaces: rows,
            count,
        }
    }

    fn catalog_row(
        &self,
        item: &SidebarRow,
        i: usize,
        reveal: Reveal,
        touch: Option<&TouchRows>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match item {
            SidebarRow::Session {
                key,
                child,
                children,
                waiting,
            } => {
                let session = match touch {
                    Some(touch) => self.touch_session(key, i, *waiting, touch, cx),
                    None => self.session_row(key, i, false, *waiting, reveal, cx),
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
                        if !app.expanded_waiting.remove(&key) {
                            app.expanded_waiting.insert(key.clone());
                        }
                        cx.notify();
                    }));
                    row()
                        .w_full()
                        .items_start()
                        .child(toggle)
                        .child(div().flex_1().min_w_0().child(session))
                        .into_any_element()
                } else if *child {
                    div()
                        .ml(px(23. + if *waiting { gutter } else { 0. }))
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
                    .h(row_height())
                    .px(px(42.))
                    .cursor_pointer()
                    .text_color(rgb(MUTED))
                    .hover(|s| s.text_color(rgb(TX)))
                    .child(label)
                    .on_click(cx.listener(move |app, _, _, cx| {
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
                .child(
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
                            a.open_session(host.clone(), h.clone(), None, String::new(), w, cx);
                        })),
                )
                .on_click(cx.listener(move |a, _, _, cx| {
                    let folded = &mut a.catalog.settings.folded_workspaces;
                    if !folded.remove(&id) {
                        folded.insert(id.clone());
                    }
                    a.dirty = true;
                    cx.notify();
                }))
                .into_any_element()
            }
        }
    }

    pub(super) fn sidebar(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let SidebarRows {
            waiting,
            workspaces: rows,
            count,
        } = self.sidebar_rows();
        let total = self.needs_you().len();
        let catalog = |rows: Vec<SidebarRow>, whole: bool, cx: &mut Context<Self>| CatalogList {
            whole,
            kernel: cx.entity(),
            active: rows.iter().enumerate().find_map(|(i, row)| match row {
                SidebarRow::Session { key, .. } if self.active() == Some(key) => {
                    Some((key.clone(), i))
                }
                _ => None,
            }),
            rows,
        };
        // Fixed above the workspaces, so it is in view however far they scroll.
        let needs_you = (count > 0 || !waiting.is_empty()).then(|| {
            col()
                .id("needs-you")
                .flex_none()
                .w_full()
                .border_b_1()
                .border_color(rgb(LINE))
                .child(
                    row()
                        .h(row_height())
                        .px(px(16.))
                        .justify_between()
                        .text_color(rgb(if total > 0 { AMBER } else { DIM }))
                        .child(heading("NEEDS YOU"))
                        .child(mono().child(if total > 0 {
                            total.to_string()
                        } else {
                            "None".into()
                        })),
                )
                .when(!waiting.is_empty(), |el| {
                    // A half row shows that a long list scrolls.
                    let whole = waiting.len() <= WAITING_ROWS;
                    el.child(
                        col()
                            .w_full()
                            .when(!whole, |el| {
                                el.h(scaled(TALL_ROW * (WAITING_ROWS as f32 + 0.5) + 14.))
                            })
                            .child(catalog(waiting, whole, cx)),
                    )
                })
        });
        let list = catalog(rows, false, cx);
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
            app.held = Some(app.hold(app.catalog.get(&parent).unwrap()));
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
