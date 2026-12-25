//! Lines from the changes that go with a message. They sit above the text as
//! short references, so the draft holds only what the user wrote. Sending puts
//! them back in front of it, so the agent and every queue see one plain text.
use super::*;
use gpui_kit::base::SelectableText;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Quote {
    pub path: String,
    /// The place in words, such as `lines 4–9`.
    pub lines: String,
    /// What the agent gets: the place, and then the lines in a fence.
    pub text: String,
}

impl Quote {
    fn place(&self) -> String {
        if self.lines.is_empty() {
            self.path.clone()
        } else {
            format!("{}, {}", self.path, self.lines)
        }
    }

    fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// The lines without the place and the fence.
    fn body(&self) -> &str {
        let body = self.text.splitn(3, '\n').nth(2).unwrap_or_default();
        let body = body.strip_suffix('\n').unwrap_or(body);
        body.rsplit_once('\n').map_or("", |(body, _)| body)
    }

    /// The quote that a message starts with, and what follows it.
    fn read(message: &str) -> Option<(Quote, &str)> {
        let (place, rest) = message.split_once(":\n")?;
        if place.contains('\n') {
            return None;
        }
        let (path, lines) = place.rsplit_once(", ")?;
        if !["line ", "lines ", "removed line"]
            .iter()
            .any(|word| lines.starts_with(word))
        {
            return None;
        }
        let ticks = rest.bytes().take_while(|b| *b == b'`').count();
        let fence = &rest[..ticks];
        let inner = rest[ticks..].strip_prefix("diff\n")?;
        if ticks < 3 {
            return None;
        }
        let close = format!("\n{fence}\n");
        let end = message.len() - inner.len() + inner.find(&close)? + close.len();
        let quote = Quote {
            path: path.into(),
            lines: lines.into(),
            text: message[..end].into(),
        };
        Some((quote, &message[end..]))
    }
}

/// The message that quotes and text make together.
pub(super) fn compose(quotes: &[Quote], text: &str) -> String {
    if quotes.is_empty() {
        return text.to_owned();
    }
    let quoted: Vec<_> = quotes.iter().map(|quote| quote.text.as_str()).collect();
    let quoted = quoted.join("\n");
    if text.trim().is_empty() {
        quoted
    } else if text.starts_with('/') {
        // Agents read a command only at the start.
        format!("{text}\n\n{quoted}")
    } else {
        format!("{quoted}\n{text}")
    }
}

/// Undo [`compose`], for a message that comes back to be edited.
pub(super) fn split(message: String) -> (Vec<Quote>, String) {
    let mut quotes = Vec::new();
    let mut rest = message.as_str();
    while let Some((quote, after)) = Quote::read(rest) {
        quotes.push(quote);
        rest = after.strip_prefix('\n').unwrap_or(after);
    }
    let text = rest.to_owned();
    if compose(&quotes, &text) == message {
        (quotes, text)
    } else {
        (vec![], message)
    }
}

/// A message in few words: what the user wrote, then the places it is about.
pub(crate) fn brief(message: &str) -> std::borrow::Cow<'_, str> {
    if Quote::read(message).is_none() {
        return message.into();
    }
    let (quotes, text) = split(message.to_owned());
    let places: Vec<_> = quotes.iter().map(Quote::place).collect();
    let places = places.join("; ");
    match text.trim() {
        "" if places.is_empty() => message.into(),
        "" => places.into(),
        text => format!("{text} · {places}").into(),
    }
}

/// A quote that was added or removed, and the text of the draft at that time.
struct Step {
    added: bool,
    index: usize,
    quote: Quote,
    draft: String,
}

#[derive(Default)]
pub(super) struct Quotes {
    pub list: Vec<Quote>,
    open: Option<usize>,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl Quotes {
    pub(super) fn new(list: Vec<Quote>) -> Self {
        Self {
            list,
            ..Default::default()
        }
    }

    fn set(&mut self, step: &Step, added: bool) {
        self.open = None;
        if added {
            let index = step.index.min(self.list.len());
            self.list.insert(index, step.quote.clone());
        } else if self.list.get(step.index) == Some(&step.quote) {
            self.list.remove(step.index);
        }
    }

    fn change(&mut self, step: Step) {
        self.set(&step, step.added);
        self.undo.push(step);
        self.redo.clear();
    }

    /// Take back the last change, or repeat it. Edits of the text have a history
    /// of their own. With `here` set, this only acts when the text is the same as
    /// it was then, so that later edits are undone first.
    fn replay(&mut self, undo: bool, here: bool, draft: &str) -> bool {
        let from = if undo { &mut self.undo } else { &mut self.redo };
        let Some(mut step) = from.pop_if(|step| !here || step.draft == draft) else {
            return false;
        };
        step.draft = draft.into();
        self.set(&step, step.added != undo);
        let to = if undo { &mut self.redo } else { &mut self.undo };
        to.push(step);
        true
    }
}

impl Editor {
    /// Add lines to the message. Nothing is sent, and undo takes them out again.
    pub(crate) fn quote(&mut self, quote: Quote, w: &mut Window, cx: &mut Context<Self>) {
        if !self.quotes.list.contains(&quote) {
            let draft = self.input.read(cx).value().to_string();
            self.quotes.change(Step {
                added: true,
                index: self.quotes.list.len(),
                quote,
                draft,
            });
            self.refused = false;
        }
        self.focus(w, cx);
        cx.notify();
    }

