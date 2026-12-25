//! Bridge between the local MCP host and the native session lifecycle. A pending
//! call is tied to both connection aliases, never just a reusable catalog key.
use super::*;
use management::{Action, Management, Session as Member};

struct Call {
    alias: String,
    data: Value,
}

struct Task {
    caller: Call,
    alias: String,
    stage: Stage,
}

enum Stage {
    Activate,
    Start {
        text: String,
        wait: bool,
        settings: Value,
        applied: HashSet<String>,
        configuring: bool,
    },
    Turn,
}

#[derive(Default)]
pub(super) struct Dispatch {
    inbox: VecDeque<Call>,
    tasks: HashMap<String, Task>,
    archives: HashSet<String>,
    messages: HashMap<String, VecDeque<String>>,
    questions: HashSet<(String, String)>,
}

impl Dispatch {
    pub(super) fn pending(&self, key: &str) -> bool {
        self.tasks.contains_key(key)
    }

    pub(super) fn enqueue(&mut self, alias: &str, data: &Value) {
        self.inbox.push_back(Call {
            alias: alias.into(),
            data: data.clone(),
        });
    }
    /// Messages between agents that only exist in this window.
    pub(super) fn undelivered(&self) -> usize {
        self.messages.values().map(VecDeque::len).sum()
    }
    pub(super) fn waiting(&self, alias: &str) -> usize {
        self.messages.get(alias).map_or(0, VecDeque::len)
    }
    pub(super) fn cancel_archive(&mut self, alias: &str) {
        self.archives.remove(alias);
    }
    pub(super) fn queue_message(&mut self, alias: &str, text: String) {
        self.messages
            .entry(alias.into())
            .or_default()
            .push_back(text);
    }
}

fn choices(option: &Value) -> Vec<Value> {
    let mut choices = vec![];
    for item in option["options"].as_array().into_iter().flatten() {
        if let Some(items) = item["options"].as_array() {
            choices.extend(items.iter().map(|item| item["value"].clone()));
        } else if item["value"].is_string() {
            choices.push(item["value"].clone());
        }
    }
    choices
}

fn options(state: &Transcript) -> Vec<Value> {
    state
        .config
        .iter()
        .filter(|o| matches!(o["type"].as_str(), Some("select" | "boolean")))
        .map(|o| {
            let mut option = json!({
                "configId":o.get("configId").unwrap_or(&o["id"]),
                "name":o["name"], "category":o["category"],
                "type":o["type"], "currentValue":o["currentValue"]
            });
            if o["type"] == "select" {
                option["choices"] = json!(choices(o));
            }
            option
        })
        .collect()
}

// A model switch can replace every other picker. Re-read the current choices
// before each write, and fail if a later write reset a previously applied value.
fn next_setting(
    options: &[Value],
    settings: &mut Value,
    applied: &HashSet<String>,
) -> Result<Option<(String, Value)>, String> {
    let settings = settings.as_object_mut().ok_or("Invalid settings.")?;
    let model = options
        .iter()
        .find(|o| o["category"] == "model" || o["configId"] == "model")
        .and_then(|o| o["configId"].as_str())
        .unwrap_or("model");
    if model != "model"
        && let Some(value) = settings.remove("model")
    {
        if settings.get(model).is_some_and(|v| v != &value) {
            return Err("Conflicting model settings.".into());
        }
        settings.insert(model.into(), value);
    }
    let mut keys: Vec<_> = settings.keys().cloned().collect();
    keys.sort_by_key(|key| key != model);
    for key in keys {
        let picker = options
            .iter()
            .find(|o| o["configId"] == key)
            .ok_or_else(|| format!("Unknown setting {key}."))?;
        let value = &mut settings[&key];
        if picker["currentValue"] == *value {
            continue;
        }
        if applied.contains(&key) {
            return Err(format!("Harness did not confirm {key}."));
        }
        if picker["type"] == "boolean" {
            if !value.is_boolean() {
                return Err(format!("Expected a boolean for {key}."));
            }
        } else {
            let values = picker["choices"].as_array().ok_or("Missing choices.")?;
            if !values.contains(value)
                && key == model
                && let Some(short) = value.as_str()
            {
                *value = json!(format!("{short}[1m]"));
            }
            if !value.is_string() || !values.contains(value) {
                return Err(format!("Invalid value for {key}."));
            }
        }
        return Ok(Some((key, value.clone())));
    }
    Ok(None)
}

