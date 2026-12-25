//! Native file previews opened by explicit transcript links.
use super::file_links::{external, external_only, html_preview, kind, resolve, viewable};
use super::*;
use gpui_kit::base::SelectableText;
use gpui_kit::component::tooltip::Tooltip;
use std::{ops::Range, sync::Arc};

#[derive(Default)]
pub(super) struct Files {
    request: Uuid,
    /// The session that the file belongs to.
    key: String,
    path: String,
    local: bool,
    range: Option<Range<usize>>,
    source: Option<Source>,
    markdown: Option<Entity<Timeline>>,
    html: Option<NativeView>,
    rendered: bool,
    image: Option<Arc<Image>>,
    zoomed: bool,
    scroll: ScrollHandle,
    lines: UniformListScrollHandle,
    error: Option<String>,
    copied: Option<Instant>,
    highlighting: Option<Task<()>>,
    highlight_light: Option<bool>,
}

// Zero-based, end-exclusive. GitHub links accept both #L5-8 and #L5-L8.
fn line_range(href: &str) -> Option<Range<usize>> {
    let (_, fragment) = href.rsplit_once('#')?;
    let mut parts = fragment.strip_prefix(['L', 'l'])?.split('-');
    let parse = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<usize>().ok())
            .flatten()
    };
    let start = parse(parts.next()?)?;
    let end = match parts.next() {
        Some(n) => parse(n.strip_prefix(['L', 'l']).unwrap_or(n))?,
        None => start,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(start.checked_sub(1)?..end.max(start))
}

pub(super) fn language(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name {
        "cmakelists.txt" => return "cmake",
        "cargo.lock" | "poetry.lock" | "uv.lock" => return "toml",
        ".env" => return "dotenv",
        _ => {}
    }
    if name.starts_with("dockerfile.") {
        return "dockerfile";
    }
    match name.rsplit('.').next().unwrap_or(name) {
        "md" | "mdx" | "markdown" | "mdown" | "mkd" | "mkdn" => "markdown",
        "astro" | "svg" => "xml",
        "bashrc" | "zshrc" => "bash",
        "h" => "cpp",
        "m" => "objective-c",
        "gradle" => "groovy",
        "gemfile" | "rakefile" => "rb",
        "gnumakefile" => "makefile",
        "containerfile" => "dockerfile",
        key => key,
    }
}

fn image_asset(media: &Value) -> Option<Arc<Image>> {
    let mime = media["mimeType"].as_str()?;
    let data = media["data"].as_str()?;
    if data.is_empty() || data.len() > 16 * 1024 * 1024 {
        return None;
    }
    if mime == "image/svg+xml" {
        // Use GPUI's static renderer only, never execute SVG as a web document.
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        return Some(Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            STANDARD.decode(data).ok()?,
        )));
    }
    content::inline_image(&format!("data:{mime};base64,{data}"))
}

struct Source {
    text: SharedString,
    display: SharedString,
    lines: Vec<Range<usize>>,
    widest: usize,
    spans: Vec<(Range<usize>, HighlightStyle)>,
}

impl Source {
    fn new(text: String) -> Self {
        // Preserve the original bytes for Copy and Preview. Expand tabs only for display.
        let text: SharedString = text.into();
        let display: SharedString = if text.contains('\t') {
            let mut column = 0;
            let mut out = String::with_capacity(text.len());
            for c in text.chars() {
                if c == '\t' {
                    let n = 4 - column % 4;
                    out.extend(std::iter::repeat_n(' ', n));
                    column += n;
                } else {
                    out.push(c);
                    column = if c == '\n' { 0 } else { column + 1 };
                }
            }
            out.into()
        } else {
            text.clone()
        };
        let mut offset = 0;
        let mut lines = Vec::new();
        let mut widest = 0;
        let mut columns = 0;
        for line in display.split_inclusive('\n') {
            let body = line.trim_end_matches(['\r', '\n']);
            let width = body.chars().count();
            if width > columns {
                columns = width;
                widest = lines.len();
            }
            lines.push(offset..offset + body.len());
            offset += line.len();
        }
        Self {
            text,
            display,
            lines,
            widest,
            spans: vec![],
        }
    }

