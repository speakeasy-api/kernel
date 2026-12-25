//! Messages and draft attachments that have not reached an agent. The catalog is
//! rewritten on every keystroke, so these larger payloads have their own file.
//!
//! A message leaves this store before it is handed to the agent, and everything
//! loaded from it is held until the user chooses. A restart can therefore never
//! send a message by itself or send it twice.
use super::*;
use editor::DraftFiles;
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs::File,
    ops::{Deref, DerefMut},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

pub(super) type Message = (String, Vec<Value>);

// In the metadata of a block, so that it is saved with the message and every
// version can still read it. It never goes to an agent.
const DOUBT: &str = "kernel/maybeDelivered";

/// The connection ended before the agent confirmed this message. Only the user
/// can tell whether to send it again.
pub(super) fn doubt(mut message: Message) -> Message {
    if let Some(block) = message.1.first_mut() {
        block["_meta"][DOUBT] = json!(true);
    }
    message
}
pub(super) fn doubted(blocks: &[Value]) -> bool {
    blocks.iter().any(|b| b["_meta"][DOUBT] == true)
}
/// The user decided about it.
pub(super) fn settle(blocks: &mut [Value]) {
    for block in blocks.iter_mut().filter(|b| b["_meta"][DOUBT] == true) {
        let meta = block["_meta"].as_object_mut().unwrap();
        meta.remove(DOUBT);
        if meta.is_empty() {
            block.as_object_mut().unwrap().remove("_meta");
        }
    }
}

// Between messages that go out as one. Without the empty lines, Markdown turns
// the line above the dashes into a heading.
const SEPARATOR: &str = "\n\n---\n\n";

const FILE: &str = "unsent.sqlite";
const LOCK: &str = "unsent.lock";
// The new-session form in place of a session key.
const FORM: &str = "";

// Comparing payloads to detect changes would touch megabytes twice a second.
#[derive(Default)]
pub(super) struct Queue {
    items: VecDeque<Message>,
    /// How many messages at the end wait for the turn to end. The ones before
    /// them go out as soon as the agent can take them.
    later: usize,
    revision: u64,
}
impl Queue {
    pub(super) fn take_batch(&mut self) -> Option<Message> {
        self.later = 0;
        self.take_now()
    }
    /// Everything that may join a running turn, as one message.
    pub(super) fn take_now(&mut self) -> Option<Message> {
        let count = self.now();
        if count == 0 {
            return None;
        }
        let mut messages = self.drain(..count);
        let (mut text, mut blocks) = messages.next()?;
        for (next, content) in messages {
            text.push_str(SEPARATOR);
            text.push_str(&next);
            // Agents and transcripts join text blocks without a space.
            blocks.push(json!({"type":"text", "text":SEPARATOR}));
            blocks.extend(content);
        }
        Some((text, blocks))
    }
    /// How many do not wait for the end of the turn.
    pub(super) fn now(&self) -> usize {
        self.items.len().saturating_sub(self.later)
    }
    pub(super) fn push_now(&mut self, message: Message) {
        let place = self.now();
        self.insert(place, message);
    }
    /// Put a message back among those for now. Returns where it went.
    pub(super) fn put_now(&mut self, place: usize, message: Message) -> usize {
        let place = place.min(self.now());
        self.insert(place, message);
        place
    }
    pub(super) fn push_later(&mut self, message: Message) {
        self.push_back(message);
        self.later += 1;
    }
    pub(super) fn take_at(&mut self, index: usize) -> Option<Message> {
        if index >= self.now() {
            self.later = self.later.saturating_sub(1);
        }
        self.remove(index)
    }
    /// Move a message ahead of the one before it, if both wait for the same thing.
    pub(super) fn move_up(&mut self, index: usize) {
        if self.moves_up(index) {
            self.swap(index - 1, index);
        }
    }
    pub(super) fn moves_up(&self, index: usize) -> bool {
        index > 0 && index != self.now() && index < self.items.len()
    }

