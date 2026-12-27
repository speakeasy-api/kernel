//! Session-local, variable-height transcript. GPUI measures the viewport plus
//! overscan. A row's identity is its stable turn index, not its revision.
use super::*;
use crate::transcript::{Media, Tool, Turn};
use content::{Console, CopyButton, output};
use find::Place;
use gpui_kit::base::SelectableText;

mod find;

/// Shared with the composer, so both columns line up.
const COLUMN: f32 = 780.;

/// Lines of a long failed output that show above it once it is opened.
const EXCERPT: usize = 5;
/// Lines of output that its panel shows without scrolling.
const FITS: usize = 20;

pub(super) enum TimelineEvent {
    /// The inspector opened or closed. True returns typing to the composer.
    Inspect(bool),
    Rewind(String),
    /// Go on after a failed turn.
    Continue,
    /// Send the failed prompt again.
    Resend,
    Error(String),
    Open(String),
}

#[derive(Default)]
struct Activity {
    id: String,
    category: &'static str,
    kind: String,
    title: String,
    session_id: String,
    status: String,
    settled: bool,
    body: SharedString,
    media: Vec<Media>,
    diff: SharedString,
    stats: (usize, usize),
    raw_input: Value,
    raw_output: Value,
    input_bytes: usize,
    output_bytes: usize,
    // What the row shows of its output. Worked out once per change, not per
    // frame.
    exact: bool,
    pretty: Option<SharedString>,
    raw: SharedString,
    raw_json: bool,
    cut: bool,
    exit: Option<SharedString>,
    // Worked out when first drawn: opening a conversation must not read the
    // output of every failed call in it.
    excerpt: std::cell::OnceCell<output::Excerpt>,
    parent: Option<String>,
    retry: Option<(String, u64)>,
    retry_deadline: Option<Instant>,
    retry_reason: Option<&'static str>,
    approved: bool,
    open: bool,
    run_open: bool,
    context_open: Option<bool>,
    arrival: Option<Instant>,
    ended: Option<Instant>,
    tab: Option<&'static str>,
    /// Whether long lines of the output wrap, once the user chose.
    wrap: Option<bool>,
}

fn activity_summary(items: &[Activity]) -> (String, String) {
    let (mut groups, mut thoughts, mut results) = (0, 0, 0);
    let mut in_run = false;
    let mut latest = &items[0];
    for item in items {
        match item.category {
            "tool_call" if item.parent.is_some() => continue,
            "tool_call" if !in_run => groups += 1,
            "thought" => thoughts += 1,
            "landed" => results += 1,
            _ => {}
        }
        in_run = item.category == "tool_call";
        latest = item;
    }
    let title = latest.preview_title();
    // Many titles begin with the kind of work already.
    let named = title
        .to_lowercase()
        .starts_with(&format!("{} ", latest.kind.to_lowercase()));
    let caption = if latest.category == "tool_call" && !named {
        format!("{} {title}", latest.kind)
    } else {
        title
    };
    let counts = [
        (groups, "tool group"),
        (thoughts, "thought"),
        (results, "background result"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, label)| format!("{n} {label}{}", if n == 1 { "" } else { "s" }))
    .collect::<Vec<_>>()
    .join(" · ");
    (caption, counts)
}

/// What a folded run of tool calls worked on: its files and commands, in order.
fn run_title(calls: &[&Activity]) -> String {
    let mut titles: Vec<String> = Vec::new();
    for call in calls {
        let title = call.preview_title();
        let title = if title.trim().is_empty() {
            call.kind.clone()
        } else {
            title
        };
        if titles.last() != Some(&title) {
            titles.push(title);
        }
    }
    titles.join(" · ")
}

pub(super) fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64().round() as u64;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

fn pretty(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        _ => serde_json::to_string_pretty(value).unwrap_or_default(),
    }
}

fn structured(text: &str) -> Option<Value> {
    if !text.trim_start().starts_with(['[', '{']) {
        return None;
    }
    serde_json::from_str(text).ok()
}

fn thought_heading(text: &str) -> Option<&str> {
    text.lines().rev().find_map(|line| {
        let line = line.trim();
        let title = line.trim_start_matches('#');
        if (1..=6).contains(&(line.len() - title.len())) && title.starts_with(' ') {
            Some(title.trim())
        } else {
            line.strip_prefix("**")?.strip_suffix("**").map(str::trim)
        }
    })
}

pub(super) fn agent_notice(prompt: &str) -> Option<(String, &str)> {
    let (sender, body) = prompt
        .strip_prefix("[Kernel message from agent ")?
        .split_once("]\n")?;
    let name = serde_json::from_str::<String>(sender).ok()?;
    (!name.trim().is_empty() && !body.trim().is_empty()).then_some((name, body))
}

// Stretch the text to the remaining row width so GPUI measures the ellipsis
// after the fixed controls and status labels have taken their space.
fn preview_slot() -> Div {
    col()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_overflow(TextOverflow::Truncate("...".into()))
}

impl Activity {
    fn sync(&mut self, tool: &Tool) {
        self.id.clone_from(&tool.id);
        self.category = tool.category;
        self.kind = match tool.metadata["kind"].as_str() {
            Some("execute") => "run",
            Some("switch_mode") => "mode",
            Some(kind @ ("read" | "edit" | "delete" | "move" | "search" | "think" | "fetch")) => {
                kind
            }
            _ => "tool",
        }
        .to_owned();
        self.parent = tool.metadata["_meta"]["kit/parentToolCallId"]
            .as_str()
            .map(str::to_owned);
        let retry = &tool.metadata["_meta"]["kit/providerRetry"];
        self.retry = retry["route"]
            .as_str()
            .zip(retry["attempts"].as_u64())
            .filter(|(route, attempts)| {
                !route.is_empty()
                    && *attempts > 0
                    && matches!(tool.status.as_str(), "scheduled" | "succeeded" | "stopped")
            })
            .map(|(route, attempts)| (route.to_owned(), attempts));
        self.retry_deadline = tool.retry_deadline;
        self.retry_reason = match retry["category"].as_str() {
            Some("idle_timeout") => Some("Stream timed out"),
            Some("attempt_timeout") => Some("Request timed out"),
            Some("transport") => Some("Connection failed"),
            Some("http_status") => Some("Provider rejected the request"),
            Some("authentication") => Some("Authentication failed"),
            Some("invalid_request") => Some("Invalid request"),
            Some("protocol") => Some("Invalid provider response"),
            _ => None,
        };
        self.title.clone_from(&tool.title);
        self.session_id.clone_from(&tool.session_id);
        let mut changed = self.status != tool.status;
        self.status.clone_from(&tool.status);
        self.settled = tool.settled;
        if self.category == "thought" {
            self.title = thought_heading(&tool.body).unwrap_or("Thought").to_owned();
        }
        if self.category == "compaction" {
            self.title = match self.status.as_str() {
                "failed" => "Compaction failed",
                "in_progress" if self.settled => "Compaction did not finish",
                "in_progress" => "Compacting context…",
                _ => "Compacted context",
            }
            .into();
        }
        if self.category == "tool_call" && self.title == "Tool" {
            self.title = tool.metadata["locations"][0]["path"]
                .as_str()
                .unwrap_or(&tool.id)
                .to_owned();
        }
        let body = if tool.fallback && tool.metadata["error"].is_null() {
            ""
        } else {
            &tool.body
        };
        self.exact = !tool.prose();
        let body = if self.exact && tool.category == "tool_call" && tool.media.is_empty() {
            output::unwrap_fence(body).unwrap_or(body)
        } else {
            body
        };
        // The terminal behind a call can change without the call.
        if changed || !tool.media.is_empty() || !self.media.is_empty() {
            self.excerpt.take();
        }
        changed = self.body.as_ref() != body;
        if changed {
            self.body = body.to_owned().into();
        }
        self.cut = tool.cut;
        self.exit = exit_note(&tool.metadata["exitStatus"]);
        self.media.clone_from(&tool.media);
        if self.diff.as_ref() != tool.diff {
            self.diff = tool.diff.clone().into();
            self.stats = (0, 0);
            for line in self.diff.lines() {
                if line.starts_with('+') && !line.starts_with("+++ ") {
                    self.stats.0 += 1;
                }
                if line.starts_with('-') && !line.starts_with("--- ") {
                    self.stats.1 += 1;
                }
            }
        }
        if self.raw_input != tool.metadata["rawInput"] {
            self.raw_input.clone_from(&tool.metadata["rawInput"]);
            self.input_bytes = json_bytes(std::slice::from_ref(&self.raw_input));
        }
        if self.raw_output != tool.metadata["rawOutput"] {
            self.raw_output.clone_from(&tool.metadata["rawOutput"]);
            self.output_bytes = json_bytes(std::slice::from_ref(&self.raw_output));
            changed = true;
        }
        if changed {
            self.excerpt.take();
            self.outline();
        }
        self.approved = tool.auto_approved;
    }

    /// Decide what the raw result adds to the output. Harnesses often send the
    /// same text in both places.
    fn outline(&mut self) {
        (self.pretty, self.raw, self.raw_json) = (None, "".into(), false);
        let value = &self.raw_output;
        if value.is_null() {
            return;
        }
        if let Some(text) = raw_text(value) {
            // Blocks can be joined with other blank lines there.
            if !text.split_whitespace().eq(self.body.split_whitespace()) {
                self.raw = text.into();
            }
            return;
        }
        // The harness wrote this value on one line. Its own spacing is lost.
        if structured(&self.body).as_ref() == Some(value) {
            self.pretty = Some(pretty(value).into());
            return;
        }
        let only_exit = value
            .as_object()
            .is_some_and(|o| o.len() == 1 && o.contains_key("exit_code"));
        if !only_exit || self.body.is_empty() {
            (self.raw, self.raw_json) = (pretty(value).into(), true);
        }
    }

    /// The terminal that is all of this output, if there is one.
    fn console(&self) -> Option<&str> {
        match self.media.as_slice() {
            [one] if one.range == (0..self.body.len()) => match &one.kind {
                transcript::MediaKind::Terminal(id) => Some(id.as_str()),
                _ => None,
            },
            _ => None,
        }
    }

    fn preview_title(&self) -> String {
        match self.title.split_once([
            '\r', '\n', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
        ]) {
            Some((first, _)) => format!("{}...", first.trim_end()),
            None => self.title.clone(),
        }
    }

    fn is_context(&self) -> bool {
        matches!(self.category, "thought" | "tool_call" | "landed")
    }

    fn notice_title(&self, live: bool, now: Instant) -> String {
        let Some((route, attempts)) = &self.retry else {
            return self.title.clone();
        };
        if self.status != "scheduled" {
            return self.title.clone();
        }
        let provider = transcript::provider(route).unwrap_or("the model provider");
        let Some(deadline) = self.retry_deadline.filter(|_| live) else {
            return format!("Retry scheduled for {provider} · Attempt {attempts}");
        };
        let remaining = deadline.saturating_duration_since(now);
        let mut title = if remaining.is_zero() {
            format!("Reconnecting to {provider}…")
        } else {
            let tenths = remaining.as_nanos().div_ceil(100_000_000);
            format!("Retrying {provider} in {}.{}s", tenths / 10, tenths % 10)
        };
        if let Some(reason) = self.retry_reason {
            title.push_str(" · ");
            title.push_str(reason);
        }
        format!("{title} · Attempt {attempts}")
    }

    fn continues_retry(&self, next: &Activity) -> bool {
        if self.status != "scheduled" || self.session_id != next.session_id {
            return false;
        }
        match (&self.retry, &next.retry) {
            (Some((a, n)), Some((b, m))) => {
                a == b && (m > n || (m == n && next.status == "stopped"))
            }
            _ => false,
        }
    }

    fn failed(&self) -> bool {
        matches!(self.status.as_str(), "failed" | "error")
    }

    fn running(&self) -> bool {
        !self.settled && matches!(self.status.as_str(), "in_progress" | "running")
    }

