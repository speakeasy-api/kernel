//! The changes in a workspace as one list of files and lines: who made them, what
//! was looked at already, and which lines the user picked. `environment` asks for
//! them and draws them.
use super::*;
use content::Highlights;
use diff::Diff;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::RangeInclusive,
    sync::Arc,
};

/// Lines of a quote. The agent can read the rest from the file.
const QUOTE_LIMIT: usize = 60;

/// Who made a change, as far as Kernel can know it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Origin {
    /// The agent reported that it edited the file.
    Session,
    /// Nobody told Kernel about this change.
    #[default]
    Other,
    /// The file is still as it was when the session started.
    Before,
}

impl Origin {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Session => "Edited by this session",
            Self::Other => "Other changes",
            Self::Before => "Changed before this session",
        }
    }

    pub(super) fn detail(self) -> &'static str {
        match self {
            Self::Session => "The agent reported these edits. The files can hold other edits too.",
            Self::Other => {
                "The agent didn’t report editing these. A command it ran, you or another agent may have changed them."
            }
            Self::Before => "These files are still as they were when the session started.",
        }
    }
}

/// What the host says about one file.
#[derive(Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Change {
    path: String,
    from: Option<String>,
    status: String,
    added: Option<usize>,
    removed: Option<usize>,
    binary: bool,
    committed: bool,
    untracked: bool,
    stamp: Option<String>,
    content: Option<String>,
    partial: bool,
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Reply {
    git: bool,
    worktrees: Vec<String>,
    base: Option<String>,
    unborn: bool,
    status: String,
    untracked: Vec<String>,
    untracked_truncated: bool,
    patch: String,
    truncated: bool,
    /// Missing from older hosts, which send only the fields above.
    changes: Option<Vec<Change>>,
    changes_truncated: bool,
    against: Option<String>,
    since: Option<String>,
    session: bool,
    commits: usize,
    root: Option<String>,
    prefix: String,
    dirty: HashMap<String, String>,
    dirty_more: bool,
}

/// What Kernel itself knows about the session and its files.
#[derive(Default)]
pub(super) struct Known {
    /// The reviewed folder, and the one that the session works in.
    pub folder: String,
    pub home: String,
    /// The folder is on another machine.
    pub remote: bool,
    /// Files that the agent says it edited.
    pub edits: HashSet<String>,
    pub viewed: BTreeMap<String, String>,
}

pub(super) enum Body {
    Lines(Arc<Diff>),
    /// There is nothing to show, for this reason.
    Nothing(&'static str),
    /// The host sends it on request.
    Missing,
    Loading,
    Failed(String),
}

pub(super) struct File {
    pub path: String,
    from: Option<String>,
    status: char,
    notes: Vec<String>,
    /// Added and removed lines.
    pub stats: Option<(usize, usize)>,
    pub committed: bool,
    untracked: bool,
    /// Stands for the content. Older hosts don’t send it.
    pub stamp: Option<String>,
    pub origin: Origin,
    /// It had changed before the session too, but not like this.
    pub early: bool,
    pub body: Body,
    partial: bool,
    pub folded: bool,
    pub viewed: bool,
    /// Syntax colors by row, for the light or the dark theme.
    pub colors: Option<(bool, Arc<Vec<Highlights>>)>,
}

impl File {
    pub(super) fn word(&self) -> &'static str {
        match self.status {
            'A' => "New",
            'D' => "Deleted",
            'R' => "Renamed",
            'C' => "Copied",
            'T' => "Type changed",
            'U' => "Conflict",
            _ => "Edited",
        }
    }

    /// Everything about the file that its lines don’t show.
    pub(super) fn notes(&self) -> String {
        let word = matches!(self.status, 'A' | 'D' | 'T' | 'U').then(|| self.word().to_owned());
        let committed = self.committed.then(|| "Committed".to_owned());
        let early = self
            .early
            .then(|| "Also changed before this session".to_owned());
        let notes = word.into_iter().chain(self.notes.iter().cloned());
        let notes: Vec<_> = notes.chain(committed).chain(early).collect();
        notes.join(" · ")
    }

    pub(super) fn name(&self) -> &str {
        self.path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(&self.path)
    }

    /// The folder that holds the file, or nothing at the top.
    pub(super) fn folder(&self) -> &str {
        self.path
            .strip_suffix(self.name())
            .unwrap_or_default()
            .trim_end_matches('/')
    }

    fn lines(&self) -> Option<&Arc<Diff>> {
        match &self.body {
            Body::Lines(diff) if diff.len() > 0 => Some(diff),
            _ => None,
        }
    }

    /// What stands below the lines, or instead of them.
    pub(super) fn message(&self) -> Option<&str> {
        match &self.body {
            Body::Lines(_) if self.partial => {
                Some("Only the first part of this file is shown. Open it to see the rest.")
            }
            Body::Lines(_) => None,
            Body::Nothing(reason) => Some(reason),
            Body::Missing | Body::Loading => Some("Loading…"),
            Body::Failed(error) => Some(error),
        }
    }

    fn fill(&mut self, content: Option<String>, part: Option<diff::Part>) {
        if let Some(text) = content {
            self.body = if text.is_empty() {
                Body::Nothing("This file is empty")
            } else {
                Body::Lines(Arc::new(Diff::added(&text)))
            };
        } else if let Some(part) = part {
            // The status says these already.
            let known = |note: &String| !matches!(note.as_str(), "New file" | "Deleted");
            self.notes = part.notes.into_iter().filter(known).collect();
            self.body = if part.diff.len() > 0 {
                Body::Lines(Arc::new(part.diff))
            } else {
                Body::Nothing("No lines changed")
            };
        }
    }
}

