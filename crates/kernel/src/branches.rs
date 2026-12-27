use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Branches {
    preview: Option<Preview>,
    pending: Option<Pending>,
    jump: Option<(String, usize)>,
    visited: Option<String>,
}

impl Branches {
    pub(super) fn preview_source(&self) -> Option<&str> {
        self.preview.as_ref().map(|p| p.source.as_str())
    }
}

struct Preview {
    source: String,
    cursor: String,
    message: String,
    position: usize,
    turn: usize,
    original: Views,
    revision: Option<u64>,
}

struct Pending {
    source: String,
    key: String,
    text: String,
    blocks: Vec<Value>,
    updates: u64,
    waiting: bool,
}

impl Branches {
    // Notifications can arrive on either side of the acp_connect response.
    pub(super) fn observe_update(&mut self, key: &str) {
        if let Some(p) = &mut self.pending
            && p.key == key
        {
            p.updates += 1;
        }
    }
}

fn root(entry: &Entry) -> &str {
    entry
        .branch
        .as_ref()
        .and_then(|b| b["root"].as_str())
        .or(entry.session_id.as_deref())
        .unwrap_or(&entry.key)
}

fn identity<'a>(entry: &'a Entry, id: &str) -> (&'a str, &'a str, String) {
    let exe = entry.harness["executable"].as_str().unwrap_or_default();
    let cwd = entry.harness["cwd"].as_str().unwrap_or_default();
    (&entry.network, &entry.host, format!("{exe}\n{cwd}\n{id}"))
}

fn path(entry: &Entry) -> BTreeMap<usize, u64> {
    entry
        .branch
        .as_ref()
        .and_then(|b| b["path"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|pair| Some((usize::try_from(pair[0].as_u64()?).ok()?, pair[1].as_u64()?)))
        .collect()
}

fn same_conversation(a: &Entry, b: &Entry) -> bool {
    a.network == b.network
        && a.host == b.host
        && root(a) == root(b)
        && a.harness["cwd"] == b.harness["cwd"]
        && a.harness["executable"] == b.harness["executable"]
}

fn new_branch(active: &Entry, turn: usize, entries: &[Entry]) -> Option<Value> {
    let mut choices = path(active);
    choices.retain(|at, _| *at < turn);
    let version = entries
        .iter()
        .filter(|e| same_conversation(e, active))
        .filter_map(|e| path(e).get(&turn).copied())
        .max()
        .unwrap_or(0)
        .checked_add(1)?;
    choices.insert(turn, version);
    Some(json!({"root":root(active),"path":choices.into_iter().collect::<Vec<_>>() }))
}

#[derive(Debug, PartialEq)]
struct Point<'a> {
    turn: usize,
    selected: usize,
    versions: Vec<&'a str>,
}

fn points<'a>(active: &Entry, entries: &'a [Entry]) -> Vec<Point<'a>> {
    let mut family: Vec<_> = entries
        .iter()
        .filter(|e| !e.archived && same_conversation(e, active))
        .map(|e| (e, path(e)))
        .collect();
    family.sort_by(|(a, _), (b, _)| b.saved_at.cmp(&a.saved_at));
    let turns: BTreeSet<_> = family
        .iter()
        .flat_map(|(_, choices)| choices.keys().copied())
        .collect();
    let current = path(active);
    let mut result = Vec::new();
    for turn in turns {
        let mut versions = BTreeMap::new();
        let selected = current.get(&turn).copied().unwrap_or(0);
        // Visit newest first. A later edit is reachable only through its parent choice.
        family.retain(|(entry, choices)| {
            let choice = choices.get(&turn).copied().unwrap_or(0);
            versions.entry(choice).or_insert(entry.key.as_str());
            choice == selected
        });
        if versions.len() > 1
            && let Some(index) = versions.keys().position(|v| *v == selected)
        {
            result.push(Point {
                turn,
                selected: index,
                versions: versions.into_values().collect(),
            });
        }
        if family.len() < 2 {
            break;
        }
    }
    result
}

