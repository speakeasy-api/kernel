//! Session-local, variable-height transcript. GPUI measures the viewport plus
//! overscan. A row's identity is its stable turn index, not its revision.
use super::*;
use crate::transcript::{Media, Tool, Turn};
use gpui_kit::base::SelectableText;

pub(super) enum TimelineEvent {
    Rewind(String),
    Send(String),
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
    body: SharedString,
    media: Vec<Media>,
    diff: SharedString,
    stats: (usize, usize),
    raw_input: Value,
    raw_output: Value,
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
    let caption = if latest.category == "tool_call" {
        format!("{} {}", latest.kind, latest.title)
    } else {
        latest.title.clone()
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
        self.status.clone_from(&tool.status);
        if self.category == "thought" {
            self.title = thought_heading(&tool.body).unwrap_or("Thought").to_owned();
        }
        if self.category == "compaction" {
            self.title = match self.status.as_str() {
                "failed" => "Compaction failed",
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
        if self.body.as_ref() != body {
            self.body = body.to_owned().into();
        }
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
        }
        if self.raw_output != tool.metadata["rawOutput"] {
            self.raw_output.clone_from(&tool.metadata["rawOutput"]);
        }
        self.approved = tool.auto_approved;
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
        let provider = match route.as_str() {
            "open_ai_chat_gpt_responses" => "ChatGPT",
            "open_ai_responses" => "OpenAI",
            "gemini" => "Gemini",
            _ => "the model provider",
        };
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

    fn tabs(&self) -> Vec<&'static str> {
        let mut tabs = Vec::new();
        if !self.diff.is_empty() {
            tabs.push("Diff");
        }
        if !self.body.is_empty() || !self.raw_output.is_null() {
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
            .gap(px(8.));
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
        let mut rich = false;
        let mut body = match tab {
            "Diff" => self.diff.clone(),
            "Input" => pretty(&self.raw_input).into(),
            "Source" => pretty(&self.raw_input["script"]).into(),
            _ => {
                let json = structured(&self.body);
                rich = json.is_none() && self.category != "terminal";
                json.as_ref()
                    .map(|v| pretty(v).into())
                    .unwrap_or_else(|| self.body.clone())
            }
        };
        let mut extra = None;
        if tab == "Output" && !self.raw_output.is_null() {
            let raw = pretty(&self.raw_output);
            let raw = structured(&raw).map(|v| pretty(&v)).unwrap_or(raw);
            if body.is_empty() {
                body = raw.into();
                rich = false;
            } else if body.as_ref() != raw {
                extra = Some(raw);
            }
        }
        let copy = if let Some(raw) = &extra {
            format!("{body}\n\n{raw}").into()
        } else {
            body.clone()
        };
        detail = detail.child(bar.child(div().flex_1()).child(copy_button(&copy)));
        let key = format!("detail-{turn}-{i}-{tab}");
        if rich && !body.starts_with("diff --git ") && !body.starts_with("@@ ") {
            detail = detail.child(content::render_acp(
                key,
                &body,
                &self.media,
                |id| timeline.terminal(&self.session_id, id),
                window,
                cx,
            ));
        } else if tab == "Input"
            || tab == "Source"
            || (tab == "Output" && structured(&body).is_some())
        {
            let lang = if tab == "Source" { "runlet" } else { "json" };
            detail = detail.child(content::render(key, &fenced(lang, &body), window, cx));
        } else {
            let spans =
                if tab == "Diff" || body.starts_with("diff --git ") || body.starts_with("@@ ") {
                    content::diff_colors(&body)
                } else {
                    Vec::new()
                };
            detail = detail.child(
                div()
                    .id(key)
                    .w_full()
                    .max_h(px(if timeline.inline { 396. } else { 720. }))
                    .overflow_scroll()
                    .font_family(MONO)
                    .text_size(scaled(12.))
                    .line_height(scaled(19.))
                    .whitespace_nowrap()
                    .child(
                        SelectableText::new("body", body)
                            .in_paint_order()
                            .highlights(spans),
                    ),
            );
        }
        if let Some(raw) = extra {
            detail = detail.child(content::render(
                format!("raw-{turn}-{i}"),
                &fenced("json", &raw),
                window,
                cx,
            ));
        }
        detail
    }
}

fn fenced(lang: &str, text: &str) -> String {
    let longest = text
        .lines()
        .map(|line| line.trim_start().chars().take_while(|c| *c == '~').count())
        .max()
        .unwrap_or_default();
    let fence = "~".repeat(3.max(longest + 1));
    format!("{fence}{lang}\n{text}\n{fence}")
}

#[derive(Default)]
struct Message {
    revision: u64,
    prompt: SharedString,
    prompt_time: SharedString,
    reply_times: Vec<SharedString>,
    prompt_media: Vec<Media>,
    replies: Vec<(usize, SharedString, Vec<Media>)>,
    status: String,
    marker: Option<String>,
    message_id: Option<String>,
    tools: Vec<Activity>,
    terminals: Vec<Activity>,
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
        self.reply_times.truncate(self.replies.len());
        while self.reply_times.len() < self.replies.len() {
            self.reply_times.push(message_time(
                turn.reply_at.get(self.reply_times.len()).copied(),
            ));
        }
        self.status.clone_from(&turn.status);
        self.marker.clone_from(&turn.marker);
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
        // Keep a folded group's clock stable across incremental body and status patches.
        for (position, text, _) in &self.replies {
            if !text.is_empty()
                && let Some(previous) = position.checked_sub(1).and_then(|i| self.tools.get_mut(i))
            {
                previous.ended.get_or_insert(now);
            }
        }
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

pub(super) struct Timeline {
    pub(super) audio: Option<(WeakEntity<Kernel>, String)>,
    pub(super) list: ListState,
    turns: Vec<Message>,
    unread: bool,
    pub(super) harness: &'static str,
    awaiting: bool,
    pub(super) agent: String,
    pub(super) cwd: String,
    pub(super) file_search: bool,
    revision: Option<u64>,
    clock: Option<Task<()>>,
    started: Option<Instant>,
    running: bool,
    compacting: bool,
    truncated: bool,
    error: Option<String>,
    plan: Vec<Value>,
    agents: HashMap<String, Value>,
    selected_agent: Option<String>,
    selected: Option<(usize, usize)>,
    agents_tab: bool,
    inline: bool,
    collapse_activity: bool,
    expand_thoughts: bool,
    reduced_motion: bool,
    rem_size: Pixels,
    copied: Option<(usize, Option<usize>, Instant)>,
}

impl EventEmitter<TimelineEvent> for Timeline {}

impl Timeline {
    pub(super) fn for_session(key: &str, cwd: &str, cx: &mut Context<Kernel>) -> Entity<Self> {
        let owner = cx.weak_entity();
        cx.new(|_| {
            let mut view = Self::new();
            view.audio = Some((owner, key.to_owned()));
            view.cwd = cwd.to_owned();
            view
        })
    }

    pub(super) fn new() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            audio: None,
            list,
            turns: Vec::new(),
            unread: false,
            harness: "unknown",
            awaiting: false,
            agent: String::new(),
            cwd: String::new(),
            file_search: false,
            revision: None,
            clock: None,
            started: None,
            running: false,
            compacting: false,
            truncated: false,
            error: None,
            plan: vec![],
            agents: HashMap::new(),
            selected_agent: None,
            selected: None,
            agents_tab: false,
            inline: true,
            collapse_activity: false,
            expand_thoughts: false,
            reduced_motion: false,
            rem_size: px(0.),
            copied: None,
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

    fn terminal(&self, session: &str, id: &str) -> Option<SharedString> {
        self.turns
            .iter()
            .rev()
            .flat_map(|t| t.terminals.iter())
            .find(|t| {
                t.category == "terminal"
                    && t.id == id
                    && (session.is_empty() || session == t.session_id)
            })
            .map(|t| format!("$ {}\n{}\n{}", t.title, t.body, t.status).into())
    }

    fn select(&mut self, index: usize, i: usize, cx: &mut Context<Self>) {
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
        self.selected = (!self.inline || old != Some((index, i))).then_some((index, i));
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
        let (glyph, color) = match tool.status.as_str() {
            "completed" | "done" => ("✓", GREEN),
            "error" | "failed" | "stopped" => ("×", RED),
            "pending" | "in_progress" | "running" | "warning" | "scheduled" => ("●", AMBER),
            _ => ("·", MUTED),
        };
        let open = if tool.category == "tool_call" {
            self.selected == Some((index, i))
        } else {
            tool.open
        };
        let mut panel = col()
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
            return panel
                .gap(px(4.))
                .child(
                    mono()
                        .text_color(rgb(color))
                        .child(tool.notice_title(live, Instant::now())),
                )
                .child(SelectableText::new("description", tool.body.clone()).in_paint_order());
        }
        let title = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(tool.title.clone());
        let line = if tool.category == "tool_call" {
            let selectable = !tool.tabs().is_empty();
            row()
                .id("toggle")
                .w_full()
                .border_l_1()
                .border_color(rgb(if open { AMBER } else { EDGE }))
                .min_h(px(if compact(window) { 44. } else { 26. }))
                .font_family(MONO)
                .text_size(scaled(12.5))
                .text_color(rgb(if open { TX } else { MUTED }))
                .child(
                    div()
                        .w(px(72.))
                        .pl(px(12.))
                        .text_color(rgb(if open { AMBER } else { DIM }))
                        .child(tool.kind.clone()),
                )
                .when(tool.approved, |row| row.child(approval_bolt(true)))
                .child(title.pr(px(16.)))
                .when(tool.stats != (0, 0), |row| row.child(stats(tool.stats)))
                .child(row().w(px(24.)).justify_center().when_else(
                    tool.status == "in_progress",
                    |row| row.child(spinner()),
                    |row| row.child(div().text_color(rgb(color)).child(glyph)),
                ))
                .when(selectable, |row| {
                    row.cursor_pointer()
                        .hover(|s| s.bg(rgb(PANEL)).text_color(rgb(TX)))
                        .on_click(cx.listener(move |this, _, _, cx| this.select(index, i, cx)))
                })
                .into_any_element()
        } else if tool.category == "compaction" {
            row()
                .id("toggle")
                .w_full()
                .border_l_2()
                .border_color(rgb(if tool.failed() { RED } else { EDGE }))
                .px(px(14.))
                .py(px(8.))
                .gap(px(5.))
                .text_size(scaled(13.))
                .text_color(rgb(if tool.failed() { RED } else { MUTED }))
                .cursor_pointer()
                .child(if open { "▼" } else { "▶" })
                .when(!tool.failed(), |s| s.child("⇅"))
                .child(title)
                .on_click(cx.listener(move |this, _, _, cx| this.select(index, i, cx)))
                .into_any_element()
        } else if tool.category == "thought" {
            row()
                .id("toggle")
                .w_full()
                .gap(px(5.))
                .min_h(px(if compact(window) { 44. } else { 22. }))
                .text_size(scaled(13.5))
                .text_color(rgb(DIM))
                .cursor_pointer()
                .child(mono().child(if open { "−" } else { "+" }))
                .child(title)
                .on_click(cx.listener(move |this, _, _, cx| this.select(index, i, cx)))
                .into_any_element()
        } else {
            disclosure("toggle", tool.title.clone(), open)
                .child(mono().text_color(rgb(color)).child(glyph))
                .child(title)
                .on_click(cx.listener(move |this, _, _, cx| this.select(index, i, cx)))
                .into_any_element()
        };
        panel = panel.child(line);
        if open && tool.category == "thought" {
            panel = panel.child(
                col()
                    .mt(px(8.))
                    .text_color(rgb(DIM))
                    .child(content::render_acp(
                        format!("thought-{index}-{i}"),
                        &tool.body,
                        &tool.media,
                        |id| self.terminal(&tool.session_id, id),
                        window,
                        cx,
                    )),
            );
        } else if open && (tool.category != "tool_call" || self.inline) {
            panel = panel.child(tool.detail(index, i, self, window, cx));
        }
        panel
    }

    fn live_context(&self) -> bool {
        self.running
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
    ) -> (Stateful<Div>, bool) {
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
        let counts = calls
            .iter()
            .fold((0, 0), |(a, d), t| (a + t.stats.0, d + t.stats.1));
        let (title, summary) = if context {
            activity_summary(tools)
        } else {
            let mut kinds: Vec<(&str, usize)> = vec![];
            for tool in &calls {
                if let Some((_, n)) = kinds.iter_mut().find(|(kind, _)| *kind == tool.kind) {
                    *n += 1;
                } else {
                    kinds.push((&tool.kind, 1));
                }
            }
            let title = kinds
                .iter()
                .map(|(kind, n)| format!("{kind} {n}"))
                .collect::<Vec<_>>()
                .join(" · ");
            (title, String::new())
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
            let duration = if live {
                start.elapsed()
            } else {
                stop?.saturating_duration_since(start)
            };
            (live || duration >= Duration::from_millis(500)).then(|| elapsed_label(duration))
        });
        let small = || {
            mono()
                .flex_none()
                .text_size(scaled(11.5))
                .text_color(rgb(DIM))
        };
        let when = message_time(first.arrival);
        let header = row()
            .id("fold")
            .when(cfg!(desktop), |row| {
                row.tooltip(move |w, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(when.clone()).build(w, cx)
                })
            })
            .w_full()
            .cursor_pointer()
            .font_family(MONO)
            .text_size(scaled(12.5))
            .text_color(rgb(if live { TX } else { MUTED }))
            .hover(|s| s.text_color(rgb(TX)))
            .when_else(
                context,
                |row| {
                    row.h(px(26.))
                        .line_height(scaled(26.))
                        .gap(px(12.))
                        .child(activity_stack(live, self.reduced_motion))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when(latest.category == "thought", |s| {
                                    s.font_family(SANS)
                                        .text_size(scaled(13.5))
                                        .text_color(rgb(MUTED))
                                })
                                .child(title.clone()),
                        )
                },
                |row| {
                    row.h(px(22.))
                        .gap(px(10.))
                        .child(icon(chevron, 12., DIM))
                        .child(format!(
                            "{count} tool call{}",
                            if count == 1 { "" } else { "s" }
                        ))
                        .child(
                            mono()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(scaled(11.5))
                                .text_color(rgb(DIM))
                                .child(title.clone()),
                        )
                },
            )
            .when(failed > 0, |s| {
                s.child(
                    small()
                        .text_color(rgb(RED))
                        .child(format!("{failed} failed")),
                )
            })
            .when(context && !compact(window), |s| {
                s.child(small().child(summary))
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
                if i > first {
                    let open = tools[first].open;
                    let mut history = col().id(("retry", first)).child(
                        disclosure("history", format!("{} earlier attempts", i - first), open)
                            .child(mono().child(format!("{} earlier attempts", i - first)))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.select(index, first, cx)),
                            ),
                    );
                    if open {
                        for j in first..i {
                            history = history.child(self.activity_line(index, j, window, cx));
                        }
                    }
                    group = group.child(history);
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

    pub(super) fn sync(&mut self, transcript: &Transcript, cx: &mut Context<Self>) {
        if self.reconcile(transcript) {
            if !self.running {
                self.clock = None;
                self.started = None;
            } else if self.clock.is_none() {
                self.started = Some(Instant::now());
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
        let awaiting = !transcript.pending.is_empty();
        if self.truncated == transcript.truncated
            && self.awaiting == awaiting
            && self.revision == Some(transcript.revision)
            && self.turns.len() == transcript.turns.len()
            && self.running == transcript.running
            && self.error == transcript.error
        {
            return false;
        }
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
            || self.plan != transcript.plan
            || self.agents != transcript.agents;
        self.awaiting = awaiting;
        self.running = transcript.running;
        self.compacting = transcript.compacting;
        self.error.clone_from(&transcript.error);
        if self.plan != transcript.plan {
            self.plan.clone_from(&transcript.plan);
        }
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
            if appended || changed {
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

    pub(super) fn bottom(&mut self, cx: &mut Context<Self>) {
        self.unread = false;
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    fn plans(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut footer = col().gap(px(8.)).w_full();
        for (i, plan) in self.plan.iter().enumerate() {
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
                panel = panel.child(
                    mono()
                        .text_color(rgb(MUTED))
                        .child(format!("Plan   {done} / {}", entries.len())),
                );
                for (j, entry) in entries.iter().enumerate() {
                    let (marker, color) = match entry["status"].as_str() {
                        Some("completed") => ("✓".to_owned(), GREEN),
                        Some("in_progress") => ("●".to_owned(), AMBER),
                        _ => (format!("{:02}", j + 1), MUTED),
                    };
                    panel = panel.child(
                        row()
                            .id(("entry", j))
                            .items_start()
                            .gap(px(10.))
                            .child(
                                mono()
                                    .w(px(22.))
                                    .flex_none()
                                    .text_color(rgb(color))
                                    .child(marker),
                            )
                            .child(
                                SelectableText::new(
                                    "task",
                                    entry["content"].as_str().unwrap_or_default().to_owned(),
                                )
                                .in_paint_order(),
                            ),
                    );
                }
            } else if let Some(text) = plan["content"].as_str() {
                panel = panel.child(content::render(("plan-content", i), text, window, cx));
            } else if let Some(uri) = plan["uri"].as_str() {
                panel = panel.child(SelectableText::new("uri", uri.to_owned()).in_paint_order());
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
        let frame = col()
            .id("inspector")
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
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(tool.title.clone()),
                        )
                        .when(tool.stats != (0, 0), |s| s.child(stats(tool.stats))),
                )
                .child(
                    col()
                        .id(format!("inspected-{index}-{i}"))
                        .child(tool.detail(index, i, self, window, cx)),
                );
        } else {
            panel = panel.child(
                div()
                    .text_color(rgb(MUTED))
                    .text_size(scaled(12.5))
                    .line_height(scaled(20.))
                    .child("Select a tool call to see its diff, input, and output."),
            );
        }
        frame.child(panel).child(self.plans(window, cx))
    }

    fn footer(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut footer = col().w_full().gap(px(8.));
        // Inline agent status already lives in the dock above the composer.
        if self.inline && !self.plan.is_empty() {
            footer = footer.child(self.plans(window, cx));
        }
        if let Some(error) = &self.error {
            footer = footer.child(
                div()
                    .text_color(rgb(RED))
                    .child(SelectableText::new("error", error.clone()).in_paint_order()),
            );
        }
        if (self.running || self.compacting) && !self.awaiting && !self.live_context() {
            footer = footer.child(
                row()
                    .mt(px(4.))
                    .gap(px(10.))
                    .text_color(rgb(MUTED))
                    .text_size(scaled(13.))
                    .child(spinner())
                    .child(if self.compacting {
                        "Compacting context"
                    } else {
                        "Working"
                    })
                    .when_some(self.started, |row, started| {
                        row.child(
                            mono()
                                .text_color(rgb(DIM))
                                .child(elapsed_label(started.elapsed())),
                        )
                    }),
            );
        } else if let Some(turn) = self.turns.last()
            && turn.status == "Failed"
            && !turn.prompt.is_empty()
            && turn.prompt_media.is_empty()
        {
            let prompt = turn.prompt.clone();
            footer =
                footer.child(action("Retry").on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(TimelineEvent::Send(prompt.to_string()))
                })));
        }
        footer
    }

    fn message_copy(
        &self,
        index: usize,
        part: Option<usize>,
        text: &SharedString,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let copied = self.copied.is_some_and(|(i, p, _)| (i, p) == (index, part));
        let text = text.clone();
        div()
            .id("copy-message")
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(TX)))
            .child(if copied { "Copied" } else { "Copy" })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                let token = (index, part, Instant::now());
                this.copied = Some(token);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1200))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.copied == Some(token) {
                            this.copied = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }))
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
            .max_w(px(780.))
            .gap(px(14.))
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
                .child(content::render(("agent-notice", index), text, window, cx));
        } else if !message.prompt.is_empty() {
            let mut actions = row().child(message.prompt_time.clone());
            if !self.running
                && let Some(id) = message.rewind_id()
            {
                let id = id.clone();
                let branch = row()
                    .id("edit-from-here")
                    .group("edit-from-here")
                    .justify_center()
                    .w(px(if narrow { 40. } else { 26. }))
                    .h_full()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)))
                    .when(cfg!(desktop), |s| {
                        s.tooltip(|w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(
                                "Edit from here. Sending creates a branch. Files stay unchanged.",
                            )
                            .build(w, cx)
                        })
                    })
                    .child(
                        icon("fork", 14., DIM)
                            .group_hover("edit-from-here", |s| s.text_color(rgb(TX))),
                    )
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
                |id| self.terminal("", id),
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
                        actions.child(self.message_copy(index, None, &message.prompt, cx)),
                        narrow,
                    )),
            );
        }
        let mut next = 0;
        for (i, (position, reply, media)) in message.replies.iter().enumerate() {
            if *position > next {
                body = body.child(self.activity(index, next, *position, window, cx));
                next = *position;
            }
            if !reply.is_empty() {
                body = body.child(
                    col()
                        .id(("assistant", i))
                        .text_color(rgb(if is_light() { 0x343432 } else { 0xcccccb }))
                        .group("message")
                        .w_full()
                        .child(content::render_acp(
                            format!("reply-{index}-{i}"),
                            reply,
                            media,
                            |id| self.terminal("", id),
                            window,
                            cx,
                        ))
                        .child(
                            message_actions(
                                row()
                                    .child(message.reply_times[i].clone())
                                    .child(self.message_copy(index, Some(i), reply, cx)),
                                narrow,
                            )
                            .mb(px(-8.)),
                        ),
                );
            }
        }
        if next < message.tools.len() {
            body = body.child(self.activity(index, next, message.tools.len(), window, cx));
        }
        if let Some(marker) = &message.marker {
            body = body.child(turn_marker(marker.clone(), message.status == "Failed").mt(px(4.)));
        }
        let retry = message.status == "Failed"
            && !message.prompt.is_empty()
            && message.prompt_media.is_empty();
        if last
            && (self.error.is_some()
                || (self.inline && !self.plan.is_empty())
                || retry
                || ((self.running || self.compacting) && !self.awaiting && !self.live_context()))
        {
            body = body.child(self.footer(window, cx));
        }
        col()
            .id(("turn", index))
            .w_full()
            .items_center()
            .px(edge(window))
            .pt(px(if index == 0 {
                if narrow { 16. } else { 24. }
            } else if message.prompt.is_empty() {
                14.
            } else {
                28.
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

fn stats((added, removed): (usize, usize)) -> Div {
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

fn message_actions(actions: Div, narrow: bool) -> Div {
    actions
        .font_family(MONO)
        .text_size(scaled(10.5))
        .text_color(rgb(DIM))
        .gap(px(6.))
        .h(px(if narrow { 40. } else { 22. }))
        .when(!narrow, |row| {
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

fn copy_button(text: &SharedString) -> ui::Control {
    let copy = text.clone();
    control("copy").on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string()))
    })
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
        if self.unread {
            // GPUI resumes tail following during layout, after the scroll event.
            let timeline = cx.weak_entity();
            window.on_next_frame(move |_, cx| {
                let _ = timeline.update(cx, |this, cx| {
                    if this.unread && this.list.is_following_tail() {
                        this.unread = false;
                        cx.notify();
                    }
                });
            });
        }
        div()
            .flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .text_color(rgb(TX))
            .font_family(SANS)
            .text_size(scaled(14.))
            .line_height(scaled(22.5))
            .child(self.thread(window, cx))
    }
}

impl Timeline {
    fn thread(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let narrow = compact(window);
        let frame = col()
            .id("timeline")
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
            let content = col().w_full().max_w(px(780.));
            if self.running
                || self.compacting
                || self.error.is_some()
                || (self.inline && !self.plan.is_empty())
            {
                return frame
                    .overflow_y_scroll()
                    .pt(px(24.))
                    .child(content.child(self.footer(window, cx)));
            }
            let content = content
                .pt(window.viewport_size().height * if narrow { 0.08 } else { 0.16 })
                .gap(px(6.));
            if self.truncated {
                let heading = div()
                    .text_size(scaled(22.))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Session history unavailable");
                let hint = div().text_color(rgb(MUTED)).text_size(scaled(12.5))
                    .child("Earlier messages weren’t included when this session opened. You can continue here.");
                return frame.child(content.child(heading).child(hint));
            }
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
                .size_full(),
            )
            .when(self.unread && !self.list.is_following_tail(), |frame| {
                frame.child(
                    row()
                        .absolute()
                        .bottom(px(14.))
                        .w_full()
                        .justify_center()
                        .child(
                            control("arrow-down")
                                .size(px(if narrow { 42. } else { 30. }))
                                .bg(rgb(PANEL))
                                .border_1()
                                .border_color(rgb(EDGE))
                                .on_click(cx.listener(|this, _, _, cx| this.bottom(cx))),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