/// One entry of the scrolling list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Item {
    Intro,
    Group(Origin),
    File(usize),
    Row(usize, usize),
    Message(usize),
}

/// One entry of the list of files.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Name {
    Group(Origin),
    File(usize),
}

/// Rows of one file, from where the user started to where they are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pick {
    pub file: usize,
    pub anchor: usize,
    pub head: usize,
}

impl Pick {
    pub(super) fn rows(self) -> RangeInclusive<usize> {
        self.anchor.min(self.head)..=self.anchor.max(self.head)
    }
}

#[derive(Default)]
pub(super) struct Review {
    pub git: bool,
    pub worktrees: Vec<String>,
    /// What is compared with, in a few words and in full.
    pub summary: &'static str,
    pub against: String,
    /// What the user must know about this list to trust it.
    pub limits: Vec<String>,
    pub files: Vec<File>,
    /// The revision to ask for single files, on hosts that can.
    base: Option<String>,
    root: Option<String>,
    /// The folder inside the repository, ending with a slash.
    prefix: String,
    folder: String,
    home: String,
    /// The list left files out.
    cut: bool,
    pub items: Vec<Item>,
    pub current: Option<usize>,
    pub pick: Option<Pick>,
}

fn escape(path: &str) -> String {
    path.replace('%', "%25").replace('#', "%23")
}

/// Rows of a diff that changed without an unchanged line between them.
fn runs(diff: &Diff) -> Vec<RangeInclusive<usize>> {
    let mut runs: Vec<RangeInclusive<usize>> = Vec::new();
    for i in 0..diff.len() {
        if !matches!(diff.line_at(i), Some(('+' | '-', ..))) {
            continue;
        }
        match runs.last_mut() {
            Some(run) if *run.end() + 1 == i => *run = *run.start()..=i,
            _ => runs.push(i..=i),
        }
    }
    runs
}

impl Review {
    pub(super) fn read(value: Value, known: &Known) -> Result<Self, String> {
        let reply: Reply = serde_json::from_value(value).map_err(|e| e.to_string())?;
        let mut review = Self {
            git: reply.git,
            against: comparison(&reply),
            summary: summary(&reply),
            limits: limits(&reply, known.remote),
            cut: reply.changes_truncated || reply.untracked_truncated || reply.changes.is_none(),
            base: reply.changes.is_some().then_some(reply.against).flatten(),
            root: reply.root,
            prefix: reply.prefix,
            folder: known.folder.clone(),
            home: known.home.clone(),
            worktrees: reply.worktrees,
            ..Default::default()
        };
        let parts = Diff::parse(&reply.patch).files();
        let changes = match reply.changes {
            Some(changes) => changes,
            None => older(&parts, &reply.status, reply.untracked),
        };
        let mut parts: HashMap<_, _> = parts.into_iter().map(|p| (p.path.clone(), p)).collect();
        let edits: HashSet<_> = known
            .edits
            .iter()
            .filter_map(|path| file_links::resolve(&known.home, &escape(path)))
            .collect();
        for change in changes {
            let part = parts.remove(&diff::visible(&change.path));
            let mut file = File {
                status: change.status.chars().next().unwrap_or('M'),
                notes: vec![],
                stats: change.added.zip(change.removed),
                committed: change.committed,
                untracked: change.untracked,
                stamp: change.stamp,
                origin: Origin::Other,
                early: false,
                body: if change.path.ends_with('/') {
                    Body::Nothing("This folder is a repository of its own")
                } else if change.binary {
                    Body::Nothing("Binary file, not shown")
                } else if review.base.is_some() {
                    Body::Missing
                } else {
                    Body::Nothing(if known.remote {
                        "Update Kernel on that machine to see new files here"
                    } else {
                        "Update Kernel on this computer to see new files here"
                    })
                },
                partial: change.partial,
                folded: false,
                viewed: false,
                colors: None,
                path: change.path,
                from: change.from,
            };
            if !change.binary {
                file.fill(change.content, part.filter(|_| !change.untracked));
            }
            if let Some(from) = &file.from
                && file.notes.is_empty()
            {
                let word = file.word();
                file.notes = vec![format!("{word} from {}", diff::visible(from))];
            }
            let names = || std::iter::once(&file.path).chain(&file.from);
            let before = names().find_map(|path| reply.dirty.get(path));
            let edited = names()
                .flat_map(|path| review.places(path))
                .any(|path| edits.contains(&path));
            (file.origin, file.early) = match before {
                Some(before) if Some(before) == file.stamp.as_ref() => (Origin::Before, false),
                before if edited => (Origin::Session, before.is_some()),
                before => (Origin::Other, before.is_some()),
            };
            let seen = review.place(&file.path).and_then(|p| known.viewed.get(&p));
            file.viewed = seen.is_some() && seen == file.stamp.as_ref();
            file.folded = file.viewed || file.origin == Origin::Before;
            review.files.push(file);
        }
        // Stable, so files keep Git’s order within a group.
        review.files.sort_by_key(|file| file.origin);
        review.arrange();
        Ok(review)
    }

    /// Whether the host can tell who made a change.
    pub(super) fn grouped(&self) -> bool {
        self.root.is_some()
    }

    /// The full path of a file in the repository.
    pub(super) fn place(&self, path: &str) -> Option<String> {
        let root = self.root.as_deref()?;
        Some(format!("{}/{path}", root.trim_end_matches('/')))
    }

    /// The names an agent can use for it. Its folder can be reached by a link.
    fn places(&self, path: &str) -> impl Iterator<Item = String> {
        let inside = path.strip_prefix(&self.prefix);
        let folder = self.folder.trim_end_matches('/');
        let linked = inside.map(|path| format!("{folder}/{path}"));
        self.place(path)
            .into_iter()
            .chain(linked.filter(|_| self.grouped()))
    }

