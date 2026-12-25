use super::*;
use gpui_kit::component::Sizable;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub(super) enum WorkspaceEvent {
    Prepared(Uuid, Response),
    Call {
        token: u64,
        host: String,
        command: String,
        args: Value,
    },
    Open {
        host: String,
        harness: Value,
        session_id: Option<String>,
        title: String,
    },
    Close,
    Error(String),
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preset {
    id: String,
    name: String,
    binaries: Vec<String>,
    args: Vec<String>,
    requires: Option<String>,
    adapter_package: Option<String>,
}

// Discovery only resolves paths; it never launches a process.
static PRESETS: LazyLock<Vec<Preset>> =
    LazyLock::new(|| serde_json::from_str(include_str!("workspace-presets.json")).unwrap());

pub(super) fn discovery_args() -> Value {
    let names: Vec<_> = PRESETS
        .iter()
        .flat_map(|p| p.binaries.iter().chain(p.requires.iter()))
        .collect();
    json!({"names":names})
}

impl Preset {
    fn executable<'a>(&self, paths: &'a Value) -> Result<&'a str, String> {
        let lookup = |name: &String| paths[name].as_str().filter(|s| !s.is_empty());
        let mut missing = vec![];
        if let Some(required) = &self.requires
            && lookup(required).is_none()
        {
            missing.push(required.clone());
        }
        let binary = self.binaries.iter().find_map(lookup);
        if binary.is_none() {
            missing.push(self.binaries.join(" or "));
        }
        if let Some(path) = binary
            && missing.is_empty()
        {
            return Ok(path);
        }
        let mut message = format!("Requires {} on PATH", missing.join(" and "));
        if binary.is_none()
            && let Some(package) = &self.adapter_package
        {
            message.push_str(&format!(" · npm install -g {package}"));
        }
        Err(message)
    }

    fn launch(&self, path: &str, cwd: &str) -> Value {
        let mut args = self.args.clone();
        if self.id == "kit" {
            args.extend(["--root".into(), cwd.into()]);
        }
        json!({"harnessId":self.id,"executable":path,"cwd":cwd,"args":args})
    }
}

pub(super) fn harness_name(harness: &Value) -> &str {
    registered(harness)
        .map(|i| PRESETS[i].name.as_str())
        .or_else(|| harness["executable"].as_str()?.rsplit(['/', '\\']).next())
        .unwrap_or("ACP")
}

pub(super) fn harness_id(harness: &Value) -> &'static str {
    registered(harness).map_or("unknown", |i| PRESETS[i].id.as_str())
}

// Background list calls may only run a discovered, unmodified preset.
#[cfg(desktop)]
pub(super) fn catalog_source(harness: &Value, paths: &Value) -> Option<Value> {
    let preset = &PRESETS[registered(harness)?];
    let path = preset.executable(paths).ok()?;
    let launch = preset.launch(path, harness["cwd"].as_str()?);
    (harness["executable"] == path && harness["args"] == launch["args"]).then_some(launch)
}

pub(super) fn registered(harness: &Value) -> Option<usize> {
    let binary = harness["executable"]
        .as_str()
        .unwrap_or_default()
        .rsplit(['/', '\\'])
        .next()?;
    let name = binary
        .rsplit_once('.')
        .filter(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "exe" | "bat" | "cmd"))
        .map_or(binary, |(stem, _)| stem);
    PRESETS
        .iter()
        .position(|p| harness["harnessId"] == p.id)
        .or_else(|| {
            PRESETS
                .iter()
                .position(|p| p.binaries.iter().any(|s| s == name))
        })
}

fn from_template(template: &Value, cwd: &str) -> Value {
    let mut harness =
        json!({"cwd":cwd,"executable":template["executable"],"args":template["args"]});
    if let Some(id) = template["harnessId"].as_str() {
        harness["harnessId"] = json!(id);
    }
    if template["cwd"] == cwd {
        for key in ["workspaceId", "workspaceName", "environmentId"] {
            if !template[key].is_null() {
                harness[key] = template[key].clone();
            }
        }
    } else if registered(template).is_some_and(|i| PRESETS[i].id == "kit")
        && let Some(args) = harness["args"].as_array_mut()
    {
        for index in 1..args.len() {
            if args[index - 1] == "--root" && args[index] == template["cwd"] {
                args[index] = json!(cwd);
            }
        }
    }
    harness
}

fn profile_launch(harness: &Value, paths: &Value, cwd: &str) -> Result<Value, String> {
    if let Some(id) = harness["harnessId"].as_str() {
        let preset = PRESETS
            .iter()
            .find(|p| p.id == id)
            .ok_or("Unknown harness preset.")?;
        return Ok(preset.launch(preset.executable(paths)?, cwd));
    }
    // Legacy editor profiles have no harnessId. Identify only exact preset args,
    // retaining custom commands even if their executable is a known binary.
    if harness.get("harnessId").is_none()
        && let Some(i) = registered(harness)
    {
        let preset = &PRESETS[i];
        let args = &harness["args"];
        let root = args
            .as_array()
            .and_then(|a| a.last())
            .and_then(Value::as_str)
            .unwrap_or_default();
        if preset.launch("", root)["args"] == *args {
            return Ok(preset.launch(preset.executable(paths)?, cwd));
        }
    }
    custom(
        harness["executable"].as_str().unwrap_or_default(),
        &harness["args"].to_string(),
        cwd,
    )
}

fn custom(executable: &str, args: &str, cwd: &str) -> Result<Value, String> {
    if executable.trim().is_empty() {
        return Err("Enter an executable.".into());
    }
    let args: Vec<String> = serde_json::from_str(if args.trim().is_empty() { "[]" } else { args })
        .map_err(|_| "Arguments must be a JSON array of strings.")?;
    Ok(json!({"cwd":cwd,"executable":executable.trim(),"args":args}))
}

fn environment(preset: &Preset, executable: &str, environment: &Value) -> Result<Value, String> {
    let cwd = environment["cwd"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing destination path")?;
    let mut harness = preset.launch(executable, cwd);
    for key in ["workspaceId", "workspaceName", "environmentId"] {
        harness[key] = json!(
            environment[key]
                .as_str()
                .ok_or_else(|| format!("Missing {key}"))?
        );
    }
    Ok(harness)
}

fn listed_sessions(list: Value, cwd: &Value) -> Result<Vec<Value>, String> {
    let Value::Array(mut sessions) = list else {
        return Err("Invalid session list".into());
    };
    sessions.retain(|s| {
        s["sessionId"]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty())
            && s["_meta"]["dev.kit.subagent"] != true
            && (s["cwd"].is_null() || &s["cwd"] == cwd)
    });
    sessions.sort_by(|a, b| b["updatedAt"].as_str().cmp(&a["updatedAt"].as_str()));
    Ok(sessions)
}

fn transfer_addresses(
    source: &str,
    destination: &str,
    status: &Value,
) -> Result<(String, String), String> {
    let address = |host: &str| {
        if host.is_empty() {
            status["hosting"]
                .as_str()
                .filter(|ip| !ip.is_empty())
                .map(String::from)
                .ok_or("Enable hosting on this machine first.")
        } else {
            Ok(host.to_string())
        }
    };
    let source = address(source)?;
    let destination = address(destination)?;
    if source == destination {
        return Err("Choose two different machines.".into());
    }
    Ok((source, destination))
}

fn label(host: &str) -> String {
    if host.is_empty() {
        "This machine".into()
    } else {
        host.to_owned()
    }
}

// Remote paths use the destination's separator even when the controller runs another OS.
fn split_path(path: &str) -> (&str, String) {
    let (sep, root) = if path.starts_with('/') {
        ('/', 1)
    } else {
        ('\\', 3)
    };
    let end = path.rfind(sep).unwrap_or_default().max(root);
    let parent = path.get(..end).unwrap_or(path);
    (parent, format!("{}{sep}", path.trim_end_matches(sep)))
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Auto,
    Template,
    Preset(usize),
    Profile(usize),
    Custom,
}
#[derive(Clone, Copy, PartialEq)]
enum Page {
    Form,
    Manage,
    Profiles,
    Folder,
    Sessions,
    Transfer,
    Preparing,
}

