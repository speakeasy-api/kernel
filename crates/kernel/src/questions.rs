use super::*;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};

pub(super) struct Answer {
    pub command: String,
    pub args: Value,
}

impl EventEmitter<Answer> for Questions {}

/// Look at the next waiting request, or the one before it.
pub(super) struct Browse(pub isize);

impl EventEmitter<Browse> for Questions {}

/// Which waiting request to show. The one on screen stays until it is answered,
/// whatever happens to the others. Then comes the one that takes its place.
pub(super) fn pick(pending: &[Value], shown: Option<&Value>, place: usize) -> usize {
    shown
        .and_then(|shown| {
            let id = &shown["data"]["requestId"];
            pending.iter().position(|p| p["data"]["requestId"] == *id)
        })
        .unwrap_or(place.min(pending.len().saturating_sub(1)))
}

#[derive(PartialEq, Eq)]
enum Kind {
    Text,
    Number,
    Integer,
    Boolean,
    Single,
    Multi,
}

struct OptionLabel {
    value: Value,
    label: String,
    description: Option<String>,
}

struct Field {
    name: String,
    schema: Value,
    kind: Kind,
    required: bool,
    choices: Vec<OptionLabel>,
    value: Value,
    other: Option<Box<Field>>,
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn choices(schema: &Value) -> Vec<OptionLabel> {
    let options = ["oneOf", "anyOf", "enum"]
        .into_iter()
        .find_map(|key| schema[key].as_array());
    options
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let value = item.as_str().or_else(|| item["const"].as_str())?;
            Some(OptionLabel {
                value: json!(value),
                label: item["title"].as_str().unwrap_or(value).into(),
                description: item["description"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                    .map(String::from),
            })
        })
        .collect()
}

fn fields(schema: &Value) -> Vec<Field> {
    let Some(properties) = schema["properties"].as_object() else {
        return vec![];
    };
    let meta = &schema["_meta"]["kit/questions"];
    let mut names: Vec<_> = properties.keys().collect();
    let order = items(&meta["order"]);
    names.sort_by_key(|key| {
        order
            .iter()
            .position(|v| v == key.as_str())
            .unwrap_or(usize::MAX)
    });
    let groups = items(&meta["require_answer"]);
    let build = |name: &str| {
        let property = &properties[name];
        let mut options = choices(property);
        let kind = match property["type"].as_str() {
            Some("array") => {
                options = choices(&property["items"]);
                Kind::Multi
            }
            Some("boolean") => {
                options = [(true, "Yes"), (false, "No")]
                    .into_iter()
                    .map(|(v, label)| OptionLabel {
                        value: json!(v),
                        label: label.into(),
                        description: None,
                    })
                    .collect();
                Kind::Boolean
            }
            Some("integer") => Kind::Integer,
            Some("number") => Kind::Number,
            _ if !options.is_empty() => Kind::Single,
            _ => Kind::Text,
        };
        Field {
            name: name.into(),
            kind,
            schema: property.clone(),
            choices: options,
            required: items(&schema["required"]).iter().any(|key| key == name),
            value: property["default"].clone(),
            other: None,
        }
    };
    names
        .into_iter()
        .filter(|name| {
            !groups.iter().any(|g| {
                g["custom"] == name.as_str()
                    && g["selection"]
                        .as_str()
                        .is_some_and(|s| properties.contains_key(s))
            })
        })
        .map(|name| {
            let mut field = build(name);
            if let Some(custom) = groups
                .iter()
                .find(|g| g["selection"] == name.as_str())
                .and_then(|g| g["custom"].as_str())
                .filter(|s| properties.contains_key(*s))
            {
                field.required = true;
                field.other = Some(Box::new(build(custom)));
            }
            field
        })
        .collect()
}

impl Field {
    fn blank(&self) -> bool {
        self.value.is_null()
            || self.value.as_str().is_some_and(|s| s.trim().is_empty())
            || self.value.as_array().is_some_and(Vec::is_empty)
    }
    fn selected(&self, value: &Value) -> bool {
        if self.kind == Kind::Multi {
            items(&self.value).contains(value)
        } else {
            self.value == *value
        }
    }
    fn select(&mut self, index: usize) {
        let value = &self.choices[index].value;
        if self.kind == Kind::Multi {
            let mut selected = items(&self.value).to_vec();
            if selected.contains(value) {
                selected.retain(|v| v != value)
            } else {
                selected.push(value.clone())
            }
            self.value = Value::Array(selected);
        } else {
            self.value = value.clone();
            if let Some(other) = &mut self.other {
                other.value = Value::Null;
            }
        }
    }
    fn edit(&mut self, text: String) {
        if let Some(other) = &mut self.other {
            other.value = Value::String(text);
            if self.kind == Kind::Single && !other.blank() {
                self.value = Value::Null;
            }
        } else {
            self.value = Value::String(text)
        }
    }
    fn content(&self, into: &mut Value) -> Result<(), String> {
        if self.blank() {
            if self.required && self.other.as_ref().is_none_or(|v| v.blank()) {
                return Err(if self.other.is_some() {
                    "Select an option or enter a custom answer."
                } else {
                    "This answer is required."
                }
                .into());
            }
        } else {
            let p = &self.schema;
            into[&self.name] = match self.kind {
                Kind::Integer | Kind::Number => {
                    let n = self
                        .value
                        .as_f64()
                        .or_else(|| self.value.as_str()?.trim().parse().ok())
                        .filter(|n| {
                            n.is_finite() && (self.kind != Kind::Integer || n.fract() == 0.)
                        })
                        .ok_or_else(|| {
                            if self.kind == Kind::Integer {
                                "Enter a whole number."
                            } else {
                                "Enter a number."
                            }
                        })?;
                    if let Some(min) = p["minimum"].as_f64().filter(|min| n < *min) {
                        return Err(format!("Must be at least {min}."));
                    }
                    if let Some(max) = p["maximum"].as_f64().filter(|max| n > *max) {
                        return Err(format!("Must be at most {max}."));
                    }
                    if n.fract() == 0. && n.abs() < i64::MAX as f64 {
                        json!(n as i64)
                    } else {
                        json!(n)
                    }
                }
                Kind::Text => {
                    let len = self
                        .value
                        .as_str()
                        .unwrap_or_default()
                        .encode_utf16()
                        .count() as u64;
                    if let Some(min) = p["minLength"].as_u64().filter(|min| len < *min) {
                        return Err(format!("Must be at least {min} characters."));
                    }
                    if let Some(max) = p["maxLength"].as_u64().filter(|max| len > *max) {
                        return Err(format!("Must be at most {max} characters."));
                    }
                    self.value.clone()
                }
                Kind::Multi => {
                    let len = items(&self.value).len() as u64;
                    if let Some(min) = p["minItems"].as_u64().filter(|min| len < *min) {
                        return Err(format!("Select at least {min}."));
                    }
                    if let Some(max) = p["maxItems"].as_u64().filter(|max| len > *max) {
                        return Err(format!("Select at most {max}."));
                    }
                    self.value.clone()
                }
                _ => self.value.clone(),
            };
        }
        if let Some(other) = &self.other {
            other.content(into)?;
        }
        Ok(())
    }
}

fn force_option(options: &[Value]) -> Option<usize> {
    let mut once = options
        .iter()
        .enumerate()
        .filter(|(_, o)| o["kind"] == "allow_once");
    let (index, option) = once.next()?;
    let id = option["optionId"].as_str()?;
    (once.next().is_none()
        && !id.trim().is_empty()
        && options.iter().filter(|o| o["optionId"] == id).count() == 1)
        .then_some(index)
}

fn shortcut(options: &[Value], index: usize) -> Option<&'static str> {
    let kind = &options[index]["kind"];
    if options[..index].iter().any(|o| o["kind"] == *kind) {
        return None;
    }
    match kind.as_str()? {
        "allow_once" => Some("y"),
        "allow_always" => Some("a"),
        "reject_once" => Some("n"),
        _ => None,
    }
}

/// How long a new prompt must be on screen before it accepts a decision.
const SETTLE: Duration = Duration::from_millis(600);

/// Rejects decisions that were already in flight when a prompt appeared.
#[derive(Clone, Copy)]
pub(super) struct Guard(Instant);

impl Guard {
    pub(super) fn new(now: Instant) -> Self {
        Self(now + SETTLE)
    }
    pub(super) fn open(&self, now: Instant) -> bool {
        now >= self.0
    }
    /// True when the key may decide. Any other typing, and any key pressed too
    /// soon, shows that the keys are not meant for the prompt. Wait again.
    fn key(&mut self, decisive: bool, now: Instant) -> bool {
        let accept = decisive && self.open(now);
        if !accept {
            *self = Self::new(now);
        }
        accept
    }
}

#[derive(Debug, PartialEq)]
enum Press {
    /// Answer with an option, or cancel.
    Decide(Option<usize>),
    /// Hold a lasting grant until Enter confirms it.
    Arm(usize),
    Disarm,
}

