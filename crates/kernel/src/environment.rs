//! The workspace of the open session: a review of its changes, beside the
//! conversation or in its place, and copies to this computer.
use super::*;
use gpui_kit::{base::SelectableText, component::live_region::LiveRegion};
use review::{Body, Item, Known, Name, Origin, Review};

/// The narrowest window that shows a review beside the conversation.
const BESIDE: f32 = 1100.;
/// Rows whose syntax is colored. Generated files can have far more.
const COLOR_LIMIT: usize = 20_000;

struct Transfer {
    id: Uuid,
    destination: String,
    progress: String,
}

pub(super) struct Environment {
    /// The review stays loaded while it is closed, so it opens where it was.
    open: bool,
    /// The session that it belongs to, and the folder that session works in.
    key: String,
    home: String,
    source: String,
    path: String,
    request: Option<Uuid>,
    review: Option<Review>,
    review_error: Option<String>,
    /// The request for one file. There is only one at a time.
    loading: Option<Uuid>,
    coloring: Option<Task<()>>,
    focus: Option<FocusHandle>,
    list: ListState,
    names: UniformListScrollHandle,
    names_folded: bool,
    /// What is compared, in full, with the other worktrees.
    about: bool,
    /// The pointer went down on a line number and picks lines until it goes up.
    picking: bool,
    transfer: Option<Transfer>,
    transfer_error: Option<String>,
    saved: Option<String>,
    copied: bool,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            open: false,
            key: String::new(),
            home: String::new(),
            source: String::new(),
            path: String::new(),
            request: None,
            review: None,
            review_error: None,
            loading: None,
            coloring: None,
            focus: None,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            names: UniformListScrollHandle::new(),
            // A phone needs the room for the lines.
            names_folded: cfg!(mobile),
            about: false,
            picking: false,
            transfer: None,
            transfer_error: None,
            saved: None,
            copied: false,
        }
    }
}

// Copies between machines need this one to be hosted, even for local sessions.
fn hosting(mesh: &Value) -> Option<&str> {
    mesh["hosting"].as_str().filter(|s| !s.is_empty())
}

impl Environment {
    fn destination<'a>(&self, mesh: &'a Value) -> Option<&'a str> {
        hosting(mesh).filter(|d| !self.source.is_empty() && *d != self.source)
    }

    fn locked(&self) -> bool {
        self.transfer.is_some() || self.saved.is_some()
    }

    /// Show a review and go on where the user was. False if it is not wanted.
    fn reviewed(&mut self, request: Uuid, result: Result<Review, String>) -> bool {
        if self.request != Some(request) {
            return false;
        }
        self.request = None;
        // They belong to files of the old list.
        (self.loading, self.coloring) = (None, None);
        let mut review = match result {
            Ok(review) => review,
            Err(error) => {
                self.review_error = Some(error);
                return false;
            }
        };
        self.review_error = None;
        let top = self.list.logical_scroll_top();
        let mut place = ListOffset::default();
        if let Some(old) = &self.review {
            review.adopt(old);
            if let Some((item_ix, exact)) = review.follow(old, top.item_ix) {
                place = ListOffset {
                    item_ix,
                    offset_in_item: if exact { top.offset_in_item } else { px(0.) },
                };
            }
        }
        self.list.reset(review.items.len());
        self.list.scroll_to(place);
        self.review = Some(review);
        true
    }

    /// List the review again after files were folded or loaded.
    fn arrange(&mut self) {
        if let Some(review) = &mut self.review {
            let (range, count) = review.arrange();
            self.list.splice(range, count);
        }
    }

    /// The file that keys act on: the current one, unless it was scrolled away.
    fn here(&self) -> Option<usize> {
        let review = self.review.as_ref()?;
        if let Some(pick) = review.pick {
            return Some(pick.file);
        }
        let top = review.file_at(self.list.logical_scroll_top().item_ix);
        let view = self.list.viewport_bounds();
        let shown = |file: &usize| {
            let header = review.index(Item::File(*file));
            let bounds = header.and_then(|item| self.list.bounds_for_item(item));
            Some(*file) == top || bounds.is_some_and(|bounds| bounds.intersects(&view))
        };
        review.current.filter(shown).or(top)
    }

    /// Bring the picked line or the current file into view.
    fn reveal(&self, by_line: bool) {
        let Some(review) = &self.review else {
            return;
        };
        let name = |file| review.names().iter().position(|n| *n == Name::File(file));
        if let Some(index) = review.current.and_then(name) {
            self.names.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        if let Some(pick) = review.pick {
            // The start of a change matters more than its end.
            let first = (!by_line).then_some(pick.anchor);
            for row in std::iter::once(pick.head).chain(first) {
                if let Some(item) = review.index(Item::Row(pick.file, row)) {
                    self.list.scroll_to_reveal_item(item);
                }
            }
        } else if let Some(item_ix) = review.current.and_then(|f| review.index(Item::File(f))) {
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
        }
    }

    fn finished(&mut self, id: Uuid, result: Response) {
        if self.transfer.as_ref().is_none_or(|job| job.id != id) {
            return;
        }
        self.transfer = None;
        match result.and_then(|v| {
            v["cwd"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "The machine did not return the saved folder path.".into())
        }) {
            Ok(path) => self.saved = Some(path),
            Err(error) => self.transfer_error = Some(error),
        }
    }
}

impl Kernel {
    /// Whether the page of the open session holds a review.
    pub(super) fn reviewing(&self) -> bool {
        self.environment.open
            && self.active() == Some(self.environment.key.as_str())
            && self.session().is_some()
            && self.panel != Panel::Workspace
            && !self.dock_child_active()
    }

