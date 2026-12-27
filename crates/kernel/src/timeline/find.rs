//! Find in conversation. Messages are indexed as the plain text they render to,
//! so a match never depends on Markdown syntax. Indexing and matching run off
//! the window thread and are kept per turn: streaming rescans only its own turn.
use super::*;
use content::{Marks, Spot};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use kernel_core::recall::pattern;
use regex::Regex;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Place {
    Prompt,
    /// A tool call's title, by its stable position in the turn.
    Tool(usize),
    Reply(usize),
}

struct Leaf {
    place: Place,
    doc: usize,
    leaf: usize,
    text: String,
}

#[derive(Clone, Copy)]
struct Hit {
    leaf: u32,
    nth: u32,
}

#[derive(Clone, Default)]
struct Indexed {
    bytes: usize,
    revision: Option<u64>,
    leaves: Arc<Vec<Leaf>>,
    // The query these hits answer.
    query: u64,
    hits: Arc<Vec<Hit>>,
}

/// The searchable parts of one turn, cheap to take on the window thread.
struct Source {
    prompt: SharedString,
    prompt_media: Vec<Media>,
    replies: Vec<(usize, SharedString, Vec<Media>)>,
    tools: Vec<(usize, String)>,
}

impl Source {
    fn new(message: &Message) -> Self {
        Self {
            prompt: match message.delivery() {
                Some((_, body)) => body.to_owned().into(),
                None => message.prompt.clone(),
            },
            prompt_media: message.prompt_media.clone(),
            replies: message.replies.clone(),
            tools: message
                .tools
                .iter()
                .enumerate()
                .filter(|(_, tool)| tool.category == "tool_call")
                .map(|(i, tool)| (i, tool.title.clone()))
                .collect(),
        }
    }

    // In reading order: activity comes before the reply that follows it.
    fn leaves(self) -> Vec<Leaf> {
        let mut found = Vec::new();
        let message = |place, text: &str, media: &[Media], found: &mut Vec<Leaf>| {
            let leaves = content::leaves(text, media);
            found.extend(leaves.into_iter().map(|(doc, leaf, text)| Leaf {
                place,
                doc,
                leaf,
                text,
            }));
        };
        message(Place::Prompt, &self.prompt, &self.prompt_media, &mut found);
        let mut tools = self.tools.into_iter().peekable();
        let title = |(i, text): (usize, String)| Leaf {
            place: Place::Tool(i),
            doc: 0,
            leaf: 0,
            text,
        };
        for (i, (position, text, media)) in self.replies.iter().enumerate() {
            while let Some(tool) = tools.next_if(|(i, _)| i < position) {
                found.push(title(tool));
            }
            message(Place::Reply(i), text, media, &mut found);
        }
        found.extend(tools.map(title));
        found
    }
}

struct Job {
    turn: usize,
    revision: u64,
    // Text that is already indexed only needs matching.
    source: Result<Arc<Vec<Leaf>>, Source>,
}

impl Job {
    fn run(self, pattern: &Regex, query: u64) -> (usize, Indexed) {
        let leaves = self
            .source
            .unwrap_or_else(|source| Arc::new(source.leaves()));
        let hits = leaves
            .iter()
            .enumerate()
            .flat_map(|(leaf, l)| {
                (0..pattern.find_iter(&l.text).count()).map(move |nth| Hit {
                    leaf: leaf as u32,
                    nth: nth as u32,
                })
            })
            .collect::<Vec<_>>();
        let bytes = hits.capacity() * size_of::<Hit>()
            + leaves.capacity() * size_of::<Leaf>()
            + leaves
                .iter()
                .map(|leaf| leaf.text.capacity())
                .sum::<usize>();
        (
            self.turn,
            Indexed {
                bytes,
                revision: Some(self.revision),
                leaves,
                query,
                hits: Arc::new(hits),
            },
        )
    }
}

/// Matches by turn, and the one the reader is on.
#[derive(Default)]
struct Results {
    bytes: usize,
    turns: Vec<Indexed>,
    total: usize,
    current: Option<(usize, usize)>,
    ordinal: usize,
}