fn snapshot(entry: &Entry, live: Option<&Session>, visible: bool) -> Member {
    let mut member = Member {
        key: entry.key.clone(),
        harness: entry.harness.clone(),
        session_id: entry.session_id.clone(),
        title: entry.title.clone(),
        parent: entry.harness["parentKey"].as_str().map(String::from),
        branch_root: entry
            .branch
            .as_ref()
            .and_then(|b| b["root"].as_str())
            .map(String::from),
        features: entry.features.clone().unwrap_or_default(),
        archived: entry.archived,
        visible,
        ..Member::default()
    };
    if let Some(s) = live {
        let state = &s.state;
        member.running = state.running;
        member.completed_turn = state.turns.iter().rposition(|turn| turn.marker.is_some());
        member.error = state.error.clone();
        member.connected = s.connected();
        member.management = s.wire["management"].as_str().map(String::from);
        member.options = options(state);
        member.elicitation = state
            .pending
            .iter()
            .find(|p| p["kind"] == "elicitation")
            .map(|p| p["data"].clone());
        member.blocker = if s.connecting {
            Some("Session is still connecting.")
        } else if !state.pending.is_empty() {
            Some("Session is waiting for user input.")
        } else if state.compacting {
            Some("Session is compacting its context.")
        } else if !s.queued.is_empty() {
            Some("Session has queued messages.")
        } else {
            None
        }
        .map(String::from);
        if let Some(turn) = state.turns.last()
            && !turn.prompt.is_empty()
        {
            member.last_reply = turn.reply.clone();
            // Never forward tool bodies, inputs, terminal output or thought rows.
            member.tools = turn
                .tools
                .iter()
                .rev()
                .filter(|tool| {
                    Some(&tool.session_id) == entry.session_id.as_ref()
                        && tool.metadata["toolCallId"].is_string()
                })
                .take(12)
                .map(|tool| {
                    json!({
                        "toolCallId":tool.id,"name":tool.metadata["name"],"status":tool.status
                    })
                })
                .collect();
            member.tools.reverse();
        }
    }
    member
}

impl Kernel {
    fn local_members(&self) -> Vec<Member> {
        self.catalog
            .sessions
            .iter()
            .filter(|e| e.host.is_empty() && e.session_id.is_some())
            .map(|e| {
                let mut member =
                    snapshot(e, self.sessions.get(&e.key), self.active() == Some(&e.key));
                if let Some(task) = self.dispatch.tasks.get(&e.key) {
                    member.blocker = Some("Session is busy.".into());
                    if matches!(task.stage, Stage::Start { .. }) {
                        // A just-forked child still shows its parent's replay.
                        member.last_reply.clear();
                        member.tools.clear();
                    }
                }
                member
            })
            .collect()
    }

    fn management_reply(&self, call: Call, response: Response) {
        if !self.aliases.contains_key(&call.alias) {
            return;
        }
        let args = Management::reply_args(&call.alias, &call.data, response);
        self.call("", "acp_management_reply", args, |app, r, _, _| {
            if let Err(e) = r {
                app.fail(None, "Could not answer an agent’s request.", &e)
            }
        });
    }

