use super::*;

impl Kernel {
    pub(super) fn edit(
        &mut self,
        key: &str,
        event: &EditorEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.benchmarking {
            if let EditorEvent::Draft(text) = event {
                self.catalog.get_mut(key).unwrap().draft = text.clone();
            }
            return;
        }
        match event {
            EditorEvent::Execution(host) => {
                if self.preparation.is_none()
                    && self.online().contains(host)
                    && let Some(entry) = self.catalog.get(key).filter(|e| e.workspace_draft)
                    && let Some(session) = self.sessions.get_mut(key)
                {
                    session.destination = (host != &entry.host).then(|| host.clone());
                }
            }
            EditorEvent::Prepare {
                text,
                blocks,
                uploads,
            } => self.prepare_prompt(key, text, blocks, uploads, w, cx),
            EditorEvent::CancelPreparation => {
                self.cancel_preparation(cx);
                self.sync(w, cx);
                self.focus(w, cx);
                return;
            }
            EditorEvent::Draft(text) => {
                if let Some(e) = self.catalog.get_mut(key) {
                    e.draft = text.clone();
                    self.dirty = true;
                }
                return;
            }
            EditorEvent::Send {
                text,
                blocks,
                steer,
            } => {
                if self.submit_preview(key, text, blocks, w, cx) {
                    return;
                }
                if *steer && !self.sessions[key].state.running {
                    self.inform(
                        Some(key),
                        "The turn had already finished, so this was sent as a new message.",
                    );
                }
                self.send(key, text.clone(), blocks.clone(), cx);
            }
            EditorEvent::Error(e) => self.fail(Some(key), "", e),
            EditorEvent::Cancel => self.cancel(key),
            EditorEvent::Config { id, value } => self.configure(key, id, value, None),
            EditorEvent::DisableForce(scope) => self.disable_force(key, scope, cx),
            EditorEvent::Configuration(id) => {
                self.show(Panel::Configuration, w, cx);
                self.preferences.sheet.open = id.clone();
            }
            EditorEvent::SaveProfile => {
                self.show(Panel::Configuration, w, cx);
                self.open_profile_form(true, w, cx);
            }
            EditorEvent::DiscoverHarnesses(request_id) => {
                self.discover_for_editor(key, *request_id);
                return;
            }
            EditorEvent::SwitchHarness(target, query) => {
                if self.active() == Some(key) {
                    self.switch_harness(target.clone(), w, cx);
                    if let Some(next) = self.active().filter(|next| *next != key) {
                        self.preferences.resume_picker = Some((next.to_owned(), query.clone()));
                    }
                }
            }
            EditorEvent::SaveDefault { id, value } => self.save_picker_default(key, id, value),
            EditorEvent::Local(line) => self.local(key, line, w, cx),
            EditorEvent::Search(query) => {
                self.search_sequence += 1;
                let seq = self.search_sequence;
                self.rpc(
                    key,
                    "acp_request",
                    json!({"method":"kit/files/search","params":{"query":query,"activation":seq}}),
                    move |app, key, r, _, cx| {
                        if app.search_sequence != seq {
                            return;
                        }
                        let files = r.unwrap_or_default()["matches"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|m| m["relative_path"].as_str().map(String::from))
                            .collect();
                        if let Some(v) = &app.sessions[&key].views {
                            v.editor.update(cx, |ed, cx| ed.set_files(files, cx));
                        }
                    },
                );
                return;
            }
        }
        self.sync(w, cx);
    }
    pub(super) fn timeline_event(
        &mut self,
        key: &str,
        event: &TimelineEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active() != Some(key) {
            return;
        }
        match event {
            TimelineEvent::Rewind(message) => self.preview_rewind(key, message, w, cx),
            TimelineEvent::Error(e) => self.fail(Some(key), "", e),
            TimelineEvent::Send(text) => self.send(
                key,
                text.clone(),
                vec![json!({"type":"text","text":text})],
                cx,
            ),
            TimelineEvent::Open(path) => self.open_file(key, path, None, w, cx),
        }
        cx.notify();
    }
    pub(super) fn configure(&self, key: &str, id: &str, value: &Value, decision: Option<Value>) {
        let save = decision.is_some()
            && matches!(&self.panel, Panel::Model(option, target, warning)
            if option == id && target == value && warning["saveDefaultFor"] == key);
        self.configure_option(key, id, value, decision, save);
    }
    pub(super) fn configure_option(
        &self,
        key: &str,
        id: &str,
        value: &Value,
        decision: Option<Value>,
        save: bool,
    ) {
        let session = &self.sessions[key];
        let mut params = json!({"sessionId":session.wire["sessionId"],"configId":id,"type":if value.is_boolean(){"boolean"}else{"id"},"value":value});
        if let Some(d) = decision {
            params["_meta"] = json!({"kit.model_switch":d});
        }
        let id = id.to_string();
        let value = value.clone();
        self.rpc(
            key,
            "acp_request",
            json!({"method":"session/set_config_option","params":params}),
            move |app, key, r, w, cx| {
                app.preference_result(&key, &id, &r, w, cx);
                match r {
                    Ok(data) => {
                        let state = &mut app.sessions.get_mut(&key).unwrap().state;
                        if let Some(opts) = data["configOptions"].as_array() {
                            state.config = opts.clone();
                        } else if let Some(opt) =
                            state.config.iter_mut().find(|o| o["configId"] == id)
                        {
                            opt["currentValue"] = value.clone();
                        }
                        if save
                            && state
                                .config
                                .iter()
                                .any(|o| o["configId"] == id && o["currentValue"] == value)
                        {
                            app.save_picker_default(&key, &id, &value);
                        }
                    }
                    Err(e) => {
                        if let Some(mut warning) = e
                            .find('{')
                            .and_then(|i| serde_json::from_str::<Value>(&e[i..]).ok())
                            .and_then(|v| v["data"].get("kit.model_switch").cloned())
                            && warning["token"].is_number()
                            && app.active() == Some(&key)
                        {
                            // Carry the choice only for the lifetime of this confirmation panel.
                            warning["saveDefaultFor"] = if save { json!(key) } else { Value::Null };
                            app.show(Panel::Model(id, value, warning), w, cx);
                        } else {
                            app.fail(Some(&key), "Could not change this setting.", &e);
                        }
                    }
                }
            },
        );
    }
    pub(super) fn report(
        &mut self,
        title: &str,
        r: Response,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match r {
            Ok(Value::String(s)) => s,
            Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
            Err(e) => {
                let explained = notices::explain(&e);
                match explained.details {
                    Some(raw) => format!("{}\n\nDetails:\n{raw}", explained.text),
                    None => explained.text,
                }
            }
        };
        self.show(Panel::Report(title.into(), text), w, cx);
    }
    fn local(&mut self, key: &str, line: &str, w: &mut Window, cx: &mut Context<Self>) {
        let (name, param) = line
            .trim_start_matches('/')
            .split_once(' ')
            .unwrap_or((line.trim_start_matches('/'), ""));
        let Some(entry) = self.catalog.get(key).cloned() else {
            return;
        };
        match name {
            "new" => {
                self.open_session(entry.host, entry.harness, None, String::new(), w, cx);
                if !param.is_empty() {
                    let k = self.active().unwrap().to_owned();
                    self.send(
                        &k,
                        param.to_owned(),
                        vec![json!({"type":"text","text":param})],
                        cx,
                    );
                }
            }
            "resume" if !param.is_empty() => self.open_session(
                entry.host,
                entry.harness,
                Some(param.trim().into()),
                String::new(),
                w,
                cx,
            ),
            "sessions" | "resume" => self.browse_sessions(w, cx),
            "close" => self.close_session(key),
            "agents" => self.show_dock(w, cx),
            "login" if param.trim().is_empty() => {
                let providers = ["openai", "openrouter", "speakeasy", "typesafe", "anthropic"];
                let statuses =
                    std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
                self.show(
                    Panel::Report("Provider sign-in".into(), "Checking providers…".into()),
                    w,
                    cx,
                );
                for provider in providers {
                    let statuses = statuses.clone();
                    let source = key.to_owned();
                    self.call(&entry.host,"kit_cli",json!({"executable":entry.harness["executable"],"args":["auth","status",provider]}),move |app,r,_,cx| {
                        if app.active()!=Some(&source) {return;}
                        if let Panel::Report(title,body)=&mut app.panel && title=="Provider sign-in" {
                            let Ok(mut values)=statuses.lock() else{return};
                            let status=r.map(|s|s.as_str().unwrap_or_default().trim().to_owned()).unwrap_or_else(|e|e);
                            values.insert(provider,status);
                            *body=providers.iter().map(|name|format!("{name}: {}",values.get(name).map(String::as_str).unwrap_or("Checking…"))).collect::<Vec<_>>().join("\n");
                            body.push_str("\n\nUse /login <provider> to sign in.");cx.notify();
                        }
                    });
                }
            }
            "usage" | "login" => {
                let mut args = if name == "usage" {
                    vec!["usage"]
                } else {
                    vec!["auth", "login"]
                };
                if !param.is_empty() {
                    args.push(param.trim());
                }
                self.call(
                    &entry.host,
                    "kit_cli",
                    json!({"executable":entry.harness["executable"],"args":args}),
                    |app, r, w, cx| app.report("Provider", r, w, cx),
                );
            }
            _ => self.show(Panel::Actions, w, cx),
        }
    }
    pub(super) fn close_session(&mut self, key: &str) {
        let Some(s) = self.sessions.get(key) else {
            return;
        };
        if s.connecting || s.state.running || !s.state.pending.is_empty() {
            self.warn(Some(key), "Finish or stop this turn before disconnecting.");
            return;
        }
        let remove = |app: &mut Self, key: &str| {
            if let Some(s) = app.sessions.remove(key) {
                app.aliases.remove(&s.alias);
            }
            if app.active() == Some(key) {
                app.catalog.active = None;
                app.dirty = true;
            }
        };
        if s.connected() {
            self.rpc(
                key,
                "acp_disconnect",
                json!({}),
                move |app, k, r, _, _| match r {
                    Ok(_) => remove(app, &k),
                    Err(e) => app.fail(Some(&k), "Could not disconnect.", &e),
                },
            );
        } else {
            remove(self, key);
        }
    }
    pub(super) fn rename(&mut self, cx: &mut Context<Self>) {
        let Panel::Rename(key) = self.panel.clone() else {
            return;
        };
        let name = self.search.read(cx).value().trim().to_owned();
        let Some(e) = self.catalog.get_mut(&key) else {
            return;
        };
        // A subsequent ACP title event can supersede this rename, but an
        // unrelated streaming update must not restore the previous title.
        if let Some(session) = self.sessions.get_mut(&key) {
            session.state.title = None;
        }
        e.title = name.clone();
        self.dirty = true;
        if e.harness["harnessId"] == "kit"
            && let Some(id) = &e.session_id
        {
            let host = e.host.clone();
            let args = json!({"executable":e.harness["executable"],"args":["sessions","rename",id,if name.is_empty(){"--clear"}else{&name},"--root",e.harness["cwd"]]});
            let key = key.clone();
            self.call(&host, "kit_cli", args, move |app, r, _, _| {
                if let Err(e) = r {
                    app.fail(
                        Some(&key),
                        "Renamed in Kernel, but the agent did not save the new name.",
                        &e,
                    )
                }
            });
        }
        self.publish(&key);
    }
    pub(super) fn archive_session(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.set_archived(key, true);
        if self.current().is_some_and(|entry| entry.archived) {
            self.catalog.active = None;
            self.show(Panel::Workspace, w, cx);
        }
        self.sync(w, cx);
    }
    // Like archiving, pinning belongs to the conversation, not one version of it.
    pub(super) fn set_pinned(&mut self, key: &str, pinned: bool) {
        let Some(entry) = self.catalog.get(key) else {
            return;
        };
        let root = entry.archive_root();
        let host = entry.host.clone();
        let network = entry.network.clone();
        for e in &mut self.catalog.sessions {
            if e.host == host && e.network == network && e.archive_root() == root {
                e.pinned = pinned;
            }
        }
        self.dirty = true;
    }
    pub(super) fn set_archived(&mut self, key: &str, archived: bool) {
        let Some(entry) = self.catalog.get(key) else {
            return;
        };
        let root = entry.archive_root();
        let host = entry.host.clone();
        let network = entry.network.clone();
        for e in &mut self.catalog.sessions {
            if e.host == host && e.network == network && e.archive_root() == root {
                e.archived = archived;
            }
        }
        self.dirty = true;
        self.publish(key);
    }