    /// The state in words. Some harnesses never report one.
    fn state(&self) -> Option<&'static str> {
        Some(match self.status.as_str() {
            "pending" | "in_progress" | "running" if self.settled => "No result",
            "completed" | "done" => "Done",
            "failed" | "error" => "Failed",
            "stopped" | "cancelled" => "Stopped",
            "in_progress" | "running" => "Running",
            "pending" | "scheduled" => "Waiting",
            _ => return None,
        })
    }

    /// What a screen reader says for the row.
    fn spoken(&self) -> String {
        let mut text = if self.category == "tool_call" {
            format!("{} {}", self.kind, self.title)
        } else {
            self.title.clone()
        };
        if self.stats != (0, 0) {
            text.push_str(&format!(
                ", {} added, {} removed",
                self.stats.0, self.stats.1
            ));
        }
        if self.approved {
            text.push_str(", approved automatically");
        }
        if let Some(state) = self.state() {
            text.push_str(", ");
            text.push_str(state);
        }
        text
    }

    fn tabs(&self) -> Vec<&'static str> {
        let mut tabs = Vec::new();
        if !self.diff.is_empty() {
            tabs.push("Diff");
        }
        if !self.body.is_empty() || !self.raw.is_empty() {
            tabs.push("Output");
        }
        if self.raw_input["script"].is_string() {
            tabs.push("Source");
        }
        if !self.raw_input.is_null() {
            tabs.push("Input");
        }
        tabs
    }

    fn detail(
        &self,
        turn: usize,
        i: usize,
        timeline: &Timeline,
        window: &mut Window,
        cx: &mut Context<Timeline>,
    ) -> Div {
        let tabs = self.tabs();
        let mut detail = col()
            .w_full()
            .min_w_0()
            .bg(rgb(PANEL))
            .p(px(10.))
            .gap(px(8.))
            .when(self.state() == Some("No result"), |s| {
                s.child(div().text_color(rgb(MUTED)).child(NO_RESULT))
            });
        let Some(tab) = self
            .tab
            .filter(|t| tabs.contains(t))
            .or_else(|| tabs.first().copied())
        else {
            return detail.child(mono().text_color(rgb(MUTED)).child("Nothing to show yet."));
        };
        let mut bar = row().flex_wrap().gap(px(4.));
        for label in tabs {
            bar = bar.child(
                action(label)
                    .role(Role::Tab)
                    .aria_selected(label == tab)
                    .when(label == tab, |s| s.text_color(rgb(TX)).bg(rgb(HOVER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(entry) =
                            this.turns.get_mut(turn).and_then(|t| t.tools.get_mut(i))
                        {
                            entry.tab = Some(label);
                            if this.inline {
                                this.resize(turn, cx);
                            } else {
                                cx.notify();
                            }
                        }
                    })),
            );
        }
        let height = px(if timeline.inline { 396. } else { 720. });
        let how = output::Exact {
            console: self.kind == "run",
            wrap: match self.wrap {
                Some(true) => output::Wrap::Always,
                Some(false) => output::Wrap::Never,
                // Whoever opens a failure wants to read it, not its columns.
                None if self.failed() => output::Wrap::Always,
                None if matches!(self.kind.as_str(), "tool" | "fetch" | "think" | "mode") => {
                    output::Wrap::Prose
                }
                None => output::Wrap::Never,
            },
            height,
        };
        let console = self
            .console()
            .and_then(|id| timeline.console(&self.session_id, id));
        let body: SharedString = match tab {
            "Diff" => self.diff.clone(),
            "Input" => pretty(&self.raw_input).into(),
            "Source" => pretty(&self.raw_input["script"]).into(),
            _ if self.body.is_empty() => self.raw.clone(),
            _ => self.body.clone(),
        };
        // The button copies what the tool wrote, not how it is drawn.
        let copy = match &console {
            Some(console) if tab == "Output" => console.output.clone(),
            _ => body.clone(),
        };
        let exact = tab == "Output" && self.exact && self.pretty.is_none() && !self.raw_json;
        let wrap = (exact && output::wide(&copy)).then(|| {
            let on = how.wrap == output::Wrap::Always;
            action("Wrap lines")
                .gap(px(6.))
                .toggled(on)
                .when(on, |s| s.text_color(rgb(TX)))
                .child(icon(if on { "check" } else { "minus" }, 11., MUTED))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(entry) = this.turns.get_mut(turn).and_then(|t| t.tools.get_mut(i)) {
                        entry.wrap = Some(!on);
                        if this.inline {
                            this.resize(turn, cx);
                        } else {
                            cx.notify();
                        }
                    }
                }))
        });
        detail = detail.child(
            bar.child(div().flex_1())
                .children(wrap)
                .child(CopyButton::icon(
                    "copy",
                    format!("Copy {}", tab.to_lowercase()),
                    copy,
                )),
        );
        let key = format!("detail-{turn}-{i}-{tab}");
        let structure = match tab {
            "Source" => Some(("runlet", &body)),
            "Input" => Some(("json", &body)),
            "Diff" => None,
            _ if self.body.is_empty() => self.raw_json.then_some(("json", &body)),
            _ => self.pretty.as_ref().map(|text| ("json", text)),
        };
        let terminal = |id: &str| timeline.console(&self.session_id, id);
        detail = detail.child(if let Some((lang, text)) = structure {
            content::render(key, &fenced(lang, text), window, cx)
        } else if tab == "Diff" || body.starts_with("diff --git ") || body.starts_with("@@ ") {
            diff::view(key, &body, height, window, cx).into_any_element()
        } else if self.body.is_empty() {
            output::view(key, body, how, window, cx)
        } else if self.exact {
            content::render_output(key, &body, &self.media, terminal, how, window, cx)
        } else {
            content::render_acp(key, &body, &self.media, terminal, None, window, cx)
        });
        // Nothing to add, or the terminal already shows the text of its result.
        if tab != "Output"
            || self.body.is_empty()
            || self.raw.is_empty()
            || (console.is_some() && !self.raw_json)
        {
            return detail;
        }
        let key = format!("raw-{turn}-{i}");
        detail.child(if self.raw_json {
            content::render(key, &fenced("json", &self.raw), window, cx)
        } else {
            output::view(key, self.raw.clone(), how, window, cx)
        })
    }
}

/// A raw result that is only text, however the harness wrapped it.
fn raw_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Object(fields) => {
            let text = fields.get("text")?.as_str()?;
            let plain = fields
                .iter()
                .all(|(key, v)| key == "text" || (key == "type" && v == "text"));
            plain.then(|| text.to_owned())
        }
        Value::Array(items) if !items.is_empty() => {
            // A list of strings is data. Blocks of text say that they are text.
            let block = |v: &Value| v.is_object().then(|| raw_text(v)).flatten();
            let texts = items.iter().map(block).collect::<Option<Vec<_>>>()?;
            Some(texts.join("\n"))
        }
        _ => None,
    }
}

/// How a command ended, unless it went well.
fn exit_note(status: &Value) -> Option<SharedString> {
    if let Some(signal) = status["signal"].as_str() {
        return Some(format!("Ended by signal {signal}").into());
    }
    let code = status["exitCode"].as_i64().filter(|code| *code != 0)?;
    Some(format!("Exit code {code}").into())
}

const NO_RESULT: &str =
    "This never reported a result. It may have kept running after the turn ended.";

fn fenced(lang: &str, text: &str) -> String {
    let longest = text
        .lines()
        .map(|line| line.trim_start().chars().take_while(|c| *c == '~').count())
        .max()
        .unwrap_or_default();
    let fence = "~".repeat(3.max(longest + 1));
    format!("{fence}{lang}\n{text}\n{fence}")
}

// Bound the extra work after cloning a structured payload. If the estimate
// cannot be completed, charge more than either inactive budget so the copy
// is released when hidden rather than retaining an arbitrarily large tree.
const JSON_VISITS: usize = 16_384;
const OVERSIZED: usize = 128 * 1024 * 1024;

fn json_bytes(values: &[Value]) -> usize {
    fn measure(value: &Value, remaining: &mut usize, depth: usize) -> Option<usize> {
        *remaining = remaining.checked_sub(1)?;
        let depth = depth.checked_sub(1)?;
        match value {
            Value::String(s) => Some(s.capacity()),
            Value::Array(a) => {
                let mut bytes = a.capacity() * size_of::<Value>();
                for child in a {
                    bytes += measure(child, remaining, depth)?;
                }
                Some(bytes)
            }
            Value::Object(o) => {
                let mut bytes = o.len() * size_of::<(String, Value)>();
                for (key, child) in o {
                    bytes += key.capacity() + measure(child, remaining, depth)?;
                }
                Some(bytes)
            }
            _ => Some(0),
        }
    }
    let mut remaining = JSON_VISITS;
    values
        .iter()
        .map(|value| measure(value, &mut remaining, 128))
        .sum::<Option<usize>>()
        .unwrap_or(OVERSIZED)
}

#[derive(Default)]
struct Message {
    revision: u64,
    prompt: SharedString,
    prompt_time: SharedString,
    sender: Option<SharedString>,
    reply_times: Vec<SharedString>,
    prompt_media: Vec<Media>,
    replies: Vec<(usize, SharedString, Vec<Media>)>,
    status: String,
    marker: Option<String>,
    message_id: Option<String>,
    tools: Vec<Activity>,
    terminals: Vec<Activity>,
    plans: Vec<Value>,
    cache_bytes: usize,
    arrival: Option<Instant>,
}

impl Message {
    fn sync(&mut self, turn: &Turn, root: Option<&str>) {
        self.revision = turn.revision;
        if self.prompt.as_ref() != turn.prompt {
            self.prompt = turn.prompt.clone().into();
        }
        self.prompt_media.clone_from(&turn.prompt_media);
        if turn.parts.is_empty() {
            self.replies.clear();
            if !turn.reply.is_empty() {
                self.replies
                    .push((turn.tools.len(), turn.reply.clone().into(), vec![]));
            }
        } else {
            self.replies.resize_with(turn.parts.len(), Default::default);
            for (i, (pos, body, media)) in self.replies.iter_mut().enumerate() {
                *pos = turn.part_positions[i];
                if body.as_ref() != turn.parts[i] {
                    *body = turn.parts[i].clone().into();
                }
                media.clone_from(&turn.part_media[i]);
            }
        }
        if self.prompt_time.is_empty() && !self.prompt.is_empty() {
            self.prompt_time = message_time(turn.prompt_at);
        }
        self.sender = turn.sender.clone().map(Into::into);
        self.reply_times.truncate(self.replies.len());
        while self.reply_times.len() < self.replies.len() {
            self.reply_times.push(message_time(
                turn.reply_at.get(self.reply_times.len()).copied(),
            ));
        }
        self.status.clone_from(&turn.status);
        self.marker.clone_from(&turn.marker);
        self.plans.clone_from(&turn.plans);
        self.message_id.clone_from(&turn.message_id);
        let now = Instant::now();
        // Child messages have their own dock transcript. Keep reply anchors in
        // root coordinates even when a child streams between two root calls.
        let mut visible = 0;
        let mut terminals = 0;
        let mut replies = self.replies.iter_mut().peekable();
        for (index, tool) in turn.tools.iter().enumerate() {
            while replies.peek().is_some_and(|r| r.0 == index) {
                replies.next().unwrap().0 = visible;
            }
            if root.is_some_and(|id| !tool.session_id.is_empty() && id != tool.session_id) {
                continue;
            }
            // Terminal events patch the output of an existing tool, not a
            // standalone timeline item or a boundary between activity groups.
            if tool.category == "terminal" {
                if self.terminals.len() == terminals {
                    self.terminals.push(Activity::default());
                }
                self.terminals[terminals].sync(tool);
                terminals += 1;
                continue;
            }
            if self.tools.len() == visible {
                self.tools.push(Activity {
                    arrival: tool.started.or(Some(now)),
                    ..Default::default()
                });
            }
            self.tools[visible].sync(tool);
            visible += 1;
        }
        for reply in replies {
            reply.0 = visible;
        }
        self.tools.truncate(visible);
        self.terminals.truncate(terminals);
        self.cache_bytes = self.prompt.len()
            + self
                .replies
                .iter()
                .map(|(_, text, _)| text.len())
                .sum::<usize>()
            + json_bytes(&self.plans);
        for tool in self.tools.iter().chain(&self.terminals) {
            self.cache_bytes += tool.body.len() + tool.diff.len() + tool.raw.len();
            self.cache_bytes += tool.pretty.as_ref().map_or(0, |s| s.len());
            self.cache_bytes += tool.input_bytes + tool.output_bytes;
        }
        // Keep a folded group's clock stable across incremental body and status patches.
        for (position, text, _) in &self.replies {
            if !text.is_empty()
                && let Some(previous) = position.checked_sub(1).and_then(|i| self.tools.get_mut(i))
            {
                previous.ended.get_or_insert(now);
            }
        }
    }

    /// The lines of a failed call that most likely say why.
    fn excerpt(&self, i: usize) -> &output::Excerpt {
        let tool = &self.tools[i];
        tool.excerpt.get_or_init(|| self.why(tool))
    }

    fn why(&self, tool: &Activity) -> output::Excerpt {
        if tool.category != "tool_call" || !tool.failed() {
            return Default::default();
        }
        let terminal = tool.media.iter().rev().find_map(|media| match &media.kind {
            transcript::MediaKind::Terminal(id) => self
                .terminals
                .iter()
                .find(|t| t.id == *id && t.session_id == tool.session_id),
            _ => None,
        });
        let mut why = match terminal {
            Some(terminal) => output::excerpt(&terminal.body, EXCERPT, terminal.cut),
            None if tool.media.is_empty() => output::excerpt(&tool.body, EXCERPT, tool.cut),
            None => Default::default(),
        };
        if why.text.is_empty() && !tool.raw_json {
            why = output::excerpt(&tool.raw, EXCERPT, false);
        }
        if why.text.is_empty()
            && let Some(note) = terminal.and_then(|t| t.exit.as_ref())
        {
            why.text = note.clone();
        }
        why
    }

    /// The text after the last activity is the answer. Earlier replies narrate.
    /// A request that ends later says nothing about the answer.
    fn answer(&self) -> Option<usize> {
        let worked = self.tools.iter().rposition(|t| t.category != "decision");
        let worked = worked.map_or(0, |i| i + 1);
        let last = self
            .replies
            .iter()
            .rposition(|(_, text, _)| !text.is_empty());
        last.filter(|&i| self.replies[i].0 >= worked)
    }

    fn ends_in_context(&self) -> bool {
        self.tools.last().is_some_and(Activity::is_context)
            && !self
                .replies
                .iter()
                .any(|(i, text, _)| *i == self.tools.len() && !text.is_empty())
    }

    fn delivery(&self) -> Option<(String, &str)> {
        if !self.prompt_media.is_empty() {
            return None;
        }
        agent_notice(&self.prompt)
    }

    fn rewind_id(&self) -> Option<&String> {
        self.message_id.as_ref().filter(|id| {
            !id.trim().is_empty() && !self.prompt.is_empty() && self.delivery().is_none()
        })
    }
}

/// How the user can go on after a failed turn.
#[derive(Default, PartialEq)]
struct Recovery {
    // The conversation holds work that sending the prompt again would repeat.
    progressed: bool,
    returned: bool,
    resend: Option<transcript::Resend>,
}

impl Recovery {
    fn new(transcript: &Transcript) -> Option<Self> {
        let failed = !transcript.running
            && transcript.error.is_some()
            && transcript
                .turns
                .last()
                .is_some_and(|turn| turn.status == "Failed");
        failed.then(|| Self {
            progressed: transcript.progressed(),
            returned: transcript.returned,
            resend: transcript.resend(),
        })
    }

    fn sends(&self) -> bool {
        self.resend.as_ref().is_some_and(|r| !r.missing)
    }

    /// What each choice would send.
    fn says(&self) -> String {
        let mut text = String::new();
        if self.progressed {
            text.push_str("Continue asks the agent to go on from here. ");
        }
        if self.returned {
            text.push_str("Your message was not finished, so it is kept below.");
        }
        let Some(resend) = &self.resend else {
            return text.trim_end().to_owned();
        };
        let files = match resend.files {
            0 => String::new(),
            1 => "1 attachment".into(),
            n => format!("{n} attachments"),
        };
        if resend.missing {
            text.push_str("Its attachments are not on this device. Add them again to resend it.");
            return text;
        }
        let prompt = sessions::prompt_title(&resend.text);
        text.push_str(&match (resend.text.trim().is_empty(), files.is_empty()) {
            (false, true) => format!("Send again repeats “{prompt}”"),
            (false, false) => format!("Send again repeats “{prompt}” with {files}"),
            (true, _) if resend.files == 1 => "Send again repeats your attachment".into(),
            (true, _) => format!("Send again repeats your {files}"),
        });
        text.push_str(if self.progressed {
            " from the start, so finished work may be done twice."
        } else {
            "."
        });
        text
    }
}

/// An existing conversation without any content to show.
#[derive(Clone, PartialEq)]
pub(super) struct Missing {
    pub heading: &'static str,
    pub reason: String,
}

pub(super) struct Timeline {
    pub(super) session: Option<(WeakEntity<Kernel>, String)>,
    pub(super) list: ListState,
    turns: Vec<Message>,
    unread: bool,
    pub(super) harness: &'static str,
    awaiting: bool,
    pub(super) agent: String,
    pub(super) cwd: String,
    pub(super) file_search: bool,
    revision: Option<u64>,
    last_sync: Instant,
    cached_bytes: usize,
    clock: Option<Task<()>>,
    running: bool,
    compacting: bool,
    truncated: bool,
    error: Option<String>,
    recovery: Option<Recovery>,
    pub disconnected: bool,
    /// This subagent waits for an answer, which its own transcript cannot know.
    pub held: bool,
    /// The user asked this turn to stop and the agent hasn't yet.
    pub stopping: bool,
    /// Why an existing conversation has nothing to show.
    pub missing: Option<Missing>,
    /// Someone else's session, which has no forks of ours.
    pub foreign: bool,
    agents: HashMap<String, Value>,
    selected_agent: Option<String>,
    selected: Option<(usize, usize)>,
    agents_tab: bool,
    inline: bool,
    collapse_activity: bool,
    expand_thoughts: bool,
    reduced_motion: bool,
    rem_size: Pixels,
    find: Option<find::Find>,
    // The end of the conversation is out of sight.
    away: bool,
    // The list reports its scrolling to this view.
    watched: bool,
    // Keep this row under the pointer while the column changes width.
    hold: Option<(usize, usize, Pixels)>,
    row_at: std::rc::Rc<std::cell::Cell<Option<Pixels>>>,
}

