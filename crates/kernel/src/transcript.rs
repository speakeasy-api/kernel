//! ACP projections for the virtual list. Indices remain stable even when a
//! background tool or an earlier message is patched during a later turn.
use serde_json::Value;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Transcript {
    pub turns: Vec<Turn>,
    pub running: bool,
    pub pending: Vec<Value>,
    pub config: Vec<Value>,
    pub commands: Vec<Value>,
    pub usage: Value,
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
    /// This replayed event does not say when it happened.
    undated: bool,
    /// The turn was already running, and nobody said since when.
    begun_before: bool,
    /// Since when the main agent waits for an answer, and how long it waited in
    /// this turn. `started` moves on by as much, so it only measures work.
    asked: Option<Instant>,
    waited: Duration,
    /// When the agent last reported anything, or at the latest when this window
    /// attached to it.
    pub(super) heard: Option<Instant>,
    /// What the agent does between its tool calls.
    pub(super) doing: &'static str,
    pub(super) root: Option<String>,
    /// The session runs on another machine.
    remote: bool,
    connection: Option<String>,
    backlog: Vec<Value>,
    users: HashMap<String, usize>,
    submissions: VecDeque<usize>,
    echoes: VecDeque<usize>,
    replies: HashMap<String, (usize, usize)>,
    rows: HashMap<(String, String, String), (usize, usize)>,
    automatic: HashSet<(String, String)>,
    /// Answers from here on their way, and whether the request is known to be
    /// over. Older hosts do not say who answered, so only the reply can tell.
    answering: HashMap<String, (Value, bool)>,
    sent: Option<Sent>,
    /// The latest prompt failed and its message was given back to the user.
    pub(super) returned: bool,
}

/// The exact content of the latest prompt, so that it can be sent again.
struct Sent {
    turn: usize,
    blocks: Vec<Value>,
    // Read back from the agent instead of kept from the composer.
    echoed: bool,
}

/// What sending the latest prompt again would send.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resend {
    pub text: String,
    pub blocks: Vec<Value>,
    pub files: usize,
    /// An attachment whose content is no longer here.
    pub missing: bool,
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
    /// The agent's plans, as they were when it last worked on them in this turn.
    pub(super) plans: Vec<Value>,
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
    /// Files in the changes that the agent sent.
    pub(super) edits: Vec<String>,
    pub(super) fallback: bool,
    /// Only the end of a long terminal output is kept.
    pub(super) cut: bool,
    // The start of a character whose other bytes come in the next chunk.
    pub(super) partial: Vec<u8>,
    /// The turn ended without a final report from this tool.
    pub(super) settled: bool,
    // Reading these takes a search through the reports, and every turn that ends
    // asks all tools for them.
    pub(super) parent: OnceCell<Option<String>>,
    pub(super) background: OnceCell<bool>,
}

impl Turn {
    /// The work that this turn asked for has ended.
    fn over(&self) -> bool {
        self.marker.is_some() || matches!(self.status.as_str(), "Failed" | "Stopped")
    }
}

impl Tool {
    // The last status that the agent reported.
    fn unfinished(&self) -> bool {
        matches!(
            self.status.as_str(),
            "" | "pending" | "in_progress" | "running"
        )
    }

    /// Whether the agent can still be running this.
    pub(super) fn active(&self) -> bool {
        self.unfinished() && !self.settled
    }

    /// Whether the output is writing, for people to read as Markdown. ACP sends
    /// that and the output of a program in the same kind of block, so only what
    /// is known to be written by a model or as documentation counts.
    pub(super) fn prose(&self) -> bool {
        if self.category != "tool_call" {
            return self.category != "terminal" && self.metadata["exact"] != true;
        }
        let meta = &self.metadata["_meta"];
        if let Some(tool) = meta["claudeCode"]["toolName"].as_str() {
            return matches!(
                tool,
                "Agent" | "Task" | "WebFetch" | "ExitPlanMode" | "ReportFindings"
            );
        }
        // Kit names the tools that its own script runs.
        if meta["kit/parentToolCallId"].is_string() {
            let name = self.metadata["name"].as_str();
            return matches!(name, Some("subagent" | "prompt" | "docs"));
        }
        // Codex reviews a request in lines of "Risk: high", not in Markdown.
        matches!(
            self.metadata["kind"].as_str(),
            Some("think" | "switch_mode")
        ) && !self.id.starts_with("guardian_assessment:")
    }

    pub(super) fn parent(&self) -> Option<&str> {
        let parent = || {
            let id = self.metadata["_meta"]["kit/parentToolCallId"].as_str();
            id.filter(|id| !id.is_empty()).map(str::to_owned)
        };
        self.parent.get_or_init(parent).as_deref()
    }

    /// Moved to the background, where it can outlive its turn.
    pub(super) fn background(&self) -> bool {
        const MARKER: &str = "is now running in the background";
        let background = || {
            self.category == "tool_call"
                && self.parent().is_none()
                && (self.metadata["rawInput"]["background"] == true
                    || if self.metadata["rawOutput"].is_null() {
                        self.body.contains(MARKER)
                    } else {
                        self.metadata["rawOutput"].to_string().contains(MARKER)
                    })
        };
        *self.background.get_or_init(background)
    }
}

/// A provider's own name. Internal route names mean nothing to the user.
pub(super) fn provider(route: &str) -> Option<&'static str> {
    Some(match route {
        "open_ai_chat_gpt_responses" => "ChatGPT",
        "open_ai_responses" => "OpenAI",
        "gemini" => "Gemini",
        _ => return None,
    })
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

/// The blocks of a tool's complete output. They are separate texts, so the end
/// of one never runs into the next.
fn append_blocks(blocks: &Value, gap: &str, row: &mut Tool) {
    let Some(items) = blocks.as_array() else {
        return append_content(blocks, &mut row.body, &mut row.media, Some(&mut row.diff));
    };
    let words = |v: &Value| {
        let v = if v["type"] == "content" {
            &v["content"]
        } else {
            v
        };
        v["text"].as_str().is_some_and(|text| !text.is_empty())
    };
    let mut after = false;
    for item in items {
        let text = words(item);
        if text && after && !row.body.ends_with('\n') {
            row.body.push_str(gap);
        }
        append_content(item, &mut row.body, &mut row.media, Some(&mut row.diff));
        after = text;
    }
}

/// Every file that content blocks say they change.
fn edited(content: &Value, paths: &mut Vec<String>) {
    match content {
        Value::Array(blocks) => blocks.iter().for_each(|block| edited(block, paths)),
        _ if content["type"] == "content" => edited(&content["content"], paths),
        _ if matches!(content["type"].as_str(), Some("diff" | "patch")) => {
            let changes = content["changes"].as_array().into_iter().flatten();
            let named = changes.chain([content]).filter_map(|c| c["path"].as_str());
            paths.extend(named.map(str::to_owned));
        }
        _ => (),
    }
}

fn diff_path(block: &Value) -> Option<&str> {
    block["changes"][0]["path"]
        .as_str()
        .or_else(|| block["path"].as_str())
}