impl Results {
    fn hits(&self, turn: usize) -> usize {
        self.turns.get(turn).map_or(0, |t| t.hits.len())
    }

    /// The first match at or after `turn`, else the closest one before it.
    fn nearest(&self, turn: usize) -> Option<(usize, usize)> {
        let turn = turn.min(self.turns.len());
        (turn..self.turns.len())
            .find(|&t| self.hits(t) > 0)
            .map(|t| (t, 0))
            .or_else(|| {
                let t = (0..turn).rev().find(|&t| self.hits(t) > 0)?;
                Some((t, self.hits(t) - 1))
            })
    }

    /// The neighbor of the active match, wrapping at both ends.
    fn neighbor(&self, forward: bool) -> Option<(usize, usize)> {
        let (turn, nth) = self.current?;
        // The current match survives eviction, but navigation waits for its index.
        self.turns.get(turn)?.hits.get(nth)?;
        if forward {
            if nth + 1 < self.hits(turn) {
                return Some((turn, nth + 1));
            }
            (turn + 1..self.turns.len())
                .chain(0..=turn)
                .find(|&t| self.hits(t) > 0)
                .map(|t| (t, 0))
        } else {
            if nth > 0 {
                return Some((turn, nth - 1));
            }
            (0..turn)
                .rev()
                .chain((turn..self.turns.len()).rev())
                .find(|&t| self.hits(t) > 0)
                .map(|t| (t, self.hits(t) - 1))
        }
    }

    fn select(&mut self, current: Option<(usize, usize)>) {
        self.current = current;
        self.total = self.turns.iter().map(|t| t.hits.len()).sum();
        self.ordinal = current.map_or(0, |(turn, nth)| {
            self.turns[..turn]
                .iter()
                .map(|t| t.hits.len())
                .sum::<usize>()
                + nth
                + 1
        });
    }

    /// The first match in one message.
    fn within(&self, turn: usize, place: Place) -> Option<(usize, usize)> {
        let indexed = self.turns.get(turn)?;
        let nth = indexed
            .hits
            .iter()
            .position(|hit| indexed.leaves[hit.leaf as usize].place == place)?;
        Some((turn, nth))
    }

    /// An edited message can lose the active match. Stay close to it.
    fn settled(&self, origin: usize) -> Option<(usize, usize)> {
        match self.current {
            Some((turn, nth)) if self.hits(turn) > 0 => Some((turn, nth.min(self.hits(turn) - 1))),
            Some((turn, _)) => self.nearest(turn),
            None => self.nearest(origin),
        }
    }

    fn target(&self, visit: u64) -> Option<(usize, Place, Spot)> {
        let (turn, nth) = self.current?;
        let indexed = self.turns.get(turn)?;
        let hit = indexed.hits.get(nth)?;
        let leaf = &indexed.leaves[hit.leaf as usize];
        let spot = Spot {
            doc: leaf.doc,
            leaf: leaf.leaf,
            nth: hit.nth as usize,
            visit,
        };
        Some((turn, leaf.place, spot))
    }
}

pub(super) struct Find {
    input: Entity<InputState>,
    // Where typing goes again after the search closes.
    back: Option<FocusHandle>,
    pattern: Option<Regex>,
    query: u64,
    results: Results,
    // The query that the results answer.
    counted: u64,
    // Results start at the turn being read when the search opened.
    origin: usize,
    // The message to go to first, when a search result led here.
    aim: Option<(usize, Place)>,
    visit: u64,
    shown: u64,
    task: Option<Task<()>>,
    _input: Subscription,
}

impl Find {
    pub(super) fn index_bytes(&self) -> usize {
        self.results.bytes
    }

    pub(super) fn release_index(&mut self) {
        self.task = None;
        // Preserve the query and current match. refind rebuilds the index
        // when the timeline returns, including any changes made meanwhile.
        self.results.turns = Vec::new();
        self.results.bytes = 0;
    }

