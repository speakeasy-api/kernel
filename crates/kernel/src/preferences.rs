use super::*;
mod configuration;
use rusqlite::Connection;
use std::cell::OnceCell;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn label(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
fn model(o: &Value) -> bool {
    o["category"].as_str().unwrap_or(text(&o["configId"])) == "model"
}
pub(super) fn pickers(config: &[Value]) -> Vec<&Value> {
    let mut options: Vec<_> = config
        .iter()
        .filter(|o| matches!(text(&o["type"]), "select" | "boolean") && o["configId"].is_string())
        .collect();
    options.sort_by_key(
        |o| match o["category"].as_str().unwrap_or(text(&o["configId"])) {
            "model" => 0,
            "thought_level" => 1,
            "mode" => 2,
            _ => 3,
        },
    );
    options
}
fn choices(o: &Value) -> Vec<(&str, &Value)> {
    let mut out = vec![];
    for e in o["options"].as_array().into_iter().flatten() {
        if let Some(group) = e["options"].as_array() {
            out.extend(group.iter().map(|v| (text(&e["name"]), v)))
        } else {
            out.push(("", e))
        }
    }
    out
}
fn value_name(o: &Value) -> String {
    choices(o)
        .iter()
        .find(|(_, e)| e["value"] == o["currentValue"])
        .and_then(|(_, e)| e["name"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| label(&o["currentValue"]))
}
fn capture(config: &[Value]) -> Vec<Value> {
    pickers(config)
        .into_iter()
        .map(|o| {
            json!({"configId":o["configId"], "name":o["name"], "category":o["category"],
            "type":o["type"], "value":o["currentValue"], "label":value_name(o)})
        })
        .collect()
}
fn accepts(o: &Value, s: &Value) -> bool {
    o["configId"] == s["configId"]
        && o["type"] == s["type"]
        && o["category"] == s["category"]
        && match text(&o["type"]) {
            "boolean" => s["value"].is_boolean(),
            "select" => {
                s["value"].is_string()
                    && (o["currentValue"] == s["value"]
                        || choices(o).iter().any(|(_, e)| e["value"] == s["value"]))
            }
            _ => false,
        }
}

// Keep the editor and management bridge's compact profile map intact. A companion
// record supplies the richer labels, categories and preset ID for new profiles.
fn database() -> Result<Connection, String> {
    database_at(&storage_root()?)
}
fn database_at(dir: &std::path::Path) -> Result<Connection, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let db = Connection::open(dir.join("composer.sqlite")).map_err(|e| e.to_string())?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS composer(scope TEXT PRIMARY KEY,data TEXT NOT NULL)",
    )
    .map_err(|e| e.to_string())?;
    Ok(db)
}
fn read(db: &Connection, scope: &str) -> Value {
    db.query_row("SELECT data FROM composer WHERE scope=?", [scope], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .and_then(|s| serde_json::from_str(&s).ok())
    .unwrap_or_default()
}
fn write(db: &Connection, scope: &str, data: &Value) -> Result<(), String> {
    db.execute(
        "INSERT OR REPLACE INTO composer(scope,data) VALUES (?,?)",
        [scope, &data.to_string()],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}
fn settings_key(w: &Value) -> String {
    json!([
        "session-settings",
        w["network"],
        w["host"],
        w["cwd"],
        w["executable"],
        w["sessionId"]
    ])
    .to_string()
}
fn profile_scope(w: &Value) -> String {
    json!([
        "profiles",
        w["network"],
        w["host"],
        w["info"]["name"],
        w["executable"],
        w["args"]
    ])
    .to_string()
}
fn compact(opts: &[Value]) -> Value {
    Value::Object(
        opts.iter()
            .map(|s| (text(&s["configId"]).to_owned(), s["value"].clone()))
            .collect(),
    )
}
#[derive(Clone)]
pub(super) struct Profile {
    scope: String,
    pub(super) name: String,
    pub(super) harness: Value,
    pub(super) options: Vec<Value>,
}
#[cfg(test)]
impl Profile {
    pub(super) fn sample(name: &str, harness: Value) -> Self {
        Self {
            scope: String::new(),
            name: name.into(),
            harness,
            options: vec![],
        }
    }
}
fn profiles(db: &Connection, network: &str, host: &str) -> Result<Vec<Profile>, String> {
    let mut stmt = db
        .prepare(r#"SELECT scope,data FROM composer WHERE scope LIKE '["profiles",%'"#)
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    let mut result = vec![];
    for row in rows {
        let (scope, data) = row.map_err(|e| e.to_string())?;
        let Ok(parts) = serde_json::from_str::<Value>(&scope) else {
            continue;
        };
        if parts[1] != network
            || parts[2] != host
            || !parts[4].is_string()
            || !parts[5]
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
        {
            continue;
        }
        let Ok(Value::Object(named)) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        let details = read(db, &format!("details:{scope}"));
        for (name, settings) in named {
            let Some(values) = settings.as_object() else {
                continue;
            };
            let mut harness = json!({"executable":parts[4],"args":parts[5]});
            let meta = &details[&name];
            let options = if let Some(opts) = meta["options"]
                .as_array()
                .filter(|v| compact(v) == settings)
            {
                harness["harnessId"] = meta["harnessId"].clone();
                opts.clone()
            } else {
                values.iter().map(|(id,value)| {
                    json!({"configId":id, "value":value, "type":if value.is_boolean(){"boolean"}else{"select"},
                        "name":id, "label":label(value), "legacy":true})
                }).collect()
            };
            let order = meta["order"].as_u64().unwrap_or(u64::MAX);
            result.push((
                order,
                Profile {
                    scope: scope.clone(),
                    name,
                    harness,
                    options,
                },
            ));
        }
    }
    result.sort_by_key(|(order, p)| (*order, p.name.to_lowercase()));
    Ok(result.into_iter().map(|(_, p)| p).collect())
}
pub(super) fn load_profiles(network: &str, host: &str) -> Result<Vec<Profile>, String> {
    profiles(&database()?, network, host)
}
fn replace_profiles(db: &mut Connection, old: &[Profile], new: &[Profile]) -> Result<(), String> {
    let mut names = HashSet::new();
    if new
        .iter()
        .any(|p| p.name.trim().is_empty() || !names.insert(p.name.trim().to_lowercase()))
    {
        return Err("Give each profile a unique name.".into());
    }
    let tx = db.transaction().map_err(|e| e.to_string())?;
    let scopes: HashSet<_> = old.iter().chain(new).map(|p| &p.scope).collect();
    for scope in scopes {
        let mut data = json!({});
        let mut details = json!({});
        for (order, p) in new.iter().enumerate().filter(|(_, p)| &p.scope == scope) {
            data[&p.name] = compact(&p.options);
            details[&p.name] =
                json!({"order":order, "harnessId":p.harness["harnessId"],"options":p.options});
        }
        write(&tx, scope, &data)?;
        write(&tx, &format!("details:{scope}"), &details)?;
    }
    tx.commit().map_err(|e| e.to_string())
}
pub(super) fn manage_profiles(old: &[Profile], new: &[Profile]) -> Result<(), String> {
    replace_profiles(&mut database()?, old, new)
}
fn save_profile(s: &Session, name: &str, overwrite: bool) -> Result<(), String> {
    let w = &s.wire;
    let mut db = database()?;
    let old = profiles(&db, text(&w["network"]), text(&w["host"]))?;
    let mut new = old.clone();
    if overwrite {
        new.retain(|p| p.name != name);
    }
    new.push(Profile {
        scope: profile_scope(w),
        name: name.trim().into(),
        harness: w["harness"].clone(),
        options: capture(&s.state.config),
    });
    replace_profiles(&mut db, &old, &new)
}

fn valid_options(o: &Value) -> bool {
    o.as_array().is_some_and(|items| {
        items.iter().all(|s| {
            s["configId"].is_string()
                && s["name"].is_string()
                && s["label"].is_string()
                && match text(&s["type"]) {
                    "select" => s["value"].is_string(),
                    "boolean" => s["value"].is_boolean(),
                    _ => false,
                }
        })
    })
}

// Profiles may first appear after the catalog has already been created. Track
// imported WebKit IDs per host so native renames and removals survive refresh.
pub(super) fn import_storage(
    root: &std::path::Path,
    storage: &std::collections::BTreeMap<String, String>,
    refresh: bool,
) -> Result<(), String> {
    if !storage.keys().any(|key| {
        key.ends_with("kernel.profiles.v1")
            || (!refresh && key.contains("kernel.session-options.v1:"))
    }) {
        return Ok(());
    }
    let mut db = database_at(root)?;
    for (key, raw) in storage {
        let (network, host, key) = if let Some(scoped) = key.strip_prefix("mesh:") {
            let Some((network, rest)) = scoped.split_once(':') else {
                continue;
            };
            let Some((host, key)) = rest.split_once(':') else {
                continue;
            };
            if host.is_empty() {
                continue;
            }
            (network, host, key)
        } else {
            ("", "", key.as_str())
        };
        if let Some(identity) = key.strip_prefix("kernel.session-options.v1:") {
            if refresh {
                continue;
            }
            let Some((exe, rest)) = identity.split_once('\n') else {
                continue;
            };
            let Some((cwd, id)) = rest.rsplit_once('\n') else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            if !data["customized"].is_boolean() || !valid_options(&data["options"]) {
                continue;
            }
            let scope = settings_key(
                &json!({"network":network,"host":host,"executable":exe,"cwd":cwd,"sessionId":id}),
            );
            db.execute(
                "INSERT OR IGNORE INTO composer(scope,data) VALUES (?,?)",
                [&scope, raw],
            )
            .map_err(|e| e.to_string())?;
        } else if key == "kernel.profiles.v1" {
            let Ok(items) = serde_json::from_str::<Vec<Value>>(raw) else {
                continue;
            };
            let marker = json!(["webkit-profiles", network, host]).to_string();
            let mut seen = read(&db, &marker);
            let mut changed = false;
            let old = profiles(&db, network, host)?;
            let mut new = old.clone();
            for p in items {
                let h = &p["harness"];
                let name = text(&p["name"]).trim();
                if name.is_empty()
                    || !h["executable"].is_string()
                    || !h["args"]
                        .as_array()
                        .is_some_and(|a| a.iter().all(Value::is_string))
                    || !valid_options(&p["options"])
                {
                    continue;
                }
                let id = p["id"].as_str().unwrap_or(name);
                if seen[id] == true {
                    continue;
                }
                seen[id] = json!(true);
                changed = true;
                if new
                    .iter()
                    .any(|p| p.name.to_lowercase() == name.to_lowercase())
                {
                    continue;
                }
                let scope = profile_scope(
                    &json!({"network":network,"host":host,"info":{"name":h["harnessId"]},"executable":h["executable"],"args":h["args"]}),
                );
                new.push(Profile {
                    scope,
                    name: name.into(),
                    harness: h.clone(),
                    options: p["options"].as_array().unwrap().clone(),
                });
            }
            if new.len() > old.len() {
                replace_profiles(&mut db, &old, &new)?;
            }
            if changed {
                write(&db, &marker, &seen)?;
            }
        }
    }
    Ok(())
}

// Cache menu choices only. A connection must validate each explicit pick against
// its live catalog before any request is sent.
fn picker_scope(network: &str, host: &str, h: &Value) -> String {
    json!([
        "pickers",
        network,
        host,
        h["harnessId"],
        h["executable"],
        h["args"],
        h["cwd"],
        h["additionalDirectories"]
    ])
    .to_string()
}
fn cache_pickers(db: &Connection, w: &Value, config: &[Value]) {
    let scope = picker_scope(text(&w["network"]), text(&w["host"]), &w["harness"]);
    let catalog: Vec<_> = pickers(config)
        .into_iter()
        .filter(|o| o["type"] == "select" && !choices(o).is_empty())
        .map(|o| {
            let mut picker = o.clone();
            picker["currentValue"] = json!("");
            picker
        })
        .collect();
    let data = json!(catalog);
    if read(db, &scope) == data {
        return;
    }
    if write(db, &scope, &data).is_ok() {
        let _=db.execute(r#"DELETE FROM composer WHERE rowid IN (
          SELECT id FROM (SELECT rowid AS id, SUM(length(scope)+length(data)) OVER (ORDER BY rowid DESC) AS total
          FROM composer WHERE scope LIKE '["pickers",%') WHERE total > 256000)"#,[]);
    }
}
fn merge_launch(options: &mut Vec<Value>, catalog: &[Value]) -> bool {
    let mut changed = false;
    for pick in capture(catalog).into_iter().filter(|p| p["value"] != "") {
        options.retain(|s| s["configId"] != pick["configId"]);
        options.push(pick);
        changed = true;
    }
    changed
}
/// What Kernel knows about a harness's settings before one of its sessions runs.
#[derive(Default)]
pub(super) struct Start {
    /// The choices it offered last. Nothing says which of them it would use.
    pickers: Vec<Value>,
    /// What its last new session began with, before Kernel changed anything.
    reported: Vec<Value>,
    /// What the user chose for its last session, as saved options.
    pub(super) picks: Vec<Value>,
}
impl Start {
    /// Whether it has ever listed its settings on this machine.
    pub(super) fn known(&self) -> bool {
        !self.pickers.is_empty()
    }
    /// The first group name, or none, with the options of one kind of setting.
    pub(super) fn choices(&self, of: &str) -> Vec<(&str, &Value)> {
        self.pickers
            .iter()
            .find(|o| kind(o) == of)
            .map(choices)
            .unwrap_or_default()
    }
    pub(super) fn reported(&self, of: &str) -> Option<&str> {
        let label = self.reported.iter().find(|o| kind(o) == of)?["label"].as_str()?;
        Some(label).filter(|label| !label.is_empty())
    }
    /// The option to launch with when this value is chosen.
    pub(super) fn option(&self, of: &str, value: &Value) -> Option<Value> {
        let mut picker = self.pickers.iter().find(|o| kind(o) == of)?.clone();
        picker["currentValue"] = value.clone();
        capture(&[picker]).pop()
    }
}
pub(super) fn kind(o: &Value) -> &str {
    o["category"].as_str().unwrap_or(text(&o["configId"]))
}
/// The same harness in any folder: presets by ID, other commands exactly.
fn identity(h: &Value) -> Value {
    match workspace::registered(h) {
        Some(_) => json!(workspace::harness_id(h)),
        None => json!([h["executable"], h["args"]]),
    }
}
fn start_scope(network: &str, host: &str, h: &Value) -> String {
    json!(["start", network, host, identity(h)]).to_string()
}
fn start_at(db: &Connection, network: &str, host: &str, h: &Value, profile: &str) -> Start {
    let mut pickers = read(db, &picker_scope(network, host, h));
    if pickers.as_array().is_none_or(Vec::is_empty) {
        // It has not run in this folder. Another folder's choices are close, and a
        // session checks every pick against its own before the task is sent.
        pickers = db
            .prepare(
                r#"SELECT scope,data FROM composer WHERE scope LIKE '["pickers",%' ORDER BY rowid DESC"#,
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                Ok(rows
                    .flatten()
                    .find(|(scope, data)| {
                        let parts: Value = serde_json::from_str(scope).unwrap_or_default();
                        let other = json!({"harnessId":parts[3], "executable":parts[4], "args":parts[5]});
                        parts[1] == network
                            && parts[2] == host
                            && data != "[]"
                            && identity(&other) == identity(h)
                    })
                    .and_then(|(_, data)| serde_json::from_str(&data).ok())
                    .unwrap_or_default())
            })
            .unwrap_or_default();
    }
    let saved = read(db, &start_scope(network, host, h));
    let list = |v: &Value| {
        Some(v.clone())
            .filter(valid_options)
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
    };
    let mut start = Start {
        pickers: pickers.as_array().cloned().unwrap_or_default(),
        reported: list(&saved["reported"]),
        picks: list(&saved["picks"][profile]),
    };
    // A choice that is no longer offered would only hold up the task.
    let offered: Vec<_> = start
        .picks
        .iter()
        .map(|pick| {
            start
                .choices(kind(pick))
                .iter()
                .any(|(_, v)| v["value"] == pick["value"])
        })
        .collect();
    let mut offered = offered.into_iter();
    start.picks.retain(|_| offered.next() == Some(true));
    start
}
/// `profile` is empty when the session starts without one.
pub(super) fn load_start(network: &str, host: &str, h: &Value, profile: &str) -> Start {
    database()
        .map(|db| start_at(&db, network, host, h, profile))
        .unwrap_or_default()
}
fn save_start(network: &str, host: &str, h: &Value, field: &[&str], options: &[Value]) {
    // Only a convenience. The next form asks again if this is lost.
    let Ok(db) = database() else { return };
    let scope = start_scope(network, host, h);
    let mut data = Some(read(&db, &scope))
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut slot = &mut data;
    for name in field {
        slot = &mut slot[*name];
    }
    *slot = json!(options);
    let _ = write(&db, &scope, &data);
}
pub(super) fn save_picks(network: &str, host: &str, h: &Value, profile: &str, picks: &[Value]) {
    save_start(network, host, h, &["picks", profile], picks);
}

#[derive(Default)]
pub(super) struct Preferences {
    pub(super) sheet: configuration::Sheet,
    launch: HashMap<String, Vec<Value>>,
    profile_names: OnceCell<Vec<String>>,
    filter: OnceCell<Entity<InputState>>,
    paths: Option<Response>,
    warning_target: HashMap<String, (String, Value)>,
    pub(super) resume_picker: Option<(String, String)>,
    restore: HashMap<String, Restore>,
    name: OnceCell<Entity<InputState>>,
    pub(super) changing: HashMap<String, (String, Value)>,
    customized: HashSet<String>,
}
#[derive(Default)]
struct Restore {
    remaining: VecDeque<Value>,
    waiting: Option<Value>,
    pending: Option<Value>,
    skipped: Vec<String>,
}
impl Restore {
    fn new(mut options: Vec<Value>, config: &[Value]) -> Self {
        for s in &mut options {
            if s["legacy"] == true
                && let Some(o) = config.iter().find(|o| o["configId"] == s["configId"])
            {
                s["category"] = o["category"].clone();
                if o["name"].is_string() {
                    s["name"] = o["name"].clone();
                }
            }
        }
        options.sort_by_key(|s| !model(s));
        Self {
            remaining: options.into(),
            ..Self::default()
        }
    }
    fn failed(&mut self, s: Value) {
        // A task must not run with fewer limits than the user chose for it.
        if model(&s) || (s["chosen"] == true && kind(&s) == "mode") {
            self.remaining.retain(|other| kind(other) != kind(&s));
            self.pending = Some(s);
        } else {
            self.skipped
                .push(format!("{}: {}", text(&s["name"]), text(&s["label"])))
        }
    }
    fn next(&mut self, config: &[Value]) -> Option<&Value> {
        while self.pending.is_none() && self.waiting.is_none() {
            let s = self.remaining.pop_front()?;
            if let Some(o) = config.iter().find(|o| accepts(o, &s)) {
                if o["currentValue"] != s["value"] {
                    self.waiting = Some(s);
                    return self.waiting.as_ref();
                }
            } else {
                self.failed(s)
            }
        }
        None
    }
}
impl Kernel {
    pub(super) fn preferences_blocked(&self, key: &str) -> bool {
        self.preferences.restore.contains_key(key) || self.preferences.changing.contains_key(key)
    }
    /// The connection came back to the same process. A change that was under way
    /// gets no answer any more, so let the user choose again, and restore the rest.
    pub(super) fn preferences_reattached(&mut self, key: &str, cx: &mut Context<Self>) {
        self.preferences.changing.remove(key);
        if let Some(restore) = self.preferences.restore.get_mut(key) {
            if let Some(unanswered) = restore.waiting.take() {
                restore.remaining.push_front(unanswered);
            }
            self.advance_preferences(key, cx);
        }
    }
    pub(super) fn preferences_connected(
        &mut self,
        key: &str,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preferences.changing.remove(key);
        self.preferences.warning_target.remove(key);
        self.preferences.customized.remove(key);
        let Some(s) = self.sessions.get_mut(key) else {
            return;
        };
        if std::mem::take(&mut s.fresh) {
            save_start(
                text(&s.wire["network"]),
                text(&s.wire["host"]),
                &s.wire["harness"],
                &["reported"],
                &capture(&s.state.config),
            );
        }
        let mut saved = database()
            .map(|db| read(&db, &settings_key(&s.wire)))
            .unwrap_or_default();
        let mut chosen = Vec::new();
        if let Some(entry) = self.catalog.get_mut(key)
            && let Some(picks) = entry
                .harness
                .as_object_mut()
                .and_then(|h| h.remove("launchOptions"))
        {
            s.wire["harness"] = entry.harness.clone();
            chosen.extend(
                picks
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| p["configId"].clone()),
            );
            saved = json!({"customized":true,"options":picks});
            self.dirty = true;
        }
        if saved["customized"] == true {
            self.preferences.customized.insert(key.into());
        }
        let mut options = if valid_options(&saved["options"]) {
            saved["options"].as_array().cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        if let Some(catalog) = self.preferences.launch.remove(&s.alias)
            && merge_launch(&mut options, &catalog)
        {
            self.preferences.customized.insert(key.into());
            chosen.extend(
                catalog
                    .iter()
                    .filter(|o| o["currentValue"] != "")
                    .map(|o| o["configId"].clone()),
            );
        }
        for option in &mut options {
            if chosen.contains(&option["configId"]) {
                option["chosen"] = json!(true);
            }
        }
        self.preferences
            .restore
            .insert(key.into(), Restore::new(options, &s.state.config));
        self.advance_preferences(key, cx);
    }
    pub(super) fn preferences_updated(&mut self, key: &str) {
        if !self.preferences_blocked(key) {
            self.persist_preferences(key, None);
        }
    }
    fn persist_preferences(&mut self, key: &str, pending: Option<Vec<Value>>) {
        let Some(s) = self.sessions.get(key).filter(|s| s.connected()) else {
            return;
        };
        let db = database();
        if let Ok(db) = &db {
            cache_pickers(db, &s.wire, &s.state.config);
        }
        if !s.wire["capabilities"]["session"]["resume"].is_object() {
            return;
        }
        let options = pending.unwrap_or_else(|| capture(&s.state.config));
        let saved =
            json!({"options":options,"customized":self.preferences.customized.contains(key)});
        if let Err(e) = db.and_then(|db| write(&db, &settings_key(&s.wire), &saved)) {
            self.fail(
                Some(key),
                "Could not save session settings.",
                &e.to_string(),
            )
        }
    }
    fn advance_preferences(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(restore) = self.preferences.restore.get_mut(key) else {
            return;
        };
        if let Some(next) = restore.next(&self.sessions[key].state.config).cloned() {
            self.configure(key, text(&next["configId"]), &next["value"], None);
        } else if let Some(model) = &restore.pending {
            let ordered = std::iter::once(model)
                .chain(&restore.remaining)
                .cloned()
                .collect();
            self.preferences.customized.insert(key.into());
            self.persist_preferences(key, Some(ordered));
        } else if restore.waiting.is_none() {
            let restore = self.preferences.restore.remove(key).unwrap();
            if !restore.skipped.is_empty() {
                self.warn(
                    Some(key),
                    format!(
                        "Could not restore {}. The agent’s own settings are used for these options.",
                        restore.skipped.join(", ")
                    ),
                )
            }
            self.preferences_updated(key);
            self.dequeue(key, cx);
        }
        cx.notify();
    }
    pub(super) fn preference_result(
        &mut self,
        key: &str,
        id: &str,
        r: &Response,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // configure updates the transcript (or presents its model warning) after this hook.
        let ok = r.is_ok();
        let warning = r
            .as_ref()
            .is_err_and(|msg| msg.contains("kit.model_switch"));
        let key = key.to_owned();
        let id = id.to_owned();
        let alias = self.sessions[&key].alias.clone();
        cx.defer_in(w, move |app, _, cx| {
            let Some(s) = app.sessions.get(&key).filter(|s| s.alias == alias) else {
                return;
            };
            let current = s.state.config.iter().find(|o| o["configId"] == id);
            let requested = app
                .preferences
                .changing
                .remove(&key)
                .or_else(|| app.preferences.warning_target.remove(&key));
            if warning
                && let Panel::Model(model_id, value, _) = &app.panel
                && model_id == &id
            {
                app.preferences
                    .warning_target
                    .insert(key.clone(), (id.clone(), value.clone()));
            }
            if let Some(restore) = app.preferences.restore.get_mut(&key) {
                if restore
                    .waiting
                    .as_ref()
                    .is_some_and(|o| o["configId"] == id)
                {
                    let saved = restore.waiting.take().unwrap();
                    if !ok || !current.is_some_and(|o| o["currentValue"] == saved["value"]) {
                        restore.failed(saved)
                    }
                } else if let Some(pending) = &restore.pending {
                    if !ok || !current.is_some_and(|o| kind(o) == kind(pending)) {
                        cx.notify();
                        return;
                    }
                    if let Some((expected_id, v)) = requested
                        && (expected_id != id || current.unwrap()["currentValue"] != v)
                    {
                        app.fail(
                            Some(&key),
                            "",
                            "The agent did not confirm that choice. Choose it again.",
                        );
                        cx.notify();
                        return;
                    }
                    restore.pending = None;
                } else {
                    return;
                }
                app.advance_preferences(&key, cx);
                return;
            } else if ok {
                app.preferences.customized.insert(key.clone());
                app.preferences_updated(&key);
            }
            if !app.preferences_blocked(&key) && !matches!(app.panel, Panel::Model(..)) {
                app.dequeue(&key, cx);
            }
            cx.notify();
        });
    }
}
fn button(id: impl Into<ElementId>, title: impl Into<SharedString>, selected: bool) -> ui::Control {
    ui::button(id, title, ui::Kind::Secondary)
        .justify_start()
        .when(selected, |s| {
            s.border_color(rgb(AMBER)).text_color(rgb(AMBER))
        })
}
fn defaults(o: &Value) -> VecDeque<Value> {
    let Some(value) = o["currentValue"].as_str() else {
        return VecDeque::new();
    };
    match text(&o["category"]) {
        "thought_level" if value == "default" => {
            [json!(["config", "unset", "reasoning_effort"])].into()
        }
        "thought_level" => [json!(["config", "set", "reasoning_effort", value])].into(),
        "model" => {
            if let Some((provider, model)) = value.split_once(':') {
                [
                    json!(["config", "set", "provider", provider]),
                    json!(["config", "set", "model", model]),
                ]
                .into()
            } else {
                [json!(["config", "set", "model", value])].into()
            }
        }
        _ => VecDeque::new(),
    }
}
pub(super) fn kit_defaults(wire: &Value) -> bool {
    let exe = text(&wire["executable"])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default();
    (exe.eq_ignore_ascii_case("kit") || exe.eq_ignore_ascii_case("kit.exe"))
        && wire["info"]["name"] == "kit"
}

fn default_option<'a>(config: &'a [Value], id: &str, value: &Value) -> Option<&'a Value> {
    config.iter().find(|o| {
        o["configId"] == id
            && o["type"] == "select"
            && matches!(text(&o["category"]), "model" | "thought_level")
            && value.is_string()
            && choices(o).iter().any(|(_, e)| e["value"] == *value)
    })
}

