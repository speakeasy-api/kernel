//! Native transcript documents. The list retains parsed blocks only while a
//! message is mounted. Syntax analysis never runs on the window thread.
use super::*;
use crate::transcript::{Media, MediaKind};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui_kit::base::{
    SelectableText,
    text::{
        MarkdownNode, MarkdownParseContext, MarkdownPlugin, RangeHighlight, RenderedText,
        SelectionFormat, TextView, TextViewState, TextViewStyle, markdown_ast,
    },
};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use regex::Regex;
use std::{collections::HashMap, ops::Range, sync::Arc};

pub(super) mod output;
pub(super) mod syntax;

pub(super) type Highlights = Vec<(Range<usize>, HighlightStyle)>;
type Code = (SharedString, SharedString);

#[derive(Default)]
struct Rich {
    text: String,
    spans: Highlights,
    links: Vec<(Range<usize>, String)>,
    source: Option<Range<usize>>,
    inline_code: bool,
    definitions: Vec<(String, String)>,
    depth: usize,
    marker: Option<Marker>,
}

// Drawn, or plain digits. iOS substitutes emoji for many geometric symbols.
#[derive(Debug, PartialEq)]
enum Marker {
    Bullet,
    Number(String),
    Task(bool),
}

impl Marker {
    fn element(&self) -> AnyElement {
        let line = row().h(scaled(24.65)).justify_center();
        match self {
            Marker::Bullet => line
                .child(div().size(px(4.)).bg(rgb(MUTED)))
                .into_any_element(),
            Marker::Number(text) => div()
                .text_center()
                .whitespace_nowrap()
                .text_color(rgb(MUTED))
                .child(text.clone())
                .into_any_element(),
            Marker::Task(done) => line
                .child(
                    row()
                        .id("task")
                        .role(Role::Image)
                        .aria_label(if *done { "Done" } else { "Not done" })
                        .size(px(13.))
                        .justify_center()
                        .border_1()
                        .border_color(rgb(MUTED))
                        .when(*done, |s| s.child(icon("check", 11., TX))),
                )
                .into_any_element(),
        }
    }
}

/// Every occurrence of a search in one piece of rendered text, and which of
/// them, if any, is the match the reader is on.
#[derive(Clone)]
pub(super) struct Marks {
    pub pattern: Regex,
    pub current: Option<Spot>,
    pub owner: WeakEntity<Timeline>,
}

/// Leaves are counted in document order, before media splits a message into
/// several documents and within each of them.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Spot {
    pub doc: usize,
    pub leaf: usize,
    pub nth: usize,
    /// Changes whenever the reader asks to see the match again.
    pub visit: u64,
}

impl Marks {
    fn document(&self, doc: usize) -> Marks {
        Marks {
            current: self.current.filter(|spot| spot.doc == doc),
            ..self.clone()
        }
    }

    fn leaf(&self, leaf: usize) -> Marks {
        Marks {
            current: self.current.filter(|spot| spot.leaf == leaf),
            ..self.clone()
        }
    }

    fn ranges(&self, text: &str) -> (Vec<Range<usize>>, Option<usize>) {
        let ranges: Vec<_> = self.pattern.find_iter(text).map(|m| m.range()).collect();
        let current = self
            .current
            .filter(|_| !ranges.is_empty())
            .map(|spot| spot.nth.min(ranges.len() - 1));
        (ranges, current)
    }

    // The active match is inverted, so it doesn't rely on hue.
    fn colors(current: bool) -> (Rgba, Option<Rgba>) {
        if current {
            (rgb(TX), Some(rgb(BG)))
        } else {
            (rgb(EDGE), None)
        }
    }

    fn styles(ranges: &[Range<usize>], current: Option<usize>) -> Highlights {
        ranges
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, range)| {
                let (background, color) = Marks::colors(current == Some(i));
                let style = HighlightStyle {
                    background_color: Some(background.into()),
                    color: color.map(Into::into),
                    ..Default::default()
                };
                (range, style)
            })
            .collect()
    }

    /// A one-line title. Its row reports the position instead of the text.
    pub(super) fn title(&self, text: String) -> StyledText {
        let (ranges, current) = self.ranges(&text);
        StyledText::new(text).with_highlights(Marks::styles(&ranges, current))
    }

    /// Text that shows its matches and reports where the active one landed.
    pub(super) fn text(
        this: Option<&Marks>,
        id: &'static str,
        text: SharedString,
        spans: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> SelectableText {
        let found = this.map(|marks| (marks, marks.ranges(&text)));
        let Some((marks, (ranges, current))) = found.filter(|(_, (r, _))| !r.is_empty()) else {
            return SelectableText::new(id, text)
                .in_paint_order()
                .highlights(spans);
        };
        let hits = Marks::styles(&ranges, current);
        // A new identity repeats the reveal when the same match is visited again.
        let visit = marks.current.map_or(0, |spot| spot.visit);
        let id: ElementId = if current.is_some() {
            (id, visit as usize).into()
        } else {
            id.into()
        };
        let mut element = SelectableText::new(id, text)
            .in_paint_order()
            .highlights(combine_highlights(spans, hits));
        if let Some(current) = current {
            let owner = marks.owner.clone();
            element =
                element
                    .reveal_range(ranges[current].clone())
                    .on_reveal(move |line, window, _| {
                        Timeline::show_match(&owner, visit, line, window)
                    });
        }
        element
    }
}

/// The text a reader can find in a message, in the order [`render_acp`] draws it.
pub(super) fn leaves(text: &str, media: &[Media]) -> Vec<(usize, usize, String)> {
    let mut found = Vec::new();
    let mut add = |doc, source: &str| {
        let mut leaf = 0;
        for block in parse(source) {
            let mut push = |text| {
                found.push((doc, leaf, text));
                leaf += 1;
            };
            match block {
                Block::Prose { body, .. } => push(body.text),
                Block::Code((_, code)) => push(code.to_string()),
                Block::Table(table) => table
                    .rows
                    .into_iter()
                    .flatten()
                    .for_each(|cell| push(cell.text)),
                Block::Image { .. } | Block::Rule => {}
            }
        }
    };
    let mut offset = 0;
    for (doc, item) in media.iter().enumerate() {
        if let Some(before) = text.get(offset..item.range.start) {
            add(doc, before);
        }
        offset = item.range.end;
    }
    if let Some(rest) = text.get(offset..) {
        add(media.len(), rest);
    }
    found
}

impl Rich {
    fn markdown(&self, source: &str) -> Option<String> {
        if !self.inline_code && self.links.is_empty() {
            return None;
        }
        let mut text = source.get(self.source.clone()?)?.to_owned();
        // The virtualized paragraph may be far from its [id]: definition.
        for (id, target) in &self.definitions {
            text.push_str("\n\n[");
            text.push_str(id);
            text.push_str("]: <");
            text.push_str(target);
            text.push('>');
        }
        Some(text)
    }

