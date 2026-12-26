use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui_kit::component::{
    Sizable,
    input::{
        IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, OutdentInline, Redo,
        Textarea, TextareaState, Undo,
    },
    tooltip::Tooltip,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read, path::PathBuf, sync::Arc};

mod model_picker;
mod quotes;
use quotes::Quotes;
pub(super) use quotes::{Quote, brief};

pub(super) enum EditorEvent {
    Send {
        text: String,
        blocks: Vec<Value>,
        steer: bool,
        /// Wait for the end of the turn, although the agent could take it now.
        later: bool,
    },
    /// Sent while no agent is connected. It waits for the user, not the agent.
    Hold {
        text: String,
        blocks: Vec<Value>,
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
    /// Refuse the request on screen, then send the draft.
    Redirect,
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
            "steer" => dock::can_steer(wire),
            "fileSearch" | "providerCommands" => wire["info"]["name"] == "kit",
            _ => caps["prompt"][kind].is_object(),
        })
}

pub(super) use kernel_core::file_uri;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Attachment {
    key: String,
    name: String,
    size: usize,
    block: Value,
    #[serde(skip)]
    thumbnail: Option<Arc<RenderImage>>,
}

// The catalog keeps the text of a draft. This is everything else in it.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct DraftFiles {
    attachments: Vec<Attachment>,
    mentions: Vec<String>,
    quotes: Vec<Quote>,
}
impl DraftFiles {
    pub(super) fn count(&self) -> usize {
        self.attachments.len() + self.quotes.len()
    }
    pub(super) fn stamp(&self) -> u64 {
        draft_stamp(&self.attachments, &self.mentions, &self.quotes)
    }
}

// Attachments never change once added, so their keys and sizes identify them.
fn draft_stamp(files: &[Attachment], mentions: &[String], quotes: &[Quote]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    if files.is_empty() && mentions.is_empty() && quotes.is_empty() {
        return 0;
    }
    let mut hash = DefaultHasher::new();
    mentions.hash(&mut hash);
    for file in files {
        (&file.key, &file.name, file.size).hash(&mut hash);
    }
    for quote in quotes {
        quote.text.hash(&mut hash);
    }
    hash.finish().max(1)
}

impl Attachment {
    fn detail(&self) -> String {
        if self.size == 0 {
            "File link".into()
        } else {
            format_size(self.size)
        }
    }

    fn is_image(&self) -> bool {
        self.block["type"] == "image"
    }

    fn media(
        key: String,
        name: String,
        mime: &str,
        bytes: &[u8],
        from_path: bool,
    ) -> Result<Self, String> {
        if bytes.len() > MAX_FILE {
            return Err(format!("{name} is larger than the 10 MiB limit."));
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
            thumbnail: None,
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
            return Err(format!("{name} is larger than the 10 MiB limit."));
        }
        let block = json!({"type":"resource_link", "name":name, "data":STANDARD.encode(bytes)});
        Ok(Self {
            key,
            name,
            size: bytes.len(),
            block,
            thumbnail: None,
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
                    thumbnail: None,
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

// A phone photo decodes to about 50 MB. Keep only what the composer shows.
fn decode_preview(data: &str, max: u32) -> Option<Arc<RenderImage>> {
    use image::ImageDecoder;
    let bytes = STANDARD.decode(data).ok()?;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
    if picture.width() > max || picture.height() > max {
        picture = picture.thumbnail(max, max);
    }
    picture.apply_orientation(orientation);
    let mut picture = picture.into_rgba8();
    // GPUI uploads BGRA.
    for pixel in picture.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(picture)])))
}

fn format_size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KiB", bytes.div_ceil(1024)),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.),
    }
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
            thumbnail: None,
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
    Usage,
    Image(String),
}

impl Menu {
    // Panels explain something. They have no rows to move through.
    fn is_panel(&self) -> bool {
        matches!(self, Self::Force | Self::Usage | Self::Image(_))
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Lock {
    Connecting,
    /// Nothing can be sent, but a message can be held until the user sends it.
    Offline,
    /// The conversation cannot be resumed, so a held message could never go out.
    Ended,
    Request,
    Settings,
    /// A subagent that takes no messages from the user, and why.
    Agent(&'static str),
}

impl Lock {
    fn reason(self) -> &'static str {
        match self {
            Self::Connecting => "Connecting. You can send when the agent is ready.",
            Self::Offline => "This can change once the session is connected.",
            Self::Ended => "This session can’t be resumed. Start a new one to send.",
            Self::Request => "Answer the request above to continue.",
            Self::Settings => "Applying settings. You can send in a moment.",
            Self::Agent(reason) => reason,
        }
    }
    /// Whether the agent process is out of reach.
    fn lost(self) -> bool {
        matches!(self, Self::Offline | Self::Ended)
    }
}

// The request on screen, as far as a message sent instead of an answer goes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Asked {
    question: bool,
    // Others wait too, and the message waits for them.
    others: bool,
    // A subagent asks, but messages go to the main agent.
    child: bool,
}

// What the session allows the composer to do right now.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Gate {
    lock: Option<Lock>,
    asked: Option<Asked>,
    tool_running: bool,
    stopping: Option<Instant>,
    /// A subagent whose harness cannot stop it alone.
    unstoppable: bool,
    /// A request is open above the composer of a subagent, which does not answer it.
    beside: bool,
}

impl Gate {
    /// For a subagent. `refusal` says why it takes no messages.
    pub(super) fn agent(
        refusal: Option<&'static str>,
        stopping: bool,
        stoppable: bool,
        beside: bool,
    ) -> Self {
        Self {
            lock: refusal.map(Lock::Agent),
            asked: None,
            tool_running: false,
            stopping: stopping.then(Instant::now),
            unstoppable: !stoppable,
            beside,
        }
    }
    /// A request is open. Esc answers that and nothing else.
    fn waits(self) -> bool {
        self.beside || self.lock == Some(Lock::Request)
    }
    /// Whether ⌘↵ does something other than sending.
    fn taken(self) -> bool {
        self.beside || self.asked.is_some()
    }
    /// The session is over, so nothing may be held for it.
    pub(super) fn ended(mut self) -> Self {
        if self.lock == Some(Lock::Offline) {
            self.lock = Some(Lock::Ended);
        }
        self
    }
    /// The session of someone who lets this user follow it, and no more.
    pub(super) fn read_only(mut self) -> Self {
        if self
            .lock
            .is_none_or(|lock| !lock.lost() && lock != Lock::Connecting)
        {
            self.lock = Some(Lock::Agent(
                "You can read this session. Its owner can also let you write.",
            ));
        }
        self.unstoppable = true;
        self
    }
    pub(super) fn new(session: &Session, configuring: bool) -> Self {
        let lock = if session.connecting {
            Some(Lock::Connecting)
        } else if !session.connected() {
            Some(Lock::Offline)
        } else if !session.state.pending.is_empty() {
            Some(Lock::Request)
        } else {
            configuring.then_some(Lock::Settings)
        };
        Self {
            lock,
            asked: None,
            tool_running: session.state.running && dock::foreground(session),
            stopping: session.stopping,
            unstoppable: false,
            beside: false,
        }
    }

    pub(super) fn asking(mut self, event: Option<&Value>, session: &Session) -> Self {
        let open =
            self.lock == Some(Lock::Request) && self.stopping.is_none() && !session.redirecting();
        self.asked = event.filter(|_| open).map(|event| Asked {
            question: event["kind"] != "permission",
            others: session.state.pending.len() > 1,
            child: event["data"]["sessionId"]
                .as_str()
                .is_some_and(|id| session.wire["sessionId"] != id),
        });
        self
    }
}

// Where a message sent during a turn goes. Mirrors the decision in dock_submit.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Delivery {
    Steer,
    AfterTool,
    AfterTurn,
    AfterStop,
}

impl Delivery {
    pub(super) fn new(wire: &Value, tool_running: bool, text_only: bool) -> Self {
        let caps = &wire["capabilities"]["session"];
        if !dock::can_steer(wire) {
            return Self::AfterTurn;
        }
        let modern = caps["prompt"]["delivery"]["steer"].is_object();
        let replaceable = dock::tracked_steer(wire)
            || (!modern && text_only && caps["inject"]["pending"]["replace"] == true);
        if tool_running && !replaceable {
            Self::AfterTool
        } else {
            Self::Steer
        }
    }

    fn action(self) -> &'static str {
        if self == Self::Steer {
            "Steer"
        } else {
            "Queue"
        }
    }

    fn explain(self, touch: bool, stoppable: bool) -> String {
        let key = if touch {
            "Send".into()
        } else {
            shortcuts::format("enter")
        };
        let stop = if stoppable && !touch {
            format!(" · {} stops", shortcuts::format("escape"))
        } else {
            String::new()
        };
        if self == Self::AfterStop {
            return format!("{key} {}", self.promise());
        }
        format!("{key} {}{stop}", self.promise())
    }

    /// When the agent gets the message. Waiting messages repeat these words.
    pub(super) fn promise(self) -> &'static str {
        match self {
            Self::Steer => "joins at the next step",
            Self::AfterTool => "sends after this tool",
            Self::AfterTurn => "sends after this turn",
            Self::AfterStop => "sends after it stops",
        }
    }
}

// A line above the toolbar. It lasts until the next edit.
enum Notice {
    Info(String),
    Cleared {
        text: String,
        mentions: Vec<String>,
        attachments: Vec<Attachment>,
        quotes: Vec<Quote>,
    },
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

pub(super) fn format_currency(number: &str, currency: &str) -> String {
    match currency {
        "USD" => format!("${number}"),
        "EUR" => format!("€{number}"),
        "GBP" => format!("£{number}"),
        "" => number.to_owned(),
        _ => format!("{number} {currency}"),
    }
}

fn format_tokens(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        1000..10000 => format!("{:.1}k", count as f64 / 1000.),
        10000..1000000 => format!("{}k", (count + 500) / 1000),
        _ => format!("{:.1}M", count as f64 / 1_000_000.),
    }
}

fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |w, cx| Tooltip::new(text.clone()).build(w, cx)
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

#[derive(Default, PartialEq, Debug)]
struct Usage {
    context: Option<(u64, u64)>,
    total: Option<u64>,
    cost: Option<String>,
}