fn families(mut entries: Vec<&Entry>) -> Vec<&Entry> {
    entries.sort_by(|a, b| b.sort_time().cmp(a.sort_time()));
    let mut seen = HashSet::new();
    entries.retain(|e| seen.insert(identity(e, root(e))));
    entries.sort_by_key(|e| !e.pinned);
    let mut parents = HashMap::new();
    for e in &entries {
        if e.harness["parentKey"].as_str().is_none() {
            parents.insert(identity(e, root(e)), *e);
            if let Some(id) = &e.session_id {
                parents.insert(identity(e, id), *e);
            }
        }
    }
    let mut positions = HashMap::new();
    let mut groups: Vec<Vec<&Entry>> = Vec::new();
    for e in entries {
        let parent = e.harness["parentKey"].as_str().and_then(|key| {
            parents
                .get(&(e.network.as_str(), e.host.as_str(), key.into()))
                .copied()
        });
        let first = parent.unwrap_or(e);
        let index = *positions.entry(&first.key).or_insert_with(|| {
            groups.push(vec![first]);
            groups.len() - 1
        });
        if parent.is_some() {
            groups[index].push(e);
        }
    }
    groups.into_iter().flatten().collect()
}

fn forkable(cursor: &Value, message: &str) -> bool {
    let anchor = &cursor["anchor"];
    anchor["type"] == "user_message"
        && anchor["position"] == "before"
        && anchor["messageId"] == message
        && cursor["capabilities"]["fork"].is_object()
}

fn ready(entry: &Entry, session: &Session) -> bool {
    session.connected()
        && !session.state.running
        && session.state.pending.is_empty()
        && session.queued.is_empty()
        && replayable(entry, session)
}

fn replayable(entry: &Entry, session: &Session) -> bool {
    let caps = &session.wire["capabilities"];
    entry.session_id.as_deref() == session.wire["sessionId"].as_str()
        && caps["session"]["resume"].is_object()
        && caps["session"]["fork"].is_object()
        && matches!(
            &caps["_meta"]["kit/fork/replay"],
            Value::Object(_) | Value::Bool(true)
        )
}

// Media labels are part of the timeline projection, not the prompt itself.
fn editable_prompt(turn: &transcript::Turn) -> (String, Vec<Value>) {
    use transcript::MediaKind;
    let mut text = turn.prompt.clone();
    let mut blocks = Vec::new();
    for media in turn.prompt_media.iter().rev() {
        let block = match &media.kind {
            MediaKind::Image(Some(uri)) | MediaKind::Audio(Some(uri)) => {
                let Some((mime, data)) = uri
                    .strip_prefix("data:")
                    .and_then(|s| s.split_once(";base64,"))
                else {
                    continue;
                };
                let kind = if matches!(media.kind, MediaKind::Audio(_)) {
                    "audio"
                } else {
                    "image"
                };
                json!({"type":kind,"mimeType":mime,"data":data})
            }
            MediaKind::File(uri) if !uri.is_empty() => {
                json!({"type":"resource_link","name":media.label,"uri":uri})
            }
            _ => continue,
        };
        if text.get(media.range.clone()).is_some() {
            text.replace_range(media.range.clone(), "");
            blocks.push(block);
        }
    }
    blocks.reverse();
    (text, blocks)
}

// A transcript may start with activity before the first user turn.
fn user_turns(state: &Transcript) -> impl Iterator<Item = usize> + '_ {
    state
        .turns
        .iter()
        .enumerate()
        .filter_map(|(i, row)| (row.message_id.is_some() || !row.prompt.is_empty()).then_some(i))
}

