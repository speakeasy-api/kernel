//! One view of changed lines for the inspector, the timeline and workspace
//! changes. It reads Git patches and the shorter form that `transcript` makes
//! from an agent's edit. Long lines wrap, and line numbers appear only when the
//! source says where a change is.
use super::*;
use content::{Highlights, syntax::Highlighter};
use gpui_kit::base::SelectableText;
use std::{ops::Range, rc::Rc};

/// Longest line shown in full, in characters. Generated files can hold a
/// megabyte on one line.
const LINE_LIMIT: usize = 2000;
/// Height of a line that does not wrap, in design pixels.
const LINE_HEIGHT: f32 = 19.;
/// Advance of one character of the 12 px monospace font.
const COLUMN: f32 = 7.3;
/// How much of its color a changed line shows, and a line that is picked.
pub(super) const TINT: f32 = 0.1;
pub(super) const PICKED: f32 = 0.2;

/// Line numbers stand back, but not on a ground that would swallow them.
pub(super) fn number_color(picked: bool) -> u32 {
    if picked { MUTED } else { DIM }
}

#[derive(Debug, PartialEq)]
enum Row {
    File {
        path: String,
        /// Named by a patch, rather than by the agent.
        patch: bool,
        notes: Vec<String>,
        stats: (usize, usize),
    },
    /// Where the lines below are, or what is left out between them.
    Section(String),
    Line {
        sign: char,
        /// The old number of a removed line, the new number of any other.
        number: Option<usize>,
        text: String,
    },
    Note(String),
}

#[derive(Default)]
pub(super) struct Diff {
    rows: Vec<Row>,
    digits: usize,
}

/// Tabs stay in the text, so that quoting a line repeats it exactly.
fn expand(text: &str) -> String {
    text.replace('\t', "    ")
}

