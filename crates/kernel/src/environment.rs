use super::*;
use gpui_kit::base::SelectableText;

/// Rows are not virtual inside the introduction of the list.
const NEW_FILE_LIMIT: usize = 100;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Review {
    git: bool,
    #[serde(default)]
    worktrees: Vec<String>,
    base: Option<String>,
    /// The repository has no commits.
    #[serde(default)]
    unborn: bool,
    /// Older hosts name untracked files only here.
    #[serde(default)]
    status: String,
    #[serde(default)]
    untracked: Vec<String>,
    #[serde(default)]
    untracked_truncated: bool,
    #[serde(default)]
    patch: String,
    /// All changed files, when the patch holds only some of them.
    files: Option<usize>,
    #[serde(default)]
    truncated: bool,
    #[serde(skip)]
    diff: diff::Diff,
    /// The introduction, then the rows of `diff`.
    #[serde(skip, default = "changes_list")]
    list: ListState,
}

fn changes_list() -> ListState {
    ListState::new(1, ListAlignment::Top, px(400.))
}

impl Review {
    fn read(value: Value) -> Result<Self, String> {
        let mut review: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        if review.untracked.is_empty() {
            let new = review.status.lines().filter_map(|l| l.strip_prefix("?? "));
            review.untracked = new.map(str::to_owned).collect();
        }
        review.diff = diff::Diff::parse(&std::mem::take(&mut review.patch));
        review.list.reset(review.diff.len() + 1);
        Ok(review)
    }

    fn tall(&self) -> bool {
        self.diff.len() + self.untracked.len() > 0
    }
}

struct Transfer {
    id: Uuid,
    destination: String,
    progress: String,
}

#[derive(Default)]
pub(super) struct Environment {
    source: String,
    path: String,
    request: Option<Uuid>,
    review: Option<Review>,
    review_error: Option<String>,
    transfer: Option<Transfer>,
    transfer_error: Option<String>,
    saved: Option<String>,
    copied: bool,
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