    fn dispatch_call(&mut self, call: Call, cx: &mut Context<Self>) {
        let Some(caller) = self.aliases.get(&call.alias).cloned() else {
            return;
        };
        let members = self.local_members();
        let action = match self.management.handle(&caller, &call.data, &members) {
            Ok(action) => action,
            Err(error) => return self.management_reply(call, Err(error)),
        };
        let id = |key: &str| {
            members
                .iter()
                .find(|s| s.key == key)
                .map(|s| s.public_id(&members))
                .unwrap_or_default()
        };
        let response = match action {
            Action::Reply(value) => value,
            Action::Create {
                harness,
                title,
                prompt,
                wait,
                fork_from,
                settings,
            } => {
                let active = self.catalog.active.clone();
                let key = self.catalog.create(String::new(), harness);
                self.catalog.active = active;
                let entry = self.catalog.get_mut(&key).unwrap();
                entry.title = title;
                entry.saved_at = chrono::Utc::now().to_rfc3339();
                let attach = if fork_from.is_some() { "fork" } else { "new" };
                entry.session_id = fork_from;
                let connecting = self.connect(&key, json!(attach), false);
                self.catalog.get_mut(&key).unwrap().session_id = None;
                if !connecting {
                    self.catalog.sessions.retain(|e| e.key != key);
                    return self.management_reply(call, Err("Could not start a session.".into()));
                }
                let stage = Stage::Start {
                    text: prompt,
                    wait,
                    settings,
                    applied: HashSet::new(),
                    configuring: false,
                };
                self.track(key, call, stage);
                return;
            }
            Action::Open(key) => {
                if self.dispatch.tasks.contains_key(&key)
                    || !self.connect(&key, json!("resume"), false)
                {
                    return self.management_reply(call, Err("Session is still connecting.".into()));
                }
                self.track(key, call, Stage::Activate);
                return;
            }
            Action::Prompt { key, text } => {
                let target = &self.sessions[&key];
                if target.halted {
                    let error =
                        "The user stopped this session. It continues when they send it a message.";
                    return self.management_reply(call, Err(error.into()));
                }
                if let Some(error) = target.state.error.clone() {
                    return self.management_reply(call, Err(error));
                }
                self.send_managed(&key, text, cx);
                self.track(key, call, Stage::Turn);
                return;
            }
            Action::Message { key, text } => {
                if matches!(
                    self.dispatch.tasks.get(&key).map(|t| &t.stage),
                    Some(Stage::Start { .. })
                ) {
                    return self.management_reply(
                        call,
                        Err("Resolve target settings before messaging.".into()),
                    );
                }
                self.send_managed(&key, text, cx);
                json!({"sessionId":id(&key),"status":"queued"})
            }
            Action::Answer {
                key,
                request_id,
                response,
            } => {
                let session_id = id(&key);
                let uri = members
                    .iter()
                    .find(|s| s.key == key)
                    .unwrap()
                    .resource_uri();
                let alias = self.sessions[&key].alias.clone();
                let decision = json!({"by":"agent","action":response["action"],
                    "content":response["content"]});
                let state = &mut self.sessions.get_mut(&key).unwrap().state;
                state.answer(&request_id, decision);
                let args = json!({"connectionId":alias,"requestId":request_id,"response":response,"by":"agent"});
                self.call("", "acp_elicitation", args, move |app, r, _, _| {
                    if let Some(s) = app.sessions.get_mut(&key).filter(|s| s.alias == alias) {
                        s.state.answered(&request_id, r.is_ok());
                    }
                    let result =
                        json!({"sessionId":session_id,"status":"answered","resourceUri":uri});
                    app.management_reply(call, r.map(|_| result));
                });
                return;
            }
            Action::Close(key) => {
                let alias = self.sessions[&key].alias.clone();
                let session_id = id(&key);
                self.call(
                    "",
                    "acp_disconnect",
                    json!({"connectionId":alias}),
                    move |app, r, _, cx| {
                        if r.is_ok() && app.sessions.get(&key).is_some_and(|s| s.alias == alias) {
                            app.drop_session(&key, cx);
                        }
                        app.management_reply(
                            call,
                            r.map(|_| json!({"sessionId":session_id,"status":"closed"})),
                        );
                    },
                );
                return;
            }
            Action::Archive(key) => {
                if let Err(error) = self.archive_managed(&key) {
                    return self.management_reply(call, Err(error));
                }
                json!({"sessionId":id(&key),"status":"archived"})
            }
            Action::DeferArchive(key) => {
                self.dispatch
                    .archives
                    .insert(self.sessions[&key].alias.clone());
                json!({"status":"scheduled","after":"successful turn completion"})
            }
        };
        self.management_reply(call, Ok(response));
    }