impl Kernel {
    pub(super) fn branch_rows<'a>(&self, mut rows: Vec<&'a Entry>) -> Vec<&'a Entry> {
        if let Some(p) = &self.branches.pending {
            rows.retain(|e| e.key != p.key);
        }
        families(rows)
    }

    pub(super) fn preview_rewind(
        &mut self,
        key: &str,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.branches.preview.is_some()
            || self.branches.pending.is_some()
            || self.active() != Some(key)
        {
            return;
        }
        let Some(session) = self.sessions.get(key).filter(|s| s.views.is_some()) else {
            return;
        };
        if self.preferences_blocked(key) || !self.current().is_some_and(|e| ready(e, session)) {
            let reason = if !self.current().is_some_and(|e| replayable(e, session)) {
                "This agent can’t rewind messages."
            } else {
                "Wait for the current work to finish, then rewind."
            };
            self.warn(Some(key), reason);
            return;
        }
        let state = &session.state;
        let Some((turn, position)) = user_turns(state)
            .enumerate()
            .find(|(_, i)| state.turns[*i].message_id.as_deref() == Some(id))
        else {
            return;
        };
        let Some(cursor) = state
            .cursors
            .iter()
            .filter(|(k, c)| !k.is_empty() && forkable(c, id))
            .map(|(k, _)| k.clone())
            .min()
        else {
            self.warn(
                Some(key),
                "The agent no longer has a rewind point for this message.",
            );
            return;
        };
        let (prompt, blocks) = editable_prompt(&state.turns[position]);
        // Keep the original views intact, including attachments, selection and undo history.
        let editor = cx.new(|cx| Editor::new(w, cx));
        editor.update(cx, |ed, cx| {
            ed.seed_history(&self.catalog.history);
            ed.sync(&session.wire, state, true, Default::default(), cx);
            ed.restore_prompt(prompt, blocks, w, cx);
        });
        let source = key.to_owned();
        cx.subscribe_in(&editor, w, move |app, _, event: &EditorEvent, w, cx| {
            if !matches!(event, EditorEvent::Draft(_))
                && app
                    .branches
                    .preview
                    .as_ref()
                    .is_some_and(|p| p.source == source)
            {
                app.edit(&source, event, w, cx);
            }
        })
        .detach();
        let timeline = Timeline::for_session(key, "", cx);
        let source = key.to_owned();
        cx.subscribe_in(&timeline, w, move |app, _, event: &TimelineEvent, w, cx| {
            if !matches!(
                event,
                TimelineEvent::Rewind(_) | TimelineEvent::Continue | TimelineEvent::Resend
            ) {
                app.timeline_event(&source, event, w, cx);
            }
        })
        .detach();
        let Some(original) = self
            .sessions
            .get_mut(key)
            .unwrap()
            .views
            .replace(Views::new(editor, timeline, cx))
        else {
            return;
        };
        self.branches.preview = Some(Preview {
            source: key.into(),
            cursor,
            message: id.into(),
            position,
            turn,
            original,
            revision: None,
        });
        self.notices.clear(key);
        self.sync(w, cx);
        self.focus(w, cx);
    }

    /// A session that goes away must keep its own composer, not the rewind's.
    pub(super) fn leave_preview(&mut self, key: &str) {
        if self.branches.preview_source() == Some(key) {
            self.restore_source();
        }
    }

    fn restore_source(&mut self) {
        if let Some(p) = self.branches.preview.take()
            && let Some(s) = self.sessions.get_mut(&p.source)
        {
            s.views = Some(p.original);
        }
    }

    pub(super) fn cancel_preview(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(p) = &self.branches.preview else {
            return false;
        };
        if self.branches.pending.is_some() {
            return true;
        }
        self.branches.jump = Some((p.source.clone(), p.turn));
        self.restore_source();
        self.sync(w, cx);
        self.focus(w, cx);
        true
    }

    pub(super) fn submit_preview(
        &mut self,
        key: &str,
        text: &str,
        blocks: &[Value],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(p) = self.branches.preview.as_ref().filter(|p| p.source == key) else {
            return false;
        };
        let Some(session) = self.sessions.get(key) else {
            return true;
        };
        if let Some(views) = &session.views {
            // Send clears the editor before emitting its event. Keep the correction on failure.
            views.editor.update(cx, |ed, cx| {
                ed.restore_prompt(text.to_owned(), blocks.to_vec(), w, cx)
            });
        }
        if self.branches.pending.is_some() {
            return true;
        }
        let Some(entry) = self.catalog.get(key) else {
            return true;
        };
        if self.preferences_blocked(key)
            || !ready(entry, session)
            || session
                .state
                .turns
                .get(p.position)
                .and_then(|t| t.message_id.as_ref())
                != Some(&p.message)
            || !session
                .state
                .cursors
                .get(&p.cursor)
                .is_some_and(|c| forkable(c, &p.message))
        {
            self.warn(
                Some(key),
                "That rewind point is no longer available. Your text is kept. Cancel and choose another message.",
            );
            cx.notify();
            return true;
        }
        let Some(branch) = new_branch(entry, p.turn, &self.catalog.sessions) else {
            self.warn(
                Some(key),
                "This message already has the maximum number of versions.",
            );
            cx.notify();
            return true;
        };
        let mut next = entry.clone();
        next.key = Uuid::new_v4().to_string();
        next.draft.clear();
        next.branch = Some(branch);
        next.saved_at = chrono::Utc::now().to_rfc3339();
        next.running = false;
        next.resume_after_crash = None;
        next.workspace_draft = false;
        let target = next.key.clone();
        self.catalog.sessions.insert(0, next);
        if self.connect(&target, json!({"rewind":p.cursor}), false) {
            // The source ID is only an argument to acp_connect.
            self.catalog.get_mut(&target).unwrap().session_id = None;
            self.branches.pending = Some(Pending {
                key: target,
                source: key.into(),
                text: text.into(),
                blocks: blocks.to_vec(),
                updates: 0,
                waiting: false,
            });
            self.notices.clear(key);
        } else {
            self.catalog.sessions.retain(|e| e.key != target);
        }
        cx.notify();
        true
    }
    fn fail_branch(&mut self, reason: String) {
        let Some(p) = self.branches.pending.take() else {
            return;
        };
        if let Some(e) = self.catalog.get(&p.key)
            && e.session_id.is_some()
        {
            self.publish_entry(e, true);
        }
        if let Some(s) = self.sessions.remove(&p.key) {
            self.aliases.remove(&s.alias);
            if s.connected()
                && let Some(e) = self.catalog.get(&p.key)
            {
                self.call(
                    &e.host,
                    "acp_disconnect",
                    json!({"connectionId":s.alias}),
                    |_, _, _, _| {},
                );
            }
        }
        self.catalog.sessions.retain(|e| e.key != p.key);
        self.dirty = true;
        self.fail(
            Some(&p.source),
            "Could not create the fork. The original conversation and your text are kept.",
            &reason,
        );
    }

    fn finish_branch(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.branches.pending else {
            return;
        };
        let Some(session) = self.sessions.get(&p.key) else {
            self.fail_branch("Session closed during rewind.".into());
            return;
        };
        if session.connecting {
            return;
        }
        if !session.connected() || session.state.error.is_some() {
            let error = session
                .state
                .error
                .clone()
                .unwrap_or_else(|| "Session disconnected during rewind.".into());
            self.fail_branch(error);
            return;
        }
        if session.wire["rewindUpdates"].as_u64().unwrap_or(0) > p.updates {
            if !p.waiting {
                p.waiting = true;
                let key = p.key.clone();
                cx.spawn_in(w, async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(30))
                        .await;
                    let _ = this.update_in(cx, |app, w, cx| {
                        if app.branches.pending.as_ref().is_some_and(|p| p.key == key) {
                            app.fail_branch("Timed out loading the rewound conversation.".into());
                            app.sync(w, cx);
                        }
                    });
                })
                .detach();
            }
            return;
        }
        let pending = self.branches.pending.take().unwrap();
        self.restore_source();
        if self.active() == Some(&pending.source) {
            self.select(&pending.key, w, cx);
        }
        // Queue only once the inherited prefix has arrived. Preference restoration
        // and managed requests can still be in progress on this connection.
        if let Some(session) = self.sessions.get_mut(&pending.key) {
            session.queued.push_back((pending.text, pending.blocks));
            self.dequeue(&pending.key, cx);
        }
    }

    pub(super) fn sync_preview(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        self.finish_branch(w, cx);
        // A version can also be opened from search or a notification. Record it only
        // after connection succeeds, so a failed resume never hides a working version.
        if self.branches.visited.as_deref() != self.active() {
            self.branches.visited = None;
            if let Some(active) = self.current()
                && self.session().is_some_and(Session::connected)
            {
                let key = active.key.clone();
                let has_versions = self.catalog.sessions.iter().any(|other| {
                    other.key != key
                        && other.session_id.is_some()
                        && same_conversation(active, other)
                });
                self.branches.visited = Some(key.clone());
                if has_versions && let Some(entry) = self.catalog.get_mut(&key) {
                    entry.saved_at = chrono::Utc::now().to_rfc3339();
                    self.dirty = true;
                    self.publish(&key);
                }
            }
        }
        if let Some((key, turn)) = &self.branches.jump {
            if self.active() != Some(key) {
                self.branches.jump = None;
            } else if let Some(session) = self.sessions.get(key)
                && let Some(views) = &session.views
                && let Some(item_ix) = user_turns(&session.state).nth(*turn)
            {
                views.timeline.update(cx, |t, cx| {
                    t.sync(&session.state, cx);
                    t.list.scroll_to(ListOffset {
                        item_ix,
                        offset_in_item: px(0.),
                    });
                    cx.notify();
                });
                self.branches.jump = None;
            }
        }
        let Some(p) = &self.branches.preview else {
            return false;
        };
        if self.active() != Some(&p.source) || !self.sessions.contains_key(&p.source) {
            self.restore_source();
            return false;
        }
        let session = self.sessions.get_mut(&p.source).unwrap();
        if p.revision == Some(session.state.revision) {
            return true;
        }
        let Some(views) = &session.views else {
            return false;
        };
        // The timeline synchronously projects turns. Lend it just the prefix, without
        // cloning a potentially long history or exposing the original plan/footer.
        let state = &mut session.state;
        let mut prefix = Transcript::default();
        prefix.revision = state.revision;
        prefix.truncated = state.truncated;
        prefix.turns = std::mem::take(&mut state.turns);
        let mut rest = prefix.turns.split_off(p.position.min(prefix.turns.len()));
        views.timeline.update(cx, |t, cx| t.sync(&prefix, cx));
        prefix.turns.append(&mut rest);
        state.turns = prefix.turns;
        self.branches.preview.as_mut().unwrap().revision = Some(state.revision);
        true
    }

    pub(super) fn branch_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let active = self.current()?;
        let mut bar = row()
            .flex_none()
            .gap(px(8.))
            .px(px(12.))
            .py(px(5.))
            .text_size(scaled(12.))
            .text_color(rgb(MUTED));
        if self
            .branches
            .preview
            .as_ref()
            .is_some_and(|p| p.source == active.key)
        {
            if self.branches.pending.is_some() {
                bar = bar.child("Creating the fork…");
            } else {
                bar = bar
                    .justify_between()
                    .child("Rewound · Sending starts a fork from here")
                    .child(
                        ui::button("cancel-rewind", "Cancel", ui::Kind::Quiet)
                            .shortcut("Esc")
                            .on_click(cx.listener(|app, _, w, cx| {
                                app.cancel_preview(w, cx);
                            })),
                    );
            }
            return Some(bar.into_any_element());
        }
        let points = points(active, &self.catalog.sessions);
        if points.is_empty() {
            return None;
        }
        for point in points {
            let turn = point.turn;
            let mut controls = row()
                .flex_none()
                .gap(px(4.))
                .child(format!("Turn {}", turn.saturating_add(1)));
            for (name, label, index) in [
                ("previous-version", "‹", point.selected.checked_sub(1)),
                ("next-version", "›", Some(point.selected + 1)),
            ] {
                if name == "next-version" {
                    controls = controls.child(format!(
                        "{} / {}",
                        point.selected + 1,
                        point.versions.len()
                    ));
                }
                let target = index
                    .and_then(|i| point.versions.get(i))
                    .map(|key| key.to_string());
                let available = target.is_some();
                let hint = if name == "previous-version" {
                    "Previous version of this message"
                } else {
                    "Next version of this message"
                };
                let button = ui::control((name, turn), Role::Button, hint)
                    .size(px(if cfg!(mobile) { ui::TOUCH } else { 28. }))
                    .justify_center()
                    .text_size(scaled(19.))
                    .text_color(rgb(TX))
                    .hover(|s| s.bg(rgb(EDGE)))
                    .disabled(!available)
                    .child(label)
                    .on_click(cx.listener(move |app, _, w, cx| {
                        if let Some(key) = target.as_ref().filter(|k| app.catalog.get(k).is_some())
                        {
                            app.branches.jump = Some((key.clone(), turn));
                            app.select(key, w, cx);
                        }
                    }));
                controls = controls.child(button);
            }
            bar = bar.child(controls);
        }
        Some(
            bar.id("branch-versions")
                .overflow_x_scroll()
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Point, Transcript, families, forkable, json, new_branch, points};

    fn entry(id: &str, saved: &str) -> Entry {
        let mut entry = Entry::default();
        entry.key = id.into();
        entry.session_id = Some(id.into());
        entry.saved_at = saved.into();
        entry.harness = json!({"cwd":"/work","executable":"kit"});
        entry
    }

    fn fork(entries: &mut Vec<Entry>, source: usize, turn: usize, id: &str) {
        let mut next = entry(id, id);
        next.branch = new_branch(&entries[source], turn, entries);
        entries.push(next);
    }

    #[test]
    fn nested_versions_follow_the_most_recent_matching_continuation() {
        let mut entries = vec![entry("root", "0")];
        fork(&mut entries, 0, 0, "a");
        fork(&mut entries, 1, 2, "b");
        fork(&mut entries, 0, 2, "c");
        fork(&mut entries, 2, 0, "d");
        assert_eq!(
            entries[4].branch,
            Some(json!({"root":"root","path":[[0,2]]}))
        );
        assert_eq!(
            entries[3].branch,
            Some(json!({"root":"root","path":[[2,2]]}))
        );
        assert_eq!(
            points(&entries[4], &entries),
            vec![Point {
                turn: 0,
                selected: 2,
                versions: vec!["c", "b", "d"]
            }]
        );
        assert_eq!(
            points(&entries[2], &entries)[1],
            Point {
                turn: 2,
                selected: 1,
                versions: vec!["a", "b"]
            }
        );
        assert_eq!(points(&entries[3], &entries)[1].versions, vec!["root", "c"]);
        entries[1].saved_at = "z".into();
        assert_eq!(
            points(&entries[3], &entries)[0].versions,
            vec!["c", "a", "d"]
        );
        assert_eq!(families(entries.iter().collect())[0].key, "a");
    }

    #[test]
    fn family_recency_follows_children_without_crossing_hosts_or_losing_orphans() {
        let mut entries = vec![entry("root", "0")];
        fork(&mut entries, 0, 0, "a");
        let mut remote = entries[0].clone();
        remote.key = "remote".into();
        remote.host = "remote".into();
        remote.saved_at = "y".into();
        let mut child = entry("child", "z");
        child.harness["parentKey"] = json!("kit\n/work\nroot");
        let mut sibling = entry("sibling", "x");
        sibling.harness["parentKey"] = json!("kit\n/work\na");
        let rows = families(vec![&remote, &entries[0], &entries[1], &sibling, &child]);
        assert_eq!(
            rows.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["a", "child", "sibling", "remote"]
        );
        assert_eq!(families(vec![&remote, &child])[0].key, "child");
        assert!(points(&remote, &entries).is_empty());
    }

    #[test]
    fn version_selection_and_allocation_ignore_the_same_root_on_other_hosts_and_networks() {
        let mut entries = vec![entry("root", "0")];
        fork(&mut entries, 0, 0, "edit");
        for (host, network) in [("other", "one"), ("peer", "two")] {
            let mut copy = entry(&format!("{host}-{network}"), "newer");
            copy.host = host.into();
            copy.network = network.into();
            copy.branch = Some(json!({"root":"root", "path":[[0,9]]}));
            entries.push(copy);
        }
        for local in &mut entries[..2] {
            local.host = "peer".into();
            local.network = "one".into();
        }
        assert_eq!(
            points(&entries[0], &entries)[0].versions,
            vec!["root", "edit"]
        );
        assert_eq!(
            new_branch(&entries[0], 0, &entries).unwrap()["path"],
            json!([[0, 2]])
        );
    }

    #[test]
    fn replay_counter_ignores_updates_from_the_original() {
        let mut branches = super::Branches::default();
        branches.pending = Some(super::Pending {
            source: "source".into(),
            key: "target".into(),
            text: "edit".into(),
            blocks: vec![],
            updates: 0,
            waiting: false,
        });
        for key in ["target", "source", "other", "target"] {
            branches.observe_update(key);
        }
        assert_eq!(branches.pending.unwrap().updates, 2);
    }

    #[test]
    fn rewind_restores_available_media_without_inserting_display_labels() {
        let mut state = Transcript::default();
        state.connected(&json!({"sessionId":"root"}));
        let image = json!({"type":"image","mimeType":"image/png","data":"YQ=="});
        let audio = json!({"type":"audio","mimeType":"audio/wav","data":"AQID"});
        let link = json!({"type":"resource_link","name":"notes","uri":"file:///notes"});
        state.event(&json!({"kind":"update","data":{"update":{"sessionUpdate":"user_message","messageId":"m","content":[{"type":"text","text":"edit"},image,audio,link]}}}));
        assert_eq!(
            super::editable_prompt(&state.turns[0]),
            ("edit".to_owned(), vec![image, audio, link])
        );
    }

    #[test]
    fn cursor_is_an_agent_authority_not_a_message_id() {
        let mut state = Transcript::default();
        state.connected(&json!({"sessionId":"root"}));
        for patch in [
            json!({"anchor":{"type":"user_message","position":"before","messageId":"m"}}),
            json!({"capabilities":{"fork":{}}}),
            json!({"capabilities":null}),
        ] {
            let mut update = patch.clone();
            update["sessionUpdate"] = json!("cursor_update");
            update["cursorId"] = json!("c");
            state.event(&json!({"kind":"update","data":{"update":update}}));
            assert_eq!(
                forkable(&state.cursors["c"], "m"),
                patch["capabilities"]["fork"].is_object()
            );
            assert!(!forkable(&state.cursors["c"], "c"));
        }
    }
}