impl EventEmitter<TimelineEvent> for Timeline {}

impl Timeline {
    pub(super) fn for_session(key: &str, cwd: &str, cx: &mut Context<Kernel>) -> Entity<Self> {
        let owner = cx.weak_entity();
        cx.new(|_| {
            let mut view = Self::new();
            view.session = Some((owner, key.to_owned()));
            view.cwd = cwd.to_owned();
            view
        })
    }

    pub(super) fn new() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            session: None,
            list,
            turns: Vec::new(),
            unread: false,
            harness: "unknown",
            awaiting: false,
            held: false,
            agent: String::new(),
            cwd: String::new(),
            file_search: false,
            revision: None,
            last_sync: Instant::now(),
            cached_bytes: 0,
            clock: None,
            running: false,
            compacting: false,
            truncated: false,
            error: None,
            recovery: None,
            disconnected: false,
            stopping: false,
            missing: None,
            foreign: false,
            agents: HashMap::new(),
            selected_agent: None,
            selected: None,
            agents_tab: false,
            inline: true,
            collapse_activity: false,
            expand_thoughts: false,
            reduced_motion: false,
            rem_size: px(0.),
            find: None,
            away: false,
            watched: false,
            hold: None,
            row_at: Default::default(),
        }
    }

    pub(super) fn preferences(
        &mut self,
        inline: bool,
        collapse_activity: bool,
        reduced_motion: bool,
        cx: &mut Context<Self>,
    ) {
        if (self.inline, self.collapse_activity, self.reduced_motion)
            == (inline, collapse_activity, reduced_motion)
        {
            return;
        }
        self.reduced_motion = reduced_motion;
        self.inline = inline;
        self.collapse_activity = collapse_activity;
        self.list.remeasure_items(0..self.turns.len());
        cx.notify();
    }

    pub(super) fn toggle_thoughts(&mut self, cx: &mut Context<Self>) {
        self.expand_thoughts = !self.expand_thoughts;
        for turn in &mut self.turns {
            for item in &mut turn.tools {
                if self.expand_thoughts && item.context_open == Some(false) {
                    item.context_open = None;
                }
                if item.category == "thought" {
                    item.open = self.expand_thoughts;
                }
            }
        }
        self.list.remeasure_items(0..self.turns.len());
        cx.notify();
    }

    fn console(&self, session: &str, id: &str) -> Option<Console> {
        self.turns
            .iter()
            .rev()
            .flat_map(|t| t.terminals.iter())
            .find(|t| {
                t.category == "terminal"
                    && t.id == id
                    && (session.is_empty() || session == t.session_id)
            })
            .map(|t| Console {
                command: t.title.clone().into(),
                output: t.body.clone(),
                state: t.exit.clone().or_else(|| {
                    let state = t.state().filter(|state| *state != "Done")?;
                    Some(state.into())
                }),
                cut: t.cut,
            })
    }

    /// Whether the inspector has something to show.
    pub(super) fn inspecting(&self) -> bool {
        self.selected.is_some() || (self.agents_tab && !self.agents.is_empty())
    }

    fn latest_inspectable(&self) -> Option<(usize, usize)> {
        self.turns.iter().enumerate().rev().find_map(|(t, turn)| {
            let i = turn
                .tools
                .iter()
                .rposition(|tool| tool.category == "tool_call" && !tool.tabs().is_empty())?;
            Some((t, i))
        })
    }

    pub(super) fn inspectable(&self) -> bool {
        !self.agents.is_empty() || self.latest_inspectable().is_some()
    }

    /// Open the inspector on the latest tool call, or close it.
    pub(super) fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        if self.inspecting() {
            self.close_inspector(true, cx);
            return;
        }
        self.selected = self.latest_inspectable();
        self.agents_tab = self.selected.is_none();
        cx.emit(TimelineEvent::Inspect(false));
        cx.notify();
    }

    /// Focus inside the inspector has nowhere to stay, so it moves to the composer.
    fn close_inspector(&mut self, compose: bool, cx: &mut Context<Self>) {
        self.hold_row(self.row_at.get());
        self.selected = None;
        self.agents_tab = false;
        cx.emit(TimelineEvent::Inspect(compose));
        cx.notify();
    }

    fn hold_row(&mut self, at: Option<Pixels>) {
        let view = self.list.viewport_bounds();
        self.hold = self
            .selected
            .zip(at.filter(|y| (view.top()..view.bottom()).contains(y)))
            .map(|((turn, i), y)| (turn, i, y));
    }

    pub(super) fn select(
        &mut self,
        index: usize,
        i: usize,
        at: Option<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(tool) = self
            .turns
            .get_mut(index)
            .and_then(|turn| turn.tools.get_mut(i))
        else {
            return;
        };
        if tool.category != "tool_call" {
            tool.open = !tool.open;
            self.resize(index, cx);
            return;
        }
        let old = self.selected;
        let close = old == Some((index, i)) && !self.agents_tab;
        if !self.inline && self.inspecting() == close {
            self.selected = Some((index, i));
            self.hold_row(at);
            cx.emit(TimelineEvent::Inspect(false));
        }
        self.selected = (!close).then_some((index, i));
        self.agents_tab = false;
        if self.inline {
            if let Some((previous, _)) = old
                && previous != index
            {
                self.list.remeasure_items(previous..previous + 1);
            }
            self.resize(index, cx);
        } else {
            cx.notify();
        }
    }

    fn activity_line(
        &self,
        index: usize,
        i: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tool = &self.turns[index].tools[i];
        let (mark, color) = match tool.state() {
            Some("Done") => ("check", GREEN),
            Some("Failed") => ("x", RED),
            Some("Stopped") => ("stop", RED),
            Some("Running") => ("", TX),
            _ => ("", MUTED),
        };
        let open = if tool.category == "tool_call" {
            self.selected == Some((index, i))
        } else {
            tool.open
        };
        let marks = self.marks(index, Place::Tool(i), cx);
        let visit = marks
            .as_ref()
            .and_then(|m| m.current)
            .map(|spot| spot.visit);
        let held = self.hold.is_some_and(|(t, j, _)| (t, j) == (index, i));
        let mut panel = col()
            .when(open || held || visit.is_some(), |s| {
                let this = cx.weak_entity();
                let row_at = self.row_at.clone();
                s.on_children_prepainted(move |rows, window, _| {
                    let Some(line) = rows.first().copied() else {
                        return;
                    };
                    row_at.set(Some(line.center().y));
                    if held {
                        Timeline::settle_row(&this, line, window);
                    }
                    if let Some(visit) = visit {
                        Timeline::show_match(&this, visit, line, window);
                    }
                })
            })
            .id(("entry", i))
            .w_full()
            .min_w_0()
            .when(tool.parent.is_some(), |s| {
                s.pl(px(18.)).border_l_1().border_color(rgb(EDGE))
            });
        if tool.category == "landed" {
            return panel.child(turn_marker(tool.title.clone(), tool.failed()));
        }
        if tool.category == "notice" {
            let live = self.running
                && !self.awaiting
                && !self.compacting
                && index + 1 == self.turns.len()
                && i + 1 == self.turns[index].tools.len()
                && tool.ended.is_none();
            let color = match tool.status.as_str() {
                "error" | "failed" | "stopped" => RED,
                "warning" | "scheduled" => AMBER,
                _ => MUTED,
            };
            return panel
                .gap(px(4.))
                .child(
                    mono()
                        .text_color(rgb(color))
                        .child(tool.notice_title(live, Instant::now())),
                )
                .child(SelectableText::new("description", tool.body.clone()).in_paint_order());
        }
        if tool.category == "decision" && tool.body.is_empty() && tool.diff.is_empty() {
            let line = tool.preview_title();
            return panel.child(
                // Like other records, and unlike what the agent says.
                mono()
                    .id("decision")
                    .role(Role::Label)
                    .aria_label(line.clone())
                    .text_color(rgb(MUTED))
                    .child(div().min_w_0().child(match &marks {
                        Some(marks) => marks.title(line),
                        None => StyledText::new(line),
                    })),
            );
        }
        let title = preview_slot().child(match &marks {
            Some(marks) => marks.title(tool.preview_title()),
            None => StyledText::new(tool.preview_title()),
        });
        let click = cx.listener(move |this, event: &ClickEvent, _, cx| {
            this.select(index, i, Some(event.position().y), cx)
        });
        let line = if tool.category == "tool_call" {
            // Success is quiet. Anything else says so in words.
            let state = row()
                .min_w(px(24.))
                .flex_none()
                .gap(px(6.))
                .justify_end()
                .pr(px(6.))
                .text_size(scaled(11.5))
                .text_color(rgb(color))
                .when_some(tool.state(), |s, state| {
                    let lost = self.disconnected && tool.running();
                    let state = if lost { "Was running" } else { state };
                    // The end of the conversation has the only moving mark.
                    s.when(state != "Done", |s| s.child(state))
                        .child(if mark.is_empty() {
                            div().size(px(6.)).bg(rgb(color)).into_any_element()
                        } else {
                            icon(mark, 12., color).into_any_element()
                        })
                });
            let content = [div()
                .w(px(72.))
                .flex_none()
                .pl(px(12.))
                .text_color(rgb(if open { TX } else { DIM }))
                .child(tool.kind.clone())
                .into_any_element()]
            .into_iter()
            .chain(
                tool.approved
                    .then(|| approval_bolt(true).into_any_element()),
            )
            .chain([title.pr(px(16.)).into_any_element()])
            .chain((tool.stats != (0, 0)).then(|| stats(tool.stats).into_any_element()))
            .chain([state.into_any_element()]);
            let height = px(if compact(window) { 44. } else { 28. });
            if tool.tabs().is_empty() {
                row()
                    .id("toggle")
                    .role(Role::Group)
                    .aria_label(tool.spoken())
                    .w_full()
                    .border_l_2()
                    .border_color(rgb(if tool.failed() { RED } else { EDGE }))
                    .min_h(height)
                    .font_family(MONO)
                    .text_size(scaled(12.5))
                    .text_color(rgb(MUTED))
                    .children(content)
                    .into_any_element()
            } else {
                ui::control("toggle", Role::Button, tool.spoken())
                    .aria_expanded(open)
                    .w_full()
                    .border_l_2()
                    .border_color(rgb(if open {
                        TX
                    } else if tool.failed() {
                        RED
                    } else {
                        EDGE
                    }))
                    .min_h(height)
                    .font_family(MONO)
                    .text_size(scaled(12.5))
                    .text_color(rgb(if open { TX } else { MUTED }))
                    .when(open, |s| s.bg(rgb(PANEL)))
                    .hover(|s| s.bg(rgb(PANEL)).text_color(rgb(TX)))
                    .children(content)
                    .on_click(click)
                    .into_any_element()
            }
        } else if tool.category == "compaction" {
            ui::control("toggle", Role::Button, tool.spoken())
                .aria_expanded(open)
                .w_full()
                .min_h(px(if compact(window) { 44. } else { 32. }))
                .border_l_2()
                .border_color(rgb(if tool.failed() { RED } else { EDGE }))
                .px(px(12.))
                .gap(px(8.))
                .text_size(scaled(13.))
                .text_color(rgb(if tool.failed() { RED } else { MUTED }))
                .hover(|s| s.bg(rgb(HOVER)))
                .child(fold_mark(open))
                .child(title)
                .on_click(click)
                .into_any_element()
        } else if tool.category == "decision" {
            ui::control("toggle", Role::Button, tool.title.clone())
                .aria_expanded(open)
                .w_full()
                .gap(px(6.))
                .min_h(px(if compact(window) { 44. } else { 24. }))
                .font_family(MONO)
                .text_size(scaled(11.))
                .text_color(rgb(MUTED))
                .hover(|s| s.text_color(rgb(TX)))
                .child(fold_mark(open))
                .child(title)
                .on_click(click)
                .into_any_element()
        } else if tool.category == "thought" {
            ui::control("toggle", Role::Button, format!("Thought: {}", tool.title))
                .aria_expanded(open)
                .mx(px(-6.))
                .px(px(6.))
                .gap(px(6.))
                .min_h(px(if compact(window) { 44. } else { 24. }))
                .text_size(scaled(13.5))
                .text_color(rgb(DIM))
                .hover(|s| s.text_color(rgb(TX)))
                .child(fold_mark(open))
                .child(title)
                .on_click(click)
                .into_any_element()
        } else {
            disclosure("toggle", tool.spoken(), open)
                .child(title)
                .when_some(tool.state(), |s, state| {
                    s.child(mono().text_color(rgb(color)).child(state))
                })
                .on_click(click)
                .into_any_element()
        };
        panel = panel.child(line);
        // Agents recover from most failures, so a failed call stays folded like any
        // other. In a long output the cause would need a search, so it comes first.
        let excerpt = (open && self.inline)
            .then(|| self.turns[index].excerpt(i).clone())
            .filter(|why| !why.text.is_empty() && why.lines > FITS);
        if let Some(excerpt) = excerpt {
            panel = panel.child(
                div()
                    .id("why")
                    .w_full()
                    .min_w_0()
                    .border_l_2()
                    .border_color(rgb(RED))
                    .pl(px(if compact(window) { 12. } else { 72. }))
                    .pr(px(12.))
                    .pb(px(6.))
                    .font_family(MONO)
                    .font_features(FontFeatures::disable_ligatures())
                    .text_size(scaled(12.))
                    .line_height(scaled(19.))
                    .text_color(rgb(MUTED))
                    .when(!excerpt.note.is_empty(), |s| {
                        s.child(div().text_color(rgb(DIM)).child(excerpt.note))
                    })
                    .child(SelectableText::new("excerpt", excerpt.text).in_paint_order()),
            );
        }
        if open && tool.category == "thought" {
            panel = panel.child(
                col()
                    .mt(px(8.))
                    .text_color(rgb(DIM))
                    .child(content::render_acp(
                        format!("thought-{index}-{i}"),
                        &tool.body,
                        &tool.media,
                        |id| self.console(&tool.session_id, id),
                        None,
                        window,
                        cx,
                    )),
            );
        } else if open && tool.category == "decision" && tool.exact {
            // What was asked for, as the card showed it.
            let how = output::Exact {
                console: false,
                wrap: output::Wrap::Always,
                height: px(396.),
            };
            let key = |part: &str| format!("asked-{part}-{index}-{i}");
            panel = panel.child(
                col()
                    .bg(rgb(PANEL))
                    .p(px(10.))
                    .gap(px(8.))
                    .text_color(rgb(TX))
                    .when(!tool.body.is_empty(), |s| {
                        let copy = CopyButton::icon("copy", "Copy", tool.body.clone());
                        let text = tool.body.clone();
                        let text = output::view(key("text"), text, how, window, cx);
                        let line = row().items_start().gap(px(8.));
                        // The lines that fit, and a clean edge after them, look complete.
                        let count = tool.body.lines().count();
                        let rows = tool
                            .body
                            .lines()
                            .map(|l| l.chars().count().div_ceil(90).max(1));
                        let more = rows.sum::<usize>() > FITS;
                        s.child(line.child(div().flex_1().min_w_0().child(text)).child(copy))
                            .when(more, |s| {
                                let note = if count == 1 {
                                    "One long line. Scroll to read all of it.".to_owned()
                                } else {
                                    format!("{count} lines. Scroll to read them all.")
                                };
                                s.child(mono().text_color(rgb(MUTED)).child(note))
                            })
                    })
                    .when(!tool.diff.is_empty(), |s| {
                        s.child(diff::view(key("diff"), &tool.diff, how.height, window, cx))
                    }),
            );
        } else if open && tool.category == "decision" {
            // What the user wrote, exactly. Never read as Markdown.
            panel = panel.child(
                div()
                    .pl(px(18.))
                    .py(px(4.))
                    .text_color(rgb(TX))
                    .child(SelectableText::new("answers", tool.body.clone()).in_paint_order()),
            );
        } else if open && (tool.category != "tool_call" || self.inline) {
            panel = panel.child(tool.detail(index, i, self, window, cx));
        }
        panel
    }

    fn live_context(&self) -> bool {
        self.running
            && !self.disconnected
            && !self.compacting
            && !self.awaiting
            && self.collapse_activity
            && self.turns.last().is_some_and(Message::ends_in_context)
    }

    fn activity_group(
        &self,
        index: usize,
        start: usize,
        end: usize,
        context: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (ui::Control, bool) {
        let tools = &self.turns[index].tools[start..end];
        let first = &tools[0];
        let selected = self.inline
            && self
                .selected
                .is_some_and(|(t, i)| t == index && (start..end).contains(&i));
        let open = if context {
            first.context_open.unwrap_or(false)
                || selected
                || tools
                    .iter()
                    .any(|t| t.category == "thought" && t.open && first.context_open.is_none())
        } else {
            first.run_open || selected
        };
        let calls = tools
            .iter()
            .filter(|tool| tool.category == "tool_call" && tool.parent.is_none())
            .collect::<Vec<_>>();
        let failed = tools
            .iter()
            .filter(|t| t.parent.is_none() && t.failed())
            .count();
        let unfinished = calls
            .iter()
            .filter(|t| t.state() == Some("No result"))
            .count();
        let running = !self.disconnected
            && tools
                .iter()
                .any(|t| t.parent.is_none() && t.running() && t.category == "tool_call");
        let counts = calls
            .iter()
            .fold((0, 0), |(a, d), t| (a + t.stats.0, d + t.stats.1));
        let (title, summary) = if context {
            activity_summary(tools)
        } else {
            (run_title(&calls), String::new())
        };
        let count = calls.len();
        let chevron = if open {
            "chevron-down"
        } else {
            "chevron-right"
        };
        let message = &self.turns[index];
        let live = context
            && index + 1 == self.turns.len()
            && end == message.tools.len()
            && self.live_context();
        let latest = tools
            .iter()
            .rev()
            .find(|t| t.parent.is_none())
            .unwrap_or(first);
        let elapsed = first.arrival.and_then(|start| {
            let stop = tools
                .last()?
                .ended
                .or_else(|| message.tools.get(end)?.arrival);
            // The composer has the only running clock.
            let duration = stop.filter(|_| !live)?.saturating_duration_since(start);
            (duration >= Duration::from_millis(500)).then(|| elapsed_label(duration))
        });
        let small = || {
            mono()
                .flex_none()
                .text_size(scaled(11.5))
                .text_color(rgb(DIM))
        };
        let when = message_time(first.arrival);
        let calls = format!("{count} tool call{}", if count == 1 { "" } else { "s" });
        let mut spoken = if context {
            format!("{title}. {summary}")
        } else {
            format!("{calls}: {title}")
        };
        if failed > 0 {
            spoken.push_str(&format!(", {failed} failed"));
        }
        if unfinished > 0 {
            spoken.push_str(&format!(", {unfinished} without a result"));
        }
        if running {
            spoken.push_str(", running");
        }
        let narrow = compact(window);
        let header = ui::control("fold", Role::Button, spoken)
            .aria_expanded(open)
            .min_w_0()
            .whitespace_nowrap()
            .overflow_hidden()
            .when(cfg!(desktop), |row| {
                row.tooltip(move |w, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(when.clone()).build(w, cx)
                })
            })
            // Room for the focus ring without moving the text.
            .mx(px(-6.))
            .px(px(6.))
            .font_family(MONO)
            .text_size(scaled(12.5))
            .text_color(rgb(if live { TX } else { MUTED }))
            .hover(|s| s.text_color(rgb(TX)))
            .when_else(
                context,
                |row| {
                    row.h(px(if narrow { 44. } else { 26. }))
                        .line_height(scaled(26.))
                        .gap(px(12.))
                        .child(activity_stack(live, self.reduced_motion))
                        .child(
                            preview_slot()
                                .when(latest.category == "thought", |s| {
                                    s.font_family(SANS)
                                        .text_size(scaled(13.5))
                                        .text_color(rgb(MUTED))
                                })
                                .child(title.clone()),
                        )
                },
                |row| {
                    row.h(px(if narrow { 44. } else { 26. }))
                        .gap(px(10.))
                        .child(icon(chevron, 12., DIM))
                        .child(preview_slot().child(title.clone()))
                        // One call is counted by its own name.
                        .when(count > 1, |row| {
                            let label = if narrow {
                                format!("{count} calls")
                            } else {
                                calls
                            };
                            row.child(small().child(label))
                        })
                },
            )
            .when(failed > 0, |s| {
                s.child(
                    small()
                        .text_color(rgb(MUTED))
                        .child(format!("{failed} failed")),
                )
            })
            .when(unfinished > 0, |s| {
                s.child(
                    small()
                        .text_color(rgb(MUTED))
                        .child(format!("{unfinished} no result")),
                )
            })
            .when(running, |s| {
                s.child(small().text_color(rgb(TX)).child("Running"))
            })
            .when(context && !narrow, |s| {
                s.child(
                    small()
                        .flex_shrink(1.)
                        .min_w_0()
                        .max_w(relative(0.4))
                        .truncate()
                        .child(summary),
                )
            })
            .when_some(elapsed.filter(|_| context), |s, label| {
                s.child(small().child(label))
            })
            .when(!context && !open && counts != (0, 0), |s| {
                s.child(stats(counts))
            })
            .when(!open && tools.iter().any(|t| t.approved), |row| {
                row.child(approval_bolt(true))
            })
            .when(context, |row| row.child(icon(chevron, 12., DIM)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(first) = this
                    .turns
                    .get_mut(index)
                    .and_then(|t| t.tools.get_mut(start))
                {
                    if selected {
                        this.selected = None;
                    }
                    if context {
                        first.context_open = Some(!open);
                    } else {
                        first.run_open = !open;
                    }
                    this.resize(index, cx);
                }
            }));
        (header, open)
    }

    fn activity(
        &self,
        index: usize,
        start: usize,
        end: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tools = &self.turns[index].tools;
        let mut group = col()
            .w_full()
            .gap(px(14.))
            .text_size(scaled(12.))
            .line_height(scaled(19.));
        let mut i = start;
        while i < end {
            if tools[i].retry.is_some() {
                let first = i;
                while i + 1 < end && tools[i].continues_retry(&tools[i + 1]) {
                    i += 1;
                }
                // The footer says why the turn failed. Don't repeat it here.
                let last = tools[i].status == "stopped"
                    && i + 1 == tools.len()
                    && index + 1 == self.turns.len()
                    && self.error.is_some()
                    && !self.disconnected;
                let earlier = i - first + usize::from(last);
                if earlier > 0 {
                    let open = tools[first].open;
                    // The provider's own count includes attempts that sent no notice.
                    let reported = tools[i].retry.as_ref().map_or(0, |(_, n)| *n as usize);
                    let label = if last {
                        attempts_label(earlier.max(reported), true)
                    } else {
                        attempts_label(earlier, false)
                    };
                    let mut history = col().id(("retry", first)).child(
                        disclosure("history", label.clone(), open)
                            .child(mono().child(label))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select(index, first, None, cx)
                            })),
                    );
                    if open {
                        for j in first..first + earlier {
                            history = history.child(self.activity_line(index, j, window, cx));
                        }
                    }
                    group = group.child(history);
                }
                if last {
                    i += 1;
                    continue;
                }
            }
            if !tools[i].is_context() {
                group = group.child(self.activity_line(index, i, window, cx));
                i += 1;
                continue;
            }
            let context_end = (i..end).find(|&j| !tools[j].is_context()).unwrap_or(end);
            let mut section = col().id(("context", i)).w_full().gap(px(10.));
            if self.collapse_activity {
                let (header, open) = self.activity_group(index, i, context_end, true, window, cx);
                section = section.child(header);
                if !open {
                    group = group.child(section);
                    i = context_end;
                    continue;
                }
            }
            let mut entries = col().gap(px(12.)).when(self.collapse_activity, |s| {
                s.ml(px(8.))
                    .pl(px(if compact(window) { 12. } else { 20. }))
                    .border_l_1()
                    .border_color(rgb(EDGE))
            });
            while i < context_end {
                if tools[i].category != "tool_call" {
                    entries = entries.child(self.activity_line(index, i, window, cx));
                    i += 1;
                    continue;
                }
                let run_end = (i..context_end)
                    .find(|&j| tools[j].category != "tool_call")
                    .unwrap_or(context_end);
                // A group of one would only be another click before its output.
                if run_end - i == 1 {
                    entries = entries.child(self.activity_line(index, i, window, cx));
                    i = run_end;
                    continue;
                }
                let (header, open) = self.activity_group(index, i, run_end, false, window, cx);
                let mut run = col().id(("run", i)).child(header);
                if open {
                    for j in call_order(&tools[i..run_end])
                        .into_iter()
                        .map(|offset| i + offset)
                    {
                        run = run.child(self.activity_line(index, j, window, cx));
                    }
                }
                entries = entries.child(run);
                i = run_end;
            }
            group = group.child(section.child(entries));
        }
        group
    }

    /// Inactive timelines may be paged out. Never walk their rows or tool JSON
    /// during retention. Count each changed payload while it is still hot.
    pub(super) fn cache_usage(&self) -> (Instant, usize) {
        let index = self.find.as_ref().map_or(0, find::Find::index_bytes);
        (self.last_sync, self.cached_bytes + index)
    }

    /// Keep the list, row revisions, inspector selection and per-tool display
    /// choices intact. The next sync fills the same rows from the transcript,
    /// even when the agent hasn't sent an update in the meantime.
    pub(super) fn release_cache(&mut self, cx: &mut Context<Self>) {
        self.clock = None;
        let recovery = self.recovery.take();
        self.revision = None;
        self.cached_bytes = 0;
        if let Some(find) = &mut self.find {
            find.release_index();
        }
        let mut values = Vec::new();
        for row in &mut self.turns {
            row.cache_bytes = 0;
            row.prompt = SharedString::default();
            row.prompt_media = Vec::new();
            row.replies = Vec::new();
            values.append(&mut row.plans);
            for tool in row.tools.iter_mut().chain(&mut row.terminals) {
                tool.body = SharedString::default();
                tool.diff = SharedString::default();
                tool.stats = (0, 0);
                tool.raw_json = false;
                tool.pretty = None;
                tool.raw = SharedString::default();
                tool.media = Vec::new();
                tool.excerpt.take();
                tool.input_bytes = 0;
                tool.output_bytes = 0;
                values.push(tool.raw_input.take());
                values.push(tool.raw_output.take());
            }
        }
        // Large structured tool results can contain many thousands of nodes.
        cx.background_spawn(async move { drop((values, recovery)) })
            .detach();
    }

    pub(super) fn sync(&mut self, transcript: &Transcript, cx: &mut Context<Self>) {
        self.last_sync = Instant::now();
        let inspecting = self.inspecting();
        if self.reconcile(transcript) {
            if self.inspecting() != inspecting {
                cx.emit(TimelineEvent::Inspect(false));
            }
            self.refind(cx);
            if !self.running {
                self.clock = None;
            } else if self.clock.is_none() {
                self.clock = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                }));
            }
            cx.notify();
        }
    }

    fn reconcile(&mut self, transcript: &Transcript) -> bool {
        let awaiting = self.held || !transcript.pending.is_empty();
        if self.truncated == transcript.truncated
            && self.awaiting == awaiting
            && self.revision == Some(transcript.revision)
            && self.turns.len() == transcript.turns.len()
            && self.running == transcript.running
            && self.error == transcript.error
        {
            return false;
        }
        let restoring = self.revision.is_none();
        let len = transcript.turns.len();
        let old = self.turns.len();
        if self.list.is_following_tail() || len < old {
            self.unread = false;
        } else if len > old
            || self
                .turns
                .last()
                .zip(transcript.turns.last())
                .is_some_and(|(row, turn)| row.revision != turn.revision)
        {
            self.unread = true;
        }
        let footer_changed = self.awaiting != awaiting
            || self.running != transcript.running
            || self.compacting != transcript.compacting
            || self.error != transcript.error
            || self.agents != transcript.agents;
        self.awaiting = awaiting;
        self.running = transcript.running;
        self.compacting = transcript.compacting;
        self.error.clone_from(&transcript.error);
        self.recovery = Recovery::new(transcript);
        self.cached_bytes = self
            .recovery
            .as_ref()
            .and_then(|r| r.resend.as_ref())
            .map_or(0, |resend| {
                resend.text.capacity() + json_bytes(&resend.blocks)
            });
        if self.agents != transcript.agents {
            self.agents.clone_from(&transcript.agents);
        }
        // A harness may name an empty session before the first prompt. Only
        // an explicit replay gap means earlier messages are missing.
        let header_changed = self.truncated != transcript.truncated;
        // A bounded keeper replay is the tail of an existing thread. Anchor
        // it above the composer even when the retained rows fit in one page.
        if header_changed && (old == 0 || self.list.is_following_tail()) {
            let alignment = if transcript.truncated {
                ListAlignment::Bottom
            } else {
                ListAlignment::Top
            };
            self.list = ListState::new(old, alignment, px(400.));
            self.list.set_follow_mode(FollowMode::Tail);
            self.watched = false;
        }
        self.truncated = transcript.truncated;
        let animate = self.revision.is_some() && len == old + 1;
        self.revision = Some(transcript.revision);
        // Tail splices preserve the logical offset of an earlier reading position.
        if old != len {
            let keep = old.min(len);
            self.list.splice(keep..old, len - keep);
            self.turns.resize_with(len, Message::default);
        }
        for (index, (row, turn)) in self.turns.iter_mut().zip(&transcript.turns).enumerate() {
            let appended = index >= old;
            let changed = row.revision != turn.revision;
            if restoring || appended || changed {
                let existing = row.tools.len();
                row.sync(turn, transcript.root.as_deref());
                if self.expand_thoughts {
                    for tool in row.tools.iter_mut().skip(existing) {
                        if tool.category == "thought" {
                            tool.open = true;
                        }
                    }
                }
            }
            self.cached_bytes += row.cache_bytes;
            if appended && animate {
                row.arrival = Some(Instant::now());
            }
            let footer = index + 1 == old || index + 1 == len;
            if !appended
                && (changed
                    || (index == 0 && header_changed)
                    || (footer && (old != len || footer_changed)))
            {
                self.list.remeasure_items(index..index + 1);
            }
        }
        self.selected = self
            .selected
            .filter(|&(t, i)| self.turns.get(t).and_then(|row| row.tools.get(i)).is_some());
        true
    }

    fn resize(&self, index: usize, cx: &mut Context<Self>) {
        self.list.pause_following_tail();
        self.list.remeasure_items(index..index + 1);
        cx.notify();
    }

    pub(super) fn top(&self, cx: &mut Context<Self>) {
        self.list.scroll_to(ListOffset::default());
        cx.notify();
    }

    // The row reports itself during layout, so scrolling waits for the frame.
    fn settle_row(this: &WeakEntity<Self>, line: Bounds<Pixels>, window: &mut Window) {
        let this = this.clone();
        window.on_next_frame(move |_, cx| {
            let _ = this.update(cx, |this, cx| {
                if let Some((_, _, y)) = this.hold.take()
                    && !(line.top()..=line.bottom()).contains(&y)
                {
                    this.list.scroll_by(line.center().y - y);
                    cx.notify();
                }
            });
        });
    }

    // Reading the offset while rendering would redraw every row on each
    // scrolled frame, so follow it from the outside.
    fn watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        fn check(this: &WeakEntity<Timeline>, cx: &mut App) {
            let _ = this.update(cx, |this, cx| {
                let following = this.list.is_following_tail();
                let below = this.list.max_offset_for_scrollbar().y
                    + this.list.scroll_px_offset_for_scrollbar().y;
                let state = (
                    !following && below > px(48.),
                    this.unread && !following && below > px(1.),
                );
                if (this.away, this.unread) != state {
                    (this.away, this.unread) = state;
                    cx.notify();
                }
            });
        }
        let this = cx.weak_entity();
        // GPUI resumes tail following during layout, after the scroll event.
        window.on_next_frame({
            let this = this.clone();
            move |_, cx| check(&this, cx)
        });
        if !std::mem::replace(&mut self.watched, true) {
            self.list.set_scroll_handler(move |_, window, _| {
                let this = this.clone();
                window.on_next_frame(move |_, cx| check(&this, cx));
            });
        }
    }

    pub(super) fn bottom(&mut self, cx: &mut Context<Self>) {
        self.unread = false;
        self.away = false;
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    /// The plans of a turn. In an earlier one they stay as the turn left them.
    fn plans(&self, turn: usize, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut footer = col().gap(px(8.)).w_full();
        let last = turn + 1 == self.turns.len();
        let live = last && self.running;
        for (i, plan) in self.turns[turn].plans.iter().enumerate() {
            let mut panel = col()
                .id(("plan", i))
                .gap(px(6.))
                .border_l_1()
                .border_color(rgb(EDGE))
                .pl(px(12.));
            if let Some(entries) = plan["entries"].as_array() {
                let done = entries
                    .iter()
                    .filter(|e| e["status"] == "completed")
                    .count();
                let label = if last || done == entries.len() {
                    "Plan"
                } else {
                    "Plan when this turn ended"
                };
                panel = panel.child(
                    mono()
                        .text_color(rgb(MUTED))
                        .child(format!("{label}   {done} / {}", entries.len())),
                );
                for (j, entry) in entries.iter().enumerate() {
                    let (marker, color) = match entry["status"].as_str() {
                        Some("completed") => ("✓".to_owned(), GREEN),
                        Some("in_progress") => ("●".to_owned(), if live { TX } else { MUTED }),
                        _ => (format!("{:02}", j + 1), MUTED),
                    };
                    panel = panel.child(
                        row()
                            .id(("entry", j))
                            .items_start()
                            .gap(px(10.))
                            .child(
                                mono()
                                    .min_w(scaled(22.))
                                    .flex_none()
                                    .text_color(rgb(color))
                                    .child(marker),
                            )
                            .child(
                                // Without a bounded width the step stays on one line.
                                div().flex_1().min_w_0().child(
                                    SelectableText::new(
                                        "task",
                                        entry["content"].as_str().unwrap_or_default().to_owned(),
                                    )
                                    .in_paint_order(),
                                ),
                            ),
                    );
                }
            } else if let Some(text) = plan["content"].as_str() {
                panel = panel.child(content::render(
                    SharedString::from(format!("plan-{turn}-{i}")),
                    text,
                    window,
                    cx,
                ));
            } else if let Some(uri) = plan["uri"].as_str() {
                panel = panel.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .child(SelectableText::new("uri", uri.to_owned()).in_paint_order()),
                );
            }
            footer = footer.child(panel);
        }
        footer
    }

    fn roster(&self, cx: &mut Context<Self>) -> Div {
        let mut footer = col().gap(px(8.)).w_full();
        let mut agents: Vec<_> = self.agents.iter().collect();
        agents.sort_by_key(|(id, _)| *id);
        for (i, (id, agent)) in agents.into_iter().enumerate() {
            let state = agent["state"]
                .as_str()
                .or_else(|| agent["status"].as_str())
                .unwrap_or_default();
            let name = agent["name"]
                .as_str()
                .or_else(|| agent["title"].as_str())
                .unwrap_or(id);
            let target = id.clone();
            let expanded = self.selected_agent.as_ref() == Some(id);
            let mut panel = col().id(("agent", i)).gap(px(6.)).child(
                disclosure("agent-details", format!("{name}, {state}"), expanded)
                    .child(div().flex_1().truncate().child(name.to_owned()))
                    .child(mono().text_color(rgb(MUTED)).child(state.to_owned()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_agent = (!expanded).then(|| target.clone());
                        if let Some(last) = this.turns.len().checked_sub(1) {
                            this.resize(last, cx);
                        } else {
                            cx.notify();
                        }
                    })),
            );
            if expanded {
                let description = agent["task"]
                    .as_str()
                    .or_else(|| agent["description"].as_str())
                    .unwrap_or(id);
                panel = panel.child(
                    SelectableText::new("agent-task", description.to_owned()).in_paint_order(),
                );
                if let Some((index, tool)) =
                    self.turns
                        .iter()
                        .enumerate()
                        .rev()
                        .find_map(|(index, row)| {
                            row.tools
                                .iter()
                                .rposition(|t| &t.session_id == id)
                                .map(|tool| (index, tool))
                        })
                {
                    panel = panel.child(action("Show activity").on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(turn) = this.turns.get_mut(index)
                                && let Some(activity) = turn.tools.get_mut(tool)
                            {
                                if activity.category == "tool_call" {
                                    this.selected = Some((index, tool));
                                    this.agents_tab = false;
                                    cx.emit(TimelineEvent::Inspect(false));
                                }
                                activity.open = true;
                                this.resize(index, cx);
                                this.list.scroll_to(ListOffset {
                                    item_ix: index,
                                    offset_in_item: px(0.),
                                });
                            }
                        },
                    )));
                }
            }
            footer = footer.child(panel);
        }
        footer
    }

    fn inspector(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let agents = self.agents_tab && !self.agents.is_empty();
        let mut tabs = row()
            .flex_none()
            .h(px(52.))
            .items_end()
            .gap(px(26.))
            .px(px(28.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                inspector_tab("Tool", !agents).on_click(cx.listener(|this, _, _, cx| {
                    this.agents_tab = false;
                    cx.notify();
                })),
            );
        if !self.agents.is_empty() {
            tabs = tabs.child(
                inspector_tab("Agents", agents)
                    .child(format!(" {}", self.agents.len()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.agents_tab = true;
                        cx.notify();
                    })),
            );
        }
        tabs = tabs.child(div().flex_1()).child(
            row().h_full().mr(px(-14.)).child(
                ui::icon_button("close-inspector", "x", "Close inspector")
                    .on_click(cx.listener(|this, _, _, cx| this.close_inspector(true, cx))),
            ),
        );
        let frame = col()
            .id("inspector")
            .role(Role::Complementary)
            .aria_label("Inspector")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.close_inspector(true, cx);
                    cx.stop_propagation();
                }
            }))
            .bg(rgb(PANEL))
            .border_color(rgb(LINE))
            .min_h_0()
            .min_w_0()
            .child(tabs);
        let mut panel = col()
            .id("inspector-scroll")
            .min_h_0()
            .min_w_0()
            .flex_1()
            .overflow_y_scroll()
            .gap(px(8.))
            .py(px(20.))
            .px(px(28.));
        if agents {
            return frame.child(panel.child(self.roster(cx)));
        }
        if let Some((index, i)) = self.selected
            && let Some(tool) = self.turns.get(index).and_then(|t| t.tools.get(i))
        {
            panel = panel
                .child(
                    row()
                        .child(preview_slot().child(tool.preview_title()))
                        .when(tool.stats != (0, 0), |s| s.child(stats(tool.stats))),
                )
                .child(
                    col()
                        .id(format!("inspected-{index}-{i}"))
                        .child(tool.detail(index, i, self, window, cx)),
                );
        }
        frame.child(panel)
    }

    // Agent status already lives in the dock above the composer.
    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let mut footer = col().w_full().gap(px(8.));
        if let Some(error) = self.error.as_ref().filter(|_| !self.disconnected) {
            footer = footer.child(notices::Problem::new("turn-error", error));
        }
        if self.busy() {
            let doing = if self.stopping {
                "Stopping"
            } else if self.compacting {
                "Compacting context"
            } else {
                "Working"
            };
            footer = footer.child(
                row()
                    .id("working")
                    .role(Role::Status)
                    .aria_label(doing)
                    .mt(px(4.))
                    .gap(px(10.))
                    .text_color(rgb(MUTED))
                    .text_size(scaled(13.))
                    .child(spinner())
                    .child(doing),
            );
        } else if let Some(recovery) = self.recoverable() {
            let says = recovery.says();
            let resend = recovery.sends();
            footer = footer
                .when(!says.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(scaled(13.))
                            .line_height(scaled(20.))
                            .text_color(rgb(MUTED))
                            .child(says),
                    )
                })
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(8.))
                        .when(recovery.progressed, |el| {
                            el.child(
                                ui::button("continue", "Continue", ui::Kind::Primary).on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(TimelineEvent::Continue)),
                                ),
                            )
                        })
                        .when(resend, |el| {
                            let kind = if recovery.progressed {
                                ui::Kind::Secondary
                            } else {
                                ui::Kind::Primary
                            };
                            el.child(ui::button("resend", "Send again", kind).on_click(
                                cx.listener(|_, _, _, cx| cx.emit(TimelineEvent::Resend)),
                            ))
                        }),
                );
        }
        footer
    }

    fn busy(&self) -> bool {
        (self.running || self.compacting)
            && !self.disconnected
            && !self.awaiting
            && !self.live_context()
    }

    // While disconnected the only next step is to reconnect. A subagent's
    // conversation continues through its parent.
    fn recoverable(&self) -> Option<&Recovery> {
        self.recovery
            .as_ref()
            .filter(|_| !self.disconnected && !self.agent.is_empty())
    }

    fn turn(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let message = &self.turns[index];
        let last = index + 1 == self.turns.len();
        let narrow = compact(window);
        let progress = message
            .arrival
            .map_or(1., |start| (start.elapsed().as_secs_f32() / 0.16).min(1.));
        if progress < 1. {
            window.request_animation_frame();
        }
        let mut body = col()
            .w_full()
            .max_w(px(COLUMN))
            .gap(px(16.))
            .relative()
            .top(px(3. * (1. - progress)))
            .opacity(progress);
        if self.truncated && index == 0 {
            body = body.child(
                mono()
                    .text_color(rgb(MUTED))
                    .child("Earlier messages aren’t available in this live view."),
            );
        }
        if let Some((sender, text)) = message.delivery() {
            body = body
                .child(
                    mono()
                        .text_color(rgb(MUTED))
                        .child(format!("Message from agent {sender}")),
                )
                .child(content::render_acp(
                    format!("agent-notice-{index}"),
                    text,
                    &[],
                    |_| None,
                    self.marks(index, Place::Prompt, cx).as_ref(),
                    window,
                    cx,
                ));
        } else if !message.prompt.is_empty() {
            let mut actions = row()
                .children(message.sender.clone().map(|name| {
                    let label = div().min_w_0().truncate().mr(px(8.));
                    label.text_color(rgb(TX)).child(name)
                }))
                .child(message.prompt_time.clone());
            if !self.running
                && !self.foreign
                && let Some(id) = message.rewind_id()
            {
                let id = id.clone();
                let branch = ui::icon_button(
                    "edit-from-here",
                    "fork",
                    "Edit from here. Sending starts a fork. Files stay unchanged.",
                )
                .w(px(if narrow { 44. } else { 26. }))
                .h_full()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.turns.get(index).and_then(Message::rewind_id) == Some(&id) {
                        cx.emit(TimelineEvent::Rewind(id.clone()));
                    } else {
                        cx.emit(TimelineEvent::Error(
                            "This message is no longer available.".into(),
                        ));
                    }
                }));
                actions = actions.child(branch);
            }
            let mut prompt = col()
                .min_w_0()
                .max_w(relative(if narrow { 0.95 } else { 0.86 }))
                .border_1()
                .border_color(rgb(EDGE))
                .bg(rgb(PANEL))
                .line_height(scaled(if narrow { 24. } else { 23.2 }))
                .px(px(14.))
                .py(px(9.));
            if !message.prompt_media.is_empty() || message.prompt.contains("data:image/") {
                prompt = prompt.w_full();
            }
            prompt = prompt.child(content::render_acp(
                format!("prompt-{index}"),
                &message.prompt,
                &message.prompt_media,
                |id| self.console("", id),
                self.marks(index, Place::Prompt, cx).as_ref(),
                window,
                cx,
            ));
            body = body.child(
                col()
                    .id("user")
                    .group("message")
                    .w_full()
                    .items_end()
                    .child(prompt)
                    .child(message_actions(
                        ("prompt-actions", index),
                        actions.child(message_copy("Copy message", &message.prompt)),
                        narrow,
                        false,
                        window,
                        cx,
                    )),
            );
        }
        let mut next = 0;
        let answer = message.answer();
        // Once the turn is over, the answer ends the conversation and the plan
        // belongs to the work before it.
        let result = answer.filter(|_| !(last && self.running));
        let planned = !message.plans.is_empty();
        let plan_above = planned && result.is_some();
        for (i, (position, reply, media)) in message.replies.iter().enumerate() {
            let after_activity = *position > next;
            if *position > next {
                body = body.child(self.activity(index, next, *position, window, cx));
                next = *position;
            }
            let concludes = result == Some(i) && (next > 0 || plan_above || i > 0);
            if plan_above && result == Some(i) {
                body = body.child(self.plans(index, window, cx));
            }
            if !reply.is_empty() {
                body = body.child(
                    col()
                        .id(("assistant", i))
                        .text_color(rgb(if answer == Some(i) { TX } else { MUTED }))
                        .group("message")
                        .w_full()
                        .when(after_activity && answer == Some(i), |s| s.mt(px(8.)))
                        // A rule sets the result apart from the work and its notes.
                        .when(concludes, |s| {
                            s.pt(px(18.)).border_t_1().border_color(rgb(EDGE))
                        })
                        .child(content::render_acp(
                            format!("reply-{index}-{i}"),
                            reply,
                            media,
                            |id| self.console("", id),
                            self.marks(index, Place::Reply(i), cx).as_ref(),
                            window,
                            cx,
                        ))
                        .child(
                            message_actions(
                                SharedString::from(format!("reply-actions-{index}-{i}")),
                                row()
                                    .child(message.reply_times[i].clone())
                                    .child(message_copy("Copy reply", reply)),
                                narrow,
                                last && answer == Some(i) && !self.running,
                                window,
                                cx,
                            )
                            .mb(px(-8.)),
                        ),
                );
            }
        }
        if next < message.tools.len() {
            body = body.child(self.activity(index, next, message.tools.len(), window, cx));
        }
        if planned && !plan_above {
            body = body.child(self.plans(index, window, cx));
        }
        if let Some(marker) = &message.marker {
            body = body.child(turn_marker(marker.clone(), message.status == "Failed").mt(px(4.)));
        }
        if last && ((self.error.is_some() && !self.disconnected) || self.busy()) {
            body = body.child(self.footer(cx));
        }
        col()
            .id(("turn", index))
            .w_full()
            .items_center()
            .px(edge(window))
            .pt(px(if index == 0 {
                if narrow { 16. } else { 24. }
            } else if message.prompt.is_empty() {
                16.
            } else if narrow {
                32.
            } else {
                40.
            }))
            .when(last, |s| s.pb(px(if narrow { 16. } else { 28. })))
            .child(body)
            .into_any_element()
    }
}