    fn track(&mut self, key: String, caller: Call, stage: Stage) {
        let alias = self.sessions[&key].alias.clone();
        self.dispatch.tasks.insert(
            key,
            Task {
                caller,
                alias,
                stage,
            },
        );
    }
    fn poll_task(
        &mut self,
        key: &str,
        task: &mut Task,
        cx: &mut Context<Self>,
    ) -> Result<Option<Value>, String> {
        let s = self.sessions.get(key).ok_or("Session disconnected.")?;
        if s.connecting && s.alias == task.alias {
            return Ok(None);
        }
        if !self.management.enabled || !self.aliases.contains_key(&task.caller.alias) {
            return Err("Kernel session management is disabled.".into());
        }
        if !s.connected() || s.alias != task.alias {
            return Err(s
                .state
                .error
                .clone()
                .unwrap_or_else(|| "Session disconnected.".into()));
        }
        if let Some(error) = &s.state.error {
            return Err(error.clone());
        }
        let entry = self.catalog.get(key).ok_or("Session removed.")?;
        if entry.archived {
            return Err("Session was archived.".into());
        }
        if matches!(task.stage, Stage::Turn) && s.state.running && s.state.pending.is_empty() {
            return Ok(None);
        }
        let members = self.local_members();
        let member = members
            .iter()
            .find(|m| m.key == key)
            .ok_or("Missing session.")?;
        let id = member.public_id(&members);
        match &mut task.stage {
            Stage::Activate => Ok(Some(json!({"sessionId":id,"status":"active"}))),
            Stage::Start {
                text,
                wait,
                settings,
                applied,
                configuring,
            } => {
                if !member.managed() || member.management.as_deref() != Some("child") {
                    return Err("Child did not receive session tools.".into());
                }
                if *configuring {
                    return Ok(None);
                }
                if member.running || member.blocker.is_some() {
                    return Err("Child session is busy.".into());
                }
                if let Some((config_id, value)) = next_setting(&member.options, settings, applied)?
                {
                    *configuring = true;
                    applied.insert(config_id.clone());
                    let params = json!({"sessionId":member.session_id,"configId":config_id,"type":if value.is_boolean(){"boolean"}else{"id"},"value":value});
                    self.rpc(
                        key,
                        "acp_request",
                        json!({"method":"session/set_config_option","params":params}),
                        move |app, key, result, _, _| {
                            let Some(Task {
                                stage: Stage::Start { configuring, .. },
                                ..
                            }) = app.dispatch.tasks.get_mut(&key)
                            else {
                                return;
                            };
                            *configuring = false;
                            let state = &mut app.sessions.get_mut(&key).unwrap().state;
                            match result {
                                Ok(data) => {
                                    if let Some(options) = data["configOptions"].as_array() {
                                        state.config = options.clone();
                                    }
                                }
                                Err(e) => state.error = Some(e),
                            }
                        },
                    );
                    return Ok(None);
                }
                self.send_managed(key, std::mem::take(text), cx);
                if !*wait {
                    return Ok(Some(
                        json!({"sessionId":id,"resourceUri":member.resource_uri()}),
                    ));
                }
                task.stage = Stage::Turn;
                Ok(None)
            }
            Stage::Turn => {
                if let Some(request) = member.elicitation.as_ref()
                    && let Some(question) = management::question(request)
                    && let Some(parent) = members
                        .iter()
                        .find(|m| Some(&m.key) == self.aliases.get(&task.caller.alias))
                    && parent.managed()
                    && member.managed()
                    && parent.parent.is_none()
                    && member.parent.as_deref() == Some(parent.conversation().as_str())
                {
                    self.dispatch
                        .questions
                        .insert((task.alias.clone(), request["requestId"].to_string()));
                    return Ok(Some(
                        json!({"sessionId":id,"resourceUri":member.resource_uri(),"status":"question","question":question}),
                    ));
                }
                if member.running || !s.state.pending.is_empty() {
                    return Ok(None);
                }
                if s.state.turns.last().is_some_and(|t| t.status == "Stopped") {
                    return Err("Turn cancelled.".into());
                }
                Ok(Some(json!({"sessionId":id,"output":member.last_reply})))
            }
        }
    }