    fn row(&self, i: usize, marked: bool, narrow: bool) -> Stateful<Div> {
        let line = &self.lines[i];
        let first = self.spans.partition_point(|(r, _)| r.end <= line.start);
        let colors = self.spans[first..]
            .iter()
            .take_while(|(r, _)| r.start < line.end)
            .map(|(r, style)| {
                (
                    r.start.saturating_sub(line.start)..r.end.min(line.end) - line.start,
                    *style,
                )
            });
        let pad = if narrow { 10. } else { 18. };
        let gutter = (self.lines.len().to_string().len() as f32 * 8. + 2. * pad).max(48.);
        row()
            .id(("source-line", i))
            .h(px(22.))
            .line_height(scaled(22.))
            .font_family(MONO)
            .text_size(scaled(13.))
            .whitespace_nowrap()
            .when(marked, |row| row.bg(rgb(GREEN).opacity(0.1)))
            .child(
                div()
                    .flex_none()
                    .w(px(gutter))
                    .pr(px(pad))
                    .text_right()
                    .text_color(rgb(DIM))
                    .border_r_1()
                    .border_color(rgb(EDGE))
                    .when(marked, |n| n.border_l_2().border_color(rgb(GREEN)))
                    .child((i + 1).to_string()),
            )
            .child(
                div().flex_none().px(px(pad)).child(
                    SelectableText::new("line", self.display[line.clone()].to_owned())
                        .document_order(i as u64)
                        .highlights(colors),
                ),
            )
    }
}

