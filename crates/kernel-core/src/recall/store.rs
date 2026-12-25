//! Reads the append-only JSONL that Kit and Claude Code write. Both formats are
//! private to those tools, so anything unfamiliar is skipped, never an error.
//! Most of a file is tool output: 2.5 GB held 4 MB of messages when measured.
//! Lines without a message are therefore passed over before parsing, and the
//! messages are kept until their file changes.
use super::{latest, pattern, Outcome};
use regex::bytes::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, LazyLock, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime},
};

/// Files read at once, for all searches on this machine together. Agents may be
/// working on the same disk.
const READERS: usize = 2;
/// Read from the end of a file. Its latest messages are the likely ones to be
/// looked for, and a session can grow past a gigabyte of tool output.
const FILE_BYTES: u64 = 256 * 1024 * 1024;
/// A longer line holds pasted images or tool output, and is passed over.
const LINE_BYTES: usize = 8 * 1024 * 1024;
/// Text kept from one file. Earlier messages go first.
const TEXT_BYTES: usize = 8 * 1024 * 1024;
/// A caller asks for a few sessions at a time, so it can stop between requests.
const BATCH: usize = 64;
/// Kept text beyond this is dropped and read again when it is needed.
const KEPT_BYTES: usize = 64 * 1024 * 1024;
const RESCAN: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq)]
enum Harness {
    Kit,
    Claude,
}

impl Harness {
    fn of(executable: &str) -> Option<Self> {
        let name = executable.rsplit(['/', '\\']).next()?;
        let name = name
            .rsplit_once('.')
            .filter(|(_, ext)| matches!(*ext, "exe" | "cmd" | "bat"))
            .map_or(name, |(stem, _)| stem);
        match name {
            "kit" => Some(Self::Kit),
            "claude-agent-acp" | "claude-code-acp" => Some(Self::Claude),
            _ => None,
        }
    }

    /// Where the harness keeps one folder of sessions per project.
    fn root(self, home: &Path) -> PathBuf {
        home.join(match self {
            Self::Kit => ".kit/sessions",
            Self::Claude => ".claude/projects",
        })
    }