    pub(super) fn delete(&mut self, key: &str) {
        let Some(e) = self.catalog.get(key) else {
            return;
        };
        if !e.archived || self.active() == Some(key) || self.deleting.contains(key) {
            return;
        }
        if !e.host.is_empty()
            && (self.mesh["network"] != e.network || self.mesh["hosts"].get(&e.host).is_none())
        {
            self.warn(
                None,
                "This session’s machine is offline. Delete it when the machine is back.",
            );
            return;
        }
        if self.sessions.get(key).is_some_and(|s| {
            s.connecting || s.state.running || !s.state.pending.is_empty() || !s.queued.is_empty()
        }) {
            self.warn(
                None,
                "This session still has work in progress. Restore it and finish or stop that work before deleting it.",
            );
            return;
        }
        self.deleting.insert(key.to_owned());
        if let Some(session) = self.sessions.get(key).filter(|s| s.connected()) {
            let key = key.to_owned();
            let alias = session.alias.clone();
            self.call(
                &e.host,
                "acp_disconnect",
                json!({"connectionId":alias}),
                move |app, r, _, _| {
                    if let Err(error) = r {
                        app.deleting.remove(&key);
                        app.fail(None, "Could not delete the session.", &error);
                        return;
                    }
                    app.aliases.remove(&alias);
                    app.sessions.remove(&key);
                    app.delete_disconnected(&key);
                },
            );
        } else {
            self.delete_disconnected(key);
        }
    }
    fn delete_disconnected(&mut self, key: &str) {
        let Some(entry) = self
            .catalog
            .get(key)
            .cloned()
            .filter(|e| e.archived && (e.host.is_empty() || self.mesh["network"] == e.network))
        else {
            self.deleting.remove(key);
            return;
        };
        if let Some(id) = entry.session_id.clone()
            && entry.features.as_ref().is_some_and(|f| f["delete"] == true)
        {
            let args = json!({"executable":entry.harness["executable"],"args":entry.harness["args"],"cwd":entry.harness["cwd"],"sessionId":id});
            let host = entry.host.clone();
            self.call(&host, "acp_delete_session", args, move |app, r, _, _| {
                if let Err(error) = r
                    && !dispatch::session_gone(&error, &id)
                {
                    app.fail(None, "Could not delete the session.", &error);
                    app.deleting.remove(&entry.key);
                    return;
                }
                app.forget(entry);
            });
        } else {
            self.forget(entry);
        }
    }
    fn forget(&mut self, entry: Entry) {
        self.deleting.remove(&entry.key);
        self.sessions.remove(&entry.key);
        self.catalog.sessions.retain(|s| s.key != entry.key);
        self.publish_entry(&entry, true);
        // The archive marker belongs to the conversation, not the deleted version.
        if let Some(sibling) = self.catalog.sessions.iter().find(|e| {
            e.archived
                && e.host == entry.host
                && e.network == entry.network
                && e.archive_root() == entry.archive_root()
        }) {
            self.publish(&sibling.key);
        }
        self.dirty = true;
    }
}