impl Usage {
    fn new(usage: &Value) -> Self {
        Self {
            context: usage["used"]
                .as_u64()
                .zip(usage["size"].as_u64().filter(|n| *n > 0)),
            total: usage["totalTokens"].as_u64(),
            cost: usage["cost"]["amount"].as_f64().map(|amount| {
                format_currency(&format!("{amount:.3}"), string(&usage["cost"]["currency"]))
            }),
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn fraction(&self) -> Option<f32> {
        self.context
            .map(|(used, size)| (used as f32 / size as f32).min(1.))
    }

    fn nearly_full(&self) -> bool {
        self.fraction().is_some_and(|f| f > 0.85)
    }

    fn percent(&self) -> Option<String> {
        self.fraction().map(|f| format!("{:.0}%", f * 100.))
    }

    fn tokens(&self) -> Option<String> {
        self.context
            .map(|(used, size)| format!("{} / {}", format_tokens(used), format_tokens(size)))
            .or_else(|| self.total.map(|n| format!("{} tokens", format_tokens(n))))
    }

    // The ring already shows the fraction, so the narrowest layout needs no text.
    fn label(&self, width: Pixels) -> Option<String> {
        if width > px(480.) {
            let parts: Vec<_> = self.tokens().into_iter().chain(self.cost.clone()).collect();
            Some(parts.join(" · "))
        } else if self.context.is_some() && width <= px(380.) {
            None
        } else {
            self.percent()
                .or_else(|| self.total.map(format_tokens))
                .or_else(|| self.cost.clone())
        }
    }

    fn summary(&self) -> String {
        if let (Some(percent), Some((used, size))) = (self.percent(), self.context) {
            format!(
                "Context {percent} full: {} of {} tokens",
                format_tokens(used),
                format_tokens(size)
            )
        } else if let Some(total) = self.total {
            format!("{} tokens used in this session", format_tokens(total))
        } else {
            format!("Session cost: {}", self.cost.as_deref().unwrap_or_default())
        }
    }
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
    // The rule that approves everything, and when it ends.
    force: Option<(&'static str, Option<u64>)>,
    filter: Entity<InputState>,
    menu: Option<Menu>,
    dismissed: Option<(Menu, Instant)>,
    preview: bool,
    /// Writes to a subagent, which takes text and has no settings of its own.
    agent: bool,
    model_picker: model_picker::ModelPicker,
    selected: usize,
    scroll: ScrollHandle,
    wire: Value,
    config: Vec<Value>,
    commands: Vec<Value>,
    usage: Value,
    running: bool,
    gate: Gate,
    notice: Option<Notice>,
    refused: bool,
    // The keyboard just came back from a request. Keys meant for it come first.
    resumed: Option<questions::Guard>,
    // Enter answered it and is still down.
    enter: bool,
    fresh: bool,
    picture: Option<Arc<RenderImage>>,
    files: Vec<String>,
    search_delay: Option<Task<()>>,
    attachments: Vec<Attachment>,
    mentions: Vec<String>,
    quotes: Quotes,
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
                    this.notice = None;
                    this.refused = false;
                    let state = input.read(cx);
                    let text = state.value();
                    let menu = trigger(&text, state.cursor(), accepts(&this.wire, "fileSearch"))
                        .filter(|_| !this.agent);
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
                } if (!MOBILE || *secondary) && !(*secondary && this.gate.taken()) => {
                    // This action runs before `key`, so it needs the same check.
                    if !this.enter && this.resumed.is_none_or(|guard| guard.open(Instant::now())) {
                        this.submit(w, cx)
                    }
                }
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
            dismissed: None,
            preview: false,
            agent: false,
            model_picker: Default::default(),
            selected: 0,
            scroll: ScrollHandle::new(),
            wire: Value::Null,
            config: vec![],
            commands: vec![],
            usage: Value::Null,
            running: false,
            gate: Gate {
                asked: None,
                lock: Some(Lock::Connecting),
                tool_running: false,
                stopping: None,
                unstoppable: false,
                beside: false,
            },
            notice: None,
            refused: false,
            resumed: None,
            enter: false,
            fresh: true,
            picture: None,
            files: vec![],
            search_delay: None,
            attachments: vec![],
            mentions: vec![],
            quotes: Quotes::default(),
            generation: 0,
            pending: 0,
            web_history: History::new(),
            history_key: String::new(),
            history: vec![],
            recall: 0,
            profiles: vec![],
        }
    }