    fn finish_tasks(&mut self, cx: &mut Context<Self>) {
        for (key, mut task) in std::mem::take(&mut self.dispatch.tasks) {
            match self.poll_task(&key, &mut task, cx) {
                Ok(None) => {
                    self.dispatch.tasks.insert(key, task);
                }
                Ok(Some(value)) => {
                    self.management_reply(task.caller, Ok(value));
                    self.dequeue(&key, cx);
                }
                Err(mut error) => {
                    let failed_launch = matches!(task.stage, Stage::Start { .. });
                    let missing = matches!(task.stage, Stage::Activate)
                        && self
                            .catalog
                            .get(&key)
                            .and_then(|e| e.session_id.as_deref())
                            .is_some_and(|id| session_gone(&error, id));
                    if missing
                        || (failed_launch
                            && self
                                .catalog
                                .get(&key)
                                .is_some_and(|e| e.session_id.is_none()))
                    {
                        if let Some(entry) = self.catalog.get(&key)
                            && missing
                        {
                            self.publish_entry(entry, true);
                            error = "This session no longer exists. Its harness deleted it.".into();
                        }
                        self.catalog.remove_version(&key);
                        self.sessions.remove(&key);
                        self.aliases.remove(&task.alias);
                        self.dirty = true;
                    } else if failed_launch
                        && self.sessions.get(&key).is_some_and(|s| {
                            s.alias == task.alias
                                && s.connected()
                                && !s.state.running
                                && s.state.pending.is_empty()
                        })
                    {
                        self.close_now(&key, false, false);
                    }
                    self.management_reply(task.caller, Err(error));
                }
            }
        }
    }

    fn poll_family(&mut self, cx: &mut Context<Self>) {
        let has_questions = self
            .sessions
            .values()
            .any(|s| s.wire["management"] == "child" && !s.state.pending.is_empty());
        if !has_questions {
            self.dispatch.questions.clear();
        }
        if !self.management.observing() && !has_questions {
            return;
        }
        let members = self.local_members();
        for (key, uri) in self.management.notifications(&members) {
            self.rpc(
                &key,
                "acp_management_notify",
                json!({"uri":uri}),
                |app, key, r, _, _| {
                    if let Err(e) = r {
                        app.fail(
                            Some(&key),
                            "Could not update this agent about its sessions.",
                            &e,
                        )
                    }
                },
            );
        }
        if !self.management.enabled || !has_questions {
            return;
        }
        for member in members.iter().filter(|s| s.managed() && s.parent.is_some()) {
            let Some(request) = member.elicitation.as_ref() else {
                continue;
            };
            let Some(question) = management::question(request) else {
                continue;
            };
            let Some(parent) = members.iter().find(|p| {
                p.managed()
                    && p.parent.is_none()
                    && member.parent.as_deref() == Some(p.conversation().as_str())
            }) else {
                continue;
            };
            let alias = self.sessions[&member.key].alias.clone();
            if self
                .dispatch
                .questions
                .insert((alias, request["requestId"].to_string()))
            {
                let result = json!({"sessionId":member.public_id(&members),"resourceUri":member.resource_uri(),"status":"question","question":question});
                self.send_managed(
                    &parent.key,
                    format!("[Kernel child question; use answer_question] {result}"),
                    cx,
                );
            }
        }
    }

