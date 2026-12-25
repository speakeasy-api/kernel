use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui_kit::component::{
    Sizable,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    tooltip::Tooltip,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read, path::PathBuf};

mod model_picker;

actions!(editor, [ToggleDefault]);

pub(super) fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("tab", ToggleDefault, Some("ModelDefaults"))]);
}

pub(super) enum EditorEvent {
    Send {
        text: String,
        blocks: Vec<Value>,
        steer: bool,
    },
    Draft(String),
    Execution(String),
    CancelPreparation,
    Prepare {
        uploads: Vec<(usize, PathBuf)>,
        text: String,
        blocks: Vec<Value>,
    },
    Cancel,
    Config {
        id: String,
        value: Value,
    },
    Search(String),
    Local(String),
    Error(String),
    Configuration(Option<String>),
    SaveProfile,
    DiscoverHarnesses(u64),
    SwitchHarness(Value, String),
    SaveDefault {
        id: String,
        value: Value,
    },
    DisableForce(&'static str),
}

impl EventEmitter<EditorEvent> for Editor {}

const MOBILE: bool = cfg!(mobile);
const MAX_FILES: usize = 8;
const MAX_FILE: usize = 10 * 1024 * 1024;
const MAX_TOTAL: usize = 2 * MAX_FILE;

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn category(v: &Value) -> &str {
    v["category"]
        .as_str()
        .unwrap_or_else(|| string(&v["configId"]))
}
fn config_id(v: &Value) -> &str {
    v["configId"].as_str().unwrap_or_else(|| string(&v["id"]))
}

fn choices(config: &Value) -> Vec<(&str, &Value)> {
    let mut choices = Vec::new();
    for item in list(&config["options"]) {
        if item["options"].is_array() {
            choices.extend(
                list(&item["options"])
                    .iter()
                    .map(|v| (string(&item["name"]), v)),
            );
        } else if item["value"].is_string() {
            choices.push(("", item));
        }
    }
    choices
}

fn toolbar_pickers(config: &[Value]) -> (Option<&Value>, Vec<&Value>) {
    let mut options = preferences::pickers(config);
    let model = options
        .iter()
        .position(|c| category(c) == "model" && c["type"] == "select")
        .map(|i| options.remove(i));
    options.sort_by_key(|c| c["type"] == "boolean");
    (model, options)
}

fn label(config: &Value) -> String {
    let current = &config["currentValue"];
    if current.is_boolean() {
        return string(&config["name"]).into();
    }
    choices(config)
        .into_iter()
        .find(|(_, v)| v["value"] == *current)
        .and_then(|(_, v)| v["name"].as_str())
        .or_else(|| current.as_str())
        .unwrap_or_else(|| string(&config["name"]))
        .to_owned()
}

pub(super) fn accepts(wire: &Value, kind: &str) -> bool {
    let caps = &wire["capabilities"]["session"];
    wire["features"][kind]
        .as_bool()
        .unwrap_or_else(|| match kind {
            "steer" => {
                caps["prompt"]["delivery"]["steer"].is_object()
                    || (list(&caps["inject"]["modes"]).iter().any(|m| m == "steer")
                        && list(&caps["inject"]["steerInStream"])
                            .iter()
                            .any(|m| m == "finish"))
            }
            "fileSearch" | "providerCommands" => wire["info"]["name"] == "kit",
            _ => caps["prompt"][kind].is_object(),
        })
}

pub(super) use kernel_core::file_uri;

#[derive(Clone)]
struct Attachment {
    key: String,
    name: String,
    size: usize,
    block: Value,
}

impl Attachment {
    fn media(
        key: String,
        name: String,
        mime: &str,
        bytes: &[u8],
        from_path: bool,
    ) -> Result<Self, String> {
        if bytes.len() > MAX_FILE {
            return Err("Files larger than 10 MiB cannot be attached.".into());
        }
        let kind = if mime.starts_with("image/") {
            "image"
        } else {
            "audio"
        };
        let mut block = json!({"type":kind, "mimeType":mime});
        block["data"] = STANDARD.encode(bytes).into();
        if kind == "image" && from_path {
            block["uri"] = file_uri(&key).into();
        }
        Ok(Self {
            key,
            name,
            size: bytes.len(),
            block,
        })
    }

    #[cfg(any(target_os = "ios", test))]
    fn import(
        name: String,
        mime: &str,
        bytes: &[u8],
        images: bool,
        audio: bool,
    ) -> Result<Self, String> {
        let mime = match mime {
            "image/png" | "image/jpeg" | "image/gif" | "image/webp" if images => mime,
            "audio/wav" | "audio/x-wav" if audio => "audio/wav",
            "audio/mpeg" | "audio/mp3" if audio => "audio/mpeg",
            "application/octet-stream" => {
                return Self::upload(Uuid::new_v4().to_string(), name, bytes);
            }
            _ => return Err(format!("Unsupported attachment: {name}")),
        };
        Self::media(Uuid::new_v4().to_string(), name, mime, bytes, false)
    }

    fn upload(key: String, name: String, bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_FILE {
            return Err("Files larger than 10 MiB cannot be attached.".into());
        }
        let block = json!({"type":"resource_link", "name":name, "data":STANDARD.encode(bytes)});
        Ok(Self {
            key,
            name,
            size: bytes.len(),
            block,
        })
    }

    fn read(path: PathBuf, image: bool, audio: bool, remote: bool) -> Result<Self, String> {
        let key = path
            .to_str()
            .ok_or("The file path is not valid UTF-8.")?
            .to_owned();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&key)
            .to_owned();
        let extension = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mime = match extension.as_str() {
            "png" if image => "image/png",
            "jpg" | "jpeg" if image => "image/jpeg",
            "gif" if image => "image/gif",
            "webp" if image => "image/webp",
            "mp3" if audio => "audio/mpeg",
            "wav" if audio => "audio/wav",
            _ if remote => "application/octet-stream",
            _ => {
                let block = json!({"type":"resource_link", "uri":file_uri(&key), "name":name});
                return Ok(Self {
                    key,
                    name,
                    size: 0,
                    block,
                });
            }
        };
        if !path.is_file() {
            return Err(format!("Cannot read {name}: select a regular file."));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("Cannot read {name}: {e}"))?;
        if mime == "application/octet-stream" {
            return Self::upload(key, name, &bytes);
        }
        Self::media(key, name, mime, &bytes, !remote)
    }
}

// Only paths from the local picker/drop handler can authorize a read. A
// restored link has a URI key, and @mentions are never in this list.
fn external_files(files: &[Attachment], cwd: &str, offset: usize) -> Vec<(usize, PathBuf)> {
    files
        .iter()
        .enumerate()
        .filter_map(|(i, file)| {
            let path = PathBuf::from(&file.key);
            (file.block["type"] == "resource_link"
                && path.is_absolute()
                && file.block["uri"] == file_uri(&file.key)
                && !path.starts_with(cwd))
            .then_some((offset + i, path))
        })
        .collect()
}

pub(super) fn load_uploads(
    mut blocks: Vec<Value>,
    uploads: Vec<(usize, PathBuf)>,
) -> Result<Vec<Value>, String> {
    for (index, path) in uploads {
        blocks[index] = Attachment::read(path, false, false, true)?.block;
    }
    let total: usize = blocks.iter().map(|b| decoded_size(&b["data"])).sum();
    if total > MAX_TOTAL {
        return Err("Attachments can total at most 20 MiB.".into());
    }
    Ok(blocks)
}

fn decoded_size(data: &Value) -> usize {
    let data = string(data);
    let padding = data.len() - data.trim_end_matches('=').len();
    (data.len() / 4 * 3).saturating_sub(padding)
}

fn blocks(text: &str, cwd: &str, mentions: &[String], files: Vec<Attachment>) -> Vec<Value> {
    let mut out = vec![];
    if !text.trim().is_empty() {
        out.push(json!({"type":"text", "text":text}));
    }
    if !cwd.is_empty() {
        for name in mentions {
            if text.contains(&format!("@{name}")) {
                let uri = file_uri(&format!("{}/{name}", cwd.trim_end_matches('/')));
                out.push(json!({"type":"resource_link", "name":name, "uri":uri}));
            }
        }
    }
    out.extend(files.into_iter().map(|a| a.block));
    out
}

// A rejected send must not consume even a whitespace-only edit, an IME
// composition, or an attachment the picker hasn't finished importing.
fn can_restore(text_len: usize, composing: bool, attachments: usize, pending: usize) -> bool {
    text_len == 0 && !composing && attachments == 0 && pending == 0
}

// Keep the original media blocks: a picker import or clipboard image may no
// longer exist on disk. Only cwd-relative @links should disappear on editing.
fn unpack_prompt(text: &str, cwd: &str, blocks: Vec<Value>) -> (Vec<String>, Vec<Attachment>) {
    let mut mentions = Vec::new();
    let mut files = Vec::new();
    for block in blocks {
        let kind = string(&block["type"]);
        if kind == "text" {
            continue;
        }
        let name = string(&block["name"]);
        let uri = string(&block["uri"]);
        if kind == "resource_link"
            && !cwd.is_empty()
            && !name.is_empty()
            && text.contains(&format!("@{name}"))
            && uri == file_uri(&format!("{}/{name}", cwd.trim_end_matches('/')))
            && !mentions.iter().any(|m| m == name)
        {
            mentions.push(name.to_owned());
            continue;
        }
        // STANDARD uses four characters per three bytes, with trailing padding.
        let size = decoded_size(&block["data"]);
        let index = files.len() + 1;
        let label = if !name.is_empty() {
            name.to_owned()
        } else if let Some((_, path)) = uri.rsplit_once('/') {
            path.to_owned()
        } else {
            format!("{kind} {index}")
        };
        files.push(Attachment {
            key: if uri.is_empty() {
                format!("restored:{index}")
            } else {
                uri.to_owned()
            },
            name: label,
            size,
            block,
        });
    }
    (mentions, files)
}

