//! Search of what was said, for the palette. Open conversations are searched in
//! memory. For the rest, each machine reads the history its harnesses keep; see
//! `kernel_core::recall`. Nothing here is saved.
use super::*;
use kernel_core::recall::{self, Found, Outcome};
use palette::Command;
use sidebar::listed;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

/// Wait for a pause in typing before reading any files.
const PAUSE: Duration = Duration::from_millis(150);
/// Sessions per request. The next request waits for the answer to the last, so
/// new typing stops the work after at most this many.
const BATCH: usize = 24;
/// Characters of a message shown before the match.
const LEAD: usize = 24;

/// Why a conversation was not searched.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    /// Kernel can't read how this harness saves conversations.
    Harness,
    Missing,
    Offline,
    /// The other machine runs a Kernel without this search.
    Outdated,
    Failed,
}

pub(super) struct Hit {
    pub key: String,
    pub found: Found,
}

/// A message to show once its session is open.
struct Target {
    key: String,
    query: String,
    text: String,
    /// The agent sent no history to find it in.
    missed: bool,
}

#[derive(Default)]
pub(super) struct Messages {
    query: String,
    /// Answers to an earlier query are dropped.
    run: u64,
    task: Option<Task<()>>,
    /// Requests not sent yet, by machine, each with the keys it asks about.
    queue: HashMap<String, VecDeque<Vec<String>>>,
    /// Requests and scans that have not answered.
    open: usize,
    /// Machines with a request that has not answered.
    asked: BTreeSet<String>,
    searched: usize,
    /// Of those, the ones too long to search in full.
    partial: usize,
    gaps: BTreeMap<Gap, usize>,
    unreadable: BTreeSet<String>,
    /// In the order found, so rows never move under the pointer.
    pub hits: Vec<Hit>,
    target: Option<Target>,
}

/// Two characters say as much in some scripts as three do in Latin.
fn long_enough(query: &str) -> bool {
    query.chars().count() >= if query.is_ascii() { 3 } else { 2 }
}

impl Messages {
    fn restart(&mut self, query: String) {
        let (run, target) = (self.run + 1, self.target.take());
        *self = Self {
            query,
            run,
            target,
            ..Default::default()
        };
    }

    fn miss(&mut self, gap: Gap, sessions: usize) {
        if sessions > 0 {
            *self.gaps.entry(gap).or_default() += sessions;
        }
    }

    fn running(&self) -> bool {
        self.task.is_some() || self.open > 0
    }

    /// What the search covers, and what it does not.
    pub(super) fn status(&self) -> Option<String> {
        if self.query.is_empty() {
            return None;
        }
        if !long_enough(&self.query) {
            return Some("Keep typing to search messages too.".into());
        }
        if self.running() {
            return Some("Searching messages…".into());
        }
        let missed: usize = self.gaps.values().sum();
        if self.searched + missed == 0 {
            return None;
        }
        let sessions = |n: usize| format!("{n} {}", if n == 1 { "session" } else { "sessions" });
        let mut text = if missed == 0 {
            format!("Searched the messages of {}.", sessions(self.searched))
        } else {
            format!(
                "Searched the messages of {} of {}. Not searched: ",
                self.searched,
                sessions(self.searched + missed)
            )
        };
        let reasons: Vec<_> = self
            .gaps
            .iter()
            .map(|(gap, n)| match gap {
                Gap::Harness => {
                    let names: Vec<_> = self.unreadable.iter().map(String::as_str).collect();
                    format!("{n} in {}", names.join(" or "))
                }
                Gap::Missing => format!("{n} with no saved conversation"),
                Gap::Offline => format!("{n} on offline machines"),
                Gap::Outdated => format!("{n} on machines that need a newer Kernel"),
                Gap::Failed => format!("{n} that could not be read"),
            })
            .collect();
        if missed > 0 {
            text.push_str(&reasons.join(", "));
            text.push('.');
        }
        match self.partial {
            0 => {}
            1 => text.push_str(" One is very long, so only its latest part was searched."),
            n => text.push_str(&format!(
                " {n} are very long, so only their latest part was searched."
            )),
        }
        Some(text)
    }
}