    fn push(&mut self, text: &str, style: HighlightStyle) {
        let start = self.text.len();
        self.text.push_str(text);
        if !text.is_empty() && style != HighlightStyle::default() {
            self.spans.push((start..self.text.len(), style));
        }
    }
}

#[derive(Default)]
struct Table {
    rows: Vec<Vec<Rich>>,
    alignments: Vec<pulldown_cmark::Alignment>,
    columns: std::cell::OnceCell<Vec<Column>>,
}

struct Column {
    minimum: f32,
    growth: f32,
}

impl Table {
    // Compute intrinsic sizes at the default text size once per parsed table. Use the same flex bases in
    // every row so wrapped prose cannot push a numeric column out of alignment.
    fn measure(&self, window: &Window) -> Vec<Column> {
        let Some(headers) = self.rows.first() else {
            return vec![];
        };
        headers
            .iter()
            .enumerate()
            .map(|(i, header)| {
                let text: SharedString = header.text.replace('\n', " ").into();
                let mut face = font(SANS);
                face.weight = FontWeight::BOLD;
                let run = TextRun {
                    len: text.len(),
                    font: face,
                    color: rgb(TX).into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let width = f32::from(
                    window
                        .text_system()
                        .shape_line(text, px(13.5), &[run], None)
                        .width,
                );
                let longest = self
                    .rows
                    .iter()
                    .skip(1)
                    .filter_map(|row| row.get(i))
                    .map(|cell| cell.text.chars().take(72).count())
                    .max()
                    .unwrap_or(0) as f32;
                let minimum = (width.ceil() + 19.)
                    .clamp(54., 300.)
                    .max((longest * 7.5 + 16.).min(112.));
                Column {
                    minimum,
                    growth: (longest * 7. + 16. - minimum).max(18.),
                }
            })
            .collect()
    }

    fn render(
        &self,
        source: &str,
        marks: Option<&Marks>,
        leaf: &mut usize,
        window: &Window,
        cx: &Context<Timeline>,
    ) -> Stateful<Div> {
        let columns = self.columns.get_or_init(|| self.measure(window));
        let mut table = col()
            .w_full()
            .min_w(scaled(columns.iter().map(|c| c.minimum).sum::<f32>()))
            .text_size(scaled(13.5))
            .line_height(scaled(21.));
        for (r, cells) in self.rows.iter().enumerate() {
            let mut tr = div()
                .id(("row", r))
                .flex()
                .w_full()
                .border_b_1()
                .border_color(rgb(if r == 0 { EDGE } else { LINE }))
                .when(r == 0, |s| {
                    s.font_weight(FontWeight::BOLD).text_color(rgb(TX))
                });
            for (i, (cell, column)) in cells.iter().zip(columns).enumerate() {
                let marks = marks.map(|m| m.leaf(*leaf + i));
                let cell = prose(cell, source, marks.as_ref(), cx)
                    .id(("cell", i))
                    .flex_basis(scaled(column.minimum))
                    .flex_grow(column.growth)
                    .flex_shrink_0()
                    .pr(px(16.))
                    .py(px(6.));
                tr = tr.child(match self.alignments.get(i) {
                    Some(pulldown_cmark::Alignment::Right) => cell.text_right(),
                    Some(pulldown_cmark::Alignment::Center) => cell.text_center(),
                    _ => cell,
                });
            }
            *leaf += cells.len();
            table = table.child(tr);
        }
        div().id("table").w_full().overflow_x_scroll().child(table)
    }
}

enum Block {
    Prose {
        body: Rich,
        heading: u8,
        quote: bool,
    },
    Code(Code),
    Table(Table),
    Image {
        source: Arc<str>,
        alt: String,
    },
    Rule,
}

fn parse(markdown: &str) -> Vec<Block> {
    let mut blocks = vec![];
    let mut body = Rich::default();
    let mut heading = 0;
    let mut quote = false;
    let mut style = HighlightStyle::default();
    let mut strong_depth = 0;
    let mut code = None;
    let mut image = None;
    let mut link = None;
    let mut lists: Vec<Option<u64>> = vec![];
    let mut table = Table::default();
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for (event, range) in Parser::new_ext(markdown, options).into_offset_iter() {
        // Preserve the exact inline source for GPUI Kit's native inline flow.
        // Block markers, including the list marker, are laid out separately.
        if code.is_none()
            && image.is_none()
            && matches!(
                event,
                Event::Text(_)
                    | Event::Code(_)
                    | Event::SoftBreak
                    | Event::HardBreak
                    | Event::InlineHtml(_)
                    | Event::Start(
                        Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. }
                    )
            )
        {
            let span = body.source.get_or_insert_with(|| range.clone());
            span.end = span.end.max(range.end);
            body.depth = lists.len();
        }
        match event {
            Event::Start(Tag::Heading { level, .. }) => heading = level as u8,
            Event::Start(Tag::BlockQuote(_)) => quote = true,
            Event::End(TagEnd::BlockQuote(_)) => quote = false,
            Event::Start(Tag::List(n)) => lists.push(n),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                if !body.text.is_empty() {
                    blocks.push(Block::Prose {
                        body: std::mem::take(&mut body),
                        heading,
                        quote,
                    });
                }
                body.marker = Some(if let Some(Some(n)) = lists.last_mut() {
                    let marker = format!("{n}.");
                    *n = n.saturating_add(1);
                    Marker::Number(marker)
                } else {
                    Marker::Bullet
                });
            }
            Event::TaskListMarker(done) => body.marker = Some(Marker::Task(done)),
            Event::Start(Tag::Strong) => {
                strong_depth += 1;
                style.font_weight = Some(FontWeight::BOLD);
                if link.is_none() {
                    style.color = Some(rgb(TX).into());
                }
            }
            Event::End(TagEnd::Strong) => {
                strong_depth -= 1;
                if strong_depth > 0 {
                    continue;
                }
                style.font_weight = None;
                if link.is_none() {
                    style.color = None;
                }
            }
            Event::Start(Tag::Emphasis) => style.font_style = Some(FontStyle::Italic),
            Event::End(TagEnd::Emphasis) => style.font_style = None,
            Event::Start(Tag::Strikethrough) => {
                style.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                })
            }
            Event::End(TagEnd::Strikethrough) => style.strikethrough = None,
            Event::Start(Tag::Link { dest_url, id, .. }) => {
                if let Some(target) = link_target(&dest_url) {
                    if !id.is_empty()
                        && !id.contains(['\n', '\r', ']'])
                        && !dest_url.contains(['\n', '\r', '>'])
                    {
                        body.definitions
                            .push((id.into_string(), dest_url.into_string()));
                    }
                    style.color = Some(rgb(TX).into());
                    link = Some((body.text.len(), target));
                }
            }
            Event::End(TagEnd::Link) => {
                style.color = (strong_depth > 0).then(|| rgb(TX).into());
                if let Some((start, target)) = link.take()
                    && start < body.text.len()
                {
                    body.links.push((start..body.text.len(), target));
                }
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                link = None;
                if !body.text.is_empty() {
                    blocks.push(Block::Prose {
                        body: std::mem::take(&mut body),
                        heading,
                        quote,
                    });
                }
                image = Some((dest_url.into_string(), String::new()))
            }
            Event::End(TagEnd::Image) => {
                if let Some((src, alt)) = image.take() {
                    blocks.push(Block::Image {
                        source: src.into(),
                        alt,
                    });
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let label = match kind {
                    CodeBlockKind::Indented => "",
                    CodeBlockKind::Fenced(ref info) => syntax::fence_language(info),
                };
                code = Some((SharedString::from(label.to_owned()), String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, mut text)) = code.take() {
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    blocks.push(Block::Code((lang, text.into())));
                }
            }
            Event::Start(Tag::Table(alignments)) => table.alignments = alignments,
            Event::Start(Tag::TableHead | Tag::TableRow) => table.rows.push(vec![]),
            Event::End(TagEnd::TableCell) => {
                if let Some(row) = table.rows.last_mut() {
                    row.push(std::mem::take(&mut body));
                }
            }
            Event::End(TagEnd::Table) => blocks.push(Block::Table(std::mem::take(&mut table))),
            Event::InlineHtml(s)
                if matches!(s.to_ascii_lowercase().as_str(), "<br>" | "<br/>" | "<br />") =>
            {
                body.text.push('\n')
            }
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => {
                if let Some((_, text)) = &mut code {
                    text.push_str(&s);
                } else if let Some((_, alt)) = &mut image {
                    alt.push_str(&s);
                } else {
                    body.push(&s, style);
                }
            }
            Event::Code(s) => {
                body.inline_code = true;
                body.push(
                    &s,
                    HighlightStyle {
                        color: Some(rgb(TX).into()),
                        ..style
                    },
                )
            }
            Event::SoftBreak => body.text.push(' '),
            Event::HardBreak => body.text.push('\n'),
            Event::Rule => blocks.push(Block::Rule),
            Event::End(
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::HtmlBlock | TagEnd::Item,
            ) => {
                if !body.text.is_empty() {
                    blocks.push(Block::Prose {
                        body: std::mem::take(&mut body),
                        heading,
                        quote,
                    });
                }
                heading = 0;
            }
            _ => {}
        }
    }
    blocks
}