    /// Whether the open review still waits for its files.
    pub(super) fn reviewing_changes(&self) -> bool {
        self.environment.request.is_some()
    }

    /// The file at the top of the open review.
    pub(super) fn change_in_view(&self) -> Option<usize> {
        let top = self.environment.list.logical_scroll_top().item_ix;
        self.environment.review.as_ref()?.file_at(top)
    }

    /// Whether that review leaves room for the conversation.
    pub(super) fn docks_review(&self, w: &Window) -> bool {
        self.reviewing() && cfg!(desktop) && w.viewport_size().width >= px(BESIDE)
    }

    /// Whether that review takes the place of the conversation.
    pub(super) fn review_page(&self, w: &Window) -> bool {
        self.reviewing() && !self.docks_review(w)
    }

    pub(super) fn review_focused(&self, w: &Window, cx: &App) -> bool {
        let focus = self.environment.focus.as_ref();
        self.reviewing() && focus.is_some_and(|focus| focus.contains_focused(w, cx))
    }

    pub(super) fn focus_review(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let focus = self
            .environment
            .focus
            .get_or_insert_with(|| cx.focus_handle());
        w.focus(focus, cx);
    }

    /// The machine that holds the files of a session.
    fn review_source(&self, entry: &Entry) -> String {
        // Only a hosting service knows which commit a copied workspace started from.
        let copied = entry.harness["environmentId"].is_string();
        match hosting(&self.mesh) {
            Some(own) if copied && entry.host.is_empty() => own.to_owned(),
            _ => entry.host.clone(),
        }
    }

    /// Remember the state of the folder before the agent can change it.
    pub(super) fn record_start(&self, key: &str) {
        let Some(entry) = self.catalog.get(key) else {
            return;
        };
        let Some(path) = entry.harness["cwd"].as_str().filter(|p| !p.is_empty()) else {
            return;
        };
        let key = key.to_owned();
        self.call(
            &self.review_source(entry),
            "workspace_start",
            json!({"path":path}),
            // Older hosts don't know this. The review says what is missing then.
            move |app, result, _, _| {
                if let (Ok(start), Some(session)) = (result, app.sessions.get_mut(&key)) {
                    session.start = Some(start);
                    app.keep_start(&key);
                }
            },
        );
    }

    /// Store that state with the session, once the agent has given it an ID.
    pub(super) fn keep_start(&mut self, key: &str) {
        let (Some(entry), Some(session)) = (self.catalog.get(key), self.sessions.get_mut(key))
        else {
            return;
        };
        if entry.session_id.is_none() || !session.connected() {
            return;
        }
        let Some(start) = session.start.take() else {
            return;
        };
        let home = &entry.harness["cwd"];
        self.call(
            &self.review_source(entry),
            "workspace_start",
            json!({"path":home, "home":home, "session":entry.session_id, "start":start}),
            |_, _, _, _| {},
        );
    }

    /// The command and the button in the header open and close it.
    pub(super) fn toggle_environment(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.reviewing() {
            self.close_environment(w, cx);
        } else {
            self.open_environment(w, cx);
        }
    }

    /// The shortcut brings the keyboard to a review beside the conversation.
    pub(super) fn reach_environment(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.review_focused(w, cx) || self.review_page(w) {
            self.close_environment(w, cx);
        } else {
            self.open_environment(w, cx);
        }
    }

    pub(super) fn open_environment(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.current() else {
            self.warn(
                None,
                "Open a session to review the changes in its workspace.",
            );
            return;
        };
        if self.read_only(entry) {
            self.warn(None, "You can read this session, but not its files.");
            return;
        }
        let Some(path) = entry.harness["cwd"].as_str().filter(|p| !p.is_empty()) else {
            return;
        };
        if self.reviewing() {
            self.focus_review(w, cx);
            cx.notify();
            return;
        }
        let source = self.review_source(entry);
        let (key, path) = (entry.key.clone(), path.to_owned());
        let env = &self.environment;
        if env.key != key || env.home != path || env.source != source {
            self.cancel_environment();
            self.cancel_review();
            self.environment = Environment {
                key,
                source,
                home: path.clone(),
                path,
                focus: self.environment.focus.take(),
                ..Default::default()
            };
        }
        self.environment.open = true;
        self.find_editors();
        self.review_environment(cx);
        self.focus_review(w, cx);
    }

    pub(super) fn close_environment(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let focused = self.review_focused(w, cx) || self.review_page(w);
        self.cancel_environment();
        self.cancel_review();
        self.environment.open = false;
        // It would open with these the next time.
        (self.environment.saved, self.environment.transfer_error) = (None, None);
        if focused && cfg!(desktop) {
            self.focus(w, cx);
        }
        cx.notify();
    }

    /// Stop the Git work for a review that nobody waits for any more.
    fn cancel_review(&mut self) {
        if let Some(id) = self.environment.request.take() {
            self.call(
                &self.environment.source,
                "workspace_review_cancel",
                json!({"id":id}),
                |_, _, _, _| {},
            );
        }
    }

    /// The agent may have changed files, or can be asked again.
    pub(super) fn refresh_review(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.environment.open && self.environment.key == key {
            self.review_environment(cx);
        }
    }

    fn review_environment(&mut self, cx: &mut Context<Self>) {
        self.cancel_review();
        let request = Uuid::new_v4();
        let env = &mut self.environment;
        env.request = Some(request);
        env.copied = false;
        let mut args = json!({"path":env.path, "home":env.home, "id":request});
        if let Some(entry) = self.catalog.get(&self.environment.key) {
            args["session"] = json!(entry.session_id);
            args["root"] = entry
                .branch
                .as_ref()
                .map_or(Value::Null, |branch| branch["root"].clone());
        }
        self.call(
            &self.environment.source,
            "workspace_review",
            args,
            move |app, result, _, cx| app.read_review(request, result, cx),
        );
        cx.notify();
    }

