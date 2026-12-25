//! Local Kernel MCP dispatch. The caller supplies local catalog entries and the
//! role granted to each live connection, never a role taken from MCP arguments.
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Default, Clone)]
pub struct Session {
    pub key: String,
    pub harness: Value,
    pub session_id: Option<String>,
    pub title: String,
    pub parent: Option<String>,
    pub running: bool,
    pub archived: bool,
    pub connected: bool,
    /// Assistant text since the latest user input only (exclude replay and thoughts).
    pub last_reply: String,
    pub completed_turn: Option<usize>,
    pub tools: Vec<Value>,
    pub error: Option<String>,
    pub management: Option<String>,
    pub features: Value,
    pub visible: bool,
    pub blocker: Option<String>,
    pub branch_root: Option<String>,
    pub elicitation: Option<Value>,
    pub options: Vec<Value>,
}

#[derive(Debug)]
pub enum Action {
    Reply(Value),
    Create {
        harness: Value,
        title: String,
        prompt: String,
        wait: bool,
        fork_from: Option<String>,
        settings: Value,
    },
    Prompt {
        key: String,
        text: String,
    },
    Message {
        key: String,
        text: String,
    },
    Answer {
        key: String,
        request_id: String,
        response: Value,
    },
    Close(String),
    Archive(String),
    DeferArchive(String),
    Open(String),
}

#[derive(Default)]
pub struct Management {
    pub enabled: bool,
    /// Trusted installed launches: {harnessId, name, executable, args}.
    pub harnesses: Vec<Value>,
    /// Trusted saved profiles: {id, name, harness, options}.
    pub profiles: Vec<Value>,
    observers: HashMap<String, HashMap<String, Resource>>,
}

// Keep completion identity out of the public resource, including for redacted parents.
struct Resource {
    snapshot: Value,
    completed_turn: Option<usize>,
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args[key]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| format!("Missing {key}."))
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

impl Session {
    fn identity(&self, id: &str) -> String {
        format!(
            "{}\n{}\n{id}",
            self.harness["executable"].as_str().unwrap_or_default(),
            self.harness["cwd"].as_str().unwrap_or_default()
        )
    }

    pub fn conversation(&self) -> String {
        self.identity(
            self.branch_root
                .as_deref()
                .or(self.session_id.as_deref())
                .unwrap_or_default(),
        )
    }

    fn parent_key(&self) -> Option<&str> {
        self.parent
            .as_deref()
            .or_else(|| self.harness["parentKey"].as_str())
    }

    pub fn managed(&self) -> bool {
        self.connected
            && !self.archived
            && self.session_id.is_some()
            && matches!(
                (self.management.as_deref(), self.parent_key()),
                (Some("manager"), None) | (Some("child"), Some(_))
            )
    }

    fn family(&self, other: &Session) -> bool {
        if other.key == self.key || !other.managed() {
            return false;
        }
        let root = self.conversation();
        let family = self.parent_key().unwrap_or(&root);
        match other.parent_key() {
            Some(parent) => parent == family,
            None => self.parent_key().is_some() && other.conversation() == family,
        }
    }

    pub fn resource_uri(&self) -> String {
        use std::fmt::Write;
        let mut uri = String::from("kernel://sessions/");
        for byte in self
            .identity(self.session_id.as_deref().unwrap_or_default())
            .bytes()
        {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                uri.push(byte as char);
            } else {
                write!(&mut uri, "%{byte:02X}").unwrap();
            }
        }
        uri
    }

    pub fn public_id(&self, sessions: &[Session]) -> String {
        let id = self.session_id.as_deref().unwrap_or_default();
        if matches!(id, "self" | "parent")
            || sessions
                .iter()
                .any(|s| s.key != self.key && s.session_id == self.session_id)
        {
            self.identity(id)
        } else {
            id.to_owned()
        }
    }

    fn resumable(&self) -> bool {
        self.features["resume"].as_bool().unwrap_or(true)
    }

    fn state(&self) -> &'static str {
        if !self.connected {
            "inactive"
        } else if self.elicitation.is_some() {
            "attention"
        } else if self.running {
            "working"
        } else if self.error.is_some() {
            "error"
        } else if self.blocker.is_some() {
            "attention"
        } else {
            "ready"
        }
    }

    fn snapshot(&self, source: &Session, sessions: &[Session]) -> Value {
        let mut result = json!({
            "sessionId": self.public_id(sessions),
            "state": self.state(),
            "activity": if self.running {"running"} else {"idle"},
            "title": self.title
        });
        // A child can see parent availability but never its conversation.
        if self.parent_key().is_some() {
            result["messages"] = if self.last_reply.is_empty() {
                json!([])
            } else {
                json!([{"text":self.last_reply.chars().take(32768).collect::<String>(),"truncated":self.last_reply.chars().nth(32768).is_some()}])
            };
            result["tools"] = json!(self.tools);
            if let Some(error) = &self.error {
                result["error"] = json!(error);
            }
            if source.parent_key().is_none() {
                result["questions"] = Value::Array(
                    self.elicitation
                        .as_ref()
                        .and_then(question)
                        .into_iter()
                        .collect(),
                );
            }
        }
        result
    }
}

