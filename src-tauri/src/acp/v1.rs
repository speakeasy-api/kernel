//! Translate legacy wire values at the process boundary. This state belongs to
//! one connection: neither message IDs nor config routes span sessions.
use super::{Attach, Connection, REQUEST_TIMEOUT};
use serde_json::{json, Value};
use std::sync::Mutex;

pub(super) struct Adapter {
    load: bool,
    options: Mutex<Options>,
    chunk: Mutex<Option<(String, String)>>,
}

impl Adapter {
    pub(super) fn negotiate(init: &mut Value) -> Self {
        let agent = &init["agentCapabilities"];
        let caps = &agent["sessionCapabilities"];
        let load = agent["loadSession"] == true || caps["load"].is_object();
        let mut session = json!({"prompt":{}});
        for key in ["image", "audio", "embeddedContext"] {
            if agent["promptCapabilities"][key] == true {
                session["prompt"][key] = json!({});
            }
        }
        for key in [
            "fork",
            "delete",
            "list",
            "close",
            "additionalDirectories",
            "resume",
        ] {
            if caps[key].is_object() {
                session[key] = json!({});
            }
        }
        if load {
            session["resume"] = json!({});
        }
        init["capabilities"] = json!({"session":session});
        init["info"] = init["agentInfo"].clone();
        if let Some(methods) = init["authMethods"].as_array_mut() {
            for method in methods {
                rename(method, "id", "methodId");
            }
        }
        Self {
            load,
            options: Mutex::default(),
            chunk: Mutex::default(),
        }
    }

    pub(super) async fn attach(
        &self,
        c: &Connection,
        cwd: &str,
        attach: Attach,
        session_id: Option<String>,
        directories: &[String],
    ) -> Result<Value, String> {
        let mut params = json!({"cwd":cwd,"mcpServers":[]});
        if let Some(server) = c.management.get() {
            server.inject(&mut params, false);
        }
        if !directories.is_empty() {
            params["additionalDirectories"] = json!(directories);
        }
        let method = match attach {
            Attach::New => "session/new",
            Attach::Resume => {
                let id = session_id.as_ref().ok_or("Choose a session first")?;
                params["sessionId"] = json!(id);
                *c.session.lock().unwrap() = Some(id.clone());
                // load replays history. resume alone only restores agent state.
                if self.load {
                    "session/load"
                } else {
                    "session/resume"
                }
            }
            Attach::Fork => {
                params["sessionId"] = json!(session_id.ok_or("Choose a session first")?);
                "session/fork"
            }
            Attach::Rewind(_) => return Err("This agent does not support rewind".into()),
        };
        let mut result = c.request(method, params, Some(REQUEST_TIMEOUT)).await?;
        if result.is_null() {
            result = json!({});
        }
        if !result.is_object() {
            return Err("Invalid session response".into());
        }
        result["configOptions"] = self.options.lock().unwrap().initialize(&result);
        Ok(result)
    }

    pub(super) fn update(&self, params: &mut Value) {
        let update = &mut params["update"];
        let Some(kind) = update["sessionUpdate"].as_str() else {
            return;
        };
        match kind {
            // Older peers do not send message IDs. Consecutive chunks of the
            // same role form a message, but not across a tool call or turn.
            "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk" => {
                let mut chunk = self.chunk.lock().unwrap();
                if let Some(id) = update["messageId"].as_str() {
                    *chunk = Some((kind.into(), id.into()));
                } else {
                    if !matches!(chunk.as_ref(), Some((role, _)) if role == kind) {
                        *chunk = Some((kind.into(), uuid::Uuid::new_v4().to_string()));
                    }
                    update["messageId"] = json!(chunk.as_ref().unwrap().1);
                }
            }
            "tool_call" | "tool_call_update" => *self.chunk.lock().unwrap() = None,
            "plan" => {
                *update = json!({"sessionUpdate":"plan_update", "plan":{
                    "type":"items", "planId":"default", "entries":update["entries"]
                }});
            }
            "config_option_update" => {
                let mut options = self.options.lock().unwrap();
                options.replace(&update["configOptions"]);
                update["configOptions"] = json!(options.values);
            }
            "current_mode_update" => {
                let mut options = self.options.lock().unwrap();
                if let Some(mode) = options.values.iter_mut().find(|o| o["category"] == "mode") {
                    mode["currentValue"] = update["currentModeId"].clone();
                    *update = json!({"sessionUpdate":"config_option_update", "configOptions": options.values});
                }
            }
            _ => {}
        }
    }

