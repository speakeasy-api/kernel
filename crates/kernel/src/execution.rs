use super::*;

// Keep the source editor mounted until the destination has a real ACP session.
// The job ID also distinguishes late transfer replies from a retry on the same draft.
pub(super) struct Preparation {
    id: Uuid,
    source: String,
    destination: String,
    target: Option<String>,
    text: String,
    blocks: Vec<Value>,
}

fn selectable(entry: &Entry, session: &Session) -> bool {
    entry.workspace_draft
        && !session.state.running
        && session.queued.is_empty()
        && workspace::registered(&entry.harness).is_some()
        && !entry.harness["additionalDirectories"]
            .as_array()
            .is_some_and(|dirs| !dirs.is_empty())
}

fn relocate(blocks: &mut [Value], source: &str, destination: &str) -> Result<(), String> {
    let prefix = editor::file_uri(&format!("{}/", source.trim_end_matches('/')));
    let root = editor::file_uri(destination.trim_end_matches('/'));
    for block in blocks {
        let Some(uri) = block["uri"].as_str().filter(|s| s.starts_with("file:")) else {
            continue;
        };
        if block["type"] == "resource_link" {
            let relative = uri
                .strip_prefix(&prefix)
                .filter(|path| !path.split('/').any(|part| matches!(part, ".." | "." | "")))
                .ok_or(
                    "Only attach files inside this workspace when starting on another machine.",
                )?;
            block["uri"] = json!(format!("{root}/{relative}"));
        } else if block["data"].is_string() {
            // Inline media is self-contained. Its local file path is not portable.
            block.as_object_mut().unwrap().remove("uri");
        }
    }
    Ok(())
}

impl Kernel {
    pub(super) fn sync_execution(
        &self,
        ed: &mut Editor,
        key: &str,
        preview: bool,
        cx: &mut Context<Editor>,
    ) {
        let Some(entry) = self.catalog.get(key) else {
            return;
        };
        let session = &self.sessions[key];
        let mut hosts = Vec::new();
        let mut selected = entry.host.clone();
        if !preview && selectable(entry, session) {
            let online = self.online();
            if let Some(host) = &session.destination {
                selected = host.clone();
            }
            if online.len() > 1 || selected != entry.host {
                hosts = online
                    .iter()
                    .map(|h| (h.clone(), self.machine_label(h)))
                    .collect();
                hosts.sort_by_key(|(h, label)| (h != &entry.host, label.to_lowercase()));
                if !online.contains(&selected) {
                    hosts.push((
                        selected.clone(),
                        format!("{} (offline)", self.machine_label(&selected)),
                    ));
                }
            }
        }
        let progress = self
            .preparation
            .as_ref()
            .filter(|p| p.source == key)
            .map(|p| {
                if p.target.is_some() {
                    "Starting session…".into()
                } else {
                    self.workspace.read(cx).progress.clone()
                }
            });
        ed.set_execution(entry.host.clone(), hosts, selected, progress, cx);
    }