    fn stamp(&self) -> u64 {
        if self.items.is_empty() {
            0
        } else {
            self.revision
        }
    }
}
impl Deref for Queue {
    type Target = VecDeque<Message>;
    fn deref(&self) -> &Self::Target {
        &self.items
    }
}
impl DerefMut for Queue {
    fn deref_mut(&mut self) -> &mut Self::Target {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.revision = NEXT.fetch_add(1, Ordering::Relaxed);
        &mut self.items
    }
}
impl IntoIterator for Queue {
    type Item = Message;
    type IntoIter = std::collections::vec_deque::IntoIter<Message>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Messages,
    Draft,
    /// What an earlier version kept from its start form.
    Task,
    /// Questions that are partly filled in.
    Answers,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Messages => "messages",
            Kind::Draft => "draft",
            Kind::Task => "task",
            Kind::Answers => "answers",
        }
    }
}

struct Change {
    session: String,
    kind: Kind,
    data: Option<Value>,
}

fn pack<'a>(messages: impl Iterator<Item = &'a Message>) -> Value {
    Value::Array(
        messages
            .map(|(text, blocks)| json!({"text":text,"blocks":blocks}))
            .collect(),
    )
}
fn unpack(data: Value) -> Option<Vec<Message>> {
    let Value::Array(rows) = data else {
        return None;
    };
    rows.into_iter()
        .map(|mut row| {
            let Value::Array(blocks) = row["blocks"].take() else {
                return None;
            };
            Some((row["text"].as_str()?.to_owned(), blocks))
        })
        .collect()
}

#[derive(Default)]
struct Loaded {
    messages: Vec<(String, Vec<Message>)>,
    drafts: Vec<(String, DraftFiles)>,
    task: String,
    answers: Vec<(String, Partials)>,
}

struct Store {
    db: Mutex<Connection>,
    // Two windows restoring the same message could each send it.
    _lock: File,
}
impl Store {
    /// `None` means another running copy of Kernel owns the file.
    fn open(root: &Path) -> Result<Option<(Self, Loaded)>, String> {
        std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let lock = options.open(root.join(LOCK)).map_err(|e| e.to_string())?;
        match lock.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => return Err(e.to_string()),
        }
        let path = root.join(FILE);
        // SQLite gives its journal the same permissions as the database.
        options.open(&path).map_err(|e| e.to_string())?;
        let (db, loaded) = Self::read(&path).map_err(|e| e.to_string())?;
        Ok(Some((
            Self {
                db: Mutex::new(db),
                _lock: lock,
            },
            loaded,
        )))
    }
    fn read(path: &Path) -> rusqlite::Result<(Connection, Loaded)> {
        let db = Connection::open(path)?;
        // Return the space used by attachments once their message has gone.
        db.execute_batch(
            "PRAGMA auto_vacuum=FULL;
            CREATE TABLE IF NOT EXISTS unsent(session TEXT NOT NULL, kind TEXT NOT NULL,
                data TEXT NOT NULL, PRIMARY KEY(session,kind))",
        )?;
        let mut loaded = Loaded::default();
        {
            let mut query = db.prepare("SELECT session,kind,data FROM unsent")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let session: String = row.get(0)?;
                let kind: String = row.get(1)?;
                let data: String = row.get(2)?;
                if kind == Kind::Messages.name() {
                    if let Some(messages) = serde_json::from_str(&data).ok().and_then(unpack) {
                        loaded.messages.push((session, messages));
                    }
                } else if kind == Kind::Task.name() {
                    loaded.task = serde_json::from_str(&data).unwrap_or_default();
                } else if kind == Kind::Answers.name() {
                    let text: String = serde_json::from_str(&data).unwrap_or_default();
                    if let Ok(answers) = serde_json::from_str(&text) {
                        loaded.answers.push((session, answers));
                    }
                } else if let Ok(files) = serde_json::from_str(&data) {
                    loaded.drafts.push((session, files));
                }
            }
        }
        Ok((db, loaded))
    }
    fn write(&self, changes: &[Change]) -> Result<(), String> {
        let mut db = self.db.lock().map_err(|e| e.to_string())?;
        let write = |db: &mut Connection| -> rusqlite::Result<()> {
            let tx = db.transaction()?;
            for change in changes {
                let kind = change.kind.name();
                match &change.data {
                    Some(data) => tx.execute(
                        "INSERT OR REPLACE INTO unsent VALUES (?,?,?)",
                        [&change.session, kind, &data.to_string()],
                    )?,
                    None => tx.execute(
                        "DELETE FROM unsent WHERE session=? AND kind=?",
                        [&change.session, kind],
                    )?,
                };
            }
            tx.commit()
        };
        write(&mut db).map_err(|e| e.to_string())
    }
}