    pub(super) fn unquote(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(quote) = self.quotes.list.get(index).cloned() else {
            return;
        };
        let draft = self.input.read(cx).value().to_string();
        self.quotes.change(Step {
            added: false,
            index,
            quote,
            draft,
        });
        cx.notify();
    }

    pub(super) fn replay_quote(&mut self, undo: bool, here: bool, cx: &mut Context<Self>) -> bool {
        let draft = self.input.read(cx).value();
        let done = self.quotes.replay(undo, here, &draft);
        if done {
            cx.notify();
        }
        done
    }

    /// The whole message, as it is sent and queued.
    pub(super) fn composed(&self, cx: &App) -> String {
        compose(&self.quotes.list, &self.input.read(cx).value())
    }

    pub(super) fn quote_strip(&self, w: &Window, cx: &Context<Self>) -> Div {
        let touch = touch_targets(w);
        let height = px(if touch { 44. } else { 30. });
        let chips = row()
            .id("quotes")
            .flex_wrap()
            .gap(px(6.))
            .when(narrow_composer(w), |row| {
                row.max_h(px(112.)).overflow_y_scroll()
            })
            .children(self.quotes.list.iter().enumerate().map(|(i, quote)| {
                let open = self.quotes.open == Some(i);
                let place = quote.place();
                row()
                    .h(height)
                    .min_w_0()
                    .max_w_full()
                    .border_1()
                    .border_color(rgb(if open { DIM } else { EDGE }))
                    .child(
                        ui::control(("quote", i), Role::Button, place.clone())
                            .aria_expanded(open)
                            .h_full()
                            .min_w_0()
                            .px(px(8.))
                            .gap(px(8.))
                            .hover(|s| s.bg(rgb(HOVER)))
                            .child(icon(
                                if open {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                },
                                12.,
                                MUTED,
                            ))
                            .child(
                                mono()
                                    .min_w_0()
                                    .max_w(px(220.))
                                    .truncate()
                                    .child(quote.name().to_owned()),
                            )
                            .child(
                                mono()
                                    .flex_none()
                                    .text_color(rgb(MUTED))
                                    .child(quote.lines.clone()),
                            )
                            .tooltip(tip(place.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.quotes.open = (!open).then_some(i);
                                cx.notify();
                            })),
                    )
                    .child(
                        ui::icon_button(("remove-quote", i), "x", format!("Remove {place}"))
                            .size(height - px(2.))
                            .on_click(cx.listener(move |this, event: &ClickEvent, w, cx| {
                                this.unquote(i, cx);
                                // Undo and typing go on in the text.
                                if !MOBILE || event.is_keyboard() {
                                    this.focus(w, cx);
                                }
                            })),
                    )
            }));
        let open = self.quotes.open.and_then(|i| self.quotes.list.get(i));
        col()
            .gap(px(4.))
            .mb(px(6.))
            .child(chips)
            .when_some(open, |s, quote| {
                s.child(
                    col()
                        .bg(rgb(BG))
                        .border_1()
                        .border_color(rgb(EDGE))
                        .px(px(8.))
                        .py(px(6.))
                        .gap(px(4.))
                        .child(mono().min_w_0().text_color(rgb(MUTED)).child(quote.place()))
                        .child(
                            div()
                                .id("quoted")
                                .max_h(px(if narrow_composer(w) { 120. } else { 190. }))
                                .overflow_scroll()
                                .whitespace_nowrap()
                                .font_family(MONO)
                                .font_features(FontFeatures::disable_ligatures())
                                .text_size(scaled(12.))
                                .line_height(scaled(19.))
                                .child(
                                    SelectableText::new("lines", quote.body().to_owned())
                                        .in_paint_order(),
                                ),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Quote, compose, split};

    fn quote(path: &str, body: &str, fence: &str) -> Quote {
        Quote {
            path: path.into(),
            lines: "lines 4–9".into(),
            text: format!("{path}, lines 4–9:\n{fence}diff\n{body}\n{fence}\n"),
        }
    }

    #[test]
    fn a_message_holds_its_quotes_exactly_and_gives_them_back() {
        let a = quote("src/a b, c.rs", "-\told\n+\tnew: 1", "```");
        let b = quote("src/b.md", " ```\n+x\n ```", "````");
        assert_eq!(a.body(), "-\told\n+\tnew: 1");
        assert_eq!(b.body(), " ```\n+x\n ```");
        for text in [
            "Why?\n\nReally.",
            "\nstarts lower",
            "",
            "a:\n```diff\nb\n```\n",
        ] {
            for quotes in [vec![], vec![a.clone()], vec![b.clone(), a.clone()]] {
                let message = compose(&quotes, text);
                assert!(quotes.iter().all(|q| message.contains(&q.text)));
                assert!(message.ends_with(text));
                assert_eq!(split(message), (quotes, text.to_owned()));
            }
        }
        let message = compose(&[a.clone(), b.clone()], "Why?");
        assert_eq!(
            super::brief(&message),
            "Why? · src/a b, c.rs, lines 4–9; src/b.md, lines 4–9"
        );
        assert_eq!(super::brief(&a.text), "src/a b, c.rs, lines 4–9");
        assert_eq!(super::brief("Why?\nNow"), "Why?\nNow");
        // A command stays first, and comes back as one text.
        let message = compose(std::slice::from_ref(&a), "/review");
        assert_eq!(message, format!("/review\n\n{}", a.text));
        assert_eq!(split(message.clone()), (vec![], message));
        for plain in ["", "a.rs, line 1:\nWhy?", "Look:\n```diff\n+a\n```\n"] {
            assert_eq!(split(plain.into()), (vec![], plain.to_owned()));
        }
    }
}