impl Management {
    pub fn observing(&self) -> bool {
        !self.observers.is_empty()
    }

    pub fn connect_arg(&self, local: bool, parent: Option<&str>) -> Value {
        if !local || !self.enabled {
            Value::Null
        } else if parent.is_some() {
            json!("child")
        } else {
            json!("manager")
        }
    }

    pub fn reply_args(
        connection_id: &str,
        request: &Value,
        outcome: Result<Value, String>,
    ) -> Value {
        let mut args = json!({"connectionId":connection_id,"requestId":request["requestId"]});
        match outcome {
            Ok(value) => args["result"] = value,
            Err(error) => args["error"] = Value::String(error),
        }
        args
    }

    pub fn handle(
        &mut self,
        caller: &str,
        request: &Value,
        sessions: &[Session],
    ) -> Result<Action, String> {
        let source = sessions
            .iter()
            .find(|s| self.enabled && s.key == caller && s.managed())
            .ok_or("Kernel session management is disabled.")?;
        let args = &request["arguments"];
        let name = match required(request, "name")? {
            "_krnl_list_sessions" => "list_sessions",
            "_krnl_spawn" => "spawn_session",
            "_krnl_fork" => "fork_session",
            "_krnl_prompt" => "prompt_session",
            "_krnl_activate" => "activate_session",
            "_krnl_close" => "close_session",
            "_krnl_archive" => "archive_session",
            name => name,
        };
        if name == "archive_session" && args["sessionId"] == "self" {
            if !source.resumable() {
                return Err("This session cannot be resumed.".into());
            }
            if !source.running {
                return Err("No active turn to archive.".into());
            }
            return Ok(Action::DeferArchive(caller.into()));
        }
        if matches!(
            name,
            "resources/list" | "resources/read" | "resources/subscribe"
        ) {
            let resources = family_resources(source, sessions);
            let result = if name == "resources/list" {
                let rows: Vec<_> = sessions
                    .iter()
                    .filter(|s| source.family(s))
                    .map(|s| {
                        json!({
                            "uri": s.resource_uri(),
                            "name": s.public_id(sessions),
                            "title": s.title,
                            "mimeType": "application/json"
                        })
                    })
                    .collect();
                json!({"resources":rows})
            } else {
                let uri = required(args, "uri")?;
                let resource = resources
                    .get(uri)
                    .ok_or("Unknown or unavailable session resource.")?;
                if name == "resources/subscribe" {
                    json!({})
                } else {
                    json!({"contents":[{"uri":uri,"mimeType":"application/json","text":resource.snapshot.to_string()}]})
                }
            };
            self.observers.entry(caller.into()).or_insert(resources);
            return Ok(Action::Reply(result));
        }
        if matches!(name, "send_message" | "answer_question") {
            let id = required(args, "sessionId")?;
            let target = sessions
                .iter()
                .find(|s| {
                    source.family(s)
                        && if id == "parent" {
                            s.parent_key().is_none()
                        } else {
                            s.public_id(sessions) == id
                        }
                })
                .ok_or("Target must be another connected session in this family.")?;
            if name == "send_message" {
                let sender = json!(source.public_id(sessions));
                let body = required(args, "message")?;
                return Ok(Action::Message {
                    key: target.key.clone(),
                    text: format!("[Kernel message from agent {sender}]\n{body}"),
                });
            }
            if source.parent_key().is_some()
                || target.parent_key() != Some(source.conversation().as_str())
            {
                return Err("Only the direct parent can answer child questions.".into());
            }
            let request_id = required(args, "requestId")?;
            let pending = target
                .elicitation
                .as_ref()
                .filter(|e| e["requestId"] == request_id)
                .ok_or("Question expired or already answered.")?;
            return Ok(Action::Answer {
                key: target.key.clone(),
                request_id: request_id.into(),
                response: answer(pending, &args["answers"])?,
            });
        }
        if source.parent_key().is_some() {
            return Err(
                "Child sessions can observe and message their family or archive themselves.".into(),
            );
        }
        match name {
            "list_sessions" => {
                let rows = sessions
                    .iter()
                    .filter(|s| s.session_id.is_some())
                    .map(|s| {
                        let harness = s.harness["harnessId"]
                            .as_str()
                            .or_else(|| s.harness["executable"].as_str());
                        let mut row = json!({
                            "sessionId": s.public_id(sessions),
                            "title": s.title,
                            "cwd": s.harness["cwd"],
                            "harness": harness,
                            "state": s.state(),
                            "archived": s.archived,
                            "self": s.key == caller,
                            "resumable": s.resumable()
                        });
                        if let Some(error) = &s.error {
                            row["error"] = json!({"message":error});
                        }
                        if let Some(reason) = &s.blocker {
                            row["blockedReason"] = json!(reason);
                        }
                        if let Some(parent) = s
                            .parent_key()
                            .and_then(|id| sessions.iter().find(|p| p.conversation() == id))
                        {
                            row["parentSessionId"] = json!(parent.public_id(sessions));
                        }
                        if source.family(s) {
                            row["resourceUri"] = json!(s.resource_uri());
                        }
                        row
                    })
                    .collect();
                return Ok(Action::Reply(Value::Array(rows)));
            }
            "list_harnesses" => return Ok(Action::Reply(self.list_harnesses(source))),
            "spawn_session" | "fork_session" => {
                return self.create(source, args, name == "fork_session");
            }
            "prompt_session" | "activate_session" | "close_session" | "archive_session" => (),
            _ => return Err("Unknown Kernel management tool.".into()),
        }
        let id = required(args, "sessionId")?;
        let mut matches = sessions
            .iter()
            .filter(|s| s.session_id.is_some() && s.public_id(sessions) == id);
        let target = matches
            .next()
            .ok_or("Unknown session. Use list_sessions to find its ID.")?;
        if matches.next().is_some() {
            return Err("Ambiguous session ID.".into());
        }
        if target.key == caller {
            return Err(
                "Use archive_session with sessionId 'self' to archive this session.".into(),
            );
        }
        if target.archived {
            return Err("Restore this archived session in Kernel first.".into());
        }
        let key = target.key.clone();
        if name == "activate_session" {
            if target.connected {
                return Ok(Action::Reply(json!({"sessionId":id,"status":"active"})));
            }
            if !target.resumable() {
                return Err("This session cannot be resumed.".into());
            }
            return Ok(Action::Open(key));
        }
        if let Some(blocker) = &target.blocker {
            return Err(blocker.clone());
        }
        if target.running || target.elicitation.is_some() {
            return Err("Session is busy.".into());
        }
        match name {
            "prompt_session" if !target.connected => Err("Activate this session first.".into()),
            "prompt_session" => Ok(Action::Prompt {
                key,
                text: required(args, "prompt")?.into(),
            }),
            "close_session" if !target.connected => {
                Ok(Action::Reply(json!({"sessionId":id,"status":"closed"})))
            }
            "close_session" if target.visible => Err("Cannot close a visible session.".into()),
            "close_session" if !target.resumable() => Err(
                "Closing this session would lose its conversation. Ask the user to close it."
                    .into(),
            ),
            "close_session" => Ok(Action::Close(key)),
            _ if !target.resumable() => Err("This session cannot be resumed.".into()),
            _ => Ok(Action::Archive(key)),
        }
    }
    fn list_harnesses(&self, source: &Session) -> Value {
        let profiles = |id: &Value| {
            self.profiles
                .iter()
                .filter(|p| p["harness"]["harnessId"] == *id)
                .map(|p| {
                    json!({
                        "id": p["id"],
                        "name": p["name"],
                        "settings": settings(array(&p["options"]),"value")
                    })
                })
                .collect::<Vec<_>>()
        };
        let mut rows = Vec::new();
        let mut found = false;
        for h in &self.harnesses {
            let id = &h["harnessId"];
            let current = id == &source.harness["harnessId"];
            let mut row =
                json!({"id":id,"name":h["name"],"current":current,"profiles":profiles(id)});
            if current {
                row["options"] = json!(source.options);
                found = true;
            }
            rows.push(row);
        }
        let custom = profiles(&Value::Null);
        if !found {
            rows.push(json!({"id":null,"name":"Current harness","current":true,"options":source.options,"profiles":custom}));
        } else if !custom.is_empty() {
            rows.push(json!({"id":null,"name":"Custom profiles","profiles":custom}));
        }
        Value::Array(rows)
    }

