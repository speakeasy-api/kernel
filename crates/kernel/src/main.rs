use gpui_kit::component::{
    Theme, ThemeMode,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::{prelude::*, *};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    time::{Duration, Instant},
};
use uuid::Uuid;

mod actions;
mod palette;
mod settings;
mod shortcuts;
use settings::{amber_fill, is_light, rgb, scaled};
mod attention;
mod audio;
mod branches;
mod connection;
mod dialog;
mod dock;
mod environment;
mod execution;
mod preferences;

mod bench;
mod content;
mod demo;
mod diff;
mod dispatch;
mod editor;
mod editors;
mod file_links;
mod files;
mod history;
#[cfg(target_os = "ios")]
mod ios;
mod lifecycle;
mod machines;
mod management;
mod messages;
mod network;
mod notices;
mod overview;
mod questions;
mod retention;
mod review;
mod runtime;
mod sessions;
mod sidebar;
#[cfg(test)]
mod state_tests;
mod timeline;
mod transcript;
mod ui;
mod unsent;
mod view;
mod watchdog;
mod web_image;
mod workspace;
use editor::{Editor, EditorEvent};
use history::{Catalog, Entry, Outcome};
use machines::{MachineEvent, Machines};
use network::local_host;
use questions::{Answer, Browse, Questions};
use runtime::{Message, Response, Runtime};
use timeline::{Timeline, TimelineEvent};
use transcript::Transcript;
use workspace::{Workspace, WorkspaceEvent};
const BG: u32 = 0x0b0b0b;
const PANEL: u32 = 0x111111;
const HOVER: u32 = 0x181818;
const LINE: u32 = 0x1f1f1f;
const EDGE: u32 = 0x2b2b2b;
const TX: u32 = 0xebebea;
const MUTED: u32 = 0xa8a8a5;
const DIM: u32 = 0x858582;
const AMBER: u32 = 0xf5b450;
/// Text and icons on an [`settings::amber_fill`].
const ON_AMBER: u32 = 0x1a1102;
const GREEN: u32 = 0x8ed49e;
const RED: u32 = 0xef8b8b;
const SANS: &str = "Schibsted Grotesk";
const MONO: &str = "Fragment Mono";
fn row() -> Div {
    div().flex().items_center()
}
fn col() -> Div {
    div().flex().flex_col()
}
fn mono() -> Div {
    div().font_family(MONO).text_size(scaled(11.))
}
fn approval_bolt(applied: bool) -> Svg {
    svg().size(px(if applied {13.} else {16.})).flex_none().text_color(rgb(AMBER))
        .data(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M9 1 2 9h5l-1 6 8-9H9z"/></svg>"#)
}
mod icons;
fn icon(name: &'static str, size: f32, color: u32) -> Svg {
    let base = svg().size(px(size)).flex_none().text_color(rgb(color));
    match icons::svg(name) {
        Some(data) => base.data(data),
        None => base.path(format!("icons/{name}.svg")),
    }
}

// Monochrome marks, keyed by ACP preset.
fn harness_icon(id: &str, size: f32, color: u32) -> Svg {
    static MARKS: std::sync::LazyLock<HashMap<&str, String>> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("harness-marks.json")).unwrap()
    });
    let mark = MARKS.get(id).unwrap_or(&MARKS["unknown"]);
    svg()
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
        .data(mark.as_bytes())
}
/// An icon button with its usual meaning. Use `.label(..)` for anything more
/// specific, or `ui::icon_button` directly.
fn control(name: &'static str) -> ui::Control {
    let label = match name {
        "x" => "Close",
        "panel-left" => "Hide sidebar",
        "panel-left-open" => "Show sidebar",
        "panel-right" => "Inspector",
        "search" => "Search",
        "changes" => "Changes",
        "copy" => "Copy",
        "pencil" => "Rename",
        "refresh" => "Refresh",
        "more" => "Session actions",
        "arrow-down" => "Jump to latest",
        name => name,
    };
    ui::icon_button(name, name, label)
}
// Keep the idle animation in the scene instead of redrawing the timeline.
fn pulse(name: &str, size: f32) -> impl IntoElement + use<> {
    harness_icon(name, size, TX).with_timed_transformation(
        TimedTransformation::new(Duration::from_millis(1400))
            .to(Transformation::alpha(0.25))
            .alternate()
            .with_easing(Easing::EaseInOut)
            .with_max_fps(30.),
    )
}