/// What a key means to a permission prompt. A lasting grant takes two keys.
fn press(options: &[Value], armed: Option<usize>, key: &str) -> Option<Press> {
    match key {
        "escape" if armed.is_some() => Some(Press::Disarm),
        "escape" => Some(Press::Decide(None)),
        "enter" => armed.map(|i| Press::Decide(Some(i))),
        _ => (0..options.len())
            .find(|&i| shortcut(options, i) == Some(key))
            .map(|i| {
                if persistent(&options[i]) {
                    Press::Arm(i)
                } else {
                    Press::Decide(Some(i))
                }
            }),
    }
}

fn command_text(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(s) => s.clone(),
        // An argument list. Quote whatever would read as more than one word.
        Value::Array(args) => args
            .iter()
            .map(|arg| {
                let arg = arg.as_str()?;
                Some(
                    if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == '"') {
                        json!(arg).to_string()
                    } else {
                        arg.to_owned()
                    },
                )
            })
            .collect::<Option<Vec<_>>>()?
            .join(" "),
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

fn tool(data: &Value) -> &Value {
    data["subject"].get("toolCall").unwrap_or(&data["toolCall"])
}

const COMMANDS: [&str; 3] = ["command", "CommandLine", "script"];
const FOLDERS: [&str; 5] = [
    "cwd",
    "workdir",
    "working_directory",
    "workingDirectory",
    "Cwd",
];

pub(super) fn target(data: &Value) -> String {
    details(data, &Value::Null, "", "").target
}

/// Show characters that can hide or reorder text, such as bidirectional
/// overrides, as escapes. What the user reads must be what will run.
fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push(c),
            '\t' => out.push_str("    "),
            '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}' => out.extend(c.escape_unicode()),
            c if c.is_control() => out.extend(c.escape_unicode()),
            c => out.push(c),
        }
    }
    out
}

/// The start of a long text, and what was left out.
fn excerpt(text: &str, all: bool) -> (&str, Option<String>) {
    const LINES: usize = 200;
    const BYTES: usize = 12_000;
    if all {
        return (text, None);
    }
    let mut end = text
        .match_indices('\n')
        .nth(LINES - 1)
        .map_or(text.len(), |(i, _)| i);
    if end > BYTES {
        end = text.floor_char_boundary(BYTES);
    }
    if end == text.len() {
        return (text, None);
    }
    let lines = text.lines().count();
    let note = if lines > LINES {
        format!("Showing {} of {lines} lines.", text[..end].lines().count())
    } else {
        format!(
            "Showing {} of {} characters.",
            text[..end].chars().count(),
            text.chars().count()
        )
    };
    (&text[..end], Some(note))
}