/// Tell each edit where its text starts, from the locations its tool call
/// reports. Most agents send one location per edit, in the same order.
fn locate(blocks: &Value, locations: &Value) -> Option<Value> {
    let edits = |v: &Value| v["type"] == "diff" && v["newText"].is_string();
    if !blocks.as_array()?.iter().any(edits) {
        return None;
    }
    let mut blocks = blocks.clone();
    let mut seen: HashMap<String, (usize, i64)> = HashMap::new();
    for block in blocks.as_array_mut()?.iter_mut().filter(|v| edits(v)) {
        let Some(path) = diff_path(block).map(str::to_owned) else {
            continue;
        };
        let (nth, moved) = seen.entry(path.clone()).or_default();
        let line = locations
            .as_array()
            .into_iter()
            .flatten()
            .filter(|l| l["path"] == path.as_str())
            .nth(*nth)
            .and_then(|l| l["line"].as_i64());
        *nth += 1;
        let count = |v: &Value| v.as_str().unwrap_or_default().lines().count() as i64;
        let starts = if block["oldText"].is_null() {
            Some((0, 1))
        } else {
            line.filter(|l| *l > 0).map(|l| ((l - *moved).max(1), l))
        };
        *moved += count(&block["newText"]) - count(&block["oldText"]);
        if let Some((old, new)) = starts {
            block["starts"] = serde_json::json!([old, new]);
        }
    }
    Some(blocks)
}

/// Where both texts begin in the file, if that is certain. A reported line can
/// be the start of a quoted piece, or the change inside a whole file.
fn starts(block: &Value, change: usize) -> Option<(usize, usize)> {
    let at = |i: usize| block["starts"][i].as_u64().map(|n| n as usize);
    let (old, new) = (at(0)?, at(1)?);
    if new == 1 || change + 1 < new {
        Some((old, new))
    } else if change > 3 && new + 3 > change {
        Some((1, 1))
    } else {
        None
    }
}