pub(super) fn diff_colors(source: &str) -> Highlights {
    let mut spans = Vec::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let end = offset + line.len();
        let color = match line.as_bytes().first() {
            Some(b'+') => Some(GREEN),
            Some(b'-') => Some(RED),
            Some(b'@') => Some(AMBER),
            _ => None,
        };
        if let Some(color) = color {
            spans.push((
                offset..end,
                HighlightStyle {
                    color: Some(rgb(color).into()),
                    ..Default::default()
                },
            ));
        }
        offset = end;
    }
    spans
}

fn highlight((language, source): &Code, light: bool) -> Highlights {
    let Some(mut highlighter) = syntax::Highlighter::new(language, light) else {
        return Vec::new();
    };
    highlighter.batch(source, usize::MAX).0
}

#[derive(Default)]
struct Document {
    light: bool,
    source: String,
    blocks: Vec<Block>,
    colors: HashMap<Code, Highlights>,
    pending: HashMap<Code, Task<()>>,
}
impl Document {
    fn replace(&mut self, text: &str, cx: &mut Context<Self>) {
        let light = is_light();
        if self.light != light {
            self.light = light;
            self.colors.clear();
            self.pending.clear();
        }
        self.source.clear();
        self.source.push_str(text);
        self.blocks = parse(text);
        let visible = |key: &Code| {
            self.blocks
                .iter()
                .any(|b| matches!(b, Block::Code(code) if code == key))
        };
        self.colors.retain(|k, _| visible(k));
        self.pending.retain(|k, _| visible(k));
        for block in &self.blocks {
            let Block::Code(code) = block else { continue };
            if code.0.is_empty()
                || code.1.len() > 1024 * 1024
                || self.colors.contains_key(code)
                || self.pending.contains_key(code)
            {
                continue;
            }
            if matches!(code.0.as_ref(), "diff" | "patch") {
                self.colors.insert(code.clone(), diff_colors(&code.1));
                continue;
            }
            let key = code.clone();
            let task = cx.spawn(async move |this, cx| {
                // Coalesce updates to an unfinished fence; replacing it drops the task.
                cx.background_executor()
                    .timer(Duration::from_millis(70))
                    .await;
                let input = key.clone();
                let spans = cx
                    .background_spawn(async move { highlight(&input, light) })
                    .await;
                let _ = this.update(cx, |doc, cx| {
                    doc.pending.remove(&key);
                    doc.colors.insert(key, spans);
                    cx.notify();
                });
            });
            self.pending.insert(code.clone(), task);
        }
    }
}

// An inline object participates in the same line layout and selection as
// surrounding prose. The secondary action is not part of the copied text.
struct FileLinks {
    owner: WeakEntity<Timeline>,
    definitions: Vec<(String, String)>,
}

impl MarkdownPlugin for FileLinks {
    fn name(&self) -> &str {
        "kernel-file"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let url = match node {
            markdown_ast::Node::Link(link) => link.url.as_str(),
            markdown_ast::Node::LinkReference(link) => {
                let id = link.label.as_deref().unwrap_or(&link.identifier);
                &self
                    .definitions
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(id))?
                    .1
            }
            _ => return None,
        };
        let target = link_target(url)?;
        if external_link(&target) {
            return None;
        }
        Some(MarkdownNode::new(self.name(), target).text(node.to_string()))
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(("file", node.source_range().map_or(0, |r| r.start)))
            .child(FileChip {
                owner: self.owner.clone(),
                target: node.data::<String>().unwrap().clone(),
                label: node.as_text().to_owned(),
            })
    }
}

#[derive(IntoElement)]
struct FileChip {
    owner: WeakEntity<Timeline>,
    target: String,
    label: String,
}