    fn create(&self, source: &Session, args: &Value, fork: bool) -> Result<Action, String> {
        let prompt = required(args, "prompt")?;
        let title = args["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| prompt.trim().lines().next().unwrap_or_default())
            .chars()
            .take(120)
            .collect();
        let wait = match args.get("wait") {
            None => true,
            Some(value) => value.as_bool().ok_or("Expected boolean wait.")?,
        };
        if args.get("profile").is_some() && args.get("harness").is_some() {
            return Err("Select either harness or profile.".into());
        }
        if fork {
            if ["profile", "harness", "model"]
                .iter()
                .any(|key| args.get(key).is_some())
            {
                return Err("Forks inherit the current harness and settings.".into());
            }
            if source.features["fork"] != true {
                return Err("This harness cannot fork sessions.".into());
            }
        }
        let profile = if args.get("profile").is_some() {
            let id = required(args, "profile")?;
            Some(
                self.profiles
                    .iter()
                    .find(|p| p["id"] == id)
                    .ok_or("Unknown profile. Use list_harnesses to find its ID.")?,
            )
        } else {
            None
        };
        let selected = if args.get("harness").is_some() {
            Some(required(args, "harness")?)
        } else {
            profile.and_then(|p| p["harness"]["harnessId"].as_str())
        };
        let launch = if let Some(id) = selected {
            self.harnesses
                .iter()
                .find(|h| h["harnessId"] == id)
                .ok_or("Unknown or unavailable harness. Use list_harnesses to find its ID.")?
        } else {
            profile.map(|p| &p["harness"]).unwrap_or(&source.harness)
        };
        let mut harness = json!({
            "executable": required(launch,"executable")?,
            "args": array(&launch["args"]),
            "cwd": required(&source.harness,"cwd")?,
            "additionalDirectories": array(&source.harness["additionalDirectories"]),
            "parentKey": source.conversation()
        });
        if selected == Some("kit")
            && let Some(args) = harness["args"].as_array_mut()
        {
            args.extend([json!("--root"), source.harness["cwd"].clone()]);
        }
        if let Some(id) = launch["harnessId"].as_str() {
            harness["harnessId"] = json!(id);
        }
        let mut values = if let Some(p) = profile {
            settings(array(&p["options"]), "value")
        } else if selected.is_none() {
            settings(&source.options, "currentValue")
        } else {
            json!({})
        };
        if let Some(overrides) = args.get("settings") {
            for (key, value) in overrides
                .as_object()
                .ok_or("Expected settings keyed by config ID.")?
            {
                if key.trim().is_empty() || !(value.is_boolean() || value.is_string()) {
                    return Err(format!("Expected a string or boolean for setting {key}."));
                }
                values[key] = value.clone();
            }
        }
        if args.get("model").is_some() {
            let model = required(args, "model")?.trim();
            let model_id = if selected.is_none() && profile.is_none() {
                source
                    .options
                    .iter()
                    .find(|o| o["category"] == "model")
                    .and_then(|o| o["configId"].as_str())
                    .unwrap_or("model")
            } else {
                "model"
            };
            if args["settings"].get(model_id).is_some_and(|v| v != model) {
                return Err(format!("Conflicting model and settings.{model_id}."));
            }
            values[model_id] = json!(model);
        }
        Ok(Action::Create {
            harness,
            title,
            prompt: prompt.into(),
            wait,
            fork_from: if fork {
                source.session_id.clone()
            } else {
                None
            },
            settings: values,
        })
    }

    /// Caller key + optional URI for acp_management_notify. Null means list changed.
    pub fn notifications(&mut self, sessions: &[Session]) -> Vec<(String, Option<String>)> {
        let mut result = Vec::new();
        self.observers.retain(|key, previous| {
            let Some(source) = sessions
                .iter()
                .find(|s| self.enabled && &s.key == key && s.managed())
            else {
                return false;
            };
            let current = family_resources(source, sessions);
            let mut changed = current.len() != previous.len();
            for (uri, resource) in &current {
                let Some(before) = previous.get(uri) else {
                    changed = true;
                    result.push((key.clone(), Some(uri.clone())));
                    continue;
                };
                let old = &before.snapshot;
                let next = &resource.snapshot;
                let replaced = old["sessionId"] != next["sessionId"];
                changed |= replaced || old["title"] != next["title"];
                if replaced
                    || old["questions"] != next["questions"]
                    || old["error"] != next["error"]
                    || (next["activity"] == "idle"
                        && (old["activity"] != next["activity"]
                            || before.completed_turn != resource.completed_turn
                            || (resource.completed_turn.is_none()
                                && old["messages"] != next["messages"])))
                {
                    result.push((key.clone(), Some(uri.clone())));
                }
            }
            for uri in previous.keys().filter(|uri| !current.contains_key(*uri)) {
                result.push((key.clone(), Some(uri.clone())));
            }
            if changed {
                result.push((key.clone(), None));
            }
            *previous = current;
            true
        });
        result
    }
}

fn settings(options: &[Value], field: &str) -> Value {
    let mut values = json!({});
    for option in options {
        if let Some(key) = option["configId"].as_str() {
            values[key] = option[field].clone();
        }
    }
    values
}

fn family_resources(source: &Session, sessions: &[Session]) -> HashMap<String, Resource> {
    sessions
        .iter()
        .filter(|s| source.family(s))
        .map(|s| {
            (
                s.resource_uri(),
                Resource {
                    snapshot: s.snapshot(source, sessions),
                    completed_turn: s.completed_turn,
                },
            )
        })
        .collect()
}

fn custom_field<'a>(schema: &'a Value, id: &str) -> Option<&'a str> {
    array(&schema["_meta"]["kit/questions"]["require_answer"])
        .iter()
        .find(|g| g["selection"] == id)
        .and_then(|g| g["custom"].as_str())
        .filter(|key| schema["properties"][*key]["type"] == "string")
}