/// By request, what is filled in so far.
type Partials = BTreeMap<String, Value>;

type Stamp = (u64, u64);
// The stored row differs from memory, whatever memory holds.
const STALE: Stamp = (u64::MAX, u64::MAX);

#[derive(Default)]
pub(super) struct Unsent {
    store: Option<Arc<Store>>,
    broken: bool,
    /// Never sent without an explicit choice.
    held: HashMap<String, Queue>,
    /// Attachments for composers that are not mounted.
    drafts: HashMap<String, DraftFiles>,
    /// Kept until the question is answered or withdrawn. The flag marks a change.
    answers: HashMap<String, (Partials, bool)>,
    saved: HashMap<(String, Kind), Stamp>,
    /// Text from the start form of an earlier version. The next blank session
    /// takes it over as its draft.
    pub(super) leftover: String,
    /// The stored copy of it. `None` when that is not known.
    task: Option<String>,
    failed: HashSet<String>,
    retry: Option<Instant>,
}

impl Unsent {
    pub(super) fn held(&self, key: &str) -> Option<&Queue> {
        self.held.get(key).filter(|q| !q.is_empty())
    }
    pub(super) fn count(&self, key: &str) -> usize {
        self.held.get(key).map_or(0, |q| q.len())
    }
    /// Unsent work keeps its catalog entry alive when a machine drops the session.
    pub(super) fn keeps(&self, key: &str) -> bool {
        self.held(key).is_some() || self.drafts.contains_key(key)
    }
    pub(super) fn hold(&mut self, key: &str, messages: impl IntoIterator<Item = Message>) {
        let mut messages = messages.into_iter().peekable();
        if messages.peek().is_some() {
            self.held.entry(key.into()).or_default().extend(messages);
        }
    }
    pub(super) fn insert(&mut self, key: &str, index: usize, message: Message) {
        let queue = self.held.entry(key.into()).or_default();
        let index = index.min(queue.len());
        queue.insert(index, message);
    }
    /// Rows can change under a click. Only take the message the user saw.
    pub(super) fn take(&mut self, key: &str, index: usize, text: &str) -> Option<Message> {
        let queue = self.held.get_mut(key)?;
        if queue.get(index).is_none_or(|m| m.0 != text) {
            return None;
        }
        queue.remove(index)
    }
    pub(super) fn take_all(&mut self, key: &str) -> Queue {
        self.held.remove(key).unwrap_or_default()
    }

    pub(super) fn partial(&self, key: &str, request: &str) -> Option<&Value> {
        self.answers.get(key)?.0.get(request)
    }
    pub(super) fn keep_partial(&mut self, key: &str, request: &str, value: Value) {
        let (answers, changed) = self.answers.entry(key.into()).or_default();
        *changed |= answers.get(request) != Some(&value);
        answers.insert(request.into(), value);
    }
    /// Forget the questions that this connected session no longer asks.
    fn drop_partials(&mut self, key: &str, pending: &[Value]) {
        if let Some((answers, changed)) = self.answers.get_mut(key) {
            let before = answers.len();
            answers.retain(|id, _| pending.iter().any(|p| p["data"]["requestId"] == *id));
            *changed |= answers.len() != before;
        }
    }

    pub(super) fn retry_now(&mut self) {
        self.retry = None;
    }

    pub(super) fn saves(&self, key: &str) -> bool {
        self.store.is_some() && !self.failed.contains(key)
    }

    /// Messages that would disappear if Kernel quit now.
    pub(super) fn unsaved(&self, sessions: &HashMap<String, Session>) -> usize {
        self.held
            .iter()
            .map(|(key, q)| (key, q.len()))
            .chain(sessions.iter().map(|(key, s)| (key, s.queued.len())))
            .filter(|(key, _)| !self.saves(key))
            .map(|(_, n)| n)
            .sum()
    }