pub(super) fn file_icon(kind: &str, color: u32) -> Svg {
    macro_rules! path {
        ($shape:literal) => { concat!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" stroke-linecap="round"><path d=""#, $shape, r#""/></svg>"#).as_bytes() };
    }
    let data = match kind {
        "play" => path!("M6 4l13 8-13 8z"),
        "pause" => path!("M6 5h3v14H6z M15 5h3v14h-3z"),
        "loading" => path!("M5 12h1 M12 12h1 M19 12h1"),
        "music" => path!(
            "M9 17V5l12-2v12 M9 17a3.5 3 0 1 1-7 0 3.5 3 0 1 1 7 0 M21 15a3.5 3 0 1 1-7 0 3.5 3 0 1 1 7 0 M9 9l12-2"
        ),
        "html" => path!("M2 4h20v16H2z M2 9h20 M6 6.5h1 M10 6.5h1"),
        "image" => path!("M2 3h20v18H2z M2 17l6-6 5 5 3-3 6 6 M16 8h1"),
        "pdf" => path!("M5 2h9l5 5v15H5z M14 2v6h5 M8 17q7-12 4-8t4 6q-7-2-8 2"),
        _ => path!("M5 2h9l5 5v15H5z M14 2v6h5 M9 13h6 M9 17h4"),
    };
    svg()
        .size(px(16.))
        .flex_none()
        .data(data)
        .text_color(rgb(color))
}

impl RenderOnce for FileChip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            owner,
            target,
            label,
        } = self;
        let kind = file_links::kind(target.split('#').next().unwrap_or(&target));
        let color = match kind {
            "html" => {
                if is_light() {
                    0x1d5f9c
                } else {
                    0x93c0e8
                }
            }
            "image" => {
                if is_light() {
                    0x25693a
                } else {
                    0x9fd6ab
                }
            }
            "pdf" => RED,
            _ => {
                if is_light() {
                    0x6243ad
                } else {
                    0xb9a9ec
                }
            }
        };
        let max_label = (window.viewport_size().width - px(170.)).clamp(px(80.), px(300.));
        let copied = window.use_state(cx, |_, _| None::<Instant>);
        let copying = copied.read(cx).is_some();
        let open = owner.clone();
        let href = target.clone();
        row()
            .gap(px(2.))
            .flex_none()
            .line_height(scaled(20.))
            .child(
                ui::control("open-file", Role::Link, format!("Open {label}"))
                    .gap(px(4.))
                    .pl(px(3.))
                    .pr(px(5.))
                    .h(px(21.))
                    .text_size(scaled(14.5))
                    .font_weight(FontWeight::MEDIUM)
                    .border_1()
                    .rounded(px(4.))
                    .border_color(rgb(color).opacity(0.18))
                    .bg(rgb(color).opacity(0.1))
                    .text_color(rgb(color))
                    .hover(move |s| s.border_color(rgb(color)))
                    .when(kind == "audio", |row| {
                        row.child(audio::Button {
                            owner: owner.clone(),
                            source: audio::Source::Path(target.clone()),
                        })
                    })
                    .when(kind != "audio", |row| row.child(file_icon(kind, color)))
                    .child(div().max_w(max_label).truncate().child(label))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = open.update(cx, |_, cx| cx.emit(TimelineEvent::Open(href.clone())));
                    }),
            )
            .child(
                ui::control("copy-path", Role::Button, "Copy path")
                    .when(copying, |s| s.label("Copied"))
                    .tooltip(move |w, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(if copying {
                            "Copied"
                        } else {
                            "Copy path"
                        })
                        .build(w, cx)
                    })
                    .size(px(20.))
                    .mr(px(-3.))
                    .justify_center()
                    .hover(|s| s.bg(rgb(EDGE)))
                    .child(icon(if copying { "check" } else { "copy" }, 13., MUTED))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let Ok(Some(path)) =
                            owner.read_with(cx, |view, _| file_links::resolve(&view.cwd, &target))
                        else {
                            return;
                        };
                        cx.write_to_clipboard(ClipboardItem::new_string(path));
                        copied.update(cx, |state, cx| {
                            let now = Instant::now();
                            *state = Some(now);
                            cx.notify();
                            cx.spawn(async move |state, cx| {
                                cx.background_executor()
                                    .timer(Duration::from_millis(1200))
                                    .await;
                                let _ = state.update(cx, |state, cx| {
                                    if *state == Some(now) {
                                        *state = None;
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        });
                    }),
            )
    }
}

#[derive(IntoElement)]
struct InlineProse {
    markdown: String,
    links: FileLinks,
    marks: Option<Marks>,
}

// Matches can only be painted on a text view whose state we hold. Ordinary
// reading keeps the view's own state.
struct Found {
    source: String,
    state: Entity<TextViewState>,
    painted: Option<(String, Option<Spot>, bool, RenderedText)>,
}

impl Found {
    fn paint(&mut self, source: &str, marks: &Marks, cx: &mut Context<Self>) {
        if self.source != source {
            source.clone_into(&mut self.source);
            self.state
                .update(cx, |state, cx| state.set_text(source, cx));
        }
        let text = self.state.read(cx).rendered_text();
        let painted = (
            marks.pattern.as_str().to_owned(),
            marks.current,
            is_light(),
            text,
        );
        if self.painted.as_ref() == Some(&painted) {
            return;
        }
        let revealed = self.painted.as_ref().and_then(|p| p.1) == marks.current;
        let (ranges, current) = marks.ranges(painted.3.as_str());
        self.state.update(cx, |state, cx| {
            let highlights = ranges.iter().cloned().enumerate().map(|(i, range)| {
                let (background, color) = Marks::colors(current == Some(i));
                let highlight = RangeHighlight::new(range, background);
                match color {
                    Some(color) => highlight.with_foreground(color),
                    None => highlight,
                }
            });
            let _ = state.set_range_highlights(highlights, cx);
            if let Some(current) = current.filter(|_| !revealed) {
                let _ = state.reveal_range(ranges[current].clone(), cx);
            }
        });
        self.painted = Some(painted);
    }
}

impl RenderOnce for InlineProse {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let style = TextViewStyle::from_theme(&gpui_kit::base::Theme::global(cx))
            .with_foreground(window.text_style().color)
            .with_link(rgb(TX).into())
            .with_strong(HighlightStyle {
                font_weight: Some(FontWeight::BOLD),
                color: Some(rgb(TX).into()),
                ..Default::default()
            })
            .with_inline_code(HighlightStyle {
                color: Some(rgb(TX).into()),
                background_color: Some(transparent_black()),
                ..Default::default()
            })
            .with_inline_code_style(
                StyleRefinement::default()
                    .font_family(MONO)
                    .text_size(scaled(12.47))
                    .p_0(),
            );
        let owner = self.links.owner.clone();
        let view = if let Some(marks) = &self.marks {
            let found = window.use_keyed_state("found", cx, |_, cx| {
                let state = cx.new(|cx| TextViewState::markdown(&self.markdown, cx));
                cx.observe(&state, |_, _, cx| cx.notify()).detach();
                Found {
                    source: self.markdown.clone(),
                    state,
                    painted: None,
                }
            });
            found.update(cx, |found, cx| found.paint(&self.markdown, marks, cx));
            let view = TextView::new(&found.read(cx).state);
            let owner = marks.owner.clone();
            let visit = marks.current.map_or(0, |spot| spot.visit);
            view.on_reveal(move |line, window, _| Timeline::show_match(&owner, visit, line, window))
        } else {
            TextView::markdown("rich", self.markdown)
        };
        view.selection_format(SelectionFormat::Plain)
            .style(style)
            .plugin(self.links)
            .markdown_raw_html(false)
            .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
            .link(|link, _| external_link(&link.url).then(|| link.clone()))
            .on_link_click(move |url, _, _, cx| {
                if external_link(url) {
                    let _ = owner.update(cx, |_, cx| cx.emit(TimelineEvent::Open(url.to_string())));
                }
            })
    }
}