/// Show characters that can hide or reorder text as escapes, as the approval
/// card does. Tabs are left for [`expand`].
pub(super) fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    for c in chars.by_ref().take(LINE_LIMIT) {
        match c {
            '\t' => out.push('\t'),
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
    let more = chars.count();
    if more > 0 {
        out.push_str(&format!(" … {more} more characters"));
    }
    out
}

/// A path as Git writes it: quoted when it holds unusual characters.
fn unquote(path: &str) -> String {
    let path = path.trim_end_matches('\t');
    let Some(inner) = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else {
        return path.to_owned();
    };
    let mut bytes = Vec::new();
    let mut rest = inner.bytes().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match rest.next() {
            Some(digit @ b'0'..=b'7') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    if let Some(digit) = rest.next_if(|b| matches!(b, b'0'..=b'7')) {
                        value = value * 8 + u32::from(digit - b'0');
                    }
                }
                bytes.push(value as u8);
            }
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(other) => bytes.push(other),
            None => {}
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The path in a `---` or `+++` line, or none for a file that does not exist.
fn side(path: &str) -> Option<String> {
    let path = unquote(path);
    if path == "/dev/null" {
        return None;
    }
    match path.strip_prefix("a/").or_else(|| path.strip_prefix("b/")) {
        Some(rest) => Some(rest.to_owned()),
        None => Some(path),
    }
}

/// Whether both name one file, seen from different folders.
fn same(long: &str, short: &str) -> bool {
    long.strip_suffix(short)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
}

/// `a/PATH b/PATH`, where both paths are the same unless later lines say so.
fn header_path(names: &str) -> String {
    let quoted = names.starts_with('"');
    let half = names.len().saturating_sub(1) / 2;
    match names.get(half + 1..) {
        Some(second) if quoted || second.starts_with("b/") => side(second).unwrap_or_default(),
        _ => names.to_owned(),
    }
}

/// `-12,3 +12,4 @@ heading` into both starts, both lengths and the heading.
fn hunk(text: &str) -> Option<([usize; 2], [usize; 2], &str)> {
    let (ranges, heading) = text.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |text: &str| {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let ((a, old), (b, new)) = (range(old)?, range(new)?);
    Some(([a, b], [old, new], heading.trim()))
}

impl Diff {
    pub(super) fn parse(text: &str) -> Self {
        let mut diff = Self::default();
        // Git's lines between `diff --git` and the first hunk.
        let mut header = false;
        // Lines that the open hunk still owes, and their numbers.
        let mut left = [0usize; 2];
        let mut at = [0usize; 2];
        // The next line that is not a change names a file.
        let mut between = true;
        let mut lines = text.lines().peekable();
        while let Some(line) = lines.next() {
            let sign = line.chars().next();
            if left != [0, 0] {
                let numbers = match sign {
                    Some('+') => [false, true],
                    Some('-') => [true, false],
                    Some(' ') | None => [true, true],
                    Some('\\') => {
                        diff.rows.push(Row::Note(line[1..].trim().to_owned()));
                        continue;
                    }
                    // Not a patch after all. Read the line on its own.
                    _ => {
                        left = [0, 0];
                        diff.other(line, &mut between);
                        continue;
                    }
                };
                let number = at[usize::from(numbers[1])];
                for i in 0..2 {
                    if numbers[i] {
                        left[i] = left[i].saturating_sub(1);
                        at[i] = at[i].saturating_add(1);
                    }
                }
                diff.line(
                    sign.unwrap_or(' '),
                    Some(number),
                    line.get(1..).unwrap_or(""),
                );
                continue;
            }
            if let Some((start, count, heading)) = hunk(line) {
                (at, left, header, between) = (start, count, false, false);
                // Where only old lines are left, say where they were.
                let shown = usize::from(count[1] > 0);
                let first = start[shown];
                let place = match count[shown] {
                    0 | 1 => format!("Line {first}"),
                    n => format!("Lines {first}–{}", first.saturating_add(n - 1)),
                };
                let place = if heading.is_empty() {
                    place
                } else {
                    format!("{place} · {}", visible(heading))
                };
                diff.rows.push(Row::Section(place));
                diff.digits = diff.digits.max(
                    start[0]
                        .max(start[1])
                        .saturating_add(count[0].max(count[1]))
                        .to_string()
                        .len(),
                );
            } else if let Some(names) = line.strip_prefix("diff --git ") {
                diff.file(header_path(names), true);
                header = true;
            } else if header && diff.header(line) {
            } else if line.starts_with("--- ")
                && lines.peek().is_some_and(|next| next.starts_with("+++ "))
            {
                let old = side(&line[4..]);
                let new = lines.next().and_then(|next| side(&next[4..]));
                let gone = new.is_none();
                let fresh = old.is_none();
                diff.file(new.or(old).unwrap_or_default(), true);
                if fresh || gone {
                    diff.note(if fresh { "New file" } else { "Deleted" });
                }
                between = false;
            } else if let Some(path) = line.strip_prefix("* Unmerged path ") {
                diff.file(unquote(path), true);
                diff.note("Has conflicts");
            } else if let Some(note) = line.strip_prefix('\\') {
                diff.rows.push(Row::Note(note.trim().to_owned()));
            } else {
                diff.other(line, &mut between);
            }
        }
        diff.finish();
        diff
    }

    /// A line that no hunk header counts.
    fn other(&mut self, line: &str, between: &mut bool) {
        match line.chars().next() {
            None => *between = true,
            Some(sign @ ('+' | '-' | ' ')) => {
                self.line(sign, None, &line[1..]);
                *between = false;
            }
            Some('@') => {
                let text = line.trim_matches(['@', ' ']);
                self.rows.push(Row::Section(visible(text)));
                *between = false;
            }
            _ if *between => {
                self.file(line.to_owned(), false);
                *between = false;
            }
            _ => self.rows.push(Row::Note(visible(line))),
        }
    }

    /// Read a line of Git's file header. False when it is something else.
    fn header(&mut self, line: &str) -> bool {
        if let Some(path) = line.strip_prefix("rename from ") {
            self.note(format!("Renamed from {}", visible(&unquote(path))));
        } else if let Some(path) = line.strip_prefix("copy from ") {
            self.note(format!("Copied from {}", visible(&unquote(path))));
        } else if let Some(path) = ["rename to ", "copy to "]
            .into_iter()
            .find_map(|start| line.strip_prefix(start))
        {
            self.rename(unquote(path));
        } else if line.starts_with("new file mode") {
            self.note("New file");
        } else if line.starts_with("deleted file mode") {
            self.note("Deleted");
        } else if let Some(mode) = line.strip_prefix("new mode ") {
            self.note(match mode {
                "100755" => "Now executable".to_owned(),
                "100644" => "No longer executable".to_owned(),
                mode => format!("Mode {mode}"),
            });
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            self.note("Binary file, not shown");
        } else if let Some(path) = line
            .strip_prefix("--- ")
            .or_else(|| line.strip_prefix("+++ "))
        {
            if let Some(path) = side(path) {
                self.rename(path);
            }
        } else {
            return ["index ", "old mode ", "similarity ", "dissimilarity "]
                .iter()
                .any(|start| line.starts_with(start));
        }
        true
    }

    fn file(&mut self, path: String, patch: bool) {
        let mut path = visible(&path);
        // An agent can name a file above a patch that names it again.
        if let Some(Row::File {
            path: named,
            patch: false,
            ..
        }) = self.rows.last_mut()
            && patch
            && (same(named, &path) || same(&path, named))
        {
            if named.len() > path.len() {
                path = std::mem::take(named);
            }
            self.rows.pop();
        }
        self.rows.push(Row::File {
            path,
            patch,
            notes: vec![],
            stats: (0, 0),
        });
    }

    /// Git's header lines name a file more reliably than its first line.
    fn rename(&mut self, to: String) {
        if let Some(Row::File { path, .. }) = self.rows.last_mut() {
            let to = visible(&to);
            if !(path.starts_with('/') && same(path, &to)) {
                *path = to;
            }
        }
    }

    fn note(&mut self, note: impl Into<String>) {
        if let Some(Row::File { notes, .. }) = self.rows.last_mut() {
            notes.push(note.into());
        }
    }

    fn line(&mut self, sign: char, number: Option<usize>, text: &str) {
        self.rows.push(Row::Line {
            sign,
            number,
            text: visible(text),
        });
    }

    /// Count changes per file and explain files without any.
    fn finish(&mut self) {
        let mut rows = std::mem::take(&mut self.rows).into_iter().peekable();
        let mut file = None;
        while let Some(mut row) = rows.next() {
            match &mut row {
                Row::File { patch, notes, .. } => {
                    let empty = matches!(rows.peek(), None | Some(Row::File { .. }));
                    if empty && notes.is_empty() {
                        // Git names files that were only touched.
                        if *patch {
                            continue;
                        }
                        notes.push("The agent didn’t send the changed lines".into());
                    }
                    file = Some(self.rows.len());
                }
                Row::Line { sign, .. } => {
                    if let Some(Row::File { stats, .. }) = file.and_then(|i| self.rows.get_mut(i)) {
                        stats.0 += usize::from(*sign == '+');
                        stats.1 += usize::from(*sign == '-');
                    }
                }
                _ => {}
            }
            self.rows.push(row);
        }
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    /// All lines of a file that has nothing to compare it with.
    pub(super) fn added(text: &str) -> Self {
        let mut diff = Self::default();
        for (i, line) in text.lines().enumerate() {
            diff.line('+', Some(i + 1), line);
        }
        diff.digits = diff.rows.len().to_string().len();
        diff
    }

    /// Take a patch apart into its files, without their headings.
    pub(super) fn files(self) -> Vec<Part> {
        let mut parts: Vec<Part> = Vec::new();
        for row in self.rows {
            if let Row::File {
                path, notes, stats, ..
            } = row
            {
                parts.push(Part {
                    path,
                    notes,
                    stats,
                    diff: Self {
                        rows: vec![],
                        digits: self.digits,
                    },
                });
            } else if let Some(part) = parts.last_mut() {
                part.diff.rows.push(row);
            }
        }
        parts
    }

    /// The sign, number and text of a row, if it is a line of the file.
    pub(super) fn line_at(&self, i: usize) -> Option<(char, Option<usize>, &str)> {
        match self.rows.get(i)? {
            Row::Line { sign, number, text } => Some((*sign, *number, text)),
            _ => None,
        }
    }

    /// What a row between lines says about their place.
    pub(super) fn section_at(&self, i: usize) -> Option<&str> {
        match self.rows.get(i)? {
            Row::Section(text) => Some(text),
            _ => None,
        }
    }

    /// Syntax colors by row, or nothing for an unknown language. Each piece of
    /// the file starts afresh, so a comment that began above it is not seen.
    pub(super) fn colors(&self, language: &str, light: bool) -> Vec<Highlights> {
        let lexer = || Highlighter::new(language, light);
        let (Some(mut old), Some(mut new)) = (lexer(), lexer()) else {
            return vec![];
        };
        let mut colors = Vec::with_capacity(self.rows.len());
        for row in &self.rows {
            let mut spans = vec![];
            match row {
                Row::Line { sign, text, .. } => {
                    let text = expand(text);
                    let line = format!("{text}\n");
                    if *sign != '+' {
                        spans = old.line(&line);
                    }
                    if *sign != '-' {
                        spans = new.line(&line);
                    }
                    spans.retain_mut(|(range, _)| {
                        range.end = range.end.min(text.len());
                        range.start < range.end
                    });
                }
                Row::Section(_) => {
                    if let (Some(a), Some(b)) = (lexer(), lexer()) {
                        (old, new) = (a, b);
                    }
                }
                _ => {}
            }
            colors.push(spans);
        }
        colors
    }

    /// Every file with its added and removed lines.
    pub(super) fn names(&self) -> Vec<(String, (usize, usize))> {
        let files = self.rows.iter().filter_map(|row| match row {
            Row::File { path, stats, .. } => Some((path.clone(), *stats)),
            _ => None,
        });
        files.collect()
    }

    /// Files, added lines and removed lines.
    pub(super) fn totals(&self) -> (usize, usize, usize) {
        self.rows.iter().fold((0, 0, 0), |sum, row| match row {
            Row::File { stats, .. } => (sum.0 + 1, sum.1 + stats.0, sum.2 + stats.1),
            _ => sum,
        })
    }

    /// Width of the line numbers, in design pixels.
    fn gutter(&self) -> f32 {
        if self.digits == 0 {
            0.
        } else {
            self.digits as f32 * COLUMN + 14.
        }
    }

    /// The place of the number and the sign, which stands for the whole line.
    pub(super) fn margin(&self) -> Rems {
        scaled(self.gutter() + 16.)
    }

    /// One row, for a list that owns its own scrolling.
    pub(super) fn row(&self, i: usize) -> AnyElement {
        self.styled(i, &[], false).into_any_element()
    }

    /// One row with syntax colors, marked when the user picked it.
    pub(super) fn styled(
        &self,
        i: usize,
        colors: &[(Range<usize>, HighlightStyle)],
        picked: bool,
    ) -> Stateful<Div> {
        let gutter = self.gutter();
        let line = row()
            .id(("diff-row", i))
            .items_start()
            .w_full()
            .min_w_0()
            .font_family(MONO)
            .text_size(scaled(12.))
            .line_height(scaled(LINE_HEIGHT));
        match &self.rows[i] {
            Row::File {
                path, notes, stats, ..
            } => {
                let notes = notes.join(" · ");
                let mut name = path.clone();
                if !notes.is_empty() {
                    name.push_str(", ");
                    name.push_str(&notes);
                }
                if *stats != (0, 0) {
                    name.push_str(&format!(", {} added, {} removed", stats.0, stats.1));
                }
                line.role(Role::Heading)
                    .aria_label(name)
                    .flex_wrap()
                    .gap_x(px(12.))
                    .when(i > 0, |s| s.mt(px(12.)))
                    .px(px(8.))
                    .py(px(5.))
                    .bg(rgb(HOVER))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.))
                            .text_color(rgb(TX))
                            .child(SelectableText::new("path", path.clone()).in_paint_order()),
                    )
                    .when(!notes.is_empty(), |s| {
                        s.child(div().min_w_0().text_color(rgb(MUTED)).child(notes))
                    })
                    .when(*stats != (0, 0), |s| {
                        s.child(timeline::stats(*stats).flex_none())
                    })
            }
            Row::Section(text) => line
                .px(px(8.))
                .py(px(3.))
                .text_color(rgb(DIM))
                .child(div().min_w_0().child(text.clone())),
            Row::Note(text) => line
                .pl(scaled(gutter + 16.))
                .pr(px(8.))
                .text_color(rgb(DIM))
                .child(div().min_w_0().child(text.clone())),
            Row::Line { sign, number, text } => {
                let (word, shown, color) = match sign {
                    '+' => ("Added", "+", Some(GREEN)),
                    '-' => ("Removed", "−", Some(RED)),
                    _ => ("Unchanged", "", None),
                };
                let place = number.map(|n| format!(" {n}")).unwrap_or_default();
                let text = expand(text);
                line.role(Role::Paragraph)
                    .aria_label(format!("{word} line{place}: {text}"))
                    .pr(px(8.))
                    .when_some(color, |s, color| s.bg(rgb(color).opacity(TINT)))
                    // An edge as well as a fill, so it does not rely on colour.
                    .when(picked, |s| {
                        s.bg(rgb(color.unwrap_or(TX)).opacity(PICKED))
                            .shadow(vec![BoxShadow::new(px(3.), px(0.), rgb(TX).into()).inset()])
                    })
                    .when(gutter > 0., |s| {
                        s.child(
                            div()
                                .flex_none()
                                .w(scaled(gutter))
                                .pr(scaled(6.))
                                .text_right()
                                .text_color(rgb(number_color(picked)))
                                .child(number.map(|n| n.to_string()).unwrap_or_default()),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .w(scaled(16.))
                            .pl(px(4.))
                            .text_color(rgb(if picked { TX } else { color.unwrap_or(DIM) }))
                            .child(shown),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(rgb(if color.is_some() { TX } else { MUTED }))
                            .child(
                                SelectableText::new("line", text)
                                    .in_paint_order()
                                    .highlights(colors.iter().cloned()),
                            ),
                    )
            }
        }
    }
}

/// One file of a patch.
pub(super) struct Part {
    pub path: String,
    pub notes: Vec<String>,
    pub stats: (usize, usize),
    pub diff: Diff,
}

struct Shown {
    text: SharedString,
    diff: Rc<Diff>,
    list: ListState,
}

/// A diff no taller than `max`, which scrolls inside itself.
pub(super) fn view(
    key: impl Into<SharedString>,
    text: &SharedString,
    max: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let key = ElementId::Name(key.into());
    let state = window.use_keyed_state(key.clone(), cx, |_, _| Shown {
        text: "".into(),
        diff: Default::default(),
        list: ListState::new(0, ListAlignment::Top, px(200.)),
    });
    if state.read(cx).text != *text {
        state.update(cx, |state, _| {
            state.text = text.clone();
            state.diff = Rc::new(Diff::parse(text));
            state.list.reset(state.diff.len());
        });
    }
    let (diff, list_state) = {
        let state = state.read(cx);
        (state.diff.clone(), state.list.clone())
    };
    let line = scaled(LINE_HEIGHT).to_pixels(window.rem_size());
    let frame = div().id(key).w_full().min_w_0().bg(rgb(BG));
    // Rows only grow by wrapping. This many always fill the height, so only
    // those in view need to be laid out.
    if line * diff.len() as f32 >= max {
        let rows = diff.clone();
        return frame.h(max).child(
            view::virtual_list(
                &list_state,
                line,
                list(list_state.clone(), move |i, _, _| rows.row(i)).size_full(),
            )
            .size_full(),
        );
    }
    frame.max_h(max).overflow_y_scroll().child(
        col()
            .w_full()
            .children((0..diff.len()).map(|i| diff.row(i))),
    )
}

#[cfg(test)]
mod tests {
    use super::{Diff, Row};

    /// Rows as short text, so a test reads like the view.
    fn read(text: &str) -> Vec<String> {
        Diff::parse(text)
            .rows
            .iter()
            .map(|row| match row {
                Row::File {
                    path, notes, stats, ..
                } => {
                    format!("{path} [{}] +{} -{}", notes.join(", "), stats.0, stats.1)
                }
                Row::Section(text) => format!("@ {text}"),
                Row::Note(text) => format!("# {text}"),
                Row::Line { sign, number, text } => {
                    let text = super::expand(text);
                    format!(
                        "{}{sign}{text}",
                        number.map_or("?".into(), |n| n.to_string())
                    )
                }
            })
            .collect()
    }

    #[test]
    fn numbers_lines_of_a_git_patch() {
        let patch = "diff --git a/src/a b.rs b/src/a b.rs\nindex 1..2 100644\n--- a/src/a b.rs\t\n+++ b/src/a b.rs\t\n@@ -9,3 +9,4 @@ fn main() {\n one\n-- two\n+++ two\n+\tthree\n\n@@ -40 +41 @@\n-x\n+y\n\\ No newline at end of file\n";
        assert_eq!(
            read(patch),
            [
                "src/a b.rs [] +3 -2",
                "@ Lines 9–12 · fn main() {",
                "9 one",
                "10-- two",
                "10+++ two",
                "11+    three",
                "12 ",
                "@ Line 41",
                "40-x",
                "41+y",
                "# No newline at end of file",
            ]
        );
        assert_eq!(Diff::parse(patch).totals(), (1, 3, 2));
    }

    #[test]
    fn names_files_and_says_why_nothing_is_shown() {
        let patch = "diff --git a/touched b/touched\ndiff --git a/new b/new\nnew file mode 100644\nindex 0..1\n--- /dev/null\n+++ b/new\n@@ -0,0 +1 @@\n+hi\ndiff --git a/old name b/name\nsimilarity index 100%\nrename from old name\nrename to name\ndiff --git a/logo.png b/logo.png\nindex 1..2 100644\nBinary files a/logo.png and b/logo.png differ\ndiff --git \"a/\\303\\251\\n\" \"b/\\303\\251\\n\"\nold mode 100644\nnew mode 100755\n* Unmerged path both.rs\ndiff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n";
        assert_eq!(
            read(patch),
            [
                "new [New file] +1 -0",
                "@ Line 1",
                "1+hi",
                "name [Renamed from old name] +0 -0",
                "logo.png [Binary file, not shown] +0 -0",
                "é\\u{a} [Now executable] +0 -0",
                "both.rs [Has conflicts] +0 -0",
                "gone [Deleted] +0 -1",
                "@ Line 1",
                "1-bye",
            ]
        );
    }

    #[test]
    fn reads_what_agents_send_without_inventing_numbers() {
        assert_eq!(
            read("/src/a.rs\n a\n-b\n+B\n@@ 2 unchanged lines @@\n \n+c\n\n/src/b.rs\n+x\n"),
            [
                "/src/a.rs [] +2 -1",
                "? a",
                "?-b",
                "?+B",
                "@ 2 unchanged lines",
                "? ",
                "?+c",
                "/src/b.rs [] +1 -0",
                "?+x",
            ]
        );
        assert_eq!(
            read("/src/a.rs\n\n/src/b.rs\n"),
            [
                "/src/a.rs [The agent didn’t send the changed lines] +0 -0",
                "/src/b.rs [The agent didn’t send the changed lines] +0 -0",
            ]
        );
        // The path above a patch and the patch name the same file.
        assert_eq!(
            read(
                "/w/src/a.rs\ndiff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\n"
            )[0],
            "/w/src/a.rs [] +1 -1"
        );
        assert_eq!(read("@@ -3 +3 @@\n-a\n+b\n")[1..], ["3-a", "3+b"]);
    }

    #[test]
    fn parts_keep_their_rows_and_colors_fit_the_text() {
        let patch = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n fn a() {\n-\tlet x = \"é\";\n+\tlet y = 2; // two\ndiff --git a/b.png b/b.png\nBinary files a/b.png and b/b.png differ\n";
        let parts = Diff::parse(patch).files();
        assert_eq!(parts.len(), 2);
        assert_eq!((parts[0].path.as_str(), parts[0].stats), ("a.rs", (1, 1)));
        assert_eq!(parts[1].notes, ["Binary file, not shown"]);
        assert_eq!(parts[1].diff.len(), 0);
        let diff = &parts[0].diff;
        assert_eq!(diff.section_at(0), Some("Lines 1–2"));
        // Quoting needs the real tab.
        assert_eq!(diff.line_at(2), Some(('-', Some(2), "\tlet x = \"é\";")));
        for light in [false, true] {
            let colors = diff.colors("rs", light);
            assert_eq!(colors.len(), diff.len());
            assert!(colors[0].is_empty() && colors[3].len() > 2);
            for (i, spans) in colors.iter().enumerate().skip(1) {
                let text = super::expand(diff.line_at(i).unwrap().2);
                assert!(spans.iter().all(|(r, _)| text.get(r.clone()).is_some()));
            }
        }
        assert!(diff.colors("nothing", false).is_empty());
        let new = Diff::added("a\n\nb");
        assert_eq!(new.line_at(2), Some(('+', Some(3), "b")));
        assert_eq!(Diff::added("").len(), 0);
    }

    #[test]
    fn hostile_and_cut_input_stays_readable() {
        assert_eq!(read(""), Vec::<String>::new());
        assert_eq!(read("+a\n"), ["?+a"]);
        let long = format!("a\n+{}\u{202e}x", "y".repeat(super::LINE_LIMIT));
        let rows = read(&long);
        assert!(
            rows[1].ends_with("… 2 more characters"),
            "{}",
            rows[1].len()
        );
        assert_eq!(read("a\n+\u{202e}x")[1], "?+\\u{202e}x");
        // A preview can stop anywhere.
        let patch =
            "diff --git a/é b/é\nindex 1..2\n--- a/é\n+++ b/é\n@@ -1,2 +1,2 @@ é\n é\n-é\n+é\n";
        for end in (0..=patch.len()).filter(|end| patch.is_char_boundary(*end)) {
            Diff::parse(&patch[..end]);
        }
        Diff::parse("@@ -18446744073709551615,2 +18446744073709551615,9 @@\n+a\n+b");
    }
}