// Nested calls can arrive after other top-level calls. Preserve their
// stable indices while placing each lane immediately below its parent.
fn call_order(tools: &[Activity]) -> Vec<usize> {
    let mut children: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for (i, tool) in tools.iter().enumerate() {
        if let Some(parent) = &tool.parent {
            children
                .entry((&tool.session_id, parent))
                .or_default()
                .push(i);
        }
    }
    let mut order = vec![];
    let mut seen = vec![false; tools.len()];
    let mut stack = vec![];
    // Second pass keeps orphans and malformed cycles accessible, exactly once.
    for root in (0..tools.len())
        .filter(|&i| tools[i].parent.is_none())
        .chain(0..tools.len())
    {
        stack.push(root);
        while let Some(i) = stack.pop() {
            if seen[i] {
                continue;
            }
            seen[i] = true;
            order.push(i);
            let tool = &tools[i];
            if let Some(lane) = children.get(&(tool.session_id.as_str(), tool.id.as_str())) {
                stack.extend(lane.iter().rev().copied());
            }
        }
    }
    order
}

fn attempts_label(n: usize, all: bool) -> String {
    let kind = if all { "failed" } else { "earlier" };
    format!("{n} {kind} attempt{}", if n == 1 { "" } else { "s" })
}

pub(super) fn stats((added, removed): (usize, usize)) -> Div {
    row()
        .gap(px(4.))
        .child(mono().text_color(rgb(GREEN)).child(format!("+{added}")))
        .child(mono().text_color(rgb(RED)).child(format!("−{removed}")))
}