fn prose(body: &Rich, source: &str, marks: Option<&Marks>, cx: &Context<Timeline>) -> Div {
    let mut line = col().min_w_0();
    if let Some(markdown) = body.markdown(source) {
        line = line.child(InlineProse {
            markdown,
            links: FileLinks {
                owner: cx.weak_entity(),
                definitions: body.definitions.clone(),
            },
            marks: marks.filter(|m| m.pattern.is_match(&body.text)).cloned(),
        });
    } else {
        line = line.child(Marks::text(
            marks,
            "text",
            body.text.clone().into(),
            body.spans.iter().cloned(),
        ));
    }
    if body.depth == 0 {
        return line;
    }
    div()
        .flex()
        .items_start()
        .pl(px(20. * (body.depth - 1) as f32))
        .child(
            div()
                .min_w(px(22.))
                .pr(px(6.))
                .flex_none()
                .children(body.marker.as_ref().map(Marker::element)),
        )
        .child(line.flex_1().min_w_0())
}

// Give GPUI bytes, never a transcript-provided resource name or URL.
fn inline_image(src: &str) -> Option<Arc<Image>> {
    let (header, data) = src.split_once(',')?;
    image_bytes(header.strip_prefix("data:")?.strip_suffix(";base64")?, data)
}

pub(super) fn image_bytes(mime: &str, data: &str) -> Option<Arc<Image>> {
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        // Static rendering, never a web document.
        "image/svg+xml" => ImageFormat::Svg,
        _ => return None,
    };
    if data.is_empty() || data.len() > 16 * 1024 * 1024 {
        return None;
    }
    let bytes = STANDARD.decode(data).ok()?;
    if mime == "image/svg+xml" && !self_contained_svg(&bytes) {
        return None;
    }
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

// GPUI's static SVG renderer can still read files named in image hrefs.
// Allow internal references and embedded rasters, never a second file.
fn self_contained_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(svg) = roxmltree::Document::parse(text) else {
        return false;
    };
    svg.descendants()
        .filter(|n| matches!(n.tag_name().name(), "image" | "feImage"))
        .flat_map(|node| node.attributes())
        .filter(|a| a.name() == "href")
        .all(|a| {
            a.value().starts_with('#')
                || matches!(
                    a.value().split_once(','),
                    Some((
                        "data:image/png;base64"
                            | "data:image/jpeg;base64"
                            | "data:image/gif;base64"
                            | "data:image/webp;base64",
                        _
                    ))
                )
        })
}

#[derive(gpui_kit::IntoElement)]
struct Picture {
    owner: WeakEntity<Timeline>,
    source: Option<Arc<str>>,
    alt: String,
}

impl RenderOnce for Picture {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let caption = if self.alt.is_empty() {
            "Image".to_owned()
        } else {
            self.alt
        };
        let state = window.use_keyed_state(("preview", self.owner.entity_id()), cx, |_, cx| {
            cx.on_release(Preview::release).detach();
            Preview::default()
        });
        if state.read(cx).source != self.source {
            state.update(cx, |preview, cx| {
                preview.release(cx);
                preview.source = self.source;
                preview.loading = preview.load(&self.owner, cx).is_some();
            });
        }
        let preview = state.read(cx);
        if preview.loading {
            return mono()
                .text_color(rgb(MUTED))
                .child(caption)
                .into_any_element();
        }
        let unavailable = move || {
            mono()
                .text_color(rgb(MUTED))
                .child(format!("{caption} · Preview unavailable"))
                .into_any_element()
        };
        let Some(image) = preview.image.clone() else {
            return unavailable();
        };
        // GPUI clamps the two intrinsic dimensions independently. Scale the box
        // with the image so the border hugs the preview instead of letterboxing it.
        let bounds = image.clone().use_render_image(window, cx).map(|decoded| {
            let size = decoded.size(0);
            let width = size.width.0.max(1) as f32;
            let height = size.height.0.max(1) as f32;
            let scale = (418. / width).min(278. / height).min(1.);
            (width * scale + 2., height * scale + 2.)
        });
        col()
            .w_full()
            .items_start()
            .child(
                img(image)
                    .max_w(relative(1.))
                    .max_h(px(280.))
                    .when_some(bounds, |el, (width, height)| el.w(px(width)).h(px(height)))
                    .border_1()
                    .border_color(rgb(LINE))
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(unavailable),
            )
            .into_any_element()
    }
}

fn external_link(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:")
}

fn link_target(url: &str) -> Option<String> {
    if external_link(url) {
        return Some(url.into());
    }
    let path = url.split(['#', '?']).next()?;
    let path = if let Some(local) = path.strip_prefix("file://") {
        if !local.starts_with('/') {
            return None;
        }
        local
    } else {
        path
    };
    if path.is_empty() || path.starts_with("//") {
        return None;
    }
    let mut bytes = Vec::with_capacity(path.len());
    let mut input = path.bytes();
    while let Some(byte) = input.next() {
        let decoded = match byte {
            b'%' => {
                let high = (input.next()? as char).to_digit(16)?;
                let low = (input.next()? as char).to_digit(16)?;
                let escaped = (high * 16 + low) as u8;
                if escaped == b'/' {
                    return None;
                }
                escaped
            }
            _ => byte,
        };
        if matches!(decoded, 0 | b'\\') {
            return None;
        }
        bytes.push(decoded);
    }
    let mut path = String::from_utf8(bytes).ok()?;
    if path.contains(':') {
        let drive = path.strip_prefix('/').unwrap_or(&path);
        if drive.get(1..3) != Some(":/")
            || !drive.as_bytes()[0].is_ascii_alphabetic()
            || drive[3..].contains(':')
        {
            return None;
        }
    }
    // Keep literal hashes distinct from line anchors until the path is resolved.
    path = path.replace('%', "%25").replace('#', "%23");
    if let Some((_, fragment)) = url.split_once('#')
        && fragment.starts_with(['L', 'l'])
        && fragment[1..].starts_with(|c: char| c.is_ascii_digit())
    {
        path.push('#');
        path.push_str(fragment);
    }
    Some(path)
}

fn image_request(src: &str, cwd: &str, entry: &Entry) -> Option<(String, &'static str, Value)> {
    if src.starts_with("https://") || src.starts_with("http://") {
        return Some((String::new(), "web_image", json!({"url":src})));
    }
    let root = entry.harness["cwd"]
        .as_str()
        .filter(|root| !root.is_empty())?;
    let base = if cwd.is_empty() { root } else { cwd };
    let path = file_links::resolve(base, &link_target(src)?)?;
    if file_links::kind(&path) != "image" {
        return None;
    }
    Some((
        entry.host.clone(),
        "acp_preview_image",
        json!({"root":root,"path":path}),
    ))
}