    fn count(&self) -> SharedString {
        match (&self.pattern, self.results.total) {
            (None, _) => "".into(),
            (_, _) if self.counted == 0 => "Searching…".into(),
            (_, 0) => "No matches".into(),
            (_, total) => format!("{} of {total}", self.results.ordinal).into(),
        }
    }
}

impl Timeline {
    /// Open the search, or return to it with its text selected.
    pub(in super::super) fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(window, cx);
        if let Some(find) = &self.find {
            find.input.update(cx, |input, cx| {
                input.focus(window, cx);
                let end = input.value().len();
                input.set_selected_range(0..end, cx);
            });
        }
        cx.notify();
    }

    /// Show the matches for `query`, starting at the message that contains
    /// `text`. Typing stays in the composer. False when that message isn't here.
    pub(in super::super) fn reveal(
        &mut self,
        query: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let aim = self.turns.iter().enumerate().rev().find_map(|(i, turn)| {
            let reply = turn.replies.iter().rposition(|(_, r, _)| r.contains(text));
            reply
                .map(Place::Reply)
                .or_else(|| turn.prompt.contains(text).then_some(Place::Prompt))
                .map(|place| (i, place))
        });
        self.open_find(window, cx);
        let Some(find) = &mut self.find else {
            return false;
        };
        find.aim = aim;
        if let Some((turn, _)) = aim {
            find.origin = turn;
            // The match can be in text that is not shown, such as a link.
            self.list.pause_following_tail();
            self.list.scroll_to(ListOffset {
                item_ix: turn,
                offset_in_item: px(0.),
            });
        }
        let input = find.input.clone();
        input.update(cx, |input, cx| {
            input.set_value(query.to_owned(), window, cx)
        });
        self.search(query, cx);
        aim.is_some()
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.turns.is_empty() {
            return;
        }
        if self.find.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Find in messages and tool titles")
            });
            let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value();
                    this.search(&text, cx);
                }
            });
            let top = self.list.logical_scroll_top().item_ix;
            self.find = Some(Find {
                input,
                back: window.focused(cx),
                pattern: None,
                query: 0,
                results: Results::default(),
                counted: 0,
                origin: top.min(self.turns.len() - 1),
                aim: None,
                visit: 0,
                shown: 0,
                task: None,
                _input: subscription,
            });
            // The bar takes its height from the top of the list. Keep the
            // text under the reader where it is.
            if !self.list.is_following_tail() {
                self.list.scroll_by(px(find_height(window)));
            }
        }
    }

    /// Whether the matches still answer an earlier query.
    pub fn searching(&self) -> bool {
        let find = self.find.as_ref();
        find.is_some_and(|find| find.task.is_some() || find.counted != find.query)
    }

    pub fn found_any(&self) -> bool {
        self.find.as_ref().is_some_and(|f| f.results.total > 0)
    }

    /// Whether the keyboard is in the search field, which then handles Esc.
    pub fn finding(&self, window: &Window, cx: &App) -> bool {
        self.find
            .as_ref()
            .is_some_and(|find| find.input.focus_handle(cx).is_focused(window))
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = self.find.take() else {
            return;
        };
        if !self.list.is_following_tail() {
            self.list.scroll_by(px(-find_height(window)));
        }
        match find.back {
            Some(focus) => focus.focus(window, cx),
            None => window.blur(cx),
        }
        cx.notify();
    }

    fn search(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        find.pattern = pattern(text);
        find.query += 1;
        find.results.current = None;
        if find.pattern.is_none() {
            find.counted = 0;
            find.results.total = 0;
        }
        self.refind(cx);
        cx.notify();
    }

    /// Bring results up to date with the transcript and the query.
    pub(super) fn refind(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        // The running pass calls back here when it lands.
        if find.task.is_some() {
            return;
        }
        let Some(pattern) = find.pattern.clone() else {
            return;
        };
        let indexed = &mut find.results.turns;
        if indexed.len() > self.turns.len() {
            for turn in indexed.drain(self.turns.len()..) {
                find.results.bytes -= turn.bytes;
            }
        }
        indexed.resize_with(self.turns.len(), Default::default);
        let query = find.query;
        let jobs: Vec<_> = self
            .turns
            .iter()
            .zip(indexed)
            .enumerate()
            .filter_map(|(turn, (message, indexed))| {
                let fresh = indexed.revision == Some(message.revision);
                (!fresh || indexed.query != query).then(|| Job {
                    turn,
                    revision: message.revision,
                    source: if fresh {
                        Ok(indexed.leaves.clone())
                    } else {
                        Err(Source::new(message))
                    },
                })
            })
            .collect();
        if jobs.is_empty() {
            self.found(cx);
            return;
        }
        find.task = Some(cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(async move {
                    jobs.into_iter()
                        .map(|job| job.run(&pattern, query))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(find) = &mut this.find {
                    find.task = None;
                    // The index can arrive after the last transcript revision.
                    for (turn, indexed) in done {
                        if let Some(slot) = find.results.turns.get_mut(turn) {
                            find.results.bytes -= slot.bytes;
                            find.results.bytes += indexed.bytes;
                            *slot = indexed;
                        }
                    }
                    this.refind(cx);
                }
            });
        }));
    }

    fn found(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let first = find.counted != find.query;
        find.counted = find.query;
        let aim = find.aim.take();
        let current = aim
            .and_then(|(turn, place)| find.results.within(turn, place))
            .or_else(|| find.results.settled(find.origin));
        find.results.select(current);
        if first {
            self.visit_match(cx);
        }
        cx.notify();
    }

    pub(in super::super) fn find_step(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(find) = &mut self.find else {
            self.find(window, cx);
            return;
        };
        if let Some(next) = find.results.neighbor(forward) {
            find.results.select(Some(next));
            self.visit_match(cx);
        }
    }

    // Unfold what hides the match, mount its turn, then let the matching line
    // report where it landed.
    fn visit_match(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        find.visit += 1;
        let Some((turn, place, _)) = find.results.target(find.visit) else {
            return;
        };
        self.list.pause_following_tail();
        if let Place::Tool(i) = place
            && let Some(message) = self.turns.get_mut(turn)
            && message.unfold(i)
        {
            self.list.remeasure_items(turn..turn + 1);
        }
        let viewport = self.list.viewport_bounds();
        let mounted = self
            .list
            .bounds_for_item(turn)
            .is_some_and(|b| b.top() < viewport.bottom() && b.bottom() > viewport.top());
        if !mounted {
            self.list.scroll_to(ListOffset {
                item_ix: turn,
                offset_in_item: px(0.),
            });
        }
        cx.notify();
    }

    /// Called while a match is laid out, so scrolling waits for the next frame.
    pub(in super::super) fn show_match(
        this: &WeakEntity<Self>,
        visit: u64,
        line: Bounds<Pixels>,
        window: &mut Window,
    ) {
        let this = this.clone();
        window.on_next_frame(move |_, cx| {
            let _ = this.update(cx, |this, cx| {
                let Some(find) = &mut this.find else { return };
                if find.visit != visit || find.shown == visit {
                    return;
                }
                find.shown = visit;
                let view = this.list.viewport_bounds();
                let margin = px(24.).min(view.size.height * 0.2);
                if line.top() < view.top() + margin || line.bottom() > view.bottom() - margin {
                    let goal = view.top() + view.size.height * 0.35;
                    this.list.scroll_by(line.top() - goal);
                    cx.notify();
                }
            });
        });
    }

    /// How to paint matches in one message, or nothing while not searching.
    pub(super) fn marks(&self, turn: usize, place: Place, cx: &Context<Self>) -> Option<Marks> {
        let find = self.find.as_ref()?;
        Some(Marks {
            pattern: find.pattern.clone()?,
            current: find
                .results
                .target(find.visit)
                .filter(|(t, p, _)| (*t, *p) == (turn, place))
                .map(|(_, _, spot)| spot),
            owner: cx.weak_entity(),
        })
    }

    pub(super) fn find_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let find = self.find.as_ref()?;
        let count = find.count();
        let none = find.results.total == 0;
        let step = |id: &'static str, name, label: &'static str, forward| {
            ui::icon_button(id, name, label)
                .shortcut(shortcuts::keys(&palette::Command::FindStep(forward)))
                .disabled(none)
                .on_click(cx.listener(move |this, _, w, cx| this.find_step(forward, w, cx)))
        };
        let previous = step("find-previous", "arrow-up", "Previous match", false);
        let next = step("find-next", "arrow-down", "Next match", true);
        Some(
            row()
                .id("find")
                .role(Role::Search)
                .aria_label("Find in conversation")
                .flex_none()
                .w_full()
                .h(px(find_height(window)))
                .justify_center()
                .px(edge(window))
                .bg(rgb(PANEL))
                .border_b_1()
                .border_color(rgb(LINE))
                .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let Some(find) = &this.find else { return };
                    let key = &event.keystroke;
                    let input = find.input.read(cx);
                    let typing = input.focus_handle(cx).is_focused(window);
                    if typing && input.is_composing() {
                        return;
                    }
                    match key.key.as_str() {
                        "escape" => this.close_find(window, cx),
                        "enter" if typing => this.find_step(!key.modifiers.shift, window, cx),
                        "up" | "down" if typing => this.find_step(key.key == "down", window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                    window.prevent_default();
                }))
                .child(
                    row()
                        .w_full()
                        .max_w(px(COLUMN))
                        .gap(px(4.))
                        .child(icon("search", 14., MUTED))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&find.input)
                                    .appearance(false)
                                    .bordered(false)
                                    .focus_bordered(false)
                                    .text_size(scaled(if compact(window) { 15. } else { 13. })),
                            ),
                        )
                        .child(
                            mono()
                                .id("find-count")
                                .role(Role::Status)
                                .aria_label(count.clone())
                                .flex_none()
                                .px(px(6.))
                                .text_color(rgb(if none { MUTED } else { TX }))
                                .child(count),
                        )
                        .child(previous)
                        .child(next)
                        .child(
                            ui::icon_button("find-close", "x", "Close search")
                                .shortcut(shortcuts::format("escape"))
                                .on_click(cx.listener(|this, _, w, cx| this.close_find(w, cx))),
                        ),
                ),
        )
    }
}