/// One line of a message with the match in view, and where the match is in it.
pub(super) fn snippet(text: &str, query: &str) -> (String, Range<usize>) {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(range) = recall::pattern(query).and_then(|p| p.find(&line).map(|m| m.range())) else {
        return (line, 0..0);
    };
    let start = line[..range.start]
        .char_indices()
        .rev()
        .nth(LEAD)
        .map_or(0, |(at, _)| at);
    // Start at a word when there is one.
    let start = match line[start..range.start].find(' ') {
        Some(space) if start > 0 => start + space + 1,
        _ => start,
    };
    let mark = if start > 0 { "…" } else { "" };
    let shift = |at: usize| at - start + mark.len();
    let range = shift(range.start)..shift(range.end);
    (format!("{mark}{}", &line[start..]), range)
}

impl Kernel {
    /// Archived conversations, which only search and their own list show.
    pub(super) fn archived_rows(&self) -> Vec<&Entry> {
        let mut entries = self.catalog.visible();
        entries.retain(|e| {
            e.archived && !e.workspace_draft && !e.listed_child && self.machine_visible(&e.host)
        });
        let own = local_host(&self.mesh).or_else(|| self.mesh["local"].as_str());
        sidebar::remove_mirrors(&mut entries, own, self.active());
        entries.sort_by(|a, b| b.sort_time().cmp(a.sort_time()));
        entries
    }