#[derive(Default)]
struct Preview {
    source: Option<Arc<str>>,
    image: Option<Arc<Image>>,
    loading: bool,
}
impl Preview {
    // Return Some only when a request is in flight. The keyed state survives
    // streamed edits but drops its assets when the row leaves the viewport.
    fn load(&mut self, owner: &WeakEntity<Timeline>, cx: &mut Context<Self>) -> Option<()> {
        let src = self.source.clone()?;
        if src.starts_with("data:") {
            self.set_image(inline_image(&src), cx);
            return None;
        }
        let state = cx.weak_entity();
        let (app, key, cwd) = owner
            .read_with(cx, |view, _| {
                let (app, key) = view.session.clone()?;
                Some((app, key, view.cwd.clone()))
            })
            .ok()??;
        let app = app.upgrade()?;
        let app = app.read(cx);
        let (host, command, args) = image_request(&src, &cwd, app.catalog.get(&key)?)?;
        app.service.as_ref()?.call(
            host,
            command.into(),
            args,
            Box::new(move |_, result, _, cx| {
                let _ = state.update(cx, |preview, cx| {
                    if preview
                        .source
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &src))
                    {
                        preview.loading = false;
                        preview.set_image(result.ok().as_ref().and_then(files::image_asset), cx);
                        cx.notify();
                    }
                });
            }),
        );
        Some(())
    }

    fn set_image(&mut self, image: Option<Arc<Image>>, cx: &mut App) {
        if let Some(image) = &image {
            image.claim_asset(cx);
        }
        self.image = image;
    }

    fn release(&mut self, cx: &mut App) {
        if let Some(image) = self.image.take() {
            image.release_asset(cx);
        }
    }
}

/// A command and what it printed.
pub(super) struct Console {
    pub command: SharedString,
    pub output: SharedString,
    /// How it ended, unless it went well.
    pub state: Option<SharedString>,
    /// The start of the output was dropped.
    pub cut: bool,
}

#[derive(Clone, Copy)]
enum Flow<'a> {
    Written(Option<&'a Marks>),
    Exact(output::Exact),
}

pub(super) fn render_acp(
    key: String,
    text: &str,
    media: &[Media],
    terminal: impl Fn(&str) -> Option<Console>,
    marks: Option<&Marks>,
    window: &mut Window,
    cx: &mut Context<Timeline>,
) -> AnyElement {
    render_content(key, text, media, terminal, Flow::Written(marks), window, cx)
}

/// What a tool printed, with every line and space as it was.
pub(super) fn render_output(
    key: String,
    text: &SharedString,
    media: &[Media],
    terminal: impl Fn(&str) -> Option<Console>,
    how: output::Exact,
    window: &mut Window,
    cx: &mut Context<Timeline>,
) -> AnyElement {
    if media.is_empty() {
        return output::view(key, text.clone(), how, window, cx);
    }
    render_content(key, text, media, terminal, Flow::Exact(how), window, cx)
}

// Mount previews only while their row is visible. The enclosing turn is not
// mounted yet during list measurement, so include its identity in every key.
fn render_content(
    key: String,
    text: &str,
    media: &[Media],
    terminal: impl Fn(&str) -> Option<Console>,
    flow: Flow,
    window: &mut Window,
    cx: &mut Context<Timeline>,
) -> AnyElement {
    let piece = |key: String, doc, text: &str, window: &mut Window, cx: &mut Context<Timeline>| {
        match flow {
            Flow::Written(marks) => {
                let marks = marks.map(|m| m.document(doc));
                render_marked(key, text, marks.as_ref(), window, cx)
            }
            Flow::Exact(how) => output::view(key, text.to_owned().into(), how, window, cx),
        }
    };
    if media.is_empty()
        && let Flow::Written(marks) = flow
    {
        return render_marked(key, text, marks, window, cx);
    }
    let mut view = col().id(key.clone()).gap(px(10.875)).w_full().min_w_0();
    let mut offset = 0;
    for (i, item) in media.iter().enumerate() {
        if let Some(before) = text.get(offset..item.range.start).filter(|s| !s.is_empty()) {
            view = view.child(piece(format!("{key}-text-{i}"), i, before, window, cx));
        }
        offset = item.range.end;
        let label = item.label.clone();
        let id = format!("{key}-attachment-{i}");
        view = match &item.kind {
            MediaKind::Image(source) => view.child(div().id(id).child(Picture {
                owner: cx.weak_entity(),
                source: source.clone(),
                alt: label,
            })),
            MediaKind::Audio(Some(uri)) => view.child(
                row()
                    .id(id)
                    .gap(px(4.))
                    .child(audio::Button {
                        owner: cx.weak_entity(),
                        source: audio::Source::Inline(uri.clone()),
                    })
                    .child(
                        mono()
                            .text_color(rgb(MUTED))
                            .child(format!("Audio · {label}")),
                    ),
            ),
            MediaKind::Audio(None) => view.child(
                mono()
                    .text_color(rgb(MUTED))
                    .child(format!("Audio · {label}")),
            ),
            MediaKind::File(uri) => {
                let target = link_target(uri);
                if let Some(path) = target.as_ref().filter(|p| !external_link(p)) {
                    view = view.child(div().id(id).child(FileChip {
                        owner: cx.weak_entity(),
                        target: path.clone(),
                        label,
                    }));
                    continue;
                }
                let text = mono()
                    .text_color(rgb(MUTED))
                    .child(format!("File · {label}"));
                let Some(path) = target else {
                    view = view.child(text);
                    continue;
                };
                view.child(
                    ui::control(id, Role::Link, format!("Open {label}"))
                        .hover(|s| s.bg(rgb(HOVER)))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(TimelineEvent::Open(path.clone()))
                        }))
                        .child(text),
                )
            }
            MediaKind::Terminal(name) => {
                let quiet = |text: SharedString| mono().text_color(rgb(MUTED)).child(text);
                let Some(console) = terminal(name) else {
                    view = view.child(quiet("Terminal output is not available.".into()));
                    continue;
                };
                let how = match flow {
                    Flow::Exact(how) => output::Exact {
                        console: true,
                        ..how
                    },
                    Flow::Written(_) => output::Exact {
                        console: true,
                        wrap: output::Wrap::Never,
                        height: px(320.),
                    },
                };
                let command: SharedString = format!("$ {}", console.command).into();
                let printed = (!console.output.is_empty()).then(|| {
                    output::view(format!("{key}-output-{i}"), console.output, how, window, cx)
                });
                view.child(
                    col()
                        .id(id)
                        .min_w_0()
                        .gap(px(4.))
                        .when(matches!(flow, Flow::Written(_)), |s| {
                            s.bg(rgb(PANEL)).p(px(8.))
                        })
                        .child(
                            mono()
                                .text_color(rgb(MUTED))
                                .font_features(FontFeatures::disable_ligatures())
                                .child(SelectableText::new("command", command).in_paint_order()),
                        )
                        .when(console.cut, |s| {
                            s.child(quiet("Only the end of a long output is kept.".into()))
                        })
                        .children(printed)
                        .children(console.state.map(quiet)),
                )
            }
        };
    }
    if let Some(rest) = text.get(offset..).filter(|s| !s.is_empty()) {
        view = view.child(piece(format!("{key}-end"), media.len(), rest, window, cx));
    }
    view.into_any_element()
}

pub(super) fn render(
    id: impl Into<ElementId>,
    text: &str,
    window: &mut Window,
    cx: &mut Context<Timeline>,
) -> AnyElement {
    render_marked(id, text, None, window, cx)
}

