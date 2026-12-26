use super::*;
use gpui_kit::component::input::{
    IndentInline, Input, InputEvent, InputState, OutdentInline, Textarea, TextareaState,
};

pub(super) struct Answer {
    pub command: String,
    pub args: Value,
}

impl EventEmitter<Answer> for Questions {}

/// What is filled in so far, to show again if the question goes out of view.
pub(super) struct Partial {
    pub request: String,
    pub value: Value,
}

impl EventEmitter<Partial> for Questions {}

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
        }
    }
    /// Typed text that is not part of the answer, because an option is.
    fn unused(&self) -> bool {
        self.kind != Kind::Multi
            && !self.blank()
            && self.other.as_ref().is_some_and(|other| !other.blank())
    }
    fn empty(&self) -> bool {
        self.blank() && self.other.as_ref().is_none_or(|other| other.blank())
    }
    fn title(&self) -> &str {
        self.schema["title"].as_str().unwrap_or(&self.name)
    }
    fn edit(&mut self, text: String) {
        if let Some(other) = &mut self.other {
            other.value = Value::String(text);
            if self.kind != Kind::Multi && !other.blank() {
                self.value = Value::Null;
            }
        } else {
            self.value = Value::String(text)
        }
    }
    /// What was sent for this question, in the words the user saw.
    fn given(&self, content: &Value, hidden: &HashSet<String>) -> Given {
        let other = self.other.as_deref();
        let mut both = std::iter::once(self).chain(other);
        if both.any(|f| hidden.contains(&f.name)) {
            return Given::Hidden;
        }
        let word = |value: &Value| {
            let choice = self.choices.iter().find(|c| c.value == *value);
            choice.map_or_else(
                || match value {
                    Value::String(text) => text.trim().to_owned(),
                    value => value.to_string(),
                },
                |c| c.label.clone(),
            )
        };
        let mut parts: Vec<_> = match &content[&self.name] {
            Value::Null => vec![],
            Value::Array(values) => values.iter().map(word).collect(),
            value => vec![word(value)],
        };
        parts.retain(|part| !part.is_empty());
        let typed = other.and_then(|other| content[&other.name].as_str());
        if let Some(text) = typed.map(str::trim).filter(|text| !text.is_empty()) {
            parts.push(format!("Other: {text}"));
        }
        if parts.is_empty() {
            Given::Skipped
        } else {
            Given::Text(visible(&parts.join(", ")))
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
        if let Some(other) = self.other.as_ref().filter(|_| !self.unused()) {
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

/// The option that only refuses this request. `None` when it is not certain.
fn refusal(options: &[Value]) -> Option<usize> {
    options.iter().position(|option| {
        let id = option["optionId"].as_str().unwrap_or_default();
        option["kind"] == "reject_once"
            && !id.trim().is_empty()
            && options.iter().filter(|o| o["optionId"] == id).count() == 1
    })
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

enum Given {
    Text(String),
    Skipped,
    /// Marked as secret, so neither shown nor sent here.
    Hidden,
}

impl Given {
    fn brief(&self) -> String {
        match self {
            Self::Text(text) => brief(text),
            Self::Skipped => "Skipped".into(),
            Self::Hidden => "Hidden".into(),
        }
    }
}

/// A question of the agent, and what was answered.
struct Told {
    question: String,
    context: String,
    given: Given,
}

/// Enough of an answer to recognise it. The rest is one click away.
fn brief(text: &str) -> String {
    const LONG: usize = 80;
    let line = text.trim().lines().next().unwrap_or_default();
    let short: String = line.chars().take(LONG).collect();
    if short.len() < text.trim().len() {
        format!("{}…", short.trim_end())
    } else {
        short
    }
}

fn told(data: &Value, content: &Value) -> Vec<Told> {
    let schema = &data["requestedSchema"];
    let hidden = kernel_core::elicitation::secrets(schema);
    // Claude Code asks for “Other” in a field of its own, named after the question.
    let mut all = fields(schema);
    let names: Vec<_> = all
        .iter()
        .filter(|f| f.other.is_none())
        .map(|f| format!("{}_custom", f.name))
        .collect();
    let others: Vec<_> = all.extract_if(.., |f| names.contains(&f.name)).collect();
    for other in others {
        let whose = other.name.strip_suffix("_custom").unwrap_or_default();
        if let Some(field) = all.iter_mut().find(|f| f.name == whose) {
            field.other = Some(Box::new(other));
        }
    }
    let message = data["message"].as_str().unwrap_or_default().trim();
    let one = all.len() == 1;
    all.iter()
        .map(|f| {
            let title = f.schema["title"].as_str().unwrap_or_default().trim();
            let about = f.schema["description"].as_str().unwrap_or_default().trim();
            // Agents put the question itself in any of these.
            let texts = [about, title, if one { message } else { "" }];
            let question = texts.iter().find(|t| t.ends_with('?'));
            let question = question.copied().unwrap_or(match (one, title) {
                (true, _) if !message.is_empty() => message,
                (_, "") => f.name.as_str(),
                _ => title,
            });
            let context = [title, about]
                .into_iter()
                .filter(|t| !t.is_empty() && *t != question)
                .collect::<Vec<_>>()
                .join("\n");
            Told {
                question: visible(question),
                context: visible(&context),
                given: f.given(content, &hidden),
            }
        })
        .collect()
}

/// The questions with their answers, for whoever opens the line about them.
/// `reported` is `None` when the host did not say what was answered, and false
/// when nothing was.
fn answers(message: &str, told: &[Told], reported: Option<bool>) -> String {
    let mut out = vec![];
    if !message.is_empty() && told.iter().all(|t| t.question != message) {
        out.push(message.to_owned());
    }
    for t in told {
        let mut lines = vec![t.question.clone()];
        lines.extend((!t.context.is_empty()).then(|| t.context.clone()));
        if reported == Some(true) {
            lines.push(match &t.given {
                Given::Text(text) => format!("Answer: {text}"),
                Given::Skipped => "Skipped".into(),
                Given::Hidden => "The answer is marked as secret, so it is not shown.".into(),
            });
        }
        out.push(lines.join("\n"));
    }
    if reported.is_none() {
        out.push("The answers were not reported. The session may run in an older version of Kernel, which does not pass them on.".into());
    }
    out.join("\n\n")
}

/// One line on how a request ended, for the conversation, and what it leaves out.
/// `earlier` is what is known of its tool call, and `replayed` means it happened
/// before this window was attached. Never claims more than the host reported.
pub(super) fn record(
    event: &Value,
    decision: &Value,
    earlier: &Value,
    agent: Option<&str>,
    replayed: bool,
    remote: bool,
) -> (String, String) {
    let data = &event["data"];
    let permission = event["kind"] == "permission";
    let asked = permission.then(|| details(data, earlier, "", ""));
    let message = || data["message"].as_str().unwrap_or("a question").to_owned();
    let subject = asked.as_ref().map_or_else(message, |d| d.target.clone());
    let subject = self::subject(&subject);
    let body = asked.map(|d| d.whole(&subject));
    let child = agent.map(|agent| format!(" (for {})", first_line(&visible(agent))));
    let child = child.unwrap_or_default();
    let subject = format!("{subject}{child}");
    let who = match decision["by"].as_str() {
        Some("you") => "You",
        // A guest, who is not one of the user's own devices.
        Some(_) if decision["name"].is_string() => decision["name"].as_str().unwrap_or_default(),
        Some("agent") => "The parent agent",
        Some(_) => "Another device",
        None => "",
    };
    let options = items(&data["options"]);
    let chosen = options
        .iter()
        .find(|o| o["optionId"].is_string() && o["optionId"] == decision["optionId"]);
    let what = match decision["withdrawn"].as_str() {
        Some("agent") => "The agent withdrew its request".into(),
        Some("exit") => "Not answered before the agent process ended".into(),
        Some(_) => "Not answered before the agent was stopped".into(),
        None if who.is_empty() && replayed => "Answered earlier".into(),
        None if who.is_empty() => "Answered elsewhere".into(),
        None if !permission => match decision["action"].as_str() {
            Some("accept") => format!("{who} answered"),
            Some("decline") => format!("{who} declined to answer"),
            _ => format!("{who} dismissed without an answer"),
        },
        None => match (chosen, decision["forceScope"].as_str()) {
            (Some(_), Some(scope)) => format!(
                "{who} approved and turned on Force approve ({}, {})",
                force_scope(scope, remote).unwrap_or(scope),
                match decision["forceMinutes"].as_u64() {
                    Some(60) => "1 hour".into(),
                    Some(n) => format!("{n} minutes"),
                    None => "until turned off".to_owned(),
                }
            ),
            (Some(option), None) => {
                let name = option["name"].as_str().unwrap_or_default();
                let name = first_line(&visible(name));
                // A longer name can hold the scope, such as “for this turn”.
                let named = persistent(option) || name.split_whitespace().count() > 2;
                let name = Some(name).filter(|n| named && !n.is_empty());
                let verb = match option["kind"].as_str() {
                    Some("allow_once" | "allow_always") => "approved",
                    Some("reject_once" | "reject_always") => "rejected",
                    _ => "answered",
                };
                let scope = option["description"]
                    .as_str()
                    .filter(|_| persistent(option));
                match (name, scope) {
                    (Some(name), Some(scope)) => {
                        format!(
                            "{who} {verb} with “{name}” ({})",
                            first_line(&visible(scope))
                        )
                    }
                    (Some(name), None) => format!("{who} {verb} with “{name}”"),
                    (None, _) if persistent(option) => format!("{who} {verb} from now on"),
                    (None, _) => format!("{who} {verb}"),
                }
            }
            (None, _) if decision["optionId"].is_string() => format!("{who} answered"),
            (None, _) => format!("{who} cancelled the request"),
        },
    };
    let line = format!("{what}: {subject}");
    if let Some(body) = body {
        return (line, body);
    }
    let message = visible(data["message"].as_str().unwrap_or_default().trim());
    let told = told(data, &decision["content"]);
    let known = !who.is_empty() || !decision["withdrawn"].is_null();
    let accepted = decision["action"] == "accept";
    if !accepted || !decision["content"].is_object() {
        // Known to have no answers, or possibly answered without saying what.
        let reported = (known && !accepted).then_some(false);
        // A single question is the line itself.
        let whole = told.len() < 2 && first_line(&message) == message && reported.is_some();
        let body = if whole || told.is_empty() {
            String::new()
        } else {
            answers(&message, &told, reported)
        };
        return (line, body);
    }
    let count = told.len();
    let given = told.iter().filter(|t| !matches!(t.given, Given::Skipped));
    let given = given.count();
    let line = match &told[..] {
        [] => line,
        [one] => {
            let question = first_line(&one.question);
            match &one.given {
                Given::Skipped => format!("{who} skipped “{question}”{child}"),
                Given::Hidden => format!("{who} answered “{question}”{child}: Hidden"),
                Given::Text(text) => format!("{who} answered “{question}”{child}: {}", brief(text)),
            }
        }
        _ if given == 0 => format!("{who} skipped all {count} questions{child}"),
        _ => {
            let some = if given < count {
                format!("{given} of {count}")
            } else {
                count.to_string()
            };
            let all: Vec<_> = told.iter().map(|t| t.given.brief()).collect();
            format!(
                "{who} answered {some} questions{child}: {}",
                all.join(" · ")
            )
        }
    };
    let whole = match &told[..] {
        [] => true,
        [one] => {
            first_line(&one.question) == one.question
                && match &one.given {
                    Given::Text(text) => brief(text) == text.trim(),
                    Given::Skipped => true,
                    Given::Hidden => false,
                }
        }
        _ => false,
    };
    let body = if whole {
        String::new()
    } else {
        answers(&message, &told, Some(true))
    };
    (line, body)
}

/// The changes that a permission request was about.
pub(super) fn asked_diff(data: &Value, edits: &str) -> String {
    let (_, own) = transcript::project(&tool(data)["content"]);
    visible(if own.is_empty() { edits } else { &own })
}

/// What Kernel's own rule covers.
pub(super) fn force_scope(scope: &str, remote: bool) -> Option<&'static str> {
    Some(match scope {
        "session" => "this session",
        "harness" => "all sessions of this harness",
        "global" if remote => "all sessions on that machine",
        "global" => "all sessions on this computer",
        _ => return None,
    })
}

/// Agent text for a line of its own.
pub(super) fn subject(text: &str) -> String {
    first_line(&visible(text.trim()))
}

fn first_line(text: &str) -> String {
    let line = text.trim_start().lines().next().unwrap_or_default();
    let short: String = line.chars().take(200).collect();
    if short.len() < text.trim().len() {
        format!("{}…", short.trim_end())
    } else {
        short
    }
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

/// Characters on one line of the card, roughly, for text not laid out yet.
const WRAP: usize = 90;

/// How many lines the card leaves out before "Show all".
fn left_out(text: &str) -> usize {
    let text = visible(text);
    let shown = excerpt(&text, false).0.len();
    let rest = text[shown..].trim_matches('\n');
    rest.lines()
        .map(|line| line.chars().count().div_ceil(WRAP).max(1))
        .sum()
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
    /// Files, added lines, removed lines and rows of the diff.
    extent: (usize, usize, usize, usize),
    /// Every file of a diff that is too long to be seen at a glance.
    files: Vec<(String, (usize, usize))>,
    /// Lines of what is being approved that the card doesn't show at once.
    cut: usize,
}

impl Details {
    /// With nothing else to judge by, the input is the request.
    fn input_is_request(&self) -> bool {
        self.action == "use a tool" && self.diff.is_empty()
    }
    fn measure(mut self) -> Self {
        if self.diff.is_empty() {
            self.cut = left_out(&self.target);
            if self.input_is_request() {
                self.cut += left_out(&self.input);
            }
        } else {
            let parsed = diff::Diff::parse(&self.diff);
            let (files, added, removed) = parsed.totals();
            self.extent = (files, added, removed, parsed.len());
            if files > 1 && parsed.len() > GLANCE {
                self.files = parsed.names();
            }
            self.cut = left_out(&self.diff);
        }
        self
    }
    /// All that was asked for, to read again later. Empty when `line` says it.
    fn whole(&self, line: &str) -> String {
        let target = visible(self.target.trim_end());
        let input = Some(&self.input).filter(|i| self.input_is_request() && !i.is_empty());
        if target == line && input.is_none() && self.diff.is_empty() {
            return String::new();
        }
        let mut parts = vec![target];
        parts.extend(input.map(|input| format!("Tool input:\n{}", visible(input))));
        let facts = self.facts.iter().filter(|f| f.0 != "Description");
        parts.extend(facts.map(|(label, value)| format!("{label}: {}", visible(value))));
        parts.join("\n\n")
    }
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
    // The agent's own account of the request, in whole.
    if let Some(text) = data["description"].as_str().filter(|s| {
        let s = s.trim();
        !s.is_empty() && s != target && data["title"] != s
    }) {
        facts.push(("Agent’s note", text.to_owned()));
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
        ..Details::default()
    }
    .measure()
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

/// The longest path shown beside a decision. It wraps on narrow screens. Hardly
/// any path is longer, so the folder is in full view next to the decision.
const PATH: usize = 120;

/// The longest diff that scrolls with the card and not inside itself.
const ROWS: usize = 1000;

/// Height of a line of a command or a diff, in design pixels.
const LINE: f32 = 19.;

/// A diff with more rows than this starts with a list of its files.
const GLANCE: usize = 16;

/// Which parts of a scrolling text have been in view, from top to bottom.
#[derive(Default)]
struct Seen(Vec<(Pixels, Pixels)>);

impl Seen {
    fn add(&mut self, mut top: Pixels, mut bottom: Pixels) {
        self.0.retain(|&(a, b)| {
            let apart = b < top || a > bottom;
            if !apart {
                (top, bottom) = (top.min(a), bottom.max(b));
            }
            apart
        });
        let at = self.0.partition_point(|&(a, _)| a < top);
        self.0.insert(at, (top, bottom));
    }
    /// How much above `end` was not in view, and whether `end` itself was not.
    fn missing(&self, end: Pixels) -> (Pixels, bool) {
        // Layout rounds. Less than this is no text.
        let slack = px(2.);
        let (mut at, mut sum) = (px(0.), px(0.));
        for &(top, bottom) in self.0.iter().filter(|(top, _)| *top < end) {
            if top > at + slack {
                sum += top - at;
            }
            at = at.max(bottom);
        }
        let open = at + slack < end;
        if open {
            sum += end - at;
        }
        (sum, open)
    }
}

/// What of a request has not been in view.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rest {
    lines: usize,
    /// Its end is part of that.
    end: bool,
}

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

/// Anything that is not known to refuse may let the agent go on.
fn grants(option: &Value) -> bool {
    !option["kind"]
        .as_str()
        .is_some_and(|k| k.starts_with("reject"))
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
        let (verb, rule) = if unknown.len() == 1 {
            ("is", "this")
        } else {
            ("are", "these")
        };
        parts.push(format!(
            "{} {verb} all {harness} says about what {rule} will allow or refuse later. Kernel does not know more, and cannot undo it.",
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
    // The latest key was down already.
    repeats: bool,
    armed: Option<usize>,
    // Answers on their way, by connection and request. Looking at another request
    // and coming back must not allow a second one.
    sent: HashSet<(String, String)>,
    below: bool,
    // What of the request was in view, at which width, and what of it was not.
    seen: Seen,
    width: Pixels,
    height: Pixels,
    line: Pixels,
    rest: Option<Rest>,
    // The user was taken to its end, by asking for it or by a first approval
    // that was held back for it.
    revealed: bool,
    held: bool,
    show_all: bool,
    show_input: bool,
    expanded: bool,
    force: Option<&'static str>,
    fields: Vec<Field>,
    step: usize,
    attempted: bool,
    // The furthest step seen, and whether this one was changed since it opened.
    // A double press must not go past a step that nobody has read.
    visited: usize,
    touched: bool,
    entered: Guard,
    text: Option<Entity<TextareaState>>,
    input: Option<Entity<InputState>>,
    // Fields whose values are masked and never kept.
    secrets: HashSet<String>,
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
            repeats: false,
            armed: None,
            sent: HashSet::new(),
            below: false,
            seen: Seen::default(),
            width: px(0.),
            height: px(0.),
            line: px(LINE),
            rest: None,
            revealed: false,
            held: false,
            show_all: false,
            show_input: false,
            expanded: false,
            force: None,
            fields: vec![],
            step: 0,
            attempted: false,
            visited: 0,
            touched: false,
            entered: Guard::new(Instant::now()),
            text: None,
            input: None,
            secrets: HashSet::new(),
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
        self.focus_step(w, cx);
        self.settle(cx);
    }
    /// A step that takes text is ready for typing. Choices keep the number keys.
    fn focus_step(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let writes = self.fields.get(self.step);
        let writes = writes.is_some_and(|f| f.choices.is_empty());
        if !writes || !self.focus_text(w, cx) {
            self.focus.focus(w, cx);
        }
    }
    fn focus_text(&self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(text) = &self.text {
            text.update(cx, |s, cx| s.focus(w, cx));
        } else if let Some(input) = &self.input {
            input.update(cx, |s, cx| s.focus(w, cx));
        } else {
            return false;
        }
        true
    }
    /// Keep what is filled in. The question can leave the screen at any time.
    fn keep(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.data["requestId"].as_str() else {
            return;
        };
        let mut values = serde_json::Map::new();
        for f in &self.fields {
            let both = std::iter::once(f).chain(f.other.as_deref());
            // These values are stored on disk.
            for f in both.filter(|f| !self.secrets.contains(&f.name)) {
                values.insert(f.name.clone(), f.value.clone());
            }
        }
        cx.emit(Partial {
            request: request.to_owned(),
            value: json!({"step":self.step, "seen":self.visited, "values":values}),
        });
    }
    fn restore(&mut self, partial: &Value) -> usize {
        let last = self.fields.len().saturating_sub(1);
        let step = |key: &str| partial[key].as_u64().map_or(0, |n| (n as usize).min(last));
        for f in &mut self.fields {
            if let Some(value) = partial["values"].get(&f.name) {
                f.value = value.clone();
            }
            if let Some(other) = &mut f.other
                && let Some(value) = partial["values"].get(&other.name)
            {
                other.value = value.clone();
            }
        }
        self.visited = step("seen");
        step("step")
    }
    /// Refuse the request on screen, for a message that says what to do instead.
    /// Whatever is unclear cancels, so this never approves.
    pub(super) fn refuse(&mut self, request: &str, cx: &mut Context<Self>) -> bool {
        if self.data["requestId"] != request || self.sent() || !self.guard.open(Instant::now()) {
            return false;
        }
        if self.permission {
            self.permission(refusal(items(&self.data["options"])), None, cx);
        } else {
            self.answer(json!({"action":"decline"}), cx);
        }
        self.sent()
    }
    /// Something else is being asked, and none of it has been in view.
    fn unread(&mut self) {
        self.scroll = ScrollHandle::new();
        self.show_all = false;
        self.seen = Seen::default();
        // Unknown until layout, so an approval does not go out before.
        self.rest = Some(Rest {
            lines: 1,
            end: true,
        });
        (self.revealed, self.held) = (false, false);
    }
    /// Note what is in view, and return what was not so far. The first child of
    /// the body is what gets approved. Before layout nothing counts as seen.
    fn look(&mut self) -> Option<Rest> {
        let line = self.line;
        let view = self.scroll.bounds();
        let Some(asked) = self.scroll.bounds_for_item(0) else {
            return self.rest;
        };
        if view.size.width != self.width {
            // The lines wrap elsewhere now.
            (self.seen, self.width) = (Seen::default(), view.size.width);
        }
        let top = -self.scroll.offset().y;
        self.seen.add(top, top + view.size.height);
        let (missing, end) = self.seen.missing(asked.bottom() - view.top());
        let rows = |height: Pixels| (height / line).ceil() as usize;
        let mut rest = Rest {
            lines: rows(missing),
            end,
        };
        if !self.show_all && self.details.cut > 0 {
            rest.lines += self.details.cut;
            rest.end = true;
        } else if self.details.extent.3 > ROWS {
            // It scrolls inside itself, where nobody can tell what was in view.
            rest.lines = self.details.extent.3.saturating_sub(rows(view.size.height));
            rest.end = true;
        }
        (rest.lines > 0).then_some(rest)
    }
    /// Take the user to the end of the request. What a long command does last is
    /// what is easiest to miss.
    pub(super) fn show_end(&mut self, cx: &mut Context<Self>) {
        self.revealed = true;
        // To the marker below the text, once that is laid out in full.
        self.scroll.scroll_to_item(1);
        self.show_all = true;
        self.settle(cx);
    }
    /// What the card says about the end can take space from it. It has to stay in
    /// view then.
    fn keep_end(&mut self, cx: &mut Context<Self>) {
        let view = self.scroll.bounds();
        let before = std::mem::replace(&mut self.height, view.size.height);
        let Some(asked) = self.scroll.bounds_for_item(0).filter(|_| self.revealed) else {
            return;
        };
        let gap = asked.bottom() + self.scroll.offset().y - view.top();
        // It was at the bottom of the card, or above that.
        if gap <= before + px(2.) && gap > view.size.height + px(2.) {
            self.scroll.scroll_to_item(1);
            cx.notify();
        }
    }
    /// The end of the request is on screen.
    #[cfg(test)]
    pub(super) fn end_in_view(&self) -> bool {
        let view = self.scroll.bounds();
        let asked = self.scroll.bounds_for_item(0).unwrap();
        asked.bottom() + self.scroll.offset().y <= view.bottom() + px(2.)
    }
    /// The first approval of a request that was not all in view goes to its end
    /// instead. That happens once, however long the request is: the point is that
    /// nobody approves without having had the end in view and knowing how much
    /// else was not, and not that everybody scrolls.
    fn reveal(&mut self, cx: &mut Context<Self>) -> bool {
        self.rest = self.look();
        if self.revealed || self.rest.is_none() {
            return false;
        }
        self.held = true;
        self.show_end(cx);
        true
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
        partial: Option<&Value>,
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
                    self.unread();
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
        self.unread();
        self.expanded = false;
        self.force = None;
        // With nothing else to judge by, the input is the request.
        self.show_input = self.details.input_is_request();
        self.fields = fields(&data["requestedSchema"]);
        self.secrets = kernel_core::elicitation::secrets(&data["requestedSchema"]);
        self.visited = 0;
        let step = partial.map_or(0, |partial| self.restore(partial));
        let focus = w.focused(cx).is_none() || self.focus.contains_focused(w, cx);
        self.open(step, w, cx);
        if focus && cfg!(mobile) {
            // The phone's keyboard would cover a question nobody has read yet.
            self.focus.focus(w, cx);
        } else if focus {
            self.focus_step(w, cx);
        }
    }
    fn move_to(&mut self, step: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.open(step, w, cx);
        self.focus_step(w, cx);
        self.keep(cx);
    }
    fn open(&mut self, step: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.step = step;
        self.touched = step < self.visited && self.fields.get(step).is_some_and(|f| !f.empty());
        self.visited = self.visited.max(step);
        self.entered = Guard::new(Instant::now());
        self.scroll = ScrollHandle::new();
        self.attempted = false;
        self.text = None;
        self.input = None;
        if let Some(f) = self.fields.get(step) {
            let secret = self.secrets.contains(&f.name);
            if f.kind == Kind::Text && !secret {
                let value = f.value.as_str().unwrap_or_default().to_owned();
                let text = cx.new(|cx| {
                    let end = value.len();
                    let mut text = TextareaState::new(w, cx)
                        .rows(3)
                        .submit_on_enter(!cfg!(mobile))
                        .placeholder(if f.required {
                            "Type your answer…"
                        } else {
                            "Type your answer, or leave it empty…"
                        })
                        .default_value(value);
                    text.set_selected_range(end..end, cx);
                    text
                });
                cx.subscribe_in(&text, w, |this, e, event: &InputEvent, w, cx| {
                    if this.text.as_ref() != Some(e) {
                        return;
                    }
                    match event {
                        InputEvent::Change => this.typed(e.read(cx).value().to_string(), cx),
                        // `key` handles Enter alone, which would add a line.
                        InputEvent::PressEnter {
                            shift: false,
                            secondary: true,
                        } => this.press_enter(w, cx),
                        _ => {}
                    }
                })
                .detach();
                self.text = Some(text);
            } else if f.other.is_some()
                || matches!(f.kind, Kind::Text | Kind::Integer | Kind::Number)
            {
                let v = &f.other.as_deref().unwrap_or(f).value;
                let value = if v.is_number() {
                    v.to_string()
                } else {
                    v.as_str().unwrap_or_default().to_owned()
                };
                let placeholder = if f.other.is_some() || f.kind == Kind::Text {
                    "Type your answer…"
                } else {
                    "Enter a number…"
                };
                let input = cx.new(|cx| {
                    InputState::new(w, cx)
                        .placeholder(placeholder)
                        .default_value(value)
                        .masked(secret)
                });
                cx.subscribe_in(&input, w, |this, e, event: &InputEvent, w, cx| {
                    if this.input.as_ref() != Some(e) {
                        return;
                    }
                    match event {
                        InputEvent::Change => this.typed(e.read(cx).value().to_string(), cx),
                        InputEvent::PressEnter { shift: false, .. } => this.press_enter(w, cx),
                        _ => {}
                    }
                })
                .detach();
                self.input = Some(input);
            }
        }
        cx.notify();
    }
    fn typed(&mut self, text: String, cx: &mut Context<Self>) {
        self.fields[self.step].edit(text);
        self.touched = true;
        self.keep(cx);
        cx.notify();
    }
    /// Enter in a text field. `key` has seen the press and knows if it is held.
    fn press_enter(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if cfg!(mobile) || !self.repeats {
            self.advance(w, cx);
        }
    }
    /// Answer with the text that is already in the field below the options.
    fn use_typed(&mut self, cx: &mut Context<Self>) {
        let f = &mut self.fields[self.step];
        if f.unused() {
            f.value = Value::Null;
            self.touched = true;
            self.keep(cx);
            cx.notify();
        }
    }
    fn select(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let f = &mut self.fields[self.step];
        if index >= f.choices.len() {
            if index == f.choices.len() && f.other.is_some() {
                self.use_typed(cx);
                self.focus_text(w, cx);
            }
            return;
        }
        f.select(index);
        self.touched = true;
        // Keep focus on a choice reached with the keyboard.
        if self.typing(w, cx) || !self.focus.contains_focused(w, cx) {
            self.focus.focus(w, cx);
        }
        self.keep(cx);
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
        // Refusing never waits.
        if index.is_some_and(|i| grants(&items(&self.data["options"])[i])) && self.reveal(cx) {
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
        if grants(&items(&self.data["options"])[index]) && self.reveal(cx) {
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
    /// The step, what submitting now would send, and whether something was sent.
    #[cfg(test)]
    pub(super) fn filled(&self) -> (usize, Value, bool) {
        let mut content = json!({});
        for f in &self.fields {
            let _ = f.content(&mut content);
        }
        (self.step, content, self.sent())
    }
    #[cfg(test)]
    pub(super) fn sent_option(&self) -> Option<Value> {
        let options = items(&self.data["options"]);
        self.sent()
            .then(|| refusal(options).map(|i| options[i]["optionId"].clone()))?
    }
    #[cfg(test)]
    pub(super) fn settled(&mut self) {
        self.guard = Guard(Instant::now());
    }
    /// As if all of the request had been in view.
    #[cfg(test)]
    fn read(&mut self) {
        self.revealed = true;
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
            "home" if self.permission => -self.scroll.max_offset().y,
            "end" if self.permission => self.scroll.max_offset().y,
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
        // The rest of a double press or click, on a step that just appeared.
        if !self.touched && !self.entered.open(Instant::now()) {
            return;
        }
        let mut content = json!({});
        for (index, f) in self.fields.iter().take(self.step + 1).enumerate() {
            if f.content(&mut content).is_err() {
                if index != self.step {
                    self.move_to(index, w, cx);
                }
                self.attempted = true;
                cx.notify();
                return;
            }
        }
        if self.step + 1 < self.fields.len() {
            self.move_to(self.step + 1, w, cx)
        } else {
            self.answer(json!({"action":"accept","content":content}), cx)
        }
    }
    /// Typing on the card goes into the field of this step, so that none is lost.
    fn write(&mut self, key: &Keystroke, w: &mut Window, cx: &mut Context<Self>) {
        let text = match &key.key_char {
            Some(text) => text.clone(),
            None if key.key.chars().count() == 1 => key.key.clone(),
            None => return,
        };
        let chosen = self.fields.get(self.step);
        // An option is not replaced by a stray key.
        if text.chars().any(char::is_control)
            || chosen.is_none_or(|f| !f.choices.is_empty() && !f.empty())
            || !self.focus_text(w, cx)
        {
            return;
        }
        if let Some(field) = &self.text {
            field.update(cx, |s, cx| s.insert(text, w, cx));
        } else if let Some(field) = &self.input {
            field.update(cx, |s, cx| s.insert(text, w, cx));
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
        self.repeats = e.is_held || self.enter;
        // macOS reports no release for a key that goes with Command.
        self.enter = k.key == "enter" && !k.modifiers.platform;
        if k.modifiers.platform || k.modifiers.control || k.modifiers.alt || k.key == "tab" {
            return;
        }
        if self.permission {
            return self.permission_key(e, w, cx);
        }
        if self.scroll_key(&k.key, cx) {
            return cx.stop_propagation();
        }
        if cfg!(desktop)
            && k.key == "enter"
            && !k.modifiers.shift
            && let Some(text) = &self.text
            && self.typing(w, cx)
        {
            if !text.read(cx).is_composing() {
                self.press_enter(w, cx);
                w.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if k.key == "escape" {
            if self.typing(w, cx) && !self.fields[self.step].empty() {
                // Leaves the text first. Going on to dismiss takes another press.
                self.focus.focus(w, cx);
                self.settle(cx);
            } else if !e.is_held {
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
                } else {
                    self.write(k, w, cx);
                }
            } else {
                self.write(k, w, cx);
            }
        } else if !e.is_held && self.text.is_some() {
            self.write(k, w, cx);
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
fn keycap(index: usize, works: bool) -> Div {
    mono().text_color(rgb(MUTED)).child(if index < 9 && works {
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
            .line_height(scaled(LINE))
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
        // Every file is named before the first of them fills the card.
        let files = self.details.files.iter().enumerate();
        let files = files.map(|(i, (path, changed))| {
            row()
                .id(("request-file", i))
                .gap(px(12.))
                .font_family(MONO)
                .text_size(scaled(12.))
                .child(div().min_w_0().child(path.clone()))
                .child(timeline::stats(*changed).flex_none())
        });
        let files: Vec<_> = files.collect();
        col()
            .gap(px(4.))
            .when(!files.is_empty(), |s| {
                s.child(col().pb(px(6.)).children(files))
            })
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
            .when(!self.details.diff.is_empty(), |s| {
                // How much there is to approve, before anyone scrolls.
                let (files, added, removed, _) = self.details.extent;
                let files = format!("{files} file{}", if files == 1 { "" } else { "s" });
                s.child(fact(
                    "Changes",
                    format!("{files}, +{added} −{removed}"),
                    format!("{files}, {added} lines added, {removed} removed"),
                ))
            })
    }
    /// What is being approved, and what the agent says about it. Only the first
    /// has to be in view before an approval goes out.
    fn request(&self, w: &mut Window, cx: &mut Context<Self>) -> (Div, Div) {
        let d = &self.details;
        let runs = d.action == "run a command";
        // The folder is above, but maybe shortened. Files and purpose are here.
        let (asked, about): (Vec<_>, Vec<_>) = d
            .facts
            .iter()
            .filter(|(label, value)| {
                !is_folder(label) || shorten(&visible(value), PATH) != visible(value)
            })
            .partition(|(label, _)| is_folder(label) || *label == "Files" && !runs);
        let fact = |(label, value): &(&'static str, String)| {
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
        };
        // A diff says more than a title such as “Edit 2 files”, so it leads.
        let edits = !d.diff.is_empty();
        let toggle = |open: bool| if open { "▾" } else { "▸" };
        let input = |s: Div, cx: &mut Context<Self>| {
            s.when(!d.input.is_empty(), |s| {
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
        };
        let facts = |facts: Vec<_>| col().gap(px(3.)).children(facts.into_iter().map(fact));
        let mut request = col()
            .flex_none()
            .gap(px(10.))
            .child(if edits {
                self.changes(w, cx)
            } else {
                self.block("", &d.target, cx)
            })
            .when(!asked.is_empty(), |s| s.child(facts(asked)));
        let mut rest = col()
            .flex_none()
            .gap(px(10.))
            .when(edits, |s| {
                s.child(div().text_size(scaled(12.5)).child(visible(&d.target)))
            })
            .when(!about.is_empty(), |s| s.child(facts(about)))
            .when(!d.note.trim().is_empty(), |s| {
                s.child(self.block("Details", d.note.trim(), cx))
            });
        if d.input_is_request() {
            request = input(request, cx);
        } else {
            rest = input(rest, cx);
        }
        (request, rest)
    }
    /// How much of the request was out of view and what an approval does about it.
    pub(super) fn notice(&self) -> Option<(String, u32)> {
        let what = if !self.details.diff.is_empty() {
            "diff"
        } else if self.details.action == "run a command" {
            "command"
        } else {
            "request"
        };
        // Before layout nobody knows what is in view.
        let laid_out = self.scroll.bounds_for_item(0).is_some();
        if !laid_out || self.sent() || self.armed.is_some() && self.rest.is_none() {
            return None;
        }
        let long = self.details.extent.3 > ROWS;
        let rest = self.rest.map(|rest| {
            let s = if rest.lines == 1 { "" } else { "s" };
            (rest, format!("About {} line{s}", rest.lines))
        });
        let text = match (self.revealed, rest) {
            (false, Some((_, lines))) if long => {
                format!("↓ {lines} of the {what} are out of view. The first approval only says so.")
            }
            (false, Some((_, lines))) => {
                format!("↓ {lines} of the {what} are out of view. Approving shows the end first.")
            }
            (true, Some((rest, lines))) => {
                let held = if self.held { "Not approved yet. " } else { "" };
                let seen = if rest.end {
                    format!("{lines} of the {what} have not been in view.")
                } else {
                    format!(
                        "This is the end of the {what}. {lines} before it have not been in view."
                    )
                };
                let again = if self.held {
                    " Approve again to go ahead."
                } else {
                    ""
                };
                format!("{held}{seen}{again}")
            }
            (true, None) if self.held => format!(
                "Not approved yet. You have now seen the whole {what}. Approve again to go ahead."
            ),
            _ if self.below => return Some(("↓ More details below.".into(), MUTED)),
            _ => return None,
        };
        Some((text, AMBER))
    }
    /// That notice, with the way to the end of the request.
    fn out_of_view(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (text, color) = self.notice()?;
        let status = hint(text.clone())
            .id("out-of-view")
            .role(Role::Status)
            .aria_label(text)
            .min_w_0()
            .text_color(rgb(color));
        let long = self.details.extent.3 > ROWS;
        let end = !self.revealed && self.rest.is_some() && !long;
        let end = end.then(|| {
            button("show-end", "Show the end", false).on_click(cx.listener(|this, _, w, cx| {
                this.focus.focus(w, cx);
                this.show_end(cx);
            }))
        });
        let row = row().flex_wrap().gap_x(px(10.)).gap_y(px(6.));
        Some(row.child(status).children(end))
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
        let (asked, about) = self.request(w, cx);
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
                    .gap(px(10.))
                    .child(asked)
                    // Marks the end of it, and takes up no space.
                    .child(div().flex_none().h_0().mt(px(-10.)))
                    .child(about),
            )
            .child(
                col()
                    .flex_none()
                    .gap(px(8.))
                    .p(px(12.))
                    .border_t_1()
                    .border_color(rgb(EDGE))
                    .children(self.out_of_view(cx))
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
    /// Whether the number keys choose, Escape dismisses and Enter goes on right
    /// now. Each key is shown only where it does what it says.
    fn keys(&self, w: &Window, cx: &App) -> (bool, bool, bool) {
        let keys = cfg!(desktop) && self.focused(w, cx);
        let typing = self.typing(w, cx);
        let filled = self.fields.get(self.step).is_some_and(|f| !f.empty());
        // On an option or a button, Enter is that control's.
        let enter = typing || self.focus.is_focused(w);
        (keys && !typing, keys && !(typing && filled), keys && enter)
    }
    fn form(&self, w: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let count = self.fields.len();
        let limit = w.viewport_size().height * share(w);
        let narrow = w.viewport_size().width <= px(520.);
        let (numbers, escape, enter) = self.keys(w, cx);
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
                        .child(keycap(i, numbers))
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
                        // The field binds Tab to indentation, which traps the keyboard.
                        .capture_action(|_: &IndentInline, w, cx| {
                            w.focus_next(cx);
                            cx.stop_propagation();
                        })
                        .capture_action(|_: &OutdentInline, w, cx| {
                            w.focus_prev(cx);
                            cx.stop_propagation();
                        })
                        .child(
                            Textarea::new(text)
                                .aria_label(field.title().to_owned())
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
                        .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.use_typed(cx)))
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
                            s.child(keycap(field.choices.len(), numbers))
                        })
                        .into_any_element(),
                );
            }
            if field.unused() {
                options.push(
                    hint("What you typed is kept but not sent, because an option is selected.")
                        .flex_none()
                        .pt(px(6.))
                        .into_any_element(),
                );
            }
            if self.attempted {
                error = field.content(&mut json!({})).err();
            }
        }
        let agent = self.agent();
        // Say so before it goes out, wherever in the question that is.
        let last = self.step + 1 >= count;
        let empty: Vec<_> = self
            .fields
            .iter()
            .filter(|f| !f.required && f.empty())
            .collect();
        let empty = (last && error.is_none() && !empty.is_empty()).then(|| {
            let names: Vec<_> = empty.iter().map(|f| format!("“{}”", f.title())).collect();
            let text = format!("No answer to {}. It will be sent empty.", names.join(", "));
            hint(text.clone())
                .id("left-empty")
                .role(Role::Status)
                .aria_label(text)
                .text_color(rgb(AMBER))
        });
        let skips = !last
            && self
                .fields
                .get(self.step)
                .is_some_and(|f| !f.required && f.empty());
        let error = error.map(|err| hint(err).text_color(rgb(RED)));
        let secret = self.fields.get(self.step);
        let secret = secret.is_some_and(|f| self.secrets.contains(&f.name));
        // Said once, at the first question that takes text.
        let writes = |f: &Field| f.other.is_some() || f.choices.is_empty();
        let first = self.fields.iter().position(writes) == Some(self.step);
        let warning = (error.is_none() && (secret || first)).then(|| {
            hint(if secret {
                "Marked as secret. Kernel sends the answer to the agent and does not show or keep it."
            } else {
                "Do not enter passwords, API keys, or other credentials here."
            })
        });
        // ACP keeps these apart. Kit reports both to its model and goes on. Claude
        // Code goes on without answers after a decline but stops after a cancel.
        // Said once, and by the buttons at every step. A phone has no pointer to ask
        // them with, but there the note scrolls with the question.
        let refusals = (self.step == 0 || cfg!(mobile)).then(|| {
            hint(format!(
                "Decline: {agent} can go on without an answer. Dismiss: no reply, and {agent} may stop."
            ))
        });
        let tip = |text: String| {
            move |w: &mut Window, cx: &mut App| {
                gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(w, cx)
            }
        };
        let silent = format!("Gives no reply. {agent} may stop.");
        let refuses = format!("Tells {agent} you won’t answer, so it can go on without one.");
        let dismiss = button("dismiss-question", "Dismiss", false)
            .aria_description(silent.clone())
            .tooltip(tip(silent))
            .when(escape, |s| {
                s.child(
                    mono()
                        .text_color(rgb(MUTED))
                        .child(shortcuts::format("escape")),
                )
            })
            .on_click(cx.listener(|this, _, _, cx| this.answer(json!({"action":"cancel"}), cx)));
        let decline = button("decline", "Decline", false)
            .aria_description(refuses.clone())
            .tooltip(tip(refuses))
            .on_click(cx.listener(|this, _, _, cx| this.answer(json!({"action":"decline"}), cx)));
        let back = button("back", "Back", false).on_click(
            cx.listener(|this, _, w, cx| this.move_to(this.step.saturating_sub(1), w, cx)),
        );
        let next = button(
            "next",
            if skips {
                "Skip"
            } else if !last {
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
        .when(enter, |s| s.child(mono().child(shortcuts::format("enter"))))
        .on_click(cx.listener(|this, _, w, cx| this.advance(w, cx)));
        let short = short(w);
        let (inside, below) = if short {
            (Some((warning, refusals)), None)
        } else {
            (None, Some((warning, refusals)))
        };
        let explain = |s: Div, (warning, refusals): (Option<Div>, Option<Div>)| {
            s.children(warning).children(refusals)
        };
        let footer = col()
            .flex_none()
            .border_t_1()
            .border_color(rgb(EDGE))
            .gap(px(8.))
            .px(px(if narrow { 8. } else { 18. }))
            .py(px(if narrow { 8. } else { 12. }))
            .children(error)
            .children(empty)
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
        cx.on_next_frame(w, |this, w, cx| {
            let below = this.scroll.max_offset().y + this.scroll.offset().y > px(2.);
            this.line = scaled(LINE).to_pixels(w.rem_size());
            this.keep_end(cx);
            let rest = this.look().filter(|_| this.permission);
            if (this.below, this.rest) != (below, rest) {
                (this.below, this.rest) = (below, rest);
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
        json, ordered, pick, press, primary, refusal, shorten, target, visible,
    };
    #[test]
    fn refusing_never_picks_an_option_that_could_approve() {
        let no = json!({"kind":"reject_once","optionId":"no"});
        let yes = json!({"kind":"allow_once","optionId":"yes"});
        let never = json!({"kind":"reject_always","optionId":"never"});
        assert_eq!(refusal(&[yes.clone(), never.clone(), no.clone()]), Some(2));
        assert_eq!(refusal(&[yes, never]), None);
        // The same ID twice, once to allow.
        assert_eq!(
            refusal(&[no, json!({"kind":"allow_once","optionId":"no"})]),
            None
        );
        assert_eq!(
            refusal(&[json!({"kind":"reject_once","optionId":" "})]),
            None
        );
    }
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
                q.read();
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
        assert!(note.starts_with("“Always allow” is all Kit says about what this will allow"));
        assert!(note.contains("cannot undo it"));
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
    fn only_what_was_never_in_view_is_missing() {
        let mut seen = super::Seen::default();
        let at = |n: f32| super::px(n);
        assert_eq!(seen.missing(at(100.)), (at(100.), true));
        seen.add(at(0.), at(100.));
        assert_eq!(seen.missing(at(100.)), (at(0.), false));
        assert_eq!(seen.missing(at(1000.)), (at(900.), true));
        // The end was in view, but not what is between.
        seen.add(at(900.), at(1000.));
        assert_eq!(seen.missing(at(1000.)), (at(800.), false));
        // Scrolling back fills it, in any order.
        seen.add(at(500.), at(600.));
        seen.add(at(80.), at(520.));
        assert_eq!(seen.missing(at(1000.)), (at(300.), false));
        seen.add(at(590.), at(910.));
        assert_eq!(seen.missing(at(1000.)), (at(0.), false));
        assert_eq!(seen.0.len(), 1);
    }
    #[test]
    fn a_long_diff_names_all_its_files_and_counts_what_is_left_out() {
        let lines = |n: usize| "x\n".repeat(n);
        let diff = |name: &str, n: usize| json!({"type":"diff","path":name,"oldText":"","newText":lines(n)});
        let ask = |content: Vec<Value>| {
            let data = json!({"toolCall":{"kind":"edit","title":"Edit","content":content}});
            details(&data, &Value::Null, "", "").measure()
        };
        let long = ask(vec![diff("a.rs", 60), diff("b.rs", 2)]);
        let names: Vec<_> = long.files.iter().map(|f| (f.0.as_str(), f.1.0)).collect();
        assert_eq!(names, [("a.rs", 60), ("b.rs", 2)]);
        // One glance is enough for these.
        assert!(ask(vec![diff("a.rs", 2), diff("b.rs", 2)]).files.is_empty());
        assert!(ask(vec![diff("a.rs", 60)]).files.is_empty());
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
                    q.show(event, &wire, &state, i, "Studio", None, true, w, cx);
                };
                show(q, 0, w, cx);
                q.read();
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
                q.read();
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
    fn the_record_has_each_question_with_its_answer() {
        let schema = json!({"properties":{
            "db":{"type":"string","title":"Database","description":"Which database?","oneOf":[{"const":"pg","title":"Postgres"}]},
            "db_other":{"type":"string"},
            "env":{"type":"array","title":"Where?","items":{"anyOf":[{"const":"s","title":"Staging"},{"const":"p","title":"Production"}]}},
            "note":{"type":"string","title":"Anything else?"},
            "token":{"type":"string","title":"Token?","writeOnly":true}},
            "_meta":{"kit/questions":{"order":["db","env","note","token"],"require_answer":[{"selection":"db","custom":"db_other"}]}}});
        let event =
            json!({"kind":"elicitation","data":{"message":"Two things.","requestedSchema":schema}});
        let told =
            |decision: Value| super::record(&event, &decision, &Value::Null, None, false, false);
        let (line, body) = told(json!({"by":"device","action":"accept",
            "content":{"db":"pg","env":["s","p"],"token":"hunter2"}}));
        assert_eq!(
            line,
            "Another device answered 3 of 4 questions: Postgres · Staging, Production · Skipped · Hidden"
        );
        assert_eq!(
            body,
            "Two things.\n\nWhich database?\nDatabase\nAnswer: Postgres\n\nWhere?\nAnswer: Staging, Production\n\nAnything else?\nSkipped\n\nToken?\nThe answer is marked as secret, so it is not shown."
        );
        let (line, body) =
            told(json!({"by":"you","action":"accept","content":{"db_other":"SQLite\nfor now"}}));
        assert!(line.contains(": Other: SQLite… · Skipped"), "{line}");
        assert!(body.contains("Answer: Other: SQLite\nfor now"));
        // An older host names whoever answered, but not what.
        let (line, body) = told(json!({"by":"device","action":"accept"}));
        assert_eq!(line, "Another device answered: Two things.");
        assert!(body.contains("Which database?") && body.contains("were not reported"));
        // Nothing was answered, and nothing claims that it was.
        let (_, body) = told(json!({"by":"you","action":"decline"}));
        assert!(body.contains("Where?") && !body.contains("reported") && !body.contains("Skipped"));
    }
    #[test]
    fn a_short_answer_to_one_question_needs_only_its_line() {
        // The shape Claude Code sends: “Other” is a field of its own.
        let event = json!({"kind":"elicitation","data":{"message":"Which port?","requestedSchema":{"properties":{
            "question_0":{"type":"string","title":"Port","oneOf":[{"const":"4321","title":"4321"}]},
            "question_0_custom":{"type":"string","title":"Other"}}}}});
        let told = |content: Value| {
            let decision = json!({"by":"you","action":"accept","content":content});
            super::record(&event, &decision, &Value::Null, Some("Load"), false, false)
        };
        let line = |text: &str| (text.to_owned(), String::new());
        assert_eq!(
            told(json!({"question_0":"4321"})),
            line("You answered “Which port?” (for Load): 4321")
        );
        assert_eq!(
            told(json!({"question_0_custom":"8080"})),
            line("You answered “Which port?” (for Load): Other: 8080")
        );
        assert_eq!(
            told(json!({})),
            line("You skipped “Which port?” (for Load)")
        );
        let long = "word ".repeat(40);
        let (line, body) = told(json!({"question_0_custom":long}));
        assert!(line.ends_with('…') && body.contains(long.trim()));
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