/// Permission prompts and general forms are never delegable.
pub fn question(request: &Value) -> Option<Value> {
    let schema = &request["requestedSchema"];
    let meta = schema["_meta"]["kit/questions"].as_object()?;
    let mut questions = Vec::new();
    for (id, field) in schema["properties"].as_object()? {
        if meta
            .get("require_answer")
            .is_some_and(|groups| array(groups).iter().any(|g| g["custom"] == *id))
        {
            continue;
        }
        let multiple = field["type"] == "array";
        let choices = if multiple {
            &field["items"]
        } else if field["type"] == "string" {
            field
        } else {
            return None;
        };
        let raw = ["oneOf", "anyOf", "enum"]
            .iter()
            .find_map(|key| choices[*key].as_array())?;
        if raw.is_empty() {
            return None;
        }
        let mut options = Vec::new();
        for option in raw {
            let value = option.as_str().or_else(|| option["const"].as_str())?;
            options.push(json!({
                "id": value,
                "label": option["title"].as_str().unwrap_or(value),
                "description": option["description"]
            }));
        }
        questions.push(json!({
            "questionId": id,
            "title": field["title"].as_str().unwrap_or(id),
            "prompt": field["description"],
            "multiple": multiple,
            "allowCustom": custom_field(schema,id).is_some(),
            "options": options
        }));
    }
    if questions.is_empty() {
        return None;
    }
    Some(
        json!({"requestId":request["requestId"],"message":request["message"],"questions":questions}),
    )
}