// Long lines of prose are hard to track. Code and tables keep the full column.
const MEASURE: f32 = 660.;

fn render_marked(
    id: impl Into<ElementId>,
    text: &str,
    marks: Option<&Marks>,
    window: &mut Window,
    cx: &mut Context<Timeline>,
) -> AnyElement {
    let id = id.into();
    let state = window.use_keyed_state(id.clone(), cx, |_, _| Document::default());
    if state.read(cx).source != text || state.read(cx).light != is_light() {
        state.update(cx, |doc, cx| doc.replace(text, cx));
    }
    let doc = state.read(cx);
    let mut view = col().id(id).w_full().gap(px(10.));
    let mut leaf = 0;
    for (i, block) in doc.blocks.iter().enumerate() {
        let list_spacing = matches!(block, Block::Prose {body, ..} if body.depth > 0)
            && matches!(i.checked_sub(1).and_then(|prev| doc.blocks.get(prev)), Some(Block::Prose {body, ..}) if body.depth > 0);
        let block = match block {
            Block::Prose {
                body,
                heading,
                quote,
            } => prose(body, &doc.source, next_leaf(marks, &mut leaf).as_ref(), cx)
                .max_w(scaled(MEASURE))
                .when(*heading != 0, |el| {
                    let size = match heading {
                        1 => 17.,
                        2 => 15.5,
                        _ => 14.5,
                    };
                    el.font_weight(FontWeight::BOLD)
                        .text_color(rgb(TX))
                        .text_size(scaled(size))
                        .line_height(scaled(size * 1.45))
                        .when(i > 0, |s| s.mt(px(8.)))
                })
                .when(*quote, |el| {
                    el.pl(px(12.))
                        .border_l_2()
                        .border_color(rgb(DIM))
                        .text_color(rgb(MUTED))
                })
                .into_any_element(),
            Block::Image { source, alt } => Picture {
                owner: cx.weak_entity(),
                source: Some(source.clone()),
                alt: alt.clone(),
            }
            .into_any_element(),
            Block::Rule => div().h(px(1.)).bg(rgb(EDGE)).into_any_element(),
            Block::Table(table) => table
                .render(&doc.source, marks, &mut leaf, window, cx)
                .into_any_element(),
            Block::Code(code) => {
                let marks = next_leaf(marks, &mut leaf);
                let spans = doc.colors.get(code).into_iter().flatten().cloned();
                col()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(LINE))
                    .child(
                        row()
                            .pl(px(14.))
                            .pr(px(6.))
                            .h(px(30.))
                            .justify_between()
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(
                                mono()
                                    .text_size(scaled(10.5))
                                    .text_color(rgb(DIM))
                                    .child(code.0.clone()),
                            )
                            .child(CopyButton::icon("copy", "Copy code", code.1.clone())),
                    )
                    .child(
                        div()
                            .id("source")
                            .overflow_x_scroll()
                            .font_family(MONO)
                            .text_size(scaled(12.5))
                            .line_height(scaled(21.25))
                            .whitespace_nowrap()
                            .py(px(12.))
                            .px(px(14.))
                            .child(Marks::text(
                                marks.as_ref(),
                                "snippet",
                                code.1.clone(),
                                spans,
                            )),
                    )
                    .into_any_element()
            }
        };
        view = view.child(
            div()
                .id(("block", i))
                .w_full()
                .when(list_spacing, |s| s.mt(px(-6.)))
                .child(block),
        );
    }
    view.into_any_element()
}

fn next_leaf(marks: Option<&Marks>, leaf: &mut usize) -> Option<Marks> {
    let marks = marks.map(|m| m.leaf(*leaf));
    *leaf += 1;
    marks
}

/// Copies text and says so. Every copy control in the app reads the same way.
#[derive(IntoElement)]
pub(super) struct CopyButton {
    id: &'static str,
    label: SharedString,
    text: SharedString,
    // Visible words, or an icon when there is no room for them.
    words: Option<SharedString>,
}

impl CopyButton {
    pub(super) fn icon(
        id: &'static str,
        label: impl Into<SharedString>,
        text: SharedString,
    ) -> Self {
        Self {
            id,
            label: label.into(),
            text,
            words: None,
        }
    }