    /// Lines that can hold a message. Quotes inside a string are escaped, so
    /// the text of a message or tool result cannot look like this.
    fn marker(self) -> &'static Regex {
        static KIT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#""kind":"(?:User|Assistant)""#).unwrap());
        static CLAUDE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#""type":"(?:user|assistant)""#).unwrap());
        match self {
            Self::Kit => &KIT,
            Self::Claude => &CLAUDE,
        }
    }

    fn messages(self, line: &[u8], out: &mut Vec<(bool, String)>) {
        match self {
            Self::Kit => {
                let Ok(KitLine { item: Some(item) }) = serde_json::from_slice(line) else {
                    return;
                };
                let mine = match item.kind.as_str() {
                    "User" => true,
                    "Assistant" => false,
                    _ => return,
                };
                let texts = item.parts.into_iter().filter_map(|part| part.text);
                out.extend(texts.map(|text| (mine, text.text)));
            }
            Self::Claude => {
                let Ok(line) = serde_json::from_slice::<ClaudeLine>(line) else {
                    return;
                };
                let mine = match line.kind.as_str() {
                    "user" => true,
                    "assistant" => false,
                    _ => return,
                };
                if line.sidechain || line.meta {
                    return;
                }
                match line.message.map(|message| message.content) {
                    Some(ClaudeContent::Text(text)) => out.push((mine, text)),
                    Some(ClaudeContent::Blocks(blocks)) => out.extend(
                        blocks
                            .into_iter()
                            .filter(|block| block.kind == "text")
                            .filter_map(|block| Some((mine, block.text?)))
                            // Added by Claude Code, not said by anyone.
                            .filter(|(_, text)| !text.starts_with("<system-reminder>")),
                    ),
                    None => {}
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct KitLine {
    #[serde(default)]
    item: Option<KitItem>,
}
#[derive(Deserialize)]
struct KitItem {
    kind: String,
    #[serde(default)]
    parts: Vec<KitPart>,
}
#[derive(Deserialize)]
struct KitPart {
    #[serde(default, rename = "Text")]
    text: Option<KitText>,
}
#[derive(Deserialize)]
struct KitText {
    text: String,
}

#[derive(Deserialize)]
struct ClaudeLine {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, rename = "isSidechain")]
    sidechain: bool,
    #[serde(default, rename = "isMeta")]
    meta: bool,
    #[serde(default)]
    message: Option<ClaudeMessage>,
}
#[derive(Deserialize)]
struct ClaudeMessage {
    content: ClaudeContent,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum ClaudeContent {
    Text(String),
    Blocks(Vec<ClaudeBlock>),
}
#[derive(Deserialize)]
struct ClaudeBlock {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
}

type Said = Vec<(bool, String)>;

#[derive(Debug, PartialEq)]
struct Read {
    messages: Said,
    /// Earlier messages, or very long ones, were left out.
    partial: bool,
}

/// Read what a file says, or nothing when `stopped` before the end. At most one
/// line is in memory at a time.
fn read(
    path: &Path,
    harness: Harness,
    limit: u64,
    line_limit: usize,
    text_limit: usize,
    stopped: &dyn Fn() -> bool,
) -> std::io::Result<Option<Read>> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(limit);
    if start > 0 {
        // One byte early, so a line that begins exactly here is not skipped.
        file.seek(SeekFrom::Start(start - 1))?;
    }
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let marker = harness.marker();
    let mut out = Read {
        messages: Vec::new(),
        partial: start > 0,
    };
    let mut line = Vec::new();
    // The rest of the current line is of no use.
    let mut skip = start > 0;
    let mut bytes = 0;
    loop {
        if stopped() {
            return Ok(None);
        }
        let chunk = reader.fill_buf()?;
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let used = end.map_or(chunk.len(), |end| end + 1);
        if !skip && line.len() + used > line_limit {
            // Only a line that could be a message is missed.
            out.partial |= marker.is_match(&line) || marker.is_match(&chunk[..used]);
            line = Vec::new();
            skip = true;
        }
        if !skip {
            line.extend_from_slice(&chunk[..used]);
        }
        reader.consume(used);
        if used > 0 && end.is_none() {
            continue;
        }
        if marker.is_match(&line) {
            let before = out.messages.len();
            harness.messages(&line, &mut out.messages);
            bytes += size(&out.messages[before..]);
            if bytes > text_limit {
                // Halve it, so a long history isn't moved for every message.
                let mut drop = 0;
                while bytes > text_limit / 2 && drop < out.messages.len() {
                    bytes -= out.messages[drop].1.len();
                    drop += 1;
                }
                out.messages.drain(..drop);
                out.partial = true;
            }
        }
        if used == 0 {
            return Ok(Some(out));
        }
        line.clear();
        skip = false;
    }
}

fn size(messages: &[(bool, String)]) -> usize {
    messages.iter().map(|(_, text)| text.len()).sum()
}

/// Let agents and the window go first for processor time and the disk. Applies
/// to the calling thread, which must end with the search.
fn yield_to_others() {
    #[cfg(target_vendor = "apple")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(target_os = "linux")]
    unsafe {
        // On Linux, a process ID of zero means this thread.
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

struct Kept {
    // The file these messages came from, as it was then.
    stamp: (u64, Option<SystemTime>),
    read: Arc<Read>,
    bytes: usize,
}

struct Library {
    home: PathBuf,
    // Session files by harness root and session ID, and when they were listed.
    files: Mutex<HashMap<PathBuf, (Instant, HashMap<String, PathBuf>)>>,
    kept: Mutex<HashMap<PathBuf, Kept>>,
}

impl Library {
    fn new(home: PathBuf) -> Self {
        Self {
            home,
            files: Mutex::default(),
            kept: Mutex::default(),
        }
    }

    /// The folder names are private to the harness, so look in all of them.
    fn locate(&self, harness: Harness, id: &str) -> Option<PathBuf> {
        let root = harness.root(&self.home);
        let mut files = self.files.lock().unwrap();
        if let Some((listed, found)) = files.get(&root) {
            let path = found.get(id).filter(|path| path.is_file());
            if path.is_some() || listed.elapsed() < RESCAN {
                return path.cloned();
            }
        }
        let mut found = HashMap::new();
        let mut list = |dir: &Path| {
            let mut folders = Vec::new();
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "jsonl") {
                    if let Some(id) = path.file_stem().and_then(|name| name.to_str()) {
                        found.insert(id.to_owned(), path);
                    }
                } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.push(path);
                }
            }
            folders
        };
        for folder in list(&root) {
            list(&folder);
        }
        let path = found.get(id).cloned();
        files.insert(root, (Instant::now(), found));
        path
    }

    fn messages(
        &self,
        path: &Path,
        harness: Harness,
        stopped: &dyn Fn() -> bool,
    ) -> Option<Arc<Read>> {
        let meta = path.metadata().ok()?;
        let now = (meta.len(), meta.modified().ok());
        if let Some(kept) = self.kept.lock().unwrap().get(path) {
            if kept.stamp == now {
                return Some(kept.read.clone());
            }
        }
        let read = read(path, harness, FILE_BYTES, LINE_BYTES, TEXT_BYTES, stopped);
        let read = Arc::new(read.ok()??);
        let bytes = size(&read.messages);
        let mut kept = self.kept.lock().unwrap();
        // A deleted session must not stay readable here either.
        kept.retain(|path, _| path.is_file());
        if kept.values().map(|kept| kept.bytes).sum::<usize>() + bytes > KEPT_BYTES {
            kept.clear();
        }
        kept.insert(
            path.to_owned(),
            Kept {
                stamp: now,
                read: read.clone(),
                bytes,
            },
        );
        Some(read)
    }

    fn one(&self, session: &Value, pattern: &regex::Regex, stopped: &dyn Fn() -> bool) -> Outcome {
        let Some(harness) = session["executable"].as_str().and_then(Harness::of) else {
            return Outcome::Unsupported;
        };
        let read = session["sessionId"]
            .as_str()
            .and_then(|id| self.locate(harness, id))
            .and_then(|path| self.messages(&path, harness, stopped));
        let Some(read) = read else {
            return Outcome::Missing;
        };
        let messages = read.messages.iter();
        match latest(messages.map(|(mine, text)| (*mine, text.as_str())), pattern) {
            Some(found) => Outcome::Found(found),
            None if read.partial => Outcome::Partial,
            None => Outcome::Nothing,
        }
    }

    /// One outcome per session, in the order asked.
    fn search(
        &self,
        query: &str,
        sessions: &[Value],
        stopped: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<Outcome>, String> {
        let pattern = pattern(query).ok_or("Type something to search for.")?;
        if sessions.len() > BATCH {
            return Err("Too many sessions in one search.".into());
        }
        let next = AtomicUsize::new(0);
        let results = Mutex::new(vec![Outcome::Missing; sessions.len()]);
        std::thread::scope(|scope| {
            for _ in 0..READERS.min(sessions.len()) {
                scope.spawn(|| {
                    yield_to_others();
                    while !stopped() {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(session) = sessions.get(i) else {
                            break;
                        };
                        let outcome = self.one(session, &pattern, stopped);
                        results.lock().unwrap()[i] = outcome;
                    }
                });
            }
        });
        if stopped() {
            return Err(STOPPED.into());
        }
        Ok(results.into_inner().unwrap())
    }
}

const STOPPED: &str = "A newer search replaced this one.";

/// The running search of each window. A newer one, or a request to stop, ends
/// it in the middle of a file.
#[derive(Default)]
struct Turns(Mutex<HashMap<String, (u64, Arc<AtomicBool>)>>);

impl Turns {
    /// None when a newer search has already been asked for.
    fn begin(&self, client: &str, run: u64) -> Option<Arc<AtomicBool>> {
        let mut turns = self.0.lock().unwrap();
        if turns.len() >= 64 && !turns.contains_key(client) {
            // Forget windows that are gone. Searches that still run finish.
            turns.retain(|_, (_, stop)| Arc::strong_count(stop) > 1);
        }
        match turns.get(client) {
            Some((latest, _)) if *latest > run => return None,
            // One run asks in several requests.
            Some((latest, stop)) if *latest == run => return Some(stop.clone()),
            Some((_, stop)) => stop.store(true, Ordering::Relaxed),
            None => {}
        }
        let stop = Arc::new(AtomicBool::new(false));
        turns.insert(client.to_owned(), (run, stop.clone()));
        Some(stop)
    }
}

/// Search the named sessions. Without any, only stop the client's last search.
pub(crate) async fn search(args: Value) -> Result<Value, String> {
    static LIBRARY: OnceLock<Library> = OnceLock::new();
    static TURNS: LazyLock<Turns> = LazyLock::new(Turns::default);
    // Every window on every paired machine waits in one line.
    static LINE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let client = args["client"].as_str().unwrap_or_default();
    let run = args["run"].as_u64().unwrap_or_default();
    let stop = TURNS.begin(client, run).ok_or(STOPPED)?;
    if args["sessions"].as_array().is_some_and(Vec::is_empty) {
        return Ok(json!([]));
    }
    let _place = LINE.acquire().await.map_err(|e| e.to_string())?;
    let home = std::env::home_dir().ok_or("Missing home directory")?;
    let library = LIBRARY.get_or_init(|| Library::new(home));
    tokio::task::spawn_blocking(move || {
        let query = args["query"].as_str().ok_or("Missing search text")?;
        let sessions = args["sessions"].as_array().ok_or("Missing sessions")?;
        let stopped = || stop.load(Ordering::Relaxed);
        Ok(json!(library.search(query, sessions, &stopped)?))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, lines: &[Value]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(path, text).unwrap();
    }

    fn kit(id: &str) -> Value {
        json!({"executable":"/opt/bin/kit", "sessionId":id})
    }

    #[test]
    fn finds_what_was_said_but_not_tool_output_or_unnamed_sessions() {
        let home = tempfile::tempdir().unwrap();
        let sessions = home.path().join(".kit/sessions");
        let item = |kind: &str, part: Value| json!({"schema_version":8, "item":{"id":null, "kind":kind, "parts":[part]}});
        write(
            &sessions.join("w-1/s-1.jsonl"),
            &[
                item("System", json!({"Text":{"text":"harbour rules"}})),
                item("User", json!({"Text":{"text":"Where is the harbour?"}})),
                item("Assistant", json!({"Reasoning":{"summary":"harbour"}})),
                item(
                    "Tool",
                    json!({"ToolResult":{"output":"harbour \"kind\":\"User\""}}),
                ),
                item(
                    "Assistant",
                    json!({"Text":{"text":"The harbour is north."}}),
                ),
                json!({"schema_version":8, "model":"m"}),
            ],
        );
        write(
            &sessions.join("s-2.jsonl"),
            &[item("User", json!({"Text":{"text":"harbour"}}))],
        );
        fs::write(
            sessions.join("w-1/s-3.jsonl"),
            "not json \"kind\":\"User\"\n{",
        )
        .unwrap();
        let library = Library::new(home.path().to_owned());
        let asked = [
            kit("s-1"),
            kit("s-3"),
            kit("../../secret"),
            kit("s-2"),
            json!({"executable":"/bin/agy", "sessionId":"s-1"}),
        ];
        let found = library.search("HARBOUR", &asked, &|| false).unwrap();
        let Outcome::Found(first) = &found[0] else {
            panic!("{found:?}")
        };
        assert_eq!((first.mine, first.count), (false, 2));
        assert_eq!(first.text, "The harbour is north.");
        assert_eq!(found[1..3], [Outcome::Nothing, Outcome::Missing]);
        assert!(matches!(&found[3], Outcome::Found(f) if f.mine));
        assert_eq!(found[4], Outcome::Unsupported);
        assert!(library.search(" ", &asked, &|| false).is_err());
        assert!(library
            .search("a", &vec![kit("s"); BATCH + 1], &|| false)
            .is_err());
        // The wire form that the window reads back.
        let wire = json!(found);
        assert_eq!(serde_json::from_value::<Vec<Outcome>>(wire).unwrap(), found);
    }

    #[test]
    fn follows_edits_and_forgets_deleted_sessions() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".claude/projects/-work/c-1.jsonl");
        let said = |kind: &str, content: Value| json!({"type":kind, "message":{"role":kind, "content":content}});
        let mut lines = vec![
            said("user", json!("Rename the ferry")),
            said(
                "user",
                json!([{"type":"tool_result", "content":"ferry output"}]),
            ),
            json!({"type":"user", "isMeta":true, "message":{"content":"ferry meta"}}),
            json!({"type":"assistant", "isSidechain":true, "message":{"content":"ferry child"}}),
            json!({"type":"last-prompt", "lastPrompt":"ferry"}),
        ];
        write(&path, &lines);
        let library = Library::new(home.path().to_owned());
        let asked = [json!({"executable":"claude-agent-acp", "sessionId":"c-1"})];
        let count = |library: &Library| match library
            .search("ferry", &asked, &|| false)
            .unwrap()
            .remove(0)
        {
            Outcome::Found(found) => found.count,
            other => panic!("{other:?}"),
        };
        assert_eq!(count(&library), 1);
        lines.push(said(
            "assistant",
            json!([{"type":"text", "text":"Ferry renamed"}]),
        ));
        write(&path, &lines);
        assert_eq!(count(&library), 2);
        fs::remove_file(&path).unwrap();
        assert_eq!(
            library.search("ferry", &asked, &|| false).unwrap(),
            [Outcome::Missing]
        );
    }

    #[test]
    fn large_files_are_read_from_the_end_and_can_be_stopped() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("s.jsonl");
        let line = |text: &str| json!({"item":{"kind":"User", "parts":[{"Text":{"text":text}}]}});
        let texts = ["first", "second", &"long".repeat(100), "last"];
        write(&path, &texts.map(line));
        let last = line("last").to_string().len() as u64 + 1;
        let size = path.metadata().unwrap().len();
        let read = |limit, line_limit, text_limit| {
            read(&path, Harness::Kit, limit, line_limit, text_limit, &|| {
                false
            })
            .unwrap()
            .unwrap()
        };
        let texts = |read: &Read| -> Vec<String> {
            read.messages.iter().map(|(_, text)| text.clone()).collect()
        };
        let all = read(size, 4096, 4096);
        assert_eq!((all.messages.len(), all.partial), (4, false));
        // The last line exactly, then a limit that cuts the line before it.
        for limit in [last, last + 9] {
            let cut = read(limit, 4096, 4096);
            assert_eq!((texts(&cut), cut.partial), (vec!["last".into()], true));
        }
        // An overlong line is passed over without losing the next one.
        let short = read(size, 200, 4096);
        assert_eq!(texts(&short), ["first", "second", "last"]);
        assert!(short.partial);
        let few = read(size, 4096, 20);
        assert_eq!((texts(&few), few.partial), (vec!["last".into()], true));

        let checks = AtomicUsize::new(0);
        let stop = || checks.fetch_add(1, Ordering::Relaxed) > 1;
        let stopped = super::read(&path, Harness::Kit, size, 4096, 4096, &stop).unwrap();
        assert_eq!(stopped, None);
        assert_eq!(checks.into_inner(), 3);
    }

    #[test]
    fn newer_searches_stop_older_ones_of_the_same_window() {
        let turns = Turns::default();
        let first = turns.begin("a", 1).unwrap();
        let other = turns.begin("b", 1).unwrap();
        assert!(Arc::ptr_eq(&first, &turns.begin("a", 1).unwrap()));
        let second = turns.begin("a", 2).unwrap();
        assert!(first.load(Ordering::Relaxed));
        assert!(!second.load(Ordering::Relaxed) && !other.load(Ordering::Relaxed));
        assert!(turns.begin("a", 1).is_none());
        let library = Library::new(PathBuf::from("/nowhere"));
        assert!(library.search("text", &[kit("s")], &|| true).is_err());
    }

    /// KERNEL_RECALL_IDS holds one executable and session ID per line. Prints
    /// only totals, never what was said.
    #[test]
    #[ignore = "reads this machine's real sessions"]
    fn measures_real_history() {
        let ids = std::env::var("KERNEL_RECALL_IDS").unwrap();
        let sessions: Vec<_> = fs::read_to_string(ids)
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(executable, id)| json!({"executable":executable, "sessionId":id}))
            .collect();
        let library = Library::new(std::env::home_dir().unwrap());
        for pass in ["first", "second"] {
            let started = Instant::now();
            let mut slowest = Duration::ZERO;
            let mut found = Vec::new();
            for batch in sessions.chunks(24) {
                let started = Instant::now();
                found.extend(library.search("refactor", batch, &|| false).unwrap());
                slowest = slowest.max(started.elapsed());
            }
            let count = |f: fn(&Outcome) -> bool| found.iter().filter(|o| f(o)).count();
            let bytes: usize = library.kept.lock().unwrap().values().map(|k| k.bytes).sum();
            eprintln!(
                "{pass}: {} sessions in {:?}, slowest batch {slowest:?}, {} found, {} partial, {} missing, {} unsupported, {bytes} bytes kept",
                sessions.len(),
                started.elapsed(),
                count(|o| matches!(o, Outcome::Found(_))),
                count(|o| *o == Outcome::Partial),
                count(|o| *o == Outcome::Missing),
                count(|o| *o == Outcome::Unsupported),
            );
        }
    }
}