    /// Follow the palette's text. An empty query also stops a running search.
    pub(super) fn search_messages(&mut self, query: &str, cx: &mut Context<Self>) {
        let query = query.trim();
        if self.messages.query == query {
            return;
        }
        let asked = std::mem::take(&mut self.messages.asked);
        self.messages.restart(query.to_owned());
        // An empty request ends the reading that the last query started.
        for host in asked {
            let args = self.messages_request(vec![]);
            self.call(&host, "session_search", args, |_, _, _, _| {});
        }
        if !long_enough(query) {
            return;
        }
        let run = self.messages.run;
        self.messages.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = this.update(cx, |app, cx| {
                if app.messages.run == run {
                    app.messages.task = None;
                    app.start_messages(cx);
                    cx.notify();
                }
            });
        }));
    }

    fn start_messages(&mut self, cx: &mut Context<Self>) {
        let Some(pattern) = recall::pattern(&self.messages.query) else {
            return;
        };
        let mut entries = self.catalog_rows();
        entries.retain(|e| listed(e));
        entries.extend(self.archived_rows());
        entries.sort_by(|a, b| b.sort_time().cmp(a.sort_time()));
        let mut loaded = Vec::new();
        let mut hosts: Vec<(String, Vec<String>)> = Vec::new();
        let mut offline = 0;
        for entry in entries {
            if entry.session_id.is_none() {
                continue;
            }
            let transcript = self
                .sessions
                .get(&entry.key)
                .map(|s| &s.state)
                .filter(|state| !state.turns.is_empty() && !state.truncated);
            if let Some(state) = transcript {
                let mut said = Vec::new();
                for turn in &state.turns {
                    said.push((true, turn.prompt.clone()));
                    if turn.parts.is_empty() {
                        said.push((false, turn.reply.clone()));
                    }
                    said.extend(turn.parts.iter().map(|part| (false, part.clone())));
                }
                loaded.push((entry.key.clone(), said));
            } else if self.foreign(&entry.host) {
                // Only what is open here can be searched.
                continue;
            } else if self.offline(entry) {
                offline += 1;
            } else {
                match hosts.iter_mut().find(|(host, _)| *host == entry.host) {
                    Some((_, keys)) => keys.push(entry.key.clone()),
                    None => hosts.push((entry.host.clone(), vec![entry.key.clone()])),
                }
            }
        }
        self.messages.miss(Gap::Offline, offline);
        if !loaded.is_empty() {
            self.messages.open += 1;
            let run = self.messages.run;
            cx.spawn(async move |this, cx| {
                let done = cx
                    .background_spawn(async move {
                        loaded
                            .into_iter()
                            .map(|(key, said)| {
                                let said = said.iter().map(|(mine, text)| (*mine, text.as_str()));
                                (key, recall::latest(said, &pattern))
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    let messages = &mut app.messages;
                    if messages.run != run {
                        return;
                    }
                    messages.open -= 1;
                    messages.searched += done.len();
                    messages.hits.extend(
                        done.into_iter()
                            .filter_map(|(key, found)| Some(Hit { key, found: found? })),
                    );
                    cx.notify();
                });
            })
            .detach();
        }
        for (host, keys) in hosts {
            let batches = keys.chunks(BATCH).map(<[_]>::to_vec).collect();
            self.messages.queue.insert(host.clone(), batches);
            self.ask_messages(host);
        }
    }

    fn messages_request(&self, sessions: Vec<Value>) -> Value {
        // Machines keep one search per window, and a later run replaces it.
        static WINDOW: std::sync::LazyLock<Uuid> = std::sync::LazyLock::new(Uuid::new_v4);
        let messages = &self.messages;
        json!({"client":*WINDOW, "run":messages.run, "query":messages.query, "sessions":sessions})
    }

    fn ask_messages(&mut self, host: String) {
        let Some(keys) = self
            .messages
            .queue
            .get_mut(&host)
            .and_then(VecDeque::pop_front)
        else {
            return;
        };
        let sessions: Vec<_> = keys
            .iter()
            .map(|key| {
                let entry = self.catalog.get(key);
                json!({
                    "executable":entry.map(|e| &e.harness["executable"]),
                    "sessionId":entry.and_then(|e| e.session_id.as_deref())
                })
            })
            .collect();
        self.messages.open += 1;
        let run = self.messages.run;
        self.messages.asked.insert(host.clone());
        let args = self.messages_request(sessions);
        self.call(
            &host.clone(),
            "session_search",
            args,
            move |app, result, _, cx| {
                if app.messages.run == run {
                    app.messages.open -= 1;
                    app.messages.asked.remove(&host);
                    app.messages_found(host, keys, result);
                    cx.notify();
                }
            },
        );
    }

    fn messages_found(&mut self, host: String, keys: Vec<String>, result: Response) {
        let outcomes = result.and_then(|value| {
            serde_json::from_value::<Vec<Outcome>>(value)
                .ok()
                .filter(|outcomes| outcomes.len() == keys.len())
                .ok_or_else(|| "Unexpected answer".into())
        });
        let outcomes = match outcomes {
            Ok(outcomes) => outcomes,
            Err(error) => {
                let gap = if error.contains("Unsupported host command") {
                    Gap::Outdated
                } else {
                    Gap::Failed
                };
                // Asking the same machine again would fail the same way.
                let rest = self.messages.queue.remove(&host).unwrap_or_default();
                let rest = rest.iter().map(Vec::len).sum::<usize>();
                self.messages.miss(gap, keys.len() + rest);
                return;
            }
        };
        for (key, outcome) in keys.into_iter().zip(outcomes) {
            match outcome {
                Outcome::Found(found) => {
                    self.messages.searched += 1;
                    self.messages.hits.push(Hit { key, found });
                }
                Outcome::Nothing => self.messages.searched += 1,
                Outcome::Partial => {
                    self.messages.searched += 1;
                    self.messages.partial += 1;
                }
                Outcome::Missing => self.messages.miss(Gap::Missing, 1),
                Outcome::Unsupported => {
                    let name = self
                        .catalog
                        .get(&key)
                        .map(|e| workspace::harness_name(&e.harness).to_owned());
                    self.messages.unreadable.extend(name);
                    self.messages.miss(Gap::Harness, 1);
                }
            }
        }
        self.ask_messages(host);
    }

    pub(super) fn message_command(&self, hit: &Hit) -> Command {
        Command::Message {
            key: hit.key.clone(),
            query: self.messages.query.clone(),
            text: hit.found.text.clone(),
        }
    }

    pub(super) fn open_message(
        &mut self,
        key: String,
        query: String,
        text: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.messages.target = Some(Target {
            key: key.clone(),
            query,
            text,
            missed: false,
        });
        self.select(&key, w, cx);
    }

    /// Go to the chosen message once its conversation has loaded.
    pub(super) fn reveal_message(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = &self.messages.target else {
            return;
        };
        if target.missed {
            return;
        }
        if self.active() != Some(target.key.as_str()) {
            self.messages.target = None;
            return;
        }
        // While disconnected, search what is still in memory, or wait.
        let Some(session) = self.session().filter(|s| !s.connecting) else {
            return;
        };
        if session.state.turns.is_empty() {
            let missed = session.connected();
            if let Some(target) = &mut self.messages.target {
                target.missed = missed;
            }
            return;
        }
        let truncated = session.state.truncated;
        let Some(timeline) = session.views.as_ref().map(|v| v.timeline.clone()) else {
            return;
        };
        if let Some(target) = self.messages.target.take() {
            let found = timeline.update(cx, |t, cx| t.reveal(&target.query, &target.text, w, cx));
            if !found && truncated {
                self.inform(
                    None,
                    "The message you opened is in an earlier part of this conversation, which wasn’t loaded.",
                );
            }
        }
    }

    /// The message that was opened, for a session whose conversation is missing.
    pub(super) fn missed_message(&self, key: &str) -> Option<String> {
        let target = self.messages.target.as_ref().filter(|t| t.key == key)?;
        Some(snippet(&target.text, &target.query).0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui_kit::{TestAppContext, component::Root};

    fn entry(key: &str, title: &str, archived: bool, host: &str) -> Entry {
        serde_json::from_value(json!({
            "key":key, "sessionId":key, "title":title, "archived":archived, "host":host,
            "savedAt":"2026-01-01T00:00:00Z",
            "harness":{"executable":"/bin/kit", "cwd":"/work/harbour", "args":[]}
        }))
        .unwrap()
    }

    #[gpui_kit::test]
    fn titles_come_first_and_late_or_unloadable_messages_are_handled(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.add_window(|w, cx| {
            let app = cx.new(|cx| Kernel::build(true, w, cx));
            app.update(cx, |app, cx| {
                app.catalog.sessions = vec![
                    entry("a", "Seat locks", false, ""),
                    entry("b", "Old seat plan", true, ""),
                    entry("c", "Tide tables", true, ""),
                    entry("d", "Ports", false, "gone"),
                ];
                app.show(Panel::Search, w, cx);
                app.search.update(cx, |s, cx| s.set_value("seat", w, cx));
                app.search_messages("seat", cx);
                app.messages.task = None;
                app.start_messages(cx);
                assert_eq!(app.messages.open, 1);
                let found = json!({"found":{"mine":true, "text":"which seat is free?", "count":1}});
                app.messages.open = 0;
                let keys: Vec<_> = ["a", "b", "c"].map(String::from).into();
                app.messages_found(
                    String::new(),
                    keys.clone(),
                    Ok(json!(["nothing", "partial", found])),
                );
                let rows = app.palette_rows(cx);
                let rows: Vec<_> = rows.iter().map(|(g, l)| (*g, l.as_str())).collect();
                assert_eq!(
                    rows,
                    [
                        ("Sessions", "Seat locks"),
                        ("Archived", "Old seat plan"),
                        ("In messages", "Tide tables"),
                    ]
                );
                // A failing machine is not asked again for the rest.
                app.messages
                    .queue
                    .insert("gone".into(), [keys.clone(), keys.clone()].into());
                app.messages_found(
                    "gone".into(),
                    keys,
                    Err("Unsupported host command: session_search".into()),
                );
                assert_eq!(app.messages.gaps[&Gap::Outdated], 9);
                assert!(app.messages.queue.get("gone").is_none());

                // The conversation can't be loaded, so say what was found.
                let hit = &app.messages.hits[0];
                let Command::Message { key, query, text } = app.message_command(hit) else {
                    panic!()
                };
                app.open_message(key, query, text, w, cx);
                assert!(app.messages.query.is_empty() && app.messages.hits.is_empty());
                let missing = |app: &Kernel| {
                    let entry = app.catalog.get("c").unwrap();
                    let missing = app.missing_history(entry, &app.sessions["c"]);
                    missing.unwrap().reason
                };
                assert!(!missing(app).contains("which seat"));
                app.sessions.get_mut("c").unwrap().connecting = false;
                app.reveal_message(w, cx);
                assert!(missing(app).contains("“which seat is free?”"));
                app.select("a", w, cx);
                assert!(app.messages.target.is_none());
            });
            Root::new(app, w, cx)
        });
    }

    #[gpui_kit::test]
    #[ignore = "prints how long the palette takes with many sessions"]
    fn measures_the_palette(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.add_window(|w, cx| {
            let app = cx.new(|cx| Kernel::build(true, w, cx));
            app.update(cx, |app, cx| {
                for i in 0..332 {
                    let title = format!("Refactor the timetable import, part {i}, and test it");
                    app.catalog
                        .sessions
                        .push(entry(&format!("s{i}"), &title, i < 261, ""));
                }
                for query in ["r", "ref", "timetable part", "zebra"] {
                    app.search.update(cx, |s, cx| s.set_value(query, w, cx));
                    let started = Instant::now();
                    for _ in 0..50 {
                        std::hint::black_box(app.palette_rows(cx));
                    }
                    eprintln!("{query}: {:?}", started.elapsed() / 50);
                }
            });
            Root::new(app, w, cx)
        });
    }

    #[test]
    fn snippets_are_one_line_with_the_match_in_view() {
        let (line, range) = snippet("Seat\n\n  lock", "seat LOCK");
        assert_eq!((line.as_str(), &line[range]), ("Seat lock", "Seat lock"));
        let text = format!("{}the wide harbour wall", "é ".repeat(80));
        let (line, range) = snippet(&text, "harbour");
        assert!(line.starts_with('…') && line.ends_with("harbour wall"));
        assert_eq!(&line[range.clone()], "harbour");
        assert!(range.start < 40, "{line}");
        assert_eq!(snippet("no match", "zebra").1, 0..0);
    }

    #[test]
    fn status_says_what_was_not_searched() {
        assert!(long_enough("abc") && !long_enough("ab") && long_enough("海港"));
        let mut messages = Messages::default();
        assert_eq!(messages.status(), None);
        messages.restart("ab".into());
        assert_eq!(
            messages.status().unwrap(),
            "Keep typing to search messages too."
        );
        messages.restart("harbour".into());
        messages.open = 1;
        assert_eq!(messages.status().unwrap(), "Searching messages…");
        messages.open = 0;
        messages.searched = 1;
        assert_eq!(
            messages.status().unwrap(),
            "Searched the messages of 1 session."
        );
        messages.unreadable.insert("Codex".into());
        messages.miss(Gap::Offline, 2);
        messages.miss(Gap::Harness, 1);
        messages.miss(Gap::Missing, 0);
        assert_eq!(
            messages.status().unwrap(),
            "Searched the messages of 1 of 4 sessions. Not searched: 1 in Codex, 2 on offline machines."
        );
        messages.partial = 1;
        let status = messages.status().unwrap();
        assert!(status.ends_with("only its latest part was searched."));
        let run = messages.run;
        messages.restart(String::new());
        assert!(messages.run > run && messages.status().is_none() && messages.gaps.is_empty());
    }
}