fn answer(request: &Value, answers: &Value) -> Result<Value, String> {
    let pending = question(request).ok_or("Only Kit questions can be delegated.")?;
    let schema = &request["requestedSchema"];
    let answers = array(answers);
    let questions = array(&pending["questions"]);
    if answers.len() != questions.len() {
        return Err("Provide one answer for each pending Kit question.".into());
    }
    let mut content = json!({});
    for item in questions {
        let id = required(item, "questionId")?;
        let entry = answers
            .iter()
            .find(|v| v["questionId"] == id)
            .ok_or_else(|| format!("Missing answer for {id}."))?;
        let ids = entry["optionIds"]
            .as_array()
            .ok_or("Expected option IDs.")?;
        if (item["multiple"] != true && ids.len() > 1)
            || ids.iter().enumerate().any(|(i, v)| {
                ids[..i].contains(v) || !array(&item["options"]).iter().any(|o| o["id"] == *v)
            })
        {
            return Err(format!("Invalid option IDs for {id}."));
        }
        let custom = custom_field(schema, id);
        if entry.get("custom").is_some() {
            let key = custom.ok_or("Custom answer not allowed.")?;
            let text = required(entry, "custom")?;
            if schema["properties"][key]["maxLength"]
                .as_u64()
                .is_some_and(|limit| text.chars().count() as u64 > limit)
            {
                return Err(format!("Custom answer too long for {id}."));
            }
            content[key] = json!(text);
        }
        if !ids.is_empty() {
            content[id] = if item["multiple"] == true {
                json!(ids)
            } else {
                ids[0].clone()
            };
        } else if entry.get("custom").is_none()
            && (custom.is_some() || array(&schema["required"]).contains(&item["questionId"]))
        {
            return Err(format!("Missing answer for {id}."));
        }
    }
    Ok(json!({"action":"accept","content":content}))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn session(key: &str, parent: Option<&Session>) -> Session {
        Session {
            key: key.into(),
            session_id: Some(key.into()),
            harness: json!({"executable":"/kit","cwd":"/tmp","args":[]}),
            connected: true,
            management: Some(if parent.is_some() { "child" } else { "manager" }.into()),
            parent: parent.map(Session::conversation),
            ..Session::default()
        }
    }
    fn fixture() -> (Management, Vec<Session>) {
        let root = session("root", None);
        let child = session("child", Some(&root));
        (
            Management {
                enabled: true,
                ..Management::default()
            },
            vec![root, child, session("other", None)],
        )
    }
    #[test]
    fn needs_opt_in_and_live_grant() {
        let (mut m, mut sessions) = fixture();
        let req = json!({"name":"list_sessions","requestId":"abc"});
        assert_eq!(Management::default().connect_arg(true, None), Value::Null);
        assert_eq!(m.connect_arg(false, None), Value::Null);
        assert_eq!(m.connect_arg(true, Some("root")), "child");
        assert!(
            Management::default()
                .handle("root", &req, &sessions)
                .is_err()
        );
        assert!(m.handle("child", &req, &sessions).is_err());
        sessions[1].management = Some("manager".into());
        assert!(m.handle("child", &req, &sessions).is_err());
        sessions[0].management = None;
        let error = m.handle("root", &req, &sessions).unwrap_err();
        assert_eq!(
            Management::reply_args("conn", &req, Err(error)),
            json!({"connectionId":"conn","requestId":"abc","error":"Kernel session management is disabled."})
        );
    }
    #[test]
    fn resources_redact_parent_and_notify_idle() {
        let (mut m, mut sessions) = fixture();
        sessions[0].last_reply = "secret".into();
        let read =
            |s: &Session| json!({"name":"resources/read","arguments":{"uri":s.resource_uri()}});
        let Action::Reply(value) = m.handle("child", &read(&sessions[0]), &sessions).unwrap()
        else {
            panic!()
        };
        assert!(!value.to_string().contains("secret"));
        assert!(m.handle("child", &read(&sessions[2]), &sessions).is_err());
        m.handle("root", &read(&sessions[1]), &sessions).unwrap();
        sessions[1].running = true;
        sessions[1].last_reply = "progress".into();
        assert!(m.notifications(&sessions).is_empty());
        sessions[1].running = false;
        assert_eq!(
            m.notifications(&sessions),
            [("root".into(), Some(sessions[1].resource_uri()))]
        );
    }
    #[test]
    fn subscription_detects_a_whole_turn_between_refreshes_once_even_for_identical_replies() {
        let (mut m, mut sessions) = fixture();
        let uri = sessions[1].resource_uri();
        sessions[1].last_reply = "Done".into();
        sessions[1].completed_turn = Some(0);
        let subscribe = json!({"name":"resources/subscribe","arguments":{"uri":uri}});
        m.handle("root", &subscribe, &sessions).unwrap();
        sessions[1].completed_turn = Some(1);
        assert_eq!(m.notifications(&sessions), [("root".into(), Some(uri))]);
        assert!(m.notifications(&sessions).is_empty());
    }

    #[test]
    fn observers_only_receive_family_changes_and_lose_access_on_disconnect() {
        let (mut m, mut sessions) = fixture();
        let uri = sessions[1].resource_uri();
        sessions[1].connected = false;
        m.handle("root", &json!({"name":"resources/list"}), &sessions)
            .unwrap();
        sessions[1].connected = true;
        let changes = [
            (String::from("root"), Some(uri)),
            (String::from("root"), None),
        ];
        assert_eq!(m.notifications(&sessions), changes);
        sessions[1].options.push(json!({"private":"setting"}));
        sessions[2].last_reply = "unrelated".into();
        assert!(m.notifications(&sessions).is_empty());
        sessions[1].connected = false;
        assert_eq!(m.notifications(&sessions), changes);
        sessions[0].connected = false;
        assert!(m.notifications(&sessions).is_empty());
        assert!(!m.observing());
    }

    #[test]
    fn child_launch_inherits_ownership_not_untrusted_fields() {
        let (mut m, sessions) = fixture();
        let req = json!({
            "name": "_krnl_spawn",
            "arguments": {"prompt": "Review\nthis",
            "executable": "bad",
            "parentKey": "other",
            "wait": false,
            "settings": {"fast": true}}
        });
        let Action::Create {
            harness,
            title,
            wait,
            settings,
            ..
        } = m.handle("root", &req, &sessions).unwrap()
        else {
            panic!()
        };
        assert_eq!(harness["parentKey"], sessions[0].conversation());
        assert_eq!(harness["executable"], "/kit");
        assert_eq!(title, "Review");
        assert!(!wait);
        assert_eq!(settings["fast"], true);
        assert!(m.handle("child", &req, &sessions).is_err());
    }
    #[test]
    fn answer_requires_parent_and_current_kit_choices() {
        let (mut m, mut sessions) = fixture();
        sessions[1].elicitation = Some(json!({
            "requestId": "r",
            "requestedSchema": {"_meta":{"kit/questions":{}},
            "properties": {"q": {"type": "string",
            "enum": ["yes","no"]}},
            "required": ["q"]}
        }));
        let req = |id: &str| {
            json!({
                "name": "answer_question",
                "arguments": {"sessionId": "child",
                "requestId": "r",
                "answers": [{"questionId": "q",
                "optionIds": [id]}]}
            })
        };
        assert!(m.handle("other", &req("yes"), &sessions).is_err());
        assert!(m.handle("root", &req("bad"), &sessions).is_err());
        let Action::Answer { response, .. } = m.handle("root", &req("yes"), &sessions).unwrap()
        else {
            panic!()
        };
        assert_eq!(response, json!({"action":"accept","content":{"q":"yes"}}));
        sessions[1].elicitation.as_mut().unwrap()["requestedSchema"]["_meta"] = Value::Null;
        assert!(m.handle("root", &req("yes"), &sessions).is_err());
    }
    #[test]
    fn busy_visible_and_archived_targets_are_protected() {
        let (mut m, mut sessions) = fixture();
        let req = json!({"name":"close_session","arguments":{"sessionId":"child"}});
        sessions[1].running = true;
        assert!(m.handle("root", &req, &sessions).is_err());
        sessions[1].running = false;
        sessions[1].visible = true;
        assert!(m.handle("root", &req, &sessions).is_err());
        sessions[1].visible = false;
        assert!(matches!(
            m.handle("root", &req, &sessions),
            Ok(Action::Close(_))
        ));
        sessions[1].features["resume"] = json!(false);
        assert!(m.handle("root", &req, &sessions).is_err());
        sessions[1].features["resume"] = json!(true);
        sessions[1].archived = true;
        assert!(m.handle("root", &req, &sessions).is_err());
    }
}