    /// The composer of a subagent. It looks and works like that of a session.
    pub(super) fn for_agent(w: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut editor = Self::new(w, cx);
        editor.agent = true;
        editor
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
        let text = self.composed(cx);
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

    /// Take the keyboard back from a request that was just answered. A second Esc
    /// or Enter meant for it must not stop the turn or send the draft.
    pub(super) fn resume(&mut self, enter: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.focus(w, cx);
        self.enter = enter;
        self.resumed = Some(questions::Guard::new(Instant::now()));
    }

    fn reset(&mut self) {
        self.menu = None;
        self.notice = None;
        self.refused = false;
        self.attachments.clear();
        self.mentions.clear();
        self.quotes = Quotes::default();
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

    /// What the draft holds besides its text.
    fn extras(&self) -> usize {
        self.attachments.len() + self.quotes.list.len()
    }

    /// Edit a message again. Returns the text of the new draft, unless there
    /// already is one.
    pub(super) fn restore_prompt(
        &mut self,
        text: String,
        blocks: Vec<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let input = self.input.read(cx);
        if !can_restore(
            input.text().len(),
            input.is_composing(),
            self.extras(),
            self.pending,
        ) {
            return None;
        }
        let (mentions, files) = unpack_prompt(&text, string(&self.wire["harness"]["cwd"]), blocks);
        if text.is_empty() && files.is_empty() {
            return None;
        }
        let (quotes, text) = quotes::split(text);
        self.set_draft(text.clone(), w, cx);
        self.mentions = mentions;
        self.attachments = files;
        self.quotes = Quotes::new(quotes);
        self.load_thumbnails(cx);
        Some(text)
    }

    // Move an unsent draft into another blank chat, with its attachments.
    pub(super) fn hand_over(
        &mut self,
        next: &Entity<Self>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let input = self.input.read(cx);
        let text = input.value().to_string();
        if input.is_composing() || self.pending != 0 || (text.is_empty() && self.extras() == 0) {
            return None;
        }
        let taken = next.update(cx, |next, cx| {
            let input = next.input.read(cx);
            if !can_restore(
                input.text().len(),
                input.is_composing(),
                next.extras(),
                next.pending,
            ) {
                return false;
            }
            next.set_draft(text.clone(), w, cx);
            next.mentions.clone_from(&self.mentions);
            next.attachments.clone_from(&self.attachments);
            next.quotes = Quotes::new(self.quotes.list.clone());
            next.load_thumbnails(cx);
            true
        });
        if !taken {
            return None;
        }
        self.set_draft(String::new(), w, cx);
        Some(text)
    }

    // Ctrl+C empties the composer. Keep what it held until the next edit.
    fn clear(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if text.is_empty() && self.extras() == 0 {
            return;
        }
        self.remember(&self.composed(cx));
        let mentions = std::mem::take(&mut self.mentions);
        let attachments = std::mem::take(&mut self.attachments);
        let quotes = std::mem::take(&mut self.quotes).list;
        self.set_draft(String::new(), w, cx);
        self.notice = Some(Notice::Cleared {
            text,
            mentions,
            attachments,
            quotes,
        });
        cx.emit(EditorEvent::Draft(String::new()));
    }

    fn undo_clear(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let input = self.input.read(cx);
        if !can_restore(
            input.text().len(),
            input.is_composing(),
            self.extras(),
            self.pending,
        ) || !matches!(self.notice, Some(Notice::Cleared { .. }))
        {
            return false;
        }
        let Some(Notice::Cleared {
            text,
            mentions,
            attachments,
            quotes,
        }) = self.notice.take()
        else {
            return false;
        };
        self.set_draft(text.clone(), w, cx);
        self.mentions = mentions;
        self.attachments = attachments;
        self.quotes = Quotes::new(quotes);
        self.load_thumbnails(cx);
        cx.emit(EditorEvent::Draft(text));
        self.focus(w, cx);
        true
    }

    fn load_thumbnails(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation;
        for file in &self.attachments {
            if !file.is_image() || file.thumbnail.is_some() {
                continue;
            }
            let key = file.key.clone();
            let data = string(&file.block["data"]).to_owned();
            cx.spawn(async move |this, cx| {
                let picture = cx
                    .background_executor()
                    .spawn(async move { decode_preview(&data, 96) })
                    .await;
                let _ = this.update(cx, |editor, cx| {
                    if editor.generation == generation
                        && let Some(file) = editor.attachments.iter_mut().find(|a| a.key == key)
                    {
                        file.thumbnail = picture;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn show_image(&mut self, key: String, w: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.attachments.iter().find(|a| a.key == key) else {
            return;
        };
        let data = string(&file.block["data"]).to_owned();
        self.picture = file.thumbnail.clone();
        let menu = Menu::Image(key);
        self.show(menu.clone(), w, cx);
        if self.menu.as_ref() != Some(&menu) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let picture = cx
                .background_executor()
                .spawn(async move { decode_preview(&data, 1200) })
                .await;
            let _ = this.update(cx, |editor, cx| {
                if editor.menu.as_ref() == Some(&menu) && picture.is_some() {
                    editor.picture = picture;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Page Up and Page Down move within the draft instead of the conversation.
    pub(super) fn pages(&self, w: &Window, cx: &App) -> bool {
        let input = self.input.read(cx);
        !input.focus_handle(cx).is_focused(w)
            || self.menu.is_some()
            || input.is_composing()
            || input.text().chars().any(|c| c == '\n')
    }

    pub(super) fn has_input(&self, cx: &App) -> bool {
        !self.input.read(cx).text().chars().all(char::is_whitespace) || self.extras() > 0
    }

    /// Send keeps the message here instead, because no agent can take it now.
    fn holding(&self) -> bool {
        self.gate.lock == Some(Lock::Offline)
    }

    // The one reason Send cannot work now, in words the user can act on.
    fn blocked(&self) -> Option<String> {
        if let Some(lock) = self.gate.lock.filter(|_| !self.holding()) {
            return Some(lock.reason().into());
        }
        if self.pending > 0 {
            return Some(if self.pending == 1 {
                "Adding an attachment. You can send in a moment.".into()
            } else {
                format!(
                    "Adding {} attachments. You can send in a moment.",
                    self.pending
                )
            });
        }
        self.attachments
            .iter()
            .find(|a| {
                let kind = string(&a.block["type"]);
                matches!(kind, "image" | "audio") && !accepts(&self.wire, kind)
            })
            .map(|a| {
                format!(
                    "{} does not accept {}. Remove {} to send.",
                    workspace::harness_name(&self.wire["harness"]),
                    if a.is_image() { "images" } else { "audio" },
                    a.name
                )
            })
    }

    // How to reach the request from here. Tapping it is enough on a phone.
    fn way_in(&self) -> String {
        if MOBILE {
            return "Answer the request above".into();
        }
        format!(
            "Press {} to answer",
            shortcuts::keys(&palette::Command::Answer)
        )
    }

    /// The draft, for a refusal. It stays here until the refusal is on its way.
    pub(super) fn message(&mut self, cx: &mut Context<Self>) -> Option<unsent::Message> {
        if !self.has_input(cx) {
            return None;
        }
        let gate = std::mem::replace(&mut self.gate.lock, None);
        let blocked = self.blocked();
        self.gate.lock = gate;
        let text = self.input.read(cx).value().to_string();
        let token = text.split_whitespace().next().unwrap_or_default();
        let command = token.strip_prefix('/').is_some_and(|token| {
            self.local_commands().iter().any(|(name, _)| *name == token)
                || self.commands.iter().any(|c| c["name"] == token)
        });
        let blocked = blocked.or_else(|| {
            command.then(|| format!("{token} is a command. Answer the request first to use it."))
        });
        if let Some(reason) = blocked {
            self.notice = Some(Notice::Info(reason));
            cx.notify();
            return None;
        }
        let text = self.composed(cx);
        let blocks = blocks(
            &text,
            string(&self.wire["harness"]["cwd"]),
            &self.mentions,
            self.attachments.clone(),
        );
        Some((text, blocks))
    }

    pub(super) fn not_refused(&mut self, cx: &mut Context<Self>) {
        self.notice = Some(Notice::Info(
            "The request just changed. Read it, then try again.".into(),
        ));
        cx.notify();
    }

    /// The draft went out with a refusal.
    pub(super) fn sent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.remember(&self.composed(cx));
        self.menu = None;
        self.set_draft(String::new(), w, cx);
        cx.emit(EditorEvent::Draft(String::new()));
        self.focus(w, cx);
    }

    /// What refusing and sending does, and when the agent gets the message.
    fn refusal(&self, asked: Asked) -> String {
        let when = if asked.others {
            "sends after your other answers"
        } else if asked.child {
            "tells the main agent"
        } else if self.running {
            let text_only = self.attachments.is_empty() && self.mentions.is_empty();
            // The tool that asked does not run, so there is none to wait for.
            Delivery::new(&self.wire, false, text_only).promise()
        } else {
            "sends"
        };
        let verb = if asked.question {
            "Declines"
        } else {
            "Rejects"
        };
        format!("{verb}, then {when}")
    }

    // Esc leaves the turn alone while a request is open.
    fn stop_key(&self) -> String {
        shortcuts::format(if self.gate.waits() {
            "ctrl-c"
        } else {
            "escape"
        })
    }

    fn delivery(&self) -> Option<Delivery> {
        self.running.then(|| {
            if self.agent {
                return Delivery::Steer;
            }
            if self.gate.stopping.is_some() {
                return Delivery::AfterStop;
            }
            Delivery::new(
                &self.wire,
                self.gate.tool_running,
                self.attachments.is_empty() && self.mentions.is_empty(),
            )
        })
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        cx.emit(EditorEvent::Cancel);
        cx.notify();
    }

    // Attachment types are unknown until the agent has connected once.
    fn can_attach(&mut self, cx: &mut Context<Self>) -> bool {
        let reason = if self.agent {
            "This agent takes text only."
        } else if self.wire["sessionId"].is_string() {
            return true;
        } else if self.holding() {
            "You can attach files once the session is connected."
        } else {
            "Still connecting. Attach files when the agent is ready."
        };
        self.notice = Some(Notice::Info(reason.into()));
        cx.notify();
        false
    }

    pub(super) fn draft_stamp(&self) -> u64 {
        draft_stamp(&self.attachments, &self.mentions, &self.quotes.list)
    }

    pub(super) fn draft_files(&self) -> DraftFiles {
        DraftFiles {
            attachments: self.attachments.clone(),
            mentions: self.mentions.clone(),
            quotes: self.quotes.list.clone(),
        }
    }

    pub(super) fn restore_files(&mut self, files: DraftFiles, cx: &mut Context<Self>) {
        if self.extras() == 0 && self.mentions.is_empty() {
            self.attachments = files.attachments;
            self.mentions = files.mentions;
            self.quotes = Quotes::new(files.quotes);
            self.load_thumbnails(cx);
            cx.notify();
        }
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
        if self.execution.progress.is_none() && self.gate.lock.is_none() && !self.running {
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

    /// Follow a subagent. `usage` is its own context and cost, and `started` when
    /// its current work began, or nothing while it is idle.
    pub(super) fn sync_agent(
        &mut self,
        wire: &Value,
        usage: &Value,
        started: Option<Instant>,
        gate: Gate,
        cx: &mut Context<Self>,
    ) {
        // Only when stopping began is new on every frame.
        let mut gate = gate;
        if gate.stopping.is_some() {
            gate.stopping = self.gate.stopping.or(gate.stopping);
        }
        self.apply(wire, &[], &[], usage, None, started, gate, cx);
    }

    pub(super) fn sync(
        &mut self,
        wire: &Value,
        state: &Transcript,
        preview: bool,
        gate: Gate,
        cx: &mut Context<Self>,
    ) {
        self.preview = preview;
        self.fresh = state.turns.is_empty();
        // Without a connection nobody can say whether the turn goes on.
        let running = !preview && state.running && !gate.lock.is_some_and(Lock::lost);
        let started = running.then(|| state.started.unwrap_or_else(Instant::now));
        let force = if preview {
            None
        } else {
            dock::force(&state.approvals, &wire["harness"]).map(|scope| {
                let end = settings::approval_end(&state.approvals, &wire["harness"], scope);
                (scope, end)
            })
        };
        self.apply(
            wire,
            &state.config,
            &state.commands,
            &state.usage,
            force,
            started,
            gate,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        wire: &Value,
        config: &[Value],
        commands: &[Value],
        usage: &Value,
        force: Option<(&'static str, Option<u64>)>,
        started: Option<Instant>,
        gate: Gate,
        cx: &mut Context<Self>,
    ) {
        let running = started.is_some();
        if self.wire == *wire
            && self.force == force
            && self.config == config
            && self.commands == commands
            && self.usage == *usage
            && self.running == running
            && self.gate == gate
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
            self.turn_clock = started.map(|start| {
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
        } else if let (Some(clock), Some(start)) = (&mut self.turn_clock, started) {
            // It moves on by the time that the agent waited for an answer.
            clock.0 = start;
        }
        self.running = running;
        if self.gate.lock.is_some() && gate.lock.is_none() {
            self.refused = false;
        }
        self.gate = gate;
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

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.dismissed = self.menu.take().map(|menu| (menu, Instant::now()));
        cx.notify();
    }

    fn show(&mut self, menu: Menu, w: &mut Window, cx: &mut Context<Self>) {
        // Pressing a menu's own button already closed it. Don't reopen it on release.
        if self
            .dismissed
            .take()
            .is_some_and(|(old, at)| old == menu && at.elapsed() < Duration::from_millis(500))
        {
            return;
        }
        self.select(0);
        // Focusing the prompt raises the keyboard, which would cover a panel.
        let quiet = MOBILE && menu.is_panel();
        if self.menu.as_ref() == Some(&menu) {
            self.menu = None;
            if !quiet {
                self.focus(w, cx);
            }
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
            } else if !quiet {
                self.focus(w, cx);
            }
            self.select_initial(cx);
        }
        cx.notify();
    }

    fn local_commands(&self) -> Vec<(&'static str, &'static str)> {
        if self.agent {
            return Vec::new();
        }
        let mut local = vec![
            ("new", "Start a new session"),
            ("sessions", "Browse sessions"),
            ("close", "Close this session and end its agent process"),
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
            local.push(("agents", "Show or hide agents and tasks"));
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
                        "Workspace machine".into()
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
        self.gate.lock.is_none() && (!self.running || category(c) == "mode")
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
            Some(Menu::Profiles) if self.gate.lock.is_none() && !self.running => {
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
            Ok(a) if self.attachments.len() >= MAX_FILES => cx.emit(EditorEvent::Error(format!(
                "{} was not added. A message can have up to {MAX_FILES} attachments.",
                a.name
            ))),
            Ok(a)
                if self.attachments.iter().map(|old| old.size).sum::<usize>() + a.size
                    > MAX_TOTAL =>
            {
                cx.emit(EditorEvent::Error(format!(
                    "{} was not added. Attachments can total up to 20 MiB.",
                    a.name
                )))
            }
            Ok(a) => {
                self.attachments.push(a);
                self.load_thumbnails(cx);
            }
        }
        cx.notify();
    }

    fn paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if !self.can_attach(cx) {
            return;
        }
        let image = accepts(&self.wire, "image");
        let audio = accepts(&self.wire, "audio");
        let remote = self.remote();
        let generation = self.generation;
        let available = MAX_FILES.saturating_sub(self.attachments.len() + self.pending);
        if paths.len() > available {
            cx.emit(EditorEvent::Error(format!(
                "You chose {} files, but {}. A message can have up to {MAX_FILES}.",
                paths.len(),
                match available {
                    0 => "no more fit".into(),
                    1 => "only 1 more fits".into(),
                    n => format!("only {n} more fit"),
                }
            )));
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
        if !self.can_attach(cx) {
            return;
        }
        if let Some(reason) = self
            .blocked()
            .filter(|_| self.pending != 0 || self.gate.lock.is_some())
        {
            self.notice = Some(Notice::Info(reason));
            cx.notify();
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
    fn picker(&mut self, cx: &mut Context<Self>) {
        if !self.can_attach(cx) {
            return;
        }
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
                    if !self.can_attach(cx) {
                        return true;
                    }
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
        self.submit_as(false, w, cx);
    }

    /// Whether a message can either join this turn or wait for its end.
    fn has_choice(&self) -> bool {
        !self.agent
            && !self.gate.beside
            && !self.holding()
            && self.gate.lock.is_none()
            && matches!(self.delivery(), Some(Delivery::Steer | Delivery::AfterTool))
    }

    fn submit_as(&mut self, later: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.execution.progress.is_some() || (!self.has_input(cx) && self.pending == 0) {
            return;
        }
        if self.blocked().is_some() {
            self.refused = true;
            self.notice = None;
            cx.notify();
            return;
        }
        let text = self.input.read(cx).value().to_string();
        let token = text
            .split_whitespace()
            .next()
            .and_then(|s| s.strip_prefix('/'))
            .unwrap_or_default();
        let local = self.extras() == 0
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
        if self.holding() && local {
            self.notice = Some(Notice::Info(format!(
                "/{token} is available once the session is connected."
            )));
            cx.notify();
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
            } else if kind != "model" && self.compact(w) {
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
        let preparing = !self.holding() && self.execution.should_prepare(local, self.running);
        let text = self.composed(cx);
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
            } else if self.holding() {
                EditorEvent::Hold { text, blocks }
            } else {
                EditorEvent::Send {
                    text,
                    blocks,
                    steer: self.running,
                    later: later && self.has_choice(),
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

    // The multi-line input binds Tab to indentation, which traps keyboard users.
    // Tab accepts a suggestion, or else moves focus like everywhere in the app.
    fn tab(&mut self, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        if forward && matches!(self.menu, Some(Menu::Commands(_) | Menu::Files(_))) {
            let options = self.options(cx);
            if !options.is_empty() {
                self.choose(options[self.selected % options.len()].clone(), w, cx);
                cx.stop_propagation();
                return;
            }
        }
        if forward {
            w.focus_next(cx);
        } else {
            w.focus_prev(cx);
        }
        cx.stop_propagation();
    }

    // The input binds the arrows to its caret, and bindings run before key
    // listeners. Menus and history therefore have to take the action first.
    fn arrow(&mut self, up: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.step(up, w, cx) {
            cx.propagate();
            return;
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn step(&mut self, up: bool, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let filter = self.filter.read(cx);
        let searching = filter.focus_handle(cx).is_focused(w);
        let input = self.input.read(cx);
        if (searching && filter.is_composing()) || (!searching && input.is_composing()) {
            return false;
        }
        if self.menu.is_some() {
            let n = self.options(cx).len();
            if n == 0 {
                return false;
            }
            self.select(match (up, searching) {
                (true, true) => self.selected.saturating_sub(1),
                (false, true) => (self.selected + 1).min(n - 1),
                (true, false) => (self.selected + n - 1) % n,
                (false, false) => (self.selected + 1) % n,
            });
            return true;
        }
        let empty = input.text().len() == 0;
        let untouched = empty && self.quotes.list.is_empty();
        if input.selected_range() != (0..0) || (!untouched && self.recall == 0) {
            return false;
        }
        if up && self.recall == 0 {
            self.refresh_history();
        }
        if (up && self.history.is_empty()) || (!up && self.recall == 0) {
            return false;
        }
        self.recall = if up {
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
        let (quotes, text) = quotes::split(text);
        self.quotes = Quotes::new(quotes);
        self.input
            .update(cx, |s, cx| s.set_value(text.clone(), w, cx));
        cx.emit(EditorEvent::Draft(text));
        true
    }

    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let mods = e.keystroke.modifiers;
        let key = e.keystroke.key.as_str();
        let filter = self.filter.read(cx);
        let searching = filter.focus_handle(cx).is_focused(w);
        let input = self.input.read(cx);
        // A toolbar button can hold focus while its menu is open.
        if key == "escape"
            && !searching
            && !input.focus_handle(cx).is_focused(w)
            && self.menu.is_some()
        {
            self.menu = None;
            self.focus(w, cx);
            w.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if (searching && filter.is_composing())
            || (!searching && (!input.focus_handle(cx).is_focused(w) || input.is_composing()))
        {
            return;
        }
        if self
            .resumed
            .is_some_and(|guard| !e.is_held && guard.open(Instant::now()))
        {
            self.resumed = None;
        }
        if self.enter && key == "enter"
            || self.resumed.is_some() && (e.is_held || matches!(key, "escape" | "enter"))
        {
            w.prevent_default();
            cx.stop_propagation();
            return;
        }
        let ctrl = mods.control && !mods.platform;
        let menu_key = matches!(key, "escape" | "enter");
        let menu_options =
            (self.menu.is_some() && menu_key && !(key == "enter" && (mods.shift || mods.alt)))
                .then(|| self.options(cx));
        if let Some(options) = menu_options
            && (searching || self.menu.as_ref().is_some_and(Menu::is_panel) || !options.is_empty())
        {
            let n = options.len();
            match key {
                "escape" => {
                    self.menu = None;
                    self.focus(w, cx);
                }
                "enter"
                    if !mods.shift
                        && !mods.alt
                        && n > 0
                        && (searching || !MOBILE || mods.platform || mods.control) =>
                {
                    if !e.is_held {
                        self.choose(options[self.selected % n].clone(), w, cx);
                    }
                }
                _ => return,
            }
        } else if searching {
            return;
        } else if self.running && key == "escape" && self.gate.waits() && !self.gate.unstoppable {
            // In the request, Esc only cancels that. It must not do more here.
            // Once stopping, the status line already says what happens.
            if self.gate.stopping.is_none() {
                self.notice = Some(Notice::Info(format!(
                    "Esc does not stop the turn while a request waits. {} or use Stop.",
                    self.way_in()
                )));
            }
        } else if self.running
            && !self.gate.unstoppable
            && (key == "escape" || (ctrl && key == "c" && input.selected_range().is_empty()))
        {
            self.stop(cx);
        } else if ctrl && key == "c" && input.selected_range().is_empty() {
            self.clear(w, cx);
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
        } else if key == "enter" && (mods.platform || mods.control) && self.gate.beside {
            // On the page of the main agent this refuses the request.
            self.notice = Some(Notice::Info(format!(
                "Not sent. {} messages this agent. To reject the request, use its own buttons.",
                if MOBILE { "Send" } else { "Enter" }
            )));
        } else if key == "enter"
            && (mods.platform || mods.control)
            && self.gate.asked.is_some()
            && self.has_input(cx)
        {
            if !e.is_held {
                cx.emit(EditorEvent::Redirect);
            }
        } else if key == "enter" && (!MOBILE || mods.platform || mods.control) {
            if !e.is_held {
                self.submit_as(mods.platform || mods.control, w, cx);
            }
        } else {
            return;
        }
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn panel(&self, menu: &Menu, w: &Window, cx: &Context<Self>) -> Option<Div> {
        let image = matches!(menu, Menu::Image(_));
        let panel = col()
            .when_else(
                narrow_composer(w),
                |panel| above_card(panel, 4.).max_h(picker_height(w)),
                |panel| {
                    panel
                        .absolute()
                        .bottom(relative(1.))
                        .mb(px(6.))
                        .when_else(image, |s| s.left(px(-1.)), |s| s.right_0())
                        .w(px(if image { 440. } else { 280. }))
                },
            )
            .occlude()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(EDGE))
            .shadow_lg()
            .p(px(12.))
            .gap(px(10.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.dismiss(cx)));
        match menu {
            Menu::Force => {
                let (scope, end) = self.force?;
                let label = match scope {
                    "global" if self.remote() => "All sessions on that machine".to_owned(),
                    "global" => "All sessions on this computer".to_owned(),
                    "harness" => format!(
                        "All {} sessions",
                        workspace::harness_name(&self.wire["harness"])
                    ),
                    _ => "This session".to_owned(),
                };
                let label = match end {
                    Some(end) => format!("{label}, until {}", settings::clock(end)),
                    None => label,
                };
                let mode = self.config.iter().find(|c| is_mode(c));
                let turn_off = ui::button("disable-force", "Turn off", ui::Kind::Secondary)
                    .label("Turn off force approve")
                    .min_h(px(if touch_targets(w) { 44. } else { 32. }));
                Some(
                    panel
                        .child(mono().text_color(rgb(AMBER)).child("FORCE APPROVE ALL"))
                        .child(label)
                        .child(turn_off.on_click(cx.listener(move |this, _, w, cx| {
                            this.menu = None;
                            this.focus(w, cx);
                            cx.emit(EditorEvent::DisableForce(scope));
                            cx.notify();
                        })))
                        .when_some(mode, |s, mode| {
                            let id = config_id(mode).to_owned();
                            let harness = workspace::harness_name(&self.wire["harness"]);
                            s.child(
                                div()
                                    .pt(px(10.))
                                    .border_t_1()
                                    .border_color(rgb(LINE))
                                    .text_size(scaled(12.5))
                                    .line_height(scaled(18.))
                                    .text_color(rgb(MUTED))
                                    .child(format!(
                                        "{harness}’s own mode is “{}”. Kernel approves what it asks.",
                                        crate::editor::label(mode)
                                    )),
                            )
                            .child(
                                ui::button(
                                    "agent-mode",
                                    format!("Change {harness}’s mode"),
                                    ui::Kind::Quiet,
                                )
                                .min_h(px(if touch_targets(w) { 44. } else { 32. }))
                                .blocked((!self.can_set(mode)).then(|| {
                                    self.gate.lock.map_or(
                                        "This can change when the turn ends.",
                                        Lock::reason,
                                    )
                                }))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    if this.compact(w) {
                                        this.menu = None;
                                        cx.emit(EditorEvent::Configuration(Some(id.clone())));
                                    } else {
                                        this.show(Menu::Config(id.clone()), w, cx);
                                    }
                                })),
                            )
                        }),
                )
            }
            Menu::Usage => {
                let usage = Usage::new(&self.usage);
                let full = usage.nearly_full();
                let color = if full { AMBER } else { TX };
                let note = |text: String| {
                    div()
                        .text_size(scaled(12.5))
                        .line_height(scaled(18.))
                        .text_color(rgb(MUTED))
                        .child(text)
                };
                let compact = self.commands.iter().any(|c| c["name"] == "compact");
                Some(
                    panel
                        .when_some(usage.fraction(), |s, fraction| {
                            s.child(div().text_color(rgb(color)).child(usage.summary()))
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(4.))
                                        .flex_none()
                                        .bg(rgb(EDGE))
                                        .child(div().h_full().w(relative(fraction)).bg(rgb(color))),
                                )
                                .child(note(
                                    "Context is what the agent can work with at once: this \
                                     conversation, files it read and tool results."
                                        .into(),
                                ))
                        })
                        .when(full, |s| {
                            s.child(note(format!(
                                "It is nearly full. {}",
                                if compact {
                                    "Send /compact to make room, or start a new session."
                                } else {
                                    "For a new task, start a new session."
                                }
                            )))
                        })
                        .when_some(usage.total, |s, total| {
                            s.child(note(format!("Tokens used: {}", format_tokens(total))))
                        })
                        .when_some(usage.cost, |s, cost| {
                            s.child(note(format!("Session cost: {cost}")))
                        }),
                )
            }
            Menu::Image(key) => {
                let file = self.attachments.iter().find(|a| &a.key == key)?;
                Some(
                    panel
                        .child(
                            row()
                                .gap(px(10.))
                                .child(
                                    mono()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(file.name.clone()),
                                )
                                .child(
                                    mono()
                                        .flex_none()
                                        .text_color(rgb(MUTED))
                                        .child(file.detail()),
                                ),
                        )
                        .child(match &self.picture {
                            Some(picture) => img(picture.clone())
                                .w_full()
                                .h(px(260.).min(picker_height(w) - px(70.)))
                                .object_fit(ObjectFit::Contain)
                                .into_any_element(),
                            None => mono()
                                .text_color(rgb(MUTED))
                                .child("Loading preview…")
                                .into_any_element(),
                        }),
                )
            }
            _ => None,
        }
    }

    // One line between the prompt and the toolbar: what just happened, why
    // Send is unavailable, or what sending does while the agent works.
    fn status(&self, w: &Window, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let asked = self.gate.lock == Some(Lock::Request);
        let blocked = self
            .blocked()
            .filter(|_| {
                self.pending > 0
                    || self.has_input(cx)
                    || asked && self.gate.stopping.is_none()
                    || matches!(self.gate.lock, Some(Lock::Agent(_)))
            })
            .map(|reason| {
                if asked && !MOBILE {
                    // Stays visible, because nothing else here says how to answer.
                    format!(
                        "Answer the request above · {}",
                        shortcuts::keys(&palette::Command::Answer)
                    )
                } else {
                    reason
                }
            });
        let choose = self.notice.is_none() && blocked.is_none() && self.has_choice();
        let alert = self.refused && blocked.is_some();
        // Text and a request: the one can go out with a refusal of the other.
        let refuse = self.gate.asked.filter(|_| self.has_input(cx));
        let undo = matches!(self.notice, Some(Notice::Cleared { .. }));
        let text = if undo {
            "Draft cleared.".to_owned()
        } else if let Some(Notice::Info(text)) = &self.notice {
            text.clone()
        } else if let Some(asked) = refuse.filter(|_| !alert) {
            self.refusal(asked)
        } else if let Some(reason) = blocked {
            reason
        } else if let Some(at) = self.gate.stopping.filter(|_| !self.has_input(cx)) {
            if at.elapsed() < Duration::from_secs(10) {
                "Stopping…".into()
            } else if MOBILE {
                "The agent hasn’t stopped yet. Press Stop to try again.".into()
            } else {
                format!(
                    "The agent hasn’t stopped yet · {} tries again",
                    self.stop_key()
                )
            }
        } else if self.holding() {
            if !self.has_input(cx) {
                return None;
            }
            self.hold_hint()
        } else if self.gate.beside && self.delivery().is_some() {
            if !self.has_input(cx) {
                return None;
            }
            self.beside_hint()
        } else {
            self.delivery()?.explain(MOBILE, !self.gate.unstoppable)
        };
        let clock = self
            .turn_clock
            .as_ref()
            // The agent waits for the user, and nobody works.
            .filter(|_| self.gate.asked.is_none())
            .map(|(start, _)| timeline::elapsed_label(start.elapsed()));
        // Beside a button, the text would become a narrow column.
        let above = self.compact(w) && self.has_input(cx) && (choose || refuse.is_some());
        Some(
            row()
                .when(above, |s| s.flex_wrap().gap_y(px(4.)))
                .id("composer-status")
                .role(if alert { Role::Alert } else { Role::Status })
                .aria_label(text.clone())
                .min_h(px(24.))
                .px(px(8.))
                .gap(px(10.))
                .child(
                    mono()
                        .min_w_0()
                        .when(above, |s| s.w_full())
                        .text_color(rgb(if alert { AMBER } else { MUTED }))
                        .child(text),
                )
                .when(undo, |s| {
                    s.child(
                        ui::button("undo-clear", "Undo", ui::Kind::Secondary)
                            .label("Undo clearing the draft")
                            .shortcut(shortcuts::format(if cfg!(target_vendor = "apple") {
                                "cmd-z"
                            } else {
                                "ctrl-z"
                            }))
                            .font_family(MONO)
                            .text_size(scaled(11.))
                            .min_h(px(if touch_targets(w) { 44. } else { 24. }))
                            .px(px(8.))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.undo_clear(w, cx);
                            })),
                    )
                })
                .when(choose && self.has_input(cx), |s| {
                    let chord = shortcuts::format(if cfg!(target_vendor = "apple") {
                        "cmd-enter"
                    } else {
                        "ctrl-enter"
                    });
                    s.child(
                        ui::button("send-later", "Send after this turn", ui::Kind::Secondary)
                            .shortcut(chord.clone())
                            .flex_none()
                            .min_h(px(if touch_targets(w) { 44. } else { 24. }))
                            .px(px(8.))
                            .when(!MOBILE, |b| b.child(mono().child(chord)))
                            .on_click(cx.listener(|this, _, w, cx| this.submit_as(true, w, cx))),
                    )
                })
                .when_some(refuse.filter(|_| !undo), |s, asked| {
                    let (label, what) = if asked.question {
                        ("Decline and send", "Declines the question")
                    } else {
                        ("Reject and send", "Rejects the request")
                    };
                    let chord = shortcuts::format(if cfg!(target_vendor = "apple") {
                        "cmd-enter"
                    } else {
                        "ctrl-enter"
                    });
                    s.child(
                        ui::button("refuse-and-send", label, ui::Kind::Secondary)
                            .shortcut(chord.clone())
                            .flex_none()
                            .min_h(px(if touch_targets(w) { 44. } else { 24. }))
                            .px(px(8.))
                            .tooltip(tip(format!(
                                "{what} first, then sends this message. If that ends the turn, the message starts the next one."
                            )))
                            .when(!MOBILE, |b| b.child(mono().child(chord)))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(EditorEvent::Redirect))),
                    )
                })
                .when_some(clock, |s, clock| {
                    s.child(
                        mono()
                            .ml_auto()
                            .flex_none()
                            .text_color(rgb(DIM))
                            .child(clock),
                    )
                }),
        )
    }

    // Not an answer, although a request is open above.
    fn beside_hint(&self) -> String {
        let key = if MOBILE {
            "Send".into()
        } else {
            shortcuts::format("enter")
        };
        format!("{key} messages this agent. The request stays open.")
    }

    // What Send does while no agent is connected.
    fn hold_hint(&self) -> String {
        if MOBILE {
            "Stays here until you choose to send it".into()
        } else {
            format!(
                "{} keeps it here until you choose to send it",
                shortcuts::format("enter")
            )
        }
    }

    fn attachment_strip(&self, w: &Window, cx: &Context<Self>) -> Div {
        let touch = touch_targets(w);
        let height = px(if touch { 44. } else { 36. });
        let total: usize = self.attachments.iter().map(|a| a.size).sum();
        let chips = row()
            .id("attachments")
            .flex_wrap()
            .gap(px(6.))
            .when(narrow_composer(w), |row| {
                row.max_h(px(112.)).overflow_y_scroll()
            })
            .children(self.attachments.iter().enumerate().map(|(i, file)| {
                let picture = file.is_image().then(|| {
                    div()
                        .size(px(28.))
                        .flex_none()
                        .bg(rgb(EDGE))
                        .overflow_hidden()
                        .when_some(file.thumbnail.clone(), |s, picture| {
                            s.child(img(picture).size_full().object_fit(ObjectFit::Cover))
                        })
                });
                let text = col()
                    .child(
                        mono()
                            .max_w(px(165.))
                            .truncate()
                            .line_height(scaled(15.))
                            .child(file.name.clone()),
                    )
                    .child(
                        mono()
                            .line_height(scaled(14.))
                            .text_color(rgb(MUTED))
                            .child(file.detail()),
                    );
                let content = if file.is_image() {
                    let key = file.key.clone();
                    ui::control(
                        ("attachment", i),
                        Role::Button,
                        format!("Preview {}, {}", file.name, file.detail()),
                    )
                    .h_full()
                    .px(px(6.))
                    .gap(px(8.))
                    .hover(|s| s.bg(rgb(HOVER)))
                    .children(picture)
                    .child(text)
                    .tooltip(tip("Preview"))
                    .on_click(
                        cx.listener(move |this, _, w, cx| this.show_image(key.clone(), w, cx)),
                    )
                    .into_any_element()
                } else {
                    let path = file.key.clone();
                    row()
                        .id(("attachment", i))
                        .h_full()
                        .px(px(8.))
                        .child(text)
                        .when(!MOBILE && file.size == 0, |s| s.tooltip(tip(path)))
                        .into_any_element()
                };
                let name = format!("Remove {}", file.name);
                row()
                    .h(height)
                    .flex_none()
                    .border_1()
                    .border_color(rgb(EDGE))
                    .child(content)
                    .child(
                        ui::icon_button(("remove-attachment", i), "x", name)
                            .size(height - px(2.))
                            .on_click(cx.listener(move |this, event: &ClickEvent, w, cx| {
                                if i < this.attachments.len() {
                                    this.attachments.remove(i);
                                    if matches!(this.menu, Some(Menu::Image(_))) {
                                        this.menu = None;
                                    }
                                    // Its button is gone, so keyboard focus needs a home.
                                    if event.is_keyboard() {
                                        this.focus(w, cx);
                                    }
                                    cx.notify();
                                }
                            })),
                    )
            }));
        let mut count = format!("{} of {MAX_FILES} files", self.attachments.len());
        if total > 0 {
            count = format!("{count} · {} of 20 MiB", format_size(total));
        }
        col()
            .gap(px(4.))
            .mb(px(6.))
            .child(chips)
            .child(mono().px(px(8.)).text_color(rgb(MUTED)).child(count))
    }

    // Shown while files are held over the composer.
    fn drop_target(&self) -> Div {
        let left = MAX_FILES.saturating_sub(self.attachments.len() + self.pending);
        let (title, limit) = match left {
            0 => (
                "Attachment limit reached",
                format!("Remove a file first. A message can have up to {MAX_FILES}."),
            ),
            MAX_FILES => (
                "Drop to attach",
                format!("Up to {MAX_FILES} files, 10 MiB each, 20 MiB in total"),
            ),
            n => (
                "Drop to attach",
                format!("{n} more can be added, 10 MiB each, 20 MiB in total"),
            ),
        };
        col()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .bg(rgb(PANEL))
            .border_1()
            .border_dashed()
            .border_color(rgb(TX))
            .invisible()
            .drag_over::<ExternalPaths>(|s, _, _, _| s.visible())
            .child(div().text_color(rgb(TX)).child(title))
            .child(mono().text_color(rgb(MUTED)).child(limit))
    }

    fn popup(&self, w: &Window, cx: &Context<Self>) -> Option<Div> {
        let menu = self.menu.as_ref()?;
        if *menu == Menu::Model {
            return Some(self.model_menu(w, cx));
        }
        if menu.is_panel() {
            return self.panel(menu, w, cx);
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
            Menu::Force | Menu::Usage | Menu::Image(_) => unreachable!(),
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
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.dismiss(cx)))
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
                            .text_size(scaled(14.)),
                    )
                })
                .when_some(manage, |s, action| {
                    s.child(
                        ui::control("session-settings", Role::Button, action)
                            .p(px(7.))
                            .min_h(px(if touch_targets(w) { 44. } else { 32. }))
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
                        .role(Role::ListBox)
                        .aria_label(heading.to_owned())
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
                                .when(i == self.selected, |s| s.bg(rgb(HOVER)))
                                .hover(|s| s.bg(rgb(HOVER)))
                                .child(
                                    mono()
                                        .text_size(scaled(12.5))
                                        .min_w_0()
                                        .truncate()
                                        .text_color(rgb(TX))
                                        .child(item.title.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(scaled(12.))
                                        .truncate()
                                        .when(!suggestions, |s| s.text_right())
                                        .text_color(rgb(if suggestions { DIM } else { MUTED }))
                                        .child(item.detail.clone()),
                                )
                                .when(item.current, |s| s.child(icon("check", 14., GREEN)))
                                .role(Role::ListBoxOption)
                                .aria_label(if item.detail.is_empty() {
                                    item.title.clone()
                                } else {
                                    format!("{}, {}", item.title, item.detail)
                                })
                                .aria_selected(item.current)
                                .when(i == self.selected, |s| s.aria_active_descendant())
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.choose(item.clone(), w, cx)
                                }))
                        })),
                ),
        )
    }

    /// The settings are in one sheet. Larger text needs more room to show them.
    /// Whether the session runs on another machine.
    fn remote(&self) -> bool {
        MOBILE || self.wire["remote"] == true || !string(&self.wire["host"]).is_empty()
    }

    fn compact(&self, w: &Window) -> bool {
        self.toolbar_width <= scaled(740.).to_pixels(w.rem_size())
    }

    fn toolbar(&self, w: &Window, cx: &Context<Self>) -> Div {
        let width = self.toolbar_width;
        let compact = self.compact(w);
        let narrow = narrow_composer(w);
        let (model, settings) = toolbar_pickers(&self.config);
        // The Mode control shows the rule in force, so it needs no second one.
        let mode_forced = self.force.is_some() && !compact && settings.iter().any(|c| is_mode(c));
        let has_settings = model.is_some() || !settings.is_empty();
        // Details give way to the mode, which says whether you will be asked.
        let has_profiles = has_settings && !compact && !self.running && self.gate.lock.is_none();
        let mode = settings.iter().copied().find(|c| is_mode(c));
        let settings: Vec<_> = settings.into_iter().filter(|c| !is_mode(c)).collect();
        let harness = workspace::harness_name(&self.wire["harness"]);
        let model_name = model.map(label).unwrap_or_else(|| harness.to_owned());
        let can_switch =
            self.gate.lock.is_none() && !self.running && (model.is_some() || !self.preview);
        let usage = Usage::new(&self.usage);
        let meter_padding = px(if narrow || width <= px(440.) { 3. } else { 8. });
        let caret = || mono().mt(px(-4.)).text_color(rgb(DIM)).child("⌄");
        let has_input = self.has_input(cx);
        let delivery = self.delivery();
        let action = if self.holding() {
            "Send later"
        } else if self.gate.beside {
            "Message agent"
        } else {
            delivery.map_or("Send", Delivery::action)
        };
        let hint = if self.holding() {
            self.hold_hint()
        } else if self.gate.beside {
            self.beside_hint()
        } else {
            delivery.map_or_else(
                || format!("Send ({})", shortcuts::format("enter")),
                |d| d.explain(false, !self.gate.unstoppable),
            )
        };
        let send_blocked = self
            .blocked()
            .or_else(|| (!has_input).then(|| "Type a message or attach a file to send.".into()));
        let touch = touch_targets(w);
        let size = px(if touch { ui::TOUCH } else { 28. });
        // Touch has no tooltip, so a tap puts the reason in the status line.
        let unavailable = self
            .gate
            .lock
            .map_or("This can change when the turn ends.", Lock::reason);
        let gated = |control: ui::Control, enabled: bool| {
            control
                .blocked((!MOBILE && !enabled).then_some(unavailable))
                .when(MOBILE && !enabled, |s| s.opacity(0.5))
        };
        let explain = move |this: &mut Self, cx: &mut Context<Self>| {
            this.notice = Some(Notice::Info(unavailable.into()));
            cx.notify();
        };
        let picker = |id: ElementId, name: String| {
            ui::control(id, Role::Button, name)
                .h(size)
                .px(px(if narrow { 4. } else { 8. }))
                .gap(px(if narrow { 3. } else { 6. }))
                .border_1()
                .border_color(transparent_black())
                .hover(|s| s.border_color(rgb(EDGE)))
        };
        let config_control = |id: ElementId, c: &Value| {
            let enabled = self.can_set(c);
            let option = config_id(c).to_owned();
            let toggle = c["currentValue"].as_bool();
            let value = label(c);
            if mode_forced && is_mode(c) {
                let name = format!("Mode: Force approve is on. {harness}’s own mode is {value}");
                return picker(id, name)
                    .flex_none()
                    .tooltip(tip("Tool requests are approved without asking you"))
                    .aria_expanded(self.menu == Some(Menu::Force))
                    // Large text has no room for both.
                    .when(width > scaled(700.).to_pixels(w.rem_size()), |s| {
                        s.child(mono().text_color(rgb(MUTED)).child("Mode"))
                    })
                    .child(approval_bolt(true))
                    .child(mono().text_color(rgb(AMBER)).child("Force approve"))
                    .child(caret())
                    .on_click(cx.listener(|this, _, w, cx| this.show(Menu::Force, w, cx)));
            }
            let title = match category(c) {
                "thought_level" => "Effort",
                "mode" => "Mode",
                _ => string(&c["name"]),
            }
            .to_owned();
            let name = if toggle.is_some() {
                title.clone()
            } else {
                format!("{title}: {value}")
            };
            gated(picker(id, name.clone()), enabled)
                // A long value ends in an ellipsis instead of being cut.
                .map(|s| {
                    if is_mode(c) {
                        s.flex_none()
                    } else {
                        s.min_w_0()
                    }
                })
                .when(enabled, |s| s.tooltip(tip(name)))
                .when_some(toggle, |s, on| s.role(Role::Switch).toggled(on))
                .when(toggle.is_none(), |s| {
                    s.aria_expanded(self.menu == Some(Menu::Config(option.clone())))
                        .child(mono().flex_none().text_color(rgb(MUTED)).child(title))
                })
                .child(
                    mono()
                        .text_color(rgb(if toggle.is_some() { MUTED } else { TX }))
                        .when(!is_mode(c), |s| s.max_w(px(170.)).min_w_0().truncate())
                        .child(value),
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
                        explain(this, cx);
                    } else if let Some(on) = toggle {
                        cx.emit(EditorEvent::Config {
                            id: option.clone(),
                            value: (!on).into(),
                        });
                    } else {
                        this.show(Menu::Config(option.clone()), w, cx);
                    }
                }))
        };
        // An agent that never connected has no model to show.
        let shows_model =
            !model_name.is_empty() && !self.agent && !self.wire["sessionId"].is_null();
        // What the names of the model and the mode need, next to the buttons.
        let stacked = compact && shows_model && {
            let mode = match self.force {
                Some(_) => "Force approve".chars().count(),
                None => mode.map_or(0, |mode| label(mode).chars().count()),
            };
            let letters =
                scaled(7.4).to_pixels(w.rem_size()) * (model_name.chars().count() + mode) as f32;
            let machine = if self.execution.hosts.is_empty() {
                0.
            } else {
                130.
            };
            width < letters + size * 4. + px(76. + machine)
        };
        let model_control = shows_model.then(|| {
            gated(
                picker(
                    "harness-model".into(),
                    format!("Model: {model_name}, {harness}"),
                ),
                can_switch,
            )
            .min_w_0()
            .map(|s| {
                if stacked {
                    s.max_w_full()
                } else {
                    s.max_w(px(260.))
                }
            })
            .tooltip(tip("Change model or harness"))
            .aria_expanded(self.menu == Some(Menu::Model))
            .child(harness_icon(
                workspace::harness_id(&self.wire["harness"]),
                14.,
                MUTED,
            ))
            .child(
                mono()
                    .when(narrow, |s| s.text_size(scaled(12.)))
                    .text_color(rgb(TX))
                    .min_w_0()
                    .truncate()
                    .child(model_name),
            )
            .child(caret())
            .on_click(cx.listener(move |this, _, w, cx| {
                if can_switch {
                    this.show(Menu::Model, w, cx);
                } else {
                    explain(this, cx);
                }
            }))
        });
        let configuration = (compact && has_settings).then(|| {
            ui::control(
                "configuration",
                Role::Button,
                match mode {
                    Some(mode) => format!("Session settings. Mode: {}", label(mode)),
                    None => "Session settings".into(),
                },
            )
            .flex_none()
            .h(size)
            .min_w(size)
            .justify_center()
            .gap(px(6.))
            .px(px(if narrow { 4. } else { 8. }))
            .hover(|s| s.bg(rgb(HOVER)))
            .tooltip(tip("Session settings"))
            .child(icon("sliders", 16., MUTED))
            // While Kernel approves everything, the bolt says so instead.
            .children(mode.filter(|_| self.force.is_none()).map(|mode| {
                mono()
                    .when(narrow, |s| s.text_size(scaled(12.)))
                    .text_color(rgb(TX))
                    .child(label(mode))
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.emit(EditorEvent::Configuration(None));
                cx.notify();
            }))
        });
        let force_control = (self.force.is_some() && !mode_forced).then(|| {
            ui::control("force-approval", Role::Button, "Force approve is on")
                .flex_none()
                .h(size)
                .min_w(size)
                .justify_center()
                .px(meter_padding)
                .gap(px(6.))
                .font_family(MONO)
                .text_size(scaled(11.5))
                .text_color(rgb(AMBER))
                .hover(|s| s.bg(rgb(HOVER)))
                .tooltip(tip("Tool requests are approved without asking you"))
                .child(approval_bolt(false))
                .when(!compact || mode.is_some(), |s| s.child("Force approve"))
                .on_click(cx.listener(|this, _, w, cx| this.show(Menu::Force, w, cx)))
        });
        let (names, model_control, configuration, force_control) = if stacked {
            let names = row()
                .w_full()
                .flex_wrap()
                .mt(px(4.))
                .gap(px(2.))
                .children(model_control)
                .children(configuration)
                .children(force_control);
            (Some(names), None, None, None)
        } else {
            (None, model_control, configuration, force_control)
        };
        let bar = row()
            .w_full()
            .mt(px(if narrow { 4. } else { 8. }))
            .gap(px(2.))
            .when(self.agent, |s| s.child(div().flex_1()))
            .when(!self.agent && (!MOBILE || cfg!(target_os = "ios")), |s| {
                s.child(
                    ui::icon_button("attach", "plus", "Attach files")
                        .size(size)
                        .tooltip(tip(format!(
                            "Attach up to {MAX_FILES} files, 10 MiB each, 20 MiB in total"
                        )))
                        .on_click(cx.listener(|this, _, _, cx| this.picker(cx))),
                )
            })
            .when(!self.execution.hosts.is_empty(), |bar| {
                let show_label = width > px(410.);
                let label = self.execution.label().to_owned();
                let remote = self.execution.selected != self.execution.current;
                let name = format!("Run on {label}");
                bar.child(
                    picker("execution-machine".into(), name.clone())
                        .flex_none()
                        .min_w(size)
                        .justify_center()
                        .tooltip(tip(name))
                        .aria_expanded(self.menu == Some(Menu::Execution))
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
            .children(model_control.map(|control| {
                if compact {
                    row().min_w_0().flex_1().child(control).into_any_element()
                } else {
                    control.into_any_element()
                }
            }))
            .when(
                compact && !self.agent && (stacked || self.wire["sessionId"].is_null()),
                |s| s.child(div().flex_1()),
            )
            .children(configuration)
            .when(!compact && !self.agent, |bar| {
                bar.children(mode.map(|c| config_control("config-mode".into(), c)))
                    .child(
                        row()
                            .id("config-bar")
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap(px(2.))
                            .children(
                                settings
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, c)| config_control(("config", i).into(), c)),
                            ),
                    )
            })
            .when(has_profiles, |s| {
                s.child(
                    picker("profiles".into(), "Apply or save a profile".into())
                        .flex_none()
                        .tooltip(tip("Apply or save a profile"))
                        .aria_expanded(self.menu == Some(Menu::Profiles))
                        .child(mono().text_color(rgb(MUTED)).child("Profile"))
                        .child(caret())
                        .on_click(cx.listener(|this, _, w, cx| this.show(Menu::Profiles, w, cx))),
                )
            })
            .children(force_control)
            .when(!usage.is_empty(), |s| {
                let summary = usage.summary();
                s.child(
                    ui::control("usage", Role::Button, summary.clone())
                        .flex_none()
                        .h(size)
                        .min_w(size)
                        .justify_center()
                        .gap(px(6.))
                        .px(meter_padding)
                        .hover(|s| s.bg(rgb(HOVER)))
                        .tooltip(tip(summary))
                        .aria_expanded(self.menu == Some(Menu::Usage))
                        .when_some(usage.fraction(), |s, f| s.child(usage_ring(f)))
                        .when_some(usage.label(width), |s, text| {
                            s.child(
                                mono()
                                    .text_color(rgb(if usage.nearly_full() { AMBER } else { DIM }))
                                    .child(text),
                            )
                        })
                        .on_click(cx.listener(|this, _, w, cx| this.show(Menu::Usage, w, cx))),
                )
            })
            .when(self.running && !self.gate.unstoppable, |s| {
                s.child(
                    ui::icon_button("cancel", "stop", "Stop the agent")
                        .shortcut(self.stop_key())
                        .size(size)
                        .ml(px(4.))
                        .border_1()
                        .border_color(rgb(MUTED))
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                )
            })
            .child(
                ui::control("send", Role::Button, action)
                    .shortcut(shortcuts::format("enter"))
                    .flex_none()
                    .h(size)
                    .min_w(size)
                    .ml(px(if touch { 8. } else { 4. }))
                    .justify_center()
                    .gap(px(5.))
                    .bg(rgb(TX))
                    .group("send")
                    .text_color(rgb(BG))
                    .hover(|s| s.bg(amber_fill()).text_color(rgb(ON_AMBER)))
                    .tooltip(tip(hint))
                    .blocked(send_blocked)
                    .child(icon("up", 16., BG).group_hover("send", |s| s.text_color(rgb(ON_AMBER))))
                    .when(
                        (delivery.is_some() || self.holding()) && width > px(440.),
                        |s| s.pl(px(8.)).pr(px(10.)).child(mono().child(action)),
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
            );
        col().w_full().children(names).child(bar)
    }
}

fn is_mode(config: &Value) -> bool {
    category(config) == "mode" && !config["currentValue"].is_boolean()
}

fn composer_placeholder(wire: &Value, delivery: Option<Delivery>, touch: bool) -> String {
    match delivery {
        Some(Delivery::Steer) => return "Add to this turn".into(),
        Some(_) => return "Write the next message".into(),
        None if touch => return "Ask anything".into(),
        None => {}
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
        // A message cannot go out before the answer, so do not offer to steer.
        let delivery = self
            .delivery()
            .filter(|_| self.gate.lock != Some(Lock::Request));
        let placeholder = if self.gate.asked.is_some() {
            "Or say what to do instead".to_owned()
        } else if self.holding() {
            "Write a message to send later".into()
        } else if self.agent {
            "Message this agent".into()
        } else {
            composer_placeholder(&self.wire, delivery, MOBILE)
        };
        if self.placeholder != placeholder {
            self.placeholder = placeholder.clone();
            self.input
                .update(cx, |state, cx| state.set_placeholder(placeholder, w, cx));
        }
        let entity = cx.weak_entity();
        let focused = self.input.read(cx).focus_handle(cx).is_focused(w) || self.menu.is_some();
        let editor = Textarea::new(&self.input)
            .aria_label("Message")
            .xsmall()
            .appearance(false)
            .bordered(false)
            .p_0()
            .font_family(SANS)
            .text_size(scaled(if MOBILE { 16. } else { 14.5 }))
            .line_height(scaled(23.))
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
            .capture_key_up(cx.listener(|this, _: &KeyUpEvent, _, _| this.enter = false))
            .capture_action(cx.listener(|this, _: &MoveUp, w, cx| this.arrow(true, w, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, w, cx| this.arrow(false, w, cx)))
            .capture_action(cx.listener(|this, _: &IndentInline, w, cx| this.tab(true, w, cx)))
            .capture_action(cx.listener(|this, _: &OutdentInline, w, cx| this.tab(false, w, cx)))
            .capture_action(cx.listener(|this, _: &Undo, w, cx| {
                if this.undo_clear(w, cx) || this.replay_quote(true, true, cx) {
                    cx.stop_propagation();
                } else {
                    cx.propagate();
                }
            }))
            .capture_action(cx.listener(|this, _: &Redo, _, cx| {
                if this.replay_quote(false, true, cx) {
                    cx.stop_propagation();
                } else {
                    cx.propagate();
                }
            }))
            // The text has nothing left to undo.
            .on_action(cx.listener(|this, _: &Undo, _, cx| {
                if !this.replay_quote(true, false, cx) {
                    cx.propagate();
                }
            }))
            .on_drop(
                cx.listener(|this, paths: &ExternalPaths, _, cx| this.paths(paths.paths(), cx)),
            )
            .when(!self.quotes.list.is_empty(), |s| {
                s.child(self.quote_strip(w, cx))
            })
            .when(!self.attachments.is_empty(), |s| {
                s.child(self.attachment_strip(w, cx))
            })
            .child(div().px(px(6.)).min_h(px(46.)).child(editor))
            .children(self.status(w, cx))
            .child(self.toolbar(w, cx))
            .child(self.drop_target())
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
    use gpui_kit::px;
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
    fn usage_formats_currency_symbols_and_keeps_unknown_codes() {
        for (currency, expected) in [
            ("USD", "$2.413"),
            ("EUR", "€2.413"),
            ("GBP", "£2.413"),
            ("CHF", "2.413 CHF"),
            ("", "2.413"),
        ] {
            let usage =
                super::Usage::new(&json!({"cost": {"amount": 2.413, "currency": currency}}));
            assert_eq!(usage.cost.as_deref(), Some(expected));
        }
    }

    #[test]
    fn usage_shows_context_budget_and_caps_the_ring() {
        let usage = |v| super::Usage::new(&v);
        let meter = usage(json!({"used": 63250, "size": 272000, "totalTokens": 1000000}));
        assert_eq!(meter.fraction(), Some(63250. / 272000.));
        assert_eq!(meter.label(px(700.)).as_deref(), Some("63k / 272k"));
        assert_eq!(meter.label(px(420.)).as_deref(), Some("23%"));
        assert_eq!(meter.label(px(300.)), None);
        assert_eq!(meter.summary(), "Context 23% full: 63k of 272k tokens");
        assert_eq!(
            usage(json!({"used": 101, "size": 100})).fraction(),
            Some(1.)
        );
        // Without a ring, every width still shows a number.
        let meter = usage(json!({"totalTokens": 1200}));
        assert_eq!(meter.fraction(), None);
        assert_eq!(meter.label(px(700.)).as_deref(), Some("1.2k tokens"));
        assert_eq!(meter.label(px(300.)).as_deref(), Some("1.2k"));
        assert!(usage(json!({})).is_empty());
    }

    #[test]
    fn delivery_matches_what_the_session_does_with_a_message() {
        use super::Delivery;
        let mut wire = json!({"info":{"name":"other"},"capabilities":{"session":{}}});
        assert_eq!(Delivery::new(&wire, false, true), Delivery::AfterTurn);
        // Every v2 agent takes a prompt during a turn.
        wire["protocolVersion"] = json!(2);
        assert_eq!(Delivery::new(&wire, true, false), Delivery::Steer);
        wire["protocolVersion"] = json!(1);
        assert_eq!(Delivery::new(&wire, true, false), Delivery::AfterTurn);
        wire["capabilities"]["session"] = json!({"prompt":{"delivery":{"steer":{}}}});
        assert_eq!(Delivery::new(&wire, false, true), Delivery::Steer);
        assert_eq!(Delivery::new(&wire, true, true), Delivery::AfterTool);
        wire["info"]["name"] = json!("kit");
        assert_eq!(Delivery::new(&wire, true, true), Delivery::Steer);
        wire["capabilities"]["session"] = json!({"inject":{
            "modes":["steer"], "steerInStream":["finish"], "pending":{"replace":true}
        }});
        assert_eq!(Delivery::new(&wire, true, true), Delivery::Steer);
        assert_eq!(Delivery::new(&wire, true, false), Delivery::AfterTool);
    }

    #[test]
    fn gate_names_the_reason_a_session_cannot_take_a_message() {
        use super::{Gate, Lock};
        let mut session = super::Session::default();
        let lock = |s: &super::Session, configuring| Gate::new(s, configuring).lock;
        assert_eq!(lock(&session, false), Some(Lock::Offline));
        session.connecting = true;
        assert_eq!(lock(&session, false), Some(Lock::Connecting));
        session.connecting = false;
        session.alias = "a".into();
        session.wire = json!({"sessionId":"s"});
        assert_eq!(lock(&session, false), None);
        assert_eq!(lock(&session, true), Some(Lock::Settings));
        session.state.pending.push(json!({"kind":"elicitation"}));
        assert_eq!(lock(&session, true), Some(Lock::Request));
    }

    #[test]
    fn previews_are_bounded_and_reject_damaged_images() {
        use super::{Engine, STANDARD};
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(400, 200, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let data = STANDARD.encode(png.into_inner());
        let small = super::decode_preview(&data, 96).unwrap();
        assert_eq!((small.size(0).width.0, small.size(0).height.0), (96, 48));
        assert_eq!(small.as_bytes(0).unwrap()[..4], [30, 20, 10, 255]);
        let large = super::decode_preview(&data, 1200).unwrap();
        assert_eq!(large.size(0).width.0, 400);
        assert!(super::decode_preview("YWJj", 96).is_none());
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

    use gpui_kit::{Entity, Focusable as _, TestAppContext, VisualTestContext};

    // Set the wire directly. `sync` would point history at the user's store.
    fn composer(cx: &mut TestAppContext) -> (Entity<super::Editor>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
        let built = slot.clone();
        let window = cx.add_window(move |w, cx| {
            let editor = super::AppContext::new(cx, |cx| super::Editor::new(w, cx));
            editor.update(cx, |ed, cx| {
                ed.wire = json!({"sessionId":"s","info":{"name":"kit"},"harness":{},
                    "capabilities":{"session":{"prompt":{"image":{}}}}});
                ed.gate = super::Gate::default();
                ed.focus(w, cx);
            });
            *built.borrow_mut() = Some(editor.clone());
            gpui_kit::component::Root::new(editor, w, cx)
        });
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        cx.run_until_parked();
        (slot.take().unwrap(), cx)
    }

    fn text(editor: &Entity<super::Editor>, cx: &mut VisualTestContext) -> String {
        editor.read_with(cx, |ed, cx| ed.input.read(cx).value().to_string())
    }

    #[gpui_kit::test]
    fn tab_leaves_the_prompt_but_accepts_a_suggestion(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        let focused = |cx: &mut VisualTestContext| {
            let input = editor.read_with(cx, |ed, _| ed.input.clone());
            cx.update(|w, cx| input.read(cx).focus_handle(cx).is_focused(w))
        };
        cx.simulate_keystrokes("h i tab");
        assert_eq!((text(&editor, cx).as_str(), focused(cx)), ("hi", false));
        cx.simulate_keystrokes("shift-tab");
        assert_eq!((text(&editor, cx).as_str(), focused(cx)), ("hi", true));
        cx.simulate_keystrokes("backspace backspace / down");
        assert_eq!(editor.read_with(cx, |ed, _| ed.selected), 1);
        cx.simulate_keystrokes("tab");
        assert_eq!(
            (text(&editor, cx).as_str(), focused(cx)),
            ("/sessions ", true)
        );
    }

    fn quoted(path: &str) -> super::Quote {
        super::Quote {
            path: path.into(),
            lines: "line 1".into(),
            text: format!("{path}, line 1:\n```diff\n+x\n```\n"),
        }
    }

    const UNDO: &str = if cfg!(target_vendor = "apple") {
        "cmd-z"
    } else {
        "ctrl-z"
    };

    #[gpui_kit::test]
    fn a_quote_sits_above_the_text_and_goes_out_with_it(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        let heard = listen(&editor, cx);
        let (a, b) = (quoted("src/a.rs"), quoted("src/b.rs"));
        cx.simulate_input("Why");
        for quote in [&a, &b, &a] {
            editor.update_in(cx, |ed, w, cx| ed.quote(quote.clone(), w, cx));
        }
        cx.simulate_input("?");
        assert_eq!(text(&editor, cx), "Why?");
        editor.read_with(cx, |ed, _| {
            assert_eq!(ed.quotes.list.len(), 2, "the same lines are added once");
            assert!(ed.history.is_empty());
        });
        assert!(heard.take().is_empty(), "nothing is sent");
        cx.simulate_keystrokes("enter");
        assert_eq!(heard.take(), [format!("send {}\n{}\nWhy?", a.text, b.text)]);
        editor.read_with(cx, |ed, cx| assert!(!ed.has_input(cx)));

        // Lines alone are a message too.
        editor.update_in(cx, |ed, w, cx| ed.quote(a.clone(), w, cx));
        cx.simulate_keystrokes("enter");
        assert_eq!(heard.take(), [format!("send {}", a.text)]);
    }

    #[gpui_kit::test]
    fn undo_takes_back_quotes_and_text_in_the_order_they_came(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        let state = |cx: &mut VisualTestContext| {
            let quotes = editor.read_with(cx, |ed, _| ed.quotes.list.len());
            (text(&editor, cx), quotes)
        };
        editor.update_in(cx, |ed, w, cx| ed.quote(quoted("a.rs"), w, cx));
        cx.simulate_input("x");
        assert_eq!(state(cx), ("x".into(), 1));
        cx.simulate_keystrokes(UNDO);
        assert_eq!(state(cx), (String::new(), 1));
        cx.simulate_keystrokes(UNDO);
        assert_eq!(state(cx), (String::new(), 0));
        cx.simulate_keystrokes(if cfg!(target_vendor = "apple") {
            "cmd-shift-z"
        } else {
            "ctrl-shift-z"
        });
        assert_eq!(state(cx), (String::new(), 1));

        // Remove it, and think again.
        editor.update(cx, |ed, cx| ed.unquote(0, cx));
        assert_eq!(state(cx).1, 0);
        cx.simulate_keystrokes(UNDO);
        assert_eq!(state(cx).1, 1);

        // Clearing the draft clears both, and undo brings both back.
        cx.simulate_input("y");
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(state(cx), (String::new(), 0));
        cx.simulate_keystrokes(UNDO);
        assert_eq!(state(cx), ("y".into(), 1));
    }

    #[gpui_kit::test]
    fn quotes_survive_storage_and_come_back_with_a_returned_message(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        editor.update_in(cx, |ed, w, cx| ed.quote(quoted("a.rs"), w, cx));
        let files = editor.read_with(cx, |ed, _| ed.draft_files());
        assert!(files.count() == 1 && files.stamp() != 0);
        let stored = serde_json::to_string(&files).unwrap();
        let message = editor.read_with(cx, |ed, cx| ed.composed(cx));

        cx.update(|w, cx| {
            editor.update(cx, |ed, cx| {
                ed.set_draft("Why?".into(), w, cx);
                assert!(ed.quotes.list.is_empty());
                ed.restore_files(serde_json::from_str(&stored).unwrap(), cx);
                assert_eq!(ed.quotes.list, [quoted("a.rs")]);
                assert_eq!(ed.draft_stamp(), files.stamp());

                ed.set_draft(String::new(), w, cx);
                let back = ed.restore_prompt(format!("{message}\nWhy?"), vec![], w, cx);
                assert_eq!(back.as_deref(), Some("Why?"));
                assert_eq!(ed.quotes.list, [quoted("a.rs")]);
                // A draft of only a quote is still a draft.
                ed.input.update(cx, |s, cx| s.set_value("", w, cx));
                assert_eq!(ed.restore_prompt("other".into(), vec![], w, cx), None);
            })
        });
        // Files saved before there were quotes.
        let old: super::DraftFiles = serde_json::from_str("{\"mentions\":[\"a\"]}").unwrap();
        assert_eq!(old.count(), 0);
    }

    #[gpui_kit::test]
    fn arrows_recall_history_only_from_an_empty_prompt(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        editor.update(cx, |ed, _| ed.history = vec!["new".into(), "old".into()]);
        cx.simulate_keystrokes("up up");
        assert_eq!(text(&editor, cx), "old");
        cx.simulate_keystrokes("down");
        assert_eq!(text(&editor, cx), "new");
        cx.simulate_keystrokes("x up");
        assert_eq!(text(&editor, cx), "xnew");
    }

    #[gpui_kit::test]
    fn clearing_can_be_undone_with_attachments_until_the_next_edit(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        let attach = |cx: &mut VisualTestContext| {
            editor.update(cx, |ed, _| {
                ed.attachments =
                    vec![Attachment::read("/a.rs".into(), false, false, false).unwrap()]
            })
        };
        let files = |cx: &mut VisualTestContext| editor.read_with(cx, |ed, _| ed.attachments.len());
        let undo = if cfg!(target_vendor = "apple") {
            "cmd-z"
        } else {
            "ctrl-z"
        };
        cx.simulate_keystrokes("h i");
        attach(cx);
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!((text(&editor, cx).as_str(), files(cx)), ("", 0));
        cx.simulate_keystrokes(undo);
        assert_eq!((text(&editor, cx).as_str(), files(cx)), ("hi", 1));
        cx.simulate_keystrokes("ctrl-c x");
        cx.simulate_keystrokes(undo);
        assert_eq!(files(cx), 0);
    }

    #[gpui_kit::test]
    fn a_refused_send_keeps_the_draft_and_says_why(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        cx.simulate_keystrokes("h i");
        editor.update(cx, |ed, _| ed.gate.lock = Some(super::Lock::Request));
        cx.simulate_keystrokes("enter");
        assert_eq!(text(&editor, cx), "hi");
        assert!(editor.read_with(cx, |ed, _| ed.refused && ed.blocked().is_some()));

        // A harness that cannot take an attachment says which one to remove.
        editor.update(cx, |ed, _| {
            ed.gate = super::Gate::default();
            let song = Attachment::media("k".into(), "a.wav".into(), "audio/wav", b"x", false);
            ed.attachments = vec![song.unwrap()];
            assert!(ed.blocked().unwrap().contains("Remove a.wav"));
        });
    }

    type Heard = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

    // What the composer asked the app to do.
    fn listen(editor: &Entity<super::Editor>, cx: &mut VisualTestContext) -> Heard {
        let heard = Heard::default();
        let log = heard.clone();
        cx.update(|_, cx| {
            cx.subscribe(editor, move |_, event, _| {
                log.borrow_mut().push(match event {
                    super::EditorEvent::Send {
                        text, later: true, ..
                    } => format!("later {text}"),
                    super::EditorEvent::Send { text, .. } => format!("send {text}"),
                    super::EditorEvent::Hold { text, .. } => format!("hold {text}"),
                    super::EditorEvent::Cancel => "stop".into(),
                    _ => return,
                })
            })
            .detach()
        });
        heard
    }

    #[gpui_kit::test]
    fn an_offline_message_is_held_and_an_ended_session_takes_none(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        let heard = listen(&editor, cx);
        editor.update(cx, |ed, _| ed.gate.lock = Some(super::Lock::Offline));
        cx.simulate_keystrokes("h i enter");
        assert_eq!(heard.take(), ["hold hi"]);
        assert_eq!(text(&editor, cx), "");
        // A command needs the agent now, so it is not kept for later.
        cx.simulate_keystrokes("/ n e w space enter");
        assert!(heard.take().is_empty());
        assert!(editor.read_with(cx, |ed, _| ed.notice.is_some()));
        cx.update(|w, cx| editor.update(cx, |ed, cx| ed.set_draft("yo".into(), w, cx)));
        editor.update(cx, |ed, _| ed.gate = ed.gate.ended());
        cx.simulate_keystrokes("enter");
        assert!(heard.take().is_empty());
        assert_eq!(text(&editor, cx), "yo");
    }

    #[gpui_kit::test]
    fn the_modifier_queues_only_where_the_agent_could_steer(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        let heard = listen(&editor, cx);
        let chord = if cfg!(target_vendor = "apple") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        };
        editor.update(cx, |ed, _| {
            ed.running = true;
            ed.gate = super::Gate::default();
            ed.wire["capabilities"]["session"]["prompt"] = json!({"delivery":{"steer":{}}});
        });
        cx.simulate_keystrokes("a enter b");
        cx.simulate_keystrokes(chord);
        assert_eq!(heard.take(), ["send a", "later b"]);
        let quote = quoted("a.rs");
        editor.update_in(cx, |ed, w, cx| ed.quote(quote.clone(), w, cx));
        cx.simulate_keystrokes("b");
        cx.simulate_keystrokes(chord);
        assert_eq!(heard.take(), [format!("later {}\nb", quote.text)]);
        // There is nothing to choose when every message waits anyway.
        editor.update(cx, |ed, _| {
            ed.wire["capabilities"]["session"]["prompt"] = json!({})
        });
        cx.simulate_keystrokes("c");
        cx.simulate_keystrokes(chord);
        editor.update(cx, |ed, _| ed.running = false);
        cx.simulate_keystrokes("d");
        cx.simulate_keystrokes(chord);
        assert_eq!(heard.take(), ["send c", "send d"]);
    }

    #[gpui_kit::test]
    fn a_subagent_uses_the_same_keys_and_offers_only_what_it_can_do(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        let heard = listen(&editor, cx);
        editor.update(cx, |ed, _| {
            ed.agent = true;
            ed.running = true;
            ed.gate = super::Gate::agent(None, false, false, false);
            assert_eq!(ed.delivery(), Some(super::Delivery::Steer));
            assert!(ed.local_commands().is_empty());
        });
        cx.simulate_keystrokes("/ h i enter escape");
        assert_eq!(heard.take(), ["send /hi"], "Esc has nothing to stop");
        editor.update(cx, |ed, _| {
            ed.gate = super::Gate::agent(None, false, true, false)
        });
        cx.simulate_keystrokes("escape");
        assert_eq!(heard.take(), ["stop"]);
        // The shortcut that refuses a request elsewhere neither refuses nor sends.
        editor.update(cx, |ed, _| {
            ed.gate = super::Gate::agent(None, false, true, true)
        });
        cx.simulate_keystrokes("o k cmd-enter ctrl-enter escape");
        assert!(heard.take().is_empty());
        assert!(editor.read_with(cx, |ed, _| ed.notice.is_some()));
        assert_eq!(text(&editor, cx), "ok");
        cx.simulate_keystrokes("enter");
        assert_eq!(heard.take(), ["send ok"]);
        editor.update(cx, |ed, _| {
            ed.gate = super::Gate::agent(Some("It isn’t running."), false, false, false)
        });
        cx.simulate_keystrokes("h i enter");
        assert!(heard.take().is_empty());
        assert_eq!(text(&editor, cx), "hi");
    }

    #[gpui_kit::test]
    fn escape_never_stops_a_turn_that_waits_for_an_answer(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        let stops = std::rc::Rc::new(std::cell::Cell::new(0));
        let _stops = cx.update(|_, cx| {
            let stops = stops.clone();
            cx.subscribe(&editor, move |_, event, _| {
                if matches!(event, super::EditorEvent::Cancel) {
                    stops.set(stops.get() + 1);
                }
            })
        });
        editor.update(cx, |ed, _| {
            ed.running = true;
            ed.gate.lock = Some(super::Lock::Request);
        });
        cx.simulate_keystrokes("escape escape");
        assert_eq!(stops.get(), 0);
        assert!(editor.read_with(cx, |ed, _| ed.notice.is_some()));
        // Nor does it try again once the user pressed Stop. Ctrl-C does.
        editor.update(cx, |ed, _| {
            ed.notice = None;
            ed.gate.stopping = Some(super::Instant::now());
        });
        cx.simulate_keystrokes("escape");
        assert_eq!(stops.get(), 0);
        assert!(editor.read_with(cx, |ed, _| ed.notice.is_none()));
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(stops.replace(0), 1);
        // The request went while its Esc or Enter was still being pressed.
        cx.simulate_keystrokes("h i");
        cx.update(|w, cx| {
            editor.update(cx, |ed, cx| {
                ed.gate.lock = None;
                ed.resume(true, w, cx);
            })
        });
        cx.simulate_keystrokes("escape enter");
        assert_eq!(stops.get(), 0);
        assert_eq!(text(&editor, cx), "hi");
        editor.update(cx, |ed, _| ed.resumed = None);
        // An Enter held for longer than that still sends nothing, until released.
        editor.update(cx, |ed, _| ed.running = false);
        cx.simulate_keystrokes("enter enter");
        assert_eq!(text(&editor, cx), "hi");
        let enter = super::Keystroke::parse("enter").unwrap();
        cx.simulate_event(super::KeyUpEvent { keystroke: enter });
        assert!(editor.read_with(cx, |ed, _| !ed.enter));
        editor.update(cx, |ed, _| ed.running = true);
        cx.simulate_keystrokes("escape");
        assert_eq!(stops.get(), 1);
    }

    #[gpui_kit::test]
    fn a_draft_moves_only_into_an_empty_composer(cx: &mut TestAppContext) {
        let (editor, cx) = composer(cx);
        cx.simulate_keystrokes("h i");
        let next = cx.update(|w, cx| super::AppContext::new(cx, |cx| super::Editor::new(w, cx)));
        cx.update(|w, cx| next.update(cx, |ed, cx| ed.set_draft("mine".into(), w, cx)));
        let hand_over = |cx: &mut VisualTestContext| {
            cx.update(|w, cx| editor.update(cx, |ed, cx| ed.hand_over(&next, w, cx)))
        };
        assert_eq!(hand_over(cx), None);
        assert_eq!(text(&editor, cx), "hi");
        cx.update(|w, cx| next.update(cx, |ed, cx| ed.set_draft(String::new(), w, cx)));
        assert_eq!(hand_over(cx).as_deref(), Some("hi"));
        assert_eq!(
            (text(&editor, cx), text(&next, cx)),
            (String::new(), "hi".into())
        );
    }
}