    /// The address that opens a file, if it is on disk and its place is known.
    pub(super) fn target(&self, file: usize) -> Option<String> {
        let file = self.files.get(file)?;
        if file.status == 'D' || file.path.ends_with('/') {
            return None;
        }
        let path = match self.place(&file.path) {
            Some(path) => path,
            // Older hosts name only new files relative to the folder.
            None if file.untracked => file.path.clone(),
            None => return None,
        };
        Some(escape(&path))
    }

    /// The line where an editor should open a file: the picked ones, or its first
    /// change. Removed lines have no place any more, so the nearest one counts.
    pub(super) fn line_in(&self, file: usize) -> Option<usize> {
        let diff = self.files.get(file)?.lines()?;
        let pick = self.pick.filter(|pick| pick.file == file);
        let first = match pick {
            Some(pick) => *pick.rows().start(),
            None => (0..diff.len()).find(|&i| matches!(diff.line_at(i), Some(('+' | '-', ..))))?,
        };
        let now = |i: usize| match diff.line_at(i) {
            Some(('-', ..)) | None => None,
            Some((_, number, _)) => number,
        };
        let near = |i: &usize| diff.section_at(*i).is_none();
        (first..diff.len())
            .take_while(near)
            .find_map(now)
            .or_else(|| (0..first).rev().take_while(near).find_map(now))
    }

    /// Go on where the user was in an earlier state of the same folder.
    pub(super) fn adopt(&mut self, old: &Self) {
        let place = |old_file: usize| {
            let path = &old.files.get(old_file)?.path;
            self.files.iter().position(|file| file.path == *path)
        };
        let same = |a: &File, b: &File| a.stamp.is_some() && a.stamp == b.stamp;
        let current = old.current.and_then(place);
        let pick = old.pick.and_then(|pick| {
            let file = place(pick.file)?;
            let rows = self.files[file].lines()?.len();
            let valid =
                same(&self.files[file], &old.files[pick.file]) && pick.anchor.max(pick.head) < rows;
            valid.then_some(Pick { file, ..pick })
        });
        for file in &mut self.files {
            let Some(before) = old.files.iter().find(|before| before.path == file.path) else {
                continue;
            };
            // New work must not stay hidden because an older state was folded.
            if same(file, before) || !before.folded {
                file.folded = before.folded;
            }
            if same(file, before)
                && matches!(file.body, Body::Missing)
                && let Body::Lines(diff) = &before.body
            {
                file.body = Body::Lines(diff.clone());
                file.partial = before.partial;
            }
        }
        (self.current, self.pick) = (current, pick);
        self.arrange();
    }

    /// Where an item of an earlier state is now, or the file that it was in.
    pub(super) fn follow(&self, old: &Self, item: usize) -> Option<(usize, bool)> {
        let file = match *old.items.get(item)? {
            Item::Intro => return Some((0, true)),
            Item::Group(_) => return None,
            Item::File(file) | Item::Row(file, _) | Item::Message(file) => file,
        };
        let path = &old.files[file].path;
        let now = self.files.iter().position(|file| file.path == *path)?;
        let exact = match old.items[item] {
            Item::Row(_, row) if self.files[now].stamp == old.files[file].stamp => {
                self.index(Item::Row(now, row))
            }
            Item::File(_) => self.index(Item::File(now)),
            _ => None,
        };
        exact
            .map(|index| (index, true))
            .or_else(|| Some((self.index(Item::File(now))?, false)))
    }