impl Files {
    fn show_html(&mut self, w: &mut Window, cx: &mut App) {
        if self.html.is_none()
            && let Some(source) = &self.source
            && !source.text.is_empty()
        {
            match html_preview(&source.text, w, cx) {
                Ok(view) => {
                    self.html = view;
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
        }
        self.rendered = self.html.is_some();
    }

    fn center_range(&self) {
        if let (Some(source), Some(range)) = (&self.source, &self.range)
            && range.start < source.lines.len()
        {
            let last = range.end.min(source.lines.len()) - 1;
            self.lines
                .scroll_to_item_strict((range.start + last) / 2, ScrollStrategy::Center);
        }
    }
}

impl Kernel {
    pub(super) fn close_file(&mut self, cx: &mut Context<Self>) {
        if let Some(image) = self.files.image.take() {
            image.release_asset(cx);
        }
        self.files = Files::default();
    }

    pub(super) fn leave_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.show(Panel::None, w, cx);
    }

    pub(super) fn open_file(
        &mut self,
        key: &str,
        target: &str,
        base: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target.starts_with("https://")
            || target.starts_with("http://")
            || target.starts_with("mailto:")
        {
            if demo::active() {
                self.warn(None, "Demo mode does not open other apps.");
            } else {
                cx.open_url(target);
            }
            return;
        }
        let Some(entry) = self.catalog.get(key) else {
            return;
        };
        let cwd = base
            .or_else(|| entry.harness["cwd"].as_str())
            .unwrap_or_default();
        let Some(path) = resolve(cwd, target) else {
            self.warn(None, "This link can’t be opened. Its address is not valid.");
            cx.notify();
            return;
        };
        let host = entry.host.clone();
        let local = cfg!(desktop) && host.is_empty();
        if external_only(&path) {
            if local && let Err(error) = external(&path) {
                self.fail(None, "Could not open this file.", &error);
                cx.notify();
            }
            return;
        }
        let image = kind(&path) == "image";
        self.find_editors();
        // The click that skips the preview, as in other apps.
        if local && !image && w.modifiers().secondary(cx) {
            let line = line_range(target).map(|range| range.start + 1);
            self.open_in_editor(key, &path, line, cx);
            return;
        }
        let request = Uuid::new_v4();
        let key = key.to_owned();
        self.close_file(cx);
        self.files = Files {
            request,
            key: key.clone(),
            path: path.clone(),
            local,
            range: line_range(target),
            ..Default::default()
        };
        self.show(Panel::File, w, cx);
        let command = if image {
            "acp_read_media"
        } else {
            "acp_read_text"
        };
        self.call(
            &host,
            command,
            json!({"path":path}),
            move |app, result, w, cx| {
                if app.files.request != request || app.panel != Panel::File {
                    return;
                }
                match result {
                    Ok(media) if image => {
                        if let Some(image) = image_asset(&media) {
                            image.claim_asset(cx);
                            app.files.image = Some(image);
                        } else {
                            app.files.error = Some("Image preview unavailable".into());
                        }
                    }
                    Ok(Value::String(text)) => app.load_source(&key, text, w, cx),
                    Ok(_) => app.files.error = Some("Could not preview file".into()),
                    Err(error) => app.files.error = Some(error),
                }
                cx.notify();
            },
        );
    }

    fn load_source(&mut self, key: &str, text: String, w: &mut Window, cx: &mut Context<Self>) {
        let file = &mut self.files;
        let source = Source::new(text);
        let syntax = language(&file.path.to_ascii_lowercase()).to_owned();
        if syntax == "markdown" {
            let cwd = file
                .path
                .rsplit_once('/')
                .map_or("/", |(dir, _)| if dir.is_empty() { "/" } else { dir })
                .to_owned();
            let timeline = Timeline::for_session(key, &cwd, cx);
            let key = key.to_owned();
            cx.subscribe_in(&timeline, w, move |app, _, event: &TimelineEvent, w, cx| {
                if let TimelineEvent::Open(target) = event {
                    app.open_file(&key, target, Some(&cwd), w, cx);
                }
            })
            .detach();
            file.markdown = Some(timeline);
            file.rendered = file.range.is_none();
        }
        file.source = Some(source);
        if kind(&file.path) == "html" && file.range.is_none() {
            file.show_html(w, cx);
        }
        file.center_range();
    }

    fn highlight_source(&mut self, cx: &mut Context<Self>) {
        let file = &mut self.files;
        let light = is_light();
        if file.rendered || file.highlight_light == Some(light) {
            return;
        }
        let Some(source) = &mut file.source else {
            return;
        };
        file.highlight_light = Some(light);
        file.highlighting = None;
        source.spans.clear();
        let syntax = language(&file.path.to_ascii_lowercase()).to_owned();
        if source.display.is_empty() || syntax == "txt" {
            return;
        }
        if matches!(syntax.as_str(), "diff" | "patch") {
            source.spans = content::diff_colors(&source.display);
            return;
        }
        let text = source.display.clone();
        let request = file.request;
        file.highlighting = Some(cx.spawn(async move |this, cx| {
            let Some(mut lexer) = cx
                .background_spawn(async move { content::syntax::Highlighter::new(&syntax, light) })
                .await
            else {
                return;
            };
            // Paint the first screen before parsing the rest of large files.
            // Closing or switching files cancels the task between batches.
            let mut lines = 128;
            loop {
                let source = text.clone();
                let (next, spans, more) = cx
                    .background_spawn(async move {
                        let (spans, more) = lexer.batch(&source, lines);
                        (lexer, spans, more)
                    })
                    .await;
                lexer = next;
                lines = 512;
                let current = this.update(cx, |app, cx| {
                    if app.files.request != request || app.files.highlight_light != Some(light) {
                        return false;
                    }
                    let Some(source) = &mut app.files.source else {
                        return false;
                    };
                    source.spans.extend(spans);
                    cx.notify();
                    true
                });
                if !more || !matches!(current, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn copy_file(&mut self, cx: &mut Context<Self>) {
        let Some(source) = &self.files.source else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(source.text.to_string()));
        let copied = Instant::now();
        self.files.copied = Some(copied);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.files.copied == Some(copied) {
                    app.files.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let file = &mut self.files;
        if !file.rendered && kind(&file.path) == "html" {
            file.show_html(w, cx);
        } else {
            file.rendered = !file.rendered;
            file.scroll = ScrollHandle::new();
            file.lines = UniformListScrollHandle::new();
            if !file.rendered {
                file.center_range();
            }
        }
        cx.notify();
    }

    pub(super) fn file_overlay(
        &mut self,
        width: f32,
        height: f32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.highlight_source(cx);
        let narrow = width <= 600.;
        let file = &self.files;
        let name = file.path.rsplit('/').next().unwrap_or_default().to_owned();
        let button = |id: &'static str, label: SharedString| {
            ui::control(id, Role::Button, label.clone())
                .flex_none()
                .when(cfg!(mobile), |s| s.min_h(px(ui::TOUCH)))
                .px(px(if narrow { 8. } else { 12. }))
                .py(px(if narrow { 8. } else { 6. }))
                .text_size(scaled(13.))
                .line_height(scaled(18.2))
                .text_color(rgb(MUTED))
                .border_1()
                .border_color(rgb(EDGE))
                .hover(|s| s.text_color(rgb(TX)).bg(rgb(HOVER)))
                .child(label)
        };
        let close = button("file-close", "Close".into())
            .on_click(cx.listener(|app, _, w, cx| app.leave_file(w, cx)));
        let backdrop = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .bg(rgb(BG).opacity(if file.image.is_some() { 0.96 } else { 0.84 }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _, w, cx| app.leave_file(w, cx)),
            );
        if let Some(image) = file.image.clone() {
            let ratio = image.clone().use_render_image(w, cx).map_or(1., |decoded| {
                let size = decoded.size(0);
                size.width.0.max(1) as f32 / size.height.0.max(1) as f32
            });
            let vh = (height - 60.).max(1.);
            let iw = width.min(vh * ratio) * 0.94 * if file.zoomed { 2.5 } else { 1. };
            let ih = iw / ratio;
            let picture = ui::control(
                "zoom",
                Role::Button,
                if file.zoomed { "Zoom out" } else { "Zoom in" },
            )
            .flex_none()
            .w(px(iw))
            .h(px(ih))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |app, event: &ClickEvent, _, cx| {
                let file = &mut app.files;
                let bounds = file.scroll.bounds();
                let delta = event.position() - bounds.center();
                file.zoomed = !file.zoomed;
                let offset = |size: f32, viewport: f32, d: Pixels| {
                    let extent = (size * 2.5 - viewport).max(0.);
                    px(-(extent * 0.5 + f32::from(d) * 2.5).clamp(0., extent))
                };
                file.scroll.set_offset(if file.zoomed {
                    point(offset(iw, width, delta.x), offset(ih, vh, delta.y))
                } else {
                    Point::default()
                });
                cx.notify();
            }))
            .child(img(image).size_full().object_fit(ObjectFit::Contain));
            return backdrop.child(
                col()
                    .size_full()
                    .child(
                        row().h(px(60.)).justify_end().pr(px(8.)).child(
                            close
                                .min_h(px(44.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                        ),
                    )
                    .child(
                        div()
                            .id("image-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_scroll()
                            .track_scroll(&file.scroll)
                            .child(
                                div()
                                    .flex()
                                    .w(px(width.max(iw)))
                                    .h(px(vh.max(ih)))
                                    .items_center()
                                    .justify_center()
                                    .child(picture),
                            ),
                    ),
            );
        }
        let mut header = row()
            .flex_none()
            .gap(px(if narrow { 6. } else { 8. }))
            .px(px(if narrow { 10. } else { 16. }))
            .py(px(if narrow { 10. } else { 12. }))
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(EDGE))
            .when(narrow, |el| el.flex_wrap())
            .child(
                mono()
                    .text_size(scaled(14.))
                    .min_w_0()
                    .truncate()
                    .when_else(narrow, |s| s.w_full().flex_none(), |s| s.flex_1())
                    .id("file-name")
                    .when(cfg!(desktop), |el| {
                        let path = file.path.clone();
                        el.tooltip(move |w, cx| Tooltip::new(path.clone()).build(w, cx))
                    })
                    .child(name),
            );
        if file.source.is_some() {
            if file.markdown.is_some() || kind(&file.path) == "html" {
                header = header.child(
                    button(
                        "file-mode",
                        if file.rendered { "Source" } else { "Preview" }.into(),
                    )
                    .on_click(cx.listener(|app, _, w, cx| app.toggle_file(w, cx))),
                );
            }
            header = header.child(
                button(
                    "file-copy",
                    if file.copied.is_some() {
                        "Copied"
                    } else {
                        "Copy"
                    }
                    .into(),
                )
                .on_click(cx.listener(|app, _, _, cx| app.copy_file(cx))),
            );
        }
        let edit = self.edit_label(&file.key).filter(|_| file.source.is_some());
        if let Some(label) = edit.clone() {
            header = header.child(button("file-edit", label).on_click(cx.listener(
                |app, _, _, cx| {
                    let file = &app.files;
                    let line = file.range.as_ref().map(|range| range.start + 1);
                    let (key, path) = (file.key.clone(), file.path.clone());
                    app.open_in_editor(&key, &path, line, cx);
                },
            )));
        }
        // A page is for a browser, and other files for whatever can show them.
        // What could run instead has only its path to offer.
        let external_too = kind(&file.path) == "html" || self.editor().is_none();
        if file.local && viewable(&file.path) && (edit.is_none() || external_too) {
            header = header.child(button("file-external", "Open externally".into()).on_click(
                cx.listener(|app, _, _, cx| {
                    app.files.error = external(&app.files.path).err();
                    cx.notify();
                }),
            ));
        } else if file.local && edit.is_none() {
            header = header.child(
                button("file-path", "Copy path".into()).on_click(cx.listener(|app, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(app.files.path.clone()));
                    app.inform(None, "Path copied.");
                    cx.notify();
                })),
            );
        }
        let mut panel = col()
            .w(px(if narrow {
                width
            } else {
                (width * 0.94).min(1200.)
            }))
            .h(px(if narrow { height } else { height * 0.9 }))
            .overflow_hidden()
            .occlude()
            .border_1()
            .border_color(rgb(EDGE))
            .bg(rgb(BG))
            .text_color(rgb(TX))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                header
                    .when(narrow, |s| s.child(div().flex_1()))
                    .child(close),
            );
        let note = |text: String| div().p(px(24.)).text_color(rgb(MUTED)).child(text);
        if let Some(error) = &file.error {
            panel = panel.child(note(error.clone()));
        }
        let Some(source) = &file.source else {
            return backdrop
                .child(panel.when(file.error.is_none(), |s| s.child(note("Loading…".into()))));
        };
        if source.text.is_empty() {
            panel = panel.child(note("Empty file".into()));
        } else if file.rendered
            && let Some(html) = &file.html
        {
            panel = panel.child(div().flex_1().min_h_0().child(html.clone()));
        } else if file.rendered
            && let Some(timeline) = &file.markdown
        {
            let body = timeline.update(cx, |_, cx| {
                content::render("preview-markdown", &source.text, w, cx)
            });
            panel = panel.child(
                col()
                    .id("file-markdown")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&file.scroll)
                    .items_center()
                    .child(
                        col()
                            .flex_none()
                            .w_full()
                            .max_w(px(720.))
                            .px(px(20.))
                            .py(px((width * 0.04).clamp(18., 48.)))
                            .text_size(scaled(16.))
                            .child(body),
                    ),
            );
        } else {
            let list = uniform_list(
                "file-source",
                source.lines.len(),
                cx.processor(move |app, range: Range<usize>, _, _| {
                    let file = &app.files;
                    let Some(source) = &file.source else {
                        return Vec::new();
                    };
                    range
                        .map(|i| {
                            source.row(
                                i,
                                file.range.as_ref().is_some_and(|r| r.contains(&i)),
                                narrow,
                            )
                        })
                        .collect()
                }),
            )
            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            .with_width_from_item(Some(source.widest))
            .track_scroll(&file.lines)
            .size_full();
            panel = panel.child(div().flex_1().min_h_0().py(px(16.)).child(list));
        }
        backdrop.child(panel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn line_links_are_one_based_and_inclusive() {
        assert_eq!(line_range("a.rs#L3-L7"), Some(2..7));
        assert_eq!(line_range("a.rs#l3-7"), Some(2..7));
        assert_eq!(line_range("a.rs#L3-1"), Some(2..3));
        assert_eq!(line_range("a.rs#L3"), Some(2..3));
        for href in ["#L0", "#L1-L", "#L5+1", "#L5-3-2", "#L99:3", "#L-1"] {
            assert_eq!(line_range(href), None);
        }
    }
    #[::core::prelude::v1::test]
    fn previews_distinguish_sources_and_external_files() {
        assert!(external_only("/dir/export.PDF"));
        assert!(external_only("/dir/media.mP4"));
        for path in ["/dir/score.WAV", "/dir/recording.mp3"] {
            assert_eq!(kind(path), "audio");
            assert!(
                external_only(path),
                "The label still opens the original file"
            );
        }
        for path in ["/dir/doc.html", "/dir/a.PNG", "/dir/a.pdf", "/dir/a.zip"] {
            assert!(viewable(path), "{path}");
        }
        for path in [
            "/dir/run.command",
            "/dir/run.sh",
            "/dir/run.bat",
            "/dir/Setup.exe",
            "/dir/a.desktop",
            "/dir/a.app",
            "/dir/a.pdf.command",
            "/dir/a.workflow",
            "/dir/configure",
            "/dir/main.rs",
            "/dir.pdf/configure",
        ] {
            assert!(!viewable(path) && !external_only(path), "{path}");
        }
        assert!(!external_only("/dir/archive.zip/file.rs"));
        assert!(!external_only("/dir/doc.html"));
        assert_eq!(language("/dir/notes.mkdn"), "markdown");
        assert_eq!(language("/dir/lib.rs"), "rs");
        assert_eq!(language("/dir/components/app.tsx"), "tsx");
        assert_eq!(language("/dir/cargo.lock"), "toml");
        assert!(image_asset(&json!({"mimeType":"text/html", "data":"AQID"})).is_none());
    }
    #[::core::prelude::v1::test]
    fn preview_preserves_copy_and_byte_ranges() {
        let original = "a\tβ\r\n\nend\n";
        let s = Source::new(original.into());
        assert_eq!(s.text.as_ref(), original);
        assert_eq!(s.lines.len(), 3);
        assert_eq!(&s.display[s.lines[0].clone()], "a   β");
        assert_eq!(&s.display[s.lines[2].clone()], "end");
        assert_eq!(s.widest, 0);
        assert!(Source::new(String::new()).lines.is_empty());
    }
}