fn edge(window: &Window) -> Pixels {
    if compact(window) {
        px(16.)
    } else if window.viewport_size().width < px(1024.) {
        px(20.)
    } else {
        px(32.)
    }
}

fn compact(window: &Window) -> bool {
    window.viewport_size().width <= px(760.)
}

fn message_time(at: Option<Instant>) -> SharedString {
    let age = at.map(|at| at.elapsed()).unwrap_or_default();
    let time = std::time::SystemTime::now()
        .checked_sub(age)
        .unwrap_or_else(std::time::SystemTime::now);
    chrono::DateTime::<chrono::Local>::from(time)
        .format("%H:%M")
        .to_string()
        .into()
}

fn message_copy(label: &'static str, text: &SharedString) -> CopyButton {
    CopyButton::icon("copy-message", label, text.clone()).words("Copy")
}

/// Shown under the pointer, while a button inside has focus, and always on
/// touch screens and below the latest answer.
fn message_actions(
    id: impl Into<ElementId>,
    actions: Div,
    narrow: bool,
    shown: bool,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    // Tells whether focus is on an action inside. It is not a tab stop itself.
    let within = window
        .use_keyed_state(id, cx, |_, cx| cx.focus_handle().tab_stop(false))
        .read(cx)
        .clone();
    let focused = within.contains_focused(window, cx);
    actions
        .track_focus(&within)
        .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
        .font_family(MONO)
        .text_size(scaled(10.5))
        .text_color(rgb(DIM))
        .gap(px(6.))
        .h(px(if narrow { 44. } else { 24. }))
        .when(!narrow && !shown && !focused, |row| {
            row.opacity(0.).group_hover("message", |s| s.opacity(1.))
        })
}