    /// List everything again. Returns what was replaced and by how many items.
    pub(super) fn arrange(&mut self) -> (std::ops::Range<usize>, usize) {
        let mut items = vec![Item::Intro];
        let mut group = None;
        for (i, file) in self.files.iter().enumerate() {
            if self.grouped() && group.replace(file.origin) != Some(file.origin) {
                items.push(Item::Group(file.origin));
            }
            items.push(Item::File(i));
            if file.folded {
                continue;
            }
            let rows = file.lines().map_or(0, |diff| diff.len());
            items.extend((0..rows).map(|row| Item::Row(i, row)));
            if file.message().is_some() {
                items.push(Item::Message(i));
            }
        }
        let old = std::mem::replace(&mut self.items, items);
        let new = &self.items;
        let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let end = old[start..]
            .iter()
            .rev()
            .zip(new[start..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        (start..old.len() - end, new.len() - start - end)
    }

    pub(super) fn index(&self, item: Item) -> Option<usize> {
        self.items.iter().position(|other| *other == item)
    }

    /// The file that an item belongs to.
    pub(super) fn file_at(&self, item: usize) -> Option<usize> {
        match *self.items.get(item)? {
            Item::Intro => None,
            Item::Group(_) => self.file_at(item + 1),
            Item::File(file) | Item::Row(file, _) | Item::Message(file) => Some(file),
        }
    }

    pub(super) fn names(&self) -> Vec<Name> {
        let mut names = Vec::with_capacity(self.files.len() + 3);
        let mut group = None;
        for (i, file) in self.files.iter().enumerate() {
            if self.grouped() && group.replace(file.origin) != Some(file.origin) {
                names.push(Name::Group(file.origin));
            }
            names.push(Name::File(i));
        }
        names
    }

    pub(super) fn totals(&self) -> (usize, usize) {
        let stats = self.files.iter().filter_map(|file| file.stats);
        stats.fold((0, 0), |sum, (added, removed)| {
            (sum.0 + added, sum.1 + removed)
        })
    }

    // Moving

    /// Make another file current.
    pub(super) fn step_file(&mut self, here: Option<usize>, forward: bool) -> bool {
        let next = match (here, forward) {
            (None, true) => Some(0),
            (None, false) => None,
            (Some(file), true) => Some(file + 1),
            (Some(file), false) => file.checked_sub(1),
        };
        let Some(next) = next.filter(|file| *file < self.files.len()) else {
            return false;
        };
        (self.current, self.pick) = (Some(next), None);
        true
    }

    /// Pick the next or the previous change. Folded files are left alone, and a
    /// file that is still to be loaded is a stop of its own.
    pub(super) fn step_change(&mut self, here: Option<usize>, forward: bool) -> bool {
        let first = here.unwrap_or(0);
        let rows = self.pick.map(Pick::rows);
        let order: Vec<_> = if forward {
            (first..self.files.len()).collect()
        } else {
            (0..self.files.len().min(first + 1)).rev().collect()
        };
        for i in order {
            let file = &self.files[i];
            let from = rows.as_ref().filter(|_| i == first);
            if file.folded {
                continue;
            }
            if matches!(file.body, Body::Missing | Body::Loading) && self.current != Some(i) {
                (self.current, self.pick) = (Some(i), None);
                return true;
            }
            // Without picked lines, what comes before is above this file.
            if !forward && i == first && from.is_none() {
                continue;
            }
            let Some(diff) = file.lines() else { continue };
            let runs = runs(diff);
            let run = match (forward, from) {
                (true, Some(from)) => runs.iter().find(|run| run.start() > from.end()),
                (true, None) => runs.first(),
                (false, Some(from)) => runs.iter().rfind(|run| run.end() < from.start()),
                (false, None) => runs.last(),
            };
            if let Some(run) = run {
                self.current = Some(i);
                self.pick = Some(Pick {
                    file: i,
                    anchor: *run.start(),
                    head: *run.end(),
                });
                return true;
            }
        }
        false
    }

    /// Move the picked line, or with `extend` the end of the picked lines.
    pub(super) fn step_line(&mut self, here: Option<usize>, forward: bool, extend: bool) -> bool {
        let is_line = |diff: &Diff, row: &usize| diff.line_at(*row).is_some();
        let Some(pick) = self.pick else {
            // Start at the first line in view of the current file.
            let Some(file) = here.filter(|file| !self.files[*file].folded) else {
                return false;
            };
            let first = self.files[file]
                .lines()
                .and_then(|diff| (0..diff.len()).find(|row| is_line(diff, row)));
            return first.is_some_and(|row| self.pick_row(file, row, false));
        };
        let Some(diff) = self.files[pick.file].lines() else {
            return false;
        };
        let next = if forward {
            (pick.head + 1..diff.len()).find(|row| is_line(diff, row))
        } else {
            (0..pick.head).rev().find(|row| is_line(diff, row))
        };
        if let Some(row) = next {
            return self.pick_row(pick.file, row, extend);
        }
        if extend {
            return false;
        }
        // Go on in the next file that shows lines.
        let open = |file: &usize| !self.files[*file].folded && self.files[*file].lines().is_some();
        let file = if forward {
            (pick.file + 1..self.files.len()).find(open)
        } else {
            (0..pick.file).rev().find(open)
        };
        let Some((file, diff)) = file.and_then(|i| Some((i, self.files[i].lines()?))) else {
            return false;
        };
        let row = if forward {
            (0..diff.len()).find(|row| is_line(diff, row))
        } else {
            (0..diff.len()).rev().find(|row| is_line(diff, row))
        };
        row.is_some_and(|row| self.pick_row(file, row, false))
    }

    /// Pick one line, or everything from the first picked line to this one.
    pub(super) fn pick_row(&mut self, file: usize, row: usize, extend: bool) -> bool {
        let anchor = self.pick.filter(|pick| extend && pick.file == file);
        let pick = Pick {
            file,
            anchor: anchor.map_or(row, |pick| pick.anchor),
            head: row,
        };
        self.current = Some(file);
        self.pick.replace(pick) != Some(pick)
    }

    /// Pick all lines below a heading.
    pub(super) fn pick_section(&mut self, file: usize, row: usize) {
        let Some(diff) = self.files.get(file).and_then(File::lines) else {
            return;
        };
        let end = (row + 1..diff.len())
            .take_while(|row| diff.section_at(*row).is_none())
            .filter(|row| diff.line_at(*row).is_some())
            .last();
        if let Some(head) = end {
            self.current = Some(file);
            self.pick = Some(Pick {
                file,
                anchor: row + 1,
                head,
            });
        }
    }

    // Marking

    /// Mark the current state of a file as viewed, or take the mark back. A file
    /// that changes again has another stamp, so the mark doesn’t apply to it.
    pub(super) fn mark(
        &mut self,
        file: usize,
        viewed: bool,
        marks: &mut BTreeMap<String, String>,
    ) -> bool {
        let Some(place) = self.files.get(file).and_then(|f| self.place(&f.path)) else {
            return false;
        };
        let entry = &mut self.files[file];
        let Some(stamp) = entry.stamp.clone() else {
            return false;
        };
        (entry.viewed, entry.folded) = (viewed, viewed);
        if viewed {
            marks.insert(place, stamp);
            self.pick = self.pick.filter(|pick| pick.file != file);
        } else {
            marks.remove(&place);
        }
        true
    }

    /// Forget marks on files that changed again or no longer differ.
    pub(super) fn prune(&self, marks: &mut BTreeMap<String, String>) -> bool {
        // A list that is not complete says nothing about the other files.
        let (Some(_), false) = (&self.root, self.cut) else {
            return false;
        };
        let inside = format!("{}/", self.folder.trim_end_matches('/'));
        let root = self.place("").unwrap_or_default();
        let live: BTreeSet<_> = self
            .files
            .iter()
            .filter(|file| file.viewed)
            .filter_map(|file| self.place(&file.path))
            .collect();
        let before = marks.len();
        marks.retain(|path, _| {
            let ours = path.starts_with(&root) || path.starts_with(&inside);
            !ours || live.contains(path)
        });
        marks.len() != before
    }

    // Files that come later

    /// The request for a file that the first reply had no room for.
    pub(super) fn request(&mut self, file: usize) -> Option<Value> {
        let against = self.base.clone()?;
        let entry = self.files.get_mut(file)?;
        if !matches!(entry.body, Body::Missing) {
            return None;
        }
        entry.body = Body::Loading;
        Some(
            json!({"path":self.folder, "file":entry.path, "from":entry.from, "against":against,
            "untracked":entry.untracked}),
        )
    }

    pub(super) fn retry(&mut self, file: usize) {
        if let Some(entry) = self.files.get_mut(file)
            && matches!(entry.body, Body::Failed(_))
        {
            entry.body = Body::Missing;
        }
    }

    pub(super) fn loaded(&mut self, file: usize, reply: Response) {
        let Some(entry) = self.files.get_mut(file) else {
            return;
        };
        match reply {
            Err(error) => entry.body = Body::Failed(error),
            Ok(mut value) => {
                let stamp = value["stamp"].as_str().map(str::to_owned);
                if stamp.is_some() && stamp != entry.stamp {
                    entry.stamp = stamp;
                    entry.viewed = false;
                }
                entry.partial = value["partial"] == true;
                entry.body = if value["binary"] == true {
                    Body::Nothing("Binary file, not shown")
                } else {
                    Body::Nothing("This file no longer differs. Refresh to update the list.")
                };
                let content = match value["content"].take() {
                    Value::String(text) => Some(text),
                    _ => None,
                };
                let patch = value["patch"].as_str().unwrap_or_default();
                let part = Diff::parse(patch).files().into_iter().next();
                if let Some(text) = content.as_ref().filter(|_| !entry.partial) {
                    entry.stats = Some((text.lines().count(), 0));
                }
                entry.fill(content, part);
                entry.colors = None;
            }
        }
    }

    // Quoting

    /// The picked lines in words: `lines 4–9`, by the numbers of the new file
    /// unless only removed lines are picked.
    pub(super) fn lines_label(&self) -> Option<String> {
        let pick = self.pick?;
        let diff = self.files.get(pick.file)?.lines()?;
        let numbers = |removed: bool| {
            let lines = pick.rows().filter_map(|row| diff.line_at(row));
            let lines = lines.filter(|(sign, ..)| (*sign == '-') == removed);
            let mut numbers = lines.filter_map(|(_, number, _)| number);
            let first = numbers.next()?;
            Some((first, numbers.next_back().unwrap_or(first)))
        };
        let words = |(first, last)| {
            if first == last {
                format!("line {first}")
            } else {
                format!("lines {first}–{last}")
            }
        };
        numbers(false)
            .map(words)
            .or_else(|| Some(format!("removed {} of the old file", words(numbers(true)?))))
    }

    /// The path of a file, as the agent would write it.
    fn reference(&self, file: &File) -> String {
        let Some(place) = self.place(&file.path) else {
            return file.path.clone();
        };
        // The agent works in this folder, so the rest is enough to find the file.
        let inside = file.path.strip_prefix(&self.prefix);
        inside
            .filter(|_| self.folder == self.home)
            .map_or(place, str::to_owned)
    }

    /// The picked lines for a message: where they are, then what they say.
    pub(super) fn quote(&self) -> Option<editor::Quote> {
        let pick = self.pick?;
        let file = self.files.get(pick.file)?;
        let diff = file.lines()?;
        let mut lines = Vec::new();
        for row in pick.rows() {
            match diff.line_at(row) {
                Some((sign, _, text)) => lines.push(format!("{sign}{text}")),
                None => lines.extend(diff.section_at(row).map(|place| format!("@@ {place} @@"))),
            }
        }
        if lines.is_empty() {
            return None;
        }
        if lines.len() > QUOTE_LIMIT {
            let tail = lines.split_off(lines.len() - 10);
            let left = lines.len() - (QUOTE_LIMIT - 10);
            lines.truncate(QUOTE_LIMIT - 10);
            lines.push(format!("@@ {left} more lines @@"));
            lines.extend(tail);
        }
        let body = lines.join("\n");
        // The fence must be longer than any in the text.
        let ticks = body
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or_default();
        let fence = "`".repeat(3.max(ticks + 1));
        let lines = self.lines_label().unwrap_or_default();
        let comma = if lines.is_empty() { "" } else { ", " };
        let path = diff::visible(&self.reference(file));
        Some(editor::Quote {
            text: format!("{path}{comma}{lines}:\n{fence}diff\n{body}\n{fence}\n"),
            path,
            lines,
        })
    }
}

/// Older hosts send a patch and the names of new files.
fn older(parts: &[diff::Part], status: &str, untracked: Vec<String>) -> Vec<Change> {
    let changed = parts.iter().map(|part| {
        let status = |note: &str| part.notes.iter().any(|n| n.starts_with(note));
        let status = if status("New file") {
            "A"
        } else if status("Deleted") {
            "D"
        } else if status("Renamed") {
            "R"
        } else if status("Has conflicts") {
            "U"
        } else {
            "M"
        };
        Change {
            path: part.path.clone(),
            status: status.into(),
            added: Some(part.stats.0),
            removed: Some(part.stats.1),
            ..Default::default()
        }
    });
    let untracked = if untracked.is_empty() {
        let names = status.lines().filter_map(|line| line.strip_prefix("?? "));
        names.map(str::to_owned).collect()
    } else {
        untracked
    };
    let new = untracked.into_iter().map(|path| Change {
        path,
        status: "A".into(),
        untracked: true,
        ..Default::default()
    });
    changed.chain(new).collect()
}

fn comparison(reply: &Reply) -> String {
    let short = |id: &str| id.chars().take(10).collect::<String>();
    let commits = match reply.commits {
        0 => String::new(),
        1 => " One commit was made since then.".into(),
        n => format!(" {n} commits were made since then."),
    };
    let from = match (&reply.base, &reply.against) {
        (_, Some(id)) | (Some(id), None) => short(id),
        _ => String::new(),
    };
    match reply.since.as_deref() {
        Some("since") if reply.session && reply.unborn => {
            "Compared with an empty repository. It has no commits yet.".into()
        }
        Some("since") if reply.session => {
            format!("Compared with the commit this session started from ({from}).{commits}")
        }
        Some("since") => {
            format!("Compared with the commit this copy started from ({from}).{commits}")
        }
        Some("diverged") => format!(
            "This branch no longer contains the commit it started from, so it is compared with the last commit that both share ({from}). Older work can be listed too."
        ),
        Some("lost") => "The commit it started from is gone, so this is compared with the last commit. Committed work isn’t listed.".into(),
        _ if reply.unborn => "Compared with an empty repository. It has no commits yet.".into(),
        Some(_) => "Compared with the last commit. Kernel didn’t record where this session started, so work it committed isn’t listed.".into(),
        None if reply.base.is_some() => {
            format!("Compared with the commit this copy started from ({from}).")
        }
        None => "Compared with the last commit. Committed work isn’t listed.".into(),
    }
}

/// The same in a few words. It never claims more than [`comparison`] does.
fn summary(reply: &Reply) -> &'static str {
    match reply.since.as_deref() {
        _ if reply.unborn => "Compared with an empty repository",
        Some("since") if reply.session => "Since this session started",
        Some("since") => "Since this copy started",
        Some("diverged") => "Compared with the last shared commit",
        None if reply.base.is_some() => "Since this copy started",
        _ => "Compared with the last commit only",
    }
}

fn limits(reply: &Reply, remote: bool) -> Vec<String> {
    let mut limits = Vec::new();
    if reply.changes.is_none() {
        if reply.git {
            limits.push(if remote {
                "Kernel on that machine is an older version. Update it to see new files here, and which edits this session made."
            } else {
                "The Kernel service on this computer is an older version. Update it to see new files here, and which edits this session made."
            });
        }
        if reply.truncated {
            limits.push("This is a large change. Only the first part is shown here.");
        }
    } else if reply.changes_truncated {
        limits.push("There are too many changes to list them all.");
    }
    if reply.dirty_more {
        limits.push("Many files had changed before this session started. Some of them can appear under “Other changes”.");
    }
    limits.into_iter().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    const PATCH: &str = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,4 +1,4 @@\n one\n-two\n+TWO\n three\n-four\n+FOUR\n@@ -20 +20,2 @@\n twenty\n+more\ndiff --git a/src/b.rs b/src/b.rs\n--- a/src/b.rs\n+++ b/src/b.rs\n@@ -7 +6,0 @@\n-gone\n";

    fn reply() -> Value {
        json!({"git":true, "worktrees":["/w"], "patch":PATCH, "root":"/w", "prefix":"",
        "against":"1234567890abcdef", "since":"since", "session":true, "commits":2,
        "dirty":{"docs/old.md":"s-old", "src/b.rs":"other"},
        "changes":[
            {"path":"docs/old.md", "status":"M", "added":1, "removed":0, "stamp":"s-old"},
            {"path":"logo.png", "status":"M", "binary":true, "stamp":"s-logo"},
            {"path":"src/a.rs", "status":"M", "added":3, "removed":2, "stamp":"s-a", "committed":true},
            {"path":"src/b.rs", "status":"M", "added":0, "removed":1, "stamp":"s-b"},
            {"path":"src/new.rs", "status":"A", "untracked":true, "added":2, "removed":0, "stamp":"s-new", "content":"x\n\ty\n"}
        ]})
    }

    fn known(edits: &[&str]) -> Known {
        Known {
            folder: "/w".into(),
            home: "/w".into(),
            edits: edits.iter().map(|path| (*path).to_owned()).collect(),
            ..Default::default()
        }
    }

    fn open(edits: &[&str]) -> Review {
        Review::read(reply(), &known(edits)).unwrap()
    }

    fn paths(review: &Review) -> Vec<(&str, Origin, bool)> {
        let files = review.files.iter();
        files
            .map(|f| (f.path.as_str(), f.origin, f.early))
            .collect()
    }

    #[test]
    fn an_editor_opens_at_the_picked_line_or_the_first_change() {
        let mut review = open(&[]);
        let at = |review: &Review, path: &str| review.files.iter().position(|f| f.path == path);
        let (a, b) = (at(&review, "src/a.rs"), at(&review, "src/b.rs"));
        let (a, b) = (a.unwrap(), b.unwrap());
        // “two” became “TWO” on line 2.
        assert_eq!(review.line_in(a), Some(2));
        let rows = review.files[a].lines().unwrap();
        let row = |text: &str| {
            (0..rows.len()).find(|&i| rows.line_at(i).is_some_and(|(_, _, line)| line == text))
        };
        let (four, more) = (row("four").unwrap(), row("more").unwrap());
        review.pick_row(a, more, false);
        assert_eq!(review.line_in(a), Some(21));
        review.pick_row(a, four, false);
        assert_eq!(review.line_in(a), Some(4));
        // The place of lines that are gone is not in the file any more.
        assert_eq!(review.line_in(b), None);
    }

    #[test]
    fn only_reported_edits_belong_to_the_session() {
        // One edit is relative, one absolute, and one file is outside.
        let review = open(&["src/new.rs", "/w/src/b.rs", "/else/logo.png"]);
        assert_eq!(
            paths(&review),
            [
                ("src/b.rs", Origin::Session, true),
                ("src/new.rs", Origin::Session, false),
                ("logo.png", Origin::Other, false),
                ("src/a.rs", Origin::Other, false),
                ("docs/old.md", Origin::Before, false),
            ]
        );
        assert!(review.against.contains("(1234567890). 2 commits"));
        assert_eq!(review.totals(), (6, 3));
        // Committed work stays in the list and says so.
        assert_eq!(review.files[3].notes(), "Committed");
        assert_eq!(
            review.files[0].notes(),
            "Also changed before this session",
            "it differs from what was there"
        );
        assert_eq!(review.names().len(), 5 + 3);
        // What was there before starts folded.
        assert!(review.files[4].folded && !review.files[0].folded);
    }

    #[test]
    fn edits_through_a_linked_folder_are_recognized() {
        let mut value = reply();
        value["root"] = json!("/private/w");
        value["prefix"] = json!("src/");
        let known = Known {
            folder: "/w/src".into(),
            home: "/w/src".into(),
            edits: ["/w/src/a.rs".to_owned(), "new.rs".to_owned()].into(),
            ..Default::default()
        };
        let review = Review::read(value, &known).unwrap();
        assert_eq!(review.files[0].path, "src/a.rs");
        assert_eq!(review.files[1].path, "src/new.rs");
        assert_eq!(review.files[2].origin, Origin::Other);
    }

    #[test]
    fn a_viewed_mark_goes_when_the_file_changes() {
        let mut review = open(&[]);
        let mut marks = BTreeMap::from([("/elsewhere/x".to_owned(), "1".to_owned())]);
        let a = review
            .files
            .iter()
            .position(|f| f.path == "src/a.rs")
            .unwrap();
        assert!(review.mark(a, true, &mut marks));
        assert_eq!(marks["/w/src/a.rs"], "s-a");
        assert!(review.files[a].folded);
        assert!(!review.prune(&mut marks));

        let mut next = known(&[]);
        next.viewed = marks.clone();
        let same = Review::read(reply(), &next).unwrap();
        assert!(same.files[a].viewed && same.files[a].folded);

        let mut value = reply();
        value["changes"][2]["stamp"] = json!("s-a2");
        let mut changed = Review::read(value, &next).unwrap();
        assert!(!changed.files[a].viewed && !changed.files[a].folded);
        changed.adopt(&same);
        assert!(!changed.files[a].folded, "new work is not hidden");
        assert!(changed.prune(&mut marks));
        // Marks of other folders are not this list’s business.
        assert_eq!(marks.keys().collect::<Vec<_>>(), ["/elsewhere/x"]);

        // An incomplete list proves nothing.
        let mut value = reply();
        value["changes"] = json!([]);
        value["changesTruncated"] = json!(true);
        marks.insert("/w/src/a.rs".into(), "s-a".into());
        assert!(
            !Review::read(value, &next)
                .unwrap()
                .prune(&mut marks.clone())
        );
    }

    #[test]
    fn folding_replaces_only_the_rows_of_that_file() {
        let mut review = open(&[]);
        assert_eq!(review.items[..2], [Item::Intro, Item::Group(Origin::Other)]);
        let a = review.index(Item::File(1)).unwrap();
        assert_eq!(review.items[a + 1], Item::Row(1, 0));
        let count = review.items.len();
        review.files[1].folded = true;
        let (range, added) = review.arrange();
        assert_eq!((range, added), (a + 1..a + 11, 0));
        assert_eq!(review.items.len(), count - 10);
        assert_eq!(review.arrange().1, 0, "nothing else moved");
        assert_eq!(review.file_at(1), Some(0));
    }

    #[test]
    fn keys_move_between_files_changes_and_lines() {
        let mut review = open(&[]);
        assert!(review.step_file(None, true));
        assert_eq!(review.current, Some(0));
        assert!(!review.step_file(Some(0), false));
        // The binary file has no lines, so the first change is in a.rs.
        assert!(review.step_change(Some(0), true));
        let rows = |review: &Review| {
            let pick = review.pick.unwrap();
            (pick.file, *pick.rows().start(), *pick.rows().end())
        };
        assert_eq!(rows(&review), (1, 2, 3));
        assert_eq!(review.lines_label().unwrap(), "line 2");
        assert!(review.step_change(Some(1), true));
        assert_eq!(rows(&review), (1, 5, 6));
        assert!(review.step_change(Some(1), true));
        assert_eq!(rows(&review), (1, 9, 9));
        assert!(review.step_change(Some(1), true));
        assert_eq!(rows(&review), (2, 1, 1));
        assert_eq!(
            review.lines_label().unwrap(),
            "removed line 7 of the old file"
        );
        assert!(review.step_change(Some(2), false));
        assert_eq!(rows(&review), (1, 9, 9));
        // Lines skip the headings between changes.
        assert!(review.step_line(Some(1), false, false));
        assert!(review.step_line(Some(1), false, true));
        assert_eq!(rows(&review), (1, 6, 8));
        assert_eq!(review.lines_label().unwrap(), "lines 4–20");
        // The last file is folded, so nothing follows the new one.
        review.pick_row(3, 1, false);
        assert!(!review.step_line(Some(3), true, false));
        assert!(!review.step_change(Some(3), true));
    }

    #[test]
    fn a_quote_says_where_the_lines_are_and_repeats_them() {
        let mut review = open(&[]);
        review.pick_section(1, 0);
        let quote = review.quote().unwrap();
        assert_eq!((&*quote.path, &*quote.lines), ("src/a.rs", "lines 1–4"));
        assert_eq!(
            quote.text,
            "src/a.rs, lines 1–4:\n```diff\n one\n-two\n+TWO\n three\n-four\n+FOUR\n```\n"
        );
        review.pick_row(3, 1, false);
        assert_eq!(
            review.quote().unwrap().text,
            "src/new.rs, line 2:\n```diff\n+\ty\n```\n",
            "a tab stays a tab"
        );
        // The agent does not work in this folder, so it needs the full path.
        review.home = "/other".into();
        assert!(
            review
                .quote()
                .unwrap()
                .text
                .starts_with("/w/src/new.rs, line 2")
        );

        let mut value = reply();
        let text = "````\n".to_owned() + &"line\n".repeat(200);
        value["changes"][4]["content"] = json!(text);
        let mut review = Review::read(value, &known(&[])).unwrap();
        review.pick = Some(Pick {
            file: 3,
            anchor: 200,
            head: 0,
        });
        let quote = review.quote().unwrap().text;
        assert!(quote.starts_with("src/new.rs, lines 1–201:\n`````diff\n+````\n"));
        assert!(quote.contains("\n@@ 141 more lines @@\n"));
        assert_eq!(quote.lines().count(), 61 + 3);
    }

    #[test]
    fn files_without_lines_are_fetched_once() {
        let mut value = reply();
        value["patch"] = json!("");
        value["changes"][4]
            .as_object_mut()
            .unwrap()
            .remove("content");
        let mut review = Review::read(value, &known(&[])).unwrap();
        assert_eq!(review.files[1].message(), Some("Loading…"));
        let request = review.request(1).unwrap();
        assert_eq!(request["file"], "src/a.rs");
        assert_eq!(request["against"], "1234567890abcdef");
        assert!(review.request(1).is_none() && review.request(0).is_none());
        // It is a stop of its own, so asking to go on loads it.
        assert!(review.step_change(Some(0), true));
        assert_eq!((review.current, review.pick), (Some(1), None));

        review.loaded(1, Err("offline".into()));
        assert_eq!(review.files[1].message(), Some("offline"));
        review.retry(1);
        assert!(review.request(1).is_some());
        review.files[1].viewed = true;
        review.loaded(1, Ok(json!({"stamp":"s-a2", "patch":PATCH})));
        assert!(!review.files[1].viewed, "it changed in the meantime");
        assert_eq!(review.files[1].lines().unwrap().len(), 10);
        review.request(3).unwrap();
        review.loaded(3, Ok(json!({"stamp":"s-new", "content":"a\nb\nc\n"})));
        assert_eq!(review.files[3].stats, Some((3, 0)));
    }

    #[test]
    fn a_refresh_keeps_the_place_and_the_picked_lines() {
        let mut old = open(&[]);
        old.pick_row(1, 2, false);
        old.files[0].folded = true;
        old.arrange();
        let row = old.index(Item::Row(1, 2)).unwrap();

        // The agent reports an edit, so the file moves to another group.
        let mut next = open(&["src/a.rs"]);
        next.adopt(&old);
        assert_eq!(next.pick.map(|p| (p.file, p.head)), Some((0, 2)));
        assert_eq!(
            next.follow(&old, row),
            Some((next.index(Item::Row(0, 2)).unwrap(), true))
        );
        let logo = next.files.iter().find(|f| f.path == "logo.png").unwrap();
        assert!(logo.folded);

        // The lines changed, so the old ones can no longer be quoted.
        let mut value = reply();
        value["changes"][2]["stamp"] = json!("s-a2");
        let mut next = Review::read(value, &known(&[])).unwrap();
        next.adopt(&old);
        assert_eq!((next.pick, next.current), (None, Some(1)));
        assert_eq!(
            next.follow(&old, row),
            Some((next.index(Item::File(1)).unwrap(), false))
        );
    }

    #[test]
    fn the_short_comparison_claims_no_more_than_the_full_one() {
        let with = |field: &str, value: Value| {
            let mut reply = reply();
            reply[field] = value;
            let review = Review::read(reply, &known(&[])).unwrap();
            (review.summary, review.against)
        };
        assert_eq!(with("commits", json!(2)).0, "Since this session started");
        for lost in ["lost", "unknown"] {
            let (summary, against) = with("since", json!(lost));
            assert_eq!(summary, "Compared with the last commit only");
            assert!(against.contains("last commit") && against.contains("listed"));
        }
        assert!(with("since", json!("diverged")).0.contains("shared commit"));
        assert!(with("unborn", json!(true)).0.contains("empty repository"));
    }

    #[test]
    fn older_hosts_still_show_their_patch() {
        let review = Review::read(
            json!({"git":true, "worktrees":["/w"], "base":null, "status":" M src/a.rs\n?? notes.md",
            "patch":PATCH, "truncated":true}),
            &known(&["src/a.rs"]),
        )
        .unwrap();
        assert!(!review.grouped());
        assert_eq!(review.files.len(), 3);
        assert_eq!(review.files[0].stats, Some((3, 2)));
        // Without its place, nothing is claimed about who edited it.
        assert_eq!(review.files[0].origin, Origin::Other);
        assert_eq!(review.target(0), None);
        assert_eq!(review.target(2).as_deref(), Some("notes.md"));
        assert_eq!(review.limits.len(), 2);
        assert!(review.limits[0].contains("on this computer"));
        let remote = Known {
            remote: true,
            ..Default::default()
        };
        let review = Review::read(json!({"git":true, "status":"?? a"}), &remote).unwrap();
        assert!(review.limits[0].contains("on that machine"));
        assert!(
            Review::read(json!({"git":false}), &known(&[]))
                .unwrap()
                .files
                .is_empty()
        );
    }
}