/// What a permission request says will happen.
#[derive(Default, PartialEq, Debug)]
struct Details {
    action: &'static str,
    target: String,
    facts: Vec<(&'static str, String)>,
    diff: String,
    note: String,
    /// Tool input that is not already shown in full above, and its field names.
    input: String,
    fields: String,
}

/// `earlier` and `edits` come from the tool call the request refers to. Agents
/// may send only its ID with the request.
fn details(data: &Value, earlier: &Value, edits: &str, cwd: &str) -> Details {
    let subject = &data["subject"];
    let tool = tool(data);
    let field = |key: &str| {
        let own = &tool[key];
        if own.is_null() { &earlier[key] } else { own }
    };
    let input = field("rawInput");
    let commands = std::iter::once(&subject["command"]).chain(COMMANDS.map(|key| &input[key]));
    let command = commands.clone().find_map(command_text);
    let kind = field("kind").as_str().unwrap_or_default();
    let action = match kind {
        _ if command.is_some() => "run a command",
        "execute" => "run a command",
        "edit" => "change files",
        "delete" => "delete files",
        "move" => "move files",
        "read" => "read files",
        "search" => "search",
        "fetch" => "access the network",
        _ => "use a tool",
    };
    let title = [
        &tool["title"],
        &data["title"],
        &earlier["title"],
        &tool["locations"][0]["path"],
        &tool["toolCallId"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|s| !s.trim().is_empty())
    .unwrap_or("Requested action");
    let target = command.clone().unwrap_or_else(|| title.to_owned());

    let (note, mut diff) = transcript::project(&tool["content"]);
    if diff.is_empty() {
        diff = edits.to_owned();
    }
    let mut facts = vec![];
    let folder = std::iter::once(&subject["cwd"])
        .chain(FOLDERS.map(|key| &input[key]))
        .filter_map(Value::as_str)
        .find(|s| !s.is_empty());
    if let Some(folder) = folder {
        facts.push(("Folder", folder.to_owned()));
    } else if !cwd.is_empty() {
        // The agent did not say. Do not present the session folder as certain.
        facts.push(("Session folder", cwd.to_owned()));
    }
    let mut files: Vec<_> = items(field("locations"))
        .iter()
        .filter_map(|l| l["path"].as_str())
        // The changes already start with the file they belong to.
        .filter(|path| *path != target && !diff.lines().any(|line| line == *path))
        .collect();
    files.dedup();
    if !files.is_empty() {
        facts.push(("Files", files.join("\n")));
    }
    if let Some(title) = data["title"].as_str().filter(|s| {
        let s = s.trim();
        !s.is_empty() && s != target && !s.eq_ignore_ascii_case(action)
    }) {
        facts.push(("Description", title.to_owned()));
    }

    let mut rest = input.clone();
    if let Some(fields) = rest.as_object_mut() {
        fields.retain(|key, value| {
            // An unusual value, such as an object, is not on screen yet. Keep it.
            let shown = command.is_some()
                && COMMANDS.contains(&key.as_str())
                && command_text(value) == command
                || folder.is_some() && FOLDERS.contains(&key.as_str()) && value.as_str() == folder;
            !shown && !value.is_null()
        });
    }
    let fields = rest
        .as_object()
        .map(|o| o.keys().cloned().collect::<Vec<_>>().join(", "))
        .unwrap_or_default();
    let input = match &rest {
        Value::Null => String::new(),
        Value::Object(o) if o.is_empty() => String::new(),
        Value::String(s) if *s == target => String::new(),
        Value::String(s) => s.clone(),
        v => serde_json::to_string_pretty(v).unwrap_or_default(),
    };
    Details {
        action,
        target,
        facts,
        diff,
        note,
        input,
        fields,
    }
}

/// Shorten a long path in the middle. The start says which disk or user it is on
/// and the end names the folder, so both stay.
fn shorten(path: &str, max: usize) -> String {
    let sep = if path.contains('/') { '/' } else { '\\' };
    let parts: Vec<_> = path.trim_end_matches(sep).split(sep).collect();
    let first = parts.iter().position(|p| !p.is_empty()).unwrap_or(0);
    if path.chars().count() <= max || parts.len() < first + 3 {
        return path.to_owned();
    }
    let head = parts[..=first].join(&sep.to_string());
    let mut tail = parts[parts.len() - 1].to_owned();
    for part in parts[first + 1..parts.len() - 1].iter().rev() {
        let longer = format!("{part}{sep}{tail}");
        // Room for the separators and the ellipsis.
        if head.chars().count() + longer.chars().count() + 3 > max {
            break;
        }
        tail = longer;
    }
    format!("{head}{sep}…{sep}{tail}")
}

/// The longest path shown beside a decision. It wraps on narrow screens.
const PATH: usize = 48;

fn is_folder(label: &str) -> bool {
    matches!(label, "Folder" | "Session folder")
}

fn can_reject(options: &[Value]) -> bool {
    options.iter().any(|o| o["kind"] == "reject_once")
}

fn persistent(option: &Value) -> bool {
    option["kind"]
        .as_str()
        .is_some_and(|k| k.ends_with("_always"))
}

/// The option to emphasise. A lasting grant never qualifies.
fn primary(options: &[Value]) -> Option<usize> {
    force_option(options)
}

/// Refusing comes first, so that is where Tab starts. Lasting choices come last.
fn ordered(options: &[Value]) -> Vec<usize> {
    let mut order: Vec<_> = (0..options.len()).collect();
    order.sort_by_key(|&i| match options[i]["kind"].as_str() {
        Some("reject_once") => 0,
        Some("allow_once") => 1,
        Some("allow_always") => 3,
        Some("reject_always") => 4,
        _ => 2,
    });
    order
}

/// Kernel cannot see what a lasting option covers unless the harness says so.
fn always_note(options: &[Value], harness: &str) -> Option<String> {
    let lasting: Vec<_> = options.iter().filter(|o| persistent(o)).collect();
    if lasting.is_empty() {
        return None;
    }
    let name = |o: &Value| {
        let label = o["name"].as_str().or_else(|| o["optionId"].as_str());
        format!("“{}”", visible(label.unwrap_or_default()))
    };
    let mut parts = vec![];
    let mut unknown = vec![];
    for option in lasting {
        match option["description"].as_str().filter(|d| !d.is_empty()) {
            Some(d) => parts.push(format!("{}: {}", name(option), visible(d))),
            None => unknown.push(name(option)),
        }
    }
    if !unknown.is_empty() {
        let verb = if unknown.len() == 1 { "is" } else { "are" };
        parts.push(format!(
            "{} {verb} remembered by {harness}, which decides what else it covers.",
            unknown.join(" and ")
        ));
    }
    Some(parts.join(" "))
}

pub(super) struct Questions {
    focus: FocusHandle,
    scroll: ScrollHandle,
    permission: bool,
    data: Value,
    source: String,
    harness: Option<String>,
    machine: String,
    // Which of the waiting requests this is, counted from zero.
    place: usize,
    waiting: usize,
    can_force: bool,
    // The host can end automatic approval by itself.
    timed: bool,
    connection: String,
    details: Details,
    earlier: (Value, String),
    guard: Guard,
    // Enter is down. Whatever takes the keyboard next must not act on its repeats.
    pub(super) enter: bool,
    armed: Option<usize>,
    // Answers on their way, by connection and request. Looking at another request
    // and coming back must not allow a second one.
    sent: HashSet<(String, String)>,
    below: bool,
    show_all: bool,
    show_input: bool,
    expanded: bool,
    force: Option<&'static str>,
    fields: Vec<Field>,
    step: usize,
    attempted: bool,
    text: Option<Entity<TextareaState>>,
    input: Option<Entity<InputState>>,
}

impl Questions {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        // The click that brings Kernel to the front must not also decide.
        cx.observe_window_activation(w, |this, w, cx| {
            if w.is_window_active() {
                this.settle(cx);
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            permission: false,
            data: Value::Null,
            source: String::new(),
            harness: None,
            machine: String::new(),
            place: 0,
            waiting: 0,
            can_force: false,
            timed: false,
            connection: String::new(),
            details: Details::default(),
            earlier: Default::default(),
            guard: Guard::new(Instant::now()),
            enter: false,
            armed: None,
            sent: HashSet::new(),
            below: false,
            show_all: false,
            show_input: false,
            expanded: false,
            force: None,
            fields: vec![],
            step: 0,
            attempted: false,
            text: None,
            input: None,
        }
    }
    fn settle(&mut self, cx: &mut Context<Self>) {
        self.guard = Guard::new(Instant::now());
        self.armed = None;
        self.refresh_when_open(cx);
    }
    fn ticket(&self) -> (String, String) {
        let request = self.data["requestId"].as_str().unwrap_or_default();
        (self.connection.clone(), request.to_owned())
    }
    fn sent(&self) -> bool {
        self.sent.contains(&self.ticket())
    }
    /// The answer did not reach the agent, so the user may try again.
    pub(super) fn undelivered(&mut self, request: &Value, cx: &mut Context<Self>) {
        self.sent.retain(|(_, id)| request != id.as_str());
        self.settle(cx);
    }
    pub(super) fn focused(&self, w: &Window, cx: &App) -> bool {
        self.focus.contains_focused(w, cx)
    }
    /// Bring the keyboard here. Keys already on their way were meant for wherever
    /// it was before, so they have to settle first.
    pub(super) fn take_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(w, cx);
        self.settle(cx);
    }
    fn refresh_when_open(&self, cx: &mut Context<Self>) {
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    /// Called on every sync. `fresh` means the prompt was not on screen before.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn show(
        &mut self,
        event: &Value,
        wire: &Value,
        state: &Transcript,
        place: usize,
        machine: &str,
        fresh: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let data = &event["data"];
        let harness = [
            &wire["harnessName"],
            &wire["info"]["title"],
            &wire["info"]["name"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !s.is_empty())
        .map(String::from);
        let can_force = wire["approvals"] != false && wire["supportsForce"] != false;
        let session = data["sessionId"].as_str().unwrap_or_default();
        let source = if session.is_empty() || wire["sessionId"] == session {
            String::new()
        } else {
            // Prefer the name the parent gave the subagent to its raw ID.
            let name = state.agents.get(session).and_then(|a| a["name"].as_str());
            name.filter(|n| !n.trim().is_empty())
                .unwrap_or(session)
                .to_owned()
        };
        let waiting = state.pending.len();
        let timed = state.approvals["timedScopes"] == true;
        self.connection = wire["connectionId"].as_str().unwrap_or_default().to_owned();
        if (&harness, can_force, timed, &source, place, waiting, machine)
            != (
                &self.harness,
                self.can_force,
                self.timed,
                &self.source,
                self.place,
                self.waiting,
                self.machine.as_str(),
            )
        {
            self.harness = harness;
            self.can_force = can_force;
            self.timed = timed;
            self.place = place;
            self.source = source;
            self.waiting = waiting;
            self.machine = machine.to_owned();
            cx.notify();
        }
        let replaced = self.data != *data;
        let permission = event["kind"] == "permission";
        if permission {
            let call = state.tool(
                session,
                tool(data)["toolCallId"].as_str().unwrap_or_default(),
            );
            let (meta, diff) = call.map_or((&Value::Null, ""), |t| (&t.metadata, t.diff.as_str()));
            if replaced || self.earlier.0 != *meta || self.earlier.1 != diff {
                let cwd = wire["harness"]["cwd"].as_str().unwrap_or_default();
                let details = details(data, meta, diff, cwd);
                self.earlier = (meta.clone(), diff.to_owned());
                if self.details != details {
                    self.details = details;
                    self.settle(cx);
                }
            }
        }
        if fresh || replaced {
            self.settle(cx);
        }
        if !replaced {
            return;
        }
        self.permission = permission;
        self.data = data.clone();
        self.show_all = false;
        self.expanded = false;
        self.force = None;
        // With nothing else to judge by, the input is the request.
        self.show_input = self.details.action == "use a tool" && self.details.diff.is_empty();
        self.fields = fields(&data["requestedSchema"]);
        let focus = w.focused(cx).is_none() || self.focus.contains_focused(w, cx);
        self.move_to(0, focus, w, cx);
    }
    fn move_to(&mut self, step: usize, focus: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.step = step;
        self.scroll = ScrollHandle::new();
        self.attempted = false;
        self.text = None;
        self.input = None;
        if focus {
            self.focus.focus(w, cx);
        }
        if let Some(f) = self.fields.get(step) {
            if f.kind == Kind::Text {
                let value = f.value.as_str().unwrap_or_default().to_owned();
                let text = cx.new(|cx| TextareaState::new(w, cx).rows(3).default_value(value));
                cx.subscribe(&text, |this, e, event: &InputEvent, cx| {
                    if this.text.as_ref() == Some(&e) && matches!(event, InputEvent::Change) {
                        this.fields[this.step].edit(e.read(cx).value().to_string());
                        cx.notify();
                    }
                })
                .detach();
                self.text = Some(text);
            } else if f.other.is_some() || matches!(f.kind, Kind::Integer | Kind::Number) {
                let v = &f.other.as_deref().unwrap_or(f).value;
                let value = if v.is_number() {
                    v.to_string()
                } else {
                    v.as_str().unwrap_or_default().to_owned()
                };
                let placeholder = if f.other.is_some() {
                    "Type your answer…"
                } else {
                    "Enter a number…"
                };
                let input = cx.new(|cx| {
                    InputState::new(w, cx)
                        .placeholder(placeholder)
                        .default_value(value)
                });
                cx.subscribe_in(&input, w, |this, e, event: &InputEvent, w, cx| {
                    if this.input.as_ref() != Some(e) {
                        return;
                    }
                    match event {
                        InputEvent::Change => {
                            this.fields[this.step].edit(e.read(cx).value().to_string());
                            cx.notify();
                        }
                        InputEvent::PressEnter { shift: false, .. } => this.advance(w, cx),
                        _ => {}
                    }
                })
                .detach();
                self.input = Some(input);
            }
        }
        cx.notify();
    }
    fn select(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let f = &mut self.fields[self.step];
        if index >= f.choices.len() {
            if index == f.choices.len()
                && f.other.is_some()
                && let Some(input) = &self.input
            {
                input.update(cx, |s, cx| s.focus(w, cx));
            }
            return;
        }
        f.select(index);
        let single = f.kind == Kind::Single;
        // Keep focus on a choice reached with the keyboard.
        if self.typing(w, cx) || !self.focus.contains_focused(w, cx) {
            self.focus.focus(w, cx);
        }
        if single && let Some(input) = &self.input {
            input.update(cx, |s, cx| s.set_value("", w, cx));
        }
        cx.notify();
    }
    /// `force` also approves later requests: in this scope, for this many minutes.
    fn permission(
        &mut self,
        index: Option<usize>,
        force: Option<(&str, Option<u64>)>,
        cx: &mut Context<Self>,
    ) {
        if self.sent() || !self.guard.open(Instant::now()) {
            return;
        }
        let options = items(&self.data["options"]);
        let mut args = json!({
            "requestId": self.data["requestId"],
            "optionId": index.map(|i| &options[i]["optionId"]),
        });
        if let Some((scope, minutes)) = force {
            if !self.can_force || index.is_none() || force_option(options) != index {
                return;
            }
            args["forceScope"] = json!(scope);
            if let Some(minutes) = minutes {
                // An older host would ignore the limit and approve for good.
                if !self.timed {
                    return;
                }
                args["forceMinutes"] = json!(minutes);
            }
        }
        self.sent.insert(self.ticket());
        cx.emit(Answer {
            command: "acp_permission".into(),
            args,
        });
        cx.notify();
    }
    /// The first step of a lasting grant, whichever way it was chosen. It has to
    /// settle, so a double click or a repeated key cannot confirm it.
    fn choose(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if !persistent(&items(&self.data["options"])[index]) {
            return self.permission(Some(index), None, cx);
        }
        if self.sent() || !self.guard.open(Instant::now()) {
            return;
        }
        // Enter must confirm this option, not press a focused button.
        self.focus.focus(w, cx);
        self.settle(cx);
        self.armed = Some(index);
    }
    fn answer(&mut self, response: Value, cx: &mut Context<Self>) {
        if self.sent() || !self.guard.open(Instant::now()) {
            return;
        }
        self.sent.insert(self.ticket());
        cx.emit(Answer {
            command: "acp_elicitation".into(),
            args: json!({"requestId":self.data["requestId"],"response":response}),
        });
        cx.notify();
    }
    /// Move through the less common choices and turning on automatic approval.
    /// Each step has to settle, so a double click cannot confirm.
    pub(super) fn review_force(
        &mut self,
        expanded: bool,
        scope: Option<&'static str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.expanded = expanded;
        self.force = scope;
        self.focus.focus(w, cx);
        self.settle(cx);
    }
    #[cfg(test)]
    pub(super) fn scrolled(&self) -> bool {
        self.scroll.offset().y < px(0.)
    }
    fn scroll_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let page = self.scroll.bounds().size.height * 0.8;
        let by = match key {
            // In a question these move between answers.
            "up" if self.permission => px(-40.),
            "down" if self.permission => px(40.),
            "pageup" => -page,
            "pagedown" => page,
            _ => return false,
        };
        let mut offset = self.scroll.offset();
        offset.y = (offset.y - by).clamp(-self.scroll.max_offset().y, px(0.));
        self.scroll.set_offset(offset);
        cx.notify();
        true
    }
    fn permission_key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = e.keystroke.key.as_str();
        if ui::activates(&e.keystroke, w) {
            return;
        }
        cx.stop_propagation();
        if self.scroll_key(key, cx) {
            return;
        }
        if self.expanded {
            if key == "escape" && !e.is_held {
                self.review_force(self.force.is_some(), None, w, cx);
            }
            return;
        }
        let options = items(&self.data["options"]);
        let press = press(options, self.armed, key).filter(|_| !e.is_held);
        if press == Some(Press::Disarm) {
            return self.settle(cx);
        }
        // Arrow and function keys are not typing.
        if press.is_none() && key.chars().count() != 1 && !matches!(key, "space" | "escape") {
            return;
        }
        if self.guard.key(press.is_some(), Instant::now()) {
            match press {
                Some(Press::Decide(option)) => self.permission(option, None, cx),
                Some(Press::Arm(option)) => self.choose(option, w, cx),
                _ => {}
            }
        } else {
            if press.is_none() && !e.is_held {
                self.armed = None;
            }
            self.refresh_when_open(cx);
        }
    }
    fn advance(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let mut content = json!({});
        for (index, f) in self.fields.iter().take(self.step + 1).enumerate() {
            if f.content(&mut content).is_err() {
                if index != self.step {
                    self.move_to(index, true, w, cx);
                }
                self.attempted = true;
                cx.notify();
                return;
            }
        }
        if self.step + 1 < self.fields.len() {
            self.move_to(self.step + 1, true, w, cx)
        } else {
            self.answer(json!({"action":"accept","content":content}), cx)
        }
    }
    fn typing(&self, w: &Window, cx: &App) -> bool {
        let input = self.input.as_ref().map(|i| i.focus_handle(cx));
        let text = self.text.as_ref().map(|t| t.focus_handle(cx));
        input
            .into_iter()
            .chain(text)
            .any(|f| f.contains_focused(w, cx))
    }
    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        self.enter = k.key == "enter";
        if k.modifiers.platform || k.modifiers.control || k.modifiers.alt || k.key == "tab" {
            return;
        }
        if self.permission {
            return self.permission_key(e, w, cx);
        }
        if self.scroll_key(&k.key, cx) {
            return cx.stop_propagation();
        }
        if k.key == "escape" {
            if !e.is_held {
                self.answer(json!({"action":"cancel"}), cx)
            }
        } else if ui::activates(k, w) || self.typing(w, cx) {
            return;
        } else if ui::arrow(k).is_some() {
            return;
        } else if !e.is_held && self.guard.open(Instant::now()) {
            if k.key == "enter" {
                self.advance(w, cx);
            } else if let Ok(i @ 1..=9) = k.key.parse::<usize>()
                && self.step < self.fields.len()
            {
                let field = &self.fields[self.step];
                if i <= field.choices.len() + usize::from(field.other.is_some()) {
                    // Child zero is the question text. The numbered rows follow it.
                    self.scroll.scroll_to_item(i);
                    self.select(i - 1, w, cx);
                }
            }
        }
        cx.stop_propagation();
    }
}
pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
) -> ui::Control {
    let kind = if primary {
        ui::Kind::Primary
    } else {
        ui::Kind::Secondary
    };
    ui::button(id, label, kind)
}
fn actions() -> Div {
    row().flex_wrap().gap(px(6.))
}
/// A window with little height for its text size. Explanations scroll with the
/// request there, so that they never push out what the user decides on.
pub(super) fn short(w: &Window) -> bool {
    cfg!(mobile) || w.viewport_size().height < scaled(700.).to_pixels(w.rem_size())
}
/// How much of the window a request may take. Where little is to spare, what the
/// agent wants to do matters more than the conversation behind it.
fn share(w: &Window) -> f32 {
    if short(w) { 0.68 } else { 0.56 }
}
/// Shows that keys now answer the request.
fn focus_edge(s: Stateful<Div>) -> Stateful<Div> {
    s.shadow(vec![
        BoxShadow::new(px(0.), px(0.), rgb(AMBER).into()).spread_radius(px(1.)),
    ])
}
fn hint(label: impl Into<SharedString>) -> Div {
    div()
        .text_size(scaled(12.))
        .text_color(rgb(MUTED))
        .child(label.into())
}
fn keycap(index: usize) -> Div {
    mono().text_color(rgb(MUTED)).child(if index < 9 {
        (index + 1).to_string()
    } else {
        String::new()
    })
}