fn storage_root() -> Result<PathBuf, String> {
    // Tests must never open the files of an installed copy.
    if cfg!(test) {
        return Ok(std::env::temp_dir().join(format!("kernel-test-{}", std::process::id())));
    }
    if demo::active() {
        return demo::storage();
    }
    // Benchmarks and the timeline replay show no saved data. The composer and
    // the new-session form would otherwise read the user's profiles.
    static REPLAY: std::sync::LazyLock<bool> = std::sync::LazyLock::new(bench::requested);
    if *REPLAY {
        return Ok(std::env::temp_dir().join(format!("kernel-replay-{}", std::process::id())));
    }
    let home = std::env::home_dir().ok_or("Missing home directory")?;
    let base = if cfg!(target_vendor = "apple") {
        home.join("Library/Application Support")
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or(home)
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"))
    };
    Ok(base.join(kernel_core::IDENTIFIER))
}

#[derive(Default)]
struct Session {
    // A message that goes with a refusal, until the agent has it.
    redirect: Option<sessions::Redirect>,
    // A local catalog entry can be viewed through the other desktop’s mesh listener.
    route: String,
    alias: String,
    wire: Value,
    connecting: bool,
    // Shared budget across reconnects and resubmissions of an undelivered prompt.
    host_retries: u8,
    // When the current connection attempt began.
    since: Option<Instant>,
    attaching: Vec<Value>,
    prepared_replay: Option<Box<sessions::PreparedReplay>>,
    state: Transcript,
    // Something failed here outside of a turn, and the user has not looked yet.
    flagged: bool,
    // The user asked the running turn to stop.
    stopping: Option<Instant>,
    // The agent has not been told to stop yet.
    cancelling: bool,
    // The user stopped this session. Only the user starts it again.
    halted: bool,
    // The user is ending the agent process.
    closing: bool,
    destination: Option<String>,
    queued: unsent::Queue,
    /// The state of the folder when this session began, until it is stored.
    start: Option<Value>,
    views: Option<Views>,
}
struct Views {
    inspector: Entity<timeline::Inspector>,
    timeline: Entity<Timeline>,
    editor: Entity<Editor>,
}
impl Views {
    fn new(editor: Entity<Editor>, timeline: Entity<Timeline>, cx: &mut App) -> Self {
        let inspector = cx.new(|cx| timeline::Inspector::new(timeline.clone(), cx));
        Self {
            editor,
            timeline,
            inspector,
        }
    }
}
impl Session {
    /// Whether a message is on its way in place of a refused request. After the
    /// refusal, the user can still remove or edit it in the queue.
    fn redirecting(&self) -> bool {
        self.redirect
            .as_ref()
            .is_some_and(|r| r.active(&self.queued))
    }
    fn connected(&self) -> bool {
        !self.connecting && self.wire["sessionId"].is_string() && !self.alias.is_empty()
    }
}
#[derive(Clone, Default, PartialEq)]
enum Panel {
    #[default]
    None,
    Search,
    Actions,
    Settings,
    Shortcuts,
    Rename(String),
    Delete(String),
    HideWorkspace {
        id: String,
        name: String,
    },
    Dock,
    File,
    Preferences,
    Configuration,
    Workspace,
    Machines,
    Archive,
    Model(String, Value, Value),
    Report(String, String),
    Confirm(lifecycle::Action),
}
struct Kernel {
    // Holds focus for dialogs without a text field, so Escape reaches them.
    root: FocusHandle,
    regions: view::Regions,
    dialog: dialog::Focus,
    palette_scroll: UniformListScrollHandle,
    deleting: HashSet<String>,
    attention: attention::Attention,
    audio: Option<audio::Track>,
    dock: dock::Dock,
    files: files::Files,
    editors: editors::Editors,
    preparation: Option<execution::Preparation>,
    environment: environment::Environment,
    preferences: preferences::Preferences,
    branches: branches::Branches,