    pub(super) async fn prompt(&self, c: &Connection, params: Value) -> Result<Value, String> {
        *self.chunk.lock().unwrap() = None;
        let id = params["sessionId"].clone();
        // The v1 response ends the entire turn, rather than acknowledging
        // insertion. Never apply the short setup timeout to model execution.
        let result = c.request("session/prompt", params, None).await?;
        (c.emit)(
            "update",
            json!({"sessionId":id,"update":{
                "sessionUpdate":"state_update", "state":"idle", "stopReason":result["stopReason"],
                "usage":result["usage"]
            }}),
        );
        Ok(json!({}))
    }

    pub(super) async fn configure(&self, c: &Connection, params: Value) -> Result<Value, String> {
        let id = params["configId"].as_str().ok_or("Missing config option")?;
        let value = &params["value"];
        let mut request = json!({"sessionId":params["sessionId"]});
        let method = match self.options.lock().unwrap().route(id)? {
            Route::Mode => {
                request["modeId"] = value.clone();
                "session/set_mode"
            }
            Route::Model => {
                request["modelId"] = value.clone();
                "session/set_model"
            }
            Route::Config => {
                request["configId"] = json!(id);
                request["value"] = value.clone();
                if value.is_boolean() {
                    request["type"] = json!("boolean");
                }
                "session/set_config_option"
            }
        };
        let result = c
            .request(method, request, Some(std::time::Duration::from_secs(600)))
            .await?;
        let mut options = self.options.lock().unwrap();
        if result["configOptions"].is_array() {
            options.replace(&result["configOptions"]);
        } else if let Some(option) = options.values.iter_mut().find(|o| o["configId"] == id) {
            option["currentValue"] = value.clone();
        }
        Ok(json!({"configOptions":options.values}))
    }
}

fn rename(object: &mut Value, old: &str, new: &str) {
    if let Some(value) = object.as_object_mut().and_then(|o| o.remove(old)) {
        object[new] = value;
    }
}

#[derive(Default)]
struct Options {
    values: Vec<Value>,
    // Older implementations report modes and models separately and have
    // dedicated setters. Prefer configOptions when both are present.
    legacy_ids: Vec<String>,
}

enum Route {
    Config,
    Mode,
    Model,
}

impl Options {
    fn initialize(&mut self, result: &Value) -> Value {
        if result["configOptions"].is_array() {
            self.replace(&result["configOptions"]);
        }
        for (category, name, choices, id, current) in [
            ("mode", "Mode", "availableModes", "id", "currentModeId"),
            (
                "model",
                "Model",
                "availableModels",
                "modelId",
                "currentModelId",
            ),
        ] {
            let state = &result[format!("{category}s")];
            let Some(items) = state[choices].as_array() else {
                continue;
            };
            let values: Vec<_> = items.iter().filter(|item| item[id].is_string()).map(|item| {
                json!({"value":item[id],"name":item["name"],"description":item["description"]})
            }).collect();
            if !values.is_empty() && !self.has(category) {
                self.legacy_ids.push(category.into());
                self.values
                    .push(json!({"configId":category,"name":name,"category":category,
                    "type":"select","currentValue":state[current],"options":values}));
            }
        }
        json!(self.values)
    }

    fn has(&self, category: &str) -> bool {
        self.values
            .iter()
            .any(|o| o["category"] == category || o["configId"] == category)
    }

    fn replace(&mut self, options: &Value) {
        let previous = std::mem::take(&mut self.values);
        self.values = options.as_array().cloned().unwrap_or_default();
        for option in &mut self.values {
            rename(option, "id", "configId");
            if let Some(choices) = option["options"].as_array_mut() {
                for choice in choices {
                    rename(choice, "group", "groupId");
                }
            }
        }
        for id in std::mem::take(&mut self.legacy_ids) {
            if !self.has(&id) {
                if let Some(old) = previous.iter().find(|o| o["configId"] == id) {
                    self.values.push(old.clone());
                    self.legacy_ids.push(id);
                }
            }
        }
    }

    fn route(&self, id: &str) -> Result<Route, String> {
        if !self.values.iter().any(|o| o["configId"] == id) {
            return Err("Unknown configuration option".into());
        }
        if self.legacy_ids.iter().any(|legacy| legacy == id) {
            return Ok(if id == "mode" {
                Route::Mode
            } else {
                Route::Model
            });
        }
        Ok(Route::Config)
    }
}