    fn read_review(&mut self, request: Uuid, result: Response, cx: &mut Context<Self>) {
        if self.environment.request != Some(request) {
            return;
        }
        let env = &self.environment;
        let session = self.sessions.get(&env.key);
        let known = Known {
            folder: env.path.clone(),
            home: env.home.clone(),
            remote: self
                .catalog
                .get(&env.key)
                .is_some_and(|entry| !entry.host.is_empty()),
            edits: session.map(|s| s.state.edits()).unwrap_or_default(),
            viewed: self
                .catalog
                .get(&env.key)
                .map(|entry| entry.viewed.clone())
                .unwrap_or_default(),
        };
        // Patches can be long, so they are read off the UI thread.
        cx.spawn(async move |this, cx| {
            let review = cx
                .background_spawn(async move { result.and_then(|v| Review::read(v, &known)) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.environment.reviewed(request, review)
                    && let Some(review) = &app.environment.review
                    && let Some(entry) = app.catalog.get_mut(&app.environment.key)
                    && review.prune(&mut entry.viewed)
                {
                    app.dirty = true;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask for a file that is in view and was left out of the review.
    fn load_change(&mut self, file: usize, cx: &mut Context<Self>) {
        let env = &mut self.environment;
        if env.loading.is_some() {
            return;
        }
        let Some(mut args) = env.review.as_mut().and_then(|r| r.request(file)) else {
            return;
        };
        let id = Uuid::new_v4();
        args["id"] = json!(id);
        env.loading = Some(id);
        self.call(
            &self.environment.source,
            "workspace_review",
            args,
            move |app, result, _, cx| {
                let env = &mut app.environment;
                if env.loading != Some(id) {
                    return;
                }
                env.loading = None;
                if let Some(review) = &mut env.review {
                    review.loaded(file, result);
                }
                env.arrange();
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Color the syntax of a file in view, off the UI thread.
    fn color_change(&mut self, file: usize, cx: &mut Context<Self>) {
        let env = &mut self.environment;
        let light = is_light();
        let entry = env.review.as_mut().and_then(|r| r.files.get_mut(file));
        let (None, Some(entry)) = (&env.coloring, entry) else {
            return;
        };
        let Body::Lines(diff) = &entry.body else {
            return;
        };
        if entry
            .colors
            .as_ref()
            .is_some_and(|(for_light, _)| *for_light == light)
        {
            return;
        }
        if diff.len() > COLOR_LIMIT {
            entry.colors = Some((light, Default::default()));
            return;
        }
        let diff = diff.clone();
        let language = files::language(&entry.path.to_ascii_lowercase()).to_owned();
        env.coloring = Some(cx.spawn(async move |this, cx| {
            let colors = cx
                .background_spawn(async move { diff.colors(&language, light) })
                .await;
            let _ = this.update(cx, |app, cx| {
                let env = &mut app.environment;
                let entry = env.review.as_mut().and_then(|r| r.files.get_mut(file));
                if let Some(entry) = entry {
                    entry.colors = Some((light, colors.into()));
                }
                env.coloring = None;
                cx.notify();
            });
        }));
    }

    fn fold_change(&mut self, file: usize, folded: bool, cx: &mut Context<Self>) {
        if let Some(review) = &mut self.environment.review {
            review.files[file].folded = folded;
            review.current = Some(file);
            review.pick = review.pick.filter(|pick| !folded || pick.file != file);
        }
        self.environment.arrange();
        cx.notify();
    }

    fn mark_change(&mut self, file: usize, viewed: bool, cx: &mut Context<Self>) -> bool {
        let env = &mut self.environment;
        let (Some(review), Some(entry)) = (&mut env.review, self.catalog.get_mut(&env.key)) else {
            return false;
        };
        if !review.mark(file, viewed, &mut entry.viewed) {
            return false;
        }
        review.current = Some(file);
        self.dirty = true;
        env.arrange();
        cx.notify();
        true
    }

    /// Show a file that was chosen from the list of names.
    fn go_to_change(&mut self, file: usize, cx: &mut Context<Self>) {
        if let Some(review) = &mut self.environment.review {
            review.pick = None;
        }
        self.environment.names_folded |= cfg!(mobile);
        self.fold_change(file, false, cx);
        self.environment.reveal(false);
    }

    /// Put the picked lines above the draft. The user writes the rest and sends it.
    fn quote_change(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let review = self.environment.review.as_mut();
        let Some((review, quote)) = review.and_then(|r| r.quote().map(|quote| (r, quote))) else {
            return;
        };
        let views = self
            .catalog
            .active
            .as_ref()
            .and_then(|k| self.sessions.get(k));
        let Some(editor) = views
            .and_then(|s| s.views.as_ref())
            .map(|v| v.editor.clone())
        else {
            return;
        };
        review.pick = None;
        // The composer is on the page that the review covers.
        if self.review_page(w) {
            self.close_environment(w, cx);
        }
        editor.update(cx, |editor, cx| editor.quote(quote, w, cx));
        cx.notify();
    }

    /// Take the current file to the user's editor. Nothing here changes it.
    fn edit_change(&mut self, cx: &mut Context<Self>) {
        let env = &self.environment;
        let Some((review, file)) = env.review.as_ref().zip(env.here()) else {
            return;
        };
        let path = review
            .target(file)
            .and_then(|target| file_links::resolve(&env.path, &target));
        let Some(path) = path else {
            self.warn(
                None,
                "This file can’t be opened. It was deleted, or its place on disk is not known.",
            );
            cx.notify();
            return;
        };
        let (key, line) = (env.key.clone(), review.line_in(file));
        self.open_in_editor(&key, &path, line, cx);
    }

    /// Keys of a review that has the keyboard.
    pub(super) fn review_key(
        &mut self,
        key: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let held = &key.modifiers;
        if held.control || held.alt || held.platform || !self.review_focused(w, cx) {
            return false;
        }
        let env = &mut self.environment;
        let here = env.here();
        let Some(review) = &mut env.review else {
            if key.key != "escape" {
                return false;
            }
            self.close_environment(w, cx);
            return true;
        };
        let page = env.list.viewport_bounds().size.height * 0.8;
        match key.key.as_str() {
            "escape" if review.pick.take().is_some() => {}
            "escape" => {
                self.close_environment(w, cx);
                return true;
            }
            "enter" if review.pick.is_some() => {
                self.quote_change(w, cx);
                return true;
            }
            "e" => {
                self.edit_change(cx);
                return true;
            }
            "]" | "[" => {
                if review.step_file(here, key.key == "]") {
                    env.reveal(false);
                }
            }
            "n" | "p" => {
                if review.step_change(here, key.key == "n") {
                    env.reveal(false);
                }
            }
            "up" | "down" => {
                let down = key.key == "down";
                if review.step_line(here, down, held.shift) {
                    env.reveal(true);
                } else if review.pick.is_none() {
                    env.list.scroll_by(px(if down { 40. } else { -40. }));
                }
            }
            "left" | "right" => {
                if let Some(file) = here {
                    self.fold_change(file, key.key == "left", cx);
                }
            }
            "v" => {
                let Some(file) = here else {
                    return true;
                };
                let viewed = !review.files[file].viewed;
                if self.mark_change(file, viewed, cx) && viewed {
                    let env = &mut self.environment;
                    if let Some(review) = &mut env.review {
                        // On to the next file that is left to view.
                        let left = |i: &usize| !review.files[*i].folded;
                        review.current = (file..review.files.len()).find(left).or(Some(file));
                    }
                    env.reveal(false);
                }
            }
            "pageup" => env.list.scroll_by(-page),
            "pagedown" => env.list.scroll_by(page),
            "home" => env.list.scroll_to(ListOffset::default()),
            "end" => env.list.scroll_to_end(),
            _ => return false,
        }
        // A control that had the keyboard would also take the next Enter.
        self.focus_review(w, cx);
        true
    }

    pub(super) fn cancel_environment(&mut self) {
        if let Some(job) = self.environment.transfer.take() {
            self.inform(
                None,
                "Workspace copy cancelled. The original folder is unchanged.",
            );
            self.call(
                &job.destination,
                "workspace_cancel",
                json!({"id":job.id}),
                |_, _, _, _| {},
            );
        }
    }

    fn copy_environment(&mut self, cx: &mut Context<Self>) {
        let env = &mut self.environment;
        if env.locked() {
            return;
        }
        let Some(destination) = env.destination(&self.mesh) else {
            return;
        };
        let id = Uuid::new_v4();
        env.transfer_error = None;
        env.transfer = Some(Transfer {
            id,
            destination: destination.to_owned(),
            progress: "Checking workspace…".into(),
        });
        let args = json!({"id":id, "host":env.source, "path":env.path});
        self.call(
            destination,
            "workspace_prepare",
            args,
            move |app, result, _, cx| {
                app.environment.finished(id, result);
                cx.notify();
            },
        );
        Self::poll_environment(id, cx);
        cx.notify();
    }

    fn poll_environment(id: Uuid, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |app, _| {
                let Some(job) = app.environment.transfer.as_ref().filter(|j| j.id == id) else {
                    return;
                };
                if !app.environment.open {
                    app.cancel_environment();
                    return;
                }
                app.call(
                    &job.destination,
                    "workspace_progress",
                    json!({"id":id}),
                    move |app, result, _, cx| {
                        let Some(job) = app.environment.transfer.as_mut().filter(|j| j.id == id)
                        else {
                            return;
                        };
                        if let Ok(Value::String(message)) = result {
                            job.progress = message;
                            cx.notify();
                        }
                        Self::poll_environment(id, cx);
                    },
                );
            });
        })
        .detach();
    }

    /// The whole review, beside the conversation or in its place.
    pub(super) fn environment_view(
        &mut self,
        beside: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focus = self
            .environment
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let env = &self.environment;
        let machine = if env.source.is_empty() || hosting(&self.mesh) == Some(&env.source) {
            "this computer"
        } else {
            self.hosts
                .get(&env.source)
                .and_then(|host| host["name"].as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or(&env.source)
        };
        let header = row()
            .flex_none()
            .px(px(14.))
            .h(px(if cfg!(mobile) { 54. } else { 52. }))
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("Changes on {machine}")),
            )
            .child(
                ui::button(
                    "refresh-changes",
                    if env.request.is_some() {
                        "Checking…"
                    } else {
                        "Refresh"
                    },
                    ui::Kind::Quiet,
                )
                .disabled(env.request.is_some())
                .on_click(cx.listener(|app, _, _, cx| app.review_environment(cx))),
            )
            .child(
                ui::icon_button("close-changes", "x", "Close changes")
                    .on_click(cx.listener(|app, _, w, cx| app.close_environment(w, cx))),
            );
        // The conversation, and with it the request, is out of sight.
        let waiting = (!beside && self.question.is_some()).then(|| {
            row()
                .flex_none()
                .flex_wrap()
                .px(px(14.))
                .py(px(6.))
                .gap(px(8.))
                .border_b_1()
                .border_color(rgb(LINE))
                .child(icon("warning", 14., AMBER))
                .child(div().flex_1().min_w(px(160.)).child(LiveRegion::new(
                    "review-waiting",
                    "The agent is waiting for your answer.",
                )))
                .child(
                    ui::button("review-answer", "Go to request", ui::Kind::Secondary)
                        .on_click(cx.listener(|app, _, w, cx| app.go_to_request(w, cx))),
                )
        });
        let failed = env.review_error.as_ref().map(|error| {
            col()
                .flex_none()
                .p(px(14.))
                .gap(px(6.))
                .child("Could not check the working directory.")
                .child(notices::Problem::new("review-error", error))
        });
        let names = self.change_names(w, cx);
        // Over the rows, which would hide parts of a ring below them.
        let ring = (focus.is_focused(w) && w.last_input_was_keyboard())
            .then(|| div().absolute().inset_0().border_2().border_color(rgb(TX)));
        let body = if env.review.is_some() {
            view::virtual_list(
                &env.list,
                scaled(19.).to_pixels(w.rem_size()),
                list(
                    env.list.clone(),
                    cx.processor(|app, i, _, cx| app.change_item(i, cx)),
                )
                .size_full(),
            )
            .id("changes-body")
            .flex_1()
            .min_h_0()
        } else {
            div()
                .id("changes-body")
                .flex_1()
                .min_h_0()
                .p(px(14.))
                .when(env.request.is_some(), |el| {
                    el.child("Checking the working directory…")
                })
        };
        col()
            .id("changes")
            .role(Role::Region)
            .aria_label("Workspace changes")
            .track_focus(&focus)
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(rgb(BG))
            .child(header)
            .children(waiting)
            .children(failed)
            .children(names)
            .child(body)
            .children(self.picked_bar(cx))
            .children(self.copy_bar(cx))
            .children(ring)
    }

    /// The files with their size, to see the extent of a change and move in it.
    fn change_names(&self, w: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let env = &self.environment;
        let review = env.review.as_ref().filter(|r| !r.files.is_empty())?;
        let count = review.files.len();
        let viewed = review.files.iter().filter(|file| file.viewed).count();
        let mut label = format!("{count} {}", if count == 1 { "file" } else { "files" });
        if viewed > 0 {
            label.push_str(&format!(" · {viewed} viewed"));
        }
        let (added, removed) = review.totals();
        let open = !env.names_folded;
        let height = if cfg!(mobile) { ui::TOUCH } else { 28. };
        let entries = review.names().len();
        // Short enough to leave most of the page to the lines.
        // A row cut in half shows that more follow.
        let page = f32::from(w.viewport_size().height);
        let limit = page * if page < 760. { 0.2 } else { 0.3 } / height;
        let rows = if entries as f32 <= limit {
            entries as f32
        } else {
            (limit.floor() - 0.5).max(1.5)
        };
        Some(
            col()
                .flex_none()
                .border_b_1()
                .border_color(rgb(LINE))
                .child(
                    ui::control(
                        "change-names",
                        Role::Button,
                        format!("{label}, {added} lines added, {removed} removed"),
                    )
                    .aria_expanded(open)
                    .w_full()
                    .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 32. }))
                    .px(px(14.))
                    .gap(px(8.))
                    .hover(|s| s.bg(rgb(HOVER)))
                    .child(chevron(open))
                    .child(div().flex_1().min_w_0().child(label))
                    .child(timeline::stats((added, removed)))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.environment.names_folded ^= true;
                        cx.notify();
                    })),
                )
                .when(open, |el| {
                    el.child(
                        uniform_list(
                            "change-list",
                            entries,
                            cx.processor(move |app, range: std::ops::Range<usize>, _, cx| {
                                let names = app
                                    .environment
                                    .review
                                    .as_ref()
                                    .map(Review::names)
                                    .unwrap_or_default();
                                range
                                    .filter_map(|i| {
                                        Some(app.change_name(*names.get(i)?, height, cx))
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&env.names)
                        .w_full()
                        .h(px(rows * height)),
                    )
                }),
        )
    }

    fn change_name(&self, name: Name, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let Some(review) = &self.environment.review else {
            return div().into_any_element();
        };
        let index = match name {
            Name::Group(origin) => {
                return row()
                    .h(px(height))
                    .px(px(14.))
                    .text_size(scaled(12.))
                    .text_color(rgb(DIM))
                    .child(origin.title())
                    .into_any_element();
            }
            Name::File(index) => index,
        };
        let file = &review.files[index];
        let current = review.current == Some(index);
        let mut label = format!("{}, {}", file.path, file.word());
        if let Some((added, removed)) = file.stats {
            label.push_str(&format!(", {added} added, {removed} removed"));
        }
        for (applies, word) in [(file.committed, "committed"), (file.viewed, "viewed")] {
            if applies {
                label.push_str(", ");
                label.push_str(word);
            }
        }
        let color = if file.viewed { DIM } else { TX };
        ui::control(("change-name", index), Role::Button, label)
            .aria_selected(current)
            .w_full()
            .h(px(height))
            .px(px(14.))
            .gap(px(8.))
            .text_size(scaled(12.))
            .when(current, |s| s.bg(rgb(HOVER)))
            .hover(|s| s.bg(rgb(HOVER)))
            .child(
                row()
                    .flex_none()
                    .size(px(12.))
                    .when(file.viewed, |s| s.child(icon("check", 12., MUTED))),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.6))
                    .truncate()
                    .text_color(rgb(color))
                    .child(diff::visible(file.name())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(DIM))
                    .child(diff::visible(file.folder())),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(MUTED))
                    // Most files are edited, so only the others say more.
                    .children((file.word() != "Edited").then(|| file.word())),
            )
            .children(file.stats.map(|stats| timeline::stats(stats).flex_none()))
            .on_click(cx.listener(move |app, _, _, cx| app.go_to_change(index, cx)))
            .into_any_element()
    }