impl Kernel {
    pub(super) fn save_picker_default(&mut self, key: &str, id: &str, value: &Value) {
        let Some(session) = self
            .sessions
            .get(key)
            .filter(|s| s.connected() && !s.state.running && kit_defaults(&s.wire))
        else {
            return;
        };
        let Some(option) = default_option(&session.state.config, id, value) else {
            return;
        };
        if option["currentValue"] == *value {
            self.save_default(
                session.route.clone(),
                session.wire["executable"].clone(),
                defaults(option),
            );
        } else {
            // The model switch can fail or require confirmation. Only persist an accepted choice.
            self.configure_option(key, id, value, None, true);
        }
    }
    fn save_default(&self, host: String, executable: Value, mut commands: VecDeque<Value>) {
        if let Some(args) = commands.pop_front() {
            self.call(
                &host.clone(),
                "kit_cli",
                json!({"executable":executable,"args":args}),
                move |app, r, w, cx| match r {
                    Err(e) => {
                        app.fail(None, "Could not save this default.", &e);
                        cx.notify()
                    }
                    Ok(_) if commands.is_empty() => {
                        if app.panel == Panel::Preferences {
                            app.show(Panel::None, w, cx);
                        }
                    }
                    Ok(_) => app.save_default(host, executable, commands),
                },
            );
        }
    }
    fn keep_model(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.catalog.active.clone() else {
            return;
        };
        if let Some(restore) = self.preferences.restore.get_mut(&key)
            && restore.pending.take().is_some()
        {
            self.show(Panel::None, w, cx);
            self.preferences.warning_target.remove(&key);
            self.advance_preferences(&key, cx);
        }
    }
    pub(super) fn preferences_bar(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.panel != Panel::Preferences {
            self.preferences.profile_names.take();
            self.preferences.filter.take();
        }
        let key = self.catalog.active.as_deref()?;
        let s = self
            .sessions
            .get(key)
            .filter(|s| s.connected() || s.connecting)?;
        if s.connecting && !self.preferences.launch.contains_key(&s.alias) {
            self.preferences
                .launch
                .retain(|alias, _| self.aliases.contains_key(alias));
            let e = self.catalog.get(key)?;
            let scope = picker_scope(&e.network, &e.host, &e.harness);
            let mut cached = read(&database().ok()?, &scope)
                .as_array()
                .cloned()
                .unwrap_or_default();
            cached.retain(|o| {
                o["type"] == "select"
                    && o["currentValue"] == ""
                    && o["configId"].is_string()
                    && choices(o).iter().all(|(_, v)| v["value"].is_string())
            });
            // What the start form already chose, so that it is not asked for again.
            for picker in &mut cached {
                if let Some(pick) = e.harness["launchOptions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|pick| accepts(picker, pick))
                {
                    picker["currentValue"] = pick["value"].clone();
                }
            }
            self.preferences.launch.insert(s.alias.clone(), cached);
        }
        let mut rail = row()
            .id("preference-rail")
            .overflow_x_scroll()
            .flex_none()
            .gap(px(6.))
            .px(px(12.))
            .py(px(4.))
            .text_size(scaled(12.));
        if self.preferences.changing.contains_key(key) {
            return Some(rail.child("Updating settings…").into_any_element());
        }
        if let Some(restore) = self.preferences.restore.get(key) {
            let Some(pending) = &restore.pending else {
                return Some(rail.child("Restoring settings…").into_any_element());
            };
            rail = rail.child(
                div()
                    .text_color(rgb(AMBER))
                    .child(if pending["chosen"] == true {
                        format!(
                            "{} can’t be used here. Your message waits until you choose.",
                            text(&pending["label"])
                        )
                    } else {
                        format!("Could not restore {}.", text(&pending["label"]))
                    }),
            );
            if s.state.config.iter().any(|o| kind(o) == kind(pending)) {
                rail = rail.child(
                    button("replace-model", "Choose replacement", true)
                        .flex_none()
                        .on_click(cx.listener(|app, _, w, cx| app.show(Panel::Preferences, w, cx))),
                )
            }
            return Some(
                rail.child(
                    button("keep-model", "Keep current", false)
                        .flex_none()
                        .on_click(cx.listener(|app, _, w, cx| app.keep_model(w, cx))),
                )
                .into_any_element(),
            );
        }
        // Only a pending launch has no live configuration in the composer.
        if !s.connecting {
            return None;
        }
        let options = pickers(self.preferences.launch.get(&s.alias)?);
        if options.is_empty() {
            return None;
        }
        for (i, o) in options.iter().enumerate() {
            let name = match text(&o["category"]) {
                "model" => "Model",
                "mode" => "Mode",
                "thought_level" => "Effort",
                _ => text(&o["name"]),
            };
            rail = rail.child(
                button(
                    ("pref", i),
                    if o["currentValue"] == "" {
                        name.to_owned()
                    } else {
                        format!("{name} · {}", value_name(o))
                    },
                    false,
                )
                .flex_none()
                .on_click(cx.listener(move |app, _, w, cx| {
                    app.open_picker(i, w, cx);
                })),
            );
        }
        Some(rail.into_any_element())
    }
    pub(super) fn open_picker(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.show(Panel::Preferences, w, cx);
        self.selected = index;
        self.preferences.paths = None;
        if let Some(s) = self.session().filter(|s| s.connected() && !s.state.running) {
            let alias = s.alias.clone();
            self.call(
                text(&s.wire["host"]),
                "discover_harnesses",
                workspace::discovery_args(),
                move |app, r, _, cx| {
                    if app.panel == Panel::Preferences
                        && app.session().is_some_and(|s| s.alias == alias)
                    {
                        app.preferences.paths = Some(r);
                        cx.notify();
                    }
                },
            );
        }
    }
    pub(super) fn discover_for_editor(&self, key: &str, request_id: u64) {
        let Some(session) = self.sessions.get(key).filter(|s| s.connected()) else {
            return;
        };
        let alias = session.alias.clone();
        let key = key.to_owned();
        self.call(
            &session.route,
            "discover_harnesses",
            workspace::discovery_args(),
            move |app, result, _, cx| {
                let Some(session) = app
                    .sessions
                    .get(&key)
                    .filter(|s| s.alias == alias && s.connected())
                else {
                    return;
                };
                let Some(views) = &session.views else {
                    return;
                };
                let choices = result.map(|paths| {
                    app.workspace
                        .read(cx)
                        .installed(&paths, &session.wire["harness"])
                });
                views.editor.update(cx, |editor, cx| {
                    editor.set_harnesses(request_id, choices, cx)
                });
            },
        );
    }
    pub(super) fn switch_harness(
        &mut self,
        harness: Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .session()
            .is_some_and(|s| s.connected() && !s.state.running && s.state.pending.is_empty())
        {
            return;
        }
        let Some(entry) = self.current() else { return };
        let host = entry.host.clone();
        if !entry.workspace_draft {
            self.start_in(host, harness, w, cx);
            return;
        }
        let source = entry.workspace_draft.then(|| entry.key.clone());
        let destination = self.session().and_then(|s| s.destination.clone());
        let editor = self
            .session()
            .and_then(|s| s.views.as_ref())
            .map(|v| v.editor.clone());
        self.open_session(host, harness, None, "New session".into(), w, cx);
        // A blank chat's draft follows the user, unless the other harness already has one.
        let (Some(source), Some(key)) = (source, self.catalog.active.clone()) else {
            return;
        };
        if source == key || !self.catalog.get(&key).is_some_and(|e| e.draft.is_empty()) {
            return;
        }
        let Some(session) = self.sessions.get_mut(&key) else {
            return;
        };
        session.destination = destination;
        let next = session.views.as_ref().map(|v| v.editor.clone());
        if let (Some(from), Some(next)) = (editor, next)
            && let Some(text) = from.update(cx, |ed, cx| ed.hand_over(&next, w, cx))
        {
            self.catalog.get_mut(&key).unwrap().draft = text;
            if let Some(entry) = self.catalog.get_mut(&source) {
                entry.draft.clear();
            }
            self.dirty = true;
        }
    }
    fn harness_choices(&self, wire: &Value, query: &str, cx: &Context<Self>) -> Div {
        let mut tabs = row().flex_wrap().gap(px(5.));
        let paths = match &self.preferences.paths {
            None => return tabs.child(mono().child("Checking harnesses…")),
            Some(Err(_)) => {
                return tabs.child(
                    button(
                        "retry-discovery",
                        "Couldn’t check for harnesses · Check again",
                        false,
                    )
                    .on_click(cx.listener(|a, _, w, cx| a.open_picker(a.selected, w, cx))),
                );
            }
            Some(Ok(paths)) => paths,
        };
        let choices = self.workspace.read(cx).installed(paths, &wire["harness"]);
        if choices.is_empty() {
            return tabs.child(mono().child("No other enabled harnesses installed."));
        }
        for (ix, (name, harness)) in choices.into_iter().enumerate() {
            let matched = !query.is_empty() && name.to_lowercase().contains(query);
            tabs = tabs.child(
                button(("other-harness", ix), format!("Open {name}"), matched).on_click(
                    cx.listener(move |app, _, w, cx| {
                        app.switch_harness(harness.clone(), w, cx);
                    }),
                ),
            );
        }
        tabs
    }
    fn store_profile(
        &mut self,
        name: &str,
        overwrite: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.session().filter(|s| s.connected() && !s.state.running) else {
            return;
        };
        match save_profile(s, name, overwrite) {
            Err(e) => self.fail(None, "Could not save this profile.", &e),
            Ok(()) => {
                self.preferences.name.take();
                self.show(Panel::None, w, cx);
            }
        }
        cx.notify();
    }
    pub(super) fn preferences_panel(&self, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut body = col()
            .id("pref-panel")
            .p(px(12.))
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(9.))
            .text_size(scaled(13.));
        let Some(s) = self.session().filter(|s| s.connected() || s.connecting) else {
            return body
                .child("Connect to a session to change its settings.")
                .into_any_element();
        };
        let key = self.active().unwrap();
        let replaced = self
            .preferences
            .restore
            .get(key)
            .and_then(|r| r.pending.as_ref())
            .map(kind);
        let replacing = replaced.is_some();
        if self.preferences_blocked(key) && !replacing {
            return body.child("Updating settings…").into_any_element();
        }
        let cached = s.connecting;
        let options = if cached {
            body = body.child(mono().child("Cached options · Refreshing…"));
            pickers(
                self.preferences
                    .launch
                    .get(&s.alias)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
            )
        } else {
            pickers(&s.state.config)
        };
        if !cached && !replacing && !s.state.running && !options.iter().any(|o| model(o)) {
            body = body.child(self.harness_choices(&s.wire, "", cx));
        }
        if options.is_empty() {
            return body
                .child("No session settings available.")
                .into_any_element();
        }
        let i = if replacing {
            options
                .iter()
                .position(|o| Some(kind(o)) == replaced)
                .unwrap_or_default()
        } else {
            self.selected.min(options.len() - 1)
        };
        let o = options[i];
        if replacing {
            body = body.child(
                button("keep", "Keep current", false)
                    .on_click(cx.listener(|a, _, w, cx| a.keep_model(w, cx))),
            );
            if Some(kind(o)) != replaced {
                return body.into_any_element();
            }
        } else {
            body = body.child(row().flex_wrap().gap(px(4.)).children(
                options.iter().enumerate().map(|(ix, opt)| {
                    button(("picker", ix), text(&opt["name"]).to_owned(), i == ix)
                        .role(Role::Tab)
                        .aria_selected(i == ix)
                        .on_click(cx.listener(move |a, _, _, cx| {
                            a.preferences.filter.take();
                            a.selected = ix;
                            cx.notify()
                        }))
                }),
            ));
        }
        if let Some(description) = o["description"].as_str() {
            body = body.child(div().text_color(rgb(MUTED)).child(description.to_owned()))
        }
        if s.state.running && o["category"] != "mode" {
            return body
                .child("Wait for the current turn to finish.")
                .into_any_element();
        }
        let switches = json!({"options":[{"name":"On","value":true},{"name":"Off","value":false}]});
        let mut query = String::new();
        if model(o) || choices(o).len() > 10 {
            let input = self.preferences.filter.get_or_init(|| {
                let field = cx.new(|cx| InputState::new(w, cx).placeholder("Filter choices"));
                cx.subscribe(&field, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify()
                    }
                })
                .detach();
                field
            });
            query = input.read(cx).value().trim().to_lowercase();
            body = body.child(Input::new(input));
        }
        if model(o) && !cached && !replacing && !s.state.running {
            body = body.child(self.harness_choices(&s.wire, &query, cx));
        }
        let mut last_group = "";
        let mut matches = 0;
        let mut list = col()
            .id(("picker-choices", i))
            .role(Role::ListBox)
            .aria_label(text(&o["name"]).to_owned())
            .max_h(px(250.))
            .overflow_y_scroll()
            .gap(px(4.));
        for (ix, (group, e)) in choices(if o["type"] == "boolean" { &switches } else { o })
            .into_iter()
            .enumerate()
        {
            if !query.is_empty()
                && !format!("{group} {} {}", text(&e["name"]), label(&e["value"]))
                    .to_lowercase()
                    .contains(&query)
            {
                continue;
            }
            matches += 1;
            if last_group != group && !group.is_empty() {
                list = list.child(mono().text_color(rgb(MUTED)).child(group.to_owned()))
            }
            last_group = group;
            let id = text(&o["configId"]).to_owned();
            let value = e["value"].clone();
            let selected = o["currentValue"] == value;
            let name = e["name"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| label(&value));
            let title = if let Some(desc) = e["description"].as_str() {
                format!("{name} · {desc}")
            } else {
                name
            };
            list = list.child(
                button(("config-choice", ix), title, selected)
                    .role(Role::ListBoxOption)
                    .aria_selected(selected)
                    .flex_none()
                    .on_click(cx.listener(move |a, _, w, cx| {
                        let Some(key) = a.catalog.active.clone() else {
                            return;
                        };
                        if cached {
                            if let Some(s) = a.sessions.get(&key).filter(|s| s.connecting)
                                && let Some(options) = a.preferences.launch.get_mut(&s.alias)
                                && let Some(o) = options.iter_mut().find(|o| o["configId"] == id)
                            {
                                o["currentValue"] = value.clone();
                            }
                            a.show(Panel::None, w, cx);
                            return;
                        }
                        if selected && replacing {
                            return a.keep_model(w, cx);
                        }
                        if !selected && !a.preferences.changing.contains_key(&key) {
                            a.preferences
                                .changing
                                .insert(key.clone(), (id.clone(), value.clone()));
                            a.configure(&key, &id, &value, None);
                        }
                        a.show(Panel::None, w, cx);
                    })),
            );
        }
        if matches == 0 {
            list = list.child(mono().child("No matching choices."));
        }
        body = body.child(list);
        if !cached && !replacing && !s.state.running {
            let wire = &s.wire;
            let commands = defaults(o);
            if kit_defaults(wire) && !commands.is_empty() {
                let host = text(&wire["host"]).to_owned();
                let executable = wire["executable"].clone();
                body = body.child(
                    button(
                        "default",
                        format!("Save {} as default", value_name(o)),
                        false,
                    )
                    .on_click(cx.listener(move |a, _, _, _| {
                        a.save_default(host.clone(), executable.clone(), commands.clone())
                    })),
                );
            }
            let input = self.preferences.name.get_or_init(|| {
                cx.new(|cx| InputState::new(w, cx).placeholder("New profile name"))
            });
            body = body
                .child(mono().child("Save current settings as a launch profile"))
                .child(
                    row()
                        .gap(px(5.))
                        .child(div().min_w_0().flex_1().child(Input::new(input)))
                        .child(button("save-profile", "Save profile", false).on_click(
                            cx.listener(|a, _, w, cx| {
                                let name = a.preferences.name.get().unwrap().read(cx).value();
                                a.store_profile(&name, false, w, cx);
                            }),
                        )),
                );
            let names = self.preferences.profile_names.get_or_init(|| {
                load_profiles(text(&wire["network"]), text(&wire["host"]))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| p.name)
                    .collect()
            });
            for (i, name) in names.iter().cloned().enumerate() {
                body = body.child(
                    button(("update-profile", i), format!("Update {name}"), false).on_click(
                        cx.listener(move |a, _, w, cx| a.store_profile(&name, true, w, cx)),
                    ),
                );
            }
        }
        body.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Profile, Restore, accepts, cache_pickers, capture, defaults, merge_launch, picker_scope,
        profile_scope, profiles, read, replace_profiles, settings_key, start_at, start_scope,
        write,
    };
    use rusqlite::Connection;
    use serde_json::{Value, json};

    fn memory() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE composer(scope TEXT PRIMARY KEY,data TEXT NOT NULL)")
            .unwrap();
        db
    }
    fn wire() -> Value {
        json!({"network":"n","host":"h","sessionId":"id","info":{"name":"kit"},"cwd":"/p","executable":"kit","args":["acp"],"harness":{"harnessId":"kit","cwd":"/p","executable":"kit","args":["acp"]}})
    }
    fn config() -> Vec<Value> {
        vec![
            json!({"type":"boolean","name":"Auto","configId":"auto","currentValue":true}),
            json!({"type":"select","configId":"engine","category":"model","name":"Model","currentValue":"b","options":[{"groupId":"g","name":"Models","options":[{"name":"Beta","value":"b"}]}]}),
            json!({"type":"select","configId":"effort","category":"thought_level","name":"Effort","currentValue":"high","options":[{"name":"High","value":"high"}]}),
            json!({"type":"text","configId":"prompt"}),
        ]
    }
    #[test]
    fn a_start_shows_only_what_the_harness_said() {
        let db = memory();
        let kit = |cwd: &str| json!({"harnessId":"kit","executable":"/kit","args":["--root",cwd],"cwd":cwd});
        let unknown = start_at(&db, "", "", &kit("/a"), "");
        assert!(!unknown.known() && unknown.reported("mode").is_none());
        let mode = json!({"configId":"m","name":"Mode","category":"mode","type":"select","currentValue":"ask",
            "options":[{"name":"Ask first","value":"ask"},{"name":"Auto","value":"auto"}]});
        cache_pickers(&db, &json!({"harness":kit("/a")}), &[mode.clone()]);
        // Another folder offers the same choices, but no value is claimed for it.
        let start = start_at(&db, "", "", &kit("/b"), "");
        assert_eq!(start.choices("mode").len(), 2);
        assert!(start.reported("mode").is_none() && start.picks.is_empty());
        assert!(!start_at(&db, "", "", &json!({"harnessId":"claude"}), "").known());
        assert!(!start_at(&db, "net", "peer", &kit("/b"), "").known());

        let auto = start.option("mode", &json!("auto")).unwrap();
        assert_eq!(
            (&auto["configId"], &auto["label"]),
            (&json!("m"), &json!("Auto"))
        );
        let mut gone = auto.clone();
        gone["value"] = json!("gone");
        let scope = start_scope("", "", &kit("/a"));
        let saved = json!({"reported":capture(&[mode]),"picks":{"":[auto],"Review":[gone]}});
        write(&db, &scope, &saved).unwrap();
        let start = start_at(&db, "", "", &kit("/b"), "");
        assert_eq!(start.reported("mode"), Some("Ask first"));
        assert_eq!(start.picks[0]["value"], "auto");
        assert!(start_at(&db, "", "", &kit("/b"), "Review").picks.is_empty());
    }

    #[test]
    fn restore_uses_new_catalog_after_model_and_checks_type_and_category() {
        let mut config = config();
        let mut saved = capture(&config);
        assert_eq!(saved.len(), 3);
        assert_eq!(saved[0]["label"], "Beta");
        saved.swap(0, 1);
        config[1]["currentValue"] = json!("a");
        config[2]["currentValue"] = json!("low");
        config[2]["options"] = json!([]);
        let mut restore = Restore::new(saved, &config);
        assert_eq!(restore.next(&config).unwrap()["value"], "b");
        assert!(restore.next(&config).is_none());
        restore.waiting.take();
        config[2]["options"] = json!([{"value":"high"}]);
        let effort = restore.next(&config).unwrap();
        assert_eq!(effort["value"], "high");
        config[2]["category"] = json!("mode");
        assert!(!accepts(&config[2], effort));
        assert!(!accepts(
            &config[0],
            &json!({"configId":"auto","type":"boolean","value":"true"})
        ));
    }
    #[test]
    fn pending_model_suspends_other_changes_and_reports_skips_after_resolution() {
        let mut current = config();
        let mut restore = Restore::new(capture(&current), &current);
        current[0]["currentValue"] = json!(false);
        current.truncate(1);
        assert!(restore.next(&current).is_none());
        assert!(restore.skipped.is_empty());
        assert_eq!(restore.pending.take().unwrap()["label"], "Beta");
        assert_eq!(restore.next(&current).unwrap()["value"], true);
        assert_eq!(restore.skipped, ["Effort: High"]);
    }
    #[test]
    fn profile_mutations_are_atomic_scoped_and_do_not_mutate_session_values() {
        let mut db = memory();
        let mut w = wire();
        let p = Profile {
            scope: profile_scope(&w),
            name: "Work".into(),
            harness: w["harness"].clone(),
            options: capture(&config()),
        };
        replace_profiles(&mut db, &[], std::slice::from_ref(&p)).unwrap();
        assert_eq!(read(&db, &p.scope)["Work"]["engine"], "b");
        assert!(profiles(&db, "other", "h").unwrap().is_empty());
        let old = profiles(&db, "n", "h").unwrap();
        assert_eq!(old[0].options, p.options);
        let mut renamed = p.clone();
        renamed.name = "work".into();
        assert!(replace_profiles(&mut db, &old, &[renamed.clone(), p]).is_err());
        assert_eq!(profiles(&db, "n", "h").unwrap()[0].name, "Work");
        super::write(&db, &settings_key(&w), &json!(old[0].options)).unwrap();
        replace_profiles(&mut db, &old, &[renamed]).unwrap();
        assert_eq!(profiles(&db, "n", "h").unwrap()[0].name, "work");
        replace_profiles(&mut db, &old, &[]).unwrap();
        assert!(profiles(&db, "n", "h").unwrap().is_empty());
        assert_eq!(read(&db, &settings_key(&w)), json!(old[0].options));
        w["network"] = json!("other");
        assert!(read(&db, &settings_key(&w)).is_null());
    }
    #[test]
    fn cache_never_implies_a_choice_and_explicit_choices_override_profiles() {
        let db = memory();
        let w = wire();
        cache_pickers(&db, &w, &config());
        let mut catalog = read(&db, &picker_scope("n", "h", &w["harness"]))
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(catalog.len(), 2);
        let mut options = capture(&config());
        assert!(!merge_launch(&mut options, &catalog));
        catalog[0]["currentValue"] = json!("other");
        assert!(merge_launch(&mut options, &catalog));
        assert_eq!(options.len(), 3);
        assert_eq!(options[2]["value"], "other");
        let mut oversized = config();
        oversized[1]["description"] = json!("a".repeat(256001));
        cache_pickers(&db, &w, &oversized);
        assert!(read(&db, &picker_scope("n", "h", &w["harness"])).is_null());
    }
    #[test]
    fn webkit_import_keeps_remote_profiles_scoped_and_respects_later_edits() {
        let dir = tempfile::tempdir().unwrap();
        let w = wire();
        let options = capture(&config());
        let data = std::collections::BTreeMap::from([
            (
                "mesh:n:h:kernel.profiles.v1".to_owned(),
                json!([{"name":"Work","harness":w["harness"],"options":options},{"name":"Bad"}])
                    .to_string(),
            ),
            (
                "mesh:n:h:kernel.session-options.v1:kit\n/p\nid".to_owned(),
                json!({"customized":true,"options":options}).to_string(),
            ),
        ]);
        super::import_storage(dir.path(), &data, false).unwrap();
        let db = super::database_at(dir.path()).unwrap();
        assert!(profiles(&db, "", "").unwrap().is_empty());
        assert_eq!(profiles(&db, "n", "h").unwrap().len(), 1);
        assert_eq!(read(&db, &settings_key(&w))["options"], json!(options));
        super::write(
            &db,
            &settings_key(&w),
            &json!({"customized":false,"options":[]}),
        )
        .unwrap();
        super::import_storage(dir.path(), &data, false).unwrap();
        assert_eq!(read(&db, &settings_key(&w))["customized"], false);
    }
    #[test]
    fn profile_refresh_imports_in_reference_order_without_restoring_native_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let data = std::collections::BTreeMap::from([(
            "kernel.profiles.v1".to_owned(),
            json!([
                {"id":"1","name":"Neon","harness":{"executable":"agy","args":[]},"options":[]},
                {"id":"2","name":"Astra","harness":{"executable":"kit","args":[]},"options":[]}
            ])
            .to_string(),
        )]);
        super::import_storage(dir.path(), &data, true).unwrap();
        let mut db = super::database_at(dir.path()).unwrap();
        let old = profiles(&db, "", "").unwrap();
        assert_eq!(
            old.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Neon", "Astra"]
        );
        let mut renamed = old[0].clone();
        renamed.name = "Local".into();
        replace_profiles(&mut db, &old, &[renamed]).unwrap();
        super::import_storage(dir.path(), &data, true).unwrap();
        let current = profiles(&db, "", "").unwrap();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].name, "Local");
    }
    #[test]
    fn picker_default_requires_kit_and_a_live_select_option() {
        let mut wire = json!({"executable":"/bin/kit", "info":{"name":"kit"}});
        assert!(super::kit_defaults(&wire));
        wire["executable"] = json!("/bin/notkit");
        assert!(!super::kit_defaults(&wire));
        wire["executable"] = json!("Kit.exe");
        wire["info"]["name"] = json!("other");
        assert!(!super::kit_defaults(&wire));
        let config = [
            json!({"configId":"pick", "type":"select", "category":"model", "options":[{"name":"Provider", "options":[{"value":"p:m"}]}]}),
        ];
        assert!(super::default_option(&config, "pick", &json!("p:m")).is_some());
        assert!(super::default_option(&config, "pick", &json!("other")).is_none());
        assert!(super::default_option(&config, "other", &json!("p:m")).is_none());
    }
    #[test]
    fn defaults_set_provider_before_model_and_unset_effort() {
        let commands = defaults(&json!({"category":"model","currentValue":"openai:a:b"}));
        assert_eq!(commands[0], json!(["config", "set", "provider", "openai"]));
        assert_eq!(commands[1], json!(["config", "set", "model", "a:b"]));
        assert_eq!(
            defaults(&json!({"category":"thought_level","currentValue":"default"}))[0],
            json!(["config", "unset", "reasoning_effort"])
        );
    }
}
