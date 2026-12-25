use super::*;
use gpui_kit::base::SelectableText;

#[derive(serde::Deserialize)]
struct Review {
    git: bool,
    #[serde(default)]
    worktrees: Vec<String>,
    base: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    patch: String,
    #[serde(default)]
    truncated: bool,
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

// Workspace commands live on the mesh, even when the session runs locally.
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
        match result.and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string())) {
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
            return;
        };
        let Some(path) = entry.harness["cwd"].as_str().filter(|p| !p.is_empty()) else {
            return;
        };
        let source = if entry.host.is_empty() {
            hosting(&self.mesh).unwrap_or_default()
        } else {
            &entry.host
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
        if env.source.is_empty() {
            let Some(local) = hosting(&self.mesh) else {
                env.review_error =
                    Some("Start hosting this computer in Machines to review local changes.".into());
                cx.notify();
                return;
            };
            env.source = local.to_owned();
        }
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

    pub(super) fn environment_panel(&self, cx: &mut Context<Self>) -> AnyElement {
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
                        .on_click(cx.listener(|app, _, _, cx| app.review_environment(cx))),
                )
            })
            .child(view::dialog_close(cx));
        let mut body = col()
            .id("changes-body")
            .min_h_0()
            .overflow_y_scroll()
            .p(px(14.))
            .gap(px(10.))
            .child(
                mono()
                    .flex_none()
                    .child(SelectableText::new("review-path", env.path.clone()).in_paint_order()),
            );
        if env.request.is_some() {
            body = body.child("Checking the working directory…");
        } else if let Some(error) = &env.review_error {
            body = body.child(notices::Problem::new("review-error", error));
            if env.source.is_empty() {
                body = body.child(
                    row().child(
                        ui::button("review-machines", "Open Machines", ui::Kind::Secondary)
                            .on_click(cx.listener(|a, _, w, cx| a.show(Panel::Machines, w, cx))),
                    ),
                );
            }
        } else if let Some(review) = &env.review {
            if !review.git {
                body = body.child("This folder has no Git history to compare.");
            } else {
                if review.worktrees.len() > 1 && !env.locked() {
                    body = body.child("Switch working directory");
                    for (index, path) in review.worktrees.iter().enumerate() {
                        if path == &env.path {
                            continue;
                        }
                        let path = path.clone();
                        body = body.child(
                            ui::control(
                                ("worktree", index),
                                Role::Button,
                                format!("Review {path}"),
                            )
                            .font_family(MONO)
                            .text_size(scaled(12.))
                            .flex_none()
                            .p(px(8.))
                            .bg(rgb(HOVER))
                            .hover(|s| s.bg(rgb(EDGE)))
                            .child(path.clone())
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    if !app.environment.locked() {
                                        app.environment.path = path.clone();
                                        app.review_environment(cx);
                                    }
                                },
                            )),
                        );
                    }
                }
                if !review.status.is_empty() {
                    body = body
                        .child("Working tree")
                        .child(preview("working-tree", &review.status));
                }
                let base = review
                    .base
                    .as_deref()
                    .unwrap_or("HEAD")
                    .chars()
                    .take(10)
                    .collect::<String>();
                body = body.child(format!("Tracked changes since {base}"));
                if review.patch.is_empty() {
                    body = body.child("No tracked changes.");
                } else {
                    body = body.child(preview("tracked-patch", &review.patch));
                }
                if review.truncated {
                    body = body.child(div().text_color(rgb(AMBER)).child(
                        "The preview is truncated. The copy includes the full working state.",
                    ));
                }
            }
        }
        let mut panel = col().min_h_0().child(header).child(body);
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
                footer = footer.child(div().text_color(rgb(MUTED)).child("Create a separate copy of the working directory. The original folder stays unchanged."))
                    .child(button("copy-workspace", if env.transfer_error.is_some() { "Try again" } else { "Copy to this computer" }).on_click(cx.listener(|app,_,_,cx| app.copy_environment(cx))));
            }
            panel = panel.child(footer);
        }
        panel.into_any_element()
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
        env.reviewed(request, Ok(json!({"git":true,"worktrees":["/repo", "/other tree"],"status":"?? new","patch":"+line","truncated":true})));
        let review = env.review.unwrap();
        assert_eq!(review.worktrees[1], "/other tree");
        assert_eq!(review.patch, "+line");
        assert!(review.truncated);
        assert!(
            !serde_json::from_value::<Review>(json!({"git":false}))
                .unwrap()
                .git
        );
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