fn turn_marker(text: String, failed: bool) -> Div {
    row()
        .line_height(scaled(14.))
        .gap(px(12.))
        .child(
            mono()
                .text_color(rgb(if failed { RED } else { DIM }))
                .child(text),
        )
        .child(div().flex_1().h(px(1.)).bg(rgb(LINE)))
}

fn inspector_tab(label: &'static str, active: bool) -> ui::Control {
    ui::control(label, Role::Tab, label)
        .aria_selected(active)
        .text_size(scaled(13.))
        .pb(px(14.))
        .text_color(rgb(DIM))
        .when(active, |tab| {
            tab.text_color(rgb(TX)).border_b_1().border_color(rgb(TX))
        })
        .child(label)
}

// ActivityGroup.css: animate each stroke independently, bottom to top.
fn simmer(phase: f32, layer: usize) -> f32 {
    let t = (phase - layer as f32 * 160. / 1850.).rem_euclid(1.);
    let x = if t <= 0.25 {
        t / 0.25
    } else if t < 0.52 {
        (0.52 - t) / 0.27
    } else {
        return 0.;
    };
    // CSS ease-in-out: solve the horizontal component of cubic-bezier(.42,0,.58,1).
    let (mut low, mut high) = (0., 1.);
    for _ in 0..10 {
        let u = (low + high) * 0.5;
        let at = u * (1.26 + u * (-0.78 + 0.52 * u));
        if at < x {
            low = u;
        } else {
            high = u;
        }
    }
    let u = (low + high) * 0.5;
    u * u * (3. - 2. * u)
}

fn activity_stack(live: bool, reduced_motion: bool) -> impl IntoElement {
    macro_rules! stroke {
        ($path:literal) => { concat!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"><path d=""#, $path, r#""/></svg>"#).as_bytes() };
    }
    let paths = [
        stroke!("M1 14L10 18L19 14"),
        stroke!("M1 10L10 14L19 10"),
        stroke!("M1 6L10 2L19 6L10 10Z"),
    ];
    let stack = div().relative().size(px(17.)).flex_none();
    let paint = move |stack: Div, phase: f32| {
        stack.children(paths.into_iter().enumerate().map(|(layer, path)| {
            let mut color = rgb(if live && reduced_motion { MUTED } else { DIM });
            if live && !reduced_motion {
                let mut bright = rgb(TX);
                bright.a = simmer(phase, layer);
                color = color.blend(bright);
            }
            svg()
                .absolute()
                .inset_0()
                .size_full()
                .data(path)
                .text_color(color)
        }))
    };
    if live && !reduced_motion {
        stack
            .with_animation(
                "activity-simmer",
                Animation::new(Duration::from_millis(1850))
                    .repeat()
                    .with_max_fps(30.),
                paint,
            )
            .into_any_element()
    } else {
        paint(stack, 0.).into_any_element()
    }
}

fn spinner() -> impl IntoElement {
    svg().size(px(10.)).flex_none().text_color(rgb(TX))
        .data(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.5"><circle cx="5" cy="5" r="4" opacity="0.2"/><path d="M2.17 2.17 A4 4 0 0 1 7.83 2.17"/></svg>"#)
        .with_timed_transformation(TimedTransformation::rotation(Duration::from_millis(700), Transformation::default()).with_max_fps(30.))
}

fn action(label: &'static str) -> ui::Control {
    ui::control(label, Role::Button, label)
        .when(cfg!(mobile), |s| s.min_h(px(ui::TOUCH)))
        .font_family(MONO)
        .text_size(scaled(11.))
        .px(px(6.))
        .py(px(4.))
        .text_color(rgb(MUTED))
        .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(TX)))
        .child(label)
}

fn disclosure(id: &'static str, label: impl Into<SharedString>, open: bool) -> ui::Control {
    ui::control(id, Role::Button, label)
        .aria_expanded(open)
        .w_full()
        .gap(px(8.))
        .min_h(px(if cfg!(any(target_os = "ios", target_os = "android")) {
            44.
        } else {
            30.
        }))
        .text_color(rgb(MUTED))
        .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(TX)))
        .child(icon(
            if open {
                "chevron-down"
            } else {
                "chevron-right"
            },
            13.,
            MUTED,
        ))
}

fn fold_mark(open: bool) -> Svg {
    let name = if open {
        "chevron-down"
    } else {
        "chevron-right"
    };
    icon(name, 12., DIM)
}

/// The inspector shares selection and content with the transcript but owns
/// its own column, including the area alongside the header and composer.
pub(super) struct Inspector(Entity<Timeline>);
impl Inspector {
    pub(super) fn new(timeline: Entity<Timeline>, cx: &mut Context<Self>) -> Self {
        cx.observe(&timeline, |_, _, cx| cx.notify()).detach();
        Self(timeline)
    }
}
impl Render for Inspector {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0
            .update(cx, |timeline, cx| timeline.inspector(w, cx))
            .size_full()
            .border_l_1()
            .text_size(scaled(14.))
            .line_height(scaled(22.5))
    }
}
impl Render for Timeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Heights measured at the previous text size are stale.
        if std::mem::replace(&mut self.rem_size, window.rem_size()) != window.rem_size() {
            self.list.remeasure_items(0..self.turns.len());
        }
        self.watch(window, cx);
        col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .text_color(rgb(TX))
            .font_family(SANS)
            .text_size(scaled(14.))
            .line_height(scaled(22.5))
            .children(self.find_bar(window, cx))
            .child(self.thread(window, cx))
    }
}