#[derive(Clone, PartialEq, Debug)]
enum Menu {
    Commands(String),
    Files(String),
    Config(String),
    Model,
    Execution,
    Profiles,
    Force,
}

fn trigger(text: &str, caret: usize, files: bool) -> Option<Menu> {
    if let Some(query) = text.strip_prefix('/')
        && !query.contains(char::is_whitespace)
    {
        return Some(Menu::Commands(query.into()));
    }
    if files {
        let token = text.get(..caret)?.rsplit(char::is_whitespace).next()?;
        let query = token.strip_prefix('@')?;
        if !query.contains('@') {
            return Some(Menu::Files(query.into()));
        }
    }
    None
}

#[derive(Clone)]
struct OptionRow {
    title: String,
    detail: String,
    value: Value,
    current: bool,
}

// The mobile stylesheet measures the viewport, while Configuration collapses
// according to the actual toolbar width (including on narrow desktop windows).
fn narrow_composer(w: &Window) -> bool {
    w.viewport_size().width <= px(760.)
}

fn touch_targets(w: &Window) -> bool {
    MOBILE || w.viewport_size().width < px(1024.)
}

fn visible_height(w: &Window) -> Pixels {
    let insets = w.insets().effective();
    (w.viewport_size().height - insets.top - insets.bottom).max(px(0.))
}

// Auto-grow accepts whole rows, so round down to keep the next line scrollable
// instead of pushing the toolbar underneath the keyboard.
fn prompt_rows(touch: bool, visible: Pixels) -> usize {
    let limit = if touch {
        (visible * 0.25).min(px(180.))
    } else {
        px(240.)
    };
    ((f32::from(limit) / 23.) as usize).max(2)
}

fn picker_height(w: &Window) -> Pixels {
    if narrow_composer(w) {
        (visible_height(w) * 0.58).min(px(440.))
    } else {
        (w.viewport_size().height * 0.6).min(px(440.))
    }
}

// The composer card establishes the containing block for suggestions and,
// below 761px, for toolbar menus. Span its border, not the text's padding.
fn above_card(popup: Div, gap: f32) -> Div {
    popup
        .absolute()
        .left(px(-1.))
        .right(px(-1.))
        .bottom(relative(1.))
        .mb(px(gap))
}

pub(super) fn composer_edge(w: &Window) -> Pixels {
    px(if narrow_composer(w) {
        8.
    } else if w.viewport_size().width < px(1024.) {
        20.
    } else {
        32.
    })
}

fn format_tokens(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        1000..10000 => format!("{:.1}k", count as f64 / 1000.),
        10000..1000000 => format!("{}k", (count + 500) / 1000),
        _ => format!("{:.1}M", count as f64 / 1_000_000.),
    }
}

fn usage_ring(fraction: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            for (amount, color) in [
                (1., EDGE),
                (fraction, if fraction > 0.85 { AMBER } else { MUTED }),
            ] {
                if amount == 0. {
                    continue;
                }
                let mut path = PathBuilder::stroke(px(2.));
                let center = bounds.center();
                path.move_to(center - point(px(0.), px(6.)));
                for step in 1..=48 {
                    let angle = std::f32::consts::TAU * amount * step as f32 / 48.;
                    path.line_to(center + point(px(6. * angle.sin()), px(-6. * angle.cos())));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgb(color));
                }
            }
        },
    )
    .size(px(16.))
    .flex_none()
}

fn usage_meter(usage: &Value) -> (String, Option<f32>) {
    let mut short = String::new();
    let mut fraction = None;
    if let (Some(used), Some(size)) = (
        usage["used"].as_u64(),
        usage["size"].as_u64().filter(|n| *n > 0),
    ) {
        fraction = Some((used as f32 / size as f32).min(1.));
        short = format!("{} / {}", format_tokens(used), format_tokens(size));
    } else if let Some(total) = usage["totalTokens"].as_u64() {
        short = format!("{} tokens", format_tokens(total));
    }
    if let Some(amount) = usage["cost"]["amount"].as_f64() {
        let cost = format!("{amount:.3} {}", string(&usage["cost"]["currency"]));
        if !short.is_empty() {
            short.push(' ');
        }
        short.push_str(&cost);
    }
    (short, fraction)
}

// Keep history per working directory, profiles per harness and both per host.
fn store() -> Result<rusqlite::Connection, String> {
    let dir = storage_root()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let db = rusqlite::Connection::open(dir.join("composer.sqlite")).map_err(|e| e.to_string())?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS composer(scope TEXT PRIMARY KEY, data TEXT NOT NULL)",
    )
    .map_err(|e| e.to_string())?;
    Ok(db)
}