    fn change_item(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let review = self.environment.review.as_ref();
        let Some(item) = review.and_then(|review| review.items.get(i)).copied() else {
            return div().into_any_element();
        };
        match item {
            Item::Row(file, _) => self.color_change(file, cx),
            Item::Message(file) => self.load_change(file, cx),
            _ => {}
        }
        let content = match item {
            Item::Intro => self.changes_intro(cx).into_any_element(),
            Item::Group(origin) => group(origin, self.environment.names_folded).into_any_element(),
            Item::File(file) => self.change_header(file, cx).into_any_element(),
            Item::Row(file, row) => self.change_line(file, row, cx).into_any_element(),
            Item::Message(file) => self.change_message(file, cx).into_any_element(),
        };
        // Lines of different files have the same IDs.
        div()
            .id(("change-item", i))
            .w_full()
            .px(px(14.))
            .child(content)
            .into_any_element()
    }

    /// What is compared, in one line, so that the changes follow at once. What
    /// limits the list always shows. The rest opens on request.
    fn changes_intro(&self, cx: &mut Context<Self>) -> Div {
        let env = &self.environment;
        let path =
            || mono().child(SelectableText::new("review-path", env.path.clone()).in_paint_order());
        let body = col().w_full().gap(px(8.));
        let Some(review) = &env.review else {
            return body.py(px(12.)).child(path());
        };
        if !review.git {
            return body.py(px(12.)).child(path()).child(
                "This folder isn’t in a Git repository, so there is nothing to compare it with.",
            );
        }
        let caption = |text: String| {
            div()
                .text_size(scaled(12.))
                .text_color(rgb(MUTED))
                .child(text)
        };
        // A copy under way is of the folder that is shown.
        let others: Vec<_> = review
            .worktrees
            .iter()
            .filter(|path| **path != env.path && !env.locked())
            .cloned()
            .collect();
        let mut summary = review.summary.to_owned();
        match others.len() {
            0 => (),
            1 => summary.push_str(" · 1 other worktree"),
            n => summary.push_str(&format!(" · {n} other worktrees")),
        }
        let hint = if cfg!(mobile) {
            "Tap a line, then another, to write to the agent about them."
        } else {
            "Click a line number, or press N, to write to the agent about those lines."
        };
        let empty = review.files.is_empty();
        let about = env.about || empty;
        body.py(px(if empty { 12. } else { 4. }))
            .when(empty, |body| body.child("No changes."))
            .when(!empty, |body| {
                body.child(
                    ui::control("about-changes", Role::Button, summary.clone())
                        .aria_expanded(env.about)
                        .w_full()
                        .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 28. }))
                        .gap(px(8.))
                        .text_size(scaled(12.))
                        .text_color(rgb(MUTED))
                        .hover(|s| s.text_color(rgb(TX)))
                        .child(chevron(env.about))
                        .child(div().flex_1().min_w_0().child(summary))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.environment.about ^= true;
                            cx.notify();
                        })),
                )
            })
            .children(review.limits.iter().cloned().map(caption))
            // Another worktree than the one that the session works in.
            .when(about || env.path != env.home, |body| body.child(path()))
            .when(about, |body| {
                body.child(caption(review.against.clone()))
                    .when(!empty, |body| body.child(caption(hint.into())))
                    .when(!others.is_empty(), |body| {
                        body.child(caption("Other worktrees:".into()))
                    })
                    .children(others.into_iter().enumerate().map(|(index, path)| {
                        ui::control(("worktree", index), Role::Button, format!("Review {path}"))
                            .font_family(MONO)
                            .text_size(scaled(12.))
                            .w_full()
                            .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 28. }))
                            .px(px(8.))
                            .py(px(4.))
                            .bg(rgb(HOVER))
                            .hover(|s| s.bg(rgb(EDGE)))
                            .child(div().min_w_0().child(path.clone()))
                            .on_click(
                                cx.listener(move |app, _, _, cx| app.review_worktree(&path, cx)),
                            )
                    }))
            })
    }

    fn review_worktree(&mut self, path: &str, cx: &mut Context<Self>) {
        let env = &mut self.environment;
        if env.locked() {
            return;
        }
        env.path = path.to_owned();
        (env.review, env.review_error, env.about) = (None, None, false);
        self.review_environment(cx);
    }

    fn change_header(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let Some(review) = &self.environment.review else {
            return div();
        };
        let file = &review.files[index];
        let (folded, viewed) = (file.folded, file.viewed);
        let path = diff::visible(&file.path);
        let notes = file.notes();
        let label = if notes.is_empty() {
            path.clone()
        } else {
            format!("{path}, {notes}")
        };
        let shade = if review.current == Some(index) {
            EDGE
        } else {
            HOVER
        };
        row()
            .w_full()
            .mt(px(8.))
            .pr(px(8.))
            .gap(px(8.))
            .bg(rgb(shade))
            .child(
                ui::control(("change-file", index), Role::Button, label)
                    .aria_expanded(!folded)
                    .flex_1()
                    .min_w_0()
                    .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 32. }))
                    .px(px(8.))
                    .py(px(4.))
                    .gap(px(8.))
                    .child(chevron(!folded))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(scaled(12.))
                                    .child(path.clone()),
                            )
                            .when(!notes.is_empty(), |s| {
                                s.child(
                                    div()
                                        .text_size(scaled(12.))
                                        .text_color(rgb(MUTED))
                                        .child(notes),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.fold_change(index, !folded, cx);
                    })),
            )
            .children(file.stats.map(|stats| timeline::stats(stats).flex_none()))
            .children(review.target(index).map(|target| {
                ui::icon_button(("open-change", index), "external", format!("Open {path}"))
                    .on_click(cx.listener(move |app, _, w, cx| {
                        let env = &app.environment;
                        let (key, folder) = (env.key.clone(), env.path.clone());
                        app.open_file(&key, &target, Some(&folder), w, cx);
                    }))
            }))
            .when(review.grouped() && file.stamp.is_some(), |s| {
                s.child(
                    ui::checkbox(("viewed", index), "Viewed", viewed)
                        .label(format!("Viewed {path}"))
                        .flex_none()
                        .text_size(scaled(12.))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.mark_change(index, !viewed, cx);
                        })),
                )
            })
    }

    fn change_line(&self, file: usize, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let review = self.environment.review.as_ref();
        let Some((review, entry)) = review.and_then(|r| Some((r, r.files.get(file)?))) else {
            return div().into_any_element();
        };
        let Body::Lines(diff) = &entry.body else {
            return div().into_any_element();
        };
        if let Some(place) = diff.section_at(line) {
            return ui::control("section", Role::Button, format!("Select {place}"))
                .w_full()
                .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 0. }))
                .hover(|s| s.bg(rgb(HOVER)))
                .child(diff.styled(line, &[], false))
                .on_click(cx.listener(move |app, _, w, cx| {
                    if let Some(review) = &mut app.environment.review {
                        review.pick_section(file, line);
                    }
                    app.focus_review(w, cx);
                    cx.notify();
                }))
                .into_any_element();
        }
        let picked = review
            .pick
            .is_some_and(|pick| pick.file == file && pick.rows().contains(&line));
        let colors = entry.colors.as_ref().and_then(|(_, rows)| rows.get(line));
        let colors = colors.map(Vec::as_slice).unwrap_or_default();
        let element = div()
            .relative()
            .w_full()
            .child(diff.styled(line, colors, picked));
        if diff.line_at(line).is_none() {
            return element.into_any_element();
        }
        if cfg!(mobile) {
            return element
                .id("pick")
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(review) = &mut app.environment.review {
                        let again = review
                            .pick
                            .is_some_and(|p| p.file == file && p.rows() == (line..=line));
                        if again {
                            review.pick = None;
                        } else {
                            review.pick_row(file, line, true);
                        }
                    }
                    cx.notify();
                }))
                .into_any_element();
        }
        element
            .on_mouse_move(cx.listener(move |app, e: &MouseMoveEvent, _, cx| {
                let env = &mut app.environment;
                env.picking &= e.dragging();
                if env.picking
                    && let Some(review) = &mut env.review
                    && review.pick.is_some_and(|pick| pick.file == file)
                    && review.pick_row(file, line, true)
                {
                    cx.notify();
                }
            }))
            // Text stays selectable, so only the number picks the line.
            .child(
                div()
                    .id("pick")
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(diff.margin())
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(TX).opacity(0.12)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, e: &MouseDownEvent, w, cx| {
                            w.prevent_default();
                            cx.stop_propagation();
                            app.environment.picking = true;
                            if let Some(review) = &mut app.environment.review {
                                review.pick_row(file, line, e.modifiers.shift);
                            }
                            app.focus_review(w, cx);
                            cx.notify();
                        }),
                    ),
            )
            .into_any_element()
    }

    fn change_message(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let review = self.environment.review.as_ref();
        let Some(file) = review.and_then(|review| review.files.get(index)) else {
            return div();
        };
        let message = col()
            .w_full()
            .px(px(8.))
            .py(px(8.))
            .gap(px(6.))
            .text_size(scaled(12.))
            .text_color(rgb(MUTED));
        if let Body::Failed(error) = &file.body {
            return message
                .child("Could not load this file.")
                .child(notices::Problem::new("change-error", error))
                .child(
                    row().child(button("retry-change", "Try again").on_click(cx.listener(
                        move |app, _, _, cx| {
                            if let Some(review) = &mut app.environment.review {
                                review.retry(index);
                            }
                            cx.notify();
                        },
                    ))),
                );
        }
        message.children(file.message().map(str::to_owned))
    }

    /// What is picked, and what can be done with it.
    fn picked_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let review = self.environment.review.as_ref()?;
        let index = review.pick?.file;
        let file = &review.files[index];
        let edit = self.edit_label(&self.environment.key);
        let edit = edit.filter(|_| review.target(index).is_some());
        let mut label = diff::visible(file.name());
        if let Some(lines) = review.lines_label() {
            label.push_str(&format!(", {lines}"));
        }
        Some(
            row()
                .flex_none()
                .flex_wrap()
                .px(px(14.))
                .py(px(8.))
                .gap(px(8.))
                .border_t_1()
                .border_color(rgb(EDGE))
                .bg(rgb(PANEL))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(140.))
                        .child(LiveRegion::new("picked-lines", label)),
                )
                .children(edit.map(|label| {
                    ui::button("edit-lines", label, ui::Kind::Secondary)
                        .shortcut(shortcuts::format("e"))
                        .on_click(cx.listener(|app, _, _, cx| app.edit_change(cx)))
                }))
                .child(
                    ui::button("quote-lines", "Add to message", ui::Kind::Primary)
                        .shortcut(shortcuts::format("enter"))
                        .on_click(cx.listener(|app, _, w, cx| app.quote_change(w, cx))),
                )
                .child(
                    ui::icon_button("clear-lines", "x", "Clear selection").on_click(cx.listener(
                        |app, _, _, cx| {
                            if let Some(review) = &mut app.environment.review {
                                review.pick = None;
                            }
                            cx.notify();
                        },
                    )),
                ),
        )
    }

    /// Copying the workspace from another machine to this one.
    fn copy_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let env = &self.environment;
        let offered = env.destination(&self.mesh).is_some();
        if !offered && !env.locked() && env.transfer_error.is_none() {
            return None;
        }
        let bar = col()
            .flex_none()
            .px(px(14.))
            .py(px(10.))
            .border_t_1()
            .border_color(rgb(EDGE))
            .gap(px(6.))
            .when_some(env.transfer_error.as_ref(), |bar, error| {
                bar.child("The workspace was not copied.")
                    .child(notices::Problem::new("transfer-error", error))
            });
        if let Some(path) = &env.saved {
            return Some(
                bar.child("Saved as a separate folder on this computer.")
                    .child(preview("saved-path", path))
                    .child(
                        row().child(
                            button("copy-path", if env.copied { "Copied" } else { "Copy path" })
                                .on_click(cx.listener(|app, _, _, cx| {
                                    if let Some(path) = &app.environment.saved {
                                        let path = path.clone();
                                        cx.write_to_clipboard(ClipboardItem::new_string(path));
                                        app.environment.copied = true;
                                        cx.notify();
                                    }
                                })),
                        ),
                    ),
            );
        }
        if let Some(job) = &env.transfer {
            return Some(
                bar.child(
                    row()
                        .child(div().flex_1().child(job.progress.clone()))
                        .child(button("cancel-copy", "Cancel").on_click(cx.listener(
                            |app, _, _, cx| {
                                app.cancel_environment();
                                cx.notify();
                            },
                        ))),
                ),
            );
        }
        let again = env.transfer_error.is_some();
        Some(bar.when(offered, |bar| {
            bar.child(
                row()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .text_size(scaled(12.))
                            .text_color(rgb(MUTED))
                            .child(
                                "A copy holds every change. The original folder stays as it is.",
                            ),
                    )
                    .child(
                        button(
                            "copy-workspace",
                            if again {
                                "Try again"
                            } else {
                                "Copy to this computer"
                            },
                        )
                        .on_click(cx.listener(|app, _, _, cx| app.copy_environment(cx))),
                    ),
            )
        }))
    }
}