    pub(super) fn poll_management(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.management.enabled {
            self.dispatch.messages.clear();
            self.dispatch.archives.clear();
        }
        for call in std::mem::take(&mut self.dispatch.inbox) {
            let Some(key) = self.aliases.get(&call.alias) else {
                continue;
            };
            let Some(session) = self.sessions.get(key) else {
                continue;
            };
            if session.connecting {
                self.dispatch.inbox.push_back(call);
                continue;
            }
            let args = &call.data["arguments"];
            let discover = call.data["name"] == "list_harnesses"
                || args.get("harness").is_some()
                || args.get("profile").is_some();
            if discover
                && self.management.enabled
                && session.wire["management"] == "manager"
                && self
                    .catalog
                    .get(key)
                    .is_some_and(|e| e.host.is_empty() && e.harness["parentKey"].is_null())
            {
                self.discover_management(call);
            } else {
                self.dispatch_call(call, cx);
            }
        }
        self.finish_tasks(cx);
        for alias in std::mem::take(&mut self.dispatch.archives) {
            let Some(key) = self.aliases.get(&alias).cloned() else {
                continue;
            };
            let Some(s) = self.sessions.get(&key) else {
                continue;
            };
            if s.state.running
                || self.dispatch.messages.contains_key(&alias)
                || self.background(&key).total() > 0
            {
                self.dispatch.archives.insert(alias);
            } else if s.state.error.is_none()
                && s.state.pending.is_empty()
                && s.state.turns.last().is_some_and(|t| t.status == "Done")
            {
                // The user's own work wins. The session then simply stays open.
                let _ = self.archive_managed(&key);
            }
        }
        for (alias, mut messages) in std::mem::take(&mut self.dispatch.messages) {
            let Some(key) = self.aliases.get(&alias).cloned() else {
                continue;
            };
            let Some(s) = self.sessions.get(&key) else {
                continue;
            };
            if !s.state.running
                && !s.halted
                && s.state.pending.is_empty()
                && let Some(text) = messages.pop_front()
            {
                self.send_managed(&key, text, cx);
            }
            if !messages.is_empty() {
                self.dispatch.messages.insert(alias, messages);
            }
        }
        self.poll_family(cx);
    }

    fn discover_management(&self, call: Call) {
        let presets: Vec<Value> =
            serde_json::from_str(include_str!("workspace-presets.json")).unwrap();
        let mut names = Vec::new();
        for p in &presets {
            names.extend(p["binaries"].as_array().into_iter().flatten().cloned());
            if let Some(required) = p.get("requires") {
                names.push(required.clone());
            }
        }
        let args = json!({"names":names});
        self.call("", "discover_harnesses", args, move |app, r, _, cx| {
            let paths = match r {
                Ok(paths) => paths,
                Err(e) => return app.management_reply(call, Err(e)),
            };
            app.management.harnesses = presets
                .iter()
                .filter_map(|p| {
                    if let Some(required) = p["requires"].as_str()
                        && !paths[required].is_string()
                    {
                        return None;
                    }
                    let path = p["binaries"]
                        .as_array()?
                        .iter()
                        .find_map(|name| paths[name.as_str()?].as_str())?;
                    Some(json!({
                        "harnessId":p["id"],"name":p["name"],"args":p["args"],"executable":path
                    }))
                })
                .collect();
            app.management.profiles = profiles(&app.management.harnesses);
            app.dispatch_call(call, cx);
        });
    }
}