struct Transfer {
    // The backend uses a mesh address even when the new session is local.
    session_host: String,
    preset: usize,
    path: String,
    destination: String,
    id: String,
}

enum Request {
    Discover,
    Browse,
    Sessions(Value),
    Status(Transfer),
    Destination(Transfer, String),
    Prepare(Transfer, String),
    Progress,
}

pub(super) struct Workspace {
    host: String,
    hosts: Vec<String>,
    template: Value,
    cwd: Entity<InputState>,
    extra: Entity<TextareaState>,
    extra_height: Pixels,
    resize_origin: Option<(Pixels, Pixels)>,
    executable: Entity<InputState>,
    args: Entity<InputState>,
    pub(super) recent: Vec<String>,
    pub(super) closable: bool,
    pub(super) epoch: u64,
    folder: Value,
    requested_folder: String,
    enabled: HashSet<String>,
    paths: Value,
    selection: Choice,
    pub(super) network: String,
    profiles: Vec<preferences::Profile>,
    edits: Vec<(usize, Entity<InputState>)>,
    rails: [ScrollHandle; 2],
    sessions: Vec<Value>,
    session_filter: Entity<InputState>,
    session_index: usize,
    session_scroll: ScrollHandle,
    listed: Value,
    page: Page,
    error: String,
    inline: Option<Uuid>,
    pub(super) progress: String,
    serial: u64,
    pending: HashMap<u64, Request>,
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

const VISIBILITY_FILE: &str = "gpui-harnesses.json";

fn set(
    input: &Entity<InputState>,
    text: impl Into<SharedString>,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) {
    input.update(cx, |s, cx| s.set_value(text.into(), w, cx));
}

impl Workspace {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(w, cx).placeholder(placeholder))
        };
        let cwd = field("/path/to/project");
        let session_filter = field("Filter 0 sessions");

        let executable = field("Executable path or command name");
        let args = field("Arguments · JSON array of strings");
        let extra = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(1, 6)
                .submit_on_enter(false)
                .placeholder("Optional, one absolute path per line")
        });
        cx.subscribe_in(&cwd, w, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && this.page == Page::Form {
                this.start(Page::Form, cx);
            }
            cx.notify();
        })
        .detach();
        cx.subscribe(&session_filter, |this, _, event: &InputEvent, cx| {
            if this.page == Page::Sessions && matches!(event, InputEvent::Change) {
                this.session_index = 0;
                this.session_scroll.set_offset(Default::default());
                cx.notify();
            }
        })
        .detach();
        let enabled = storage_root()
            .ok()
            .and_then(|p| std::fs::read(p.join(VISIBILITY_FILE)).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| {
                ["kit", "claude", "codex", "antigravity"]
                    .map(String::from)
                    .into()
            });
        Self {
            host: String::new(),
            hosts: vec![],
            template: Value::Null,
            cwd,
            extra,
            extra_height: px(16.),
            resize_origin: None,
            executable,
            args,
            recent: vec![],
            closable: false,
            epoch: 0,
            folder: Value::Null,
            requested_folder: String::new(),
            enabled,
            paths: Value::Null,
            selection: Choice::Auto,
            network: String::new(),
            profiles: Vec::new(),
            edits: Vec::new(),
            rails: Default::default(),
            sessions: vec![],
            session_filter,
            session_index: 0,
            session_scroll: ScrollHandle::new(),
            listed: Value::Null,
            page: Page::Form,
            error: String::new(),
            inline: None,
            progress: String::new(),
            serial: 0,
            pending: HashMap::new(),
        }
    }

    pub(super) fn needs_open(&self, host: &str, mesh: &Value, epoch: u64) -> bool {
        self.hosts.is_empty()
            || self.closable
            || self.epoch != epoch
            || (self.host != host
                && (host.is_empty() && cfg!(desktop) || mesh["hosts"].get(host).is_some()))
    }

    pub(super) fn open(
        &mut self,
        host: String,
        hosts: Vec<String>,
        harness: Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel(cx);
        self.host = host;
        self.hosts = hosts;
        self.page = Page::Form;
        self.error.clear();
        self.sessions.clear();
        self.edits.clear();
        self.rails = Default::default();
        self.extra_height = px(16.);
        self.resize_origin = None;
        let network = if self.host.is_empty() {
            ""
        } else {
            &self.network
        };
        self.profiles = preferences::load_profiles(network, &self.host).unwrap_or_else(|error| {
            self.error = format!("Could not load profiles: {error}");
            Vec::new()
        });
        self.listed = Value::Null;
        self.folder = Value::Null;
        self.template = harness;
        self.selection = if self.template["executable"].is_string() {
            Choice::Template
        } else {
            Choice::Auto
        };
        let directories: Vec<String> =
            serde_json::from_value(self.template["additionalDirectories"].clone())
                .unwrap_or_default();
        set(
            &self.cwd,
            self.template["cwd"].as_str().unwrap_or_default().to_owned(),
            w,
            cx,
        );
        self.extra.update(cx, |input, cx| {
            input.set_value(directories.join("\n"), w, cx)
        });
        set(
            &self.executable,
            self.template["executable"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            w,
            cx,
        );
        set(
            &self.args,
            if self.template["args"].is_array() {
                self.template["args"].to_string()
            } else {
                "[]".into()
            },
            w,
            cx,
        );
        if self.hosts.contains(&self.host) {
            if self.host.is_empty() && self.cwd.read(cx).value().is_empty() {
                self.cwd.update(cx, |input, cx| input.focus(w, cx));
            }
            self.discover(cx);
        }
        cx.notify();
    }

    fn call(
        &mut self,
        host: String,
        command: &str,
        args: Value,
        request: Request,
        cx: &mut Context<Self>,
    ) {
        self.serial += 1;
        self.pending.insert(self.serial, request);
        cx.emit(WorkspaceEvent::Call {
            token: self.serial,
            host,
            command: command.into(),
            args,
        });
        cx.notify();
    }

    fn discover(&mut self, cx: &mut Context<Self>) {
        self.paths = Value::Null;
        self.pending.retain(|_, r| !matches!(r, Request::Discover));
        self.call(
            self.host.clone(),
            "discover_harnesses",
            discovery_args(),
            Request::Discover,
            cx,
        );
    }

    pub(super) fn installed(&self, paths: &Value, source: &Value) -> Vec<(String, Value)> {
        let current = registered(source);
        let Some(cwd) = source["cwd"].as_str() else {
            return vec![];
        };
        PRESETS
            .iter()
            .enumerate()
            .filter_map(|(index, preset)| {
                if Some(index) == current || !self.enabled.contains(&preset.id) {
                    return None;
                }
                let mut harness = preset.launch(preset.executable(paths).ok()?, cwd);
                if let Some(extra) = source.get("additionalDirectories") {
                    harness["additionalDirectories"] = extra.clone();
                }
                Some((preset.name.clone(), harness))
            })
            .collect()
    }

    fn default_choice(&self) -> Choice {
        PRESETS
            .iter()
            .position(|p| self.enabled.contains(&p.id) && p.executable(&self.paths).is_ok())
            .map_or(Choice::Custom, Choice::Preset)
    }

    fn harness(&self, cx: &Context<Self>) -> Result<Value, String> {
        if !self.hosts.contains(&self.host) {
            return Err("Select an online machine.".into());
        }
        let path = self.cwd.read(cx).value();
        let cwd = path.trim();
        if cwd.is_empty() {
            return Err("Choose a workspace folder first.".into());
        }
        let mut harness = match self.selection {
            Choice::Auto => return Err("Checking installed harnesses…".into()),
            Choice::Profile(i) => profile_launch(&self.profiles[i].harness, &self.paths, cwd)?,
            Choice::Template => from_template(&self.template, cwd),
            Choice::Custom => custom(
                &self.executable.read(cx).value(),
                &self.args.read(cx).value(),
                cwd,
            )?,
            Choice::Preset(i) => {
                let p = &PRESETS[i];
                p.launch(p.executable(&self.paths)?, cwd)
            }
        };
        let mut dirs = Vec::new();
        for path in self.extra.read(cx).value().lines().map(str::trim) {
            if !path.is_empty() && path != cwd && !dirs.iter().any(|p| p == path) {
                dirs.push(path.to_owned());
            }
        }
        harness["additionalDirectories"] = json!(dirs);
        Ok(harness)
    }

    fn select_path(&mut self, path: String, w: &mut Window, cx: &mut Context<Self>) {
        set(&self.cwd, path, w, cx);
        self.page = Page::Form;
        self.error.clear();
        cx.notify();
    }

    fn browse(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.host.is_empty() {
            w.blur(cx);
            let path = self.cwd.read(cx).value();
            self.navigate(path.trim().to_string(), cx);
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose folder".into()),
        });
        self.serial += 1;
        let serial = self.serial;
        cx.spawn_in(w, async move |this, cx| {
            let result = picker.await;
            let _ = this.update_in(cx, |this, w, cx| {
                if this.serial != serial {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        for path in paths {
                            if let Ok(path) = path.into_os_string().into_string() {
                                this.select_path(path, w, cx);
                            } else {
                                this.error = "Choose a folder with a UTF-8 path.".into();
                            }
                        }
                    }
                    Ok(Err(error)) => this.error = error.to_string(),
                    _ => (),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn navigate(&mut self, path: String, cx: &mut Context<Self>) {
        self.page = Page::Folder;
        self.requested_folder = path.clone();
        self.folder = Value::Null;
        self.error.clear();
        self.pending.retain(|_, r| !matches!(r, Request::Browse));
        self.call(
            self.host.clone(),
            "mesh_directories",
            json!({"path":path}),
            Request::Browse,
            cx,
        );
    }

    fn finish(
        &mut self,
        host: String,
        harness: Value,
        session_id: Option<String>,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.pending.clear();
        self.hosts.clear();
        let mut harness = harness;
        if session_id.is_none()
            && let Choice::Profile(i) = self.selection
        {
            harness["launchOptions"] = json!(self.profiles[i].options);
        }
        cx.emit(WorkspaceEvent::Open {
            host,
            harness,
            session_id,
            title,
        });
    }

    pub(super) fn new_environment(&mut self, cx: &mut Context<Self>) {
        self.start(Page::Transfer, cx);
    }

    pub(super) fn browse_sessions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.start(Page::Sessions, cx);
        if self.page == Page::Sessions {
            self.session_index = 0;
            self.session_scroll = ScrollHandle::new();
            self.session_filter.update(cx, |input, cx| {
                input.set_placeholder("Filter 0 sessions", w, cx);
                input.set_value("", w, cx);
                input.focus(w, cx);
            });
        }
        cx.notify();
    }

    fn start(&mut self, page: Page, cx: &mut Context<Self>) {
        self.error.clear();
        match self.harness(cx) {
            Err(error) => self.error = error,
            Ok(harness) => match page {
                Page::Sessions => {
                    self.page = page;
                    self.sessions.clear();
                    let args = json!({"executable":harness["executable"],"args":harness["args"],"cwd":harness["cwd"]});
                    self.call(
                        self.host.clone(),
                        "acp_list_sessions",
                        args,
                        Request::Sessions(harness),
                        cx,
                    );
                }
                Page::Transfer => {
                    if harness["additionalDirectories"]
                        .as_array()
                        .is_some_and(|dirs| !dirs.is_empty())
                    {
                        self.error =
                            "Remove additional directories before changing machines.".into();
                    } else if registered(&harness).is_none() {
                        self.error = "Choose a registered harness before changing machines.".into();
                    } else {
                        self.page = page;
                        self.listed = harness;
                    }
                }
                _ => self.finish(self.host.clone(), harness, None, "New session".into(), cx),
            },
        }
        cx.notify();
    }

    pub(super) fn prepare_prompt(
        &mut self,
        id: Uuid,
        source: String,
        harness: Value,
        destination: String,
        cx: &mut Context<Self>,
    ) {
        self.cancel(cx);
        self.inline = Some(id);
        self.host = source;
        self.listed = harness;
        self.transfer(destination, cx);
    }

    fn transfer(&mut self, destination: String, cx: &mut Context<Self>) {
        let Some(preset) = registered(&self.listed) else {
            return;
        };
        let transfer = Transfer {
            session_host: destination.clone(),
            destination,
            preset,
            path: self.listed["cwd"].as_str().unwrap_or_default().into(),
            id: uuid::Uuid::new_v4().to_string(),
        };
        self.page = Page::Preparing;
        self.error.clear();
        self.progress = "Checking machines…".into();
        self.call(
            String::new(),
            "mesh_status",
            json!({}),
            Request::Status(transfer),
            cx,
        );
    }

    fn poll(&self, cx: &mut Context<Self>) {
        let token = self.serial;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        let Some(Request::Prepare(job, _)) = this.pending.get(&token) else {
                            return false;
                        };
                        if !this
                            .pending
                            .values()
                            .any(|r| matches!(r, Request::Progress))
                        {
                            this.call(
                                job.destination.clone(),
                                "workspace_progress",
                                json!({"id":job.id}),
                                Request::Progress,
                                cx,
                            );
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn cancel(&mut self, cx: &mut Context<Self>) {
        self.inline = None;
        self.serial += 1;
        for (_, request) in self.pending.drain() {
            if let Request::Prepare(job, _) = request {
                cx.emit(WorkspaceEvent::Call {
                    token: self.serial,
                    host: job.destination,
                    command: "workspace_cancel".into(),
                    args: json!({"id":job.id}),
                });
            }
        }
    }

    pub(super) fn result(
        &mut self,
        token: u64,
        result: Result<Value, String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.pending.remove(&token) else {
            return;
        };
        if matches!(request, Request::Progress) {
            if let Ok(Value::String(progress)) = result
                && self.page == Page::Preparing
            {
                self.progress = progress;
                cx.notify();
            }
            return;
        }
        if matches!(request, Request::Discover) && self.selection == Choice::Auto && result.is_err()
        {
            self.selection = Choice::Custom;
        }
        let listing = matches!(request, Request::Sessions(_));
        let preparing = matches!(
            request,
            Request::Status(_) | Request::Destination(..) | Request::Prepare(..)
        );
        if let Err(error) = result.and_then(|value| self.receive(request, value, cx)) {
            if preparing {
                if let Some(id) = self.inline.take() {
                    self.pending.clear();
                    cx.emit(WorkspaceEvent::Prepared(id, Err(error)));
                    return;
                }
                self.page = Page::Transfer;
                self.pending.retain(|_, r| !matches!(r, Request::Progress));
            }
            self.error = error;
        } else if listing {
            self.session_filter.update(cx, |input, cx| {
                input.set_placeholder(format!("Filter {} sessions", self.sessions.len()), w, cx)
            });
        }
        cx.notify();
    }

    fn receive(
        &mut self,
        request: Request,
        value: Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match request {
            Request::Discover => {
                self.paths = value;
                if self.selection == Choice::Auto {
                    self.selection = self.default_choice();
                }
            }
            Request::Browse => self.folder = value,
            Request::Sessions(harness) => {
                self.sessions = listed_sessions(value, &harness["cwd"])?;
                self.listed = harness;
            }
            Request::Status(mut job) => {
                let (source, destination) =
                    transfer_addresses(&self.host, &job.session_host, &value)?;
                job.destination = destination;
                self.progress = format!("Checking {}…", PRESETS[job.preset].name);
                self.call(
                    job.destination.clone(),
                    "discover_harnesses",
                    discovery_args(),
                    Request::Destination(job, source),
                    cx,
                );
            }
            Request::Destination(job, source) => {
                let preset = &PRESETS[job.preset];
                let executable = preset
                    .executable(&value)
                    .map_err(|e| format!("{} on {}: {e}", preset.name, job.destination))?
                    .to_string();
                self.progress = "Checking workspace…".into();
                self.call(
                    job.destination.clone(),
                    "workspace_prepare",
                    json!({"id":job.id,"host":source,"path":job.path}),
                    Request::Prepare(job, executable),
                    cx,
                );
                self.poll(cx);
            }
            Request::Prepare(job, executable) => {
                let harness = environment(&PRESETS[job.preset], &executable, &value)?;
                if let Some(id) = self.inline.take() {
                    self.pending.clear();
                    cx.emit(WorkspaceEvent::Prepared(id, Ok(harness)));
                } else {
                    self.finish(job.session_host, harness, None, "New session".into(), cx);
                }
            }
            Request::Progress => (),
        }
        Ok(())
    }
}

fn button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    active: bool,
    cx: &Context<Workspace>,
    action: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Stateful<Div> {
    let id = id.into();
    let id_is_primary = id == ElementId::from("start");
    let quiet = id == ElementId::from("cancel") || id == ElementId::from("refresh");
    row()
        .id(id)
        .min_h(px(if cfg!(mobile) { 44. } else { 32. }))
        .px(px(10.))
        .border_1()
        .border_color(rgb(if active { AMBER } else { EDGE }))
        .bg(rgb(BG))
        .text_color(rgb(if active { AMBER } else { TX }))
        .cursor_pointer()
        .when(id_is_primary, |s| s.hover(|b| b.bg(rgb(AMBER))))
        .when(quiet, |s| s.hover(|s| s.text_color(rgb(TX))))
        .when(!id_is_primary && !quiet, |s| s.hover(|b| b.bg(rgb(EDGE))))
        .child(text.into())
        .on_click(cx.listener(move |this, _, w, cx| {
            action(this, w, cx);
            cx.notify();
        }))
}
fn field(input: &Entity<InputState>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .border_b_1()
        .border_color(rgb(EDGE))
        .h(px(33.))
        .flex()
        .items_center()
        .child(
            Input::new(input)
                .xsmall()
                .bordered(false)
                .p_0()
                .h(px(16.))
                .appearance(false)
                .font_family(MONO)
                .text_size(px(13.)),
        )
}
fn radio(selected: bool) -> Div {
    row()
        .flex_none()
        .size(px(14.))
        .rounded_full()
        .border_1()
        .border_color(rgb(if selected { AMBER } else { MUTED }))
        .justify_center()
        .when(selected, |s| {
            s.bg(rgb(AMBER))
                .child(div().size(px(4.)).rounded_full().bg(rgb(BG)))
        })
}

fn profile_info(profile: &preferences::Profile, unavailable: bool) -> (String, String) {
    let harness = harness_name(&profile.harness);
    let model = profile
        .options
        .iter()
        .position(|o| o["category"].as_str().or_else(|| o["configId"].as_str()) == Some("model"));
    let mut details = profile
        .options
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != model)
        .map(|(_, o)| {
            let label = o["label"].as_str().unwrap_or_default();
            if o["type"] == "boolean" {
                format!("{}: {label}", o["name"].as_str().unwrap_or_default())
            } else {
                label.to_owned()
            }
        });
    let summary = model
        .and_then(|i| profile.options[i]["label"].as_str())
        .map(str::to_owned)
        .or_else(|| details.next())
        .unwrap_or_else(|| harness.to_owned());
    let meta = if unavailable {
        format!("{harness} unavailable")
    } else {
        std::iter::once(harness.to_owned())
            .chain(details.take(2))
            .collect::<Vec<_>>()
            .join(" · ")
    };
    (summary, meta)
}

fn choice(
    id: impl Into<ElementId>,
    name: String,
    selected: bool,
    available: bool,
    cx: &Context<Workspace>,
    select: impl Fn(&mut Workspace) + 'static,
) -> Stateful<Div> {
    row()
        .id(id)
        .flex_none()
        .px(px(12.))
        .py(px(9.))
        .gap(px(9.))
        .border_1()
        .border_color(rgb(if selected { AMBER } else { EDGE }))
        .when(selected, |s| s.bg(rgb(AMBER).opacity(0.05)))
        .child(radio(selected))
        .child(name)
        .when(!available, |s| s.opacity(0.45))
        .when(available, |s| {
            s.cursor_pointer()
                .hover(|b| b.bg(rgb(HOVER)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    select(this);
                    cx.notify();
                }))
        })
}
fn caption(text: &'static str) -> Div {
    sidebar::heading(&text.to_uppercase())
        .line_height(px(16.))
        .text_color(rgb(DIM))
}
fn note(text: impl Into<SharedString>) -> Div {
    mono().text_color(rgb(MUTED)).child(text.into())
}
fn group() -> Div {
    row().flex_wrap().gap(px(6.))
}

impl Workspace {
    fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        let id = &PRESETS[index].id;
        if !self.enabled.remove(id) {
            self.enabled.insert(id.clone());
        } else if self.selection == Choice::Preset(index) {
            self.selection = self.default_choice();
        }
        let result = (|| -> Result<(), String> {
            let root = storage_root()?;
            std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
            std::fs::write(root.join(VISIBILITY_FILE), json!(self.enabled).to_string())
                .map_err(|e| e.to_string())
        })();
        if let Err(error) = result {
            cx.emit(WorkspaceEvent::Error(format!(
                "Could not save harness preferences: {error}"
            )));
        }
    }

    fn rail_arrows(&self, index: usize, cx: &Context<Self>) -> Option<Div> {
        let handle = &self.rails[index];
        let max = handle.max_offset().x;
        if max <= px(1.) {
            return None;
        }
        let pos = -handle.offset().x;
        let arrow = |forward: bool| {
            let enabled = if forward {
                pos < max - px(1.)
            } else {
                pos > px(1.)
            };
            button(
                (if forward { "next" } else { "previous" }, index),
                if forward { "→" } else { "←" },
                false,
                cx,
                move |this, _, _| {
                    let scroll = &this.rails[index];
                    let mut offset = scroll.offset();
                    let amount = scroll.bounds().size.width * 0.8;
                    offset.x = (offset.x + if forward { -amount } else { amount })
                        .clamp(-scroll.max_offset().x, px(0.));
                    scroll.set_offset(offset);
                },
            )
            .when(!enabled, |b| b.opacity(0.4).cursor_default())
        };
        Some(row().gap(px(4.)).child(arrow(false)).child(arrow(true)))
    }
    fn rail(&self, index: usize, content: Stateful<Div>) -> Stateful<Div> {
        content
            .min_w_0()
            .w_full()
            .gap(px(8.))
            .overflow_x_scroll()
            .track_scroll(&self.rails[index])
    }
    fn profile_rail(&self, width: f32, cx: &Context<Self>) -> Div {
        let manage = button(
            "manage-profiles",
            "Manage profiles…",
            false,
            cx,
            |this, w, cx| {
                w.blur(cx);
                this.edits = this
                    .profiles
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let input = cx.new(|cx| InputState::new(w, cx));
                        set(&input, p.name.clone(), w, cx);
                        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                            if this.page == Page::Profiles
                                && matches!(event, InputEvent::PressEnter { .. })
                            {
                                this.save_profiles(cx);
                            }
                        })
                        .detach();
                        (i, input)
                    })
                    .collect();
                this.error.clear();
                this.page = Page::Profiles;
            },
        );
        let choices = row()
            .id("profile-rail")
            .children(self.profiles.iter().enumerate().map(|(i, p)| {
                let selected = self.selection == Choice::Profile(i);
                let unavailable =
                    !self.paths.is_null() && profile_launch(&p.harness, &self.paths, ".").is_err();
                let (summary, meta) = profile_info(p, unavailable);
                let title = format!("{} · {summary} · {meta}", p.name);
                row()
                    .id(("profile", i))
                    .flex_none()
                    .w(px(222f32.min(width * 0.75)))
                    .h(px(94.))
                    .items_start()
                    .p(px(13.))
                    .gap(px(9.))
                    .border_1()
                    .border_color(rgb(if selected { AMBER } else { EDGE }))
                    .when(selected, |s| s.bg(rgb(AMBER).opacity(0.05)))
                    .when(cfg!(desktop), |s| {
                        s.tooltip(move |w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(title.clone()).build(w, cx)
                        })
                    })
                    .child(radio(selected).mt(px(4.)))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(15.))
                                    .line_height(px(24.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(p.name.clone()),
                            )
                            .child(div().truncate().line_height(px(20.)).child(summary))
                            .child(
                                note(meta)
                                    .truncate()
                                    .text_size(px(11.))
                                    .line_height(px(14.)),
                            ),
                    )
                    .when(
                        !unavailable
                            && (!self.paths.is_null() || !p.harness["harnessId"].is_string()),
                        |s| {
                            s.cursor_pointer()
                                .hover(|s| s.bg(rgb(HOVER)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selection = Choice::Profile(i);
                                    cx.notify();
                                }))
                        },
                    )
            }));
        col()
            .mt(px(18.))
            .gap(px(10.))
            .child(
                row().justify_between().child(caption("Profiles")).child(
                    group()
                        .child(
                            manage
                                .when(width <= 540., |el| el.px(px(5.)))
                                .min_h(px(if cfg!(mobile) { 44. } else { 26.5 }))
                                .text_size(px(12.))
                                .text_color(rgb(MUTED)),
                        )
                        .children(self.rail_arrows(0, cx)),
                ),
            )
            .child(self.rail(0, choices))
    }
    fn edit_profiles(&self, cx: &Context<Self>) -> Div {
        let mut body = col();
        for (i, input) in &self.edits {
            let i = *i;
            body = body.child(
                row()
                    .px(px(14.))
                    .py(px(8.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(rgb(EDGE))
                    .child(field(input))
                    .child(button(
                        ("remove-profile", i),
                        "Remove",
                        false,
                        cx,
                        move |this, _, _| this.edits.retain(|(ix, _)| *ix != i),
                    )),
            );
        }
        if self.edits.is_empty() {
            body = body.child(note("Save to remove all profiles.").p(px(14.)));
        }
        body
    }

    fn save_profiles(&mut self, cx: &mut Context<Self>) {
        let profiles: Vec<_> = self
            .edits
            .iter()
            .map(|(i, input)| {
                let mut p = self.profiles[*i].clone();
                p.name = input.read(cx).value().trim().to_string();
                p
            })
            .collect();
        match preferences::manage_profiles(&self.profiles, &profiles) {
            Err(e) => self.error = e,
            Ok(()) => {
                if let Choice::Profile(i) = self.selection {
                    self.selection = self
                        .edits
                        .iter()
                        .position(|(ix, _)| *ix == i)
                        .map_or_else(|| self.default_choice(), Choice::Profile);
                }
                self.profiles = profiles;
                self.edits.clear();
                self.page = Page::Form;
                self.error.clear();
            }
        }
        cx.notify();
    }
    fn form(&self, width: f32, cx: &Context<Self>) -> Div {
        let mut body = col()
            .w_full()
            .gap(px(10.))
            .child(caption("Workspace"))
            .child(
                row()
                    .items_end()
                    .gap(px(16.))
                    .child(field(&self.cwd))
                    .child(
                        button(
                            "workspace-browse",
                            if self.host.is_empty() {
                                "Choose…"
                            } else {
                                "Browse…"
                            },
                            false,
                            cx,
                            Self::browse,
                        )
                        .px(px(12.))
                        .text_color(rgb(MUTED)),
                    ),
            )
            .when(!self.recent.is_empty(), |form| {
                form.child(
                    group()
                        .mt(px(2.))
                        .children(self.recent.iter().enumerate().map(|(i, path)| {
                            let name = path
                                .rsplit(['/', '\\'])
                                .find(|p| !p.is_empty())
                                .unwrap_or(path)
                                .to_owned();
                            button(("recent", i), name, false, cx, move |this, w, cx| {
                                this.select_path(this.recent[i].clone(), w, cx)
                            })
                            .font_family(MONO)
                            .text_size(px(11.5))
                            .min_h(px(if cfg!(mobile) { 44. } else { 22. }))
                            .line_height(px(14.))
                            .text_color(rgb(MUTED))
                            .when(self.cwd.read(cx).value().as_str() == path, |b| {
                                b.border_color(rgb(MUTED)).text_color(rgb(TX))
                            })
                        })),
                )
            })
            .when(!self.profiles.is_empty(), |s| {
                s.child(self.profile_rail(width, cx))
            })
            .child(
                row()
                    .mt(px(18.))
                    .justify_between()
                    .flex_wrap()
                    .child(caption("Harness"))
                    .child(
                        group()
                            .child(
                                button("refresh", "Refresh", false, cx, |this, _, cx| {
                                    this.error.clear();
                                    this.discover(cx);
                                })
                                .border_0()
                                .px(px(2.))
                                .font_family(MONO)
                                .text_size(px(11.))
                                .when(width <= 540., |el| el.px(px(5.)))
                                .min_h(px(if cfg!(mobile) { 44. } else { 26.5 }))
                                .text_color(rgb(MUTED)),
                            )
                            .child(
                                button(
                                    "manage",
                                    "Manage harnesses…",
                                    false,
                                    cx,
                                    |this, w, cx| {
                                        w.blur(cx);
                                        this.error.clear();
                                        this.page = Page::Manage
                                    },
                                )
                                .when(width <= 540., |el| el.px(px(5.)))
                                .min_h(px(if cfg!(mobile) { 44. } else { 26.5 }))
                                .text_size(px(12.))
                                .text_color(rgb(MUTED)),
                            )
                            .children(self.rail_arrows(1, cx)),
                    ),
            );
        let mut choices = row().id("harness-rail");
        let current = registered(&self.template);
        for i in self.preset_order() {
            let preset = &PRESETS[i];
            let reuse = self.selection == Choice::Template && current == Some(i);
            if self.enabled.contains(&preset.id) || reuse {
                let available = reuse || preset.executable(&self.paths).is_ok();
                let selected = reuse || self.selection == Choice::Preset(i);
                choices = choices.child(choice(
                    ("choice", i),
                    preset.name.clone(),
                    selected,
                    available,
                    cx,
                    move |this| this.selection = Choice::Preset(i),
                ));
            }
        }
        let custom = self.selection == Choice::Custom
            || (self.selection == Choice::Template && current.is_none());
        body = body.child(self.rail(
            1,
            choices.child(choice(
                "custom",
                "Other ACP harness".into(),
                custom,
                true,
                cx,
                |this| this.selection = Choice::Custom,
            )),
        ));
        if self
            .pending
            .values()
            .any(|r| matches!(r, Request::Discover))
        {
            body = body.child(note("Checking installed harnesses…"));
        }
        body = body
            .child(caption("Additional directories").mt(px(18.)))
            .child(
                div().relative().border_b_1().border_color(rgb(EDGE)).py(px(8.))
                    .child(div().mx(px(-4.)).child(Textarea::new(&self.extra)
                        .xsmall().appearance(false).bordered(false).p_0()
                        .font_family(MONO).text_size(px(13.)).line_height(px(16.))
                        .when(cfg!(desktop), |el|el.h(self.extra_height))))
                    .when(cfg!(desktop), |s| s.child(div().absolute().right_0().bottom_0().size(px(16.))
                        .cursor(CursorStyle::ResizeUpDown).child(svg().size(px(16.)).text_color(rgb(MUTED)).data(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M3 12L12 3 M8 12L12 8" stroke="black" stroke-width="1.3"/></svg>"#.as_slice()))
                        .on_mouse_down(MouseButton::Left,cx.listener(|this,e:&MouseDownEvent,_,cx|{
                            this.resize_origin=Some((e.position.y,this.extra_height)); cx.stop_propagation();
                        }))))
            );
        match self.selection {
            Choice::Custom => body
                .child(row().child(field(&self.executable)))
                .child(note("Arguments · JSON array of strings"))
                .child(row().child(field(&self.args))),
            _ => body,
        }
    }

    fn preset_order(&self) -> Vec<usize> {
        let mut indices: Vec<_> = (0..PRESETS.len()).collect();
        indices.sort_by_key(|&i| PRESETS[i].executable(&self.paths).is_err());
        indices
    }

    fn manage(&self, cx: &Context<Self>) -> Div {
        let checking = self
            .pending
            .values()
            .any(|r| matches!(r, Request::Discover));
        col().children(self.preset_order().into_iter().map(|i| {
            let p = &PRESETS[i];
            let enabled = self.enabled.contains(&p.id);
            let detail = if checking {
                "Checking…".into()
            } else if self.paths.is_null() {
                "Check failed".into()
            } else {
                p.executable(&self.paths)
                    .map(String::from)
                    .unwrap_or_else(|error| error)
            };
            row()
                .id(("toggle", i))
                .gap(px(12.))
                .px(px(12.))
                .py(px(9.))
                .min_h(px(44.))
                .border_t_1()
                .border_color(rgb(EDGE))
                .cursor_pointer()
                .hover(|el| el.bg(rgb(HOVER)))
                .child(
                    row()
                        .flex_none()
                        .justify_center()
                        .size(px(14.))
                        .border_1()
                        .border_color(rgb(MUTED))
                        .when(enabled, |el| {
                            el.bg(rgb(AMBER))
                                .border_color(rgb(AMBER))
                                .child(icon("check", 12., BG))
                        }),
                )
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .flex_wrap()
                        .justify_between()
                        .gap_x(px(12.))
                        .child(div().font_weight(FontWeight::MEDIUM).child(p.name.clone()))
                        .child(note(detail).text_size(px(12.))),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle(i, cx);
                    cx.notify();
                }))
        }))
    }

    fn dismiss_dialog(&mut self, cx: &mut Context<Self>) {
        self.pending
            .retain(|_, req| !matches!(req, Request::Browse));
        self.edits.clear();
        self.page = Page::Form;
        self.error.clear();
        cx.notify();
    }

    fn harness_dialog(&self, width: f32, height: f32, cx: &Context<Self>) -> Div {
        let profiles = self.page == Page::Profiles;
        let (title, description, body) = if profiles {
            (
                "Manage profiles",
                "Rename or remove profiles. Changes do not affect existing sessions.",
                self.edit_profiles(cx),
            )
        } else {
            (
                "Show in harness picker",
                "Install missing commands on your PATH, then refresh the picker.",
                self.manage(cx),
            )
        };
        let toolbar = row()
            .flex_none()
            .px(px(14.))
            .pt(px(14.))
            .pb(px(10.))
            .gap(px(14.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                button(
                    "dismiss-picker",
                    if profiles { "Cancel" } else { "Done" },
                    false,
                    cx,
                    |this, w, cx| {
                        w.blur(cx);
                        this.dismiss_dialog(cx)
                    },
                )
                .text_size(px(12.)),
            )
            .when(profiles, |el| {
                el.child(
                    button("save-profiles", "Save", true, cx, |this, w, cx| {
                        this.save_profiles(cx);
                        if this.page == Page::Form {
                            w.blur(cx);
                        }
                    })
                    .text_size(px(12.)),
                )
            });
        col()
            .w(px((width - 48.).clamp(1., 540.)))
            .max_w_full()
            .max_h_full()
            .overflow_hidden()
            .child(toolbar)
            .child(note(description).text_size(px(12.)).px(px(14.)).pb(px(12.)))
            .when(!self.error.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(14.))
                        .pb(px(10.))
                        .text_color(rgb(RED))
                        .child(self.error.clone()),
                )
            })
            .child(
                div()
                    .id(("harness-list", self.page as usize))
                    .max_h(px(height * 0.56))
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
    }

    fn folders(&self, cx: &Context<Self>) -> Div {
        let Some(path) = self.folder["path"].as_str() else {
            return if self.error.is_empty() {
                note("Loading folders…").p(px(14.))
            } else {
                div()
                    .text_color(rgb(RED))
                    .p(px(14.))
                    .child(self.error.clone())
            };
        };
        let (parent, prefix) = split_path(path);
        let directories = self.folder["directories"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let entry = |id: ElementId, name: String, next: String, is_parent: bool| {
            row()
                .id(id)
                .min_h(px(44.))
                .px(px(12.))
                .gap(px(8.))
                .border_b_1()
                .border_color(rgb(LINE))
                .cursor_pointer()
                .hover(|el| el.bg(rgb(HOVER)))
                .child(icon(if is_parent { "up" } else { "folder" }, 16., MUTED))
                .child(div().flex_1().min_w_0().child(name))
                .when(!is_parent, |el| el.child(icon("chevron", 16., MUTED)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.navigate(next.clone(), cx);
                    cx.notify();
                }))
        };
        col()
            .when(path != parent, |el| {
                el.child(entry(
                    "parent".into(),
                    "Parent folder".into(),
                    parent.to_owned(),
                    true,
                ))
            })
            .children(
                directories
                    .iter()
                    .filter_map(Value::as_str)
                    .enumerate()
                    .map(|(i, name)| {
                        entry(
                            ("folder", i).into(),
                            name.to_owned(),
                            format!("{prefix}{name}"),
                            false,
                        )
                    }),
            )
            .when(directories.is_empty(), |el| {
                el.child(note("No subfolders").p(px(14.)))
            })
    }

    fn folder_dialog(&self, width: f32, height: f32, cx: &Context<Self>) -> Div {
        let current = self.folder["path"].as_str().filter(|path| !path.is_empty());
        let path = current.unwrap_or(if self.requested_folder.is_empty() {
            "Home"
        } else {
            &self.requested_folder
        });
        let home_enabled = !self.requested_folder.is_empty();
        col()
            .w(px((width - 24.).clamp(1., 460.)))
            .h(px((height * 0.80).min(540.)))
            .max_w_full()
            .max_h_full()
            .overflow_hidden()
            .child(
                row()
                    .flex_none()
                    .justify_between()
                    .px(px(14.))
                    .py(px(10.))
                    .child("Remote workspace")
                    .child(
                        button("dismiss-folder", "Cancel", false, cx, |this, _, cx| {
                            this.dismiss_dialog(cx)
                        })
                        .min_h(px(44.)),
                    ),
            )
            .child(
                mono()
                    .id("folder-path")
                    .max_h(px(height * 0.12))
                    .overflow_y_scroll()
                    .px(px(14.))
                    .pb(px(12.))
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(rgb(MUTED))
                    .child(path.to_owned()),
            )
            .child(
                div()
                    .id(SharedString::from(format!("folders:{path}")))
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .bg(rgb(BG))
                    .border_y_1()
                    .border_color(rgb(EDGE))
                    .child(self.folders(cx)),
            )
            .child(
                row()
                    .flex_none()
                    .justify_between()
                    .px(px(14.))
                    .py(px(10.))
                    .child(
                        button("home", "Home", false, cx, move |this, _, cx| {
                            if home_enabled {
                                this.navigate(String::new(), cx);
                            }
                        })
                        .min_h(px(44.))
                        .when(!home_enabled, |s| s.opacity(0.45).cursor_default()),
                    )
                    .child(
                        button("select", "Use folder", true, cx, |this, w, cx| {
                            if let Some(path) =
                                this.folder["path"].as_str().filter(|path| !path.is_empty())
                            {
                                this.select_path(path.to_owned(), w, cx);
                            }
                        })
                        .min_h(px(44.))
                        .when(current.is_none(), |s| s.opacity(0.45).cursor_default()),
                    ),
            )
    }

    fn filtered_sessions(&self, cx: &App) -> Vec<usize> {
        let query = self.session_filter.read(cx).value().trim().to_lowercase();
        let harness = harness_name(&self.listed);
        self.sessions
            .iter()
            .enumerate()
            .filter(|(_, session)| {
                if query.is_empty() {
                    return true;
                }
                let id = session["sessionId"].as_str().unwrap_or_default();
                let title = session["title"].as_str().unwrap_or_default();
                format!("{harness} {title} {id}")
                    .to_lowercase()
                    .contains(&query)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn resume_listed(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(i) else {
            return;
        };
        self.finish(
            self.host.clone(),
            self.listed.clone(),
            session["sessionId"].as_str().map(str::to_owned),
            session["title"].as_str().unwrap_or_default().to_owned(),
            cx,
        );
    }

    fn session_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.session_filter.read(cx).is_composing() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if !matches!(key, "up" | "down" | "enter") {
            return;
        }
        let shown = self.filtered_sessions(cx);
        if key == "enter" {
            if let Some(&i) = shown.get(self.session_index) {
                self.resume_listed(i, cx);
            }
        } else {
            self.session_index = if key == "up" {
                self.session_index.saturating_sub(1)
            } else {
                (self.session_index + 1).min(shown.len().saturating_sub(1))
            };
            self.session_scroll.scroll_to_item(self.session_index);
            cx.notify();
        }
        w.prevent_default();
        cx.stop_propagation();
    }

    fn session_dialog(&self, width: f32, height: f32, cx: &Context<Self>) -> Div {
        let harness = harness_name(&self.listed);
        let mut rows = col()
            .id("workspace-sessions")
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.session_scroll);
        let shown = self.filtered_sessions(cx);
        for (index, &i) in shown.iter().enumerate() {
            let session = &self.sessions[i];
            let id = session["sessionId"].as_str().unwrap_or_default();
            let title = session["title"].as_str();
            let label = title
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Session {}", id.chars().take(12).collect::<String>()));
            let age = session["updatedAt"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|date| palette::age(chrono::Utc::now().timestamp() - date.timestamp()))
                .unwrap_or_default();
            rows = rows.child(
                row()
                    .id(("session", i))
                    .px(px(14.))
                    .min_h(px(if width < 1024. || cfg!(mobile) {
                        44.
                    } else {
                        34.
                    }))
                    .gap(px(16.))
                    .flex_none()
                    .cursor_pointer()
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.session_index != index {
                            this.session_index = index;
                            cx.notify();
                        }
                    }))
                    .when(self.session_index == index, |el| el.bg(rgb(HOVER)))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(
                        mono()
                            .text_color(rgb(DIM))
                            .child(format!("{harness} · {age}")),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.resume_listed(i, cx))),
            );
        }
        if !self.error.is_empty() {
            rows = rows.child(
                div()
                    .p(px(14.))
                    .text_color(rgb(RED))
                    .child(self.error.clone()),
            );
        } else if shown.is_empty() {
            rows = rows.child(
                note(
                    if self
                        .pending
                        .values()
                        .any(|r| matches!(r, Request::Sessions(_)))
                    {
                        "Loading sessions…"
                    } else {
                        "No sessions."
                    },
                )
                .p(px(14.)),
            );
        }
        let close = |_: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
            cx.emit(WorkspaceEvent::Close)
        };
        palette::backdrop(width, height)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, w, cx| close(this, w, cx)),
            )
            .child(
                palette::dialog(width, height)
                    .id("browse-sessions")
                    .capture_key_down(cx.listener(Self::session_key))
                    .text_size(px(13.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        row()
                            .flex_none()
                            .h(px(36.))
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(
                                Input::new(&self.session_filter)
                                    .appearance(false)
                                    .bordered(false)
                                    .focus_bordered(false)
                                    .font_family(MONO)
                                    .text_size(px(12.5))
                                    .px(px(14.)),
                            ),
                    )
                    .child(rows)
                    .when(width < 1024., |pane| {
                        pane.child(
                            button("session-close", "Close", false, cx, close)
                                .min_h(px(44.))
                                .border_0()
                                .justify_center()
                                .flex_none(),
                        )
                    }),
            )
    }

    fn destinations(&self, cx: &Context<Self>) -> Div {
        let name = registered(&self.listed).map_or("agent", |i| PRESETS[i].name.as_str());
        col().gap(px(10.)).child(note(format!("From {}",label(&self.host)))).child(self.listed["cwd"].as_str().unwrap_or_default().to_string())
            .child(format!("Choose a destination to copy this workspace and start a new {name} session there. The source session stays on its machine."))
            .children(self.hosts.iter().enumerate().filter(|(_,host)|**host!=self.host).map(|(i,host)|button(("dest",i),format!("Copy to {}",label(host)),false,cx,move|this,_,cx|this.transfer(this.hosts[i].clone(),cx))))
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(window.viewport_size().width);
        let height = f32::from(window.viewport_size().height);
        if !matches!(self.page, Page::Transfer | Page::Preparing) {
            let overflow = self
                .rails
                .each_ref()
                .map(|rail| rail.max_offset().x > px(1.));
            let workspace = cx.weak_entity();
            window.on_next_frame(move |_, cx| {
                let _ = workspace.update(cx, |this, cx| {
                    if overflow
                        != this
                            .rails
                            .each_ref()
                            .map(|rail| rail.max_offset().x > px(1.))
                    {
                        cx.notify();
                    }
                });
            });
            let mobile = width <= 760.;
            let heading = row()
                .justify_between()
                .pt(px(if mobile { 20. } else { 64. }))
                .pb(px(if mobile { 14. } else { 24. }))
                .border_b_1()
                .border_color(rgb(LINE))
                .on_mouse_down(MouseButton::Left, |_, w, _| {
                    if cfg!(desktop) {
                        w.start_window_move()
                    }
                })
                .child(
                    div()
                        .text_size(px(if mobile { 21. } else { 24. }))
                        .font_weight(FontWeight::MEDIUM)
                        .child("Start a session"),
                )
                .when(self.closable, |head| {
                    head.child(
                        button("cancel", "Back to session", false, cx, |_, _, cx| {
                            cx.emit(WorkspaceEvent::Close)
                        })
                        .border_0()
                        .px_0()
                        .font_family(MONO)
                        .text_size(px(11.))
                        .text_color(rgb(DIM))
                        .gap(px(10.))
                        .child(div().opacity(0.65).child("esc"))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                    )
                });
            let ready = self.harness(cx).is_ok();
            let start = button("start", "Start session", true, cx, |this, _, cx| {
                if this.harness(cx).is_ok() {
                    this.start(Page::Form, cx);
                }
            })
            .justify_center()
            .gap(px(10.))
            .child(mono().opacity(0.65).child("↵"))
            .px(px(16.))
            .h(px(if mobile { 44. } else { 36. }))
            .font_weight(FontWeight::MEDIUM)
            .bg(rgb(AMBER))
            .text_color(gpui_kit::rgb(if is_light() { 0xffffff } else { 0x1a1102 }))
            .when(!ready, |b| b.opacity(0.45).cursor_default())
            .when(mobile, |b| b.w_full());
            let summary = match self.selection {
                Choice::Profile(i) => {
                    let p = &self.profiles[i];
                    Some(format!("{} · {}", p.name, harness_name(&p.harness)))
                }
                Choice::Preset(i) => Some(format!("{} · Harness defaults", PRESETS[i].name)),
                Choice::Template => registered(&self.template)
                    .map(|i| format!("{} · Harness defaults", PRESETS[i].name)),
                _ => None,
            };
            let form = col()
                .flex_none()
                .w_full()
                .max_w(px(620.))
                .gap(px(if mobile { 18. } else { 28. }))
                .pb(px(if mobile { 16. } else { 48. }))
                .child(heading)
                .child(self.form(width, cx))
                .when(self.page == Page::Form && !self.error.is_empty(), |s| {
                    s.child(div().text_color(rgb(RED)).child(self.error.clone()))
                })
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(14.))
                        .mt(px(8.))
                        .child(start)
                        .when_some(summary.filter(|_| !self.profiles.is_empty()), |s, t| {
                            s.child(note(t).text_size(px(11.)))
                        }),
                );
            let form = col().size_full().relative().child(
                col()
                    .id("start-session")
                    .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                        if let Some((origin, height)) = this.resize_origin {
                            if e.pressed_button == Some(MouseButton::Left) {
                                this.extra_height = (height + e.position.y - origin).max(px(16.));
                                cx.notify();
                            } else {
                                this.resize_origin = None;
                            }
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.resize_origin = None),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.resize_origin = None),
                    )
                    .size_full()
                    .items_center()
                    .overflow_y_scroll()
                    .px(px(if mobile { 16. } else { 32. }))
                    .text_size(px(13.))
                    .child(form),
            );
            let (dialog, shade) = match self.page {
                Page::Profiles | Page::Manage => {
                    (self.harness_dialog(width, height, cx), 0x00000059)
                }
                Page::Folder => (self.folder_dialog(width, height, cx), 0x00000073),
                Page::Sessions => {
                    let insets = window.insets().effective();
                    let available =
                        f32::from(window.viewport_size().height - insets.top - insets.bottom);
                    return form.child(self.session_dialog(width, available, cx));
                }
                _ => return form,
            };
            return form.child(
                col()
                    .absolute()
                    .inset_0()
                    .bg(rgba(shade))
                    .items_center()
                    .justify_center()
                    .occlude()
                    .child(
                        dialog
                            .bg(rgb(PANEL))
                            .border_1()
                            .border_color(rgb(EDGE))
                            .text_size(px(14.))
                            .text_color(rgb(TX))
                            .occlude(),
                    ),
            );
        }
        let (title, body) = match self.page {
            Page::Form | Page::Profiles | Page::Manage | Page::Folder | Page::Sessions => {
                unreachable!()
            }
            Page::Transfer => ("New environment", self.destinations(cx)),
            Page::Preparing => (
                "Preparing workspace",
                col().gap(px(8.)).child(self.progress.clone()),
            ),
        };
        let mut header = row()
            .h(px(54.))
            .flex_none()
            .px(px(14.))
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(EDGE))
            .child(div().flex_1().font_weight(FontWeight::MEDIUM).child(title));
        if self.page != Page::Form {
            header = header.child(button(
                "back",
                if self.page == Page::Preparing {
                    "Cancel"
                } else {
                    "Back"
                },
                false,
                cx,
                |this, _, cx| {
                    if this.page == Page::Preparing {
                        this.cancel(cx);
                    } else {
                        this.pending.retain(|_, r| matches!(r, Request::Discover));
                    }
                    this.page = Page::Form;
                    this.error.clear();
                },
            ));
        }
        header = header.child(control("x").size(px(38.)).on_click(cx.listener(
            |this, _, _, cx| {
                this.cancel(cx);
                cx.emit(WorkspaceEvent::Close);
            },
        )));
        let mut root = col()
            .w_full()
            .max_w(px(560.))
            .max_h_full()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(EDGE))
            .text_size(px(13.))
            .text_color(rgb(TX))
            .child(header)
            .child(
                col()
                    .id(("workspace-scroll", self.page as usize))
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body.p(px(16.)).flex_none()),
            );
        if !self.error.is_empty() {
            root = root.child(
                div()
                    .id("workspace-error")
                    .max_h(px(90.))
                    .overflow_y_scroll()
                    .px(px(16.))
                    .py(px(6.))
                    .text_color(rgb(RED))
                    .child(self.error.clone()),
            );
        }
        col()
            .size_full()
            .items_center()
            .when_else(
                width < 1024.,
                |el| el.justify_end(),
                |el| el.justify_center(),
            )
            .child(root)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PRESETS, custom, discovery_args, environment, from_template, listed_sessions, split_path,
        transfer_addresses,
    };
    use serde_json::json;

    #[test]
    fn existing_sessions_match_the_project_and_hide_child_threads() {
        let list = json!([
            {"sessionId":"older","cwd":"/app","updatedAt":"2026-02-01"},
            {"sessionId":"elsewhere","cwd":"/other"},
            {"sessionId":"child","_meta":{"dev.kit.subagent":true}},
            {"sessionId":"newer","cwd":"/app","updatedAt":"2026-04-01"},
            {"sessionId":""}
        ]);
        let rows = listed_sessions(list, &json!("/app")).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["sessionId"], "newer");
    }

    #[test]
    fn transfers_require_distinct_hosts_but_the_controller_may_be_a_third_device() {
        let status = json!({"hosting":"one"});
        let expected = ("one".to_owned(), "two".to_owned());
        assert_eq!(transfer_addresses("", "two", &status).unwrap(), expected);
        assert_eq!(
            transfer_addresses("one", "two", &json!({})).unwrap(),
            expected
        );
        assert_eq!(transfer_addresses("two", "", &status).unwrap().1, "one");
        assert!(transfer_addresses("", "one", &status).is_err());
        assert!(transfer_addresses("two", "", &json!({})).is_err());
    }

    #[test]
    fn discovery_handles_aliases_prerequisites_and_adapters() {
        assert_eq!(PRESETS.len(), 29);
        let names = discovery_args();
        assert!(
            names["names"]
                .as_array()
                .unwrap()
                .contains(&json!("claude"))
        );
        let claude = &PRESETS[1];
        assert!(
            claude
                .executable(&json!({"claude-agent-acp":"/adapter"}))
                .unwrap_err()
                .contains("Requires claude on PATH")
        );
        assert!(
            claude
                .executable(&json!({"claude":"/claude"}))
                .unwrap_err()
                .contains("npm install")
        );
        assert_eq!(
            PRESETS[3]
                .executable(&json!({"antigravity":"/fallback","agy":"/first"}))
                .unwrap(),
            "/first"
        );
    }
    #[test]
    fn moving_kit_templates_rebinds_only_the_project_root() {
        let template = json!({"executable":"C:\\bin\\kit.EXE","args":["acp","--root","/old","--extra","/old"],"cwd":"/old","workspaceId":"ws","environmentId":"env","parentKey":"k"});
        assert_eq!(from_template(&template, "/old")["workspaceId"], "ws");
        let moved = from_template(&template, "/new");
        assert_eq!(
            moved["args"],
            json!(["acp", "--root", "/new", "--extra", "/old"])
        );
        assert!(
            moved["workspaceId"].is_null()
                && moved["environmentId"].is_null()
                && moved["parentKey"].is_null()
        );
    }
    #[test]
    fn transfer_rebuilds_a_destination_launch() {
        let env = json!({"workspaceId":"ws","workspaceName":"Test","cwd":"/new","environmentId":"env","provider":"git"});
        let harness = environment(&PRESETS[0], "/dest/kit", &env).unwrap();
        assert_eq!(
            harness,
            json!({"harnessId":"kit","executable":"/dest/kit","args":["acp","--protocol-version","2","--root","/new"],"cwd":"/new","workspaceId":"ws","workspaceName":"Test","environmentId":"env"})
        );
        assert!(environment(&PRESETS[0], "kit", &json!({})).is_err());
    }
    #[test]
    fn launch_profiles_rediscover_presets_but_preserve_custom_commands() {
        let saved =
            json!({"harnessId":"kit","executable":"/old/kit","args":["acp","--root","/old"]});
        let result = super::profile_launch(&saved, &json!({"kit":"/new/kit"}), "/new").unwrap();
        assert_eq!(result["executable"], "/new/kit");
        assert_eq!(
            result["args"],
            json!(["acp", "--protocol-version", "2", "--root", "/new"])
        );
        assert!(super::profile_launch(&saved, &json!({}), "/new").is_err());
        let custom =
            json!({"harnessId":null,"executable":"/custom/kit","args":["acp","--root","/old"]});
        let result = super::profile_launch(&custom, &json!({}), "/new").unwrap();
        assert_eq!(result["args"], custom["args"]);
        assert_eq!(result["executable"], custom["executable"]);
    }
    #[test]
    fn only_exact_harness_matches_get_the_kit_mark() {
        assert_eq!(
            super::harness_id(&json!({"executable":"/opt/mykit"})),
            "unknown"
        );
        assert_eq!(super::harness_id(&json!({"executable":"/opt/kit"})), "kit");
        assert_eq!(
            super::harness_id(&json!({"harnessId":"antigravity"})),
            "antigravity"
        );
        assert_eq!(super::harness_id(&serde_json::Value::Null), "unknown");
    }
    #[::core::prelude::v1::test]
    fn typed_arguments_and_remote_separators() {
        assert!(custom("test", "[1]", "/").is_err());
        assert_eq!(
            custom(" test ", r#"["a b"]"#, "/").unwrap()["args"],
            json!(["a b"])
        );
        assert_eq!(split_path("/"), ("/", "/".into()));
        assert_eq!(split_path("/dev/project"), ("/dev", "/dev/project/".into()));
        assert_eq!(split_path(r"C:\data"), ("C:\\", "C:\\data\\".into()));
    }
}