fn chevron(open: bool) -> Svg {
    icon(if open { "chevron-down" } else { "chevron" }, 12., MUTED)
}

/// Says what the files below have in common. The list of files has the names of
/// the groups, so they show here only while it is folded.
fn group(origin: Origin, named: bool) -> Div {
    col()
        .w_full()
        .pt(px(8.))
        .pb(px(4.))
        .text_size(scaled(12.))
        .text_color(rgb(MUTED))
        .when(named, |s| {
            s.child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(TX))
                    .child(origin.title()),
            )
        })
        .child(origin.detail())
}

fn button(id: &'static str, label: &'static str) -> ui::Control {
    ui::button(id, label, ui::Kind::Secondary)
}

fn preview(id: &'static str, text: &str) -> Div {
    mono()
        .flex_none()
        .p(px(8.))
        .bg(rgb(BG))
        .child(SelectableText::new(id, text.to_owned()).in_paint_order())
}

#[cfg(test)]
mod tests {
    use super::{Environment, Review, Transfer, Uuid, json};

    #[test]
    fn only_copy_between_distinct_mesh_hosts() {
        let mut env = Environment::default();
        let mesh = json!({"hosting":"local"});
        assert_eq!(env.destination(&mesh), None);
        env.source = "local".into();
        assert_eq!(env.destination(&mesh), None);
        env.source = "remote".into();
        assert_eq!(env.destination(&json!({"hosting":null})), None);
        assert_eq!(env.destination(&mesh), Some("local"));
    }