    fn adopt(&mut self, loaded: Loaded) {
        self.leftover.clone_from(&loaded.task);
        self.task = Some(loaded.task);
        for (key, messages) in loaded.messages {
            // Messages held since launch follow the ones from last time.
            let recent = self.take_all(&key);
            let mut queue = Queue::default();
            queue.extend(messages);
            let stamp = if recent.is_empty() {
                (queue.stamp(), 0)
            } else {
                queue.extend(recent);
                STALE
            };
            self.saved.insert((key.clone(), Kind::Messages), stamp);
            self.held.insert(key, queue);
        }
        for (key, answers) in loaded.answers {
            self.saved.insert((key.clone(), Kind::Answers), (1, 0));
            self.answers.entry(key).or_insert((answers, false));
        }
        for (key, files) in loaded.drafts {
            self.saved
                .insert((key.clone(), Kind::Draft), (files.stamp(), 0));
            self.drafts.entry(key).or_insert(files);
        }
    }

    fn draft_changed(&self, key: &str, stamp: u64) -> bool {
        let saved = self.saved.get(&(key.to_owned(), Kind::Draft));
        saved.copied().unwrap_or_default() != (stamp, 0)
    }

    fn mark(&mut self, session: &str, kind: Kind, stamp: Stamp) {
        let id = (session.to_owned(), kind);
        if stamp == (0, 0) {
            self.saved.remove(&id);
        } else {
            self.saved.insert(id, stamp);
        }
    }

    // Produce only what changed since the last save. `composers` holds the
    // changed attachments of mounted composers.
    fn changes(
        &mut self,
        known: impl Fn(&str) -> bool,
        sessions: &HashMap<String, Session>,
        composers: Vec<(String, DraftFiles)>,
        task: &str,
    ) -> Vec<Change> {
        let mut changes = Vec::new();
        if self.task.as_deref() != Some(task) {
            self.task = Some(task.to_owned());
            changes.push(Change {
                session: FORM.into(),
                kind: Kind::Task,
                data: (!task.is_empty()).then(|| json!(task)),
            });
        }
        // The user deleted these sessions, or they never started.
        self.held
            .retain(|key, queue| known(key) && !queue.is_empty());
        self.drafts.retain(|key, _| known(key));
        self.answers.retain(|key, _| known(key));
        self.failed.retain(|key| known(key));
        self.saved.retain(|(session, kind), _| {
            let keep = known(session);
            if !keep {
                changes.push(Change {
                    session: session.clone(),
                    kind: *kind,
                    data: None,
                });
            }
            keep
        });
        let empty = Queue::default();
        let keys: HashSet<String> = sessions
            .iter()
            .filter(|(key, s)| !s.queued.is_empty() && known(key))
            .map(|(key, _)| key)
            .chain(self.held.keys())
            .chain(
                self.saved
                    .keys()
                    .filter(|(_, kind)| *kind == Kind::Messages)
                    .map(|(key, _)| key),
            )
            .cloned()
            .collect();
        for session in keys {
            let held = self.held.get(&session).unwrap_or(&empty);
            let queued = sessions.get(&session).map_or(&empty, |s| &s.queued);
            let stamp = (held.stamp(), queued.stamp());
            let saved = self.saved.get(&(session.clone(), Kind::Messages));
            if saved.copied().unwrap_or_default() == stamp {
                continue;
            }
            let data = (stamp != (0, 0)).then(|| pack(held.iter().chain(queued.iter())));
            self.mark(&session, Kind::Messages, stamp);
            changes.push(Change {
                session,
                kind: Kind::Messages,
                data,
            });
        }
        let mut answered = Vec::new();
        self.answers.retain(|session, (answers, changed)| {
            let stored = self.saved.get(&(session.clone(), Kind::Answers));
            if std::mem::take(changed) || stored == Some(&STALE) {
                // Text inside text. Versions that do not know this kind would
                // otherwise read an object as an empty draft.
                let data = (!answers.is_empty()).then(|| json!(json!(answers).to_string()));
                answered.push((session.clone(), data));
            }
            !answers.is_empty()
        });
        for (session, data) in answered {
            self.mark(&session, Kind::Answers, (u64::from(data.is_some()), 0));
            changes.push(Change {
                session,
                kind: Kind::Answers,
                data,
            });
        }
        let stashed: Vec<_> = self
            .drafts
            .iter()
            .filter(|(key, files)| self.draft_changed(key, files.stamp()))
            .map(|(key, files)| (key.clone(), files.clone()))
            .collect();
        for (session, files) in composers.into_iter().chain(stashed) {
            let stamp = files.stamp();
            self.mark(&session, Kind::Draft, (stamp, 0));
            changes.push(Change {
                session,
                kind: Kind::Draft,
                data: (stamp != 0).then(|| json!(files)),
            });
        }
        changes
    }
}