// Native editor profiles are keyed by network, host, agent, executable and args.
fn profiles(harnesses: &[Value]) -> Vec<Value> {
    let mut result = Vec::new();
    let Ok(dir) = storage_root() else {
        return result;
    };
    let Ok(db) = rusqlite::Connection::open_with_flags(
        dir.join("composer.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return result;
    };
    let Ok(mut stmt) =
        db.prepare("SELECT scope,data FROM composer WHERE scope LIKE '[\"profiles\",\"\",\"\",%'")
    else {
        return result;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return result;
    };
    for (scope, data) in rows.flatten() {
        let Ok(parts) = serde_json::from_str::<Value>(&scope) else {
            continue;
        };
        if parts[1] != "" || parts[2] != "" || !parts[4].is_string() || !parts[5].is_array() {
            continue;
        }
        let Ok(Value::Object(named)) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        let mut harness = json!({"executable":parts[4],"args":parts[5]});
        if let Some(h) = harnesses.iter().find(|h| {
            h["executable"] == parts[4] && (h["args"] == parts[5] || h["harnessId"] == "kit")
        }) {
            harness["harnessId"] = h["harnessId"].clone();
        }
        for (name, settings) in named {
            let Some(settings) = settings.as_object() else {
                continue;
            };
            let options: Vec<_> = settings
                .iter()
                .map(|(key, value)| json!({"configId":key,"value":value}))
                .collect();
            let id = if result.iter().any(|p: &Value| p["id"] == name) {
                format!("{}:{}", name, result.len())
            } else {
                name.clone()
            };
            result.push(json!({"id":id,"name":name,"harness":harness,"options":options}));
        }
    }
    result
}

pub(super) fn session_gone(error: &str, id: &str) -> bool {
    if !error.contains("Agent error:") {
        return false;
    }
    let Some(start) = error.find('{') else {
        return false;
    };
    let Ok(agent) = serde_json::from_str::<Value>(&error[start..]) else {
        return false;
    };
    if id.is_empty() {
        return false;
    }
    let data = &agent["data"];
    if agent["code"] == -32002 {
        if let Some(target) = data.get("sessionId") {
            return target == id;
        }
        if data.is_null()
            && agent["message"].as_str().is_some_and(|s| {
                s.trim()
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case("session not found")
            })
        {
            return true;
        }
    }
    let id = id.to_lowercase();
    [&agent["message"], data, &data["message"], &data["details"]]
        .into_iter()
        .filter_map(Value::as_str)
        .any(|s| {
            let s = s.trim().to_lowercase().replace(['\'', '"', '`'], "");
            let text = s.strip_prefix("loop error: ").unwrap_or(&s);
            let suffix = text
                .strip_prefix("session not found: ")
                .or_else(|| text.strip_prefix("resource not found: "))
                .or_else(|| {
                    text.split_once("no conversation found with session id: ")
                        .map(|(_, rest)| rest)
                });
            suffix
                .and_then(|s| s.strip_prefix(&id))
                .is_some_and(|rest| {
                    !rest.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-'))
                })
                || text
                    .strip_prefix(&format!("session {id} "))
                    .is_some_and(|s| {
                        let s = s.strip_prefix("was ").unwrap_or(s);
                        s.starts_with("not found") || s.starts_with("does not exist")
                    })
        })
}
#[cfg(test)]
mod tests {
    use super::{
        Entry, HashSet, Session, Transcript, Value, json, next_setting, options, session_gone,
        snapshot,
    };

    #[test]
    fn stale_activation_requires_agent_evidence_for_this_session() {
        let missing = r#"Agent error: {"code":-32002,"message":"Session not found.","data":{"sessionId":"a"}}"#;
        assert!(session_gone(missing, "a"));
        assert!(!session_gone(missing, "b"));
        assert!(!session_gone(&missing[13..], "a"));
        let missing = r#"Agent error: {"message":"Resource not found: abc-def"}"#;
        assert!(session_gone(missing, "abc-def"));
        assert!(!session_gone(missing, "abc"));
        assert!(!session_gone("Session abc not found", "abc"));
    }

    #[test]
    fn missing_session_reports_cover_resume_and_delete_but_not_locks_or_other_resources() {
        for agent in [
            json!({"code":-32603,"data":"session not found: abc"}),
            json!({"code":-32603,"data":r#"loop error: session "abc" does not exist"#}),
            json!({"code":-32002,"message":"Resource not found","data":{"sessionId":"abc"}}),
            json!({"code":-32603,"data":{"details":"No conversation found with session ID: abc"}}),
            json!({"code":-32002,"message":"Session not found"}),
            json!({"code":-32002,"message":"Session not found: abc"}),
        ] {
            assert!(
                session_gone(&format!("Agent error: {agent}"), "abc"),
                "{agent}"
            );
        }
        for agent in [
            json!({"code":-32603,"data":"session is actively locked by another Kit instance (/x/abc.lock)"}),
            json!({"code":-32603,"data":"session not found: abc-2"}),
            json!({"code":-32603,"data":"session not found"}),
            json!({"code":-32002,"message":"Resource not found","data":{"uri":"file:///abc"}}),
            json!({"code":-32000,"message":"Authentication required"}),
        ] {
            assert!(
                !session_gone(&format!("Agent error: {agent}"), "abc"),
                "{agent}"
            );
        }
    }

    #[test]
    fn child_settings_switch_model_first_and_require_confirmation() {
        let mut state = Transcript::default();
        state.config = vec![
            json!({"configId":"effort","type":"boolean","currentValue":false}),
            json!({"configId":"picker","category":"model","type":"select","currentValue":"a","options":[{"options":[{"value":"b[1m]"}]}]}),
        ];
        let mut settings = json!({"effort":true,"model":"b"});
        let mut applied = HashSet::new();
        assert_eq!(
            next_setting(&options(&state), &mut settings, &applied).unwrap(),
            Some(("picker".into(), json!("b[1m]")))
        );
        applied.insert("picker".into());
        assert!(next_setting(&options(&state), &mut settings, &applied).is_err());
        state.config[1]["currentValue"] = json!("b[1m]");
        assert_eq!(
            next_setting(&options(&state), &mut settings, &applied).unwrap(),
            Some(("effort".into(), json!(true)))
        );
        state.config[0]["currentValue"] = json!(true);
        assert_eq!(
            next_setting(&options(&state), &mut settings, &applied).unwrap(),
            None
        );
    }

    #[test]
    fn child_resource_only_exposes_latest_root_reply_and_tool_summary() {
        let mut entry = Entry::default();
        entry.session_id = Some("root".into());
        entry.harness = json!({"parentKey":"parent"});
        let mut session = Session {
            alias: "alias".into(),
            wire: json!({"management":"child","sessionId":"root"}),
            ..Session::default()
        };
        session.state.connected(&session.wire);
        session.state.submit("private prompt".into(), false);
        let update = |kind: &str, data: Value| {
            let mut update = data;
            update["sessionUpdate"] = json!(kind);
            json!({"kind":"update","data":{"sessionId":"root","update":update}})
        };
        session.state.event(&update(
            "agent_thought",
            json!({"messageId":"secret","content":[{"text":"private"}]}),
        ));
        session.state.event(&update(
            "tool_call",
            json!({"toolCallId":"t","name":"inspect","rawInput":"private"}),
        ));
        session.state.event(&update(
            "agent_message",
            json!({"messageId":"a","content":[{"text":"done"}]}),
        ));
        let member = snapshot(&entry, Some(&session), false);
        assert!(member.managed());
        assert_eq!(member.last_reply, "done");
        assert_eq!(member.tools.len(), 1);
        assert_eq!(member.tools[0]["toolCallId"], "t");
        assert!(!json!(member.tools).to_string().contains("private"));
        assert_eq!(member.completed_turn, None);
        session
            .state
            .event(&update("state_update", json!({"state":"idle"})));
        assert_eq!(
            snapshot(&entry, Some(&session), false).completed_turn,
            Some(0)
        );
    }
}
