//! Tool output as the tool wrote it: every line, space and character, in
//! monospace. Only what a terminal would act on instead of print is acted on
//! here. The source stays untouched, so that copying it is exact.
use super::*;

/// Characters of one line that are laid out. Generated files can hold a
/// megabyte on one line.
const LINE_LIMIT: usize = 10_000;
/// Output up to this size is one block of text. More is laid out in view only.
const WHOLE_LINES: usize = 200;
const WHOLE_BYTES: usize = 32 * 1024;
/// Lines and bytes in one piece of a long output. A piece is also what a
/// selection can hold at once while its neighbors are out of view.
const PIECE_LINES: usize = 50;
const PIECE_BYTES: usize = 16 * 1024;
/// Advance of one character of the 12 px monospace font, and its line height.
const COLUMN: f32 = 7.3;
const LINE_HEIGHT: f32 = 19.;
const TAB: usize = 4;

/// What happens to a line that is wider than its panel.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Wrap {
    /// It keeps its place, and the panel scrolls sideways.
    Never,
    /// It wraps when nothing in the text depends on columns.
    Prose,
    Always,
}

/// Whether some line is wider than most panels.
pub(crate) fn wide(text: &str) -> bool {
    text.lines().any(|line| line.len() > 72)
}

#[derive(Clone, Copy)]
pub(crate) struct Exact {
    /// A command wrote it, so a carriage return starts the line again.
    pub console: bool,
    pub wrap: Wrap,
    pub height: Pixels,
}

/// The colors that both themes can show on any ground with enough contrast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Hue {
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Faint,
}

impl Hue {
    #[cfg(test)]
    pub(crate) const ALL: [Hue; 7] = [
        Hue::Red,
        Hue::Green,
        Hue::Yellow,
        Hue::Blue,
        Hue::Magenta,
        Hue::Cyan,
        Hue::Faint,
    ];

    pub(crate) fn color(self) -> Rgba {
        let pick = |dark, light| rgb(if is_light() { light } else { dark });
        match self {
            Hue::Red => rgb(RED),
            Hue::Green => rgb(GREEN),
            Hue::Yellow => rgb(AMBER),
            Hue::Blue => pick(0x93c0e8, 0x1d5f9c),
            Hue::Magenta => pick(0xb9a9ec, 0x6243ad),
            Hue::Cyan => pick(0x7fcfd0, 0x14646b),
            Hue::Faint => rgb(MUTED),
        }
    }

    /// The eight colors of a terminal. White and black are the text itself.
    fn basic(n: u16) -> Option<Hue> {
        Some(match n {
            1 => Hue::Red,
            2 => Hue::Green,
            3 => Hue::Yellow,
            4 => Hue::Blue,
            5 => Hue::Magenta,
            6 => Hue::Cyan,
            _ => return None,
        })
    }

    fn nearest(r: u16, g: u16, b: u16) -> Option<Hue> {
        let (high, low) = (r.max(g).max(b), r.min(g).min(b));
        if high - low < 40 {
            // A middle gray is meant to stand back.
            return (60..190).contains(&high).then_some(Hue::Faint);
        }
        let middle = low + (high - low) / 2;
        Some(match (r > middle, g > middle, b > middle) {
            (true, true, _) => Hue::Yellow,
            (true, _, true) => Hue::Magenta,
            (_, true, true) => Hue::Cyan,
            (true, ..) => Hue::Red,
            (_, true, _) => Hue::Green,
            _ => Hue::Blue,
        })
    }