impl Kernel {
    /// Restore what an earlier run could not send. Retried while a previous
    /// copy of Kernel is still closing.
    pub(super) fn open_unsent(&mut self, cx: &mut Context<Self>) {
        if self.unsent.store.is_some() || self.unsent.broken || self.benchmarking || !self.can_save
        {
            return;
        }
        let (store, mut loaded) = match storage_root().and_then(|root| Store::open(&root)) {
            Ok(Some(opened)) => opened,
            Ok(None) => return,
            Err(e) => {
                self.unsent.broken = true;
                self.fail(None, "Could not open your saved unsent messages.", &e);
                return;
            }
        };
        // Leave rows for unknown sessions alone. An older catalog backup may
        // have been restored, and its replacement can still refer to them.
        loaded
            .messages
            .retain(|(key, _)| self.catalog.get(key).is_some());
        loaded
            .drafts
            .retain(|(key, _)| self.catalog.get(key).is_some());
        loaded
            .answers
            .retain(|(key, _)| self.catalog.get(key).is_some());
        let restored: Vec<_> = loaded
            .messages
            .iter()
            .map(|(key, messages)| (key.clone(), messages.len()))
            .collect();
        for (key, messages) in &loaded.messages {
            // A first message never reached its agent, so the session has no
            // name yet. Name it now or the sidebar would leave it out.
            if let Some(entry) = self.catalog.get_mut(key).filter(|e| e.workspace_draft)
                && let Some((text, _)) = messages.first()
            {
                entry.workspace_draft = false;
                if entry.title.trim().is_empty() {
                    entry.title = sessions::prompt_title(text);
                }
                self.dirty = true;
            }
        }
        self.unsent.adopt(loaded);
        self.unsent.store = Some(Arc::new(store));
        for key in self.sessions.keys().cloned().collect::<Vec<_>>() {
            self.restore_draft_files(&key, cx);
        }
        self.unsent_notice(&restored);
        cx.notify();
    }

    pub(super) fn restore_draft_files(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(views) = self.sessions.get(key).and_then(|s| s.views.as_ref())
            && let Some(files) = self.unsent.drafts.remove(key)
        {
            views
                .editor
                .update(cx, |ed, cx| ed.restore_files(files, cx));
        }
    }

    /// Keep attachments when the composer that owns them goes away.
    pub(super) fn stash_draft_files(&mut self, key: &str, cx: &App) {
        if let Some(views) = self.sessions.get(key).and_then(|s| s.views.as_ref()) {
            let files = views.editor.read(cx).draft_files();
            if files.stamp() != 0 {
                self.unsent.drafts.insert(key.into(), files);
            }
        }
    }