    fn reviewed(&mut self, request: Uuid, result: Response) {
        if self.request != Some(request) {
            return;
        }
        self.request = None;
        match result.and_then(Review::read) {
            Ok(review) => self.review = Some(review),
            Err(error) => self.review_error = Some(error),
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
    pub(super) fn open_environment(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.current() else {
            self.warn(
                None,
                "Open a session to review the changes in its workspace.",
            );
            return;
        };
        let Some(path) = entry.harness["cwd"].as_str().filter(|p| !p.is_empty()) else {
            return;
        };
        // Only a hosting service knows which commit a copied workspace started from.
        let copied = entry.harness["environmentId"].is_string();
        let source = match hosting(&self.mesh) {
            Some(own) if copied && entry.host.is_empty() => own,
            _ => &entry.host,
        };
        let environment = Environment {
            source: source.to_owned(),
            path: path.to_owned(),
            ..Default::default()
        };
        self.cancel_environment();
        self.environment = environment;
        self.show(Panel::Environment, w, cx);
        self.review_environment(cx);
    }

    fn review_environment(&mut self, cx: &mut Context<Self>) {
        let env = &mut self.environment;
        if env.locked() {
            return;
        }
        env.review = None;
        env.transfer_error = None;
        env.review_error = None;
        let request = Uuid::new_v4();
        env.request = Some(request);
        let args = json!({"path":env.path});
        self.call(
            &self.environment.source,
            "workspace_review",
            args,
            move |app, result, _, cx| {
                app.environment.reviewed(request, result);
                cx.notify();
            },
        );
        cx.notify();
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
                if app.panel != Panel::Environment {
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

    pub(super) fn environment_panel(&self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        let env = &self.environment;
        let label = if env.source.is_empty() || hosting(&self.mesh) == Some(&env.source) {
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
            .px(px(12.))
            .h(px(50.))
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .child(format!("Changes on {label}")),
            )
            .when(!env.locked(), |h| {
                h.child(
                    button("refresh-changes", "Refresh")
                        .disabled(env.request.is_some())
                        .on_click(cx.listener(|app, _, _, cx| app.review_environment(cx))),
                )
            })
            .child(view::dialog_close(cx));
        let body = if let Some(review) = env.review.as_ref().filter(|r| r.tall()) {
            view::virtual_list(
                &review.list,
                scaled(19.).to_pixels(w.rem_size()),
                list(
                    review.list.clone(),
                    cx.processor(|app, i, _, cx| app.changes_row(i, cx)),
                )
                .size_full(),
            )
            .id("changes-body")
            .flex_1()
            .min_h_0()
        } else {
            div()
                .id("changes-body")
                .min_h_0()
                .overflow_y_scroll()
                .child(self.changes_intro(cx))
        };
        let mut panel = col()
            .min_h_0()
            .when(self.changes_tall(), |panel| panel.flex_1())
            .child(header)
            .child(body);
        if env.destination(&self.mesh).is_some() || env.locked() || env.transfer_error.is_some() {
            let mut footer = col()
                .flex_none()
                .p(px(12.))
                .border_t_1()
                .border_color(rgb(EDGE))
                .gap(px(6.));
            if let Some(error) = &env.transfer_error {
                footer = footer
                    .child("The workspace was not copied.")
                    .child(notices::Problem::new("transfer-error", error));
            }
            if let Some(path) = &env.saved {
                footer = footer
                    .child("Saved as a separate folder on this computer.")
                    .child(preview("saved-path", path))
                    .child(
                        button("copy-path", if env.copied { "Copied" } else { "Copy path" })
                            .on_click(cx.listener(|app, _, _, cx| {
                                if let Some(path) = &app.environment.saved {
                                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                                    app.environment.copied = true;
                                    cx.notify();
                                }
                            })),
                    );
            } else if let Some(job) = &env.transfer {
                footer = footer.child(
                    row()
                        .child(div().flex_1().child(job.progress.clone()))
                        .child(button("cancel-copy", "Cancel").on_click(cx.listener(
                            |app, _, _, cx| {
                                app.cancel_environment();
                                cx.notify();
                            },
                        ))),
                );
            } else if env.destination(&self.mesh).is_some() {
                footer = footer.child(div().text_color(rgb(MUTED)).child("Create a separate copy of the working directory, with every change. The original folder stays unchanged."))
                    .child(button("copy-workspace", if env.transfer_error.is_some() { "Try again" } else { "Copy to this computer" }).on_click(cx.listener(|app,_,_,cx| app.copy_environment(cx))));
            }
            panel = panel.child(footer);
        }
        panel.into_any_element()
    }

    /// Whether the panel has a long list, which needs a fixed height.
    pub(super) fn changes_tall(&self) -> bool {
        self.environment.review.as_ref().is_some_and(Review::tall)
    }

    pub(super) fn scroll_changes(&self, key: &str) -> bool {
        let Some(review) = self.environment.review.as_ref().filter(|r| r.tall()) else {
            return false;
        };
        let list = &review.list;
        let page = list.viewport_bounds().size.height * 0.8;
        match key {
            "up" => list.scroll_by(px(-40.)),
            "down" => list.scroll_by(px(40.)),
            "pageup" => list.scroll_by(-page),
            "pagedown" => list.scroll_by(page),
            "home" => list.scroll_to(ListOffset::default()),
            "end" => list.scroll_to_end(),
            _ => return false,
        }
        true
    }

    fn changes_row(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        if i == 0 {
            return self.changes_intro(cx).into_any_element();
        }
        let Some(review) = &self.environment.review else {
            return div().into_any_element();
        };
        div()
            .px(px(14.))
            .when(i == review.diff.len(), |s| s.pb(px(14.)))
            .child(review.diff.row(i - 1))
            .into_any_element()
    }

    /// What is compared, and everything that a patch cannot show.
    fn changes_intro(&self, cx: &mut Context<Self>) -> Div {
        let env = &self.environment;
        let body = col().w_full().p(px(14.)).gap(px(10.)).child(
            mono()
                .flex_none()
                .child(SelectableText::new("review-path", env.path.clone()).in_paint_order()),
        );
        if env.request.is_some() {
            return body.child("Checking the working directory…");
        }
        if let Some(error) = &env.review_error {
            return body.child(notices::Problem::new("review-error", error));
        }
        let Some(review) = &env.review else {
            return body;
        };
        if !review.git {
            return body.child(
                "This folder isn’t in a Git repository, so there is nothing to compare it with.",
            );
        }
        let caption = |text: String| {
            div()
                .text_size(scaled(12.))
                .text_color(rgb(MUTED))
                .child(text)
        };
        let entry = |id: ElementId, label: String, path: String| {
            ui::control(id, Role::Button, label)
                .font_family(MONO)
                .text_size(scaled(12.))
                .w_full()
                .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 28. }))
                .px(px(8.))
                .py(px(4.))
                .bg(rgb(HOVER))
                .hover(|s| s.bg(rgb(EDGE)))
                .child(div().min_w_0().child(path))
        };
        let others: Vec<_> = review
            .worktrees
            .iter()
            .filter(|path| **path != env.path)
            .collect();
        let locked = env.locked();
        let body = body.when(!others.is_empty() && !locked, |body| {
            body.child(caption("Other worktrees".into()))
                .child(
                    col()
                        .gap(px(2.))
                        .children(others.into_iter().enumerate().map(|(index, path)| {
                            let next = path.clone();
                            entry(
                                ("worktree", index).into(),
                                format!("Review {path}"),
                                path.clone(),
                            )
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    if !app.environment.locked() {
                                        app.environment.path = next.clone();
                                        app.review_environment(cx);
                                    }
                                },
                            ))
                        })),
                )
        });
        let against = match &review.base {
            Some(base) => format!(
                "the commit this copy started from ({})",
                base.chars().take(10).collect::<String>()
            ),
            None if review.unborn => "an empty repository, as it has no commits yet".into(),
            None => "the last commit".into(),
        };
        let (shown, added, removed) = review.diff.totals();
        let body = if shown > 0 {
            let files = review.files.unwrap_or(shown).max(shown);
            body.child(
                row()
                    .flex_wrap()
                    .gap_x(px(10.))
                    .child(div().min_w_0().max_w_full().child(format!(
                        "{files} changed {}, compared with {against}",
                        if files == 1 { "file" } else { "files" }
                    )))
                    // Part of a patch has only part of the numbers.
                    .when(!review.truncated, |s| {
                        s.child(timeline::stats((added, removed)))
                    }),
            )
            .when(files > shown, |body| {
                body.child(caption(format!(
                    "This is a large change. The first {shown} {} are shown here.",
                    if shown == 1 { "file" } else { "files" }
                )))
            })
            .when(review.truncated && files == shown, |body| {
                body.child(caption(
                    "This is a large change. Only the first part is shown here.".into(),
                ))
            })
        } else if review.untracked.is_empty() {
            body.child(format!("No changes, compared with {against}."))
        } else {
            body.child(format!(
                "No changes to files that Git tracks, compared with {against}."
            ))
        };
        let new = review.untracked.len();
        if new == 0 {
            return body;
        }
        let rows = review
            .untracked
            .iter()
            .take(NEW_FILE_LIMIT)
            .enumerate()
            .map(|(index, path)| {
                let target = path.replace('%', "%25").replace('#', "%23");
                // Git lists a repository inside this one as a folder.
                let blocked = if path.ends_with('/') {
                    Some("This folder is a repository of its own")
                } else {
                    locked.then_some("Wait for the copy to finish")
                };
                entry(
                    ("new-file", index).into(),
                    format!("Open {path}"),
                    path.clone(),
                )
                .blocked(blocked)
                .on_click(cx.listener(move |app, _, w, cx| app.open_changed_file(&target, w, cx)))
            });
        body.child(caption(format!(
            "{new}{} new {}, not in Git yet",
            if review.untracked_truncated { "+" } else { "" },
            if new == 1 { "file" } else { "files" }
        )))
        .child(col().gap(px(2.)).children(rows))
        .when(new > NEW_FILE_LIMIT, |body| {
            body.child(caption(format!("And {} more.", new - NEW_FILE_LIMIT)))
        })
    }

    fn open_changed_file(&mut self, target: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.catalog.active.clone() else {
            return;
        };
        let folder = self.environment.path.clone();
        self.open_file(&key, target, Some(&folder), w, cx);
        self.files.back = self.panel == Panel::File;
    }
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
        env.reviewed(Uuid::new_v4(), Err("old folder".into()));
        assert!(env.review_error.is_none());
        env.reviewed(request, Ok(json!({"git":true,"worktrees":["/repo", "/other tree"],"status":" M a\n?? new","patch":"+line","truncated":true})));
        let review = env.review.unwrap();
        assert_eq!(review.worktrees[1], "/other tree");
        assert_eq!(review.untracked, ["new"]);
        assert_eq!(review.list.item_count(), 2);
        assert!(review.truncated);
        assert!(!Review::read(json!({"git":false})).unwrap().tall());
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