// Use bounded LCS and three lines of context.
fn file_diff(block: &Value) -> String {
    use std::fmt::Write;
    let path = diff_path(block).unwrap_or("File change");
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
    let mut lines = vec![];
    if cells > 4_000_000 || old.is_empty() || new.is_empty() {
        lines.extend(old.iter().map(|line| ('-', *line)));
        lines.extend(new.iter().map(|line| ('+', *line)));
    } else {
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
    }
    let change = lines.iter().position(|(s, _)| *s != ' ');
    let mut at = change.and_then(|change| starts(block, change));
    let near = |i: usize| {
        lines[i.saturating_sub(3)..(i + 4).min(lines.len())]
            .iter()
            .any(|(s, _)| *s != ' ')
    };
    let mut i = 0;
    while i < lines.len() {
        let shown = near(i);
        let end = (i..lines.len())
            .find(|&n| near(n) != shown)
            .unwrap_or(lines.len());
        let count = |sign| lines[i..end].iter().filter(|(s, _)| *s != sign).count();
        let (removed, added) = (count('+'), count('-'));
        if let Some((old, new)) = &mut at {
            if shown {
                let _ = writeln!(out, "@@ -{old},{removed} +{new},{added} @@");
            }
            *old += removed;
            *new += added;
        } else if !shown {
            let _ = writeln!(out, "@@ {} unchanged lines @@", end - i);
        }
        if shown {
            for (sign, line) in &lines[i..end] {
                let _ = writeln!(out, "{sign}{line}");
            }
        }
        i = end;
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

    /// Files that this session's agents, subagents included, report to have
    /// edited. Commands can change files without saying so.
    pub(super) fn edits(&self) -> HashSet<String> {
        let mut paths = HashSet::new();
        for tool in self.turns.iter().flat_map(|turn| &turn.tools) {
            let done = matches!(tool.status.as_str(), "completed" | "done")
                // Some agents never report a state.
                || (tool.status.is_empty() && (tool.settled || !self.running));
            if tool.category != "tool_call" || !done {
                continue;
            }
            paths.extend(tool.edits.iter().cloned());
            if matches!(
                tool.metadata["kind"].as_str(),
                Some("edit" | "delete" | "move")
            ) {
                let places = tool.metadata["locations"].as_array().into_iter().flatten();
                let named = places.filter_map(|place| place["path"].as_str());
                paths.extend(named.map(str::to_owned));
            }
        }
        paths
    }

    pub fn connected(&mut self, wire: &Value) {
        self.root = Some(string(&wire["sessionId"]));
        self.remote = wire["remote"] == true;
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
        if !self.running {
            self.settle(false);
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
                .and_then(|ms| attached.checked_sub(Duration::from_millis(ms)))
                .or(Some(attached));
            self.undated = !event["meshAgeMs"].is_u64();
            self.event(event);
        }
        self.undated = false;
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
        // Settings and account changes do not come from the agent's work.
        if event["kind"] != "approval-state" {
            self.heard = Some(self.replay_at.unwrap_or_else(Instant::now));
        }
        match event["kind"].as_str().unwrap_or_default() {
            "update" => self.update(&session, child, &d["update"]),
            "permission" | "elicitation" if d["requestId"].is_string() => {
                self.pending
                    .retain(|p| p["data"]["requestId"] != d["requestId"]);
                self.pending.push(event.clone());
                self.attend();
            }
            "action-resolved" => match d["requestId"].as_str() {
                Some(id) => {
                    let known = !d["by"].is_null() || !d["withdrawn"].is_null();
                    if let Some((_, over)) = self.answering.get_mut(id).filter(|_| !known) {
                        *over = true;
                    } else {
                        let mut decision = d.clone();
                        // Older hosts say who answered but not what. This window
                        // knows its own answer.
                        if let Some((own, _)) = self.answering.get(id)
                            && d["content"].is_null()
                            && own["by"] == d["by"]
                        {
                            decision["content"] = own["content"].clone();
                        }
                        self.decide(id, &decision);
                    }
                }
                None => self.unanswered("stopped"),
            },
            "approval-state" => self.approvals = d.clone(),
            "permission-auto" => {
                // A subagent has a transcript of its own, which gets this too.
                if !child {
                    self.forced(d);
                }
                if !d["toolCallId"].is_string() {
                    return;
                }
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
                let message = Some(string(&d["message"]));
                if event["kind"] == "exit" {
                    self.unanswered("exit");
                    self.answering.clear();
                    self.compacting = false;
                    self.settle(true);
                    if !self.running {
                        // The last turn was already over.
                        self.error = message;
                        return;
                    }
                }
                self.stop("Failed", message);
            }
            _ => (),
        }
    }

    /// An answer leaves this window. `decision` has the fields that a host reports.
    pub(super) fn answer(&mut self, request: &str, decision: Value) {
        self.answering.insert(request.into(), (decision, false));
    }

    /// The reply to that answer. An error means that it decided nothing.
    pub(super) fn answered(&mut self, request: &str, accepted: bool) {
        let Some((decision, over)) = self.answering.remove(request) else {
            return;
        };
        if accepted {
            self.decide(request, &decision);
        } else if over {
            self.decide(request, &Value::Null);
        }
    }

    /// Take a request away and leave a line about it. Both the reply and the event
    /// lead here, and only the first of them still finds the request.
    fn decide(&mut self, request: &str, decision: &Value) {
        let asked = |p: &Value| p["data"]["requestId"] == request;
        let Some(index) = self.pending.iter().position(asked) else {
            return;
        };
        let event = self.pending.remove(index);
        self.attend();
        let data = &event["data"];
        let root = self.root.clone().unwrap_or_default();
        let session = data["sessionId"].as_str().unwrap_or(&root);
        let call = data["subject"].get("toolCall").unwrap_or(&data["toolCall"]);
        let call = self.tool(session, call["toolCallId"].as_str().unwrap_or_default());
        let (meta, edits) = call.map_or((&Value::Null, ""), |t| (&t.metadata, t.diff.as_str()));
        let agent = (session != root).then(|| {
            let name = self.agents.get(session).and_then(|a| a["name"].as_str());
            name.filter(|n| !n.trim().is_empty()).unwrap_or(session)
        });
        let (title, body) = super::questions::record(
            &event,
            decision,
            meta,
            agent,
            self.replay_at.is_some(),
            self.remote,
        );
        let (mut asked, mut diff) = (Value::Null, String::new());
        if event["kind"] == "permission" {
            diff = super::questions::asked_diff(data, edits);
            asked = serde_json::json!({"exact":true});
        }
        self.note(request.to_owned(), title, body, asked).diff = diff;
    }

    /// Keep the time in which the main agent waits for an answer apart from its
    /// work. It can go on while only a subagent waits.
    fn attend(&mut self) {
        let blocked = self.pending.iter().any(|p| {
            let session = p["data"]["sessionId"].as_str();
            session.is_none() || session == self.root.as_deref()
        });
        let at = self.replay_at.unwrap_or_else(Instant::now);
        if blocked {
            self.asked.get_or_insert(at);
        } else if let Some(since) = self.asked.take() {
            self.pause(since, at);
        }
    }

    fn pause(&mut self, since: Instant, until: Instant) {
        if let Some(start) = &mut self.started {
            let waited = until.saturating_duration_since(since.max(*start));
            *start += waited;
            self.waited += waited;
        }
    }

    fn unanswered(&mut self, why: &str) {
        for event in self.pending.clone() {
            let id = string(&event["data"]["requestId"]);
            self.decide(&id, &serde_json::json!({"withdrawn":why}));
        }
    }

    /// One line per turn for each rule, or it would bury the conversation.
    fn forced(&mut self, d: &Value) {
        let scope = d["scope"].as_str().unwrap_or_default();
        let id = format!("force:{scope}");
        let turn = self.current();
        let line = self.turns[turn].tools.iter().position(|t| t.id == id);
        let count = line.map_or(1, |i| {
            let count = &self.turns[turn].tools[i].metadata["count"];
            count.as_u64().unwrap_or_default() + 1
        });
        let what = if count == 1 {
            super::questions::subject(d["title"].as_str().unwrap_or("a request"))
        } else {
            format!("{count} requests in this turn")
        };
        let rule = match super::questions::force_scope(scope, self.remote) {
            Some(scope) => format!(" ({scope})"),
            None => String::new(),
        };
        let title = format!("Approved by Force approve{rule}: {what}");
        let count = serde_json::json!({"count":count});
        if let Some(i) = line {
            let row = &mut self.touch(turn).tools[i];
            row.title = title;
            row.metadata = count;
        } else {
            self.note(id, title, String::new(), count);
        }
    }

    fn note(&mut self, id: String, title: String, body: String, metadata: Value) -> &mut Tool {
        let turn = self.current();
        let session_id = self.root.clone().unwrap_or_default();
        let tools = &mut self.touch(turn).tools;
        tools.push(Tool {
            category: "decision",
            status: "completed".into(),
            id,
            title,
            body,
            session_id,
            metadata,
            ..Tool::default()
        });
        tools.last_mut().expect("just added")
    }

    /// Include attachments before an echo (some harnesses acknowledge only).
    pub(super) fn submit_blocks(&mut self, text: String, blocks: &[Value], steer: bool) {
        self.submit(text, steer);
        if !steer {
            self.sent = Some(Sent {
                turn: self.turns.len() - 1,
                blocks: blocks.to_vec(),
                echoed: false,
            });
        }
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
        self.returned = false;
        if !steer || self.started.is_none() {
            self.started = Some(Instant::now());
            self.begun_before = false;
            self.waited = Duration::ZERO;
        }
        self.heard = Some(Instant::now());
        self.doing = "";
        let plans = self.carried();
        self.running = true;
        let index = self.turns.len();
        self.turns.push(Turn {
            prompt: text,
            prompt_at: Some(Instant::now()),
            status: "Running".into(),
            revision: self.revision,
            steer,
            plans,
            ..Turn::default()
        });
        self.submissions.push_back(index);
        self.echoes.push_back(index);
    }

    /// Roll back only the lone optimistic turn, never an echoed or active reply.
    pub(super) fn retract_undelivered(&mut self) -> bool {
        if !self.running
            || self.progressed()
            || self.submissions.len() != 1
            || !self
                .sent
                .as_ref()
                .is_some_and(|sent| !sent.echoed && sent.turn + 1 == self.turns.len())
        {
            return false;
        }
        self.sent = None;
        self.submissions.clear();
        self.echoes.retain(|&i| i + 1 < self.turns.len());
        self.turns.pop();
        self.started = None;
        self.running = false;
        self.revision += 1;
        true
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
                    if self.turns[index].steer {
                        self.error = Some(error);
                    } else {
                        self.stop("Failed", Some(error));
                    }
                }
            }
        }
    }

    /// The plans that a new turn takes along. A message into running work goes on
    /// with the same plan. After that work the plan stays where it was made,
    /// until the agent returns to it.
    fn carried(&mut self) -> Vec<Value> {
        let working = self.running && self.turns.last().is_some_and(|t| !t.over());
        if !working || self.turns.last().is_some_and(|t| t.plans.is_empty()) {
            return vec![];
        }
        let last = self.turns.len() - 1;
        std::mem::take(&mut self.touch(last).plans)
    }

    fn plan(&mut self, id: &Value, plan: Option<&Value>) {
        let same = |p: &Value| p["planId"] == *id;
        // Some agents clear a checklist by sending an empty one.
        let empty = |p: &&Value| p["entries"].as_array().is_some_and(Vec::is_empty);
        let Some(plan) = plan.filter(|p| !empty(p)) else {
            if self.turns.last().is_some_and(|t| t.plans.iter().any(same)) {
                let last = self.turns.len() - 1;
                self.touch(last).plans.retain(|p| !same(p));
            }
            return;
        };
        // Agents repeat an unfinished plan when a session is loaded. That says
        // nothing about the latest turn.
        let mut told = self.turns.iter().rev().flat_map(|t| &t.plans);
        if !self.running && told.find(|p| same(p)) == Some(plan) {
            return;
        }
        let turn = self.current();
        let plans = &mut self.touch(turn).plans;
        match plans.iter_mut().find(|p| same(p)) {
            Some(existing) => *existing = plan.clone(),
            None => plans.push(plan.clone()),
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
        // The agent went on by itself after the last prompt was finished.
        if !self.running && self.turns.last().is_some_and(Turn::over) {
            self.sent = None;
        }
        if status == "Running" {
            if self.started.is_none() {
                self.begun_before = self.undated;
                self.doing = "";
                self.waited = Duration::ZERO;
            }
            self.started
                .get_or_insert_with(|| self.replay_at.unwrap_or_else(Instant::now));
        }
        self.running = true;
        self.error = None;
        if let Some(index) = self.turns.len().checked_sub(1) {
            self.touch(index).status = status.into();
        }
    }

    // Leave no tool claiming to run once its turn is over. Work that an agent
    // moved to the background goes on until its process ends. Its nested calls
    // and terminals go with it. A final report still replaces this state.
    fn settle(&mut self, exited: bool) {
        let root = self.root.clone().unwrap_or_default();
        let mut kept: HashSet<String> = HashSet::new();
        if !exited {
            loop {
                let before = kept.len();
                for tool in self.turns.iter().flat_map(|t| &t.tools) {
                    if tool.background() || tool.parent().is_some_and(|id| kept.contains(id)) {
                        kept.insert(tool.id.clone());
                        kept.extend(tool.media.iter().filter_map(|m| match &m.kind {
                            MediaKind::Terminal(id) => Some(id.clone()),
                            _ => None,
                        }));
                    }
                }
                if kept.len() == before {
                    break;
                }
            }
        }
        for index in 0..self.turns.len() {
            let mut changed = false;
            for tool in &mut self.turns[index].tools {
                // Subagents have turns of their own.
                if tool.active() && !kept.contains(&tool.id) && (exited || tool.session_id == root)
                {
                    tool.settled = true;
                    changed = true;
                }
            }
            if changed {
                self.touch(index);
            }
        }
    }

    fn stop(&mut self, status: &str, error: Option<String>) {
        self.settle(false);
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

    /// When the running turn began, if that is known.
    pub(super) fn begun(&self) -> Option<Instant> {
        self.started.filter(|_| self.running && !self.begun_before)
    }

    /// How the turn ended, unless somebody stopped it.
    pub fn outcome(&self) -> Option<super::history::Outcome> {
        use super::history::Outcome;
        if self.error.is_some() {
            Some(Outcome::Failed)
        } else {
            let stopped = self.turns.last().is_some_and(|t| t.status == "Stopped");
            (!stopped).then_some(Outcome::Finished)
        }
    }

    /// Whether the latest turn produced anything that sending it again repeats.
    pub fn progressed(&self) -> bool {
        self.failed_turn().is_some_and(|turn| {
            self.turns[turn..].iter().any(|t| {
                !t.reply.is_empty()
                    || t.tools
                        .iter()
                        .any(|tool| matches!(tool.category, "tool_call" | "terminal"))
            })
        })
    }

    // Where the latest turn began. Steers and agent-started work follow it.
    fn failed_turn(&self) -> Option<usize> {
        let last = self.turns.len().checked_sub(1)?;
        Some(self.turns.iter().rposition(|t| !t.steer).unwrap_or(last))
    }

    /// The prompt of the latest turn, unless the agent started it by itself.
    pub fn resend(&self) -> Option<Resend> {
        let index = self.failed_turn()?;
        let sent = self.sent.as_ref().filter(|s| s.turn == index)?;
        let turn = &self.turns[index];
        if self.returned
            || sent.blocks.is_empty()
            || super::timeline::agent_notice(&turn.prompt).is_some()
        {
            return None;
        }
        let text = sent
            .blocks
            .iter()
            .filter(|b| b["type"] == "text" || b["type"].is_null())
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("");
        let files = sent
            .blocks
            .iter()
            .filter(|b| b["type"] != "text" && !b["type"].is_null());
        Some(Resend {
            text,
            files: files.clone().count(),
            missing: files
                .filter(|b| matches!(b["type"].as_str(), Some("image" | "audio")))
                .any(|b| b["data"].as_str().is_none_or(str::is_empty)),
            blocks: sent.blocks.clone(),
        })
    }

    // Prompts that this window did not send, such as those in a replay.
    fn received(&mut self, index: usize, u: &Value, chunk: bool) {
        if self.turns[index].steer || u.get("content").is_none() {
            return;
        }
        let blocks = match &u["content"] {
            Value::Array(blocks) => blocks.clone(),
            block => vec![block.clone()],
        };
        match &mut self.sent {
            Some(sent) if sent.turn == index && !sent.echoed => (),
            Some(sent) if sent.turn == index && chunk => {
                for block in blocks {
                    if let Some(text) = block["text"].as_str()
                        && let Some(last) = sent.blocks.last_mut().filter(|b| b["type"] == "text")
                    {
                        last["text"] = Value::String(
                            last["text"].as_str().unwrap_or_default().to_owned() + text,
                        );
                    } else {
                        sent.blocks.push(block);
                    }
                }
            }
            Some(sent) if sent.turn > index => (),
            sent => {
                *sent = Some(Sent {
                    turn: index,
                    blocks,
                    echoed: true,
                });
            }
        }
    }

    fn idle(&mut self, u: &Value) {
        patch(&mut self.usage, &u["usage"]);
        // Some agents go idle after they reported why the turn failed.
        if !self.running && self.error.is_some() && u["stopReason"].is_null() {
            return;
        }
        let end = self.replay_at.unwrap_or_else(Instant::now);
        if let Some(since) = self.asked {
            self.pause(since, end);
        }
        if let Some(start) = self.started.take()
            && let Some(last) = self.turns.len().checked_sub(1)
        {
            let background = self
                .turns
                .iter()
                .flat_map(|t| &t.tools)
                .filter(|tool| tool.active() && tool.background())
                .count();
            let spent = duration(start, end);
            let mut waited = String::new();
            if self.waited.as_secs_f64().round() >= 1. {
                let time = super::timeline::elapsed_label(self.waited);
                waited = format!(" · waited {time} for an answer");
            }
            let reason = u["stopReason"].as_str();
            let ended = match reason {
                Some("cancelled") => Some("Stopped"),
                Some("error") => Some("Failed"),
                _ => None,
            };
            let mut marker = match (ended, self.untimed_replay) {
                (Some(ended), true) => ended.into(),
                (Some(ended), false) => format!("{ended} after {spent}{waited}"),
                (None, true) if background == 0 => "Turn ended".into(),
                (None, false) if background == 0 => format!("Worked for {spent}{waited}"),
                (None, true) => String::new(),
                (None, false) => format!("{spent} so far{waited}"),
            };
            if background > 0 {
                let still = format!("◔ {background} in background");
                marker = match (ended, marker.is_empty()) {
                    (Some(_), _) => format!("{marker} · {still}"),
                    (None, true) => still,
                    (None, false) => format!("{still} · {marker}"),
                };
            }
            if let Some(reason) = reason.filter(|r| ended.is_none() && *r != "end_turn") {
                marker.push_str(&format!(" · {}", reason.replace('_', " ")));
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
        if !child {
            match kind {
                "agent_message" | "agent_message_chunk" => self.doing = "Writing",
                "agent_thought" | "agent_thought_chunk" => self.doing = "Thinking",
                "user_message" | "tool_call" | "state_update" => self.doing = "",
                _ => (),
            }
        }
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
            "plan_update" => self.plan(&u["plan"]["planId"], Some(&u["plan"])),
            "plan_removed" => self.plan(&u["planId"], None),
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
                let plans = self.carried();
                // Some harnesses send running before the next user message.
                if let Some(i) = self.turns.len().checked_sub(1)
                    && matches!(self.turns[i].status.as_str(), "Running" | "Waiting")
                {
                    self.touch(i).status = "Done".into();
                }
                self.turns.push(Turn {
                    status: if self.running { "Running" } else { "Done" }.into(),
                    plans,
                    ..Turn::default()
                });
                self.turns.len() - 1
            });
        self.turns[index]
            .prompt_at
            .get_or_insert_with(|| self.replay_at.unwrap_or_else(Instant::now));

        self.echoes.retain(|&i| i != index);
        let continued = chunk && self.turns[index].received;
        self.received(index, u, continued);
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
        let ended = live && !self.running;
        let finished_turn = self.turns[index].marker.is_some();
        let row = &mut self.tool_turn(index, child).tools[i];
        let was_running = existing && row.unfinished();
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
                    print(&mut row.body, &mut row.partial, &decode_output(&u["data"]));
                } else if let Some(output) = u.get("output") {
                    row.body.clear();
                    row.partial.clear();
                    row.cut = false;
                    print(
                        &mut row.body,
                        &mut row.partial,
                        &decode_output(&output["data"]),
                    );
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
                    let mut cut = row.body.ceil_char_boundary(row.body.len() - 256 * 1024);
                    // Start with a whole line where one is near.
                    let line = row.body[cut..].bytes().take(4096).position(|b| b == b'\n');
                    cut += line.map_or(0, |at| at + 1);
                    row.body.drain(..cut);
                    row.cut = true;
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
                    let provider = provider(retry["route"].as_str().unwrap_or_default());
                    let provider = provider.unwrap_or("the model provider");
                    if !row.body.is_empty() {
                        row.body.push('\n');
                    }
                    row.body.push_str(&match (row.status.as_str(), attempts) {
                        ("succeeded", n) => format!("Reached {provider} on attempt {n}."),
                        (_, 1) => format!("Tried {provider} once."),
                        (_, n) => format!("Tried {provider} {n} times."),
                    });
                }
                if live
                    && row.status == "scheduled"
                    && let Some(delay) = retry["next_delay_ms"].as_u64()
                {
                    row.retry_deadline = at.checked_add(Duration::from_millis(delay));
                }
            }
            _ => {
                if kind.ends_with("_chunk") {
                    if row.fallback {
                        row.body.clear();
                        row.fallback = false;
                    }
                    edited(&u["content"], &mut row.edits);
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
                    row.edits.clear();
                    edited(blocks, &mut row.edits);
                    let located = locate(blocks, &row.metadata["locations"]);
                    let blocks = located.as_ref().unwrap_or(blocks);
                    let gap = match (category, row.prose()) {
                        ("tool_call", true) => "\n\n",
                        ("tool_call", false) => "\n",
                        _ => "",
                    };
                    append_blocks(blocks, gap, row);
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
        // The report above can change both.
        (row.parent, row.background) = Default::default();
        if u.get("status").is_some() || u.get("exitStatus").is_some() {
            row.settled = ended && row.unfinished() && !row.background() && row.parent().is_none();
        }
        if finished_turn && was_running && !row.unfinished() && row.background() {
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
fn decode_output(data: &Value) -> Vec<u8> {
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
            _ => return Vec::new(),
        };
        buffer = (buffer << 6) | u16::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    bytes
}

/// Add bytes to a terminal's text. A chunk can end inside a character, and a
/// terminal ends lines with a carriage return that the command never wrote.
fn print(body: &mut String, partial: &mut Vec<u8>, bytes: &[u8]) {
    let start = body.len() - usize::from(body.ends_with('\r'));
    partial.extend_from_slice(bytes);
    let mut rest = Vec::new();
    let mut chunks = partial.utf8_chunks().peekable();
    while let Some(chunk) = chunks.next() {
        body.push_str(chunk.valid());
        let bad = chunk.invalid();
        let unfinished = chunks.peek().is_none()
            && std::str::from_utf8(bad).is_err_and(|e| e.error_len().is_none());
        if unfinished {
            rest = bad.to_vec();
        } else if !bad.is_empty() {
            body.push(char::REPLACEMENT_CHARACTER);
        }
    }
    *partial = rest;
    if body[start..].contains("\r\n") {
        let lines = body[start..].replace("\r\n", "\n");
        body.truncate(start);
        body.push_str(&lines);
    }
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

    #[test]
    fn edits_count_once_they_are_done() {
        let mut t = session();
        t.submit("Go".into(), false);
        let mut tool = |id: &str, kind: &str, status: &str, session: &str| {
            t.event(&update(
                session,
                json!({"sessionUpdate":"tool_call", "toolCallId":id, "title":id,
                "kind":kind, "status":status, "locations":[{"path":format!("/w/{id}.rs")}],
                "content":if kind == "other" {
                    json!([{"type":"diff", "path":"/w/shown.rs", "oldText":"a", "newText":"b"}])
                } else { json!([]) }}),
            ));
        };
        tool("edited", "edit", "completed", "root");
        tool("gone", "delete", "completed", "root");
        tool("read", "read", "completed", "root");
        tool("failed", "edit", "failed", "root");
        tool("waiting", "edit", "pending", "root");
        tool("other", "other", "completed", "root");
        let mut edits: Vec<_> = t.edits().into_iter().collect();
        edits.sort();
        assert_eq!(edits, ["/w/edited.rs", "/w/gone.rs", "/w/shown.rs"]);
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

    fn asked(id: &str) -> Value {
        json!({"kind":"permission","data":{"requestId":id,"sessionId":"root","subject":{"command":"npm test"},"options":[
            {"optionId":"once","kind":"allow_once","name":"Allow"},
            {"optionId":"always","kind":"allow_always","name":"Always allow npm"},
            {"optionId":"no","kind":"reject_once","name":"Deny"}]}})
    }
    fn resolved(id: &str, mut data: Value) -> Value {
        data["requestId"] = json!(id);
        json!({"kind":"action-resolved","data":data})
    }
    fn decisions(t: &Transcript) -> Vec<&str> {
        let tools = t.turns.iter().flat_map(|t| &t.tools);
        tools
            .filter(|t| t.category == "decision")
            .map(|t| t.title.as_str())
            .collect()
    }

    #[test]
    fn a_rule_for_every_session_says_on_which_machine() {
        for (remote, place) in [(false, "this computer"), (true, "that machine")] {
            let mut t = Transcript::default();
            t.connected(&json!({"sessionId":"root", "remote":remote}));
            t.submit("go".into(), false);
            t.event(&asked("1"));
            let rule = json!({"by":"you","optionId":"once","forceScope":"global"});
            t.event(&resolved("1", rule));
            let line = decisions(&t)[0];
            assert!(
                line.contains(&format!("(all sessions on {place}, ")),
                "{line}"
            );
        }
    }

    #[test]
    fn every_request_leaves_one_line_about_its_end() {
        let mut t = session();
        t.submit("go".into(), false);
        let cases = [
            (
                json!({"by":"you","optionId":"once"}),
                "You approved: npm test",
            ),
            (
                json!({"by":"you","optionId":"always"}),
                "You approved with “Always allow npm”: npm test",
            ),
            (
                json!({"by":"device","optionId":"no"}),
                "Another device rejected: npm test",
            ),
            (
                json!({"by":"you","optionId":"once","forceScope":"session","forceMinutes":60}),
                "You approved and turned on Force approve (this session, 1 hour): npm test",
            ),
            (
                json!({"by":"device"}),
                "Another device cancelled the request: npm test",
            ),
            (json!({}), "Answered elsewhere: npm test"),
            (
                json!({"withdrawn":"agent"}),
                "The agent withdrew its request: npm test",
            ),
        ];
        for (i, (data, _)) in cases.iter().enumerate() {
            let id = i.to_string();
            t.event(&asked(&id));
            t.event(&resolved(&id, data.clone()));
            // The reply to the same answer adds nothing.
            t.event(&resolved(&id, data.clone()));
        }
        assert_eq!(decisions(&t), cases.map(|(_, line)| line));
        t.event(&json!({"kind":"elicitation","data":{"requestId":"q","sessionId":"child","message":"Which port?"}}));
        t.event(&resolved("q", json!({"by":"agent","action":"accept"})));
        assert_eq!(
            *decisions(&t).last().unwrap(),
            "The parent agent answered: Which port? (for child)"
        );
        t.event(&asked("x"));
        t.event(&json!({"kind":"action-resolved","data":{"requestId":null}}));
        t.event(&asked("y"));
        t.event(&json!({"kind":"exit","data":{"message":"gone"}}));
        assert_eq!(
            decisions(&t)[8..],
            [
                "Not answered before the agent was stopped: npm test",
                "Not answered before the agent process ended: npm test"
            ]
        );
    }

    fn plan(id: &str, done: usize) -> Value {
        let entries: Vec<_> = (0..3)
            .map(|i| json!({"content":format!("{id} {i}"), "status":if i < done { "completed" } else { "pending" }}))
            .collect();
        update(
            "root",
            json!({"sessionUpdate":"plan_update", "plan":{"planId":"plan", "entries":entries}}),
        )
    }
    fn state(state: &str) -> Value {
        update(
            "root",
            json!({"sessionUpdate":"state_update", "state":state}),
        )
    }
    fn done(t: &Transcript) -> Vec<Option<usize>> {
        let turns = t.turns.iter().map(|t| {
            let entries = t.plans.first()?["entries"].as_array()?;
            Some(
                entries
                    .iter()
                    .filter(|e| e["status"] == "completed")
                    .count(),
            )
        });
        turns.collect()
    }

    #[test]
    fn a_plan_stays_with_the_work_it_was_made_for() {
        let mut t = session();
        t.submit("refunds".into(), false);
        t.event(&plan("a", 1));
        // A message into running work goes on with its plan.
        t.submit("and tests".into(), true);
        assert_eq!(done(&t), [None, Some(1)]);
        t.event(&state("idle"));
        // Another request does not.
        t.submit("what is a fare?".into(), false);
        assert_eq!(done(&t), [None, Some(1), None]);
        t.event(&state("idle"));
        // An agent repeats an unfinished plan when a session is loaded.
        t.event(&plan("a", 1));
        assert_eq!(done(&t), [None, Some(1), None]);
        // It returns to the plan, which now belongs to this turn.
        t.submit("finish it".into(), false);
        t.event(&plan("a", 2));
        assert_eq!(done(&t), [None, Some(1), None, Some(2)]);
        // Taking it back says nothing about earlier turns.
        t.event(&update(
            "root",
            json!({"sessionUpdate":"plan_removed", "planId":"plan"}),
        ));
        assert_eq!(done(&t), [None, Some(1), None, None]);
        t.event(&plan("a", 3));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"plan_update", "plan":{"planId":"plan", "entries":[]}}),
        ));
        assert_eq!(done(&t), [None, Some(1), None, None]);
    }

    #[test]
    fn waiting_for_an_answer_is_not_work() {
        let aged = |mut event: Value, age: u64| {
            event["meshAgeMs"] = json!(age * 1000);
            event
        };
        let marker = |events: Vec<Value>| {
            let mut t = Transcript::default();
            t.connected(&json!({"sessionId":"root", "connectionId":"c", "meshReplay":events}));
            t.turns[0].marker.clone().unwrap()
        };
        let mut child = asked("c");
        child["data"]["sessionId"] = json!("child");
        let yes = json!({"by":"you","optionId":"once"});
        assert_eq!(
            marker(vec![
                aged(state("running"), 300),
                aged(asked("1"), 290),
                // Both wait at the same time for a while.
                aged(asked("2"), 280),
                aged(resolved("1", yes.clone()), 270),
                aged(resolved("2", yes.clone()), 100),
                aged(child, 90),
                aged(resolved("c", yes), 60),
                aged(state("idle"), 50),
            ]),
            "Worked for 1m00s · waited 3m10s for an answer"
        );
        // It ended while it still waited.
        assert_eq!(
            marker(vec![
                aged(state("running"), 100),
                aged(
                    update(
                        "root",
                        json!({"sessionUpdate":"agent_message_chunk","content":{"text":"May I?"}})
                    ),
                    99
                ),
                aged(asked("1"), 88),
                aged(state("idle"), 10),
            ]),
            "Worked for 12s · waited 1m18s for an answer"
        );
        // The clock of running work stands where it was.
        let mut t = session();
        t.submit("go".into(), false);
        t.event(&asked("1"));
        let before = t.started.unwrap();
        std::thread::sleep(Duration::from_millis(30));
        t.event(&resolved("1", json!({"by":"you","optionId":"once"})));
        assert!(t.started.unwrap() >= before + Duration::from_millis(30));
        t.event(&state("idle"));
        assert!(!t.turns[0].marker.as_ref().unwrap().contains("waited"));
    }

    #[test]
    fn what_was_approved_can_be_read_again_in_full() {
        let mut t = session();
        t.submit("go".into(), false);
        let steps: Vec<_> = (0..60).map(|i| format!("step {i}")).collect();
        let command = format!("{}\ndropdb ferry", steps.join("\n"));
        let mut long = asked("1");
        long["data"]["subject"]["command"] = json!(command);
        long["data"]["subject"]["cwd"] = json!("/work");
        let mut edit = asked("2");
        edit["data"] = json!({"requestId":"2","sessionId":"root","options":edit["data"]["options"],
            "toolCall":{"kind":"edit","title":"Edit a","content":[{"type":"diff","path":"a","oldText":"x","newText":"y"}]}});
        for (id, event) in [("1", long), ("2", edit), ("3", asked("3"))] {
            t.event(&event);
            t.event(&resolved(id, json!({"by":"you","optionId":"once"})));
        }
        let rows = &t.turns[0].tools;
        assert!(rows[0].body.starts_with("step 0\nstep 1\n"));
        assert!(rows[0].body.contains("\ndropdb ferry\n\nFolder: /work"));
        assert!(!rows[0].prose(), "a command is shown exactly");
        assert_eq!(rows[1].diff, "a\n-x\n+y\n");
        // The line says all there is.
        assert_eq!((rows[2].body.as_str(), rows[2].diff.as_str()), ("", ""));
    }

    #[test]
    fn an_older_host_never_makes_kernel_guess_who_answered() {
        let mut t = session();
        let mine = json!({"by":"you","optionId":"once"});
        // The event comes first, and only the reply says whose answer it was.
        for (id, accepted) in [("a", true), ("b", false)] {
            t.event(&asked(id));
            t.answer(id, mine.clone());
            t.event(&resolved(id, json!({})));
            assert_eq!(t.pending.len(), 1);
            t.answered(id, accepted);
            assert!(t.pending.is_empty());
        }
        // An answer that was not delivered leaves the request open.
        t.event(&asked("c"));
        t.answer("c", mine);
        t.answered("c", false);
        assert_eq!(t.pending.len(), 1);
        assert_eq!(
            decisions(&t),
            ["You approved: npm test", "Answered elsewhere: npm test"]
        );
        let mut t = session();
        t.replay(&[asked("a"), resolved("a", json!({}))]);
        assert_eq!(decisions(&t), ["Answered earlier: npm test"]);
    }

    #[test]
    fn an_answer_can_be_read_whoever_gave_it_and_on_replay() {
        let ask = json!({"kind":"elicitation","data":{"requestId":"q","sessionId":"root","message":"Which port?",
            "requestedSchema":{"properties":{"port":{"type":"string","title":"Port"}}}}});
        let theirs = json!({"by":"device","action":"accept","content":{"port":"1"}});
        let mut t = session();
        t.event(&ask);
        t.event(&resolved("q", theirs.clone()));
        assert_eq!(decisions(&t), ["Another device answered “Which port?”: 1"]);
        let mut t = session();
        t.replay(&[ask.clone(), resolved("q", theirs)]);
        assert_eq!(decisions(&t), ["Another device answered “Which port?”: 1"]);
        // A host that reports only who answered. This window knows its own answer.
        let mut t = session();
        t.event(&ask);
        t.answer(
            "q",
            json!({"by":"you","action":"accept","content":{"port":"2"}}),
        );
        t.event(&resolved("q", json!({"by":"you","action":"accept"})));
        assert_eq!(decisions(&t), ["You answered “Which port?”: 2"]);
        // But not one that another device gave at the same moment.
        let mut t = session();
        t.event(&ask);
        t.answer(
            "q",
            json!({"by":"you","action":"accept","content":{"port":"2"}}),
        );
        t.event(&resolved("q", json!({"by":"device","action":"accept"})));
        assert_eq!(decisions(&t), ["Another device answered: Which port?"]);
        let row = t.turns.iter().flat_map(|t| &t.tools).next().unwrap();
        assert!(row.body.contains("were not reported"));
    }

    #[test]
    fn force_approval_adds_one_line_per_turn_and_rule() {
        let mut t = session();
        let auto = |scope: &str| json!({"kind":"permission-auto","data":{"sessionId":"root","title":"ls\nrm x","toolCallId":null,"scope":scope}});
        t.submit("go".into(), false);
        t.event(&auto("session"));
        assert_eq!(
            decisions(&t),
            ["Approved by Force approve (this session): ls…"]
        );
        t.event(&auto("session"));
        t.event(&auto("harness"));
        t.submit("more".into(), false);
        t.event(&auto("session"));
        assert_eq!(decisions(&t).len(), 3);
        assert_eq!(
            decisions(&t)[0],
            "Approved by Force approve (this session): 2 requests in this turn"
        );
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
    fn terminal_output_survives_any_split() {
        let source = "naïve ✓\r\nsecond\r\n 50%\r100%\r\n日本 💡";
        for size in 1..source.len() {
            let (mut body, mut partial) = (String::new(), Vec::new());
            for bytes in source.as_bytes().chunks(size) {
                print(&mut body, &mut partial, bytes);
            }
            assert_eq!(body, source.replace("\r\n", "\n"), "{size}");
            assert!(partial.is_empty());
        }
        let (mut body, mut partial) = (String::new(), Vec::new());
        print(&mut body, &mut partial, b"a\xffb\xe2\x9c");
        print(&mut body, &mut partial, b"c");
        assert_eq!(body, "a\u{fffd}b\u{fffd}c");
    }

    #[test]
    fn only_known_writing_is_prose_and_blocks_stay_apart() {
        let mut t = session();
        let mut tool = |id: &str, extra: Value| {
            let mut u = json!({"sessionUpdate":"tool_call", "toolCallId":id, "title":id,
                "content":[{"type":"content", "content":{"type":"text", "text":"a\n  b"}},
                    {"type":"content", "content":{"type":"text", "text":"c"}}]});
            for (key, value) in extra.as_object().unwrap() {
                u[key] = value.clone();
            }
            t.event(&update("root", u));
            let tool = t.turns[0].tools.last().unwrap();
            (tool.prose(), tool.body.clone())
        };
        let claude =
            |name: &str, kind: &str| json!({"kind":kind, "_meta":{"claudeCode":{"toolName":name}}});
        let kit =
            |name: &str| json!({"kind":"other", "name":name, "_meta":{"kit/parentToolCallId":"p"}});
        for (id, extra) in [
            ("grep", claude("Grep", "search")),
            ("mcp", claude("mcp__db__query", "other")),
            ("think", claude("TodoWrite", "think")),
            ("search", json!({"kind":"search"})),
            ("fetch", json!({"kind":"fetch"})),
            ("unknown", json!({})),
            ("shell", kit("shell")),
            ("guardian_assessment:1", json!({"kind":"think"})),
        ] {
            assert_eq!(tool(id, extra), (false, "a\n  b\nc".into()), "{id}");
        }
        for (id, extra) in [
            ("agent", claude("Agent", "think")),
            ("page", claude("WebFetch", "fetch")),
            ("child", kit("subagent")),
            ("plan", json!({"kind":"switch_mode"})),
        ] {
            assert_eq!(tool(id, extra), (true, "a\n  b\n\nc".into()), "{id}");
        }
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
        let edit = |old: Value, new: &str| json!({"type":"diff", "path":"a.rs", "oldText":old, "newText":new});
        let numbered = |blocks: Value, locations: Value| {
            let blocks = super::locate(&blocks, &locations).unwrap();
            let blocks = blocks.as_array().unwrap();
            blocks.iter().map(file_diff).collect::<Vec<_>>()
        };
        // Two quoted pieces of one file, each at its own line.
        let pieces = json!([edit(json!("a\nb"), "a\nx\ny"), edit(json!("c"), "d")]);
        let at = json!([{"path":"a.rs", "line":41}, {"path":"b.rs", "line":7}, {"path":"a.rs", "line":90}]);
        assert_eq!(
            numbered(pieces.clone(), at),
            [
                "a.rs\n@@ -41,2 +41,3 @@\n a\n-b\n+x\n+y\n",
                "a.rs\n@@ -89,1 +90,1 @@\n-c\n+d\n"
            ]
        );
        assert!(!numbered(pieces, json!([]))[0].contains("@@"));
        // A whole file, whose location is the change inside it.
        let whole = json!([edit(json!("a\nb\nc\nd\ne\nf"), "a\nb\nc\nd\ne\nx")]);
        let line = |line: u32| json!([{"path":"a.rs", "line":line}]);
        assert!(numbered(whole.clone(), line(6))[0].contains("@@ -3,4 +3,4 @@\n c\n"));
        assert!(numbered(whole.clone(), line(3))[0].contains("@@ -3,4 +3,4 @@"));
        assert!(numbered(whole.clone(), line(60))[0].contains("@@ -62,4 +62,4 @@"));
        assert!(numbered(whole, line(2))[0].contains("@@ 2 unchanged lines @@"));
        assert_eq!(
            numbered(json!([edit(Value::Null, "a\nb")]), Value::Null),
            ["a.rs\n@@ -0,0 +1,2 @@\n+a\n+b\n"]
        );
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

    fn running(status: &str) -> Transcript {
        let mut t = session();
        t.submit("run".into(), false);
        t.event(&update(
            "root",
            json!({"sessionUpdate":"tool_call","toolCallId":"a","status":status}),
        ));
        t
    }
    fn end(t: &mut Transcript, reason: &str) {
        t.event(&update(
            "root",
            json!({"sessionUpdate":"state_update","state":"idle","stopReason":reason}),
        ));
    }
    fn report(t: &mut Transcript, status: &str) {
        t.event(&update(
            "root",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":status}),
        ));
    }

    #[test]
    fn no_tool_runs_after_its_turn_and_a_late_report_still_wins() {
        for reason in ["cancelled", "end_turn", "error"] {
            let mut t = running("in_progress");
            assert!(t.turns[0].tools[0].active());
            end(&mut t, reason);
            let tool = &t.turns[0].tools[0];
            assert!(!tool.active() && tool.settled);
            assert_eq!(tool.status, "in_progress", "what the agent last said");
            // A late sign of life is not a new turn.
            report(&mut t, "in_progress");
            assert!(!t.turns[0].tools[0].active());
            report(&mut t, "completed");
            let tool = &t.turns[0].tools[0];
            assert!(!tool.settled && tool.status == "completed");
        }
    }

    #[test]
    fn background_work_outlives_its_turn_but_not_its_process() {
        let mut t = running("in_progress");
        t.event(&update("root", json!({"sessionUpdate":"tool_call_update","toolCallId":"a","rawInput":{"background":true}})));
        t.event(&update(
            "root",
            json!({"sessionUpdate":"tool_call","toolCallId":"b","status":"in_progress",
            "_meta":{"kit/parentToolCallId":"a"}}),
        ));
        end(&mut t, "cancelled");
        assert!(t.turns[0].tools.iter().all(Tool::active));
        let marker = t.turns[0].marker.as_deref().unwrap();
        assert!(marker.starts_with("Stopped after ") && marker.ends_with("◔ 1 in background"));
        t.compacting = true;
        t.event(&json!({"kind":"exit","data":{"message":"gone"}}));
        assert!(!t.turns[0].tools.iter().any(Tool::active) && !t.compacting);
    }

    #[test]
    fn a_later_report_can_move_a_tool_to_the_background() {
        let mut t = running("in_progress");
        assert!(!t.turns[0].tools[0].background());
        t.event(&update(
            "root",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","rawInput":{"background":true}}),
        ));
        assert!(t.turns[0].tools[0].background());
        t.event(&update(
            "root",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a",
            "_meta":{"kit/parentToolCallId":"b"}}),
        ));
        let tool = &t.turns[0].tools[0];
        assert!(!tool.background() && tool.parent() == Some("b"));
    }

    #[test]
    fn a_replayed_conversation_at_rest_has_no_running_tools() {
        let mut t = Transcript::default();
        t.connected(&json!({"sessionId":"root", "meshReplay":[
            update("root",json!({"sessionUpdate":"tool_call","toolCallId":"a","status":"in_progress"}))
        ]}));
        assert!(!t.turns[0].tools[0].active());
    }

    #[test]
    fn a_stop_or_failure_is_said_once() {
        for (reason, word) in [("cancelled", "Stopped"), ("error", "Failed")] {
            let mut t = running("completed");
            end(&mut t, reason);
            assert_eq!(
                t.turns[0].marker.as_deref(),
                Some(format!("{word} after 0s").as_str())
            );
        }
        // An agent that then reports being idle has not succeeded.
        let mut t = running("completed");
        end(&mut t, "error");
        t.event(&update(
            "root",
            json!({"sessionUpdate":"state_update","state":"idle"}),
        ));
        assert!(t.error.is_some());
    }

    #[test]
    fn sending_again_keeps_attachments_and_knows_when_they_are_gone() {
        let image = json!({"type":"image","mimeType":"image/png","data":"AQID"});
        let blocks = vec![json!({"type":"text","text":"see"}), image.clone()];
        let mut t = session();
        t.submit_blocks("see".into(), &blocks, false);
        t.event(&update("root", json!({"sessionUpdate":"user_message","messageId":"u","content":[{"type":"text","text":"see"}]})));
        end(&mut t, "error");
        let again = t.resend().unwrap();
        assert_eq!(
            (again.files, again.missing, &again.blocks),
            (1, false, &blocks)
        );
        assert!(!t.progressed());

        // Read back from the agent, without the file itself.
        let mut t = Transcript::default();
        t.connected(&json!({"sessionId":"root", "meshReplay":[
            update("root", json!({"sessionUpdate":"user_message_chunk","messageId":"u","content":{"type":"text","text":"s"}})),
            update("root", json!({"sessionUpdate":"user_message_chunk","messageId":"u","content":{"type":"text","text":"ee"}})),
            update("root", json!({"sessionUpdate":"user_message_chunk","messageId":"u","content":{"type":"image","mimeType":"image/png"}})),
            update("root", json!({"sessionUpdate":"agent_message","messageId":"r","content":[{"text":"Working"}]})),
            update("root", json!({"sessionUpdate":"state_update","state":"idle","stopReason":"error"}))
        ]}));
        let again = t.resend().unwrap();
        assert_eq!(
            (again.text.as_str(), again.files, again.missing),
            ("see", 1, true)
        );
        assert!(t.progressed());
        // Work that the agent started by itself has no prompt to repeat.
        t.event(&update(
            "root",
            json!({"sessionUpdate":"state_update","state":"running"}),
        ));
        end(&mut t, "error");
        assert!(t.resend().is_none() && t.progressed());
    }

    #[test]
    fn retries_name_the_provider_and_not_its_route() {
        let mut t = session();
        for (status, attempts) in [("stopped", 3), ("stopped", 1), ("succeeded", 2)] {
            t.event(&update("root",json!({"sessionUpdate":"notice","description":"Overloaded.","_meta":{"kit/providerRetry":
                {"status":status,"route":"open_ai_responses","attempts":attempts}}})));
        }
        let bodies: Vec<_> = t.turns[0].tools.iter().map(|t| t.body.as_str()).collect();
        assert_eq!(
            bodies,
            [
                "Overloaded.\nTried OpenAI 3 times.",
                "Overloaded.\nTried OpenAI once.",
                "Overloaded.\nReached OpenAI on attempt 2."
            ]
        );
    }
}