    pub(super) fn words(mut self, words: impl Into<SharedString>) -> Self {
        self.words = Some(words.into());
        self
    }
}

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id, cx, |_, _| None::<Instant>);
        let copied = state.read(cx).is_some();
        let text = self.text;
        let button = match self.words {
            Some(words) => ui::control(self.id, Role::Button, self.label.clone())
                .flex_none()
                .when(cfg!(mobile), |s| s.min_h(px(ui::TOUCH)))
                .px(px(4.))
                .text_color(rgb(MUTED))
                .hover(|s| s.text_color(rgb(TX)))
                .tooltip({
                    let label = self.label;
                    move |w, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(w, cx)
                    }
                })
                .child(if copied { "Copied".into() } else { words }),
            None => ui::icon_button(
                self.id,
                if copied { "check" } else { "copy" },
                self.label.clone(),
            )
            .when(copied, |s| {
                s.w_auto()
                    .px(px(7.))
                    .gap(px(5.))
                    .child(mono().text_color(rgb(MUTED)).child("Copied"))
            }),
        };
        button
            .when(copied, |s| s.label("Copied"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                let token = Some(Instant::now());
                state.update(cx, |state, cx| {
                    *state = token;
                    cx.notify();
                    cx.spawn(async move |state, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(1500))
                            .await;
                        let _ = state.update(cx, |state, cx| {
                            if *state == token {
                                *state = None;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                });
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn rich_fixture_has_native_blocks() {
        let blocks = parse("## Header\n\n|a|b|\n|-|-|\n|1|2|\n\n![a](file:///tmp/a)\n\n");
        assert!(matches!(
            blocks.first(),
            Some(Block::Prose { heading: 2, .. })
        ));
        assert!(blocks.iter().any(
            |b| matches!(b,Block::Table(table) if table.rows.len()==2 && table.rows.iter().all(|r|r.len()==2))
        ));
        assert!(blocks.iter().any(
            |b| matches!(b, Block::Image { source, .. } if source.as_ref() == "file:///tmp/a")
        ));
    }

    #[::core::prelude::v1::test]
    fn table_preserves_alignment_breaks_and_bold_spans() {
        let blocks = parse("|Name|State|Count|\n|:---|:---:|---:|\n|**Ready**<br>now|ok|12|");
        let [Block::Table(table)] = blocks.as_slice() else {
            panic!("expected one table")
        };
        use pulldown_cmark::Alignment::*;
        assert_eq!(table.alignments, [Left, Center, Right]);
        let first = &table.rows[1][0];
        assert_eq!(first.text, "Ready\nnow");
        assert_eq!(first.spans[0].0, 0..5);
        assert_eq!(first.spans[0].1.font_weight, Some(FontWeight::BOLD));
        assert!(table.rows[1][1].spans.is_empty());
    }

    #[::core::prelude::v1::test]
    fn image_requests_resolve_markdown_paths_and_keep_web_urls_intact() {
        let mut entry = Entry::default();
        entry.host = "studio".into();
        entry.harness = json!({"cwd":"/work"});
        for src in [
            "../art/a%23b.svg",
            "file:///work/art/a%23b.svg",
            "/work/art/a%23b.svg",
        ] {
            let (host, command, args) = image_request(src, "/work/docs", &entry).unwrap();
            assert_eq!(host, "studio");
            assert_eq!(command, "acp_preview_image");
            assert_eq!(args, json!({"path":"/work/art/a#b.svg", "root":"/work"}));
        }
        let url = "https://example.org/image?id=3";
        let (host, command, args) = image_request(url, "", &entry).unwrap();
        assert!(host.is_empty());
        assert_eq!(command, "web_image");
        assert_eq!(args, json!({"url":url}));
        for src in [
            "file://host/x.png",
            "//host/x.png",
            "a.wav",
            "foo.html",
            "javascript:x.png",
        ] {
            assert!(image_request(src, "", &entry).is_none());
        }
    }

    #[::core::prelude::v1::test]
    fn svg_previews_cannot_load_other_files() {
        let svg = |body| {
            image_bytes(
                "image/svg+xml",
                &STANDARD.encode(format!("<svg>{body}</svg>")),
            )
        };
        assert!(svg("<path d='M0 0' />").is_some());
        assert!(svg("<image href='/private/image.png' />").is_none());
        assert!(svg("<feImage href='../other.svg' />").is_none());
    }

    #[::core::prelude::v1::test]
    fn inline_images_only_decode_supported_data() {
        for src in [
            "/tmp/a.png",
            "file:///tmp/a",
            "https://example.org/a",
            "data:text/html;base64,AAAA",
            "data:image/png;base64,?",
        ] {
            assert!(inline_image(src).is_none());
        }
        assert_eq!(
            inline_image("data:image/png;base64,AQID").unwrap().bytes,
            [1, 2, 3]
        );
    }

    #[::core::prelude::v1::test]
    fn diff_spans_use_byte_offsets() {
        let text = "@@ hunk\n-λ\n context\n+🌎";
        let spans = diff_colors(text);
        assert_eq!(&text[spans[1].0.clone()], "-λ\n");
        assert_eq!(&text[spans[2].0.clone()], "+🌎");
    }

    #[::core::prelude::v1::test]
    fn stream_partial_fence_and_unicode_style_ranges() {
        let input = "**Résumé** ✨ `β`\n\n```rust\nlet text = \"🍎\";";
        let blocks = parse(input);
        let Block::Prose { body, .. } = &blocks[0] else {
            panic!("expected prose")
        };
        assert_eq!(&body.text[body.spans[0].0.clone()], "Résumé");
        assert_eq!(&body.text[body.spans[1].0.clone()], "β");
        let Block::Code(code) = &blocks[1] else {
            panic!("expected partial fence")
        };
        let highlights = highlight(code, false);
        assert!(!highlight(code, true).is_empty());
        assert_eq!(highlights.last().unwrap().0.end, code.1.len());
        assert!(
            highlights
                .iter()
                .all(|(r, _)| code.1.get(r.clone()).is_some())
        );
    }

    #[::core::prelude::v1::test]
    fn links_use_their_visible_unicode_labels_instead_of_extra_url_lines() {
        let blocks = parse(
            "✨ [Résumé **PR**](https://example.org/pr) and [β](lib.rs) [skip](javascript:bad)",
        );
        let Block::Prose { body, .. } = &blocks[0] else {
            panic!("expected prose")
        };
        assert_eq!(body.text, "✨ Résumé PR and β skip");
        assert_eq!(body.links.len(), 2);
        assert_eq!(&body.text[body.links[0].0.clone()], "Résumé PR");
        assert_eq!(&body.text[body.links[1].0.clone()], "β");
        assert_eq!(body.links[1].1, "lib.rs");
    }

    #[::core::prelude::v1::test]
    fn hanging_list_indents_do_not_become_part_of_inline_labels() {
        let source = "- **Changes** ([acp.rs](src/acp.rs#L14-L17)) with `store`\n  - [next](mod.rs)\n- Also [api][a]\n\n[a]: src/api.rs#L4";
        let blocks = parse(source);
        let bodies: Vec<_> = blocks
            .iter()
            .filter_map(|b| match b {
                Block::Prose { body, .. } => Some(body),
                _ => None,
            })
            .collect();
        assert_eq!(
            bodies.iter().map(|b| b.depth).collect::<Vec<_>>(),
            [1, 2, 1]
        );
        assert!(
            bodies
                .iter()
                .all(|body| body.marker == Some(Marker::Bullet))
        );
        assert_eq!(
            bodies[0].markdown(source).as_deref(),
            Some("**Changes** ([acp.rs](src/acp.rs#L14-L17)) with `store`")
        );
        assert_eq!(bodies[0].links[0].1, "src/acp.rs#L14-L17");
        assert_eq!(
            bodies[1].markdown(source).as_deref(),
            Some("[next](mod.rs)")
        );
        assert_eq!(
            bodies[2].markdown(source).as_deref(),
            Some("Also [api][a]\n\n[a]: <src/api.rs#L4>")
        );
    }

    #[::core::prelude::v1::test]
    fn line_range_survives_open_but_is_not_part_of_the_copied_path() {
        let target = link_target("../lib/%CE%BB%20module.rs#L20-L24").unwrap();
        assert_eq!(target, "../lib/λ module.rs#L20-L24");
        assert_eq!(
            file_links::resolve("/test/src", &target).as_deref(),
            Some("/test/lib/λ module.rs")
        );
        assert_eq!(
            link_target("file:///C:/src/main.rs#L42").as_deref(),
            Some("/C:/src/main.rs#L42")
        );
    }

    #[::core::prelude::v1::test]
    fn escaped_punctuation_is_part_of_the_path_not_the_line_anchor() {
        for (url, path) in [
            ("file:///tmp/a%23b.md#L1", "/tmp/a#b.md"),
            ("../a%23L2", "/work/a#b/a#L2"),
            ("../a%2523%3F.rs?raw=true#L2", "/work/a#b/a%23?.rs"),
        ] {
            let target = link_target(url).unwrap();
            assert_eq!(
                file_links::resolve("/work/a#b/docs", &target).as_deref(),
                Some(path)
            );
        }
    }

    #[::core::prelude::v1::test]
    fn only_explicit_safe_links_reach_the_open_handler() {
        assert_eq!(link_target("file:///a%20b.rs").as_deref(), Some("/a b.rs"));
        assert_eq!(
            link_target("src/%CE%BB.ts#L2").as_deref(),
            Some("src/λ.ts#L2")
        );
        for url in [
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "#here",
            "//server/file",
            "file://host/x",
            "x%2Fy",
            "x%5cy",
            "x%00y",
            "x%",
        ] {
            assert_eq!(link_target(url), None);
        }
    }
}