fn load<T: serde::de::DeserializeOwned + Default>(scope: &str) -> T {
    storage_root()
        .ok()
        .and_then(|dir| {
            rusqlite::Connection::open_with_flags(
                dir.join("composer.sqlite"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()
        })
        .and_then(|db| {
            db.query_row("SELECT data FROM composer WHERE scope=?", [scope], |r| {
                r.get::<_, String>(0)
            })
            .ok()
        })
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save(scope: &str, data: &impl serde::Serialize) -> Result<(), String> {
    let text = serde_json::to_string(data).map_err(|e| e.to_string())?;
    store()?
        .execute(
            "INSERT OR REPLACE INTO composer VALUES (?,?)",
            [scope, &text],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

// Launch profiles are saved by Session preferences and managed by Workspace.
// Keep the inline picker on that same store, including legacy compact profiles.
fn matches_harness(saved: &Value, current: &Value, legacy: bool) -> bool {
    if !legacy && (saved["harnessId"].is_string() || current["harnessId"].is_string()) {
        return saved["harnessId"] == current["harnessId"];
    }
    saved["executable"] == current["executable"] && saved["args"] == current["args"]
}

fn profile_value<'a>(config: &Value, options: &'a [Value]) -> Option<&'a Value> {
    let saved = options
        .iter()
        .find(|o| o["configId"] == config_id(config))?;
    if saved["type"] != config["type"]
        || (saved["legacy"] != true && saved["category"] != config["category"])
    {
        return None;
    }
    let value = &saved["value"];
    match string(&config["type"]) {
        "boolean" if value.is_boolean() => Some(value),
        "select"
            if value.is_string()
                && (*value == config["currentValue"]
                    || choices(config).iter().any(|(_, v)| v["value"] == *value)) =>
        {
            Some(value)
        }
        _ => None,
    }
}

type History = BTreeMap<String, Vec<String>>;

fn web_history_key(wire: &Value) -> String {
    let cwd = string(&wire["harness"]["cwd"]);
    let host = string(&wire["host"]);
    if host.is_empty() {
        cwd.to_owned()
    } else {
        format!("mesh:{}:{host}:{cwd}", string(&wire["network"]))
    }
}

fn merge_history(newest: Vec<String>, older: Vec<String>) -> Vec<String> {
    let mut merged = Vec::new();
    for entry in newest.into_iter().chain(older) {
        if !entry.trim().is_empty() && !merged.contains(&entry) {
            merged.push(entry);
            if merged.len() == 100 {
                break;
            }
        }
    }
    merged
}

#[derive(Default, PartialEq)]
struct Execution {
    current: String,
    hosts: Vec<(String, String)>,
    selected: String,
    progress: Option<String>,
}

impl Execution {
    fn should_prepare(&self, local_command: bool, running: bool) -> bool {
        !local_command && !running && !self.hosts.is_empty() && self.selected != self.current
    }

    fn label(&self) -> &str {
        self.hosts
            .iter()
            .find(|(id, _)| id == &self.selected)
            .map(|(_, label)| label.as_str())
            .unwrap_or("Offline")
    }
}

pub(super) struct Editor {
    execution: Execution,
    input: Entity<TextareaState>,
    toolbar_width: Pixels,
    prompt_rows: usize,
    turn_clock: Option<(Instant, Task<()>)>,
    placeholder: String,
    force: Option<&'static str>,
    filter: Entity<InputState>,
    menu: Option<Menu>,
    preview: bool,
    model_picker: model_picker::ModelPicker,
    selected: usize,
    scroll: ScrollHandle,
    wire: Value,
    config: Vec<Value>,
    commands: Vec<Value>,
    usage: Value,
    running: bool,
    locked: bool,
    files: Vec<String>,
    search_delay: Option<Task<()>>,
    attachments: Vec<Attachment>,
    mentions: Vec<String>,
    generation: u64,
    pending: usize,
    web_history: History,
    history_key: String,
    history: Vec<String>,
    recall: usize,
    profiles: Vec<preferences::Profile>,
}

impl Editor {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        let prompt_rows = prompt_rows(touch_targets(w), visible_height(w));
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(2, prompt_rows)
                .submit_on_enter(!MOBILE)
                .placeholder("Ask anything")
        });
        let filter = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe_in(&input, w, |this, input, event: &InputEvent, w, cx| {
            match event {
                InputEvent::Change => {
                    this.recall = 0;
                    let state = input.read(cx);
                    let text = state.value();
                    let menu = trigger(&text, state.cursor(), accepts(&this.wire, "fileSearch"));
                    if this.menu != menu {
                        this.files.clear();
                        // Drop the old task when typing advances. Until the next
                        // request starts, ignore responses to the previous query.
                        this.search_delay = if matches!(menu, Some(Menu::Files(_))) {
                            Some(cx.spawn(async move |editor, cx| {
                                cx.background_executor()
                                    .timer(Duration::from_millis(100))
                                    .await;
                                let _ = editor.update(cx, |editor, cx| {
                                    editor.search_delay = None;
                                    if let Some(Menu::Files(query)) = &editor.menu {
                                        cx.emit(EditorEvent::Search(query.clone()));
                                    }
                                });
                            }))
                        } else {
                            None
                        };
                        this.menu = menu;
                        this.select(0);
                    }
                    cx.emit(EditorEvent::Draft(text.to_string()));
                }
                InputEvent::PressEnter {
                    shift: false,
                    secondary,
                } if !MOBILE || *secondary => this.submit(w, cx),
                _ => {}
            }
            cx.notify();
        })
        .detach();
        cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.select_initial(cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            execution: Execution::default(),
            input,
            toolbar_width: px(if MOBILE { 360. } else { 762. }),
            prompt_rows,
            turn_clock: None,
            placeholder: "Ask anything".into(),
            force: None,
            filter,
            menu: None,
            preview: false,
            model_picker: Default::default(),
            selected: 0,
            scroll: ScrollHandle::new(),
            wire: Value::Null,
            config: vec![],
            commands: vec![],
            usage: Value::Null,
            running: false,
            locked: true,
            files: vec![],
            search_delay: None,
            attachments: vec![],
            mentions: vec![],
            generation: 0,
            pending: 0,
            web_history: History::new(),
            history_key: String::new(),
            history: vec![],
            recall: 0,
            profiles: vec![],
        }
    }

    pub(super) fn set_execution(
        &mut self,
        current: String,
        hosts: Vec<(String, String)>,
        selected: String,
        progress: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let execution = Execution {
            current,
            hosts,
            selected,
            progress,
        };
        if execution == self.execution {
            return;
        }
        self.execution = execution;
        if self.menu == Some(Menu::Execution) {
            if self.execution.hosts.is_empty() || self.execution.progress.is_some() {
                self.menu = None;
            } else {
                self.select_initial(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn finish_preparation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value();
        self.remember(&text);
        self.execution.progress = None;
        self.set_draft(String::new(), w, cx);
        cx.emit(EditorEvent::Draft(String::new()));
    }

    pub(super) fn focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.execution.progress.is_some() {
            return;
        }
        self.input.update(cx, |s, cx| s.focus(w, cx));
    }

    fn reset(&mut self) {
        self.menu = None;
        self.attachments.clear();
        self.mentions.clear();
        self.files.clear();
        self.search_delay = None;
        self.generation += 1;
        self.pending = 0;
        self.recall = 0;
    }

    pub(super) fn set_draft(&mut self, text: String, w: &mut Window, cx: &mut Context<Self>) {
        self.reset();
        self.input.update(cx, |s, cx| {
            let end = text.len();
            s.set_value(text, w, cx);
            s.set_selected_range(end..end, cx);
        });
        cx.notify();
    }

    pub(super) fn restore_prompt(
        &mut self,
        text: String,
        blocks: Vec<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let input = self.input.read(cx);
        if !can_restore(
            input.text().len(),
            input.is_composing(),
            self.attachments.len(),
            self.pending,
        ) {
            return false;
        }
        let (mentions, files) = unpack_prompt(&text, string(&self.wire["harness"]["cwd"]), blocks);
        if text.is_empty() && files.is_empty() {
            return false;
        }
        self.set_draft(text, w, cx);
        self.mentions = mentions;
        self.attachments = files;
        true
    }

    pub(super) fn seed_history(&mut self, history: &History) {
        // The session wire (including host and cwd) arrives after mounting.
        self.web_history.clone_from(history);
    }

    fn refresh_history(&mut self) {
        self.history = merge_history(load(&self.history_key), std::mem::take(&mut self.history));
    }

    fn remember(&mut self, text: &str) {
        if !text.trim().is_empty() && !self.history_key.is_empty() {
            self.refresh_history();
            self.history.retain(|v| v != text);
            self.history.insert(0, text.to_owned());
            self.history.truncate(100);
            let _ = save(&self.history_key, &self.history);
        }
    }

    pub(super) fn choose_model(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.execution.progress.is_none() && !self.locked && !self.running {
            self.menu = None;
            self.show(Menu::Model, w, cx);
        }
    }

    pub(super) fn set_files(&mut self, mut files: Vec<String>, cx: &mut Context<Self>) {
        files.truncate(8);
        if self.search_delay.is_none()
            && matches!(self.menu, Some(Menu::Files(_)))
            && self.files != files
        {
            self.files = files;
            self.select(0);
            cx.notify();
        }
    }

    pub(super) fn sync(
        &mut self,
        wire: &Value,
        state: &Transcript,
        preview: bool,
        locked: bool,
        cx: &mut Context<Self>,
    ) {
        self.preview = preview;
        let config = state.config.as_slice();
        let commands = state.commands.as_slice();
        let usage = &state.usage;
        let running = !preview && state.running;
        let force = if preview {
            None
        } else {
            dock::force(&state.approvals, &wire["harness"])
        };
        if self.wire == *wire
            && self.force == force
            && self.config == config
            && self.commands == commands
            && self.usage == *usage
            && self.running == running
            && self.locked == locked
        {
            return;
        }
        if self.wire != *wire {
            if self.execution.progress.is_none()
                && self.wire["sessionId"].is_string()
                && self.wire["sessionId"] != wire["sessionId"]
            {
                self.reset();
            }
            let history_key = json!([
                "history",
                wire["network"],
                wire["host"],
                wire["harness"]["cwd"]
            ])
            .to_string();
            if history_key != self.history_key {
                self.history.clear();
                if wire["harness"]["cwd"].is_string() {
                    self.history = std::mem::take(&mut self.web_history)
                        .remove(&web_history_key(wire))
                        .unwrap_or_default();
                }
                self.history_key = history_key;
                self.recall = 0;
            }
            if self.wire["harness"] != wire["harness"]
                || self.wire["network"] != wire["network"]
                || self.wire["host"] != wire["host"]
            {
                self.profiles.clear();
                self.model_picker.reset();
            }
            self.wire = wire.clone();
        }
        if self.config != config {
            self.config = config.to_vec();
        }
        if self.commands != commands {
            self.commands = commands.to_vec();
        }
        if self.force != force && self.menu == Some(Menu::Force) {
            self.menu = None;
        }
        self.force = force;
        self.usage = usage.clone();
        if self.running != running {
            self.turn_clock = running.then(|| {
                let start = state.started.unwrap_or_else(Instant::now);
                let task = cx.spawn(async move |editor, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        if editor.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                });
                (start, task)
            });
        }
        self.running = running;
        self.locked = locked;
        cx.notify();
    }

    fn select(&mut self, index: usize) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
    }

    fn select_initial(&mut self, cx: &App) {
        let selected = if self.menu == Some(Menu::Execution)
            || (matches!(self.menu, Some(Menu::Config(_) | Menu::Model))
                && self.filter.read(cx).value().trim().is_empty())
        {
            self.options(cx).iter().position(|o| o.current).unwrap_or(0)
        } else {
            0
        };
        self.select(selected);
    }

    fn show(&mut self, menu: Menu, w: &mut Window, cx: &mut Context<Self>) {
        self.select(0);
        if self.menu.as_ref() == Some(&menu) {
            self.menu = None;
            self.focus(w, cx);
        } else {
            let search = matches!(menu, Menu::Config(_) | Menu::Profiles | Menu::Model);
            let placeholder = if menu == Menu::Profiles {
                match preferences::load_profiles(
                    string(&self.wire["network"]),
                    string(&self.wire["host"]),
                ) {
                    Ok(mut profiles) => {
                        profiles.retain(|p| {
                            matches_harness(
                                &p.harness,
                                &self.wire["harness"],
                                p.options.iter().any(|o| o["legacy"] == true),
                            )
                        });
                        self.profiles = profiles;
                    }
                    Err(error) => {
                        cx.emit(EditorEvent::Error(error));
                        return;
                    }
                }
                "Filter profiles…"
            } else if menu == Menu::Model {
                self.discover_harnesses(cx);
                "Search models and harnesses"
            } else {
                "Filter options…"
            };
            self.menu = Some(menu);
            if search {
                self.filter.update(cx, |s, cx| {
                    s.set_placeholder(placeholder, w, cx);
                    s.set_value("", w, cx);
                    s.focus(w, cx);
                });
            } else {
                self.focus(w, cx);
            }
            self.select_initial(cx);
        }
        cx.notify();
    }

    fn local_commands(&self) -> Vec<(&'static str, &'static str)> {
        let mut local = vec![
            ("new", "Start a new session"),
            ("sessions", "Browse sessions"),
            ("close", "Close this session"),
        ];
        let caps = &self.wire["capabilities"]["session"];
        if caps["resume"].is_object() || self.wire["features"]["resume"] == true {
            local.push(("resume", "Resume a session by ID"));
        }
        if self.config.iter().any(|v| category(v) == "model") {
            local.push(("model", "Choose a model"));
        }
        if self.config.iter().any(|v| category(v) == "thought_level") {
            local.push(("effort", "Set the reasoning effort"));
        }
        if accepts(&self.wire, "providerCommands") {
            local.extend([
                ("usage", "Show provider usage and quota"),
                ("login", "Sign in to a provider"),
            ]);
        }
        if self.wire["info"]["name"] == "kit" || caps["subagents"].is_object() {
            local.push(("agents", "Show the agent roster"));
        }
        local
    }

    fn options(&self, cx: &App) -> Vec<OptionRow> {
        let mut out = Vec::new();
        match &self.menu {
            Some(Menu::Commands(query)) => {
                let local = self.local_commands();
                for (name, detail) in local.iter().copied().chain(
                    self.commands
                        .iter()
                        .map(|c| (string(&c["name"]), string(&c["description"]))),
                ) {
                    if name.starts_with(query) && !out.iter().any(|o: &OptionRow| o.value == name) {
                        out.push(OptionRow {
                            title: format!("/{name}"),
                            detail: detail.into(),
                            value: name.into(),
                            current: false,
                        });
                        if out.len() == 12 {
                            break;
                        }
                    }
                }
            }
            Some(Menu::Files(_)) => {
                out.extend(self.files.iter().map(|path| OptionRow {
                    title: format!("@{path}"),
                    detail: String::new(),
                    value: path.as_str().into(),
                    current: false,
                }));
            }
            Some(Menu::Execution) => {
                out.extend(self.execution.hosts.iter().map(|(id, label)| OptionRow {
                    title: label.clone(),
                    detail: if id == &self.execution.current {
                        "Workspace host".into()
                    } else {
                        String::new()
                    },
                    value: id.as_str().into(),
                    current: *id == self.execution.selected,
                }));
            }
            Some(Menu::Model) => return self.model_options(cx),
            Some(Menu::Config(id)) => {
                let query = self.filter.read(cx).value().trim().to_lowercase();
                if let Some(c) = self.config.iter().find(|c| config_id(c) == id) {
                    for (group, v) in choices(c) {
                        let title = string(&v["name"]);
                        let detail = if group.is_empty() {
                            string(&v["description"])
                        } else {
                            group
                        };
                        if query.is_empty()
                            || [group, title, string(&v["value"]), detail]
                                .join(" ")
                                .to_lowercase()
                                .contains(&query)
                        {
                            out.push(OptionRow {
                                title: title.into(),
                                detail: detail.into(),
                                value: v["value"].clone(),
                                current: c["currentValue"] == v["value"],
                            });
                        }
                    }
                }
            }
            Some(Menu::Profiles) => {
                let query = self.filter.read(cx).value().trim().to_lowercase();
                for (index, profile) in self.profiles.iter().enumerate() {
                    if !profile.name.to_lowercase().contains(&query) {
                        continue;
                    }
                    let values: Vec<_> = self
                        .config
                        .iter()
                        .filter_map(|c| profile_value(c, &profile.options).map(|v| (c, v)))
                        .collect();
                    if values.is_empty() {
                        continue;
                    }
                    out.push(OptionRow {
                        title: profile.name.clone(),
                        detail: "Apply".into(),
                        value: index.into(),
                        current: values.iter().all(|(c, v)| c["currentValue"] == **v),
                    });
                }
            }
            _ => {}
        }
        out
    }

    fn can_set(&self, c: &Value) -> bool {
        !self.locked && (!self.running || category(c) == "mode")
    }

    fn choose(&mut self, item: OptionRow, w: &mut Window, cx: &mut Context<Self>) {
        let menu = self.menu.take();
        match menu {
            Some(Menu::Commands(_) | Menu::Files(_)) => {
                let state = self.input.read(cx);
                let end = state.cursor();
                let text = state.value();
                if trigger(&text, end, true) != menu {
                    cx.notify();
                    return;
                }
                let range = if let Some(Menu::Files(query)) = menu {
                    let name = string(&item.value).to_owned();
                    if !self.mentions.contains(&name) {
                        self.mentions.push(name);
                    }
                    end - query.len() - 1..end
                } else {
                    0..text.len()
                };
                self.input.update(cx, |s, cx| {
                    s.set_selected_range(range, cx);
                    s.replace(format!("{} ", item.title), w, cx);
                });
            }
            Some(Menu::Execution) => {
                let id = string(&item.value);
                if self.execution.hosts.iter().any(|(host, _)| host == id) {
                    cx.emit(EditorEvent::Execution(id.to_owned()));
                }
            }
            Some(Menu::Model) => self.choose_model_option(item, cx),
            Some(Menu::Config(id)) => {
                if !item.current
                    && self
                        .config
                        .iter()
                        .any(|c| config_id(c) == id && self.can_set(c))
                {
                    cx.emit(EditorEvent::Config {
                        id,
                        value: item.value,
                    });
                }
            }
            Some(Menu::Profiles) if !self.locked && !self.running => {
                if let Some(profile) = item
                    .value
                    .as_u64()
                    .and_then(|index| self.profiles.get(index as usize))
                {
                    for c in &self.config {
                        if let Some(value) = profile_value(c, &profile.options)
                            && *value != c["currentValue"]
                        {
                            cx.emit(EditorEvent::Config {
                                id: config_id(c).to_owned(),
                                value: value.clone(),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
        self.focus(w, cx);
        cx.notify();
    }

    fn attach(&mut self, result: Result<Attachment, String>, cx: &mut Context<Self>) {
        match result {
            Err(e) => cx.emit(EditorEvent::Error(e)),
            Ok(a) if self.attachments.iter().any(|old| old.key == a.key) => return,
            Ok(_) if self.attachments.len() >= MAX_FILES => cx.emit(EditorEvent::Error(
                "At most 8 attachments can be pending.".into(),
            )),
            Ok(a)
                if self.attachments.iter().map(|old| old.size).sum::<usize>() + a.size
                    > MAX_TOTAL =>
            {
                cx.emit(EditorEvent::Error(
                    "Attachments can total at most 20 MiB.".into(),
                ))
            }
            Ok(a) => self.attachments.push(a),
        }
        cx.notify();
    }

    fn paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let image = accepts(&self.wire, "image");
        let audio = accepts(&self.wire, "audio");
        let remote =
            MOBILE || self.wire["remote"] == true || !string(&self.wire["host"]).is_empty();
        let generation = self.generation;
        let available = MAX_FILES.saturating_sub(self.attachments.len() + self.pending);
        if paths.len() > available {
            cx.emit(EditorEvent::Error(
                "At most 8 attachments can be pending.".into(),
            ));
            return;
        }
        let paths = paths.to_vec();
        self.pending += paths.len();
        cx.notify();
        cx.spawn(async move |this, cx| {
            for path in paths {
                let result = cx
                    .background_executor()
                    .spawn(async move { Attachment::read(path, image, audio, remote) })
                    .await;
                let current = this.update(cx, |editor, cx| {
                    if editor.generation != generation {
                        return false;
                    }
                    editor.pending -= 1;
                    editor.attach(result, cx);
                    cx.notify();
                    true
                });
                if !current.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    #[cfg(target_os = "ios")]
    fn picker(&mut self, cx: &mut Context<Self>) {
        if self.pending != 0 || self.locked {
            return;
        }
        let generation = self.generation;
        let images = accepts(&self.wire, "image");
        let audio = accepts(&self.wire, "audio");
        let remaining = MAX_FILES.saturating_sub(self.attachments.len());
        self.pending += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let picked = ios::attach(images, audio, remaining).await;
            let result = cx
                .background_executor()
                .spawn(async move {
                    picked?
                        .into_iter()
                        .map(|file| {
                            Attachment::import(file.name, &file.mime, &file.bytes, images, audio)
                        })
                        .collect::<Result<Vec<_>, String>>()
                })
                .await;
            let _ = this.update(cx, |editor, cx| {
                if editor.generation != generation {
                    return;
                }
                editor.pending -= 1;
                match result {
                    Ok(files) => {
                        for file in files {
                            editor.attach(Ok(file), cx);
                        }
                    }
                    Err(e) => cx.emit(EditorEvent::Error(e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(not(target_os = "ios"))]
    fn picker(&self, cx: &mut Context<Self>) {
        let generation = self.generation;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = picker.await {
                let _ = this.update(cx, |editor, cx| {
                    if editor.generation != generation {
                        return;
                    }
                    match result {
                        Ok(Some(paths)) => editor.paths(&paths, cx),
                        Err(e) => cx.emit(EditorEvent::Error(e.to_string())),
                        _ => {}
                    }
                });
            }
        })
        .detach();
    }

    fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let mut handled = false;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => self.paths(paths.paths(), cx),
                ClipboardEntry::Image(image) => {
                    if !accepts(&self.wire, "image") {
                        cx.emit(EditorEvent::Error(
                            "This agent does not accept image attachments.".into(),
                        ));
                        return true;
                    }
                    let mime = match image.format() {
                        ImageFormat::Png => "image/png",
                        ImageFormat::Jpeg => "image/jpeg",
                        ImageFormat::Webp => "image/webp",
                        ImageFormat::Gif => "image/gif",
                        _ => {
                            cx.emit(EditorEvent::Error(
                                "Paste a PNG, JPEG, WebP or GIF image.".into(),
                            ));
                            return true;
                        }
                    };
                    let name = format!("Pasted image.{}", &mime[6..]);
                    self.attach(
                        Attachment::media(
                            uuid::Uuid::new_v4().to_string(),
                            name,
                            mime,
                            image.bytes(),
                            false,
                        ),
                        cx,
                    );
                }
                _ => continue,
            }
            handled = true;
        }
        handled
    }

    fn submit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.locked || self.pending > 0 || self.execution.progress.is_some() {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() && self.attachments.is_empty() {
            return;
        }
        let token = text
            .split_whitespace()
            .next()
            .and_then(|s| s.strip_prefix('/'))
            .unwrap_or_default();
        let local = self.attachments.is_empty()
            && self.local_commands().iter().any(|(name, _)| *name == token)
            && (token != "agents" || text.trim() == "/agents");
        if self.running
            && !(local && token == "usage")
            && (local || self.commands.iter().any(|c| c["name"] == token))
        {
            cx.emit(EditorEvent::Error(format!(
                "/{token} is available when the session is idle."
            )));
            return;
        }
        self.menu = None;
        if local && matches!(token, "model" | "effort") {
            let kind = if token == "model" {
                "model"
            } else {
                "thought_level"
            };
            let Some(option) = self.config.iter().find(|c| category(c) == kind) else {
                return;
            };
            let id = config_id(option).to_owned();
            let argument = text
                .trim()
                .split_once(char::is_whitespace)
                .map(|(_, v)| v.trim())
                .unwrap_or_default();
            let pick = if token == "effort" && !argument.is_empty() {
                let Some((_, item)) = choices(option).into_iter().find(|(_, v)| {
                    v["value"] == argument || string(&v["name"]).eq_ignore_ascii_case(argument)
                }) else {
                    cx.emit(EditorEvent::Error(format!(
                        "Unknown reasoning effort: {argument}"
                    )));
                    return;
                };
                Some(item["value"].clone())
            } else {
                None
            };
            self.remember(&text);
            self.set_draft(String::new(), w, cx);
            cx.emit(EditorEvent::Draft(String::new()));
            if let Some(value) = pick {
                cx.emit(EditorEvent::Config { id, value });
            } else if kind != "model" && self.toolbar_width <= px(740.) {
                cx.emit(EditorEvent::Configuration(Some(id)));
            } else {
                self.show(
                    if kind == "model" {
                        Menu::Model
                    } else {
                        Menu::Config(id)
                    },
                    w,
                    cx,
                );
            }
            return;
        }
        // Keep the editor intact until the destination is ready. A cancelled or
        // failed preparation needs no reconstruction of mentions or attachments.
        let preparing = self.execution.should_prepare(local, self.running);
        if !preparing {
            self.remember(&text);
        }
        let event = if local {
            let line = text.trim().replacen(char::is_whitespace, " ", 1);
            EditorEvent::Local(line)
        } else {
            let blocks = blocks(
                &text,
                string(&self.wire["harness"]["cwd"]),
                &self.mentions,
                if preparing {
                    self.attachments.clone()
                } else {
                    std::mem::take(&mut self.attachments)
                },
            );
            if preparing {
                let uploads = external_files(
                    &self.attachments,
                    string(&self.wire["harness"]["cwd"]),
                    blocks.len() - self.attachments.len(),
                );
                EditorEvent::Prepare {
                    text,
                    blocks,
                    uploads,
                }
            } else {
                EditorEvent::Send {
                    text,
                    blocks,
                    steer: self.running,
                }
            }
        };
        if preparing {
            self.execution.progress = Some("Checking machines…".into());
            w.blur(cx);
            cx.emit(event);
            cx.notify();
            return;
        }
        self.set_draft(String::new(), w, cx);
        cx.emit(EditorEvent::Draft(String::new()));
        cx.emit(event);
        self.focus(w, cx);
    }

    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let mods = e.keystroke.modifiers;
        let key = e.keystroke.key.as_str();
        let filter = self.filter.read(cx);
        let searching = filter.focus_handle(cx).is_focused(w);
        let input = self.input.read(cx);
        if key == "up" && self.menu.is_none() && self.recall == 0 && input.text().len() == 0 {
            self.refresh_history();
        }
        if (searching && filter.is_composing())
            || (!searching && (!input.focus_handle(cx).is_focused(w) || input.is_composing()))
        {
            return;
        }
        let ctrl = mods.control && !mods.platform;
        let menu_key = matches!(key, "escape" | "up" | "down" | "enter" | "tab");
        let menu_options =
            (self.menu.is_some() && menu_key && !(key == "enter" && (mods.shift || mods.alt)))
                .then(|| self.options(cx));
        if let Some(options) = menu_options
            && (searching || matches!(self.menu, Some(Menu::Force)) || !options.is_empty())
        {
            let n = options.len();
            match key {
                "escape" => {
                    self.menu = None;
                    self.focus(w, cx);
                }
                "tab" if self.menu == Some(Menu::Model) => {
                    if mods.shift || !self.can_save_model() {
                        return;
                    }
                    if !e.is_held {
                        self.model_picker.save = !self.model_picker.save;
                    }
                }
                "up" | "down" if n > 0 && searching => {
                    self.select(if key == "up" {
                        self.selected.saturating_sub(1)
                    } else {
                        (self.selected + 1).min(n - 1)
                    });
                }
                "up" | "down" if n > 0 => {
                    self.select((self.selected + if key == "down" { 1 } else { n - 1 }) % n)
                }
                "enter" | "tab"
                    if !mods.shift
                        && !mods.alt
                        && n > 0
                        && (searching
                            || key == "tab"
                            || !MOBILE
                            || mods.platform
                            || mods.control) =>
                {
                    if !e.is_held {
                        self.choose(options[self.selected % n].clone(), w, cx);
                    }
                }
                _ => return,
            }
        } else if searching {
            return;
        } else if self.running
            && (key == "escape" || (ctrl && key == "c" && input.selected_range().is_empty()))
        {
            cx.emit(EditorEvent::Cancel);
        } else if ctrl && key == "c" && input.selected_range().is_empty() {
            let text = input.value();
            self.remember(&text);
            self.set_draft(String::new(), w, cx);
            cx.emit(EditorEvent::Draft(String::new()));
        } else if ctrl && matches!(key, "u" | "w") {
            self.input.update(cx, |s, cx| {
                let range = s.selected_range();
                let text = s.value();
                let before = &text[..range.start];
                let start = if key == "u" {
                    before.rfind('\n').map_or(0, |i| i + 1)
                } else {
                    before
                        .trim_end()
                        .trim_end_matches(|c: char| !c.is_whitespace())
                        .len()
                };
                s.set_selected_range(start..range.end, cx);
                s.replace("", w, cx);
            });
        } else if key == "enter" && (mods.alt || mods.shift) {
            self.input.update(cx, |s, cx| s.replace("\n", w, cx));
        } else if key == "enter" && (!MOBILE || mods.platform || mods.control) {
            if !e.is_held {
                self.submit(w, cx);
            }
        } else if matches!(key, "up" | "down")
            && !mods.shift
            && input.selected_range() == (0..0)
            && (input.text().len() == 0 || self.recall > 0)
            && ((key == "up" && !self.history.is_empty()) || (key == "down" && self.recall > 0))
        {
            self.recall = if key == "up" {
                (self.recall + 1).min(self.history.len())
            } else {
                self.recall - 1
            };
            let text = self
                .recall
                .checked_sub(1)
                .and_then(|i| self.history.get(i))
                .cloned()
                .unwrap_or_default();
            self.input
                .update(cx, |s, cx| s.set_value(text.clone(), w, cx));
            cx.emit(EditorEvent::Draft(text));
        } else {
            return;
        }
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn popup(&self, w: &Window, cx: &Context<Self>) -> Option<Div> {
        let menu = self.menu.as_ref()?;
        if *menu == Menu::Model {
            return Some(self.model_menu(w, cx));
        }
        if *menu == Menu::Force {
            let scope = self.force?;
            let label = match scope {
                "global" => "All sessions on this host".to_owned(),
                "harness" => format!(
                    "All {} sessions",
                    workspace::harness_name(&self.wire["harness"])
                ),
                _ => "This session".to_owned(),
            };
            return Some(
                col()
                    .when_else(
                        narrow_composer(w),
                        |panel| above_card(panel, 4.).max_h(picker_height(w)),
                        |panel| {
                            panel
                                .absolute()
                                .bottom(relative(1.))
                                .right_0()
                                .mb(px(6.))
                                .w(px(220.))
                        },
                    )
                    .occlude()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(EDGE))
                    .shadow_lg()
                    .p(px(12.))
                    .gap(px(10.))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    .child(mono().text_color(rgb(AMBER)).child("FORCE APPROVE ALL"))
                    .child(label)
                    .child(
                        row()
                            .id("disable-force")
                            .justify_center()
                            .min_h(px(if MOBILE { 44. } else { 28. }))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(HOVER)))
                            .child("Turn off")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.menu = None;
                                this.focus(w, cx);
                                cx.emit(EditorEvent::DisableForce(scope));
                                cx.notify();
                            })),
                    ),
            );
        }
        let options = self.options(cx);
        if options.is_empty() && matches!(menu, Menu::Files(_) | Menu::Commands(_)) {
            return None;
        }
        let manage = match menu {
            Menu::Profiles => Some("Save profile…"),
            _ => None,
        };
        let heading = match menu {
            Menu::Files(_) => "Files",
            Menu::Commands(_) => "Commands",
            Menu::Model => unreachable!(),
            Menu::Execution => "Run on",
            Menu::Force => "Force approve all",
            Menu::Profiles => "Apply a profile",
            Menu::Config(id) => self
                .config
                .iter()
                .find(|c| config_id(c) == id)
                .map(|c| string(&c["name"]))
                .unwrap_or("Settings"),
        };
        let suggestions = matches!(menu, Menu::Files(_) | Menu::Commands(_));
        let popup = if suggestions {
            above_card(col(), 0.)
        } else if narrow_composer(w) {
            above_card(col(), 4.).max_h(picker_height(w))
        } else {
            col()
                .absolute()
                .bottom(relative(1.))
                .mb(px(6.))
                .w_full()
                .max_w(px(440.))
                .when(matches!(menu, Menu::Profiles), |s| s.right_0())
        };
        let max_height = if suggestions {
            if touch_targets(w) {
                (visible_height(w) * 0.42).min(px(320.))
            } else {
                px(320.)
            }
        } else {
            picker_height(w)
        };
        Some(
            popup
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(EDGE))
                .when_else(
                    suggestions,
                    |s| s.border_b_0(),
                    |s| {
                        s.shadow_lg().p(px(5.)).child(
                            mono()
                                .p(px(7.))
                                .text_color(rgb(MUTED))
                                .child(heading.to_owned()),
                        )
                    },
                )
                .when(matches!(menu, Menu::Config(_) | Menu::Profiles), |s| {
                    s.child(
                        Input::new(&self.filter)
                            .appearance(false)
                            .bordered(false)
                            .text_size(px(14.)),
                    )
                })
                .when_some(manage, |s, action| {
                    s.child(
                        row()
                            .id("session-settings")
                            .p(px(7.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(HOVER)))
                            .child(action)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.menu = None;
                                cx.emit(EditorEvent::SaveProfile);
                                cx.notify();
                            })),
                    )
                })
                .when(options.is_empty() && matches!(menu, Menu::Profiles), |s| {
                    s.child(mono().p(px(8.)).child("No matching profiles."))
                })
                .when(options.is_empty() && matches!(menu, Menu::Config(_)), |s| {
                    s.child(mono().p(px(8.)).child("No matching options"))
                })
                .child(
                    col()
                        .id("editor-options")
                        .min_h_0()
                        .max_h(max_height)
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(options.into_iter().enumerate().map(|(i, item)| {
                            row()
                                .id(("editor-option", i))
                                .flex_none()
                                .h(px(if touch_targets(w) { 44. } else { 32. }))
                                .px(px(if suggestions { 14. } else { 8. }))
                                .gap(px(if suggestions { 16. } else { 8. }))
                                .when(suggestions && i > 0, |row| {
                                    row.border_t_1().border_color(rgb(LINE))
                                })
                                .cursor_pointer()
                                .when(i == self.selected, |s| s.bg(rgb(EDGE)))
                                .hover(|s| s.bg(rgb(HOVER)))
                                .child(
                                    mono()
                                        .text_size(px(12.5))
                                        .min_w_0()
                                        .truncate()
                                        .text_color(rgb(TX))
                                        .child(item.title.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .truncate()
                                        .when(!suggestions, |s| s.text_right())
                                        .text_color(rgb(if suggestions { DIM } else { MUTED }))
                                        .child(item.detail.clone()),
                                )
                                .when(item.current, |s| s.child(icon("check", 14., GREEN)))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.choose(item.clone(), w, cx)
                                }))
                        })),
                ),
        )
    }

    fn toolbar(&self, w: &Window, cx: &Context<Self>) -> Div {
        let width = self.toolbar_width;
        let compact = width <= px(740.);
        let narrow = narrow_composer(w);
        let (model, settings) = toolbar_pickers(&self.config);
        let has_settings = model.is_some() || !settings.is_empty();
        let has_profiles = has_settings && !compact && !self.locked;
        let model_name = model
            .map(label)
            .unwrap_or_else(|| workspace::harness_name(&self.wire["harness"]).to_owned());
        let can_switch = !self.locked
            && !self.running
            && (model.is_some() || (!self.preview && self.attachments.is_empty()));
        let (usage, fraction) = usage_meter(&self.usage);
        let meter_padding = px(if narrow || width <= px(440.) { 3. } else { 8. });
        let caret = || mono().mt(px(-4.)).text_color(rgb(DIM)).child("⌄");
        let has_input = !self.input.read(cx).text().chars().all(char::is_whitespace)
            || !self.attachments.is_empty();
        let ready = !self.locked && self.pending == 0 && has_input;
        let size = px(if touch_targets(w) { 42. } else { 28. });
        let tool = |name: &'static str| {
            row()
                .id(name)
                .size(size)
                .flex_none()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(HOVER)))
        };
        row()
            .w_full()
            .mt(px(if narrow { 4. } else { 8. }))
            .gap(px(2.))
            .when(!MOBILE || cfg!(target_os = "ios"), |s| {
                s.child(
                    tool("attach")
                        .child(icon("plus", 16., MUTED))
                        .on_click(cx.listener(|this, _, _, cx| this.picker(cx))),
                )
            })
            .when(!self.execution.hosts.is_empty(), |bar| {
                let show_label = width > px(410.);
                let label = self.execution.label().to_owned();
                let remote = self.execution.selected != self.execution.current;
                let tooltip = format!("Run on {label}");
                bar.child(
                    row()
                        .id("execution-machine")
                        .flex_none()
                        .h(size)
                        .min_w(size)
                        .px(px(if narrow { 4. } else { 8. }))
                        .justify_center()
                        .gap(px(5.))
                        .border_1()
                        .border_color(transparent_black())
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(EDGE)))
                        .tooltip(move |w, cx| Tooltip::new(tooltip.clone()).build(w, cx))
                        .child(icon("monitor", 15., if remote { GREEN } else { MUTED }))
                        .when(show_label, |s| {
                            s.child(
                                mono()
                                    .max_w(px(if compact { 90. } else { 130. }))
                                    .truncate()
                                    .text_color(rgb(TX))
                                    .child(label),
                            )
                        })
                        .child(caret())
                        .on_click(cx.listener(|this, _, w, cx| this.show(Menu::Execution, w, cx))),
                )
            })
            .when(!model_name.is_empty(), |bar| {
                let trigger = row()
                    .id("harness-model")
                    .min_w_0()
                    .max_w(px(260.))
                    .h(size)
                    .px(px(if narrow { 4. } else { 8. }))
                    .border_1()
                    .border_color(transparent_black())
                    .gap(px(if narrow { 3. } else { 6. }))
                    .when(can_switch, |s| {
                        s.cursor_pointer().hover(|s| s.border_color(rgb(EDGE)))
                    })
                    .opacity(if can_switch { 1. } else { 0.55 })
                    .child(harness_icon(
                        workspace::harness_id(&self.wire["harness"]),
                        14.,
                        MUTED,
                    ))
                    .child(
                        mono()
                            .when(narrow, |s| s.text_size(px(12.)))
                            .text_color(rgb(TX))
                            .min_w_0()
                            .truncate()
                            .child(model_name),
                    )
                    .child(caret())
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if can_switch {
                            this.show(Menu::Model, w, cx);
                        }
                    }));
                if compact {
                    bar.child(row().min_w_0().flex_1().child(trigger))
                } else {
                    bar.child(trigger)
                }
            })
            .when(compact && has_settings, |bar| {
                bar.child(
                    tool("configuration")
                        .child(icon("sliders", 16., MUTED))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.menu = None;
                            cx.emit(EditorEvent::Configuration(None));
                            cx.notify();
                        })),
                )
            })
            .when(!compact, |bar| {
                bar.child(
                    row()
                        .id("config-bar")
                        .flex_1()
                        .min_w_0()
                        .overflow_x_scroll()
                        .gap(px(2.))
                        .children(settings.into_iter().enumerate().map(|(i, c)| {
                            let enabled = self.can_set(c);
                            let id = config_id(c).to_owned();
                            let toggle = c["currentValue"].as_bool();
                            row()
                                .id(("config", i))
                                .flex_none()
                                .h(size)
                                .px(px(if narrow { 4. } else { 8. }))
                                .border_1()
                                .border_color(transparent_black())
                                .gap(px(if narrow { 3. } else { 6. }))
                                .when(enabled, |s| {
                                    s.cursor_pointer().hover(|s| s.border_color(rgb(EDGE)))
                                })
                                .opacity(if enabled { 1. } else { 0.55 })
                                .when(toggle.is_none(), |s| {
                                    s.child(
                                        mono().text_color(rgb(DIM)).child(
                                            match category(c) {
                                                "thought_level" => "Effort",
                                                "mode" => "Mode",
                                                _ => string(&c["name"]),
                                            }
                                            .to_owned(),
                                        ),
                                    )
                                })
                                .child(
                                    mono()
                                        .text_color(rgb(if toggle.is_some() { MUTED } else { TX }))
                                        .max_w(px(170.))
                                        .truncate()
                                        .child(label(c)),
                                )
                                .when_some(toggle, |s, on| {
                                    s.child(
                                        row()
                                            .w(px(24.))
                                            .h(px(14.))
                                            .rounded_full()
                                            .px(px(2.))
                                            .bg(rgb(if on { TX } else { DIM }))
                                            .when(on, |s| s.justify_end())
                                            .child(div().size(px(10.)).rounded_full().bg(rgb(BG))),
                                    )
                                })
                                .when(toggle.is_none(), |s| s.child(caret()))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    if !enabled {
                                        return;
                                    }
                                    if let Some(on) = toggle {
                                        cx.emit(EditorEvent::Config {
                                            id: id.clone(),
                                            value: (!on).into(),
                                        });
                                    } else {
                                        this.show(Menu::Config(id.clone()), w, cx);
                                    }
                                }))
                        })),
                )
            })
            .when(has_profiles, |s| {
                s.child(
                    tool("profiles")
                        .child(icon("bookmark", 16., MUTED))
                        .on_click(cx.listener(|this, _, w, cx| this.show(Menu::Profiles, w, cx))),
                )
            })
            .when(self.force.is_some(), |s| {
                s.child(
                    row()
                        .id("force-approval")
                        .flex_none()
                        .h(size)
                        .px(meter_padding)
                        .gap(px(6.))
                        .font_family(MONO)
                        .text_size(px(11.5))
                        .text_color(rgb(AMBER))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(HOVER)))
                        .child(approval_bolt(false))
                        .when(!compact, |s| s.child("Force approve"))
                        .on_click(cx.listener(|this, _, w, cx| this.show(Menu::Force, w, cx))),
                )
            })
            .when_some(
                self.turn_clock.as_ref().filter(|_| width > px(365.)),
                |s, (start, _)| {
                    let seconds = start.elapsed().as_secs();
                    s.child(
                        mono()
                            .flex_none()
                            .px(meter_padding)
                            .text_color(rgb(MUTED))
                            .child(format!("{}:{:02}", seconds / 60, seconds % 60)),
                    )
                },
            )
            .when(!usage.is_empty() && width > px(290.), |s| {
                s.child(
                    row()
                        .flex_none()
                        .h(size)
                        .gap(px(10.))
                        .px(meter_padding)
                        .when_some(fraction, |s, fraction| s.child(usage_ring(fraction)))
                        .when(width > px(480.), |s| {
                            s.child(
                                mono()
                                    .text_color(rgb(if fraction.is_some_and(|f| f > 0.85) {
                                        AMBER
                                    } else {
                                        DIM
                                    }))
                                    .child(usage),
                            )
                        }),
                )
            })
            .when(self.running && !(compact && has_input), |s| {
                s.child(
                    tool("cancel")
                        .ml(px(4.))
                        .border_1()
                        .border_color(rgb(EDGE))
                        .child(icon("stop", 16., TX))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(EditorEvent::Cancel))),
                )
            })
            .when(!self.running || has_input, |s| {
                s.child(
                    row()
                        .id("send")
                        .flex_none()
                        .h(size)
                        .min_w(size)
                        .justify_center()
                        .bg(rgb(TX))
                        .opacity(if ready { 1. } else { 0.25 })
                        .when(ready, |s| s.cursor_pointer().hover(|s| s.bg(rgb(0xffffff))))
                        .ml(px(4.))
                        .child(icon("up", 16., BG))
                        .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                )
            })
    }
}

