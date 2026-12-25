//! ACP projections for the virtual list. Indices remain stable even when a
//! background tool or an earlier message is patched during a later turn.
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Instant;

#[derive(Default)]
pub struct Transcript {
    pub turns: Vec<Turn>,
    pub running: bool,
    pub pending: Vec<Value>,
    pub config: Vec<Value>,
    pub commands: Vec<Value>,
    pub usage: Value,
    pub plan: Vec<Value>,
    pub error: Option<String>,
    pub title: Option<String>,
    pub revision: u64,
    pub approvals: Value,
    pub storage: Value,
    pub compacting: bool,
    pub truncated: bool,
    pub agents: HashMap<String, Value>,
    pub cursors: HashMap<String, Value>,
    pub(super) started: Option<Instant>,
    replay_at: Option<Instant>,
    untimed_replay: bool,
    pub(super) root: Option<String>,
    connection: Option<String>,
    backlog: Vec<Value>,
    users: HashMap<String, usize>,
    submissions: VecDeque<usize>,
    echoes: VecDeque<usize>,
    replies: HashMap<String, (usize, usize)>,
    rows: HashMap<(String, String, String), (usize, usize)>,
    automatic: HashSet<(String, String)>,
}

#[derive(Default)]
pub struct Turn {
    pub prompt: String,
    pub reply: String,
    pub status: String,
    pub tools: Vec<Tool>,
    pub revision: u64,
    pub steer: bool,
    pub message_id: Option<String>,
    pub(super) marker: Option<String>,
    pub(super) prompt_at: Option<Instant>,
    pub(super) reply_at: Vec<Instant>,
    pub(super) parts: Vec<String>,
    pub(super) part_positions: Vec<usize>,
    pub(super) part_media: Vec<Vec<Media>>,
    pub(super) prompt_media: Vec<Media>,
    received: bool,
    streaming_prompt: bool,
}

#[derive(Default)]
pub struct Tool {
    pub id: String,
    pub title: String,
    pub status: String,
    pub body: String,
    pub session_id: String,
    pub auto_approved: bool,
    pub metadata: Value,
    pub(super) started: Option<Instant>,
    pub(super) retry_deadline: Option<Instant>,
    pub(super) category: &'static str,
    pub(super) media: Vec<Media>,
    pub(super) diff: String,
    pub(super) fallback: bool,
}

impl Tool {
    fn running(&self) -> bool {
        matches!(
            self.status.as_str(),
            "" | "pending" | "in_progress" | "running"
        )
    }

    fn background(&self) -> bool {
        self.category == "tool_call"
            && self.metadata["_meta"]["kit/parentToolCallId"].is_null()
            && (self.metadata["rawInput"]["background"] == true
                || self.body.contains("is now running in the background")
                || self.metadata["rawOutput"]
                    .as_str()
                    .is_some_and(|s| s.contains("is now running in the background")))
    }
}

fn duration(start: Instant, end: Instant) -> String {
    super::timeline::elapsed_label(end.saturating_duration_since(start))
}

fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn array(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

fn patch(target: &mut Value, source: &Value) {
    if let Some(fields) = source.as_object() {
        for (key, value) in fields {
            if !matches!(
                key.as_str(),
                "sessionUpdate" | "content" | "summary" | "output"
            ) {
                target[key] = value.clone();
            }
        }
    }
}

// Offsets refer to the plain text projection. Keep binary payloads out of
// copy, dispatch replies, search and the markdown parser.
#[derive(Clone)]
pub(super) struct Media {
    pub range: std::ops::Range<usize>,
    pub label: String,
    pub kind: MediaKind,
}

#[derive(Clone)]
pub(super) enum MediaKind {
    Image(Option<std::sync::Arc<str>>),
    Audio(Option<std::sync::Arc<str>>),
    File(String),
    Terminal(String),
}

fn append_content(
    v: &Value,
    text: &mut String,
    media: &mut Vec<Media>,
    mut diff: Option<&mut String>,
) {
    let kind = v["type"].as_str().unwrap_or_default();
    match v {
        Value::Array(items) => {
            for item in items {
                append_content(item, text, media, diff.as_deref_mut());
            }
        }
        Value::String(s) => text.push_str(s),
        _ if kind == "content" => append_content(&v["content"], text, media, diff),
        _ if kind == "resource" => append_content(&v["resource"], text, media, diff),
        _ if matches!(kind, "diff" | "patch") => {
            let change = file_diff(v);
            if let Some(diffs) = diff {
                if !diffs.is_empty() {
                    diffs.push('\n');
                }
                diffs.push_str(&change);
            } else {
                text.push_str(&format!("\n\n~~~diff\n{change}\n~~~\n\n"));
            }
        }
        _ if v["text"].is_string() => text.push_str(v["text"].as_str().unwrap()),
        _ if matches!(kind, "image" | "audio" | "terminal") || v["uri"].is_string() => {
            let mime = v["mimeType"].as_str().unwrap_or_default();
            let (variant, fallback) = match kind {
                "image" | "audio" => {
                    let valid = match kind {
                        "audio" => mime.starts_with("audio/") && !mime.contains([',', ';']),
                        _ => matches!(
                            mime,
                            "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp"
                        ),
                    };
                    let source = v["data"]
                        .as_str()
                        .filter(|d| valid && !d.is_empty() && d.len() <= 16 * 1024 * 1024)
                        .map(|d| format!("data:{mime};base64,{d}").into());
                    if kind == "image" {
                        (MediaKind::Image(source), "image".to_owned())
                    } else {
                        (
                            MediaKind::Audio(source),
                            if mime.is_empty() {
                                "Attached audio".into()
                            } else {
                                mime.into()
                            },
                        )
                    }
                }
                "terminal" => (
                    MediaKind::Terminal(string(&v["terminalId"])),
                    format!("Terminal {}", string(&v["terminalId"])),
                ),
                _ => (MediaKind::File(string(&v["uri"])), string(&v["uri"])),
            };
            let label = v["name"].as_str().unwrap_or(&fallback).to_owned();
            let start = text.len();
            if matches!(kind, "image" | "audio") {
                text.push_str(&format!("[{label}]"));
            } else {
                text.push_str(&label);
            }
            media.push(Media {
                range: start..text.len(),
                label,
                kind: variant,
            });
        }
        _ if !kind.is_empty() => text.push_str(&format!("[{kind}]")),
        _ => (),
    }
}

// Use bounded LCS and three lines of context.
fn file_diff(block: &Value) -> String {
    use std::fmt::Write;
    let path = block["changes"][0]["path"]
        .as_str()
        .or_else(|| block["path"].as_str())
        .unwrap_or("File change");
    if block["oldText"].is_null() && block["newText"].is_null() {
        return format!(
            "{path}\n{}",
            block["patch"]["text"].as_str().unwrap_or_default()
        );
    }
    let old: Vec<_> = block["oldText"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .collect();
    let new: Vec<_> = block["newText"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .collect();
    let mut out = format!("{path}\n");
    let width = new.len() + 1;
    let cells = (old.len() + 1).saturating_mul(width);
    if cells > 4_000_000 || old.is_empty() || new.is_empty() {
        for line in old {
            let _ = writeln!(out, "-{line}");
        }
        for line in new {
            let _ = writeln!(out, "+{line}");
        }
        return out;
    }
    let mut lcs = vec![0u32; cells];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            let k = i * width + j;
            lcs[k] = if old[i] == new[j] {
                lcs[k + width + 1] + 1
            } else {
                lcs[k + 1].max(lcs[k + width])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut lines = vec![];
    while i < old.len() || j < new.len() {
        let k = i * width + j;
        if i < old.len() && j < new.len() && old[i] == new[j] {
            lines.push((' ', new[j]));
            i += 1;
            j += 1;
        } else if j < new.len() && (i == old.len() || lcs[k + 1] > lcs[k + width]) {
            lines.push(('+', new[j]));
            j += 1;
        } else {
            lines.push(('-', old[i]));
            i += 1;
        }
    }
    let mut hidden = 0;
    for (i, (sign, line)) in lines.iter().enumerate() {
        if lines[i.saturating_sub(3)..(i + 4).min(lines.len())]
            .iter()
            .all(|(s, _)| *s == ' ')
        {
            hidden += 1;
            continue;
        }
        if hidden > 0 {
            let _ = writeln!(out, "@@ {hidden} unchanged lines @@");
            hidden = 0;
        }
        let _ = writeln!(out, "{sign}{line}");
    }
    if hidden > 0 {
        let _ = writeln!(out, "@@ {hidden} unchanged lines @@");
    }
    out
}

/// Plain text and diffs of ACP content blocks, as the timeline shows them.
pub(super) fn project(content: &Value) -> (String, String) {
    let (mut text, mut diff) = (String::new(), String::new());
    append_content(content, &mut text, &mut Vec::new(), Some(&mut diff));
    (text, diff)
}

impl Transcript {
    /// The latest state of a tool call, which can hold details that its
    /// permission request leaves out.
    pub(super) fn tool(&self, session: &str, id: &str) -> Option<&Tool> {
        let key = (session.to_owned(), "tool_call".to_owned(), id.to_owned());
        let (turn, tool) = *self.rows.get(&key)?;
        self.turns.get(turn)?.tools.get(tool)
    }

    pub fn connected(&mut self, wire: &Value) {
        self.root = Some(string(&wire["sessionId"]));
        self.connection = wire["connectionId"].as_str().map(str::to_owned);
        self.config = array(&wire["configOptions"]);
        self.truncated = wire["meshReplayTruncated"] == true;
        self.revision += 1;
        // The service snapshot predates notifications received while attaching.
        if let Some(events) = wire["meshReplay"].as_array() {
            self.replay(events);
        }
        for event in std::mem::take(&mut self.backlog) {
            self.event(&event);
        }
    }

    pub(super) fn replay(&mut self, events: &[Value]) {
        // Older keepers omit ages. Don't infer completed turn durations from
        // the arrival time of a batch of replayed events.
        self.untimed_replay = !events.iter().any(|e| e["meshAgeMs"].is_u64());
        let attached = Instant::now();
        for event in events {
            self.replay_at = event["meshAgeMs"]
                .as_u64()
                .and_then(|ms| attached.checked_sub(std::time::Duration::from_millis(ms)))
                .or(Some(attached));
            self.event(event);
        }
        self.replay_at = None;
        self.untimed_replay = false;
    }

    pub fn event(&mut self, event: &Value) {
        // The first update may belong to a child. Wait for the authoritative
        // session ID instead of guessing the root from delivery order.
        let Some(root) = self.root.as_deref() else {
            self.backlog.push(event.clone());
            return;
        };
        if let (Some(expected), Some(actual)) = (&self.connection, event["connectionId"].as_str())
            && expected != actual
        {
            return;
        }
        let d = &event["data"];
        let session = d["sessionId"].as_str().unwrap_or(root).to_owned();
        let child = session != root;
        self.revision += 1;
        match event["kind"].as_str().unwrap_or_default() {
            "update" => self.update(&session, child, &d["update"]),
            "permission" | "elicitation" if d["requestId"].is_string() => {
                self.pending
                    .retain(|p| p["data"]["requestId"] != d["requestId"]);
                self.pending.push(event.clone());
            }
            "action-resolved" => self
                .pending
                .retain(|p| !d["requestId"].is_null() && p["data"]["requestId"] != d["requestId"]),
            "approval-state" => self.approvals = d.clone(),
            "permission-auto" if d["toolCallId"].is_string() => {
                let id = string(&d["toolCallId"]);
                self.automatic.insert((session.clone(), id.clone()));
                if let Some(&(t, i)) = self.rows.get(&(session, "tool_call".into(), id)) {
                    self.tool_turn(t, child).tools[i].auto_approved = true;
                }
            }
            "turn-state" => {
                if let Some(error) = d["error"].as_str() {
                    self.stop("Failed", Some(error.into()));
                } else if d["active"] == true && !self.running {
                    self.start("Running");
                }
            }
            "runtime" => match d["event"].as_str() {
                Some("storage_status") => self.storage = d.clone(),
                Some("compaction_started") => self.compacting = true,
                Some("compaction_finished") => {
                    self.compacting = false;
                    if d["ok"] == true
                        && d["compacted"] == true
                        && let Some(usage) = self.usage.as_object_mut()
                    {
                        usage.remove("used");
                        usage.remove("size");
                    }
                }
                Some("subagent_state_changed" | "subagent_usage" | "subagent_capabilities") => {
                    let id = string(&d["id"]);
                    if d["status"] == "removed" {
                        self.agents.remove(&id);
                    } else {
                        patch(self.agents.entry(id).or_default(), d);
                    }
                }
                _ => (),
            },
            "exit" | "error" => {
                if event["kind"] == "exit" {
                    self.pending.clear();
                }
                self.stop("Failed", Some(string(&d["message"])));
            }
            _ => (),
        }
    }

    /// Include attachments before an echo (some harnesses acknowledge only).
    pub(super) fn submit_blocks(&mut self, text: String, blocks: &[Value], steer: bool) {
        self.submit(text, steer);
        let turn = self.turns.last_mut().expect("submit appended a turn");
        for block in blocks {
            if matches!(
                block["type"].as_str(),
                Some("image" | "audio" | "resource_link")
            ) {
                append_content(block, &mut turn.prompt, &mut turn.prompt_media, None);
            }
        }
    }

    pub fn submit(&mut self, text: String, steer: bool) {
        self.revision += 1;
        self.error = None;
        if !steer || self.started.is_none() {
            self.started = Some(Instant::now());
        }
        self.running = true;
        let index = self.turns.len();
        self.turns.push(Turn {
            prompt: text,
            prompt_at: Some(Instant::now()),
            status: "Running".into(),
            revision: self.revision,
            steer,
            ..Turn::default()
        });
        self.submissions.push_back(index);
        self.echoes.push_back(index);
    }

    /// A prompt response acknowledges delivery; root state_update ends the turn.
    pub fn finish(&mut self, result: Result<Value, String>) {
        let Some(index) = self.submissions.pop_front() else {
            return;
        };
        self.revision += 1;
        match result {
            Ok(v) => {
                if let Some(id) = v["messageId"].as_str() {
                    self.users.insert(id.into(), index);
                    self.touch(index).message_id = Some(id.into());
                }
                if v["stopReason"].is_string() && index + 1 == self.turns.len() {
                    self.idle(&v);
                }
            }
            Err(error) => {
                self.echoes.retain(|&i| i != index);
                self.touch(index).status = "Failed".into();
                if index + 1 == self.turns.len() {
                    self.error = Some(error);
                    if !self.turns[index].steer {
                        self.running = false;
                    }
                }
            }
        }
    }

    fn touch(&mut self, index: usize) -> &mut Turn {
        let turn = &mut self.turns[index];
        turn.revision = self.revision;
        turn
    }

    // Child rows are retained for lookup but rendered in their own transcript.
    // Only root activity should advance the parent timeline's turn revision.
    fn tool_turn(&mut self, index: usize, child: bool) -> &mut Turn {
        if child {
            &mut self.turns[index]
        } else {
            self.touch(index)
        }
    }

    fn current(&mut self) -> usize {
        if self.turns.is_empty() {
            self.turns.push(Turn {
                status: if self.running { "Running" } else { "Done" }.into(),
                ..Turn::default()
            });
        }
        self.turns.len() - 1
    }

    fn start(&mut self, status: &str) {
        if status == "Running" {
            self.started
                .get_or_insert_with(|| self.replay_at.unwrap_or_else(Instant::now));
        }
        self.running = true;
        self.error = None;
        if let Some(index) = self.turns.len().checked_sub(1) {
            self.touch(index).status = status.into();
        }
    }

    fn stop(&mut self, status: &str, error: Option<String>) {
        self.started = None;
        self.running = false;
        self.error = error;
        for index in (0..self.turns.len()).rev() {
            let steer = self.turns[index].steer;
            if self.turns[index].status != "Failed" {
                self.touch(index).status = status.into();
            }
            if !steer {
                break;
            }
        }
    }

    fn idle(&mut self, u: &Value) {
        patch(&mut self.usage, &u["usage"]);
        if let Some(start) = self.started.take()
            && let Some(last) = self.turns.len().checked_sub(1)
        {
            let background = self
                .turns
                .iter()
                .flat_map(|t| &t.tools)
                .filter(|tool| tool.running() && tool.background())
                .count();
            let end = self.replay_at.unwrap_or_else(Instant::now);
            let mut marker = if self.untimed_replay {
                match background {
                    0 => "Turn ended".into(),
                    _ => format!("◔ {background} in background"),
                }
            } else if background == 0 {
                format!("Worked for {}", duration(start, end))
            } else {
                format!(
                    "◔ {background} in background · {} so far",
                    duration(start, end)
                )
            };
            match u["stopReason"].as_str() {
                Some("cancelled") => marker.push_str(" · turn interrupted"),
                None | Some("end_turn") => (),
                Some(reason) => marker.push_str(&format!(" · {}", reason.replace('_', " "))),
            }
            self.touch(last).marker = Some(marker);
        }
        match u["stopReason"].as_str() {
            Some("error") => self.stop(
                "Failed",
                Some(
                    u["error"]["message"]
                        .as_str()
                        .or_else(|| u["error"].as_str())
                        .unwrap_or("The turn ended with an error")
                        .into(),
                ),
            ),
            Some("cancelled") => self.stop("Stopped", None),
            _ => self.stop("Done", None),
        }
    }

    fn update(&mut self, session: &str, child: bool, u: &Value) {
        let kind = u["sessionUpdate"].as_str().unwrap_or_default();
        let chunk = kind.ends_with("_chunk");
        match kind {
            "subagent_update" => patch(self.agents.entry(string(&u["sessionId"])).or_default(), u),
            "state_update" if child => patch(self.agents.entry(session.into()).or_default(), u),
            "state_update" => match u["state"].as_str() {
                Some("idle") => self.idle(u),
                Some("running") => self.start("Running"),
                Some("requires_action") => self.start("Waiting"),
                _ => (),
            },
            "user_message" | "user_message_chunk" if !child => self.user(u, chunk),
            "agent_message" | "agent_message_chunk" if !child => self.reply(u, chunk),
            "session_message" | "session_message_chunk" if !child => (),
            "user_message"
            | "user_message_chunk"
            | "session_message"
            | "session_message_chunk"
            | "agent_message"
            | "agent_message_chunk"
            | "agent_thought"
            | "agent_thought_chunk"
            | "tool_call"
            | "tool_call_update"
            | "tool_call_content_chunk"
            | "compaction_update"
            | "compaction_summary_chunk"
            | "notice"
            | "terminal_update"
            | "terminal_output_chunk" => self.row(session, child, kind, u),
            _ if child => (),
            "cursor_update" => patch(self.cursors.entry(string(&u["cursorId"])).or_default(), u),
            "config_option_update" => self.config = array(&u["configOptions"]),
            "available_commands_update" => self.commands = array(&u["availableCommands"]),
            "session_info_update" if u.get("title").is_some() => {
                self.title = u["title"].as_str().map(str::to_owned)
            }
            "usage_update" => patch(&mut self.usage, u),
            "plan_update" => {
                let plan = &u["plan"];
                if let Some(existing) = self.plan.iter_mut().find(|p| p["planId"] == plan["planId"])
                {
                    *existing = plan.clone();
                } else {
                    self.plan.push(plan.clone());
                }
            }
            "plan_removed" => self.plan.retain(|p| p["planId"] != u["planId"]),
            _ => (),
        }
    }

    fn user(&mut self, u: &Value, chunk: bool) {
        let id = string(&u["messageId"]);
        let mut text = String::new();
        let mut media = Vec::new();
        append_content(&u["content"], &mut text, &mut media, None);
        let known = if id.is_empty() {
            self.turns
                .len()
                .checked_sub(1)
                .filter(|&i| self.turns[i].streaming_prompt && self.turns[i].parts.is_empty())
        } else {
            self.users.get(&id).copied()
        };
        let index = known
            .or_else(|| {
                self.echoes.iter().copied().find(|&i| {
                    let t = &self.turns[i];
                    (id.is_empty() || t.message_id.is_none())
                        && (t.prompt == text
                            || (chunk && t.prompt.starts_with(&text))
                            || t.prompt_media
                                .first()
                                .is_some_and(|first| t.prompt[..first.range.start] == text)
                            || u["content"]
                                .as_array()
                                .is_some_and(|blocks| blocks.iter().any(|b| b["text"] == t.prompt)))
                })
            })
            .unwrap_or_else(|| {
                // Some harnesses send running before the next user message.
                if let Some(i) = self.turns.len().checked_sub(1)
                    && matches!(self.turns[i].status.as_str(), "Running" | "Waiting")
                {
                    self.touch(i).status = "Done".into();
                }
                self.turns.push(Turn {
                    status: if self.running { "Running" } else { "Done" }.into(),
                    ..Turn::default()
                });
                self.turns.len() - 1
            });
        self.turns[index]
            .prompt_at
            .get_or_insert_with(|| self.replay_at.unwrap_or_else(Instant::now));

        self.echoes.retain(|&i| i != index);
        if !id.is_empty() {
            self.users.insert(id.clone(), index);
            self.turns[index].message_id = Some(id);
        }
        let turn = self.touch(index);
        if u.get("content").is_some() {
            if chunk && turn.received {
                for item in &mut media {
                    item.range.start += turn.prompt.len();
                    item.range.end += turn.prompt.len();
                }
                turn.prompt_media.extend(media);
                turn.prompt.push_str(&text);
            } else {
                turn.prompt = text;
                turn.prompt_media = media;
            }
            turn.received = true;
            turn.streaming_prompt = chunk && u["messageId"].is_null();
        }
    }

    fn reply(&mut self, u: &Value, chunk: bool) {
        let id = string(&u["messageId"]);
        let last = self.current();
        let (index, part) = self
            .replies
            .get(&id)
            .copied()
            .filter(|&(i, part)| {
                !id.is_empty()
                    || (i == last
                        && self.turns[i].part_positions[part] == self.turns[i].tools.len())
            })
            .unwrap_or_else(|| {
                let turn = &mut self.turns[last];
                turn.reply_at
                    .push(self.replay_at.unwrap_or_else(Instant::now));
                turn.part_positions.push(turn.tools.len());
                turn.part_media.push(Vec::new());
                let parts = &mut turn.parts;
                let key = (last, parts.len());
                parts.push(String::new());
                self.replies.insert(id, key);
                key
            });
        let turn = self.touch(index);
        if let Some(block) = u.get("content") {
            if !chunk {
                turn.parts[part].clear();
                turn.part_media[part].clear();
            }
            let start = turn.parts[part].len();
            append_content(
                block,
                &mut turn.parts[part],
                &mut turn.part_media[part],
                None,
            );
            if chunk && part + 1 == turn.parts.len() {
                if start == 0 && !turn.parts[part].is_empty() && !turn.reply.is_empty() {
                    turn.reply.push_str("\n\n");
                }
                turn.reply.push_str(&turn.parts[part][start..]);
                return;
            }
            turn.reply = turn
                .parts
                .iter()
                .filter(|s| !s.is_empty())
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n\n");
        }
    }
    // Child messages, thoughts, notices and terminals share the expandable tool
    // surface, but must never alias a tool or change the root reply/activity.
    fn row(&mut self, session: &str, child: bool, kind: &str, u: &Value) {
        let (category, field, label) = match kind {
            "tool_call" | "tool_call_update" | "tool_call_content_chunk" => {
                ("tool_call", "toolCallId", "Tool")
            }
            "terminal_update" | "terminal_output_chunk" => ("terminal", "terminalId", "Terminal"),
            "compaction_update" | "compaction_summary_chunk" => {
                ("compaction", "compactionId", "Compaction")
            }
            "notice" => ("notice", "", "Notice"),
            "agent_thought" | "agent_thought_chunk" => ("thought", "messageId", "Thinking"),
            "user_message" | "user_message_chunk" => ("user", "messageId", "Prompt"),
            "session_message" | "session_message_chunk" => {
                ("directed", "messageId", "Session message")
            }
            _ => ("reply", "messageId", "Reply"),
        };
        let last = self.current();
        let id = match category {
            "notice" => format!("notice:{}", self.revision),
            _ if u[field].is_null() => format!("{category}:{last}"),
            _ => string(&u[field]),
        };
        let key = (session.to_owned(), category.to_owned(), id.clone());
        let existing = self.rows.contains_key(&key);
        let at = self.replay_at.unwrap_or_else(Instant::now);
        let (index, i) = *self.rows.entry(key).or_insert_with(|| {
            let tools = &mut self.turns[last].tools;
            tools.push(Tool {
                started: Some(at),
                category,
                auto_approved: category == "tool_call"
                    && self.automatic.contains(&(session.into(), id.clone())),
                session_id: session.into(),
                title: if child {
                    format!("↳ {session} · {label}")
                } else {
                    label.into()
                },
                id,
                ..Tool::default()
            });
            (last, tools.len() - 1)
        });
        let live = !child && self.replay_at.is_none();
        let finished_turn = self.turns[index].marker.is_some();
        let row = &mut self.tool_turn(index, child).tools[i];
        let was_running = existing && row.running();
        patch(&mut row.metadata, u);
        if let Some(title) = u["title"]
            .as_str()
            .or_else(|| u["name"].as_str())
            .or_else(|| u["command"].as_str())
        {
            row.title = if child {
                format!("↳ {session} · {title}")
            } else {
                title.into()
            };
        }
        if u.get("status").is_some() {
            row.status = string(&u["status"]);
        }
        match category {
            "terminal" => {
                if kind == "terminal_output_chunk" {
                    row.body.push_str(&decode_output(&u["data"]));
                } else if let Some(output) = u.get("output") {
                    row.body = decode_output(&output["data"]);
                }
                if let Some(exit) = u.get("exitStatus") {
                    row.status = if exit.is_null() {
                        "in_progress"
                    } else if exit["exitCode"] == 0 {
                        "completed"
                    } else {
                        "failed"
                    }
                    .into();
                }
                if row.body.len() > 256 * 1024 {
                    let cut = row.body.ceil_char_boundary(row.body.len() - 256 * 1024);
                    row.body.drain(..cut);
                }
            }
            "notice" => {
                let retry = &u["_meta"]["kit/providerRetry"];
                row.status = retry["status"]
                    .as_str()
                    .or_else(|| u["severity"].as_str())
                    .unwrap_or("info")
                    .into();
                row.body = string(&u["description"]);
                if row.status != "scheduled"
                    && let Some(attempts) = retry["attempts"].as_u64()
                {
                    row.body.push_str(&format!(
                        "\n{} · attempt {attempts}",
                        string(&retry["route"])
                    ));
                }
                if live
                    && row.status == "scheduled"
                    && let Some(delay) = retry["next_delay_ms"].as_u64()
                {
                    row.retry_deadline = at.checked_add(std::time::Duration::from_millis(delay));
                }
            }
            _ => {
                if kind.ends_with("_chunk") {
                    if row.fallback {
                        row.body.clear();
                        row.fallback = false;
                    }
                    append_content(
                        &u["content"],
                        &mut row.body,
                        &mut row.media,
                        Some(&mut row.diff),
                    );
                } else if let Some(blocks) = u.get("content").or_else(|| u.get("summary")) {
                    row.body.clear();
                    row.media.clear();
                    row.diff.clear();
                    append_content(blocks, &mut row.body, &mut row.media, Some(&mut row.diff));
                    row.fallback = false;
                }
                if (row.body.is_empty() && row.diff.is_empty()) || row.fallback {
                    let raw = ["error", "rawOutput", "rawInput"]
                        .into_iter()
                        .map(|k| &row.metadata[k])
                        .find(|v| !v.is_null());
                    row.body = match raw {
                        Some(Value::String(text)) => text.clone(),
                        Some(v) => v.to_string(),
                        None => String::new(),
                    };
                    row.fallback = raw.is_some();
                }
            }
        }
        if finished_turn && was_running && !row.running() && row.background() {
            let outcome = if row.status == "failed" {
                "failed"
            } else {
                "finished"
            };
            let elapsed = row
                .started
                .map(|s| format!(" after {}", duration(s, at)))
                .unwrap_or_default();
            let landed = Tool {
                category: "landed",
                title: format!("{} {outcome} in the background{elapsed}", row.title),
                status: row.status.clone(),
                session_id: session.to_owned(),
                ..Tool::default()
            };
            self.tool_turn(last, child).tools.push(landed);
        }
    }
}

// ACP terminal bytes are base64, unlike ordinary text content blocks.
fn decode_output(data: &Value) -> String {
    let mut bytes = Vec::new();
    let mut bits = 0;
    let mut buffer = 0u16;
    for b in data.as_str().unwrap_or_default().bytes() {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return String::new(),
        };
        buffer = (buffer << 6) | u16::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session() -> Transcript {
        let mut t = Transcript::default();
        t.connected(&json!({"connectionId":"c","sessionId":"root"}));
        t
    }

    fn update(id: &str, u: Value) -> Value {
        json!({"connectionId":"c","kind":"update","data":{"sessionId":id,"update":u}})
    }

    #[test]
    fn legacy_replay_does_not_report_attachment_time_as_work_time() {
        let mut t = Transcript::default();
        t.connected(&json!({"sessionId":"root", "meshReplay":[
            update("root",json!({"sessionUpdate":"state_update","state":"running"})),
            update("root",json!({"sessionUpdate":"agent_message_chunk","content":{"text":"response"}})),
            update("root",json!({"sessionUpdate":"state_update","state":"idle"}))
        ]}));
        assert_eq!(t.turns[0].marker.as_deref(), Some("Turn ended"));
    }

    #[test]
    fn viewer_replay_preserves_running_clock_and_completed_markers() {
        let mut t = Transcript::default();
        let mut start = update(
            "root",
            json!({"sessionUpdate":"state_update", "state":"running"}),
        );
        start["meshAgeMs"] = json!(41000);
        let mut stop = update(
            "root",
            json!({"sessionUpdate":"state_update", "state":"idle"}),
        );
        stop["meshAgeMs"] = json!(5000);
        t.connected(&json!({"sessionId":"root", "meshReplay":[start,
            update("root",json!({"sessionUpdate":"agent_message_chunk","content":{"text":"response"}})),stop]}));
        assert_eq!(t.turns[0].marker.as_deref(), Some("Worked for 36s"));
        let mut active = Transcript::default();
        active.connected(&json!({"sessionId":"root", "meshReplay":[{"kind":"turn-state","data":{"active":true}}]}));
        active.event(&update(
            "root",
            json!({"sessionUpdate":"agent_message_chunk","content":{"text":"response"}}),
        ));
        active.event(&stop);
        assert!(
            active.turns[0]
                .marker
                .as_deref()
                .unwrap()
                .starts_with("Worked for ")
        );
    }

    #[test]
    fn attach_orders_snapshot_before_live_events_and_isolates_children() {
        let mut t = Transcript::default();
        t.event(&update(
            "child",
            json!({"sessionUpdate":"state_update","state":"idle"}),
        ));
        t.event(&update(
            "child",
            json!({"sessionUpdate":"agent_message","content":[{"text":"child reply"}]}),
        ));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"config_option_update","configOptions":[1]}),
        ));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"agent_message_chunk","messageId":"a","content":{"text":"B"}}),
        ));
        t.connected(&json!({"sessionId":"root","connectionId":"c","configOptions":[0],"meshReplayTruncated":true,"meshReplay":[
            update("root",json!({"sessionUpdate":"agent_message_chunk","messageId":"a","content":{"text":"A"}})),
            {"kind":"turn-state","data":{"active":true}}
        ]}));
        assert!(t.running && t.truncated);
        assert_eq!(t.config, [json!(1)]);
        assert_eq!(t.turns[0].reply, "AB");
        assert_eq!(t.turns[0].tools[0].body, "child reply");
        t.event(&json!({"connectionId":"other","kind":"exit","data":{"message":"wrong"}}));
        assert!(t.running);
    }

    #[test]
    fn user_echo_before_and_after_ack_with_repeated_identical_prompts() {
        let mut t = session();
        for id in ["u1", "u2"] {
            t.submit("héllo".into(), false);
            let ack = json!({"messageId":id});
            if id == "u1" {
                t.finish(Ok(ack.clone()));
            }
            for part in ["hé", "llo"] {
                t.event(&update("root",json!({"sessionUpdate":"user_message_chunk","messageId":id,"content":{"text":part}})));
            }
            if id == "u2" {
                t.finish(Ok(ack));
            }
            t.event(&update(
                "root",
                json!({"sessionUpdate":"user_message","messageId":id,"content":[{"text":"héllo"}]}),
            ));
            assert!(t.running);
            t.event(&update(
                "root",
                json!({"sessionUpdate":"state_update","state":"idle"}),
            ));
        }
        assert_eq!(t.turns.len(), 2);
        assert!(t.turns.iter().all(|turn| turn.prompt == "héllo"));
        assert!(!t.running);
    }

    #[test]
    fn anonymous_echo_and_attachment_echo_do_not_duplicate_optimistic_rows() {
        let mut t = session();
        t.submit("hello".into(), false);
        t.finish(Ok(json!({"messageId":"id"})));
        for part in ["he", "llo"] {
            t.event(&update(
                "root",
                json!({"sessionUpdate":"user_message_chunk","content":{"text":part}}),
            ));
        }
        t.event(&update(
            "root",
            json!({"sessionUpdate":"user_message","content":[{"text":"hello"}]}),
        ));
        t.submit("see".into(), true);
        t.event(&update("root",json!({"sessionUpdate":"user_message","messageId":"second","content":[{"text":"see"},{"type":"image"}]})));
        t.finish(Ok(json!({"messageId":"second"})));
        assert_eq!(t.turns.len(), 2);
        assert_eq!(t.turns[0].prompt, "hello");
        assert_eq!(t.turns[1].prompt, "see[image]");
    }

    #[test]
    fn late_message_patches_only_invalidate_owning_turn() {
        let mut t = session();
        t.submit("first".into(), false);
        for (id, text) in [("a", "one"), ("b", "two"), ("a", "!")] {
            t.event(&update("root",json!({"sessionUpdate":"agent_message_chunk","messageId":id,"content":{"text":text}})));
        }
        assert_eq!(t.turns[0].reply, "one!\n\ntwo");
        t.submit("second".into(), true);
        let second = t.turns[1].revision;
        let first = t.turns[0].revision;
        t.event(&update(
            "root",
            json!({"sessionUpdate":"agent_message","messageId":"a","content":[{"text":"fixed"}]}),
        ));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"agent_message","messageId":"a"}),
        ));
        assert_eq!(t.turns[0].reply, "fixed\n\ntwo");
        t.event(&update(
            "root",
            json!({"sessionUpdate":"agent_message","messageId":"b","content":null}),
        ));
        assert_eq!(t.turns[0].reply, "fixed");
        assert_eq!(t.turns[1].revision, second);
        assert!(t.turns[0].revision > first);
    }

    #[test]
    fn background_tool_updates_are_scoped_by_session() {
        let mut t = session();
        t.event(&json!({"kind":"permission-auto","data":{"sessionId":"child","toolCallId":"t"}}));
        for id in ["root", "child"] {
            t.event(&update(id,json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Read","rawInput":{"path":"x"}})));
        }
        t.submit("next".into(), false);
        for text in ["a", "b"] {
            t.event(&update("child",json!({"sessionUpdate":"tool_call_content_chunk","toolCallId":"t","content":{"type":"content","content":{"type":"text","text":text}}})));
        }
        t.event(&update(
            "child",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
        ));
        let tools = &t.turns[0].tools;
        assert_eq!(tools.len(), 2);
        assert!(!tools[0].auto_approved && tools[1].auto_approved);
        assert_eq!(tools[1].body, "ab");
        assert_eq!(tools[1].status, "completed");
        assert!(t.turns[1].tools.is_empty());
    }

    #[test]
    fn pending_requests_are_idempotent_and_resolve_individually_or_together() {
        let mut t = session();
        let request = json!({"kind":"permission","data":{"requestId":"1"}});
        t.event(&request);
        t.event(&request);
        t.event(&json!({"kind":"elicitation","data":{"requestId":"2"}}));
        assert_eq!(t.pending.len(), 2);
        t.event(&json!({"kind":"action-resolved","data":{"requestId":"2"}}));
        assert_eq!(t.pending, [request]);
        t.event(&json!({"kind":"action-resolved","data":{"requestId":null}}));
        assert!(t.pending.is_empty());
    }

    #[test]
    fn compaction_invalidates_occupancy_and_preserves_cost_and_tokens() {
        let mut t = session();
        t.event(&update(
            "root",
            json!({"sessionUpdate":"usage_update","size":100,"used":20,"cost":3}),
        ));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"usage_update","size":100,"used":40}),
        ));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"state_update","state":"idle","usage":{"totalTokens":120}}),
        ));
        t.event(&json!({"kind":"runtime","data":{"event":"compaction_finished","ok":true,"compacted":true}}));
        assert_eq!(t.usage, json!({"cost":3,"totalTokens":120}));
    }

    #[test]
    fn replayed_and_child_retry_notices_have_no_local_deadline() {
        let notice = json!({"sessionUpdate":"notice", "_meta":{"kit/providerRetry":{
            "status":"scheduled", "route":"gemini", "attempts":1, "next_delay_ms":1800
        }}});
        let mut t = Transcript::default();
        let mut event = update("root", notice.clone());
        event["meshAgeMs"] = json!(100);
        t.connected(&json!({"sessionId":"root", "meshReplay":[event]}));
        t.event(&update("child", notice));
        assert_eq!(t.turns[0].tools.len(), 2);
        for row in &t.turns[0].tools {
            assert!(row.retry_deadline.is_none());
            assert!(!row.body.contains("retry in"));
        }
    }

    #[test]
    fn terminal_replacement_retry_and_error_activity() {
        let mut t = session();
        t.submit("run".into(), false);
        t.event(&update(
            "root",
            json!({"sessionUpdate":"terminal_update","terminalId":"x","output":{"data":"YQ=="}}),
        ));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"terminal_output_chunk","terminalId":"x","data":"w6k="}),
        ));
        t.event(&update("root",json!({"sessionUpdate":"notice","title":"Retry","_meta":{"kit/providerRetry":{"status":"scheduled","route":"r","attempts":1,"next_delay_ms":50}}})));
        assert_eq!(t.turns[0].tools[0].body, "aé");
        let notice = &t.turns[0].tools[1];
        assert_eq!(
            notice
                .retry_deadline
                .unwrap()
                .duration_since(notice.started.unwrap())
                .as_millis(),
            50
        );
        t.event(&update("root",json!({"sessionUpdate":"state_update","state":"idle","stopReason":"error","error":{"message":"gone"}})));
        assert_eq!(t.error.as_deref(), Some("gone"));
        assert!(!t.running);
    }

    #[test]
    fn media_offsets_survive_multibyte_chunks_without_leaking_payloads() {
        let mut t = session();
        for block in [
            json!({"type":"text","text":"hé"}),
            json!({"type":"content","content":{"type":"image","name":"x","mimeType":"image/png","data":"AQID"}}),
            json!({"type":"audio","mimeType":"audio/wav","data":"AA=="}),
        ] {
            t.event(&update(
                "root",
                json!({"sessionUpdate":"agent_message_chunk","messageId":"r","content":block}),
            ));
        }
        let turn = &t.turns[0];
        assert_eq!(turn.reply, "hé[x][audio/wav]");
        let media = &turn.part_media[0];
        assert_eq!(&turn.reply[media[0].range.clone()], "[x]");
        assert!(
            matches!(&media[0].kind,MediaKind::Image(Some(data)) if data.as_ref()=="data:image/png;base64,AQID")
        );
        assert!(matches!(media[1].kind, MediaKind::Audio(Some(_))));
        t.event(&update("root",json!({"sessionUpdate":"agent_message","messageId":"r","content":[{"text":"replacement"}]})));
        assert!(t.turns[0].part_media[0].is_empty());
    }

    #[test]
    fn diff_content_and_raw_output_patch_independently() {
        let mut t = session();
        t.event(&update("root",json!({"sessionUpdate":"tool_call","toolCallId":"t","content":[{"type":"diff","changes":[{"path":"test.rs"}],"oldText":"a\nb\nc\n","newText":"a\nB\nc\n"},{"type":"content","content":{"type":"text","text":"ok"}}]})));
        t.event(&update("root",json!({"sessionUpdate":"tool_call_update","toolCallId":"t","rawOutput":{"changed":true}})));
        let tool = &t.turns[0].tools[0];
        assert_eq!(tool.body, "ok");
        assert_eq!(tool.diff, "test.rs\n a\n-b\n+B\n c\n");
        t.event(&update(
            "root",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","content":null}),
        ));
        assert!(t.turns[0].tools[0].diff.is_empty());
    }

    #[test]
    fn patch_and_full_file_context_are_bounded() {
        let change = file_diff(&json!({"oldText":"a\nb\nc\nd\ne\nf","newText":"a\nb\nc\nd\ne\nx"}));
        assert!(change.contains("@@ 2 unchanged lines @@\n c\n d\n e\n-f\n+x"));
        let patch = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-x\n+y";
        assert!(file_diff(&json!({"patch":{"text":patch}})).ends_with(patch));
    }

    #[test]
    fn completed_background_tools_land_once_after_idle() {
        let mut t = session();
        t.submit("run".into(), false);
        t.event(&update("root",json!({"sessionUpdate":"tool_call","toolCallId":"a","rawInput":{"background":true},"status":"in_progress"})));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"state_update","state":"idle"}),
        ));
        assert!(
            t.turns[0]
                .marker
                .as_deref()
                .unwrap()
                .contains("1 in background")
        );
        t.submit("next".into(), false);
        for _ in 0..2 {
            t.event(&update(
                "root",
                json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"}),
            ));
        }
        assert_eq!(t.turns[1].tools.len(), 1);
        assert_eq!(t.turns[1].tools[0].category, "landed");
    }

    #[test]
    fn optimistic_media_only_turn_reconciles_with_echo() {
        let mut t = session();
        let blocks = vec![json!({"type":"audio","mimeType":"audio/wav","data":"AQID"})];
        t.submit_blocks(String::new(), &blocks, false);
        assert_eq!(t.turns[0].prompt, "[audio/wav]");
        assert!(
            matches!(&t.turns[0].prompt_media[0].kind,MediaKind::Audio(Some(src)) if src.as_ref()=="data:audio/wav;base64,AQID")
        );
        t.event(&update(
            "root",
            json!({"sessionUpdate":"user_message","messageId":"echo","content":blocks}),
        ));
        assert_eq!(t.turns.len(), 1);
        assert_eq!(t.turns[0].prompt_media.len(), 1);
    }
}