    #[test]
    fn switching_worktrees_ignores_late_review() {
        let request = Uuid::new_v4();
        let mut env = Environment {
            request: Some(request),
            ..Default::default()
        };
        assert!(!env.reviewed(Uuid::new_v4(), Err("old folder".into())));
        assert!(env.review_error.is_none());
        let value =
            json!({"git":true,"worktrees":["/repo", "/other tree"],"status":" M a\n?? new"});
        let review = Review::read(value, &Default::default());
        assert!(env.reviewed(request, review));
        assert_eq!(env.list.item_count(), 3);
        assert_eq!(env.review.as_ref().unwrap().worktrees[1], "/other tree");
        // A failed refresh keeps what was there.
        env.request = Some(request);
        assert!(!env.reviewed(request, Err("offline".into())));
        assert!(env.review.is_some() && env.review_error.is_some());
    }

    #[test]
    fn cancelled_copy_cannot_replace_retry() {
        let id = Uuid::new_v4();
        let mut env = Environment {
            transfer: Some(Transfer {
                id,
                destination: "local".into(),
                progress: String::new(),
            }),
            ..Default::default()
        };
        env.finished(Uuid::new_v4(), Ok(json!({"cwd":"wrong"})));
        assert!(env.transfer.is_some() && env.saved.is_none());
        env.finished(id, Ok(json!({"cwd":"/saved copy"})));
        assert_eq!(env.saved.as_deref(), Some("/saved copy"));
        assert!(env.locked() && env.transfer.is_none());
    }
}