    pub(super) fn prepare_prompt(
        &mut self,
        key: &str,
        text: &str,
        blocks: &[Value],
        uploads: &[(usize, std::path::PathBuf)],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preparation.is_some() || self.active() != Some(key) {
            return;
        }
        let entry = self.catalog.get(key).unwrap();
        let session = &self.sessions[key];
        let Some(destination) = session.destination.clone() else {
            return;
        };
        if !selectable(entry, session)
            || !session.connected()
            || !self.online().contains(&destination)
        {
            self.warn(
                Some(key),
                "The selected machine is unavailable. Choose an online machine.",
            );
            return;
        }
        self.notices.clear(key);
        let id = Uuid::new_v4();
        self.preparation = Some(Preparation {
            id,
            source: key.into(),
            destination: destination.clone(),
            target: None,
            text: text.into(),
            blocks: blocks.to_vec(),
        });
        if uploads.is_empty() {
            self.start_transfer(cx);
            return;
        }
        let uploads = uploads.to_vec();
        let blocks = std::mem::take(&mut self.preparation.as_mut().unwrap().blocks);
        self.workspace
            .update(cx, |p, _| p.progress = "Reading attachments…".into());
        cx.spawn_in(w, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { editor::load_uploads(blocks, uploads) })
                .await;
            let _ = this.update_in(cx, |app, w, cx| {
                let Some(job) = app.preparation.as_mut().filter(|p| p.id == id) else {
                    return;
                };
                match result {
                    Ok(blocks) => {
                        job.blocks = blocks;
                        app.start_transfer(cx);
                    }
                    Err(e) => {
                        let key = app.preparation.take().map(|p| p.source);
                        app.fail(key.as_deref(), "Could not read the attachments.", &e);
                    }
                }
                app.sync(w, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_transfer(&self, cx: &mut Context<Self>) {
        let job = self.preparation.as_ref().unwrap();
        let entry = self.catalog.get(&job.source).unwrap();
        self.workspace.update(cx, |p, cx| {
            p.prepare_prompt(
                job.id,
                entry.host.clone(),
                entry.harness.clone(),
                job.destination.clone(),
                cx,
            )
        });
    }

    pub(super) fn check_preparation(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.preparation
            && (self.active() != Some(&p.source)
                || !self.sessions.get(&p.source).is_some_and(|s| {
                    s.connected()
                        && self
                            .catalog
                            .get(&p.source)
                            .is_some_and(|e| selectable(e, s))
                })
                || p.target
                    .as_ref()
                    .is_some_and(|key| !self.sessions.get(key).is_some_and(|s| s.connecting)))
        {
            self.cancel_preparation(cx);
        }
    }

    pub(super) fn cancel_preparation(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.preparation.take() else {
            return;
        };
        if let Some(key) = p.target {
            if let Some(s) = self.sessions.remove(&key)
                && !s.alias.is_empty()
            {
                self.aliases.remove(&s.alias);
                self.call(
                    &s.route,
                    "acp_disconnect",
                    json!({"connectionId":s.alias}),
                    |_, _, _, _| {},
                );
            }
            self.catalog.remove_version(&key);
        } else {
            self.workspace
                .update(cx, |workspace, cx| workspace.cancel(cx));
        }
    }

    pub(super) fn prepared(&mut self, id: Uuid, result: Response, cx: &mut Context<Self>) {
        self.check_preparation(cx);
        let Some(p) = self
            .preparation
            .as_mut()
            .filter(|p| p.id == id && p.target.is_none())
        else {
            return;
        };
        let result = result.and_then(|harness| {
            let source = &self.catalog.get(&p.source).unwrap().harness;
            relocate(
                &mut p.blocks,
                source["cwd"].as_str().unwrap_or_default(),
                harness["cwd"].as_str().unwrap_or_default(),
            )?;
            Ok(harness)
        });
        let harness = match result {
            Ok(harness) => harness,
            Err(error) => {
                let source = self.preparation.take().map(|p| p.source);
                self.fail(source.as_deref(), "Could not copy the workspace.", &error);
                return;
            }
        };
        // Tag the source template immediately, before the next mesh catalog refresh.
        let source = self.catalog.get_mut(&p.source).unwrap();
        for field in ["workspaceId", "workspaceName"] {
            source.harness[field] = harness[field].clone();
        }
        let key = self.catalog.create(p.destination.clone(), harness);
        self.catalog.active = Some(p.source.clone());
        let entry = self.catalog.get_mut(&key).unwrap();
        entry.workspace_draft = true;
        entry.saved_at = chrono::Utc::now().to_rfc3339();
        p.target = Some(key.clone());
        if !self.connect(&key, json!("new"), false) {
            self.cancel_preparation(cx);
        }
    }

    pub(super) fn finish_preparation(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self
            .preparation
            .as_ref()
            .filter(|p| p.target.as_deref() == Some(key))
        else {
            return;
        };
        if self.active() != Some(&p.source) || !self.sessions[key].connected() {
            if let Some(error) = self.sessions[key].state.error.clone() {
                let source = p.source.clone();
                self.fail(
                    Some(&source),
                    "Could not start the session on that machine.",
                    &error,
                );
            }
            self.cancel_preparation(cx);
            return;
        }
        let p = self.preparation.take().unwrap();
        let source = self.sessions.get_mut(&p.source).unwrap();
        source.destination = None;
        if let Some(views) = &source.views {
            views
                .editor
                .update(cx, |ed, cx| ed.finish_preparation(w, cx));
        }
        self.catalog.get_mut(&p.source).unwrap().draft.clear();
        self.select(key, w, cx);
        self.send(key, p.text, p.blocks, cx);
        self.close_now(&p.source, false, false);
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Session, json, relocate, selectable};

    #[test]
    fn only_blank_registered_single_folder_sessions_can_change_machine() {
        let mut draft = Entry::default();
        draft.workspace_draft = true;
        draft.harness = json!({"cwd":"/project", "executable":"/bin/kit"});
        let mut session = Session::default();
        assert!(selectable(&draft, &session));
        session.queued.push_back(("first".into(), vec![]));
        assert!(!selectable(&draft, &session));
        session.queued.clear();
        draft.workspace_draft = false;
        assert!(!selectable(&draft, &session));
        draft.workspace_draft = true;
        draft.harness["additionalDirectories"] = json!(["/data"]);
        assert!(!selectable(&draft, &session));
        draft.harness = json!({"cwd":"/project", "executable":"custom"});
        assert!(!selectable(&draft, &session));
    }

    #[test]
    fn destination_links_use_the_checkout_and_inline_media_keeps_its_bytes() {
        let mut blocks = vec![
            json!({"type":"text", "text":"look at @a b"}),
            json!({"type":"resource_link", "uri":"file:///my%20repo/a%20b"}),
            json!({"type":"image", "uri":"file:///tmp/image.png", "data":"YQ=="}),
        ];
        relocate(&mut blocks, "/my repo/", "/Kernel Environments/example/").unwrap();
        assert_eq!(blocks[0]["text"], "look at @a b");
        assert_eq!(
            blocks[1]["uri"],
            "file:///Kernel%20Environments/example/a%20b"
        );
        assert_eq!(blocks[2], json!({"type":"image", "data":"YQ=="}));
    }

    #[test]
    fn links_outside_the_checkout_are_not_forwarded() {
        for uri in ["file:///repo-backup/file", "file:///repo/../other/file"] {
            let mut blocks = [json!({"type":"resource_link", "uri":uri})];
            assert!(relocate(&mut blocks, "/repo", "/copy").is_err());
        }
    }
}