    pub(super) fn save_unsent(&mut self, cx: &App) {
        let (Some(store), Some(service)) = (self.unsent.store.clone(), &self.service) else {
            return;
        };
        if self.unsent.retry.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let preview = self.branches.preview_source();
        let mut composers = Vec::new();
        for (key, session) in &self.sessions {
            // Rewinding swaps in a temporary composer. The real draft is untouched.
            let Some(views) = session
                .views
                .as_ref()
                .filter(|_| preview != Some(key.as_str()))
            else {
                continue;
            };
            let editor = views.editor.read(cx);
            if self.unsent.draft_changed(key, editor.draft_stamp())
                && let Some(entry) = self.catalog.get_mut(key)
            {
                let files = editor.draft_files();
                entry.draft_files = files.count();
                self.dirty = true;
                composers.push((key.clone(), files));
            }
        }
        for (key, session) in &self.sessions {
            if session.connected() {
                self.unsent.drop_partials(key, &session.state.pending);
            }
        }
        let catalog = &self.catalog;
        let task = self.unsent.leftover.clone();
        let changes = self.unsent.changes(
            |key| key == FORM || catalog.get(key).is_some(),
            &self.sessions,
            composers,
            &task,
        );
        if changes.is_empty() {
            return;
        }
        let ids: Vec<_> = changes
            .iter()
            .map(|c| (c.session.clone(), c.kind))
            .collect();
        // The worker runs jobs in order, so a message leaves the file before the
        // request that sends it starts.
        service.write(
            Box::new(move || store.write(&changes)),
            Box::new(move |app, result, _, _| match result {
                Ok(_) => {
                    for (key, _) in &ids {
                        app.unsent.failed.remove(key);
                    }
                }
                Err(e) => {
                    app.unsent.retry = Some(Instant::now() + Duration::from_secs(10));
                    for (key, kind) in ids {
                        if kind == Kind::Task {
                            app.unsent.task = None;
                            if app.unsent.failed.insert(key) {
                                app.fail(None, "Could not save the task you typed.", &e);
                            }
                            continue;
                        }
                        app.unsent.saved.insert((key.clone(), kind), STALE);
                        if kind == Kind::Answers {
                            // Nothing marks a removal that did not reach the file.
                            app.unsent.answers.entry(key.clone()).or_default().1 = true;
                        }
                        if app.unsent.failed.insert(key.clone()) {
                            app.fail(Some(&key), "Could not save your unsent messages.", &e);
                        }
                    }
                }
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // GPUI's glob would shadow the standard attribute.
    use ::core::prelude::v1::test;

    fn message(text: &str) -> Message {
        (text.into(), vec![json!({"type":"text","text":text})])
    }
    #[test]
    fn messages_for_later_stay_behind_the_ones_for_now() {
        let say = |text: &str| (text.to_owned(), vec![json!({"type":"text","text":text})]);
        let mut queue = super::Queue::default();
        queue.push_later(say("later one"));
        queue.push_now(say("now one"));
        queue.push_later(say("later two"));
        queue.push_now(say("now two"));
        let texts = |q: &super::Queue| q.iter().map(|m| m.0.clone()).collect::<Vec<_>>();
        assert_eq!(
            texts(&queue),
            ["now one", "now two", "later one", "later two"]
        );
        // Nothing moves into the other group.
        assert!(!queue.moves_up(0) && !queue.moves_up(2) && !queue.moves_up(4));
        queue.move_up(3);
        queue.move_up(2);
        assert_eq!(
            texts(&queue),
            ["now one", "now two", "later two", "later one"]
        );
        assert_eq!(queue.take_now().unwrap().0, "now one\n\n---\n\nnow two");
        assert!(queue.take_now().is_none());
        assert_eq!(queue.take_at(0).unwrap().0, "later two");
        assert_eq!((queue.len(), queue.now()), (1, 0));
        queue.push_now(say("now"));
        // At the end of the turn everything goes, as one message.
        assert_eq!(queue.take_batch().unwrap().0, "now\n\n---\n\nlater one");
        queue.push_now(say("next"));
        assert_eq!(queue.now(), 1);
    }

    #[test]
    fn one_batch_drains_all_follow_ups_in_order_with_attachments() {
        let mut queue = Queue::default();
        let mut second = message("second");
        second.1.push(json!({"type":"image","data":"abc"}));
        let messages = [message("first"), second, message("third")];
        queue.extend(messages.clone());

        let (text, blocks) = queue.take_batch().unwrap();
        assert_eq!(text, "first\n\n---\n\nsecond\n\n---\n\nthird");
        // The agent reads the blocks, so they say the same as the text.
        let joined: String = blocks.iter().filter_map(|b| b["text"].as_str()).collect();
        assert_eq!(joined, text);
        let [first, second, third] = messages.map(|m| m.1);
        assert_eq!(blocks[..1], first);
        assert_eq!(blocks[2..4], second);
        assert_eq!(blocks[5..], third);
        assert_eq!(queue.take_batch(), None);
    }

    fn texts(messages: &[Message]) -> Vec<&str> {
        messages.iter().map(|m| m.0.as_str()).collect()
    }
    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }
    // One run of the app, without its window.
    struct Run {
        store: Store,
        unsent: Unsent,
        sessions: HashMap<String, Session>,
        known: HashSet<String>,
        task: String,
    }
    impl Run {
        fn start(root: &Path) -> Self {
            let (store, loaded) = Store::open(root).unwrap().unwrap();
            let mut unsent = Unsent::default();
            let task = loaded.task.clone();
            unsent.adopt(loaded);
            Self {
                store,
                task,
                unsent,
                sessions: HashMap::new(),
                known: ["a", "b"].map(String::from).into(),
            }
        }
        fn queue(&mut self, key: &str, text: &str) {
            let session = self.sessions.entry(key.into()).or_default();
            session.queued.push_back(message(text));
        }
        fn save(&mut self) -> usize {
            let known = self.known.clone();
            let changes = self.unsent.changes(
                |key| known.contains(key),
                &self.sessions,
                vec![],
                &self.task,
            );
            self.store.write(&changes).unwrap();
            changes.len()
        }
        fn held(&self, key: &str) -> Vec<Message> {
            self.unsent
                .held(key)
                .map(|q| q.iter().cloned().collect())
                .unwrap_or_default()
        }
    }

    #[test]
    fn restart_holds_queued_messages_in_order_with_their_attachments() {
        let root = temp();
        let mut run = Run::start(root.path());
        run.queue("a", "first");
        run.queue("a", "second");
        let image = json!({"type":"image","data":"YQ=="});
        run.sessions.get_mut("a").unwrap().queued[1]
            .1
            .push(image.clone());
        assert_eq!(run.save(), 1);
        assert_eq!(run.save(), 0, "an unchanged queue is not rewritten");
        drop(run);

        let run = Run::start(root.path());
        assert!(
            run.sessions.is_empty(),
            "nothing is queued for automatic sending"
        );
        assert_eq!(texts(&run.held("a")), ["first", "second"]);
        assert_eq!(run.held("a")[1].1[1], image);
    }

    #[test]
    fn a_message_taken_for_sending_never_comes_back() {
        let root = temp();
        let mut run = Run::start(root.path());
        run.queue("a", "same");
        run.queue("a", "same");
        run.save();
        run.sessions.get_mut("a").unwrap().queued.pop_front();
        run.save();
        // Killed while the first copy is on its way to the agent.
        drop(run);
        let mut run = Run::start(root.path());
        assert_eq!(texts(&run.held("a")), ["same"]);
        assert!(run.unsent.take("a", 0, "other").is_none());
        assert!(run.unsent.take("a", 0, "same").is_some());
        assert!(run.unsent.take("a", 0, "same").is_none(), "a second click");
        run.save();
        drop(run);
        assert!(Run::start(root.path()).held("a").is_empty());
    }

    #[test]
    fn a_typed_task_comes_back_until_it_is_queued_or_emptied() {
        let root = temp();
        let mut run = Run::start(root.path());
        run.task = "Fix the “login” page\nand its test".into();
        assert_eq!(run.save(), 1);
        assert_eq!(run.save(), 0, "an unchanged task is not rewritten");
        drop(run);
        let mut run = Run::start(root.path());
        assert_eq!(run.task, "Fix the “login” page\nand its test");
        assert!(run.held("a").is_empty(), "it is not a message");
        assert_eq!(run.save(), 0);
        // Its session takes it over in the same write, so there is only one copy.
        let task = std::mem::take(&mut run.task);
        run.queue("a", &task);
        assert_eq!(run.save(), 2);
        drop(run);
        let mut run = Run::start(root.path());
        assert!(run.task.is_empty());
        assert_eq!(texts(&run.held("a")), [task.as_str()]);
        run.task = "x".into();
        run.save();
        run.task.clear();
        run.save();
        drop(run);
        assert!(Run::start(root.path()).task.is_empty());
    }

    #[test]
    fn a_partly_answered_question_comes_back_until_it_is_gone() {
        let root = temp();
        let mut run = Run::start(root.path());
        let filled = json!({"step":1,"values":{"notes":"use staging"}});
        run.unsent.keep_partial("a", "q", filled.clone());
        assert_eq!(run.save(), 1);
        run.unsent.keep_partial("a", "q", filled.clone());
        assert_eq!(run.save(), 0, "the same answers are not rewritten");
        drop(run);
        let mut run = Run::start(root.path());
        assert_eq!(run.unsent.partial("a", "q"), Some(&filled));
        assert!(run.held("a").is_empty() && run.unsent.drafts.is_empty());
        assert_eq!(run.save(), 0);
        // Still asked, then answered here or elsewhere.
        run.unsent
            .drop_partials("a", &[json!({"data":{"requestId":"q"}})]);
        assert_eq!(run.save(), 0);
        run.unsent.drop_partials("a", &[]);
        assert_eq!(run.save(), 1);
        drop(run);
        assert!(Run::start(root.path()).unsent.partial("a", "q").is_none());
        // Older versions take what they do not know for a draft.
        let stored = json!(json!({"q":filled}).to_string()).to_string();
        assert!(serde_json::from_str::<DraftFiles>(&stored).is_err());
    }

    #[test]
    fn repeated_restarts_do_not_duplicate_messages() {
        let root = temp();
        let mut run = Run::start(root.path());
        run.queue("a", "one");
        run.save();
        drop(run);
        for _ in 0..3 {
            let mut run = Run::start(root.path());
            assert_eq!(texts(&run.held("a")), ["one"]);
            assert_eq!(run.save(), 0);
        }
        let mut run = Run::start(root.path());
        run.queue("a", "two");
        run.save();
        drop(run);
        assert_eq!(
            texts(&Run::start(root.path()).held("a")),
            ["one", "two"],
            "held messages stay ahead of newer ones"
        );
    }

    #[test]
    fn deleting_a_session_removes_its_messages_and_leaves_others() {
        let root = temp();
        let mut run = Run::start(root.path());
        run.queue("a", "one");
        run.queue("b", "two");
        run.save();
        run.known.remove("a");
        run.save();
        drop(run);
        let run = Run::start(root.path());
        assert!(run.held("a").is_empty());
        assert_eq!(texts(&run.held("b")), ["two"]);
    }

    #[test]
    fn a_second_window_cannot_restore_the_same_messages() {
        let root = temp();
        let mut first = Run::start(root.path());
        first.queue("a", "one");
        first.save();
        assert!(Store::open(root.path()).unwrap().is_none());
        drop(first);
        // The replacement window queued something before it got the file.
        let (store, loaded) = Store::open(root.path()).unwrap().unwrap();
        let mut unsent = Unsent::default();
        unsent.hold("a", [message("two")]);
        assert_eq!(
            unsent.unsaved(&HashMap::new()),
            1,
            "no file means not saved"
        );
        unsent.adopt(loaded);
        let changes = unsent.changes(|_| true, &HashMap::new(), vec![], "");
        store.write(&changes).unwrap();
        drop(store);
        assert_eq!(texts(&Run::start(root.path()).held("a")), ["one", "two"]);
    }

    #[test]
    fn large_attachments_release_their_space_after_sending() {
        let root = temp();
        let mut run = Run::start(root.path());
        run.queue("a", "one");
        run.sessions.get_mut("a").unwrap().queued[0]
            .1
            .push(json!({"type":"image","data":"A".repeat(4 << 20)}));
        run.save();
        let size = || std::fs::metadata(root.path().join(FILE)).unwrap().len();
        assert!(size() > 4 << 20);
        run.sessions.get_mut("a").unwrap().queued.clear();
        run.save();
        assert!(size() < 1 << 20);
    }

    #[cfg(unix)]
    #[test]
    fn other_accounts_cannot_read_unsent_messages() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp();
        let _run = Run::start(root.path());
        let mode = std::fs::metadata(root.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }
}