fn find_height(window: &Window) -> f32 {
    if compact(window) || cfg!(mobile) {
        52.
    } else {
        44.
    }
}

impl Message {
    /// Open the groups around a tool call. Returns whether anything changed.
    fn unfold(&mut self, i: usize) -> bool {
        // Activity is divided by replies, then by entries that aren't context.
        let start = self
            .replies
            .iter()
            .map(|(position, ..)| *position)
            .filter(|position| *position <= i)
            .max()
            .unwrap_or(0);
        let first = |tools: &[Activity], fits: fn(&Activity) -> bool| {
            (start..i)
                .rev()
                .find(|&j| !fits(&tools[j]))
                .map_or(start, |j| j + 1)
        };
        let context = first(&self.tools, Activity::is_context);
        let run = first(&self.tools, |tool| tool.category == "tool_call");
        let changed = self.tools[context].context_open != Some(true) || !self.tools[run].run_open;
        self.tools[context].context_open = Some(true);
        self.tools[run].run_open = true;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(title: &str) -> Activity {
        Activity {
            category: "tool_call",
            title: title.into(),
            ..Default::default()
        }
    }

    fn results(query: &str, messages: &[Message]) -> Results {
        let pattern = pattern(query).unwrap();
        let mut results = Results {
            turns: messages
                .iter()
                .enumerate()
                .map(|(turn, message)| {
                    let job = Job {
                        turn,
                        revision: 0,
                        source: Err(Source::new(message)),
                    };
                    job.run(&pattern, 1).1
                })
                .collect(),
            ..Default::default()
        };
        results.select(results.nearest(0));
        results
    }

    #[::core::prelude::v1::test]
    fn matches_rendered_text_in_reading_order() {
        let message = Message {
            prompt: "Fix the **Parser**".into(),
            tools: vec![tool("Read parser.rs"), tool("Edit parser.rs")],
            replies: vec![
                (1, "Reading.".into(), vec![]),
                (
                    2,
                    "The par**ser** and `parser`\n\n```rs\nparser()\n```".into(),
                    vec![],
                ),
            ],
            ..Default::default()
        };
        let mut found = results("PARSER", &[message]);
        let mut places = vec![];
        for _ in 0..found.total {
            let (_, place, spot) = found.target(0).unwrap();
            places.push((place, spot.leaf, spot.nth, found.ordinal));
            let next = found.neighbor(true);
            found.select(next);
        }
        assert_eq!(
            places,
            [
                (Place::Prompt, 0, 0, 1),
                (Place::Tool(0), 0, 0, 2),
                (Place::Tool(1), 0, 0, 3),
                (Place::Reply(1), 0, 0, 4),
                (Place::Reply(1), 0, 1, 5),
                (Place::Reply(1), 1, 0, 6),
            ]
        );
        assert_eq!(found.ordinal, 1, "wraps to the first match");
        assert!(pattern("  ").is_none());
        assert!(pattern("a.c").unwrap().find("abc").is_none());
        assert!(pattern("a  b").unwrap().is_match("A\nB"));
    }

    #[::core::prelude::v1::test]
    fn navigation_starts_where_the_reader_is_and_survives_edits() {
        let say = |text: &str| Message {
            prompt: text.to_owned().into(),
            ..Default::default()
        };
        let mut found = results("x", &[say("x x"), say("-"), say("x"), say("-")]);
        assert_eq!(found.nearest(1), Some((2, 0)));
        assert_eq!(found.nearest(3), Some((2, 0)));
        assert_eq!(found.nearest(99), Some((2, 0)));
        assert_eq!(found.neighbor(false), Some((2, 0)));
        found.select(Some((0, 1)));
        assert_eq!(found.neighbor(true), Some((2, 0)));
        found.turns[0] = Indexed::default();
        assert_eq!(found.settled(0), Some((2, 0)));
        assert_eq!(results("missing", &[say("x")]).current, None);
    }

    #[::core::prelude::v1::test]
    fn a_match_in_folded_activity_opens_only_its_own_groups() {
        let thought = || Activity {
            category: "thought",
            ..Default::default()
        };
        let mut message = Message {
            tools: vec![tool("a"), tool("b"), thought(), tool("c"), tool("d")],
            replies: vec![(1, "Next".into(), vec![])],
            ..Default::default()
        };
        assert!(message.unfold(4));
        assert!(!message.unfold(4));
        assert_eq!(message.tools[1].context_open, Some(true));
        assert!(message.tools[3].run_open);
        assert!(!message.tools[0].run_open && !message.tools[1].run_open);
        assert_eq!(message.tools[0].context_open, None);
    }

    #[::core::prelude::v1::test]
    fn ten_thousand_turns_are_searched_quickly() {
        let turn: Value = serde_json::from_str(include_str!("../../bench/turn.json")).unwrap();
        let pattern = pattern("anchor").unwrap();
        let start = Instant::now();
        let mut index = Vec::new();
        for turn in (0..10_000).map(|n| Message {
            prompt: format!("{n}. {}", turn["prompt"].as_str().unwrap()).into(),
            replies: vec![(0, turn["reply"].as_str().unwrap().to_owned().into(), vec![])],
            ..Default::default()
        }) {
            let source = Err(Source::new(&turn));
            index.push(
                Job {
                    turn: 0,
                    revision: 0,
                    source,
                }
                .run(&pattern, 1)
                .1,
            );
        }
        let indexing = start.elapsed();
        let start = Instant::now();
        let pattern = super::pattern("virtual").unwrap();
        for turn in &index {
            let source = Ok(turn.leaves.clone());
            Job {
                turn: 0,
                revision: 0,
                source,
            }
            .run(&pattern, 2);
        }
        let matching = start.elapsed();
        eprintln!("indexed in {indexing:?}, matched in {matching:?}");
        assert!(matching < indexing, "a new query reuses the index");
    }
}