    service: Option<Runtime>,
    catalog: Catalog,
    sessions: HashMap<String, Session>,
    aliases: HashMap<String, String>,
    recovering: VecDeque<String>,
    restore_key: Option<String>,
    mesh: Value,
    mesh_sync: network::MeshSync,
    syncing: HashSet<String>,
    hosts: HashMap<String, Value>,
    network_epoch: u64,
    host: String,
    tick: u64,
    machines: Entity<Machines>,
    workspace: Entity<Workspace>,
    questions: Entity<Questions>,
    question: Option<(String, Value)>,
    /// Where that request was among the waiting ones.
    question_place: usize,
    /// A session opened to answer it. Its request takes the keyboard when it is
    /// there, which can be after connecting.
    reaching: Option<String>,
    search: Entity<InputState>,
    selected: usize,
    panel: Panel,
    /// Whether the sidebar shows, beside the page or over it.
    sidebar: bool,
    /// The sidebar opens over the page because there is no room beside it.
    compact: bool,
    drawer: dialog::Focus,
    width: f32,
    slide: Option<(Instant, f32)>,
    drawer_drag: Option<f32>,
    resizing: bool,
    held: Option<sidebar::Held>,
    rows: std::rc::Rc<sidebar::Rows>,
    progress: HashMap<String, overview::Progress>,
    numbers: overview::Numbers,
    expanded_waiting: HashSet<String>,
    show_hidden_workspaces: bool,
    transition: Instant,
    modal_start: Instant,
    notices: notices::Notices,
    /// Height that notices take above an open dialog, as last laid out.
    notice_inset: std::cell::Cell<f32>,
    dirty: bool,
    can_save: bool,
    search_sequence: u64,
    benchmarking: bool,
    reduced_motion: bool,
    management: management::Management,
    messages: messages::Messages,
    dispatch: dispatch::Dispatch,
    lifecycle: lifecycle::Lifecycle,
    unsent: unsent::Unsent,
}
impl Kernel {
    fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(bench::requested(), w, cx)
    }
    // Benchmarks and tests use no saved state and start no service.
    fn build(benchmarking: bool, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let machines = cx.new(|cx| Machines::new(w, cx));
        let workspace = cx.new(|cx| Workspace::new(w, cx));
        let questions = cx.new(|cx| Questions::new(w, cx));
        let search = cx.new(|cx| InputState::new(w, cx).placeholder("Search sessions…"));
        cx.subscribe(&search, |app, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if app.panel == Panel::Search {
                    let query = search.read(cx).value();
                    app.search_messages(&query, cx);
                }
                app.selected = 0;
                app.palette_scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify()
            }
        })
        .detach();
        cx.subscribe_in(&machines, w, |app, _, evt: &MachineEvent, w, cx| {
            app.machine_event(evt, w, cx)
        })
        .detach();
        cx.subscribe_in(&workspace, w, |app, _, evt: &WorkspaceEvent, w, cx| {
            app.workspace_event(evt, w, cx)
        })
        .detach();
        cx.subscribe_in(&questions, w, |app, _, answer: &Answer, _, cx| {
            app.answer(answer, cx)
        })
        .detach();
        cx.subscribe(&questions, |app, _, partial: &questions::Partial, _| {
            if let Some((key, event)) = &app.question
                && event["data"]["requestId"] == partial.request.as_str()
            {
                app.unsent
                    .keep_partial(key, &partial.request, partial.value.clone());
            }
        })
        .detach();
        cx.subscribe_in(&questions, w, |app, _, step: &Browse, w, cx| {
            app.browse_requests(step.0, w, cx)
        })
        .detach();
        let loaded = if benchmarking {
            Ok(Catalog::default())
        } else {
            storage_root().and_then(Catalog::load)
        };
        let unreadable = loaded.as_ref().err().cloned();
        shortcuts::init(cx.weak_entity(), w.window_handle(), cx);
        let mut app = Self {
            root: cx.focus_handle(),
            regions: view::Regions::new(cx),

            dialog: dialog::Focus::new(cx),
            palette_scroll: UniformListScrollHandle::new(),
            deleting: HashSet::new(),
            attention: Default::default(),
            audio: None,
            dock: Default::default(),
            editors: Default::default(),
            files: Default::default(),
            preparation: None,
            environment: Default::default(),
            preferences: Default::default(),
            branches: Default::default(),

            service: None,
            restore_key: loaded
                .as_ref()
                .ok()
                .and_then(|catalog| catalog.active.clone()),
            catalog: loaded.unwrap_or_default(),
            sessions: HashMap::new(),
            aliases: HashMap::new(),
            recovering: VecDeque::new(),
            mesh: Value::Null,
            mesh_sync: Default::default(),
            syncing: HashSet::new(),
            hosts: HashMap::new(),
            network_epoch: 0,
            host: String::new(),
            tick: 0,
            machines,
            workspace,
            questions,
            question: None,
            question_place: 0,
            reaching: None,
            search,
            selected: 0,
            panel: Panel::None,
            sidebar: !cfg!(mobile) && !benchmarking,
            compact: cfg!(mobile),
            drawer: dialog::Focus::new(cx),
            width: 320.,
            slide: None,
            drawer_drag: None,
            resizing: false,
            held: None,
            rows: sidebar::Rows::new(),
            progress: HashMap::new(),
            numbers: Default::default(),
            expanded_waiting: HashSet::new(),
            show_hidden_workspaces: false,
            transition: Instant::now(),
            modal_start: Instant::now(),
            can_save: unreadable.is_none() && !benchmarking,
            notices: Default::default(),
            notice_inset: Default::default(),
            dirty: false,
            search_sequence: 0,
            benchmarking,
            reduced_motion: cx.reduce_motion(),
            management: Default::default(),
            messages: Default::default(),
            dispatch: Default::default(),
            lifecycle: Default::default(),
            unsent: Default::default(),
        };
        app.catalog.settings.motion.apply(cx);
        if let Some(error) = unreadable {
            app.fail(
                None,
                "Could not read your saved sessions. Changes won’t be saved until this is fixed and Kernel is restarted.",
                &error,
            );
        }
        // The focused control can disappear with a step or a list row. Without
        // this, Tab and Escape would act on the page behind the dialog.
        cx.on_focus_lost(w, |app, w, cx| {
            if app.dialog_open() {
                w.focus(&app.dialog.handle, cx);
            } else if cfg!(desktop) && app.compact && app.sidebar {
                w.focus(&app.drawer.handle, cx);
            } else if app.review_page(w) {
                app.focus_review(w, cx);
            }
        })
        .detach();
        app.management.enabled = cfg!(desktop) && app.catalog.management_enabled;
        if !benchmarking {
            app.sidebar = cfg!(desktop) && !app.catalog.settings.sidebar_hidden;
            app.width = app.catalog.settings.sidebar_width.clamp(256., 520.);
            app.apply_theme(w, cx);
            // The user returns from the system settings to an active window.
            cx.observe_window_activation(w, |app, w, cx| {
                // The release of a held key goes to the next app.
                app.modifiers(w.modifiers(), w, cx);
                if w.is_window_active() {
                    app.catalog.settings.motion.apply(cx);
                    app.apply_text_size(cx);
                }
            })
            .detach();
            cx.observe_window_appearance(w, |app, w, cx| app.apply_theme(w, cx))
                .detach();
            let (service, rx) = Runtime::start();
            app.service = Some(service);
            app.open_unsent(cx);
            let kernel = cx.weak_entity();
            w.on_window_should_close(cx, move |w, cx| {
                kernel
                    .update(cx, |app, cx| app.may_quit(w, cx))
                    .unwrap_or(true)
            });
            let monitor = watchdog::Watchdog::start();
            let batches = monitor.clone();
            let backlog = rx.downgrade();
            cx.spawn_in(w, async move |this, cx| {
                while let Ok(first) = rx.recv().await {
                    let start = Instant::now();
                    batches.beat(rx.len(), None);
                    batches.activity("receive");
                    if this
                        .update_in(cx, |app, w, cx| {
                            app.receive(runtime::slice(first, &rx, start), w, cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                    batches.beat(rx.len(), Some(start.elapsed()));
                    // A ready recv() does not yield. Return to the platform loop
                    // even if producers continuously refill the queue.
                    cx.background_executor()
                        .timer(Duration::from_millis(1))
                        .await;
                }
            })
            .detach();
            cx.spawn_in(w, async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    if this
                        .update_in(cx, |app, w, cx| {
                            monitor.beat(backlog.upgrade().map_or(0, |rx| rx.len()), None);
                            monitor.activity("periodic_tick");
                            app.attention_tick(w, cx);
                            app.audio_tick(cx);
                            app.feedback_tick(cx);
                            app.lifecycle_tick(w, cx);
                            if app.tick % 4 == 0 {
                                monitor.activity("trim_inactive");
                                app.trim_inactive(cx);
                                monitor.activity("sample_progress");
                                app.sample_progress(cx);
                            }
                            monitor.activity("flush");
                            app.flush();
                            app.tick += 1;
                            // Discover an already-running desktop viewer promptly;
                            // return to the normal polling cadence once connected.
                            let starting = app.tick <= 12
                                && app.restore_key.is_some()
                                && app.session().is_none();
                            if app.tick % 8 == 0 || (starting && app.tick % 2 == 0) {
                                monitor.activity("refresh_mesh");
                                app.refresh_mesh()
                            }
                            monitor.activity("event_loop");
                            if app.tick == 12 {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
            cx.on_app_quit(|app, cx| {
                app.unsent.retry_now();
                app.save_unsent(cx);
                app.flush();
                let service = app.service.take();
                async move { drop(service) }
            })
            .detach();
            app.refresh_mesh();
            #[cfg(desktop)]
            app.recover();
        }
        app
    }
    fn active(&self) -> Option<&str> {
        self.catalog.active.as_deref()
    }
    fn current(&self) -> Option<&Entry> {
        self.catalog.get(self.active()?)
    }
    fn session(&self) -> Option<&Session> {
        self.sessions.get(self.active()?)
    }
    fn flush(&mut self) {
        if self.dirty
            && self.can_save
            && let Some(service) = &self.service
        {
            service.save(&self.catalog);
            self.dirty = false;
        }
    }
    fn call(
        &self,
        host: &str,
        command: &str,
        args: Value,
        done: impl FnOnce(&mut Self, Response, &mut Window, &mut Context<Self>) + Send + 'static,
    ) {
        if let Some(service) = &self.service {
            service.call(host.into(), command.into(), args, Box::new(done));
        }
    }
    fn focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // The composer is behind it.
        if self.review_page(w) {
            return self.focus_review(w, cx);
        }
        if let Some(views) = self.session().and_then(|s| s.views.as_ref()) {
            views.editor.update(cx, |ed, cx| ed.focus(w, cx));
        } else {
            self.workspace.update(cx, |p, cx| p.focus(w, cx));
        }
    }
    fn mount(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.catalog.get(key) else {
            return;
        };
        if self.sessions.entry(key.into()).or_default().views.is_none() {
            let editor = cx.new(|cx| Editor::new(w, cx));
            editor.update(cx, |ed, cx| {
                ed.seed_history(&self.catalog.history);
                ed.set_draft(entry.draft.clone(), w, cx);
            });
            let timeline = Timeline::for_session(key, "", cx);
            let id = key.to_owned();
            cx.subscribe_in(&editor, w, move |app, _, event: &EditorEvent, w, cx| {
                app.edit(&id, event, w, cx)
            })
            .detach();
            let id = key.to_owned();
            cx.subscribe_in(&timeline, w, move |app, _, event: &TimelineEvent, w, cx| {
                app.timeline_event(&id, event, w, cx)
            })
            .detach();
            self.sessions.get_mut(key).unwrap().views = Some(Views::new(editor, timeline, cx));
            self.restore_draft_files(key, cx);
        }
    }
    fn sync(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.settle(w, cx);
        cx.notify();
    }
    /// Bring the open session and pending work up to date without a redraw.
    fn settle(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.check_preparation(cx);
        self.poll_management(w, cx);
        self.advance_stops(w, cx);
        self.hold_open();
        let preview = self.sync_preview(w, cx);
        if let Some((key, _)) = &self.preferences.resume_picker
            && (self.active() != Some(key.as_str()) || self.panel != Panel::None)
        {
            self.preferences.resume_picker = None;
        }
        let mut question = None;
        if let Some(key) = self.catalog.active.clone()
            && let Some(session) = self.sessions.get(&key)
            && let Some(views) = &session.views
        {
            let state = &session.state;
            let missing = self
                .catalog
                .get(&key)
                .and_then(|entry| self.missing_history(entry, session));
            let gate = self
                .catalog
                .get(&key)
                .map(|entry| self.gate(entry, session))
                .unwrap_or_default();

            views.timeline.update(cx, |t, cx| {
                t.cwd = session.wire["harness"]["cwd"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                t.harness = workspace::harness_id(&session.wire["harness"]);
                t.agent = session.wire["info"]["title"]
                    .as_str()
                    .or_else(|| session.wire["info"]["name"].as_str())
                    .unwrap_or("the harness")
                    .to_owned();
                // The connection bar explains a lost session's last error.
                t.disconnected = !session.connected();
                let stopping = session.state.running && session.stopping.is_some();
                if std::mem::replace(&mut t.stopping, stopping) != stopping {
                    cx.notify();
                }
                t.missing = missing;
                t.file_search = editor::accepts(&session.wire, "fileSearch");
                if !preview {
                    t.sync(state, cx)
                }
            });
            let shown = self.question.as_ref().filter(|(k, _)| *k == key);
            let place = shown.map_or(0, |_| self.question_place);
            let place = questions::pick(&state.pending, shown.map(|(_, e)| e), place);
            // Only the owner answers a session that this user can just read.
            let reads = self.current().is_some_and(|e| self.read_only(e));
            let foreign = self.current().is_some_and(|e| self.foreign(&e.host));
            views.timeline.update(cx, |t, _| t.foreign = foreign);
            let asked = state.pending.get(place).filter(|_| !preview && !reads);
            views.editor.update(cx, |ed, cx| {
                self.sync_execution(ed, &key, preview, cx);
                let gate = gate.asking(asked, session);
                ed.sync(&session.wire, state, false, gate, cx)
            });
            if session.connected()
                && !self.preferences_blocked(&key)
                && let Some((_, query)) = self.preferences.resume_picker.take()
            {
                views
                    .editor
                    .update(cx, |ed, cx| ed.resume_model_picker(query, w, cx));
            }
            if session.connected()
                && !reads
                && let Some(event) = state.pending.get(place)
            {
                let shown = Some((key.clone(), event.clone()));
                self.question_place = place;
                let fresh = self.question != shown;
                question = shown;
                let machine = self.machine_name(&session.route);
                let request = event["data"]["requestId"].as_str().unwrap_or_default();
                let partial = self.unsent.partial(&key, request);
                self.questions.update(cx, |q, cx| {
                    q.show(
                        event,
                        &session.wire,
                        state,
                        place,
                        &machine,
                        partial,
                        fresh,
                        w,
                        cx,
                    )
                });
            }
        }
        // The last request went, and the keyboard was on it.
        let done = self.question.is_some()
            && question.is_none()
            && (self.panel == Panel::None || self.dock_child_active())
            && self.questions.read(cx).focused(w, cx);
        self.question = question;
        if done
            && cfg!(desktop)
            && let Some(editor) = self.composer()
        {
            let enter = std::mem::take(&mut self.questions.update(cx, |q, _| q.enter));
            editor.update(cx, |ed, cx| ed.resume(enter, w, cx));
        }
        self.reach_request(w, cx);
        self.reveal_message(w, cx);
    }
    /// Show another waiting request of this session. It has to settle like a new one.
    fn browse_requests(&mut self, by: isize, w: &mut Window, cx: &mut Context<Self>) {
        let Some((key, _)) = self.question.clone() else {
            return;
        };
        let pending = &self.sessions[&key].state.pending;
        if pending.len() < 2 {
            return;
        }
        let next = (self.question_place as isize + by).rem_euclid(pending.len() as isize);
        self.show_request(&key, next as usize, w, cx);
    }
    /// Put one of the waiting requests on screen.
    fn show_request(&mut self, key: &str, place: usize, w: &mut Window, cx: &mut Context<Self>) {
        let pending = self.sessions.get(key).map(|s| &s.state.pending);
        let Some(event) = pending.and_then(|p| p.get(place)).cloned() else {
            return;
        };
        self.question = Some((key.to_owned(), event));
        self.question_place = place;
        self.sync(w, cx);
    }
    /// Take the keyboard to the request, or on to the next one when it is there.
    fn go_to_request(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.question.is_none() {
            return;
        }
        if self.review_page(w) {
            self.close_environment(w, cx);
        }
        if self.questions.read(cx).focused(w, cx) {
            self.browse_requests(1, w, cx);
        } else {
            self.questions.update(cx, |q, cx| q.take_focus(w, cx));
        }
    }
    /// Finish opening a session that waits for an answer. A draft keeps the
    /// keyboard, so typing never turns into a decision.
    fn reach_request(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.reaching.take() else {
            return;
        };
        let Some(session) = self.sessions.get(&key) else {
            return;
        };
        let views = session.views.as_ref();
        if self.active() != Some(&key)
            || self.panel != Panel::None
            || views.is_some_and(|v| v.editor.read(cx).has_input(cx))
        {
            return;
        }
        if self.question.as_ref().is_some_and(|(k, _)| *k == key) {
            if self.review_page(w) {
                self.close_environment(w, cx);
            }
            self.questions.update(cx, |q, cx| q.take_focus(w, cx));
        } else if session.connecting {
            self.reaching = Some(key);
        }
    }
}
impl Drop for Kernel {
    fn drop(&mut self) {
        self.flush();
    }
}
fn main() {
    // Demo mode stops here for the list and never runs the backend's startup.
    if demo::init() || (!demo::active() && kernel_core::bootstrap()) {
        return;
    }
    #[cfg(not(target_os = "ios"))]
    if !demo::active() && !bench::requested() {
        kernel_core::adopt_data();
    }
    #[cfg(target_os = "ios")]
    let application = gpui_platform::application();
    #[cfg(not(target_os = "ios"))]
    let application = gpui_kit::application();
    application
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            // These leave the keyboard with the app that has it.
            let background = demo::background() || bench::measuring();
            cx.text_system()
                .add_fonts(vec![
                    // GPUI Kit probes desktop families at startup. On iOS, bundle
                    // GPUI's .ZedMono fallback so missing families can resolve.
                    #[cfg(target_os = "ios")]
                    include_bytes!("../fonts/lilex.ttf").as_slice().into(),
                    include_bytes!("../fonts/schibsted-grotesk.ttf")
                        .as_slice()
                        .into(),
                    // GPUI matches registered faces rather than instancing variable weights.
                    include_bytes!("../fonts/schibsted-grotesk-bold.ttf")
                        .as_slice()
                        .into(),
                    include_bytes!("../fonts/fragment-mono.ttf")
                        .as_slice()
                        .into(),
                ])
                .unwrap();
            gpui_kit::init(cx);
            attention::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            let theme = Theme::global_mut(cx);
            theme.font_family = SANS.into();
            theme.mono_font_family = MONO.into();
            #[cfg(target_os = "ios")]
            gpui_platform_ios::ios::set_status_bar_style(
                gpui_platform_ios::StatusBarContentStyle::Light,
            );
            #[cfg(not(target_os = "ios"))]
            let bounds = {
                let window = demo::window_size().unwrap_or(size(px(1280.), px(820.)));
                let mut bounds = Bounds::centered(None, window, cx);
                // AppKit rounds fractional edges outwards on odd-sized displays.
                bounds.origin.x = bounds.origin.x.floor();
                bounds.origin.y = bounds.origin.y.floor();
                bounds
            };
            gpui_kit::open_window(
                #[cfg(target_os = "ios")]
                WindowOptions::default(),
                #[cfg(not(target_os = "ios"))]
                WindowOptions {
                    kind: if bench::measuring() {
                        WindowKind::PopUp
                    } else {
                        WindowKind::Normal
                    },
                    // Windows without the keyboard get 30 frames a second otherwise.
                    inactive_frame_interval: WindowOptions::default()
                        .inactive_frame_interval
                        .filter(|_| !bench::measuring()),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    show: !demo::offscreen(),
                    focus: !background,
                    window_min_size: Some(demo::window_size().unwrap_or(size(px(680.), px(600.)))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Kernel".into()),
                        appears_transparent: true,
                        traffic_light_position: Some(point(px(9.), px(9.))),
                    }),
                    ..Default::default()
                },
                cx,
                |w, cx| {
                    let app = cx.new(|cx| Kernel::new(w, cx));
                    if app.read(cx).benchmarking {
                        bench::start(app.clone(), w, cx)
                    }
                    demo::start(app.clone(), w, cx);
                    app
                },
            )
            .detach_and_log_err(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            if !background {
                cx.activate(true);
            }
        });
}