    fn indexed(n: u16) -> Option<Hue> {
        match n {
            8 => Some(Hue::Faint),
            0..=15 => Hue::basic(n % 8),
            16..=231 => {
                let n = n - 16;
                let level = |v: u16| if v == 0 { 0 } else { 55 + v * 40 };
                Hue::nearest(level(n / 36), level(n / 6 % 6), level(n % 6))
            }
            _ => {
                let gray = 8 + n.saturating_sub(232) * 10;
                Hue::nearest(gray, gray, gray)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Style {
    ink: Option<Hue>,
    ground: Option<Hue>,
    bold: bool,
    dim: bool,
}

impl Style {
    /// Apply the numbers of an `ESC [ … m` sequence.
    fn set(&mut self, codes: &str) {
        let mut codes = codes.split([';', ':']).map(|n| n.parse().unwrap_or(0u16));
        while let Some(code) = codes.next() {
            match code {
                0 => *self = Style::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                22 => (self.bold, self.dim) = (false, false),
                30 => self.ink = Some(Hue::Faint),
                31..=37 => self.ink = Hue::basic(code - 30),
                39 => self.ink = None,
                41..=47 => self.ground = Hue::basic(code - 40),
                40 | 49 => self.ground = None,
                90 => self.ink = Some(Hue::Faint),
                91..=97 => self.ink = Hue::basic(code - 90),
                100..=107 => self.ground = Hue::basic(code - 100),
                38 | 48 => {
                    let mut next = || codes.next().unwrap_or(0);
                    let hue = match next() {
                        5 => Hue::indexed(next()),
                        2 => Hue::nearest(next().min(255), next().min(255), next().min(255)),
                        _ => None,
                    };
                    if code == 38 {
                        self.ink = hue;
                    } else {
                        self.ground = hue.filter(|h| *h != Hue::Faint);
                    }
                }
                _ => {}
            }
        }
    }

    /// A colored ground becomes the color of the text, which is always readable.
    fn highlight(self) -> HighlightStyle {
        let hue = self.ground.or(self.ink).or(self.dim.then_some(Hue::Faint));
        HighlightStyle {
            color: hue.map(|h| h.color().into()),
            font_weight: (self.bold || self.ground.is_some()).then_some(FontWeight::BOLD),
            ..Default::default()
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Shown {
    text: String,
    spans: Vec<(Range<usize>, Style)>,
}

impl Shown {
    fn new(source: &str, console: bool) -> Self {
        let mut shown = Shown {
            text: String::with_capacity(source.len()),
            spans: Vec::new(),
        };
        let mut style = Style::default();
        for line in source.split_inclusive('\n') {
            let (line, end) = match line.strip_suffix('\n') {
                Some(line) => (line.strip_suffix('\r').unwrap_or(line), "\n"),
                None => (line, ""),
            };
            if line.chars().any(|c| c.is_control() && c != '\t') {
                shown.act(line, console, &mut style);
            } else {
                shown.push(line, style);
            }
            shown.text.push_str(end);
        }
        // The end of the last line is not another line.
        if shown.text.ends_with('\n') {
            shown.text.pop();
        }
        shown
    }

    fn push(&mut self, line: &str, style: Style) {
        let start = self.text.len();
        match line.char_indices().nth(LINE_LIMIT) {
            Some((cut, _)) => {
                self.text.push_str(&line[..cut]);
                self.color(start, style);
                self.more(line[cut..].chars().count());
            }
            None => {
                self.text.push_str(line);
                self.color(start, style);
            }
        }
    }

    fn color(&mut self, start: usize, style: Style) {
        let end = self.text.len();
        if end > start && style != Style::default() {
            self.spans.push((start..end, style));
        }
    }

    fn more(&mut self, count: usize) {
        self.text.push_str(&format!(
            "… {count} more character{}",
            if count == 1 { "" } else { "s" }
        ));
    }

    fn cells(&mut self, cells: &mut Vec<(char, Style)>) {
        let hidden = cells.len().saturating_sub(LINE_LIMIT);
        cells.truncate(LINE_LIMIT);
        for run in cells.chunk_by(|a, b| a.1 == b.1) {
            let start = self.text.len();
            self.text.extend(run.iter().map(|(c, _)| *c));
            self.color(start, run[0].1);
        }
        if hidden > 0 {
            self.more(hidden);
        }
        cells.clear();
    }

    fn put(cells: &mut Vec<(char, Style)>, at: &mut usize, c: char, style: Style) {
        while cells.len() < *at {
            cells.push((' ', Style::default()));
        }
        if *at == cells.len() {
            cells.push((c, style));
        } else {
            cells[*at] = (c, style);
        }
        *at += 1;
    }

    /// Write one line the way a terminal does.
    fn act(&mut self, line: &str, console: bool, style: &mut Style) {
        let mut cells: Vec<(char, Style)> = Vec::new();
        let mut at = 0usize;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                // Without a terminal it is only another way to end a line.
                '\r' if !console => {
                    self.cells(&mut cells);
                    self.text.push('\n');
                    at = 0;
                }
                '\r' => at = 0,
                '\u{8}' => at = at.saturating_sub(1),
                '\u{7}' => {}
                '\u{1b}' => match chars.next() {
                    Some('[') => {
                        let mut codes = String::new();
                        let mut end = None;
                        for c in chars.by_ref() {
                            if ('\u{40}'..='\u{7e}').contains(&c) {
                                end = Some(c);
                                break;
                            }
                            codes.push(c);
                        }
                        // Enough for any line that is shown.
                        let count = || codes.parse().unwrap_or(1usize).clamp(1, LINE_LIMIT);
                        match end {
                            Some('m') if !codes.starts_with(['?', '>', '<', '=']) => {
                                style.set(&codes)
                            }
                            Some('K') if codes == "2" => cells.clear(),
                            Some('K') if codes == "1" => {
                                let past = at.min(cells.len());
                                cells[..past].fill((' ', Style::default()));
                            }
                            Some('K') => cells.truncate(at),
                            Some('G') => at = count() - 1,
                            Some('C') => at = (at + count()).min(LINE_LIMIT - 1),
                            Some('D') => at = at.saturating_sub(count()),
                            _ => {}
                        }
                    }
                    // A title or a link target, up to a bell or a string end.
                    Some(']' | 'P' | 'X' | '^' | '_') => {
                        while let Some(c) = chars.next() {
                            if c == '\u{7}' {
                                break;
                            }
                            if c == '\u{1b}' {
                                chars.next_if_eq(&'\\');
                                break;
                            }
                        }
                    }
                    Some('(' | ')' | '*' | '+' | '#' | '%') => {
                        chars.next();
                    }
                    _ => {}
                },
                c if c.is_control() && c != '\t' => {
                    for c in c.escape_default() {
                        Self::put(&mut cells, &mut at, c, *style);
                    }
                }
                c => Self::put(&mut cells, &mut at, c, *style),
            }
        }
        self.cells(&mut cells);
    }

    /// Lines and the widest of them, in columns.
    fn size(&self) -> (usize, usize) {
        let width = |line: &str| {
            line.chars().fold(0, |at, c| match c {
                '\t' => (at / TAB + 1) * TAB,
                // Wide scripts and emoji take two columns.
                c if c >= '\u{1100}' => at + 2,
                _ => at + 1,
            })
        };
        self.text
            .split('\n')
            .fold((0, 0), |(n, widest), line| (n + 1, widest.max(width(line))))
    }

    /// Whole lines, in pieces that are cheap to lay out.
    fn pieces(&self) -> Vec<Range<usize>> {
        let mut pieces = Vec::new();
        let (mut start, mut end, mut lines) = (0, 0, 0);
        for line in self.text.split_inclusive('\n') {
            if lines == PIECE_LINES || (lines > 0 && end + line.len() - start > PIECE_BYTES) {
                pieces.push(start..end);
                (start, lines) = (end, 0);
            }
            end += line.len();
            lines += 1;
        }
        if lines > 0 {
            pieces.push(start..end);
        }
        pieces
    }
}

/// Whether wrapping would lose nothing but the width: no indentation, no
/// columns and no table.
fn wraps(text: &str) -> bool {
    if !text.contains('\n') {
        return true;
    }
    text.lines().all(|line| {
        !line.starts_with([' ', '\t']) && !line.contains(['\t', '|']) && !line.contains("  ")
    })
}

struct State {
    source: SharedString,
    light: bool,
    console: bool,
    wraps: bool,
    widest: usize,
    pieces: Vec<(SharedString, Highlights)>,
    long: bool,
    list: ListState,
}

impl Default for State {
    fn default() -> Self {
        State {
            source: "".into(),
            light: false,
            console: false,
            wraps: true,
            widest: 0,
            pieces: vec![],
            long: false,
            list: ListState::new(0, ListAlignment::Top, px(200.)),
        }
    }
}

impl State {
    fn stale(&self, source: &str, console: bool) -> bool {
        self.light != is_light() || self.console != console || self.source.as_ref() != source
    }

    fn replace(&mut self, source: SharedString, console: bool) {
        let shown = Shown::new(&source, console);
        let (lines, widest) = shown.size();
        self.long = lines > WHOLE_LINES || shown.text.len() > WHOLE_BYTES;
        self.wraps = wraps(&shown.text);
        self.widest = widest;
        let ranges = if self.long {
            shown.pieces()
        } else {
            vec![0..shown.text.len()]
        };
        let old = self.pieces.len();
        let mut spans = shown.spans.iter().peekable();
        self.pieces = ranges
            .into_iter()
            .map(|range| {
                let mut colors = Highlights::new();
                // A span never crosses a line, so it belongs to one piece.
                while let Some((span, style)) = spans.next_if(|(span, _)| span.start < range.end) {
                    let span = span.start - range.start..span.end - range.start;
                    colors.push((span, style.highlight()));
                }
                let text = &shown.text[range];
                let text = text
                    .strip_suffix('\n')
                    .filter(|_| self.long)
                    .unwrap_or(text);
                (text.to_owned().into(), colors)
            })
            .collect();
        // Output that grows keeps the reader in place.
        let new = self.pieces.len();
        if self.console == console && old > 0 && new >= old {
            self.list.splice(old - 1..old, new - old + 1);
        } else {
            self.list.reset(new);
        }
        (self.source, self.console, self.light) = (source, console, is_light());
    }
}

/// Show `source` exactly. Its parsed form lasts while the row is mounted.
pub(crate) fn view(
    key: String,
    source: SharedString,
    how: Exact,
    window: &mut Window,
    cx: &mut Context<Timeline>,
) -> AnyElement {
    let key = ElementId::from(SharedString::from(key));
    let state = window.use_keyed_state(key.clone(), cx, |_, _| State::default());
    if state.read(cx).stale(&source, how.console) {
        state.update(cx, |state, _| state.replace(source, how.console));
    }
    let entity = state.clone();
    let state = state.read(cx);
    let text = |(text, colors): &(SharedString, Highlights)| {
        SelectableText::new("body", text.clone())
            .in_paint_order()
            .highlights(colors.iter().cloned())
    };
    let frame = div()
        .id(key)
        .w_full()
        .min_w_0()
        .font_family(MONO)
        // The font would draw an arrow for a dash and an angle bracket.
        .font_features(FontFeatures::disable_ligatures())
        .text_size(scaled(12.))
        .line_height(scaled(LINE_HEIGHT));
    let wrap = match how.wrap {
        Wrap::Never => false,
        Wrap::Prose => state.wraps && !state.long,
        Wrap::Always => true,
    };
    if !state.long {
        return frame
            .max_h(how.height)
            .map(|el| {
                if wrap {
                    el.overflow_y_scroll()
                } else {
                    el.overflow_scroll().whitespace_nowrap()
                }
            })
            .children(state.pieces.iter().map(text))
            .into_any_element();
    }
    let list_state = state.list.clone();
    let line = scaled(LINE_HEIGHT).to_pixels(window.rem_size());
    let rows = list(list_state.clone(), move |i, _, cx| {
        div()
            .id(i)
            .w_full()
            .children(entity.read(cx).pieces.get(i).map(text))
            .into_any_element()
    });
    frame
        .h(how.height)
        .when(!wrap, |el| {
            el.overflow_x_scroll()
                .restrict_scroll_to_axis()
                .whitespace_nowrap()
        })
        .child(
            view::virtual_list(&list_state, line * PIECE_LINES as f32, rows.size_full())
                .h_full()
                .min_w_full()
                .when(!wrap, |el| {
                    el.w(scaled(state.widest.min(2 * LINE_LIMIT) as f32 * COLUMN))
                }),
        )
        .into_any_element()
}

/// Bytes of a failure that are searched for its cause, counted from the end. As
/// much as is kept of what a command prints.
const SEARCHED: usize = 256 * 1024;

/// Some lines of a failure, as plain text for a glance.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Excerpt {
    pub text: SharedString,
    /// Which lines these are, unless they are all of them.
    pub note: SharedString,
    /// Lines in the whole output.
    pub lines: usize,
}

/// How plainly a line says that something went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Clue {
    None,
    /// Names what failed.
    Failure,
    /// Names an error, which usually comes with the reason.
    Error,
}

/// A hint, not a verdict: this only looks for a few words. It reads every line
/// of an output, so it makes no copies.
fn clue(line: &str) -> Clue {
    let text = line.trim();
    if text.ends_with(" ok") || text.starts_with(['✓', '✔']) || text.starts_with("PASS") {
        return Clue::None;
    }
    let mut found = if text.starts_with(['✗', '✘', '✖', '×', '❌']) || text.starts_with("not ok")
    {
        Clue::Failure
    } else {
        Clue::None
    };
    let bytes = line.as_bytes();
    let mut at = 0;
    let mut before = "";
    while at < bytes.len() {
        if !bytes[at].is_ascii_alphanumeric() {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_alphanumeric() {
            at += 1;
        }
        let word = &line[start..at];
        // Part of a name, such as `error.rs`, `src/error/` or `last_error`.
        let joined = |b: Option<&u8>| matches!(b, Some(b'_' | b'-' | b'/' | b'\\'));
        let named = joined(start.checked_sub(1).and_then(|i| bytes.get(i)))
            || joined(bytes.get(at))
            || (bytes.get(at) == Some(&b'.')
                && bytes.get(at + 1).is_some_and(u8::is_ascii_alphanumeric));
        let none = matches!(before, "0" | "no" | "No" | "without");
        before = word;
        if named || none || word.len() < 3 {
            continue;
        }
        let is = |known: &str| word.eq_ignore_ascii_case(known);
        if is("error")
            || is("errors")
            || is("fatal")
            || is("panicked")
            || is("exception")
            || word == "ERR"
            || word.ends_with("Error")
            || word.ends_with("Exception")
        {
            return Clue::Error;
        }
        if is("failed") || is("failure") || is("failures") || word == "FAIL" {
            found = Clue::Failure;
        }
    }
    found
}

/// The lines from the first one that names an error, or else a failure. When no
/// line does, the last ones. `partial` output has lost its beginning.
pub(crate) fn excerpt(source: &str, count: usize, partial: bool) -> Excerpt {
    const WIDTH: usize = 240;
    let source = source.trim_end();
    if source.is_empty() {
        return Excerpt::default();
    }
    let cut = source.ceil_char_boundary(source.len().saturating_sub(SEARCHED));
    let cut = match source[cut..].find('\n') {
        Some(line) if cut > 0 => cut + line + 1,
        _ => cut,
    };
    let above = source.as_bytes()[..cut].iter();
    let above = above.filter(|b| **b == b'\n').count();
    let shown = Shown::new(&source[cut..], true).text;
    let lines: Vec<_> = shown.split('\n').map(str::trim_end).collect();
    let mut from = None;
    let mut best = Clue::None;
    for (i, line) in lines.iter().enumerate() {
        let clue = clue(line);
        if clue > best {
            (from, best) = (Some(i), clue);
        }
        if best == Clue::Error {
            break;
        }
    }
    let filled = |i: &usize| !lines[*i].trim().is_empty();
    let mut kept: Vec<usize> = match from {
        Some(from) => (from..lines.len()).filter(filled).take(count).collect(),
        None => vec![],
    };
    // Close to the end, what comes before fills the space.
    let first = kept.first().copied().unwrap_or(lines.len());
    let more = (0..first).rev().filter(filled).take(count - kept.len());
    kept.extend(more);
    kept.sort_unstable();
    let (Some(&first), Some(&last)) = (kept.first(), kept.last()) else {
        return Excerpt::default();
    };
    let text = kept
        .iter()
        .map(|&i| match lines[i].char_indices().nth(WIDTH) {
            Some((cut, _)) => format!("{}…", &lines[i][..cut]),
            None => lines[i].to_owned(),
        });
    let text = text.collect::<Vec<_>>().join("\n");
    let total = above + lines.len();
    let of = if partial {
        format!("{total} kept lines")
    } else {
        format!("{total} lines")
    };
    let all = !partial && above == 0 && (0..lines.len()).filter(filled).count() == kept.len();
    let note = if all {
        String::new()
    } else if from.is_some() {
        let (first, last) = (above + first + 1, above + last + 1);
        format!("Likely cause, lines {first}–{last} of {of}")
    } else {
        format!("Last {} of {of}", kept.len())
    };
    Excerpt {
        text: text.into(),
        note: note.into(),
        lines: total,
    }
}

/// The text inside a code fence that wraps all of a tool's output. Harnesses
/// add one so that Markdown keeps the lines.
pub(crate) fn unwrap_fence(text: &str) -> Option<&str> {
    let ticks = text.bytes().take_while(|b| *b == b'`').count();
    if ticks < 3 {
        return None;
    }
    let fence = &text[..ticks];
    let (info, rest) = text[ticks..].split_once('\n')?;
    if info.contains('`') {
        return None;
    }
    let inner = rest.trim_end_matches('\n').strip_suffix(fence)?;
    let inner = match inner.strip_suffix('\n') {
        Some(inner) => inner,
        None if inner.is_empty() => inner,
        None => return None,
    };
    let closed = inner
        .lines()
        .any(|line| line.trim_start().starts_with(fence));
    (!closed).then_some(inner)
}

#[cfg(test)]
mod tests {
    use super::{Clue, Hue, LINE_LIMIT, PIECE_LINES, Shown, State, excerpt, unwrap_fence, wraps};

    fn shown(source: &str) -> String {
        Shown::new(source, true).text
    }

    #[test]
    fn plain_output_keeps_every_character() {
        for text in [
            "src/a.rs:41\nsrc/a.rs:88\nsrc/b.rs:17",
            "  indented\n\tand\ttabbed\n\n\n    # not a heading\n* not a list",
            "name   size\n----   ----\na      1 | 2",
            "<b>&amp;</b> [link](x) `code` ~~~ ``` \\n",
            "héllo 日本 💡\u{200d}",
        ] {
            assert_eq!(shown(text), text);
            assert_eq!(Shown::new(text, false).text, text);
        }
        assert_eq!(shown("a\n"), "a", "no empty last line");
        assert_eq!(shown("a\r\n\r\nb\r\n"), "a\n\nb");
    }

    #[test]
    fn a_terminal_acts_on_what_it_does_not_print() {
        assert_eq!(shown("  1%\r 50%\r100%\ndone"), "100%\ndone");
        assert_eq!(shown("Downloading\rDone\u{1b}[K\n"), "Done");
        assert_eq!(shown("abc\r\u{1b}[2Kx"), "x");
        assert_eq!(shown("spin |\u{8}/\u{8}-"), "spin -");
        assert_eq!(shown("a\u{1b}[3Cb\u{1b}[1Gc"), "c   b");
        assert_eq!(
            shown("\u{1b}]8;;https://a.b\u{7}link\u{1b}]8;;\u{1b}\\ \u{1b}(Bok"),
            "link ok"
        );
        assert_eq!(shown("nul\0"), "nul\\u{0}");
        // Unfinished sequences don't swallow the next line.
        assert_eq!(shown("a\u{1b}[31\nb\u{1b}]0;t\nc\u{1b}"), "a\nb\nc");
        // A file with old line ends has lines, not a progress bar.
        assert_eq!(Shown::new("a\rb\rc", false).text, "a\nb\nc");
        assert_eq!(shown(&format!("\u{1b}[{}Cx", usize::MAX)).len(), LINE_LIMIT);
    }

    #[test]
    fn colors_cover_their_text_and_carry_over_lines() {
        let shown = Shown::new(
            "\u{1b}[1;31merror\u{1b}[0m: no\n\u{1b}[32ma\nb\u{1b}[39m c \u{1b}[41mFAIL\u{1b}[m",
            true,
        );
        assert_eq!(shown.text, "error: no\na\nb c FAIL");
        let spans: Vec<_> = shown
            .spans
            .iter()
            .map(|(range, style)| (&shown.text[range.clone()], style.ink, style.bold))
            .collect();
        assert_eq!(
            spans,
            [
                ("error", Some(Hue::Red), true),
                ("a", Some(Hue::Green), false),
                ("b", Some(Hue::Green), false),
                ("FAIL", None, false),
            ]
        );
        assert_eq!(shown.spans[3].1.ground, Some(Hue::Red));
        assert_eq!(Hue::indexed(196), Some(Hue::Red));
        assert_eq!(Hue::indexed(244), Some(Hue::Faint));
        assert_eq!(Hue::indexed(255), None);
        assert_eq!(Hue::nearest(80, 140, 250), Some(Hue::Blue));
        assert_eq!(Hue::nearest(250, 170, 40), Some(Hue::Yellow));
    }

    #[test]
    fn long_output_is_cut_into_whole_lines_and_nothing_is_lost() {
        let source: String = (0..1234).map(|i| format!("line {i}\n")).collect();
        let shown = Shown::new(&source, true);
        let pieces = shown.pieces();
        assert_eq!(pieces.len(), 1234usize.div_ceil(PIECE_LINES));
        assert_eq!(shown.size(), (1234, 9));
        let joined: String = pieces.iter().map(|r| &shown.text[r.clone()]).collect();
        assert_eq!(joined + "\n", source);
        let mut state = State::default();
        state.replace(source.clone().into(), true);
        assert!(state.long && state.list.item_count() == pieces.len());
        // Pieces join with a line break when they are copied together.
        let copied: Vec<_> = state.pieces.iter().map(|(text, _)| text.as_ref()).collect();
        assert_eq!(copied.join("\n") + "\n", source);
        let grown = source + &"more\n".repeat(200);
        state.replace(grown.into(), true);
        assert_eq!(state.list.item_count(), state.pieces.len());
        state.replace("short".into(), true);
        assert!(!state.long && state.pieces.len() == 1);
    }

    #[test]
    fn a_huge_line_says_what_is_left_out() {
        let line = "x".repeat(LINE_LIMIT + 5);
        assert!(shown(&line).ends_with("x… 5 more characters"));
        assert!(shown(&format!("\u{1b}[31m{line}")).ends_with("x… 5 more characters"));
    }

    #[test]
    fn only_text_without_columns_wraps() {
        assert!(wraps(
            "Permission denied: the folder is outside the workspace."
        ));
        assert!(wraps("One sentence.\n\nAnother one."));
        assert!(!wraps("a\n  b"));
        assert!(!wraps("name  size\na     1"));
        assert!(!wraps("| a | b |\n| 1 | 2 |"));
    }

    fn why(source: &str) -> (String, String) {
        let found = excerpt(source, 5, false);
        (found.text.to_string(), found.note.to_string())
    }

    #[test]
    fn a_failure_shows_the_first_error_and_says_what_it_leaves_out() {
        let build = "Compiling thiserror v1.0\nCompiling src/error.rs\n\u{1b}[1;31merror\u{1b}[0m[E0308]: mismatched types\n  --> a.rs:88:21\n\n   |\n88 | x\n   | ^ expected `u32`\n\nwarning: unused\nerror: could not compile";
        let (text, note) = why(build);
        assert_eq!(
            text,
            "error[E0308]: mismatched types\n  --> a.rs:88:21\n   |\n88 | x\n   | ^ expected `u32`"
        );
        assert_eq!(note, "Likely cause, lines 3–8 of 11 lines");
        // The reason is worth more than the name of the test that failed.
        let test = "running 6 tests\ntest error_is_shown ... ok\ntest late ... FAILED\ntest a ... ok\ntest b ... ok\n\nthread 'late' panicked at a.rs:4:\nleft: 1\nright: 2\n\ntest result: FAILED. 5 passed; 1 failed";
        assert!(
            why(test)
                .0
                .starts_with("test b ... ok\nthread 'late' panicked")
        );
        // An error in the last lines comes with what led to it.
        let trace = "a\nTraceback (most recent call last):\n  File \"a.py\", line 1\n    f()\n  File \"b.py\", line 9\nValueError: no";
        let (text, note) = why(trace);
        assert!(text.starts_with("Traceback") && text.ends_with("ValueError: no"));
        assert_eq!(note, "Likely cause, lines 2–6 of 6 lines");
    }

    #[test]
    fn a_failing_line_is_never_left_out_for_passing_ones() {
        let mut lines: Vec<_> = (0..3000).map(|i| format!("PASS case {i}")).collect();
        let (text, note) = why(&lines.join("\n"));
        assert_eq!(text.lines().next_back(), Some("PASS case 2999"));
        assert_eq!(note, "Last 5 of 3000 lines");
        lines[1200] = "FAIL case 1200".into();
        let (text, note) = why(&lines.join("\n"));
        assert!(text.starts_with("FAIL case 1200\n"));
        assert_eq!(note, "Likely cause, lines 1201–1205 of 3000 lines");
        // The search ends somewhere, but the numbers count every line.
        lines[1200] = format!("FAIL case 1200{}", "x".repeat(super::SEARCHED));
        lines[0] = "error: too far up".into();
        assert!(why(&lines.join("\n")).1.starts_with("Last 5 of 3000"));
        let kept = excerpt("a\nerror: b", 5, true);
        assert_eq!(kept.note, "Likely cause, lines 1–2 of 2 kept lines");
    }

    #[test]
    fn only_words_that_say_so_are_a_clue() {
        for (line, expected) in [
            ("src/a.c:3:5: error: expected ';'", Clue::Error),
            ("src/a.ts(3,5): error TS2322: Type", Clue::Error),
            ("npm ERR! code ELIFECYCLE", Clue::Error),
            ("E   AssertionError: assert 1 == 2", Clue::Error),
            ("java.lang.IllegalStateException: x", Clue::Error),
            ("fatal: not a git repository", Clue::Error),
            ("--- FAIL: TestX (0.00s)", Clue::Failure),
            ("not ok 3 - parses", Clue::Failure),
            ("  ✗ keeps the hold", Clue::Failure),
            ("  2 failed", Clue::Failure),
            ("Finished with 0 errors, 0 failed", Clue::None),
            ("test shows_the_error ... ok", Clue::None),
            ("PASS src/error.test.ts", Clue::None),
            ("Compiling error-chain v0.12", Clue::None),
            ("mirrors", Clue::None),
        ] {
            assert_eq!(super::clue(line), expected, "{line}");
        }
    }

    #[test]
    fn an_excerpt_of_everything_has_nothing_to_add() {
        assert_eq!(
            why("one\n\n\u{1b}[31mtwo\u{1b}[0m  \n\n"),
            ("one\ntwo".into(), "".into())
        );
        assert_eq!(why("  \n\n"), ("".into(), "".into()));
        assert_eq!(why(&"é".repeat(5000)).0.chars().count(), 241);
    }

    #[test]
    fn only_a_fence_around_everything_is_removed() {
        assert_eq!(unwrap_fence("```console\n  a\n\nb\n```"), Some("  a\n\nb"));
        assert_eq!(
            unwrap_fence("````\n```\nx\n```\n````\n"),
            Some("```\nx\n```")
        );
        assert_eq!(unwrap_fence("```\n```"), Some(""));
        assert_eq!(unwrap_fence("```\na\n```\ntext\n```\nb\n```"), None);
        assert_eq!(unwrap_fence("```\na\n``` and more"), None);
        assert_eq!(unwrap_fence("```inline```"), None);
        assert_eq!(unwrap_fence("plain"), None);
    }
}