fn composer_placeholder(wire: &Value, running: bool, touch: bool) -> String {
    if touch {
        return if running {
            "Steer this turn"
        } else {
            "Ask anything"
        }
        .into();
    }
    if running {
        return if accepts(wire, "steer") {
            "Steer this turn — ↵ to send, esc to stop"
        } else {
            "Steer after the current action — ↵ to send, esc to stop"
        }
        .into();
    }
    let name = ["title", "name"]
        .iter()
        .find_map(|key| wire["info"][*key].as_str().filter(|s| !s.is_empty()))
        .unwrap_or("anything");
    let files = if accepts(wire, "fileSearch") {
        ", @ for files"
    } else {
        ""
    };
    format!("Ask {name} — / for commands{files}")
}

impl Render for Editor {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(progress) = &self.execution.progress {
            return col()
                .w_full()
                .flex_none()
                .items_center()
                .px(composer_edge(w))
                .pb(px(if narrow_composer(w) { 8. } else { 16. }))
                .child(
                    row()
                        .w_full()
                        .max_w(px(780.))
                        .p(px(10.))
                        .gap(px(10.))
                        .bg(rgb(PANEL))
                        .border_1()
                        .border_color(rgb(EDGE))
                        .child(icon("monitor", 16., MUTED))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(4.))
                                .child(
                                    mono()
                                        .truncate()
                                        .text_color(rgb(TX))
                                        .child(self.execution.label().to_owned()),
                                )
                                .child(
                                    mono()
                                        .truncate()
                                        .text_color(rgb(MUTED))
                                        .child(progress.clone()),
                                ),
                        )
                        .child(view::button("cancel-preparation", "Cancel").on_click(
                            cx.listener(|_, _, _, cx| cx.emit(EditorEvent::CancelPreparation)),
                        )),
                );
        }
        let rows = prompt_rows(touch_targets(w), visible_height(w));
        if self.prompt_rows != rows {
            self.prompt_rows = rows;
            self.input
                .update(cx, |state, cx| state.set_auto_grow(2, rows, cx));
        }
        let placeholder = composer_placeholder(&self.wire, self.running, MOBILE);
        if self.placeholder != placeholder {
            self.placeholder = placeholder.clone();
            self.input
                .update(cx, |state, cx| state.set_placeholder(placeholder, w, cx));
        }
        let entity = cx.weak_entity();
        let focused = self.input.read(cx).focus_handle(cx).is_focused(w) || self.menu.is_some();
        let editor = Textarea::new(&self.input)
            .xsmall()
            .appearance(false)
            .bordered(false)
            .p_0()
            .font_family(SANS)
            .text_size(px(if MOBILE { 16. } else { 14.5 }))
            .line_height(px(23.))
            .text_color(rgb(TX))
            .on_paste(move |item, _, cx| {
                entity
                    .update(cx, |this, cx| this.paste(item, cx))
                    .unwrap_or(false)
            });
        let narrow = narrow_composer(w);
        let card = col()
            .relative()
            .w_full()
            .max_w(px(780.))
            .bg(rgb(PANEL))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(rgb(if focused { DIM } else { EDGE })),
            )
            .border_1()
            .border_color(transparent_black())
            .pt(px(if narrow { 10. } else { 12. }))
            .px(px(if narrow { 6. } else { 8. }))
            .pb(px(if narrow { 6. } else { 8. }))
            .capture_key_down(cx.listener(Self::key))
            .on_drop(
                cx.listener(|this, paths: &ExternalPaths, _, cx| this.paths(paths.paths(), cx)),
            )
            .when(self.pending > 0, |s| {
                s.child(mono().text_color(rgb(MUTED)).child("Attaching…"))
            })
            .when(!self.attachments.is_empty(), |s| {
                s.child(
                    row()
                        .id("attachments")
                        .flex_wrap()
                        .gap(px(5.))
                        .mb(px(6.))
                        .when(narrow, |row| row.max_h(px(68.)).overflow_y_scroll())
                        .children(self.attachments.iter().enumerate().map(|(i, a)| {
                            row()
                                .id(("attachment", i))
                                .px(px(7.))
                                .py(px(4.))
                                .border_1()
                                .border_color(rgb(EDGE))
                                .gap(px(6.))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(HOVER)))
                                .child(mono().max_w(px(165.)).truncate().child(a.name.clone()))
                                .child(icon("x", 12., MUTED))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if i < this.attachments.len() {
                                        this.attachments.remove(i);
                                        cx.notify();
                                    }
                                }))
                        })),
                )
            })
            .child(div().px(px(6.)).min_h(px(46.)).child(editor))
            .child(self.toolbar(w, cx))
            .children(self.popup(w, cx));
        col()
            .w_full()
            .flex_none()
            .items_center()
            .px(composer_edge(w))
            .pb(px(if narrow { 8. } else { 16. }))
            .on_children_prepainted({
                let editor = cx.weak_entity();
                let width = self.toolbar_width;
                move |bounds, w, _| {
                    let Some(card) = bounds.first() else { return };
                    // Match the card padding minus the toolbar’s 6px negative margins, plus borders.
                    let next = card.size.width - px(if narrow { 14. } else { 18. });
                    if width != next {
                        let editor = editor.clone();
                        w.on_next_frame(move |_, cx| {
                            let _ = editor.update(cx, |this, cx| {
                                this.toolbar_width = next;
                                cx.notify();
                            });
                        });
                    }
                }
            })
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Attachment, Menu, accepts, blocks, choices, external_files, label, load_uploads,
        matches_harness, merge_history, profile_value, trigger, unpack_prompt, web_history_key,
    };
    use serde_json::json;

    #[test]
    fn only_first_prompts_on_a_different_machine_prepare_an_environment() {
        let mut execution = super::Execution {
            current: String::new(),
            selected: "mini".into(),
            hosts: vec![
                (String::new(), "This computer".into()),
                ("mini".into(), "Mac mini".into()),
            ],
            progress: None,
        };
        assert_eq!(execution.label(), "Mac mini");
        assert!(execution.should_prepare(false, false));
        assert!(!execution.should_prepare(true, false));
        assert!(!execution.should_prepare(false, true));
        execution.selected.clear();
        assert!(!execution.should_prepare(false, false));
        execution.current = "mini".into();
        assert!(execution.should_prepare(false, false));
        execution.hosts.clear();
        assert!(!execution.should_prepare(false, false));
    }

    #[test]
    fn usage_shows_context_budget_and_caps_the_ring() {
        let (text, fill) =
            super::usage_meter(&json!({"used": 63250, "size": 272000, "totalTokens": 1000000}));
        assert_eq!(text, "63k / 272k");
        assert_eq!(fill, Some(63250. / 272000.));
        assert_eq!(
            super::usage_meter(&json!({"used": 101, "size": 100})).1,
            Some(1.)
        );
        let (text, fill) = super::usage_meter(&json!({"totalTokens": 1200}));
        assert_eq!(text, "1.2k tokens");
        assert_eq!(fill, None);
    }

    #[test]
    fn prompt_rows_follow_the_keyboard_visible_height() {
        assert_eq!(super::prompt_rows(true, super::px(800.)), 7);
        assert_eq!(super::prompt_rows(true, super::px(440.)), 4);
        assert_eq!(super::prompt_rows(true, super::px(148.)), 2);
        assert_eq!(super::prompt_rows(false, super::px(800.)), 10);
    }

    #[test]
    fn model_only_appears_in_the_combined_harness_trigger() {
        let options = [
            json!({"type":"boolean","configId":"fast"}),
            json!({"type":"select","configId":"mode"}),
            json!({"type":"select","configId":"engine","category":"model"}),
            json!({"type":"select","configId":"effort","category":"thought_level"}),
        ];
        let (model, rest) = super::toolbar_pickers(&options);
        assert_eq!(model, Some(&options[2]));
        assert_eq!(rest, [&options[3], &options[1], &options[0]]);
        assert_eq!(super::toolbar_pickers(&[]), (None, Vec::new()));
    }

    #[test]
    fn restore_only_targets_a_truly_empty_composer() {
        assert!(super::can_restore(0, false, 0, 0));
        assert!(!super::can_restore(1, false, 0, 0));
        assert!(!super::can_restore(0, true, 0, 0));
        assert!(!super::can_restore(0, false, 1, 0));
        assert!(!super::can_restore(0, false, 0, 1));
    }

    #[test]
    fn failed_prompt_round_trips_links_mentions_and_media_without_disk_access() {
        let text = "look at @src/a b.rs";
        let original = vec![
            json!({"type":"text","text":text}),
            json!({"type":"resource_link","uri":"file:///project/src/a%20b.rs","name":"src/a b.rs"}),
            json!({"type":"resource_link","uri":"file:///elsewhere/a%20b.rs","name":"src/a b.rs"}),
            json!({"type":"image","mimeType":"image/png","data":"YQ==","uri":"file:///tmp/pic.png"}),
            json!({"type":"audio","mimeType":"audio/wav","data":"YWI="}),
        ];
        let (mentions, files) = unpack_prompt(text, "/project/", original.clone());
        assert_eq!(mentions, ["src/a b.rs"]);
        assert_eq!(files.len(), 3);
        assert_eq!(files[1].name, "pic.png");
        assert_eq!((files[1].size, files[2].size), (1, 2));
        assert_eq!(blocks(text, "/project/", &mentions, files), original);
        let (mentions, files) = unpack_prompt(text, "/project/", original.clone());
        assert_eq!(blocks("", "/project", &mentions, files), original[2..]);
    }

    #[test]
    fn web_history_is_host_scoped_deduplicated_and_bounded() {
        let mut wire = json!({"network":"net", "host":"", "harness":{"cwd":"/same"}});
        assert_eq!(web_history_key(&wire), "/same");
        wire["host"] = json!("desk");
        assert_eq!(web_history_key(&wire), "mesh:net:desk:/same");
        let history = merge_history(
            vec!["new".into(), "1".into()],
            (0..110).map(|i| i.to_string()).collect(),
        );
        assert_eq!(history.len(), 100);
        assert_eq!(history[..4], ["new", "1", "0", "2"]);
    }

    #[test]
    fn profiles_match_presets_and_validate_live_settings_before_applying() {
        let saved = json!({"harnessId":"kit","executable":"kit","args":["--root","/one"]});
        let live = json!({"harnessId":"kit","executable":"/bin/kit","args":["--root","/two"]});
        assert!(matches_harness(&saved, &live, false));
        assert!(!matches_harness(&saved, &live, true));
        assert!(!matches_harness(
            &saved,
            &json!({"harnessId":"other"}),
            false
        ));
        let config = json!({"type":"select","category":"model","configId":"m","currentValue":"small","options":[{"name":"Provider","options":[{"value":"large"}]}]});
        let mut opts = [json!({"type":"select","category":"model","configId":"m","value":"large"})];
        assert_eq!(profile_value(&config, &opts), Some(&json!("large")));
        opts[0]["category"] = json!("mode");
        assert!(profile_value(&config, &opts).is_none());
        opts[0]["legacy"] = json!(true);
        assert_eq!(profile_value(&config, &opts), Some(&json!("large")));
        opts[0]["value"] = json!("removed");
        assert!(profile_value(&config, &opts).is_none());
    }

    #[test]
    fn only_explicit_external_paths_upload_and_retry_without_disk_access() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("repo");
        let cwd = cwd.to_str().unwrap();
        let external = tmp.path().join("failure.log");
        std::fs::write(&external, b"abc").unwrap();
        let files = vec![
            Attachment::read(external.clone(), false, false, false).unwrap(),
            Attachment::read(tmp.path().join("repo/src.rs"), false, false, false).unwrap(),
        ];
        let uploads = external_files(&files, cwd, 2);
        assert_eq!(uploads, vec![(2, external.clone())]);
        let original = blocks("@file", cwd, &["file".into()], files);
        let (_, restored) = unpack_prompt("@file", cwd, original.clone());
        assert!(external_files(&restored, cwd, 2).is_empty());
        let sent = load_uploads(original.clone(), uploads).unwrap();
        assert_eq!(sent[3], original[3]);
        assert_eq!(
            sent[2],
            Attachment::read(external.clone(), false, false, true)
                .unwrap()
                .block
        );
        assert_eq!(
            sent[2],
            Attachment::import(
                "failure.log".into(),
                "application/octet-stream",
                b"abc",
                false,
                false
            )
            .unwrap()
            .block
        );
        assert_eq!(sent[2]["data"], "YWJj");
        assert!(sent[2].get("uri").is_none());
        std::fs::remove_file(external).unwrap();
        let (mentions, files) = unpack_prompt("@file", cwd, sent.clone());
        assert_eq!(blocks("@file", cwd, &mentions, files), sent);
    }

    #[test]
    fn picker_import_respects_agent_capabilities_and_sends_no_local_path() {
        let import =
            |mime, images, audio| Attachment::import("test".into(), mime, b"abc", images, audio);
        assert!(import("image/png", false, true).is_err());
        assert!(import("audio/wav", true, false).is_err());
        assert!(import("text/plain", true, true).is_err());
        assert_eq!(
            import("audio/mp3", false, true).unwrap().block["mimeType"],
            "audio/mpeg"
        );
        assert_eq!(
            import("audio/x-wav", false, true).unwrap().block["mimeType"],
            "audio/wav"
        );
        for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
            let file = import(mime, true, false).unwrap();
            assert_eq!(
                file.block,
                json!({"type":"image","mimeType":mime,"data":"YWJj"})
            );
        }
    }

    #[test]
    fn trigger_respects_caret_and_token_boundaries() {
        assert_eq!(trigger("/mo", 3, false), Some(Menu::Commands("mo".into())));
        assert_eq!(trigger("/model ", 7, false), None);
        assert_eq!(trigger("foo@bar", 7, true), None);
        assert_eq!(trigger("@abc", 4, false), None);
        assert_eq!(
            trigger("中 @a suffix", 6, true),
            Some(Menu::Files("a".into()))
        );
        assert_eq!(trigger("中", 1, true), None);
    }

    #[test]
    fn blocks_keep_whitespace_and_link_only_current_mentions() {
        let text = " @a #中.txt\n";
        let out = blocks(
            text,
            "/root dir/",
            &["a #中.txt".into(), "absent".into()],
            vec![],
        );
        assert_eq!(
            out,
            vec![
                json!({"type":"text","text":text}),
                json!({"type":"resource_link","uri":"file:///root%20dir/a%20%23%E4%B8%AD.txt","name":"a #中.txt"})
            ]
        );
    }

    #[test]
    fn media_blocks_encode_bytes_without_remote_paths() {
        let pasted = Attachment::media(
            "key".into(),
            "pasted.png".into(),
            "image/png",
            &[0, 255, 3],
            false,
        )
        .unwrap();
        let audio = Attachment::media(
            "/clip.mp3".into(),
            "clip.mp3".into(),
            "audio/mpeg",
            b"test",
            true,
        )
        .unwrap();
        let out = blocks("", "", &[], vec![pasted, audio]);
        assert_eq!(
            out,
            vec![
                json!({"type":"image","mimeType":"image/png","data":"AP8D"}),
                json!({"type":"audio","mimeType":"audio/mpeg","data":"dGVzdA=="})
            ]
        );
        assert!(Attachment::read("/private.txt".into(), true, true, true).is_err());
        let link = Attachment::read("/local file.jpg".into(), false, false, false).unwrap();
        assert_eq!(link.block["type"], "resource_link");
        assert_eq!(link.block["uri"], "file:///local%20file.jpg");
    }

    #[test]
    fn grouped_settings_resolve_the_selected_value() {
        let option = json!({"type":"select", "currentValue":"second", "options":[{"name":"First","value":"first"},{"groupId":"g","name":"Provider","options":[{"name":"Second","value":"second"}]}]});
        assert_eq!(label(&option), "Second");
        assert_eq!(choices(&option)[1].0, "Provider");
    }

    #[test]
    fn steering_requires_a_negotiated_delivery_mode() {
        let mut wire = json!({"capabilities":{"session":{"prompt":{"image":{},"delivery":{"steer":null}},"inject":{"modes":["steer"]}}}});
        assert!(accepts(&wire, "image"));
        assert!(!accepts(&wire, "audio"));
        assert!(!accepts(&wire, "steer"));
        wire["capabilities"]["session"]["inject"]["steerInStream"] = json!(["finish"]);
        assert!(accepts(&wire, "steer"));
        wire["capabilities"]["session"] = json!({"prompt":{"delivery":{"steer":{}}}});
        assert!(accepts(&wire, "steer"));
    }
}