impl Questions {
    /// A labelled block of request text. Says so when part of it is left out.
    fn block(&self, label: &'static str, text: &str, cx: &mut Context<Self>) -> Div {
        let text = visible(text);
        let (shown, note) = excerpt(&text, self.show_all);
        let lines = mono()
            .text_size(scaled(13.))
            .line_height(scaled(19.))
            .p(px(10.))
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(EDGE))
            .child(shown.to_owned());
        col()
            .gap(px(4.))
            .when(!label.is_empty(), |s| s.child(hint(label)))
            .child(lines)
            .children(note.map(|note| self.left_out(note, cx)))
    }
    /// The changes. They scroll with the card, which then knows whether all of
    /// them were in view. Only a very long diff scrolls inside itself.
    fn changes(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        const ROWS: usize = 1000;
        let text = visible(&self.details.diff);
        let (shown, note) = excerpt(&text, self.show_all);
        let diff = diff::Diff::parse(shown);
        let rows = if diff.len() > ROWS {
            let max = w.viewport_size().height * share(w);
            diff::view(
                "request-diff",
                &SharedString::from(shown.to_owned()),
                max,
                w,
                cx,
            )
            .into_any_element()
        } else {
            col()
                .bg(rgb(BG))
                .children((0..diff.len()).map(|i| diff.row(i)))
                .into_any_element()
        };
        col()
            .gap(px(4.))
            .child(div().border_1().border_color(rgb(EDGE)).child(rows))
            .children(note.map(|note| self.left_out(note, cx)))
    }
    fn left_out(&self, note: String, cx: &mut Context<Self>) -> Div {
        row()
            .flex_wrap()
            .gap(px(8.))
            .child(hint(note).text_color(rgb(AMBER)))
            .child(
                button("show-all", "Show all", false).on_click(cx.listener(|this, _, w, cx| {
                    this.show_all = true;
                    this.focus.focus(w, cx);
                    cx.notify();
                })),
            )
    }
    fn agent(&self) -> &str {
        self.harness.as_deref().unwrap_or("The agent")
    }
    /// Where it will happen. This never scrolls away from the decision.
    fn place(&self) -> Div {
        let folder = self.details.facts.iter().find(|f| is_folder(f.0));
        let folder = folder.map(|(label, path)| (*label, visible(path)));
        let fact = |label: &'static str, value: String, full: String| {
            div()
                .id(label)
                .role(Role::Label)
                .aria_label(format!("{label}: {full}"))
                .flex()
                .items_start()
                .min_w_0()
                .gap(px(6.))
                .child(hint(label).flex_none())
                .child(div().min_w_0().text_size(scaled(12.5)).child(value))
        };
        div()
            .flex()
            .flex_wrap()
            .gap_x(px(16.))
            .children(folder.map(|(label, path)| fact(label, shorten(&path, PATH), path)))
            .child(fact(
                "Machine",
                visible(&self.machine),
                visible(&self.machine),
            ))
    }
    fn request(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let d = &self.details;
        // The folder is above, but maybe shortened. Files and purpose are here.
        let facts = d.facts.iter().filter(|(label, value)| {
            !is_folder(label) || shorten(&visible(value), PATH) != visible(value)
        });
        let facts = facts.map(|(label, value)| {
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .child(hint(*label).flex_none().w(scaled(104.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(scaled(12.5))
                        .child(visible(value)),
                )
        });
        // A diff says more than a title such as “Edit 2 files”, so it leads.
        let edits = !d.diff.is_empty();
        let toggle = |open: bool| if open { "▾" } else { "▸" };
        col()
            .gap(px(10.))
            .child(if edits {
                self.changes(w, cx)
            } else {
                self.block("", &d.target, cx)
            })
            .when(edits, |s| {
                s.child(div().text_size(scaled(12.5)).child(visible(&d.target)))
            })
            .child(col().gap(px(3.)).children(facts))
            .when(!d.note.trim().is_empty(), |s| {
                s.child(self.block("Details", d.note.trim(), cx))
            })
            .when(!d.input.is_empty(), |s| {
                let label = if d.fields.is_empty() {
                    "Tool input".to_owned()
                } else {
                    format!("Tool input: {}", visible(&d.fields))
                };
                s.child(
                    ui::control("input-toggle", Role::Button, label.clone())
                        .aria_expanded(self.show_input)
                        .when(cfg!(mobile), |s| s.min_h(px(ui::TOUCH)))
                        .text_size(scaled(12.))
                        .text_color(rgb(MUTED))
                        .hover(|s| s.text_color(rgb(TX)))
                        .child(format!("{} {label}", toggle(self.show_input)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_input = !this.show_input;
                            cx.notify();
                        })),
                )
                .when(self.show_input, |s| s.child(self.block("", &d.input, cx)))
            })
    }
    /// The decisions. This stays in view while the request above it scrolls.
    fn decisions(&self, w: &Window, cx: &mut Context<Self>) -> Div {
        let options = items(&self.data["options"]);
        let ready = !self.sent() && self.guard.open(Instant::now());
        // Shortcuts work only while the prompt has keyboard focus.
        let keys = cfg!(desktop) && self.focus.contains_focused(w, cx);
        let keycap = |key: &str| mono().child(shortcuts::format(key));
        let primary = primary(options);
        let wait = (!ready).then_some(if self.sent() {
            "Sending…"
        } else {
            "One moment…"
        });
        if let Some((i, option)) = self.armed.and_then(|i| Some((i, options.get(i)?))) {
            let name = option["name"].as_str().or(option["optionId"].as_str());
            let name = visible(name.unwrap_or_default());
            let title = format!("Confirm “{name}”?");
            return col()
                .gap(px(8.))
                .child(
                    div()
                        .id("confirm-lasting")
                        .role(Role::Status)
                        .aria_label(title.clone())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .children(
                    always_note(std::slice::from_ref(option), self.agent())
                        .map(|note| hint(note).text_color(rgb(TX))),
                )
                .child(
                    actions()
                        .child(
                            button("lasting-back", "Back", false)
                                .when(keys, |b| {
                                    b.shortcut(shortcuts::format("escape"))
                                        .child(keycap("escape"))
                                })
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.focus.focus(w, cx);
                                    this.settle(cx);
                                })),
                        )
                        .child(
                            button("lasting-confirm", name, false)
                                .border_color(rgb(AMBER))
                                .blocked(wait)
                                .when(keys, |b| {
                                    b.shortcut(shortcuts::format("enter"))
                                        .child(keycap("enter"))
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.permission(Some(i), None, cx)
                                })),
                        ),
                );
        }
        let mut controls = actions();
        for i in ordered(options) {
            let option = &options[i];
            let Some(id) = option["optionId"].as_str() else {
                continue;
            };
            if option["kind"] == "reject_always" {
                continue;
            }
            let mut label = visible(option["name"].as_str().unwrap_or(id));
            if persistent(option) {
                // It explains itself and asks again.
                label.push('…');
            }
            let key = shortcut(options, i).filter(|_| keys);
            controls = controls.child(
                button(("permission", i), label, Some(i) == primary)
                    .blocked(wait)
                    .when_some(key, |b, key| {
                        b.shortcut(shortcuts::format(key)).child(keycap(key))
                    })
                    .on_click(cx.listener(move |this, _, w, cx| this.choose(i, w, cx))),
            );
        }
        if !can_reject(options) {
            controls = controls.child(
                self.cancel(wait)
                    .when(keys, |b| {
                        b.shortcut(shortcuts::format("escape"))
                            .child(keycap("escape"))
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.permission(None, None, cx))),
            );
        }
        let more = can_reject(options)
            || self.can_force && force_option(options).is_some()
            || options.iter().any(|o| o["kind"] == "reject_always");
        controls.when(more, |s| {
            s.child(
                ui::button("permission-more", "More…", ui::Kind::Quiet)
                    .label("More ways to answer")
                    .aria_expanded(false)
                    .on_click(cx.listener(|this, _, w, cx| this.review_force(true, None, w, cx))),
            )
        })
    }
    fn cancel(&self, wait: Option<&'static str>) -> ui::Control {
        button("cancel-permission", "Cancel request", false)
            .blocked(wait)
            .aria_description(format!(
                "Nothing is approved. {} chooses what to do next.",
                self.agent()
            ))
    }
    /// The answers that few requests need. Automatic approval starts here.
    fn more(&self, force: bool, cx: &mut Context<Self>) -> Div {
        let options = items(&self.data["options"]);
        let ready = !self.sent() && self.guard.open(Instant::now());
        let wait = (!ready).then_some("One moment…");
        let lasting = options.iter().enumerate();
        let lasting =
            lasting.filter(|(_, o)| o["kind"] == "reject_always" && o["optionId"].is_string());
        col()
            .gap(px(8.))
            .child(
                actions()
                    .child(button("force-back", "Back", false).on_click(
                        cx.listener(|this, _, w, cx| this.review_force(false, None, w, cx)),
                    ))
                    .children(lasting.map(|(i, option)| {
                        let name = option["name"].as_str().or(option["optionId"].as_str());
                        let label = format!("{}…", visible(name.unwrap_or_default()));
                        button(("permission", i), label, false)
                            .blocked(wait)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.expanded = false;
                                this.choose(i, w, cx)
                            }))
                    }))
                    .child(
                        self.cancel(wait).on_click(
                            cx.listener(|this, _, _, cx| this.permission(None, None, cx)),
                        ),
                    ),
            )
            .child(hint(format!(
                "Cancelling approves nothing. {} chooses what to do next.",
                self.agent()
            )))
            .when(force, |s| {
                s.child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Force approve, without asking again"),
                )
                .child(
                    actions()
                        .child(button("force-session", "This session…", false).on_click(
                            cx.listener(|this, _, w, cx| {
                                this.review_force(true, Some("session"), w, cx)
                            }),
                        ))
                        .when_some(self.harness.as_ref(), |s, name| {
                            s.child(
                                button("force-harness", format!("All {name} sessions…"), false)
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.review_force(true, Some("harness"), w, cx)
                                    })),
                            )
                        }),
                )
            })
    }
    /// Replaces the decisions, so none of them can be hit by mistake. Says what
    /// automatic approval in this scope means, and for how long.
    fn force_review(&self, index: usize, scope: &'static str, cx: &mut Context<Self>) -> Div {
        let machine = &self.machine;
        let wait = (self.sent() || !self.guard.open(Instant::now())).then_some("One moment…");
        let (question, reach) = if scope == "harness" {
            (
                format!("Approve all new {} requests on {machine}?", self.agent()),
                format!(
                    "It covers all {} sessions there, now and later, in every project.",
                    self.agent()
                ),
            )
        } else {
            (
                format!("Approve all new requests in this session on {machine}?"),
                "It includes subagents and stays on when you resume the session.".into(),
            )
        };
        let others = if self.waiting > 1 {
            " Others already waiting still need your answer."
        } else {
            ""
        };
        // The limited choice comes first and stands out. Older hosts lack it.
        let limited = button("force-hour", "Approve for 1 hour", false)
            .border_color(rgb(AMBER))
            .blocked(wait)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.permission(Some(index), Some((scope, Some(60))), cx)
            }));
        let lasting =
            ui::button(
                "force-confirm",
                "Approve until I turn it off",
                if self.timed {
                    ui::Kind::Quiet
                } else {
                    ui::Kind::Secondary
                },
            )
            .blocked(wait)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.permission(Some(index), Some((scope, None)), cx)
            }));
        col()
            .gap(px(8.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(question))
            .child(
                hint(format!(
                    "Kernel approves this and later requests without asking, even to delete or publish.{others} {reach}"
                ))
                .text_color(rgb(TX)),
            )
            .child(
                actions()
                    .child(button("force-back", "Back", false).on_click(
                        cx.listener(|this, _, w, cx| this.review_force(true, None, w, cx)),
                    ))
                    .when(self.timed, |s| s.child(limited))
                    .child(lasting),
            )
    }
    fn gate(&self, w: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let force = force_option(items(&self.data["options"])).filter(|_| self.can_force);
        let who = if self.source.is_empty() {
            visible(self.agent())
        } else {
            format!(
                "{}, a subagent of {},",
                visible(&self.source),
                visible(self.agent())
            )
        };
        let heading = format!("{who} wants to {}", self.details.action);
        let request = self.data["requestId"].as_str().unwrap_or_default();
        // Keyed by request: a press that starts on one prompt cannot finish as a
        // click on the next.
        col()
            .id(ElementId::Name(format!("permission-{request}").into()))
            .role(Role::Group)
            .aria_label(format!("Permission needed. {heading}"))
            .min_h_0()
            .max_h(w.viewport_size().height * share(w))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(AMBER))
            .when(self.focused(w, cx), focus_edge)
            .child(
                row()
                    .flex_none()
                    .justify_between()
                    .gap(px(12.))
                    .px(px(12.))
                    .pt(px(10.))
                    .child(
                        div()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(heading),
                    )
                    .when(self.waiting > 1, |s| s.child(self.queue(cx))),
            )
            .child(self.place().flex_none().px(px(12.)).pt(px(4.)))
            .child(
                col()
                    .id("permission-body")
                    .min_h_0()
                    .flex_shrink(1.)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(12.))
                    .child(self.request(w, cx).flex_none()),
            )
            .child(
                col()
                    .flex_none()
                    .gap(px(8.))
                    .p(px(12.))
                    .border_t_1()
                    .border_color(rgb(EDGE))
                    .when(self.below, |s| {
                        s.child(
                            hint("↓ Not all of it fits. Scroll to read the rest first.")
                                .text_color(rgb(AMBER)),
                        )
                    })
                    .child(match (force, self.force) {
                        _ if !self.expanded => self.decisions(w, cx),
                        (Some(index), Some(scope)) => self.force_review(index, scope, cx),
                        _ => self.more(force.is_some(), cx),
                    }),
            )
    }
    /// Look at every waiting request before answering any of them.
    fn queue(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let count = format!("{} of {}", self.place + 1, self.waiting);
        let step = |id: &'static str, icon: &'static str, label: &'static str, by: isize| {
            ui::icon_button(id, icon, label)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Browse(by))))
        };
        row()
            .id("request-queue")
            .role(Role::Group)
            .aria_label(format!("Request {count} waiting"))
            .flex_none()
            .child(step(
                "request-previous",
                "chevron-left",
                "Previous waiting request",
                -1,
            ))
            .child(mono().text_color(rgb(MUTED)).child(count))
            .child(
                step("request-next", "chevron-right", "Next waiting request", 1)
                    .shortcut(shortcuts::keys(&palette::Command::Answer)),
            )
    }
    fn form(&self, w: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let count = self.fields.len();
        let limit = w.viewport_size().height * share(w);
        let narrow = w.viewport_size().width <= px(520.);
        let header = col()
            .flex_none()
            .px(px(18.))
            .py(px(12.))
            .gap(px(12.))
            .child(
                row()
                    .justify_between()
                    .child(
                        sidebar::heading(
                            &if self.source.is_empty() {
                                "Question".to_owned()
                            } else {
                                format!("Question — {}", self.source)
                            }
                            .to_uppercase(),
                        )
                        .min_w_0()
                        .text_color(rgb(AMBER)),
                    )
                    .when(self.waiting > 1, |r| r.child(self.queue(cx)))
                    .when(count > 1, |r| {
                        r.child(
                            mono()
                                .text_color(rgb(MUTED))
                                .child(format!("Step {} of {count}", self.step + 1)),
                        )
                    }),
            )
            .when(count > 1, |s| {
                s.child(row().gap(px(4.)).children((0..count).map(|i| {
                    div()
                        .flex_1()
                        .h(px(2.))
                        .bg(rgb(if i <= self.step { AMBER } else { EDGE }))
                })))
            });
        let mut options = Vec::new();
        let mut form = col().flex_none().pb(px(12.)).child(
            div()
                .text_size(scaled(14.))
                .child(self.data["message"].as_str().unwrap_or_default().to_owned()),
        );
        let mut error = None;
        if let Some(field) = self.fields.get(self.step) {
            let mut title = field.schema["title"]
                .as_str()
                .unwrap_or(&field.name)
                .to_owned();
            if field.required {
                title.push_str(" *");
            }
            let multi = field.kind == Kind::Multi;
            form = form
                .child(
                    mono()
                        .mt(px(12.))
                        .text_size(scaled(15.))
                        .line_height(scaled(21.75))
                        .child(title),
                )
                .when_some(field.schema["description"].as_str(), |s, d| {
                    s.child(
                        hint(d.to_owned())
                            .mt(px(3.))
                            .text_size(scaled(13.))
                            .line_height(scaled(19.5)),
                    )
                })
                .when(multi, |s| s.child(hint("Select all that apply.")));
            for (i, choice) in field.choices.iter().enumerate() {
                let selected = field.selected(&choice.value);
                let role = if multi {
                    Role::CheckBox
                } else {
                    Role::RadioButton
                };
                let mark = if multi {
                    row()
                        .flex_none()
                        .size(px(14.))
                        .justify_center()
                        .border_1()
                        .border_color(rgb(if selected { AMBER } else { MUTED }))
                        .when(selected, |s| {
                            s.bg(amber_fill()).child(icon("check", 12., ON_AMBER))
                        })
                } else {
                    ui::radio_mark(selected)
                };
                options.push(
                    ui::control(("choice", i), role, choice.label.clone())
                        .toggled(selected)
                        .aria_position_in_set(i + 1)
                        .aria_size_of_set(field.choices.len())
                        .when_some(choice.description.clone(), |s, d| s.aria_description(d))
                        .when(cfg!(mobile), |s| s.min_h(px(ui::TOUCH)))
                        .flex_none()
                        .border_x_1()
                        .border_t_1()
                        .border_color(rgb(EDGE))
                        .gap(px(12.))
                        .px(px(12.))
                        .py(px(9.))
                        .when(i + 1 == field.choices.len() && self.input.is_none(), |s| {
                            s.border_b_1()
                        })
                        .hover(|s| s.bg(rgb(HOVER)))
                        .when(selected, |s| {
                            s.bg(rgb(AMBER).opacity(0.05)).text_color(rgb(AMBER)).child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .h_full()
                                    .w(px(2.))
                                    .bg(rgb(AMBER)),
                            )
                        })
                        .child(mark)
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(choice.label.clone())
                                .when_some(choice.description.clone(), |s, d| {
                                    s.child(
                                        hint(d)
                                            .mt(px(3.))
                                            .text_size(scaled(13.))
                                            .line_height(scaled(19.5)),
                                    )
                                }),
                        )
                        .child(keycap(i))
                        .on_click(cx.listener(move |this, _, w, cx| this.select(i, w, cx)))
                        .into_any_element(),
                );
            }
            if let Some(text) = &self.text {
                options.push(
                    div()
                        .flex_none()
                        .border_1()
                        .border_color(rgb(EDGE))
                        .child(
                            Textarea::new(text)
                                .appearance(false)
                                .bordered(false)
                                .text_size(scaled(13.)),
                        )
                        .into_any_element(),
                );
            }
            if let Some(input) = &self.input {
                options.push(
                    row()
                        .id("question-input")
                        .flex_none()
                        .border_1()
                        .border_color(rgb(EDGE))
                        .gap(px(12.))
                        .px(px(12.))
                        .py(px(5.))
                        .when(field.other.is_some(), |s| s.child("Other"))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(scaled(13.)),
                            ),
                        )
                        .when(field.other.is_some(), |s| {
                            s.child(keycap(field.choices.len()))
                        })
                        .into_any_element(),
                );
            }
            if self.attempted {
                error = field.content(&mut json!({})).err();
            }
        }
        let agent = self.agent();
        let error = error.map(|err| hint(err).text_color(rgb(RED)));
        let warning = error
            .is_none()
            .then(|| hint("Do not enter passwords, API keys, or other credentials here."));
        // ACP keeps these apart. Kit reports both to its model and goes on. Claude
        // Code goes on without answers after a decline but stops after a cancel.
        let refusals = hint(format!(
            "Decline tells {agent} you won’t answer, so it can go on without one. Dismiss gives no reply, and {agent} may stop."
        ));
        let dismiss = button("dismiss-question", "Dismiss", false)
            .aria_description(format!("Gives no reply. {agent} may stop."))
            .when(!narrow, |s| {
                s.child(
                    mono()
                        .text_color(rgb(MUTED))
                        .child(shortcuts::format("escape")),
                )
            })
            .on_click(cx.listener(|this, _, _, cx| this.answer(json!({"action":"cancel"}), cx)));
        let decline = button("decline", "Decline", false)
            .aria_description(format!(
                "Tells {agent} you won’t answer, so it can go on without one."
            ))
            .on_click(cx.listener(|this, _, _, cx| this.answer(json!({"action":"decline"}), cx)));
        let back = button("back", "Back", false).on_click(
            cx.listener(|this, _, w, cx| this.move_to(this.step.saturating_sub(1), true, w, cx)),
        );
        let next = button(
            "next",
            if self.step + 1 < count {
                "Next"
            } else {
                "Submit"
            },
            true,
        )
        .bg(amber_fill())
        .border_color(rgb(AMBER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(ON_AMBER))
        .when(!narrow, |s| {
            s.child(mono().child(shortcuts::format("enter")))
        })
        .on_click(cx.listener(|this, _, w, cx| this.advance(w, cx)));
        let short = short(w);
        let (inside, below) = if short {
            (Some((warning, refusals)), None)
        } else {
            (None, Some((warning, refusals)))
        };
        let explain =
            |s: Div, (warning, refusals): (Option<Div>, Div)| s.children(warning).child(refusals);
        let footer = col()
            .flex_none()
            .border_t_1()
            .border_color(rgb(EDGE))
            .gap(px(8.))
            .px(px(if narrow { 8. } else { 18. }))
            .py(px(if narrow { 8. } else { 12. }))
            .children(error)
            .when(self.below, |s| {
                s.child(hint("↓ Scroll for more.").text_color(rgb(AMBER)))
            })
            .when_some(below, explain)
            .child(
                actions()
                    .justify_between()
                    .child(actions().child(decline).child(dismiss))
                    .child(actions().when(self.step > 0, |s| s.child(back)).child(next)),
            );
        col()
            .id("question")
            .w_full()
            .min_h_0()
            .max_h(limit)
            .when(count > 1, |s| s.h(limit.min(px(480.))))
            .border_1()
            .border_color(rgb(AMBER))
            // Opaque, or the edge that shows focus would fill the card.
            .bg(rgb(BG).blend(rgb(AMBER).opacity(0.05)))
            .when(self.focused(w, cx), focus_edge)
            .child(header)
            .child(
                col()
                    .id(ui::radios(("question-body", self.step)))
                    .when_some(self.fields.get(self.step), |s, f| {
                        let label = f.schema["title"].as_str().unwrap_or(&f.name);
                        s.role(match f.kind {
                            Kind::Single | Kind::Boolean => Role::RadioGroup,
                            _ => Role::Group,
                        })
                        .aria_label(label.to_owned())
                    })
                    .min_h_0()
                    .flex_grow(1.)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(px(18.))
                    .pb(px(12.))
                    .child(form)
                    .children(options)
                    .when_some(inside, |s, notes| {
                        s.child(explain(col().flex_none().pt(px(12.)).gap(px(8.)), notes))
                    }),
            )
            .child(footer)
    }
}
impl Render for Questions {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Whether text is cut off is known only after layout.
        cx.on_next_frame(w, |this, _, cx| {
            let below = this.scroll.max_offset().y + this.scroll.offset().y > px(2.);
            if this.below != below {
                this.below = below;
                cx.notify();
            }
        });
        let body = if self.permission {
            self.gate(w, cx).into_any_element()
        } else {
            self.form(w, cx).into_any_element()
        };
        col()
            .id("question-panel")
            .track_focus(&self.focus)
            .tab_index(0)
            .capture_key_down(cx.listener(Self::key))
            .capture_key_up(cx.listener(|this, _: &KeyUpEvent, _, _| this.enter = false))
            .w_full()
            // Gives way to the composer and whatever else is open below it.
            .min_h_0()
            .flex_shrink(1.)
            .items_center()
            .px(editor::composer_edge(w))
            .pb(px(8.))
            .text_size(scaled(13.))
            .line_height(scaled(20.))
            .text_color(rgb(TX))
            .child(col().w_full().min_h_0().max_w(px(780.)).child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Guard, Instant, Press, SETTLE, Value, always_note, details, excerpt, fields, force_option,
        json, ordered, pick, press, primary, shorten, target, visible,
    };
    #[test]
    fn decisions_in_flight_do_not_reach_a_new_prompt() {
        let start = Instant::now();
        let mut guard = Guard::new(start);
        assert!(!guard.open(start));
        // An early key is ignored and restarts the wait.
        let early = start + SETTLE / 2;
        assert!(!guard.key(true, early));
        assert!(!guard.open(start + SETTLE));
        assert!(guard.open(early + SETTLE));
        // Typing into an armed prompt closes it again, so words never decide.
        let mut now = early + SETTLE;
        for (key, decisive) in [('m', false), ('a', true), ('y', true)] {
            assert!(!guard.key(decisive, now), "{key}");
            now += SETTLE / 4;
        }
        assert!(guard.key(true, now + SETTLE));
    }
    #[test]
    fn a_lasting_grant_takes_a_second_key() {
        let options = [
            json!({"kind":"allow_always","optionId":"a"}),
            json!({"kind":"allow_once","optionId":"o"}),
            json!({"kind":"reject_once","optionId":"r"}),
        ];
        assert_eq!(press(&options, None, "a"), Some(Press::Arm(0)));
        assert_eq!(press(&options, Some(0), "a"), Some(Press::Arm(0)));
        assert_eq!(
            press(&options, Some(0), "enter"),
            Some(Press::Decide(Some(0)))
        );
        assert_eq!(press(&options, Some(0), "escape"), Some(Press::Disarm));
        assert_eq!(press(&options, None, "enter"), None);
        assert_eq!(press(&options, None, "y"), Some(Press::Decide(Some(1))));
        assert_eq!(press(&options, None, "n"), Some(Press::Decide(Some(2))));
        assert_eq!(press(&options, None, "escape"), Some(Press::Decide(None)));
        assert_eq!(press(&options, Some(0), "x"), None);
    }
    #[gpui_kit::test]
    fn choosing_a_lasting_grant_only_asks_to_confirm_it(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_window(super::Questions::new);
        window
            .update(cx, |q, w, cx| {
                let past = Instant::now().checked_sub(SETTLE).unwrap();
                q.data = json!({"requestId":"1","options":[
                    {"kind":"allow_always","optionId":"a"},
                    {"kind":"allow_once","optionId":"o"},
                ]});
                q.guard = Guard(past);
                q.choose(0, w, cx);
                assert_eq!((q.armed, q.sent()), (Some(0), false));
                // The second half of a double click is ignored.
                q.permission(Some(0), None, cx);
                assert!(!q.sent());
                q.guard = Guard(past);
                q.permission(Some(0), None, cx);
                assert!(q.sent());
                // A single decision needs one step.
                q.sent.clear();
                q.settle(cx);
                q.guard = Guard(past);
                q.choose(1, w, cx);
                assert_eq!((q.armed, q.sent()), (None, true));
            })
            .unwrap();
    }
    #[test]
    fn lasting_grants_are_never_emphasised_and_are_explained() {
        let options = [
            json!({"kind":"allow_always","optionId":"a","name":"Always allow"}),
            json!({"kind":"allow_once","optionId":"o","name":"Allow"}),
            json!({"kind":"reject_once","optionId":"r","name":"Deny"}),
        ];
        assert_eq!(primary(&options), Some(1));
        assert_eq!(ordered(&options), [2, 1, 0]);
        assert_eq!(primary(&options[..1]), None);
        let note = always_note(&options, "Kit").unwrap();
        assert!(note.contains("“Always allow” is remembered by Kit"));
        assert_eq!(always_note(&options[1..], "Kit"), None);
        let known = json!({"kind":"allow_always","optionId":"a","description":"git status only"});
        assert_eq!(
            always_note(&[known], "Kit").unwrap(),
            "“a”: git status only"
        );
    }
    #[test]
    fn details_say_what_where_and_what_else() {
        let data = json!({"title":"Clean up","toolCall":{"toolCallId":"t"}});
        let earlier = json!({"rawInput":{"command":["bash","-lc","rm -rf x"],"workdir":"/tmp","sandbox":"off"},"locations":[{"path":"/tmp/x"}]});
        let d = details(&data, &earlier, "", "/work");
        assert_eq!(d.action, "run a command");
        assert_eq!(d.target, "bash -lc \"rm -rf x\"");
        assert_eq!(
            d.facts,
            [
                ("Folder", "/tmp".to_owned()),
                ("Files", "/tmp/x".into()),
                ("Description", "Clean up".into())
            ]
        );
        assert_eq!(d.fields, "sandbox");
        assert!(d.input.contains("off"));
        // The request's own command wins, and a different one stays visible.
        let data = json!({"subject":{"type":"command","command":"ls","toolCall":{"rawInput":{"command":"rm x"}}}});
        let d = details(&data, &Value::Null, "", "/work");
        assert_eq!((d.target.as_str(), d.fields.as_str()), ("ls", "command"));
        assert_eq!(d.facts, [("Session folder", "/work".to_owned())]);
        let data = json!({"toolCall":{"kind":"edit","title":"Edit a","content":[{"type":"diff","path":"a","oldText":"x","newText":"y"}]}});
        let d = details(&data, &Value::Null, "", "");
        assert_eq!((d.action, d.diff.as_str()), ("change files", "a\n-x\n+y\n"));
        // Neither repeats what the heading or the changes already say.
        let data = json!({"title":"Run a command","subject":{"command":"ls"}});
        assert!(details(&data, &Value::Null, "", "").facts.is_empty());
        let data = json!({"toolCall":{"title":"Edit","locations":[{"path":"a"},{"path":"b"}]}});
        let d = details(&data, &Value::Null, "a\n-x\n+y\n", "");
        assert_eq!(d.facts, [("Files", "b".to_owned())]);
        assert_eq!(target(&json!({})), "Requested action");
        let odd = json!({"toolCall":{"rawInput":{"command":{"rm":"x"},"cwd":7}}});
        assert_eq!(details(&odd, &Value::Null, "", "").fields, "command, cwd");
    }
    #[test]
    fn a_shortened_path_keeps_the_folder_it_names() {
        let path = "/Users/maya/code/clients/harbour/services/ferry-api";
        assert_eq!(shorten(path, 60), path);
        assert_eq!(shorten(path, 40), "/Users/…/harbour/services/ferry-api");
        assert_eq!(shorten(path, 5), "/Users/…/ferry-api");
        assert_eq!(shorten("/a-very-long-name", 5), "/a-very-long-name");
        assert_eq!(
            shorten("C:\\work\\clients\\harbour\\ferry-api\\", 24),
            "C:\\…\\harbour\\ferry-api"
        );
    }
    #[test]
    fn the_request_on_screen_stays_until_it_is_answered() {
        let ask = |id: &str| json!({"data":{"requestId":id}});
        let (a, b, c) = (ask("a"), ask("b"), ask("c"));
        let all = [a.clone(), b.clone(), c.clone()];
        assert_eq!(pick(&all, None, 0), 0);
        assert_eq!(pick(&all, Some(&b), 1), 1);
        // One before it goes, and it moves up.
        assert_eq!(pick(&all[1..], Some(&b), 1), 0);
        // Once it is gone, the next one takes its place, or the last one left.
        assert_eq!(pick(&[a.clone(), c], Some(&b), 1), 1);
        assert_eq!(pick(&[a], Some(&b), 1), 0);
    }
    #[gpui_kit::test]
    fn looking_at_another_request_never_allows_a_second_answer(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_window(super::Questions::new);
        window
            .update(cx, |q, w, cx| {
                let past = Instant::now().checked_sub(SETTLE).unwrap();
                let ask = |id: &str| {
                    json!({"kind":"permission","data":{"requestId":id,"options":[
                        {"kind":"allow_once","optionId":"o"}]}})
                };
                let (a, b) = (ask("a"), ask("b"));
                let wire = json!({"connectionId":"one"});
                let mut state = super::Transcript::default();
                state.pending = vec![a.clone(), b.clone()];
                let show = |q: &mut super::Questions, i: usize, w: &mut _, cx: &mut _| {
                    let event = if i == 0 { &a } else { &b };
                    q.show(event, &wire, &state, i, "Studio", true, w, cx);
                };
                show(q, 0, w, cx);
                // A new request never takes a decision at once.
                q.permission(Some(0), None, cx);
                assert!(!q.sent());
                q.guard = Guard(past);
                q.permission(Some(0), None, cx);
                assert!(q.sent());
                show(q, 1, w, cx);
                assert!(!q.sent() && !q.guard.open(Instant::now()));
                show(q, 0, w, cx);
                assert!(q.sent());
                q.undelivered(&json!("a"), cx);
                assert!(!q.sent());
                // A limit is never sent to a host that would ignore it.
                q.guard = Guard(past);
                q.permission(Some(0), Some(("session", Some(60))), cx);
                assert!(!q.sent());
                q.timed = true;
                q.permission(Some(0), Some(("session", Some(60))), cx);
                assert!(q.sent());
            })
            .unwrap();
    }
    #[test]
    fn hidden_text_is_shown_or_announced() {
        assert_eq!(visible("a\u{202e}b\r\tc\n"), "a\\u{202e}b\\u{d}    c\n");
        assert_eq!(excerpt("short", false), ("short", None));
        let long = format!("{}rm -rf /", "\n".repeat(400));
        let (shown, note) = excerpt(&long, false);
        assert!(!shown.contains("rm"));
        assert_eq!(note.unwrap(), "Showing 199 of 401 lines.");
        assert_eq!(excerpt(&long, true), (long.as_str(), None));
        let wide = "é".repeat(9000);
        let (shown, note) = excerpt(&wide, false);
        assert_eq!(shown.chars().count(), 6000);
        assert_eq!(note.unwrap(), "Showing 6000 of 9000 characters.");
    }
    #[test]
    fn custom_answer_replaces_single_and_honors_order() {
        let mut questions = fields(
            &json!({"properties":{"a":{"type":"string"},"b":{"oneOf":[{"const":"dog","title":"Dog"}]},"detail":{"type":"string","minLength":3}},"_meta":{"kit/questions":{"order":["b"],"require_answer":[{"selection":"b","custom":"detail"}]}}}),
        );
        assert_eq!(questions.len(), 2);
        let f = &mut questions[0];
        assert_eq!(f.name, "b");
        let mut out = json!({});
        assert!(f.content(&mut out).is_err());
        f.select(0);
        f.edit("xx".into());
        assert!(f.content(&mut out).is_err());
        f.edit("cat".into());
        f.content(&mut out).unwrap();
        assert_eq!(out, json!({"detail":"cat"}));
        f.select(0);
        out = json!({});
        f.content(&mut out).unwrap();
        assert_eq!(out, json!({"b":"dog"}));
    }
    #[test]
    fn typed_defaults_and_limits() {
        let mut questions = fields(
            &json!({"properties":{"a":{"type":"integer","minimum":0,"maximum":5},"b":{"type":"boolean","default":false},"c":{"type":"string","default":"  "},"d":{"type":"number","default":1.25}},"required":["a","b"]}),
        );
        let mut out = json!({});
        for invalid in ["", "0.5", "NaN", "1e900", "-1", "6"] {
            questions[0].edit(invalid.into());
            assert!(questions[0].content(&mut out).is_err());
        }
        questions[0].edit("0".into());
        for f in questions {
            f.content(&mut out).unwrap();
        }
        assert_eq!(out, json!({"a":0,"b":false,"d":1.25}));
    }
    #[test]
    fn multi_select_and_other_coexist() {
        let mut q = fields(
            &json!({"properties":{"p":{"type":"array","items":{"enum":["red","green","blue"]},"minItems":2,"maxItems":2},"other":{"type":"string"}},"_meta":{"kit/questions":{"require_answer":[{"selection":"p","custom":"other"}]}}}),
        );
        let mut out = json!({});
        let f = &mut q[0];
        f.select(2);
        assert!(f.content(&mut out).is_err());
        f.select(1);
        f.select(0);
        assert!(f.content(&mut out).is_err());
        f.select(1);
        f.edit("cyan".into());
        f.content(&mut out).unwrap();
        assert_eq!(out, json!({"p":["blue","red"],"other":"cyan"}));
    }
    #[test]
    fn force_requires_unambiguous_allow_once() {
        let once = json!({"kind":"allow_once","optionId":"yes"});
        assert_eq!(force_option(std::slice::from_ref(&once)), Some(0));
        assert_eq!(
            force_option(&[once.clone(), json!({"kind":"allow_once","optionId":"also"})]),
            None
        );
        assert_eq!(
            force_option(&[once, json!({"kind":"reject_once","optionId":"yes"})]),
            None
        );
        assert_eq!(
            force_option(&[json!({"kind":"allow_once","optionId":" "})]),
            None
        );
    }
}