impl Timeline {
    fn thread(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let narrow = compact(window);
        let frame = col()
            .id("timeline")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.inspecting() {
                    this.close_inspector(false, cx);
                    cx.stop_propagation();
                }
            }))
            .min_w_0()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .font_family(SANS)
            .text_color(rgb(TX))
            .text_size(scaled(if narrow { 15. } else { 14.5 }))
            .line_height(scaled(if narrow { 25.5 } else { 24.65 }));
        if self.turns.is_empty() {
            let frame = frame.px(edge(window)).items_center();
            let content = col().w_full().max_w(px(COLUMN));
            if let Some(missing) = self.missing.as_ref().filter(|_| !self.busy()) {
                return frame.overflow_y_scroll().child(
                    content
                        .pt(px(if narrow { 24. } else { 64. }))
                        .gap(px(6.))
                        .id("missing-history")
                        .role(Role::Status)
                        .aria_label(format!("{}. {}", missing.heading, missing.reason))
                        .child(
                            div()
                                .text_size(scaled(22.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(missing.heading),
                        )
                        .child(
                            div()
                                .text_color(rgb(MUTED))
                                .text_size(scaled(13.))
                                .child(missing.reason.clone()),
                        )
                        .child(self.footer(cx).mt(px(16.))),
                );
            }
            if self.busy() || (self.error.is_some() && !self.disconnected) {
                return frame
                    .overflow_y_scroll()
                    .pt(px(24.))
                    .child(content.child(self.footer(cx)));
            }
            let content = content
                .pt(window.viewport_size().height * if narrow { 0.08 } else { 0.16 })
                .gap(px(6.));
            let child = self.agent.is_empty();
            let mut tips = vec!["/  commands".to_owned()];
            if self.file_search {
                tips.push("@  files".into());
            }
            if !narrow {
                tips.push(format!("{}  new line", shortcuts::format("shift-enter")));
                tips.push(format!(
                    "{}  search",
                    shortcuts::keys(&palette::Command::Panel(Panel::Search))
                ));
            }
            return frame.child(content
                .child(div().text_size(scaled(22.)).font_weight(FontWeight::MEDIUM)
                    .child(if child { "No activity yet" } else { "What are we working on?" }))
                .child(div().text_size(scaled(12.5)).text_color(rgb(MUTED)).child(if child {
                    "This agent's history appears here as it runs.".to_owned()
                } else {
                    format!("Tool calls, diffs, and permission requests show up here as {} works.", self.agent)
                }))
                .when(!child, |frame| frame.child(row().mt(px(16.)).gap(px(20.)).flex_wrap()
                    .children(tips.into_iter().map(|tip| mono().text_size(scaled(11.5)).text_color(rgb(DIM)).child(tip))))));
        }
        frame
            .child(
                view::virtual_list(
                    &self.list,
                    px(160.),
                    list(
                        self.list.clone(),
                        cx.processor(|this, index, window, cx| this.turn(index, window, cx)),
                    )
                    .size_full(),
                )
                .flex_1()
                .min_h_0()
                .w_full(),
            )
            // Below the text instead of over it.
            .when(self.away || self.unread, |frame| {
                let latest = if self.unread {
                    "New activity"
                } else {
                    "Latest"
                };
                frame.child(
                    col().flex_none().w_full().items_center().py(px(6.)).child(
                        ui::control("latest", Role::Button, "Jump to latest")
                            .aria_description(latest)
                            .h(px(if narrow { ui::TOUCH } else { 32. }))
                            .px(px(12.))
                            .gap(px(6.))
                            .bg(rgb(PANEL))
                            .border_1()
                            .border_color(rgb(if self.unread { MUTED } else { EDGE }))
                            .text_size(scaled(12.5))
                            .text_color(rgb(if self.unread { TX } else { MUTED }))
                            .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(TX)))
                            .child(latest)
                            .child(icon("arrow-down", 13., MUTED))
                            .on_click(cx.listener(|this, _, _, cx| this.bottom(cx))),
                    ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[::core::prelude::v1::test]
    fn working_stack_staggers_each_stroke_and_repeats() {
        for layer in 0..3 {
            let delay = layer as f32 * 160. / 1850.;
            assert!(simmer(delay, layer) < 0.001);
            assert!(simmer(delay + 0.25, layer) > 0.999);
            assert!(simmer(delay + 1.25, layer) > 0.999);
            assert_eq!(simmer(delay + 0.6, layer), 0.);
        }
    }

    #[::core::prelude::v1::test]
    fn a_folded_run_names_its_files_and_commands_once_each() {
        let call = |title: &str| Activity {
            title: title.into(),
            kind: "read".into(),
            ..Default::default()
        };
        let calls = [call("cargo test"), call("cargo test"), call("cargo fmt")];
        let calls: Vec<_> = calls.iter().collect();
        assert_eq!(run_title(&calls), "cargo test · cargo fmt");
        assert_eq!(run_title(&[&call(" ")]), "read", "never blank");
    }

    fn message(updates: impl IntoIterator<Item = Value>) -> Message {
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        for update in updates {
            transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":update}}));
        }
        let mut message = Message::default();
        message.sync(&transcript.turns[0], Some("root"));
        message
    }

    fn call(id: &str, kind: &str, status: &str, text: &str, raw: Value) -> Value {
        json!({"sessionUpdate":"tool_call", "toolCallId":id, "title":id, "kind":kind,
            "status":status, "rawOutput":raw,
            "content":[{"type":"content", "content":{"type":"text", "text":text}}]})
    }

    #[::core::prelude::v1::test]
    fn oversized_json_stops_at_the_node_or_depth_limit() {
        let wide = Value::Array(vec![Value::Null; JSON_VISITS]);
        assert_eq!(json_bytes(&[wide]), OVERSIZED);
        let deep = (0..128).fold(Value::Null, |child, _| Value::Array(vec![child]));
        assert_eq!(json_bytes(&[deep]), OVERSIZED);
        assert_eq!(json_bytes(&[json!("small")]), 5);
    }

    #[::core::prelude::v1::test]
    fn cache_estimate_tracks_tool_replacement_and_tail_truncation() {
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        transcript.submit("question".into(), false);
        let update = call("search", "search", "completed", "found", json!("raw"));
        transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":update}}));
        let mut view = Timeline::new();
        view.reconcile(&transcript);
        let original = view.cache_usage().1;
        assert!(original > "question".len());

        transcript.turns[0].tools[0].metadata["rawInput"] =
            Value::Array(vec![Value::Null; JSON_VISITS]);
        transcript.turns[0].revision += 1;
        transcript.revision += 1;
        view.reconcile(&transcript);
        assert_eq!(view.cache_usage().1, original + OVERSIZED);
        transcript.submit("next".into(), false);
        view.reconcile(&transcript);
        assert_eq!(view.cache_usage().1, original + OVERSIZED + 4);

        transcript.turns.truncate(1);
        transcript.turns[0].tools[0].metadata["rawInput"] = Value::Null;
        transcript.turns[0].revision += 1;
        transcript.revision += 1;
        view.reconcile(&transcript);
        assert_eq!(view.cache_usage().1, original);
    }

    #[gpui_kit::test]
    fn released_rows_rebuild_without_an_agent_update(cx: &mut gpui_kit::TestAppContext) {
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        transcript.submit("question".into(), false);
        let update = call(
            "search",
            "search",
            "completed",
            "found",
            json!({"text":"raw result"}),
        );
        transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":update}}));
        transcript.finish(Ok("done".into()));
        cx.update(|cx| {
            let timeline = cx.new(|_| Timeline::new());
            timeline.update(cx, |view, cx| {
                view.sync(&transcript, cx);
                view.selected = Some((0, 0));
                view.turns[0].tools[0].open = true;
                let bytes = view.cache_usage().1;
                assert!(bytes > 0);
                view.release_cache(cx);
                assert_eq!(view.cache_usage().1, 0);
                assert!(view.turns[0].tools[0].body.is_empty());
                view.sync(&transcript, cx);
                assert_eq!(view.cache_usage().1, bytes);
                assert_eq!(view.selected, Some((0, 0)));
                let tool = &view.turns[0].tools[0];
                assert!(tool.open);
                assert_eq!(tool.body.as_ref(), "found");
                assert_eq!(tool.raw_output["text"], "raw result");
            });
        });
    }

    #[::core::prelude::v1::test]
    fn output_is_exact_and_is_not_repeated() {
        let grep = "src/a.rs:4:  fn a()\nsrc/b.rs:9:\tfn b()";
        let show = |text: &str, raw: Value| {
            let message = message([call("grep", "search", "completed", text, raw)]);
            let tool = message.tools.into_iter().next().unwrap();
            assert!(tool.exact);
            (
                tool.body.to_string(),
                tool.raw.to_string(),
                tool.pretty.is_some(),
            )
        };
        let once = (grep.to_owned(), String::new(), false);
        assert_eq!(show(grep, json!(null)), once);
        assert_eq!(show(grep, json!(grep)), once);
        assert_eq!(show(grep, json!({"text":grep})), once);
        assert_eq!(show(grep, json!([{"type":"text", "text":grep}])), once);
        assert_eq!(show(grep, json!({"exit_code":0})), once);
        assert_eq!(show(&format!("```\n{grep}\n```"), json!(grep)), once);
        assert_eq!(show(grep, json!("other")).1, "other");
        assert!(show(grep, json!({"count":2})).1.contains("\"count\": 2"));
        // The harness wrote a value as text, so its layout means nothing.
        let value = r#"{"b":1,"a":["x"]}"#;
        let parsed = serde_json::from_str(value).unwrap();
        assert_eq!(show(value, parsed), (value.into(), String::new(), true));
        // JSON that a tool printed keeps the spacing it was printed with.
        assert_eq!(
            show(value, json!(null)),
            (value.into(), String::new(), false)
        );
        assert_eq!(raw_text(&json!(["a", "b"])), None);
    }

    #[::core::prelude::v1::test]
    fn an_open_failure_says_why_until_it_goes_well() {
        // "error: no such file\n", in base64 as terminals send it.
        let failure = "ZXJyb3I6IG5vIHN1Y2ggZmlsZQo=";
        let shell = |status: &str| {
            json!({"sessionUpdate":"tool_call", "toolCallId":"sh", "title":"make", "kind":"execute",
                "status":status, "content":[{"type":"terminal", "terminalId":"t"}]})
        };
        let failed = message([
            shell("failed"),
            json!({"sessionUpdate":"terminal_update", "terminalId":"t", "command":"make",
                "output":{"data":failure}, "exitStatus":{"exitCode":2}}),
            call("read", "read", "completed", "quiet", json!(null)),
        ]);
        assert_eq!(failed.excerpt(0).text.as_ref(), "error: no such file");
        assert_eq!(failed.excerpt(1).text.as_ref(), "");
        assert_eq!(failed.tools[0].console(), Some("t"));
        assert_eq!(failed.terminals[0].exit.as_deref(), Some("Exit code 2"));
        // Without output the exit code is all there is.
        let silent = message([
            shell("failed"),
            json!({"sessionUpdate":"terminal_update", "terminalId":"t", "command":"false",
                "exitStatus":{"exitCode":1}}),
        ]);
        assert_eq!(silent.excerpt(0).text.as_ref(), "Exit code 1");
        assert_eq!(silent.tools[0].tabs(), vec!["Output"], "it can be opened");
        // It was read already when the call or its terminal reports more.
        let steps = [
            (call("sh", "execute", "running", "one", json!(null)), ""),
            (call("sh", "execute", "failed", "one", json!(null)), "one"),
            (call("sh", "execute", "failed", "two", json!(null)), "two"),
            (shell("failed"), ""),
            (
                json!({"sessionUpdate":"terminal_update", "terminalId":"t", "command":"make",
                    "output":{"data":failure}}),
                "error: no such file",
            ),
            (shell("completed"), ""),
        ];
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        let mut message = Message::default();
        for (update, why) in steps {
            transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":update}}));
            message.sync(&transcript.turns[0], Some("root"));
            assert_eq!(message.excerpt(0).text.as_ref(), why);
        }
    }

    #[::core::prelude::v1::test]
    fn child_and_terminal_updates_do_not_split_the_parent_run() {
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        for (session, update) in [
            (
                "root",
                json!({"sessionUpdate":"tool_call","toolCallId":"shell","title":"Build"}),
            ),
            (
                "child",
                json!({"sessionUpdate":"tool_call","toolCallId":"shell","title":"Unrelated"}),
            ),
            (
                "root",
                json!({"sessionUpdate":"terminal_update","terminalId":"console","command":"build"}),
            ),
            (
                "root",
                json!({"sessionUpdate":"agent_message","messageId":"reply","content":[{"text":"Done"}]}),
            ),
        ] {
            transcript
                .event(&json!({"kind":"update","data":{"sessionId":session,"update":update}}));
        }
        let mut message = Message::default();
        message.sync(&transcript.turns[0], Some("root"));
        assert_eq!(message.tools.len(), 1);
        assert_eq!(message.terminals.len(), 1);
        assert_eq!(message.replies[0].0, 1);
    }

    #[::core::prelude::v1::test]
    fn live_activity_replaces_working_only_at_the_tail() {
        let mut view = Timeline::new();
        view.collapse_activity = true;
        view.running = true;
        view.turns.push(Message {
            tools: vec![Activity {
                category: "tool_call",
                ..Default::default()
            }],
            ..Default::default()
        });
        assert!(view.live_context());
        view.awaiting = true;
        assert!(!view.live_context());
        view.awaiting = false;
        view.turns[0].replies.push((1, "Done".into(), vec![]));
        assert!(!view.live_context());
        assert_eq!(elapsed_label(Duration::from_millis(59_500)), "1m00s");
        assert_eq!(elapsed_label(Duration::from_secs(3721)), "1h02m");
    }

    #[gpui_kit::test]
    fn preview_fits_between_controls_at_any_width(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        for width in [120., 320., 780., 1440.] {
            for title in ["ok".to_owned(), "long words ".repeat(100), "x".repeat(1000)] {
                let text = StyledText::new(title.clone());
                let layout = text.layout().clone();
                cx.draw(point(px(0.), px(0.)), size(px(width), px(44.)), |_, _| {
                    row()
                        .w(px(width))
                        .child(div().flex_none().w(px(40.)))
                        .child(preview_slot().child(text))
                        .child(div().flex_none().w(px(32.)))
                });
                let visible = layout.wrapped_text();
                assert!(layout.line_layouts()[0].width() <= px(width - 72.));
                assert!(!visible.contains('\n'));
                if title == "ok" {
                    assert_eq!(visible, title);
                } else {
                    assert!(visible.ends_with("..."), "{width}: {visible}");
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn folded_activity_stops_at_the_first_line_break() {
        for newline in [
            "\n", "\r\n", "\r", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}",
        ] {
            let tool = Activity {
                category: "tool_call",
                kind: "run".into(),
                title: format!("python3 - <<'E'  {newline}print(1)\nE"),
                ..Default::default()
            };
            assert_eq!(activity_summary(&[tool]).0, "run python3 - <<'E'...");
        }
        let read = Activity {
            category: "tool_call",
            kind: "read".into(),
            title: "Read src/main.rs".into(),
            ..Default::default()
        };
        assert_eq!(activity_summary(&[read]).0, "Read src/main.rs");
    }

    #[::core::prelude::v1::test]
    fn folded_activity_tracks_last_root_and_counts_runs() {
        let item = |category, title: &str| Activity {
            category,
            title: title.into(),
            kind: "Read".into(),
            ..Default::default()
        };
        let items = [
            item("tool_call", "a"),
            item("tool_call", "b"),
            item("thought", "Plan"),
            item("landed", "Done"),
            item("tool_call", "c"),
            Activity {
                parent: Some("c".into()),
                ..item("tool_call", "child")
            },
        ];
        assert_eq!(
            activity_summary(&items),
            (
                "Read c".into(),
                "2 tool groups · 1 thought · 1 background result".into()
            )
        );
    }

    #[::core::prelude::v1::test]
    fn decisions_are_never_folded_and_leave_the_answer_alone() {
        let item = |category| Activity {
            category,
            ..Default::default()
        };
        assert!(!item("decision").is_context());
        let reply = |at: usize| (at, SharedString::from("Done"), Vec::new());
        let mut message = Message::default();
        message.tools = vec![item("tool_call"), item("decision")];
        message.replies = vec![reply(0), reply(2)];
        assert_eq!(message.answer(), Some(1));
        // A request can end after the agent has given its answer.
        message.tools.push(item("decision"));
        assert_eq!(message.answer(), Some(1));
        // More work means that the text was a note after all.
        message.tools.push(item("tool_call"));
        assert_eq!(message.answer(), None);
    }

    #[::core::prelude::v1::test]
    fn only_acknowledged_user_prompts_can_rewind() {
        let mut view = Timeline::new();
        let mut transcript = Transcript::default();
        transcript.submit("first".into(), false);
        assert!(view.reconcile(&transcript));
        assert_eq!(view.turns[0].rewind_id(), None);
        transcript.finish(Ok(json!({"messageId":"user-1"})));
        assert!(view.reconcile(&transcript));
        assert_eq!(
            view.turns[0].rewind_id().map(String::as_str),
            Some("user-1")
        );
        assert!(!view.reconcile(&transcript));
        transcript.submit("second".into(), false);
        transcript.finish(Ok(json!({"messageId":" "})));
        view.reconcile(&transcript);
        assert_eq!(view.turns[1].rewind_id(), None);
    }

    #[::core::prelude::v1::test]
    fn jump_only_appears_for_new_tail_output_while_reading_history() {
        let mut transcript = Transcript::default();
        transcript.submit("first".into(), false);
        transcript.submit("last".into(), false);
        let mut view = Timeline::new();
        view.reconcile(&transcript);
        assert!(!view.unread);
        view.list.scroll_to(ListOffset::default());
        transcript.revision += 1;
        transcript.turns[0].revision += 1;
        view.reconcile(&transcript);
        assert!(!view.unread);
        transcript.revision += 1;
        transcript.turns[1].revision += 1;
        transcript.turns[1].reply.push_str("streaming");
        view.reconcile(&transcript);
        assert!(view.unread);
        view.list.set_follow_mode(FollowMode::Tail);
        transcript.submit("next".into(), false);
        view.reconcile(&transcript);
        assert!(!view.unread);
    }

    #[::core::prelude::v1::test]
    fn child_activity_does_not_mark_the_parent_timeline_unread() {
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        transcript.submit("first".into(), false);
        transcript.submit("last".into(), false);
        let mut view = Timeline::new();
        view.reconcile(&transcript);
        view.list.scroll_to(ListOffset::default());

        let call = |session| {
            json!({"kind":"update","data":{"sessionId":session,"update":{
                "sessionUpdate":"tool_call","toolCallId":"call","title":"Read"
            }}})
        };
        transcript.event(&call("child"));
        view.reconcile(&transcript);
        assert!(!view.unread);
        transcript.event(&json!({"kind":"permission-auto","data":{
            "sessionId":"child","toolCallId":"call"
        }}));
        view.reconcile(&transcript);
        assert!(!view.unread);

        transcript.event(&call("root"));
        view.reconcile(&transcript);
        assert!(view.unread);
        assert_eq!(view.turns[1].tools.len(), 1);
    }

    #[::core::prelude::v1::test]
    fn titled_new_session_stays_in_the_welcome_state() {
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"new"}));
        let mut view = Timeline::new();
        view.reconcile(&transcript);
        transcript.event(&json!({"kind":"update","data":{"sessionId":"new","update":{
            "sessionUpdate":"session_info_update","title":"New session"
        }}}));
        assert_eq!(transcript.title.as_deref(), Some("New session"));
        view.reconcile(&transcript);
        assert!(view.turns.is_empty());
        assert!(!view.truncated);

        let mut partial = Transcript::default();
        partial.connected(&json!({"sessionId":"existing","meshReplayTruncated":true}));
        view.reconcile(&partial);
        assert!(view.truncated);
        view.reconcile(&transcript);
        assert!(!view.truncated);
    }

    #[::core::prelude::v1::test]
    fn earlier_tool_patches_and_tail_splices_keep_the_reader_anchored() {
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        transcript.submit("a".into(), false);
        transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":{"sessionUpdate":"tool_call","toolCallId":"call","title":"Read"}}}));
        transcript.submit("b".into(), false);
        let mut view = Timeline::new();
        view.reconcile(&transcript);
        view.turns[0].tools[0].run_open = true;
        view.turns[0].tools[0].open = true;
        view.list.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(25.),
        });
        assert!(!view.unread);
        transcript.submit("c".into(), false);
        transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":{"sessionUpdate":"tool_call_update","toolCallId":"call","status":"completed"}}}));
        view.reconcile(&transcript);
        assert!(view.unread);
        assert_eq!(view.list.item_count(), 3);
        assert!(view.turns[0].tools[0].run_open && view.turns[0].tools[0].open);
        assert_eq!(view.turns[0].tools[0].status, "completed");
        assert!(!view.list.is_following_tail());
        assert_eq!(view.list.logical_scroll_top().item_ix, 0);
        assert_eq!(view.list.logical_scroll_top().offset_in_item, px(25.));
        transcript.turns.truncate(1);
        transcript.revision += 1;
        view.reconcile(&transcript);
        assert_eq!(view.list.item_count(), 1);
    }

    #[::core::prelude::v1::test]
    fn ordered_replies_keep_their_tool_anchor_on_late_patches() {
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        for update in [
            json!({"sessionUpdate":"agent_message","messageId":"a","content":[{"text":"first"}]}),
            json!({"sessionUpdate":"tool_call","toolCallId":"t","rawInput":{"script":"echo"},"content":[{"type":"diff","newText":"line"}]}),
            json!({"sessionUpdate":"agent_message","messageId":"b","content":[{"text":"second"}]}),
            json!({"sessionUpdate":"agent_message_chunk","messageId":"a","content":{"text":"!"}}),
        ] {
            transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":update}}));
        }
        let mut view = Timeline::new();
        view.reconcile(&transcript);
        let message = &view.turns[0];
        assert_eq!(
            message
                .replies
                .iter()
                .map(|(at, body, _)| (*at, body.as_ref()))
                .collect::<Vec<_>>(),
            vec![(0, "first!"), (1, "second")]
        );
        assert_eq!(message.tools[0].tabs(), vec!["Diff", "Source", "Input"]);
        assert_eq!(message.tools[0].stats, (1, 0));
    }

    #[::core::prelude::v1::test]
    fn thought_heading_and_agent_envelope_are_distinct_from_user_prompts() {
        assert_eq!(
            thought_heading("# Earlier\nnotes\n**Next step**\nmore"),
            Some("Next step")
        );
        assert_eq!(
            agent_notice("[Kernel message from agent \"A\"]\nresult"),
            Some(("A".to_owned(), "result"))
        );
        assert_eq!(agent_notice("[Kernel message from agent A]\nresult"), None);
    }

    #[::core::prelude::v1::test]
    fn attachment_keeps_agent_envelope_in_a_rewindable_user_message() {
        let mut t = Transcript::default();
        t.connected(&json!({"sessionId":"root"}));
        t.event(&json!({"kind":"update","data":{"sessionId":"root","update":{
            "sessionUpdate":"user_message", "messageId":"m",
            "content":[{"text":"[Kernel message from agent \"worker-1\"]\nDone"},{"type":"image"}]
        }}}));
        let mut message = Message::default();
        message.sync(&t.turns[0], Some("root"));
        assert_eq!(message.prompt_media.len(), 1);
        assert!(message.delivery().is_none());
        assert_eq!(message.rewind_id().map(String::as_str), Some("m"));
    }

    #[::core::prelude::v1::test]
    fn retry_countdown_uses_original_deadline_after_remount() {
        let now = Instant::now();
        let tool = Tool {
            category: "notice",
            status: "scheduled".into(),
            metadata: json!({"_meta":{"kit/providerRetry":{
                "route":"open_ai_chat_gpt_responses", "attempts":1, "category":"idle_timeout"
            }}}),
            retry_deadline: Some(now + Duration::from_millis(1800)),
            ..Default::default()
        };
        let mut activity = Activity::default();
        activity.sync(&tool);
        assert_eq!(
            activity.notice_title(true, now),
            "Retrying ChatGPT in 1.8s · Stream timed out · Attempt 1"
        );
        let mut remounted = Activity::default();
        remounted.sync(&tool);
        assert!(
            remounted
                .notice_title(true, now + Duration::from_millis(950))
                .contains("in 0.9s")
        );
        assert!(
            remounted
                .notice_title(true, now + Duration::from_secs(2))
                .starts_with("Reconnecting to ChatGPT")
        );
        let historical = "Retry scheduled for ChatGPT · Attempt 1";
        assert_eq!(activity.notice_title(false, now), historical);
        remounted.retry_deadline = None;
        assert_eq!(remounted.notice_title(true, now), historical);
    }

    #[::core::prelude::v1::test]
    fn nested_calls_and_retry_observations_are_scoped() {
        let call = |id: &str, parent: Option<&str>| Activity {
            id: id.into(),
            parent: parent.map(str::to_owned),
            ..Default::default()
        };
        let tools = [
            call("a", None),
            call("b", None),
            call("c", Some("a")),
            call("e", Some("missing")),
            call("d", Some("d")),
        ];
        assert_eq!(call_order(&tools), vec![0, 2, 1, 3, 4]);
        let retry = |n, status: &str| Activity {
            retry: Some(("route".into(), n)),
            status: status.into(),
            ..Default::default()
        };
        let first = retry(1, "scheduled");
        assert!(first.continues_retry(&retry(2, "succeeded")));
        assert!(!first.continues_retry(&retry(1, "scheduled")));
        assert!(first.continues_retry(&retry(1, "stopped")));
    }

    #[::core::prelude::v1::test]
    fn recovery_says_what_each_choice_sends() {
        let resend = |text: &str, files| transcript::Resend {
            text: text.into(),
            files,
            ..Default::default()
        };
        let mut recovery = Recovery {
            progressed: true,
            returned: false,
            resend: Some(resend("Fix it", 2)),
        };
        assert_eq!(
            recovery.says(),
            "Continue asks the agent to go on from here. Send again repeats “Fix it” with 2 attachments from the start, so finished work may be done twice."
        );
        recovery.progressed = false;
        recovery.resend = Some(resend("", 1));
        assert_eq!(recovery.says(), "Send again repeats your attachment.");
        recovery.resend.as_mut().unwrap().missing = true;
        assert!(!recovery.sends() && recovery.says().contains("not on this device"));
        recovery.resend = None;
        recovery.returned = true;
        assert!(recovery.says().contains("kept below"));
        assert_eq!(attempts_label(1, false), "1 earlier attempt");
        assert_eq!(attempts_label(2, false), "2 earlier attempts");
        assert_eq!(attempts_label(3, true), "3 failed attempts");
    }

    #[::core::prelude::v1::test]
    fn a_tool_without_a_result_does_not_claim_to_run() {
        let mut tool = Activity {
            category: "tool_call",
            status: "in_progress".into(),
            ..Default::default()
        };
        assert!(tool.running() && tool.state() == Some("Running"));
        tool.settled = true;
        assert!(!tool.running() && tool.state() == Some("No result"));
        assert!(tool.spoken().ends_with("No result"));
        tool.status = "completed".into();
        assert_eq!(tool.state(), Some("Done"));
    }
}

#[cfg(test)]
mod window_tests {
    // A glob would shadow the standard #[test] with GPUI's.
    use super::{Timeline, Transcript, col};
    use gpui_kit::{Context, Entity, FocusHandle, Window, div, prelude::*, px};
    use serde_json::json;

    struct Page {
        composer: FocusHandle,
        timeline: Entity<Timeline>,
    }
    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            col()
                .size_full()
                .child(self.timeline.clone())
                .child(div().h(px(40.)).track_focus(&self.composer))
        }
    }

    #[gpui_kit::test]
    fn a_failed_call_takes_no_more_room_than_any_other(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::VisualTestContext;
        cx.update(gpui_kit::init);
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        let output = "error: no such file\n".repeat(super::FITS * 2);
        // The first turn has no space above it, so it is not compared.
        let turns = ["completed", "completed", "failed", "completed"];
        for (i, status) in turns.into_iter().enumerate() {
            transcript.submit("Go".into(), false);
            for part in ["a", "b"] {
                transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":
                    {"sessionUpdate":"tool_call", "toolCallId":format!("{part}{i}"), "title":part,
                        "kind":"execute", "status":status, "content":[{"type":"content",
                            "content":{"type":"text", "text":output}}]}}}));
            }
            transcript.finish(Ok("done".into()));
        }
        let mut found = None;
        let window = cx.add_window(|w, cx| {
            let timeline = cx.new(|cx| {
                let mut view = Timeline::new();
                view.collapse_activity = true;
                view.sync(&transcript, cx);
                view
            });
            let composer = cx.focus_handle();
            found = Some(timeline.clone());
            let page = cx.new(|_| Page { composer, timeline });
            gpui_kit::component::Root::new(page, w, cx)
        });
        let timeline = found.unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let heights = |cx: &mut VisualTestContext| {
            for _ in 0..6 {
                cx.run_until_parked();
                cx.update(|w, cx| {
                    w.simulate_next_frame(cx);
                    w.refresh();
                });
            }
            timeline.read_with(cx, |t, _| {
                [1, 2].map(|i| t.list.bounds_for_item(i).expect("on screen").size.height)
            })
        };
        // The whole activity folded, then its run of calls, then every call in view.
        let mut last = px(0.);
        for step in 0..3 {
            timeline.update_in(cx, |t, _, cx| {
                for turn in 0..3 {
                    let first = &mut t.turns[turn].tools[0];
                    first.context_open = Some(step > 0);
                    first.run_open = step > 1;
                    t.resize(turn, cx);
                }
                t.top(cx);
            });
            let [good, failed] = heights(cx);
            assert_eq!(good, failed, "step {step}");
            assert!(good > last, "step {step} shows more");
            last = good;
        }
        timeline.update_in(cx, |t, _, cx| t.select(2, 0, None, cx));
        let [good, failed] = heights(cx);
        assert!(failed > good, "opening it shows the output");
        timeline.update_in(cx, |t, _, cx| t.select(2, 0, None, cx));
        let [good, failed] = heights(cx);
        assert_eq!(good, failed, "and it closes again");
    }

    #[gpui_kit::test]
    fn search_jump_and_inspector_follow_the_reader(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::VisualTestContext;
        cx.update(gpui_kit::init);
        let mut transcript = Transcript::default();
        transcript.connected(&json!({"sessionId":"root"}));
        for i in 0..60 {
            transcript.submit(format!("Question {i}"), false);
            transcript.event(&json!({"kind":"update","data":{"sessionId":"root","update":{
                "sessionUpdate":"tool_call","toolCallId":format!("t{i}"),"title":format!("Tool {i}"),
                "status":"completed","rawInput":{"path":"list.rs"}
            }}}));
            transcript.finish(Ok("done".into()));
        }
        let mut page = None;
        let window = cx.add_window(|w, cx| {
            let timeline = cx.new(|cx| {
                let mut view = Timeline::new();
                view.sync(&transcript, cx);
                view
            });
            let composer = cx.focus_handle();
            w.focus(&composer, cx);
            page = Some((composer.clone(), timeline.clone()));
            let page = cx.new(|_| Page { composer, timeline });
            gpui_kit::component::Root::new(page, w, cx)
        });
        let (composer, timeline) = page.unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let settle = |cx: &mut VisualTestContext| {
            for _ in 0..6 {
                cx.run_until_parked();
                cx.update(|w, cx| {
                    w.simulate_next_frame(cx);
                    w.refresh();
                });
            }
            cx.run_until_parked();
        };
        settle(cx);
        timeline.read_with(cx, |t, _| {
            assert!(!t.away && !t.inspecting() && t.inspectable())
        });

        let before_search = timeline.read_with(cx, |t, _| t.cache_usage().1);
        timeline.update_in(cx, |t, w, cx| t.find(w, cx));
        settle(cx);
        cx.simulate_input("question 3");
        settle(cx);
        cx.simulate_keystrokes("enter");
        settle(cx);
        // 3 and 30 to 39 match. Search starts at the end, so it wraps to 3 first.
        timeline.read_with(cx, |t, _| {
            assert!(t.away, "the way back shows without new activity");
            assert!(!t.unread);
            let view = t.list.viewport_bounds();
            let shown = (0..60).any(|i| {
                (i == 3 || i / 10 == 3)
                    && t.list
                        .bounds_for_item(i)
                        .is_some_and(|b| b.top() >= view.top() && b.top() < view.bottom())
            });
            assert!(shown, "the match is on screen");
            assert!(t.cache_usage().1 > before_search);
        });
        cx.simulate_keystrokes("escape");
        settle(cx);
        timeline.read_with(cx, |t, _| assert_eq!(t.cache_usage().1, before_search));
        cx.update(|w, _| assert!(composer.is_focused(w), "focus returns where it was"));

        timeline.update_in(cx, |t, _, cx| t.bottom(cx));
        settle(cx);
        timeline.read_with(cx, |t, _| assert!(!t.away));

        timeline.update_in(cx, |t, _, cx| t.toggle_inspector(cx));
        timeline.read_with(cx, |t, _| assert_eq!(t.selected, Some((59, 0))));
        timeline.update_in(cx, |t, _, cx| t.toggle_inspector(cx));
        timeline.read_with(cx, |t, _| assert!(!t.inspecting()));
    }
}
