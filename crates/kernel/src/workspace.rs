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
        /// The first message of a new session. The form keeps it until then.
        task: String,
        profile: Option<String>,
    },
    /// Start on another machine. `folder` is where the form is now.
    Machine {
        host: String,
        folder: String,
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
    adapter_node: Option<String>,
    // Commands come from each vendor's own documentation. Kernel shows and
    // copies them; it never runs them.
    #[serde(default)]
    install: Install,
    sign_in: Option<String>,
    docs: Option<String>,
}

#[derive(Default, serde::Deserialize)]
struct Install {
    unix: Option<String>,
    windows: Option<String>,
}

#[derive(Debug, PartialEq)]
struct Step {
    title: String,
    command: Option<String>,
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

    /// What is left to do before this harness can start a session.
    fn setup(&self, paths: &Value, windows: bool) -> Vec<Step> {
        let found = |name: &String| paths[name].as_str().is_some_and(|s| !s.is_empty());
        let adapter = !self.binaries.iter().any(found);
        let cli = self.requires.as_ref().map_or(adapter, |name| !found(name));
        let mut steps = vec![];
        if cli {
            let command = if windows {
                &self.install.windows
            } else {
                &self.install.unix
            };
            steps.push(Step {
                title: match (command, windows) {
                    (Some(_), true) => format!("Install {} in PowerShell", self.name),
                    (Some(_), false) => format!("Install {}", self.name),
                    (None, _) => format!(
                        "Install {} so that {} is on your PATH",
                        self.name,
                        self.requires
                            .clone()
                            .unwrap_or_else(|| self.binaries.join(" or "))
                    ),
                },
                command: command.clone(),
            });
        }
        if adapter && self.requires.is_some() {
            steps.push(match &self.adapter_package {
                Some(package) => Step {
                    title: match &self.adapter_node {
                        Some(version) => {
                            format!("Install its ACP adapter (needs Node.js {version} or later)")
                        }
                        None => "Install its ACP adapter (needs Node.js)".into(),
                    },
                    command: Some(format!("npm install -g {package}")),
                },
                None => Step {
                    title: format!("Install its ACP adapter, {}", self.binaries.join(" or ")),
                    command: None,
                },
            });
        }
        steps.push(match &self.sign_in {
            Some(command) => Step {
                title: "Sign in".into(),
                command: Some(command.clone()),
            },
            None => Step {
                title: format!("Sign in using {}", self.name),
                command: None,
            },
        });
        steps
    }

    fn started(&self, paths: &Value) -> bool {
        self.binaries
            .iter()
            .chain(&self.requires)
            .any(|name| paths[name].as_str().is_some_and(|s| !s.is_empty()))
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
    let executable = executable.trim();
    if executable.is_empty() {
        return Err("Enter the command that starts your harness.".into());
    }
    if executable.starts_with('~') {
        return Err("Enter the command’s full path. ~ isn’t expanded.".into());
    }
    if !executable.contains(['/', '\\']) && executable.contains(char::is_whitespace) {
        return Err("Enter only the command here and put its arguments in the next field.".into());
    }
    Ok(json!({"cwd":cwd,"executable":executable,"args":parse_args(args)?}))
}

/// Space-separated arguments with single or double quotes, or a JSON array.
/// Backslashes are literal so Windows paths survive.
fn parse_args(text: &str) -> Result<Vec<String>, String> {
    let text = text.trim();
    if text.starts_with('[') {
        return serde_json::from_str(text).map_err(|_| {
            "That isn’t a valid JSON array of strings. Example: [\"acp\", \"--verbose\"]".into()
        });
    }
    let mut args = vec![];
    let mut current: Option<String> = None;
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                current.get_or_insert_default();
            }
            None if c.is_whitespace() => args.extend(current.take()),
            None => current.get_or_insert_default().push(c),
        }
    }
    if let Some(q) = quote {
        return Err(format!("Close the {q} quote in the arguments."));
    }
    args.extend(current);
    Ok(args)
}

fn format_args(args: &[String]) -> String {
    let text = args
        .iter()
        .map(|arg| {
            if arg.is_empty() || arg.contains(char::is_whitespace) || arg.contains('\'') {
                format!("\"{arg}\"")
            } else if arg.contains('"') {
                format!("'{arg}'")
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    // Mixed quotes and leading brackets have no plain spelling here.
    if parse_args(&text).is_ok_and(|parsed| parsed == args) {
        text
    } else {
        json!(args).to_string()
    }
}

fn absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

/// Only this machine's home folder is known, so ~ stays invalid for remote paths.
fn folder_path(text: &str, home: Option<&str>) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Choose a project folder first.".into());
    }
    let expanded = match (home, text.strip_prefix('~')) {
        (Some(home), Some(rest)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            format!("{home}{rest}")
        }
        _ => text.to_owned(),
    };
    if !absolute(&expanded) {
        return Err(format!(
            "Enter the folder’s full path, such as {}.",
            home.map_or_else(
                || "/home/me/project".into(),
                |home| format!("{home}/project")
            )
        ));
    }
    let trimmed = expanded.trim_end_matches(['/', '\\']);
    Ok(if trimmed.is_empty() || trimmed.ends_with(':') {
        expanded
    } else {
        trimmed.to_owned()
    })
}

/// Local and remote checks both report the OS error code in their message.
fn folder_error(path: &str, error: &str) -> String {
    let code = error
        .rsplit_once("os error ")
        .and_then(|(_, code)| code.trim_end_matches(')').parse::<i32>().ok());
    match code {
        Some(2 | 3) => format!("{path} doesn’t exist. Check the path or choose another folder."),
        Some(20 | 267) => format!("{path} is a file. Choose a folder."),
        Some(1 | 5 | 13) => {
            format!("Kernel can’t read {path}. Check its permissions or choose another folder.")
        }
        _ => format!("Couldn’t open {path}. {error}"),
    }
}

/// `read` also proves the folder can be listed. Background checks only stat it,
/// so typing a path never raises a system permission prompt.
fn check_folder(path: &str, read: bool) -> Result<(), String> {
    if let Some(result) = demo::folder(path) {
        return result.map_err(|error| folder_error(path, &error.to_string()));
    }
    let result = std::fs::metadata(path).and_then(|meta| {
        if !meta.is_dir() {
            return Err(std::io::Error::from_raw_os_error(if cfg!(windows) {
                267
            } else {
                20
            }));
        }
        if read {
            std::fs::read_dir(path)?;
        }
        Ok(())
    });
    result.map_err(|error| folder_error(path, &error.to_string()))
}

pub(super) fn sign_in_error(harness: &Value, host: &str, error: String) -> String {
    if !error.starts_with(kernel_core::auth::REQUIRED) {
        return error;
    }
    // Keep the agent's own words for the error's details.
    let original = error
        .find("\nAgent error:")
        .map_or("", |start| &error[start..]);
    let place = if host.is_empty() {
        "in a terminal".into()
    } else {
        format!("in a terminal on {host}")
    };
    match registered(harness).map(|i| &PRESETS[i]) {
        Some(Preset {
            name,
            sign_in: Some(command),
            ..
        }) => {
            format!(
                "{name} isn’t signed in. Run `{command}` {place}, then reconnect this session.{original}"
            )
        }
        _ => format!(
            "{} isn’t signed in. Sign in with its own command {place}, then reconnect this session.{original}",
            harness_name(harness)
        ),
    }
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
                .ok_or("Start hosting this computer in Machines first.")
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
        "This computer".into()
    } else {
        host.to_owned()
    }
}

// Remote paths use the destination's separator even when the controller runs another OS.
/// The last part of a path, which names the project in it.
fn folder_name(path: &str) -> &str {
    let mut parts = path.rsplit(['/', '\\']);
    parts.find(|part| !part.is_empty()).unwrap_or(path)
}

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
    source: String,
    /// The start form asked for the copy, and starts its task there.
    form: bool,
}

enum Request {
    Approvals,
    ApprovalOff,
    Discover,
    Browse,
    Sessions(Value),
    Status(Transfer),
    Destination(Transfer, String),
    Prepare(Transfer, String),
    Progress,
    // Checks that the folder is usable, then opens the captured launch.
    Launch(Value),
    Folder(String),
}

/// Where a task could be copied from, after another machine was chosen.
pub(super) struct Origin {
    host: String,
    machine: String,
    folder: String,
    place: Place,
}
/// Where the project is on a machine that was chosen for it. Kernel neither
/// guesses a folder nor copies one, so the user settles this.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    Undecided,
    /// In the folder that the form shows.
    There,
    Copy,
}
/// What a copy takes along, and what it does to the folder it comes from.
const COPIES: &str = "Takes the current commit with its history, your uncommitted changes and new files. \
    Files that Git ignores, such as installed dependencies, are left out. \
    A folder without Git is copied whole. \
    The original stays as it is, and the two are not kept in sync.";

/// The settings that the start form offers besides the harness's own setup.
const SETTINGS: [(&str, &str); 2] = [("model", "Model"), ("mode", "Mode")];

/// Which list of choices is open below the form's buttons.
#[derive(Clone, Copy, PartialEq)]
enum Open {
    Machine,
    Setting(usize),
}

pub(super) struct Workspace {
    host: String,
    /// Every machine that is online, with its name.
    pub(super) machines: Vec<(String, String)>,
    pub(super) origin: Option<Origin>,
    open: Option<Open>,
    // What is known about the chosen harness, and which one that is.
    start: preferences::Start,
    start_key: Option<(String, String, Choice)>,
    /// Settings changed here, by kind. None is the harness's own default.
    picks: HashMap<&'static str, Option<Value>>,
    pick_filter: Entity<InputState>,
    pick_scroll: ScrollHandle,
    /// What copy calls that machine.
    pub(super) machine: String,
    // The machine's approval rules, which also cover a session that starts here.
    approvals: Value,
    hosts: Vec<String>,
    template: Value,
    // Survives closing the form, and is cleared only once a session has it.
    task: Entity<TextareaState>,
    cwd: Entity<InputState>,
    extra: Entity<TextareaState>,
    executable: Entity<InputState>,
    args: Entity<InputState>,
    pub(super) recent: Vec<String>,
    /// Harness IDs that already have a session on this machine.
    pub(super) used: HashSet<&'static str>,
    pub(super) focus: FocusHandle,
    copied: String,
    show_extra: bool,
    // Whether the folder and the harness show all their choices or one button.
    folder_open: bool,
    harness_open: bool,
    /// The profile that started the last session on this machine.
    pub(super) last_profile: Option<String>,
    picker: u64,
    // The user changed the form. Closing it keeps those changes until it starts.
    touched: bool,
    // Set once Start was refused, to emphasize what is missing.
    refused: bool,
    // Enter was pressed without a task. It says so instead of starting.
    untasked: bool,
    folder_problem: Option<(String, String)>,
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

/// Starts the session wherever focus is in the form.
pub(super) const START: &str = if cfg!(target_vendor = "apple") {
    "cmd-enter"
} else {
    "ctrl-enter"
};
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

        let pick_filter = field("Filter");
        let executable = field("Command name or full path");
        let args = field("acp --verbose");
        let extra = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(1, 6)
                .submit_on_enter(false)
                .placeholder("One full path per line")
        });
        let task = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(3, 8)
                .submit_on_enter(cfg!(desktop))
                .placeholder("What should the agent do?")
        });
        cx.subscribe(&cwd, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.keep_folder(cx);
                this.edited(cx);
                this.watch_folder(cx);
            }
        })
        .detach();
        for input in [&executable, &args] {
            cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited(cx);
                }
            })
            .detach();
        }
        cx.subscribe(&extra, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.edited(cx);
            }
        })
        .detach();
        // Coming back from a terminal is when a missing harness or folder appears.
        cx.observe_window_activation(w, |this, w, cx| {
            if w.is_window_active()
                && this.page == Page::Form
                && this.hosts.contains(&this.host)
                && this.blocked(cx).is_some()
            {
                this.rediscover(cx);
                this.watch_folder(cx);
            }
        })
        .detach();
        cx.subscribe(&pick_filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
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
            machines: vec![],
            origin: None,
            open: None,
            start: Default::default(),
            start_key: None,
            picks: HashMap::new(),
            pick_filter,
            pick_scroll: ScrollHandle::new(),
            machine: String::new(),
            approvals: Value::Null,
            hosts: vec![],
            template: Value::Null,
            task,
            cwd,
            extra,
            executable,
            args,
            recent: vec![],
            used: HashSet::new(),
            focus: cx.focus_handle(),
            copied: String::new(),
            show_extra: false,
            folder_open: false,
            harness_open: false,
            last_profile: None,
            picker: 0,
            touched: false,
            refused: false,
            untasked: false,
            folder_problem: None,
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
        let resume = self.touched && self.host == host && self.template == harness;
        self.host = host;
        self.hosts = hosts;
        self.page = Page::Form;
        self.error.clear();
        self.sessions.clear();
        self.edits.clear();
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
        self.paths = Value::Null;
        self.approvals = Value::Null;
        self.copied.clear();
        self.refused = false;
        self.untasked = false;
        self.folder_problem = None;
        self.template = harness;
        if resume {
            if matches!(self.selection, Choice::Profile(i) if i >= self.profiles.len()) {
                self.selection = Choice::Auto;
            }
        } else {
            self.reset(w, cx);
        }
        if self.hosts.contains(&self.host) {
            self.discover(cx);
            self.watch_folder(cx);
            self.refresh_approvals(cx);
        }
        cx.notify();
    }

    /// Called while the form is on screen, because another device can change the
    /// rules and a temporary one ends by itself.
    pub(super) fn refresh_approvals(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Form
            || !self.hosts.contains(&self.host)
            || self
                .pending
                .values()
                .any(|r| matches!(r, Request::Approvals | Request::ApprovalOff))
        {
            return;
        }
        let host = self.host.clone();
        self.call(host, "acp_approvals", json!({}), Request::Approvals, cx);
    }

    fn approval_banner(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let harness = self.harness(cx).unwrap_or_default();
        let (scope, text) = settings::approval_notice(&self.approvals, &harness, &self.machine)?;
        let mut args = json!({"scope":scope,"enabled":false});
        if scope == "harness" {
            args["harnessKey"] = json!(json!([harness["executable"], harness["args"]]).to_string());
        }
        Some(
            settings::approval_banner(
                text,
                cx.listener(move |this, _, _, cx| {
                    // A poll already on its way would show the old rules again.
                    this.pending.retain(|_, r| !matches!(r, Request::Approvals));
                    let host = this.host.clone();
                    this.call(
                        host,
                        "acp_set_approval",
                        args.clone(),
                        Request::ApprovalOff,
                        cx,
                    );
                }),
            )
            .border_1(),
        )
    }

    fn reset(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.touched = false;
        self.folder_open = false;
        self.harness_open = false;
        self.start_key = None;
        if self.open != Some(Open::Machine) {
            self.open = None;
        }
        let known = self.template["executable"].is_string();
        // Start the way the last session did, unless it used another harness.
        let profile = self.profiles.iter().position(|p| {
            Some(&p.name) == self.last_profile.as_ref()
                && (!known || harness_id(&p.harness) == harness_id(&self.template))
        });
        self.selection = match profile {
            Some(i) => Choice::Profile(i),
            None if known => Choice::Template,
            None => Choice::Auto,
        };
        let directories: Vec<String> =
            serde_json::from_value(self.template["additionalDirectories"].clone())
                .unwrap_or_default();
        self.show_extra = !directories.is_empty();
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
            serde_json::from_value::<Vec<String>>(self.template["args"].clone())
                .map(|args| format_args(&args))
                .unwrap_or_default(),
            w,
            cx,
        );
        self.keep_folder(cx);
    }

    /// Fill in the form for a demo scene. No id means a custom command.
    pub(super) fn pose(&mut self, id: &str, cwd: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.selection = PRESETS
            .iter()
            .position(|p| p.id == id)
            .map_or(Choice::Custom, Choice::Preset);
        if self.selection == Choice::Custom {
            set(&self.executable, "/opt/tools/harbor-agent", w, cx);
            set(&self.args, "acp --profile \"code review\" --verbose", w, cx);
        }
        self.select_path(cwd.into(), w, cx);
    }

    /// Show every choice, for a demo scene.
    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.folder_open = true;
        self.harness_open = true;
        cx.notify();
    }

    /// Open one list of choices, for a demo scene.
    pub(super) fn open_choice(&mut self, scene: &str, cx: &mut Context<Self>) {
        match scene {
            "launch-mode" => self.open = Some(Open::Setting(1)),
            "launch-machine" => {
                self.open = Some(Open::Machine);
                self.move_to(1, cx);
            }
            _ => (),
        }
        cx.notify();
    }

    pub(super) fn task(&self, cx: &App) -> String {
        self.task.read(cx).value().to_string()
    }
    /// Put back what an earlier run left here, before anything typed since.
    pub(super) fn restore_task(&mut self, saved: String, w: &mut Window, cx: &mut Context<Self>) {
        let typed = self.task(cx);
        if saved.is_empty() {
            return;
        }
        let text = if typed.trim().is_empty() {
            saved
        } else {
            format!("{saved}\n\n{typed}")
        };
        self.set_task(&text, w, cx);
    }

    /// The task now belongs to a session.
    pub(super) fn clear_task(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.set_task("", w, cx);
    }
    pub(super) fn set_task(&mut self, text: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.task
            .update(cx, |input, cx| input.set_value(text.to_owned(), w, cx));
    }

    /// Enter starts a session from here, so focus lands where typing helps most.
    pub(super) fn focus(&self, w: &mut Window, cx: &mut Context<Self>) {
        if cfg!(desktop) && self.page == Page::Form && self.unready(cx) {
            // The harness comes first, and it is chosen rather than typed.
            self.focus.focus(w, cx);
        } else if cfg!(desktop) && self.page == Page::Form && self.cwd.read(cx).value().is_empty() {
            self.cwd.update(cx, |input, cx| input.focus(w, cx));
        } else if cfg!(desktop) && self.page == Page::Form {
            self.task.update(cx, |input, cx| input.focus(w, cx));
        } else if cfg!(desktop) {
            self.focus.focus(w, cx);
        }
    }

    /// Close a nested dialog. Returns false when there was none.
    pub(super) fn escape(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.page, Page::Manage | Page::Profiles | Page::Folder) {
            return false;
        }
        self.dismiss_dialog(cx);
        self.focus(w, cx);
        true
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.touched = true;
        self.refused = false;
        self.error.clear();
        cx.notify();
    }

    fn cwd(&self, cx: &App) -> Result<String, String> {
        let home = self
            .host
            .is_empty()
            .then(std::env::home_dir)
            .flatten()
            .and_then(|home| home.into_os_string().into_string().ok());
        folder_path(&self.cwd.read(cx).value(), home.as_deref())
    }

    /// Everything that stops a session from starting, as an instruction.
    fn blocked(&self, cx: &App) -> Option<String> {
        if let Err(reason) = self.harness(cx) {
            return Some(reason);
        }
        if self.copying().is_some() {
            return None;
        }
        let cwd = self.cwd(cx).ok()?;
        self.folder_problem
            .as_ref()
            .filter(|(path, _)| *path == cwd)
            .map(|(_, problem)| problem.clone())
    }

    fn watch_folder(&mut self, cx: &mut Context<Self>) {
        self.pending.retain(|_, r| !matches!(r, Request::Folder(_)));
        let Ok(path) = self.cwd(cx) else {
            return;
        };
        self.serial += 1;
        let token = self.serial;
        self.pending.insert(token, Request::Folder(path.clone()));
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            let current = this.update(cx, |this, cx| {
                let current = this.pending.contains_key(&token);
                if current && !host.is_empty() {
                    cx.emit(WorkspaceEvent::Call {
                        token,
                        host: host.clone(),
                        command: "mesh_directories".into(),
                        args: json!({"path":path}),
                    });
                }
                current && host.is_empty()
            });
            if current.unwrap_or(false) {
                let result = cx
                    .background_executor()
                    .spawn(async move { check_folder(&path, false) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(Request::Folder(path)) = this.pending.remove(&token) {
                        this.folder_problem = result.err().map(|problem| (path, problem));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn launch(&mut self, harness: Value, cx: &mut Context<Self>) {
        self.pending.retain(|_, r| !matches!(r, Request::Folder(_)));
        let cwd = harness["cwd"].as_str().unwrap_or_default().to_owned();
        if !self.host.is_empty() {
            self.call(
                self.host.clone(),
                "mesh_directories",
                json!({"path":cwd}),
                Request::Launch(harness),
                cx,
            );
            return;
        }
        let mut folders = vec![cwd];
        folders.extend(
            harness["additionalDirectories"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|dir| dir.as_str().map(str::to_owned)),
        );
        self.serial += 1;
        let token = self.serial;
        self.pending.insert(token, Request::Launch(harness));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    folders
                        .iter()
                        .try_for_each(|folder| check_folder(folder, true))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(Request::Launch(harness)) = this.pending.remove(&token) {
                    this.launched(harness, result, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn launched(&mut self, harness: Value, result: Result<(), String>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                let task = self.task.read(cx).value().trim().to_owned();
                self.finish(
                    self.host.clone(),
                    harness,
                    None,
                    "New session".into(),
                    task,
                    cx,
                )
            }
            Err(error) => {
                self.refused = true;
                self.error = error;
            }
        }
        cx.notify();
    }

    /// Copy the folder over first, then start the task in the copy.
    fn launch_copy(&mut self, harness: Value, cx: &mut Context<Self>) {
        let Some(origin) = &self.origin else { return };
        let source = origin.host.clone();
        self.listed = harness;
        self.transfer(source, self.host.clone(), true, cx);
    }

    fn copying(&self) -> Option<&Origin> {
        let origin = self.origin.as_ref();
        origin.filter(|origin| origin.place == Place::Copy)
    }

    /// The form names a folder on this machine, or none yet.
    fn keep_folder(&mut self, cx: &App) {
        let empty = self.cwd.read(cx).value().trim().is_empty();
        if let Some(origin) = &mut self.origin {
            origin.place = if empty {
                Place::Undecided
            } else {
                Place::There
            };
        }
    }

    fn move_to(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some((host, _)) = self.machines.get(i).filter(|(host, _)| *host != self.host) else {
            return;
        };
        let host = host.clone();
        let folder = match &self.origin {
            Some(origin) => origin.folder.clone(),
            None => self.cwd.read(cx).value().trim().to_owned(),
        };
        if self.origin.as_ref().is_some_and(|o| o.host == host) {
            self.origin = None;
        } else if let Some(origin) = &mut self.origin {
            origin.place = Place::Undecided;
        } else if absolute(&folder) {
            self.origin = Some(Origin {
                host: self.host.clone(),
                machine: self.machine_mention(&self.host),
                folder: folder.clone(),
                place: Place::Undecided,
            });
        }
        cx.emit(WorkspaceEvent::Machine { host, folder });
    }

    fn machine_title(&self, host: &str) -> String {
        self.machines
            .iter()
            .find(|(h, _)| h == host)
            .map_or_else(|| label(host), |(_, name)| name.clone())
    }

    /// The same name inside a sentence.
    fn machine_mention(&self, host: &str) -> String {
        let name = self.machine_title(host);
        if name == "This computer" {
            "this computer".into()
        } else {
            name
        }
    }

    fn profile(&self) -> Option<&preferences::Profile> {
        match self.selection {
            Choice::Profile(i) => self.profiles.get(i),
            _ => None,
        }
    }

    /// Look up what is known about the chosen harness, and what was chosen for it
    /// last time.
    fn learn(&mut self, cx: &App) {
        let cwd = self.cwd(cx).unwrap_or_default();
        let harness = self.agent(&cwd, cx).ok().or_else(|| {
            // Its settings are known even while its program is still looked up.
            self.profile().map(|p| p.harness.clone())
        });
        let Some(harness) = harness else {
            self.start = Default::default();
            self.start_key = None;
            self.picks.clear();
            return;
        };
        let name = match registered(&harness) {
            Some(i) => PRESETS[i].id.clone(),
            None => json!([harness["executable"], harness["args"]]).to_string(),
        };
        let key = (self.host.clone(), name, self.selection);
        if self.start_key.as_ref() == Some(&key) {
            return;
        }
        let network = if self.host.is_empty() {
            ""
        } else {
            &self.network
        };
        let profile = self.profile().map_or("", |p| &p.name);
        self.start = preferences::load_start(network, &self.host, &harness, profile);
        self.picks = SETTINGS
            .iter()
            .filter_map(|(kind, ..)| {
                let pick = self
                    .start
                    .picks
                    .iter()
                    .find(|o| preferences::kind(o) == *kind)?;
                Some((*kind, Some(pick.clone())))
            })
            .collect();
        self.start_key = Some(key);
    }

    /// What the session will be asked to use. None is the harness's own default.
    fn setting(&self, kind: &str) -> Option<&Value> {
        match self.picks.get(kind) {
            Some(pick) => pick.as_ref(),
            None => self
                .profile()?
                .options
                .iter()
                .find(|o| preferences::kind(o) == kind),
        }
    }

    /// Everything to set before the first message. None leaves the harness alone.
    fn launch_options(&self) -> Option<Vec<Value>> {
        let mut options = self.profile().map(|p| p.options.clone());
        for (kind, pick) in &self.picks {
            if pick.is_some() || options.is_some() {
                let options = options.get_or_insert_default();
                options.retain(|o| preferences::kind(o) != *kind);
                options.extend(pick.clone());
            }
        }
        options
    }

    fn launching(&self) -> bool {
        self.pending
            .values()
            .any(|r| matches!(r, Request::Launch(_)))
    }

    fn discovering(&self) -> bool {
        self.pending
            .values()
            .any(|r| matches!(r, Request::Discover))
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
        self.find_harnesses(discovery_args(), cx);
    }

    /// Something may have been installed since, possibly in a new PATH folder.
    fn rediscover(&mut self, cx: &mut Context<Self>) {
        let mut args = discovery_args();
        args["refresh"] = json!(true);
        self.find_harnesses(args, cx);
    }

    fn find_harnesses(&mut self, args: Value, cx: &mut Context<Self>) {
        self.pending.retain(|_, r| !matches!(r, Request::Discover));
        self.call(
            self.host.clone(),
            "discover_harnesses",
            args,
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

    fn ready(&self, index: usize) -> bool {
        PRESETS[index].executable(&self.paths).is_ok()
    }

    /// An installed harness, then one that is partly installed. Otherwise the
    /// user picks which one to set up.
    fn default_choice(&self) -> Choice {
        let enabled = |i: &usize| self.enabled.contains(&PRESETS[*i].id);
        let find = |test: &dyn Fn(&usize) -> bool| (0..PRESETS.len()).find(test);
        find(&|i| enabled(i) && self.ready(*i))
            .or_else(|| find(&|i| self.ready(*i)))
            .or_else(|| find(&|i| enabled(i) && PRESETS[*i].started(&self.paths)))
            .map_or(Choice::Auto, Choice::Preset)
    }

    /// Hidden harnesses still appear when they are the only ones that work.
    fn offered(&self) -> Vec<usize> {
        let ready_enabled =
            (0..PRESETS.len()).any(|i| self.enabled.contains(&PRESETS[i].id) && self.ready(i));
        self.preset_order()
            .into_iter()
            .filter(|&i| {
                self.enabled.contains(&PRESETS[i].id)
                    || self.selection == Choice::Preset(i)
                    || (self.selection == Choice::Template && registered(&self.template) == Some(i))
                    || (!ready_enabled && self.ready(i))
            })
            .collect()
    }

    /// Whether the form knows that no harness can run yet.
    fn unready(&self, cx: &App) -> bool {
        !self.discovering() && self.agent("", cx).is_err()
    }

    /// The chosen harness, launched in `cwd`.
    fn agent(&self, cwd: &str, cx: &App) -> Result<Value, String> {
        Ok(match self.selection {
            Choice::Auto if self.discovering() => {
                return Err("Checking installed harnesses…".into());
            }
            Choice::Auto if self.paths.is_null() => {
                return Err("Couldn’t check for harnesses. Choose Check again.".into());
            }
            Choice::Auto => return Err("Choose a harness to set up.".into()),
            Choice::Profile(i) => {
                let profile = &self.profiles[i];
                profile_launch(&profile.harness, &self.paths, cwd).map_err(|_| {
                    format!(
                        "{} isn’t installed. Choose another harness or set it up.",
                        harness_name(&profile.harness)
                    )
                })?
            }
            Choice::Template => from_template(&self.template, cwd),
            Choice::Custom => custom(
                &self.executable.read(cx).value(),
                &self.args.read(cx).value(),
                cwd,
            )?,
            Choice::Preset(i) => {
                let p = &PRESETS[i];
                if self.paths.is_null() {
                    return Err(if self.discovering() {
                        "Checking installed harnesses…"
                    } else {
                        "Couldn’t check for harnesses. Choose Check again."
                    }
                    .into());
                }
                let path = p
                    .executable(&self.paths)
                    .map_err(|_| format!("Finish setting up {}, then check again.", p.name))?;
                p.launch(path, cwd)
            }
        })
    }

    /// What to launch, or the first thing that is missing, in the order of the
    /// form on first run: the machine, the harness, then the folder.
    fn harness(&self, cx: &App) -> Result<Value, String> {
        if !self.hosts.contains(&self.host) {
            return Err("Select an online machine.".into());
        }
        let copying = self.copying();
        let folder = match &self.origin {
            Some(origin) if origin.place == Place::Copy => Ok(origin.folder.clone()),
            Some(origin) if origin.place == Place::Undecided => Err(format!(
                "Choose a folder on {}, or copy {} from {}.",
                self.machine_mention(&self.host),
                folder_name(&origin.folder),
                origin.machine
            )),
            _ => self.cwd(cx),
        };
        let mut harness = self.agent(folder.as_deref().unwrap_or_default(), cx)?;
        let cwd = folder?;
        let cwd = cwd.as_str();
        let mut dirs = Vec::new();
        for path in self.extra.read(cx).value().lines().map(str::trim) {
            if path.is_empty() {
                continue;
            }
            if !absolute(path) {
                return Err(format!(
                    "Enter a full path for the additional directory “{path}”."
                ));
            }
            if path != cwd && !dirs.iter().any(|p| p == path) {
                dirs.push(path.to_owned());
            }
        }
        if copying.is_some() {
            if !dirs.is_empty() {
                return Err("Remove the additional directories to start in a copy.".into());
            }
            if registered(&harness).is_none() {
                return Err("A custom command can’t start in a copy. Choose a harness.".into());
            }
        }
        harness["additionalDirectories"] = json!(dirs);
        Ok(harness)
    }

    fn select_path(&mut self, path: String, w: &mut Window, cx: &mut Context<Self>) {
        set(&self.cwd, path, w, cx);
        self.keep_folder(cx);
        self.page = Page::Form;
        self.edited(cx);
        self.watch_folder(cx);
        self.focus(w, cx);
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
        self.picker += 1;
        let request = self.picker;
        cx.spawn_in(w, async move |this, cx| {
            let result = picker.await;
            let _ = this.update_in(cx, |this, w, cx| {
                if this.picker != request {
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
        task: String,
        cx: &mut Context<Self>,
    ) {
        self.pending.clear();
        self.hosts.clear();
        self.touched = false;
        self.origin = None;
        let mut harness = harness;
        let mut profile = None;
        if session_id.is_none() {
            profile = self.profile().map(|p| p.name.clone());
            let network = if host.is_empty() { "" } else { &self.network };
            let picks: Vec<_> = self.picks.values().flatten().cloned().collect();
            let name = profile.as_deref().unwrap_or_default();
            preferences::save_picks(network, &host, &harness, name, &picks);
            if let Some(options) = self.launch_options() {
                harness["launchOptions"] = json!(options);
            }
        }
        cx.emit(WorkspaceEvent::Open {
            host,
            harness,
            session_id,
            title,
            task,
            profile,
        });
    }

    // Both act on the current session, not on unfinished edits to the form.
    pub(super) fn new_environment(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.reset(w, cx);
        self.picks.clear();
        self.start(Page::Transfer, cx);
    }

    pub(super) fn browse_sessions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.reset(w, cx);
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
        if self.launching() {
            return;
        }
        self.error.clear();
        match self.harness(cx) {
            Err(_) if page == Page::Form => self.refused = true,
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
                _ if self.copying().is_some() => self.launch_copy(harness, cx),
                _ => self.launch(harness, cx),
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
        self.host = source.clone();
        self.listed = harness;
        self.transfer(source, destination, false, cx);
    }

    fn transfer(
        &mut self,
        source: String,
        destination: String,
        form: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(preset) = registered(&self.listed) else {
            return;
        };
        let transfer = Transfer {
            session_host: destination.clone(),
            destination,
            preset,
            path: self.listed["cwd"].as_str().unwrap_or_default().into(),
            id: uuid::Uuid::new_v4().to_string(),
            source,
            form,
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
        self.picker += 1;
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
        let request = match request {
            Request::Approvals => {
                // Starting a session does not depend on this, so a machine that
                // cannot answer is not an error here.
                let approvals = result.unwrap_or_default();
                if self.approvals != approvals {
                    self.approvals = approvals;
                    cx.notify();
                }
                return;
            }
            Request::ApprovalOff => {
                self.error = result.err().unwrap_or_default();
                self.refresh_approvals(cx);
                cx.notify();
                return;
            }
            Request::Launch(harness) => {
                let path = harness["cwd"].as_str().unwrap_or_default();
                let result = result
                    .map(|_| ())
                    .map_err(|error| folder_error(path, &error));
                self.launched(harness, result, cx);
                return;
            }
            Request::Folder(path) => {
                self.folder_problem = result.err().map(|error| {
                    let problem = folder_error(&path, &error);
                    (path, problem)
                });
                cx.notify();
                return;
            }
            request => request,
        };
        let listing = matches!(request, Request::Sessions(_));
        let preparing = match &request {
            Request::Status(job) | Request::Destination(job, _) | Request::Prepare(job, _) => {
                Some(job.form)
            }
            _ => None,
        };
        if let Err(error) = result.and_then(|value| self.receive(request, value, cx)) {
            if let Some(form) = preparing {
                if let Some(id) = self.inline.take() {
                    self.pending.clear();
                    cx.emit(WorkspaceEvent::Prepared(id, Err(error)));
                    return;
                }
                self.page = if form { Page::Form } else { Page::Transfer };
                self.refused |= form;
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
                    transfer_addresses(&job.source, &job.session_host, &value)?;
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
                    let task = if job.form {
                        self.task(cx).trim().to_owned()
                    } else {
                        String::new()
                    };
                    self.finish(
                        job.session_host,
                        harness,
                        None,
                        "New session".into(),
                        task,
                        cx,
                    );
                }
            }
            Request::Approvals
            | Request::ApprovalOff
            | Request::Progress
            | Request::Launch(_)
            | Request::Folder(_) => (),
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
) -> ui::Control {
    ui::button(id, text, ui::Kind::Secondary)
        .bg(rgb(BG))
        .when(active, |s| {
            s.border_color(rgb(AMBER)).text_color(rgb(AMBER))
        })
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
                .text_size(scaled(13.)),
        )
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
        format!("{harness} isn’t installed")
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
    detail: Option<&'static str>,
    cx: &Context<Workspace>,
    select: impl Fn(&mut Workspace) + 'static,
) -> ui::Control {
    ui::control(id, Role::RadioButton, name.clone())
        .toggled(selected)
        .flex_none()
        .min_h(px(if cfg!(mobile) { 44. } else { 38. }))
        .px(px(12.))
        .gap(px(9.))
        .border_1()
        .border_color(rgb(if selected { AMBER } else { EDGE }))
        .when(selected, |s| s.bg(rgb(AMBER).opacity(0.05)))
        .when_some(detail, |s, detail| s.label(format!("{name}, {detail}")))
        .child(ui::radio_mark(selected))
        .child(name)
        .when_some(detail, |s, detail| {
            s.child(note(detail).text_size(scaled(11.)).text_color(rgb(MUTED)))
        })
        .hover(|b| b.bg(rgb(HOVER)))
        .on_click(cx.listener(move |this, _, _, cx| {
            select(this);
            this.edited(cx);
        }))
}
/// Why Start is unavailable. It turns into an error once Start was refused.
fn problem(text: String, refused: bool) -> Stateful<Div> {
    div()
        .id("start-problem")
        .role(Role::Status)
        .aria_label(text.clone())
        .flex_1()
        .min_w(px(220.))
        .line_height(scaled(18.))
        .text_color(rgb(if refused { RED } else { MUTED }))
        .child(text)
}
fn caption(text: &'static str) -> Div {
    sidebar::heading(&text.to_uppercase())
        .line_height(scaled(16.))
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

    fn profile_choices(&self, width: f32, cx: &Context<Self>) -> Div {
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
        let choices = group()
            .id(ui::radios("profile-choices"))
            .gap(px(8.))
            .role(Role::RadioGroup)
            .aria_label("Profile")
            .children(self.profiles.iter().enumerate().map(|(i, p)| {
                let selected = self.selection == Choice::Profile(i);
                let unavailable =
                    !self.paths.is_null() && profile_launch(&p.harness, &self.paths, ".").is_err();
                let (summary, meta) = profile_info(p, unavailable);
                let title = format!("{} · {summary} · {meta}", p.name);
                ui::control(("profile", i), Role::RadioButton, title.clone())
                    .toggled(selected)
                    .flex_1()
                    .min_w(px(160.))
                    .max_w(px(302.))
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
                    .child(ui::radio_mark(selected).mt(px(4.)))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(scaled(15.))
                                    .line_height(scaled(24.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(p.name.clone()),
                            )
                            .child(div().truncate().line_height(scaled(20.)).child(summary))
                            .child(
                                note(meta)
                                    .truncate()
                                    .text_size(scaled(11.))
                                    .line_height(scaled(14.)),
                            ),
                    )
                    .hover(|s| s.bg(rgb(HOVER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selection = Choice::Profile(i);
                        this.edited(cx);
                    }))
                    // Its words say why it can't be chosen, so they stay readable.
                    .when(unavailable, |s| {
                        s.unfaded().border_dashed().text_color(rgb(MUTED))
                    })
                    .blocked(unavailable.then(|| {
                        format!(
                            "{} isn’t installed. Set it up, then check again.",
                            harness_name(&p.harness)
                        )
                    }))
            }));
        col()
            .mt(px(10.))
            .gap(px(10.))
            .child(
                row().justify_between().child(caption("Profiles")).child(
                    manage
                        .when(width <= 540., |el| el.px(px(5.)))
                        .min_h(px(if cfg!(mobile) { 44. } else { 26.5 }))
                        .text_size(scaled(12.))
                        .text_color(rgb(MUTED)),
                ),
            )
            .child(choices)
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
    /// A command to run in a terminal. Kernel only ever copies it.
    fn command(&self, id: &'static str, command: &str, cx: &Context<Self>) -> Div {
        let copied = self.copied == command;
        let text = command.to_owned();
        row()
            .items_start()
            .gap(px(8.))
            .pl(px(10.))
            .border_1()
            .border_color(rgb(EDGE))
            .bg(rgb(PANEL))
            .child(
                mono()
                    .flex_1()
                    .min_w_0()
                    .py(px(if cfg!(mobile) { 12. } else { 7. }))
                    .text_size(scaled(12.))
                    .line_height(scaled(18.))
                    .text_color(rgb(TX))
                    .child(command.to_owned()),
            )
            .child(
                button(
                    id,
                    if copied { "Copied" } else { "Copy" },
                    false,
                    cx,
                    move |this, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        this.copied = text.clone();
                    },
                )
                .label(format!("Copy command: {command}"))
                .border_0()
                .bg(rgb(PANEL))
                .text_size(scaled(12.))
                .text_color(rgb(MUTED)),
            )
    }

    fn check_again(&self, cx: &Context<Self>) -> ui::Control {
        button(
            "check-again",
            if self.discovering() {
                "Checking…"
            } else {
                "Check again"
            },
            false,
            cx,
            |this, _, cx| {
                this.edited(cx);
                this.rediscover(cx);
                this.watch_folder(cx);
            },
        )
        .text_size(scaled(12.))
    }

    fn remote_windows(&self, cx: &App) -> bool {
        self.host.is_empty() && cfg!(windows)
            || !self.host.is_empty() && self.cwd.read(cx).value().contains('\\')
    }

    /// Setup steps for a missing harness, or a sign-in reminder before its first use.
    fn guidance(&self, cx: &Context<Self>) -> Option<Div> {
        let Choice::Preset(i) = self.selection else {
            return (self.selection == Choice::Auto && !self.discovering())
                .then(|| div().child(self.check_again(cx).w_auto()).flex());
        };
        if self.paths.is_null() {
            return (!self.discovering()).then(|| div().flex().child(self.check_again(cx)));
        }
        let preset = &PRESETS[i];
        let place = if self.host.is_empty() {
            "in a terminal".to_owned()
        } else {
            format!("in a terminal on {}", self.host)
        };
        if self.ready(i) {
            let command = preset.sign_in.as_ref()?;
            return (!self.used.contains(preset.id.as_str())).then(|| {
                col()
                    .gap(px(8.))
                    .child(
                        note(format!(
                            "First time with {}? Run this {place} to sign in.",
                            preset.name
                        ))
                        .font_family(SANS)
                        .text_size(scaled(12.5)),
                    )
                    .child(self.command("copy-sign-in", command, cx))
            });
        }
        let mut panel = col()
            .gap(px(12.))
            .p(px(14.))
            .border_1()
            .border_color(rgb(EDGE))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("Set up {}", preset.name)),
            )
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .child(format!("Run these {place}, then check again.")),
            );
        let copy = ["copy-step-1", "copy-step-2", "copy-step-3"];
        for (n, step) in preset
            .setup(&self.paths, self.remote_windows(cx))
            .into_iter()
            .enumerate()
        {
            panel = panel.child(
                col()
                    .gap(px(6.))
                    .child(format!("{}. {}", n + 1, step.title))
                    .when_some(step.command, |el, command| {
                        el.child(self.command(copy[n], &command, cx))
                    }),
            );
        }
        Some(panel.child(group().child(self.check_again(cx)).when_some(
            preset.docs.as_ref(),
            |el, url| {
                el.child(
                    button("setup-docs", "Official instructions", false, cx, {
                        let url = url.clone();
                        move |_, _, cx| {
                            if !demo::active() {
                                cx.open_url(&url)
                            }
                        }
                    })
                    .border_0()
                    .text_size(scaled(12.))
                    .text_color(rgb(MUTED))
                    .child(icon("external", 12., MUTED)),
                )
            },
        )))
    }

    fn welcome_needed(&self) -> bool {
        // Whoever brings a project from another machine knows all this.
        self.origin.is_none()
            && self.used.is_empty()
            && self.recent.is_empty()
            && self.profiles.is_empty()
    }

    /// Shown until this machine has a session, and only as long as it helps.
    fn welcome(&self) -> Option<&'static str> {
        if !self.welcome_needed() {
            return None;
        }
        let ready = (0..PRESETS.len()).any(|i| self.ready(i));
        if ready {
            Some(
                "Kernel is a window for coding agents that run on your computer. \
                 Pick the agent, called a harness, and the project folder it will work in.",
            )
        } else if self.paths.is_null() {
            None
        } else {
            Some(
                "Kernel is a window for coding agents that run on your computer, such as \
                 Claude Code or Codex. It calls them harnesses. None is ready yet, \
                 so first choose one below to set it up.",
            )
        }
    }

    /// Open a part of the form that needs an answer, and leave it open so that it
    /// does not close while the user types there.
    fn reveal_missing(&mut self, cx: &App) {
        if self.welcome_needed() {
            self.folder_open = true;
            self.harness_open = true;
        }
        self.harness_open |= self.unready(cx);
        self.folder_open |= self.origin.is_some();
        if self.copying().is_some() {
            return;
        }
        let Ok(cwd) = self.cwd(cx) else {
            self.folder_open = true;
            return;
        };
        self.folder_open |= self
            .folder_problem
            .as_ref()
            .is_some_and(|(path, _)| *path == cwd);
        self.harness_open |= !self.discovering() && self.harness(cx).is_err();
    }

    /// What will run, for the button that changes it.
    fn harness_label(&self) -> String {
        match self.selection {
            Choice::Profile(i) => {
                let p = &self.profiles[i];
                format!("{} · {}", p.name, harness_name(&p.harness))
            }
            Choice::Preset(i) => PRESETS[i].name.clone(),
            Choice::Template => harness_name(&self.template).to_owned(),
            Choice::Custom => "Custom command".into(),
            Choice::Auto if self.discovering() => "Checking harnesses…".into(),
            Choice::Auto => "Choose a harness".into(),
        }
    }

    /// The machine, model and permission mode, each with its value in full.
    fn setting_buttons(&self, cx: &Context<Self>) -> Vec<ui::Control> {
        let toggle =
            |id: &'static str, open: Open, name: &str, value: String, last: Option<&str>| {
                let shown = self.open == Some(open);
                let label = match last {
                    Some(last) => format!("{name}: {value}, last time {last}"),
                    None => format!("{name}: {value}"),
                };
                ui::control(id, Role::Button, format!("{label}. Change"))
                    .aria_expanded(shown)
                    .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 32. }))
                    .max_w_full()
                    .px(px(12.))
                    .py(px(2.))
                    // A value without room beside the name goes below it whole.
                    .flex_wrap()
                    .gap_x(px(6.))
                    .border_1()
                    .border_color(rgb(if shown { MUTED } else { EDGE }))
                    .hover(|s| s.bg(rgb(HOVER)).border_color(rgb(MUTED)))
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(MUTED))
                            .child(name.to_owned()),
                    )
                    .child(div().max_w_full().child(value))
                    .children(last.map(|last| {
                        div()
                            .max_w_full()
                            .text_color(rgb(MUTED))
                            .child(format!("last time {last}"))
                    }))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.open = (this.open != Some(open)).then_some(open);
                        set(&this.pick_filter, "", w, cx);
                        this.pick_scroll = ScrollHandle::new();
                        cx.notify();
                    }))
            };
        let mut buttons = Vec::new();
        // With only this computer there is nothing to tell apart.
        if self.machines.len() > 1 || !self.host.is_empty() {
            let name = self.machine_title(&self.host);
            buttons.push(toggle(
                "change-machine",
                Open::Machine,
                "Machine",
                name,
                None,
            ));
        }
        if self.start_key.is_none() {
            return buttons;
        }
        let ids = ["change-model", "change-mode"];
        for (i, (kind, name)) in SETTINGS.into_iter().enumerate() {
            let choices = self.start.choices(kind);
            let set = self.setting(kind);
            if set.is_none() && choices.is_empty() && self.start.known() {
                continue;
            }
            let value = set.map_or_else(
                || self.default_name(),
                |o| o["label"].as_str().unwrap_or_default().to_owned(),
            );
            let last = set.is_none().then(|| self.start.reported(kind)).flatten();
            buttons.push(toggle(ids[i], Open::Setting(i), name, value, last));
        }
        buttons
    }

    fn agent_name(&self) -> String {
        match self.selection {
            Choice::Profile(i) => harness_name(&self.profiles[i].harness).to_owned(),
            Choice::Custom => "The agent".into(),
            _ => self.harness_label(),
        }
    }

    fn default_name(&self) -> String {
        "Agent’s default".into()
    }

    fn open_choices(&self, cx: &Context<Self>) -> Option<Div> {
        match self.open? {
            Open::Machine => Some(self.machine_choices(cx)),
            Open::Setting(i) => Some(self.setting_choices(i, cx)),
        }
    }

    fn machine_choices(&self, cx: &Context<Self>) -> Div {
        let choices = group()
            .id(ui::radios("machine-choices"))
            .gap(px(8.))
            .role(Role::RadioGroup)
            .aria_label("Machine")
            .children(self.machines.iter().enumerate().map(|(i, (host, name))| {
                let selected = *host == self.host;
                choice(("machine", i), name.clone(), selected, None, cx, |_| ()).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.move_to(i, cx);
                        cx.notify();
                    }),
                )
            }));
        col()
            .mt(px(10.))
            .gap(px(10.))
            .child(caption("Machine"))
            .child(choices)
    }

    fn setting_choices(&self, index: usize, cx: &Context<Self>) -> Div {
        let (kind, name) = SETTINGS[index];
        let choices = self.start.choices(kind);
        if choices.is_empty() {
            let text = format!(
                "{} lists its choices once it has run on {}. Until then it uses its own default.",
                self.agent_name(),
                self.machine_mention(&self.host)
            );
            return col().mt(px(10.)).gap(px(10.)).child(caption(name)).child(
                div()
                    .line_height(scaled(19.))
                    .text_color(rgb(MUTED))
                    .child(text),
            );
        }
        let long = choices.len() > 10;
        let query = self.pick_filter.read(cx).value().trim().to_lowercase();
        let current = self.setting(kind).map(|o| &o["value"]);
        let option = |i: usize, title: String, about: String, selected: bool| {
            let label = if about.is_empty() {
                title.clone()
            } else {
                format!("{title}, {about}")
            };
            ui::control(("setting", i), Role::RadioButton, label)
                .toggled(selected)
                .flex_none()
                .items_start()
                .gap(px(9.))
                .px(px(12.))
                .py(px(if cfg!(mobile) { 12. } else { 7. }))
                .when(selected, |s| s.bg(rgb(AMBER).opacity(0.05)))
                .hover(|s| s.bg(rgb(HOVER)))
                .child(ui::radio_mark(selected).mt(px(3.)))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(div().line_height(scaled(20.)).child(title))
                        .when(!about.is_empty(), |s| {
                            s.child(
                                div()
                                    .text_size(scaled(12.))
                                    .line_height(scaled(17.))
                                    .text_color(rgb(MUTED))
                                    .child(about),
                            )
                        }),
                )
        };
        let default = match self.start.reported(kind) {
            Some(last) => format!("It was {last} last time. The agent decides."),
            None => "The agent decides, and shows it once the session is open.".into(),
        };
        let mut rows = vec![
            option(0, self.default_name(), default, current.is_none()).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.picks.insert(kind, None);
                    this.pick_scroll.scroll_to_item(0);
                    this.touched = true;
                    cx.notify();
                },
            )),
        ];
        for (provider, v) in &choices {
            let title = v["name"].as_str().unwrap_or_default().to_owned();
            let about = [*provider, v["description"].as_str().unwrap_or_default()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            if long && !format!("{title} {about}").to_lowercase().contains(&query) {
                continue;
            }
            let value = v["value"].clone();
            let place = rows.len();
            rows.push(
                option(place, title, about, current == Some(&value)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(pick) = this.start.option(kind, &value) {
                            this.picks.insert(kind, Some(pick));
                        }
                        this.pick_scroll.scroll_to_item(place);
                        this.touched = true;
                        cx.notify();
                    },
                )),
            );
        }
        col()
            .mt(px(10.))
            .gap(px(10.))
            .child(caption(name))
            .when(long, |el| el.child(row().child(field(&self.pick_filter))))
            .child(
                ui::radio_group(("setting-choices", index), name)
                    .flex()
                    .flex_col()
                    .max_h(px(264.))
                    .overflow_y_scroll()
                    .track_scroll(&self.pick_scroll)
                    .border_1()
                    .border_color(rgb(EDGE))
                    .children(rows),
            )
    }

    /// The task, then where and how it runs. A returning user sees those as
    /// buttons with the last choices. On first run nothing can start without a
    /// harness and a folder, so those are asked for first.
    fn form(&self, width: f32, cx: &Context<Self>) -> Div {
        let folder = self.cwd.read(cx).value().to_string();
        let closed = |id: &'static str, name: &'static str, icon_name, value: String| {
            ui::button(id, value.clone(), ui::Kind::Secondary)
                .label(format!("{name}: {value}. Change"))
                .aria_expanded(false)
                .flex_row_reverse()
                .max_w_full()
                .child(icon(icon_name, 14., MUTED))
        };
        let settings = group()
            .gap(px(8.))
            .when(!self.folder_open, |el| {
                let name = folder_name(&folder);
                let extra = self.extra_count(cx);
                let value = match extra {
                    0 => name.to_owned(),
                    1 => format!("{name} and 1 more folder"),
                    _ => format!("{name} and {extra} more folders"),
                };
                el.child(
                    closed("change-folder", "Project folder", "folder", value)
                        .when(cfg!(desktop), |el| {
                            let path = folder.clone();
                            el.tooltip(move |w, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(path.clone())
                                    .build(w, cx)
                            })
                        })
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.folder_open = true;
                            if cfg!(desktop) {
                                this.cwd.update(cx, |input, cx| input.focus(w, cx));
                            }
                            cx.notify();
                        })),
                )
            })
            .when(!self.harness_open, |el| {
                el.child(
                    closed("change-harness", "Harness", "sliders", self.harness_label()).on_click(
                        cx.listener(|this, _, w, cx| {
                            this.harness_open = true;
                            this.focus.focus(w, cx);
                            cx.notify();
                        }),
                    ),
                )
            })
            .children(self.setting_buttons(cx));
        let first = self.welcome_needed();
        let task = col()
            .gap(px(10.))
            .when(first, |el| el.mt(px(10.)))
            .child(caption("Task"))
            .child(
                Textarea::new(&self.task)
                    .aria_label("Task")
                    .rounded(px(0.))
                    .text_size(scaled(14.)),
            );
        col()
            .w_full()
            .gap(px(10.))
            .when_some(self.welcome(), |el, text| {
                el.child(
                    div()
                        .mb(px(14.))
                        .text_size(scaled(14.))
                        .line_height(scaled(21.))
                        .text_color(rgb(MUTED))
                        .child(text),
                )
            })
            // Both parts are open on first run.
            .when(first, |el| {
                el.child(self.harness_choices(width, cx))
                    .child(self.folder_choices(cx))
            })
            .child(task)
            .child(settings)
            .children(self.open_choices(cx))
            .when(!first && self.folder_open, |el| {
                el.child(self.folder_choices(cx))
            })
            .when(!first && self.harness_open, |el| {
                el.child(self.harness_choices(width, cx))
            })
    }

    fn folder_choices(&self, cx: &Context<Self>) -> Div {
        let Some(origin) = &self.origin else {
            return col()
                .mt(px(10.))
                .gap(px(10.))
                .child(caption("Project folder"))
                .child(self.folder_fields(cx))
                .child(self.extra_directories(cx));
        };
        let project = folder_name(&origin.folder);
        let here = self.machine_mention(&self.host);
        let option = |id: &'static str, place: Place, title: String, about: &'static str| {
            let selected = origin.place == place;
            let label = if about.is_empty() {
                title.clone()
            } else {
                format!("{title}. {about}")
            };
            ui::control(id, Role::RadioButton, label)
                .toggled(selected)
                .w_full()
                .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 32. }))
                .items_start()
                .gap(px(9.))
                .px(px(12.))
                .py(px(if cfg!(mobile) { 12. } else { 7. }))
                .hover(|s| s.bg(rgb(HOVER)))
                .child(ui::radio_mark(selected).mt(px(3.)))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().line_height(scaled(20.)).child(title))
                        .when(!about.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(scaled(12.))
                                    .line_height(scaled(17.))
                                    .text_color(rgb(MUTED))
                                    .child(about),
                            )
                        }),
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    if let Some(origin) = &mut this.origin {
                        origin.place = place;
                    }
                    if cfg!(desktop) && place == Place::There {
                        this.cwd.update(cx, |input, cx| input.focus(w, cx));
                    }
                    this.edited(cx);
                }))
        };
        let copying = origin.place == Place::Copy;
        col()
            .mt(px(10.))
            .gap(px(10.))
            .child(caption("Project folder"))
            .child(div().line_height(scaled(20.)).child(if origin.place == Place::Undecided {
                format!("{project} has no session on {here} yet, so Kernel does not know its folder there.")
            } else {
                format!("Where {project} is on {here}:")
            }))
            .child(
                ui::radio_group("project-place", "Project folder")
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(rgb(EDGE))
                    .child(option(
                        "folder-there",
                        Place::There,
                        format!("Use a folder that is already on {here}"),
                        "",
                    ))
                    .when(!copying, |el| {
                        let fields = self.folder_fields(cx);
                        el.child(fields.pl(px(35.)).pr(px(12.)).pb(px(12.)))
                    })
                    .child(
                        option(
                            "folder-copy",
                            Place::Copy,
                            format!("Copy {project} from {}", origin.machine),
                            COPIES,
                        )
                        .border_t_1()
                        .border_color(rgb(EDGE)),
                    ),
            )
            // A copy cannot take them along, so they stay visible to be removed.
            .when(!copying || self.extra_count(cx) > 0, |el| {
                el.child(self.extra_directories(cx))
            })
    }

    /// The path, with folders used before.
    fn folder_fields(&self, cx: &Context<Self>) -> Div {
        col()
            .gap(px(10.))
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
                            let name = folder_name(path).to_owned();
                            let hint = path.clone();
                            button(("recent", i), name, false, cx, move |this, w, cx| {
                                this.select_path(this.recent[i].clone(), w, cx)
                            })
                            .label(format!("Use {path}"))
                            .when(cfg!(desktop), |el| {
                                el.tooltip(move |w, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(hint.clone())
                                        .build(w, cx)
                                })
                            })
                            .font_family(MONO)
                            .text_size(scaled(11.5))
                            .min_h(px(if cfg!(mobile) { 44. } else { 22. }))
                            .line_height(scaled(14.))
                            .text_color(rgb(MUTED))
                            .when(self.cwd.read(cx).value().as_str() == path, |b| {
                                b.border_color(rgb(MUTED)).text_color(rgb(TX))
                            })
                        })),
                )
            })
    }

    fn harness_choices(&self, width: f32, cx: &Context<Self>) -> Div {
        let small = if cfg!(mobile) { 44. } else { 26.5 };
        let body = col()
            .gap(px(10.))
            .when(!self.profiles.is_empty(), |s| {
                s.child(self.profile_choices(width, cx))
            })
            .child(
                row()
                    .mt(px(10.))
                    .justify_between()
                    .flex_wrap()
                    .child(caption("Harness"))
                    .child(
                        button("manage", "Manage harnesses…", false, cx, |this, w, cx| {
                            this.focus.focus(w, cx);
                            this.error.clear();
                            this.page = Page::Manage
                        })
                        .when(width <= 540., |el| el.px(px(5.)))
                        .min_h(px(small))
                        .text_size(scaled(12.))
                        .text_color(rgb(MUTED)),
                    ),
            );
        let current = registered(&self.template);
        let mut choices = group()
            .id(ui::radios("harness-choices"))
            .gap(px(8.))
            .role(Role::RadioGroup)
            .aria_label("Harness");
        for i in self.offered() {
            let preset = &PRESETS[i];
            let reuse = self.selection == Choice::Template && current == Some(i);
            let detail = (!reuse && !self.paths.is_null() && !self.ready(i)).then(|| {
                if preset.started(&self.paths) {
                    "Finish setup"
                } else {
                    "Not installed"
                }
            });
            choices = choices.child(choice(
                ("choice", i),
                preset.name.clone(),
                reuse || self.selection == Choice::Preset(i),
                detail,
                cx,
                move |this| this.selection = Choice::Preset(i),
            ));
        }
        let custom = self.selection == Choice::Custom
            || (self.selection == Choice::Template && current.is_none());
        body.child(choices.child(choice(
            "custom",
            "Custom command".into(),
            custom,
            None,
            cx,
            |this| this.selection = Choice::Custom,
        )))
        .when(self.selection == Choice::Custom, |el| {
            el.child(self.custom_fields(cx))
        })
        .when_some(self.guidance(cx), |el, guidance| el.child(guidance))
    }

    fn custom_fields(&self, cx: &Context<Self>) -> Div {
        let text = self.args.read(cx).value();
        let (hint, color) = match parse_args(&text) {
            Err(error) => (error, RED),
            Ok(args) if args.is_empty() => (
                "Separate arguments with spaces and quote any that contain one: \
                 acp --root \"/my project\". Variables and ~ aren’t expanded."
                    .into(),
                MUTED,
            ),
            Ok(args) => (
                format!(
                    "{} {}: {}",
                    args.len(),
                    if args.len() == 1 {
                        "argument"
                    } else {
                        "arguments"
                    },
                    args.join("  ·  ")
                ),
                MUTED,
            ),
        };
        col()
            .gap(px(6.))
            .child(note("Command that starts an ACP agent over stdio").font_family(SANS))
            .child(row().child(field(&self.executable)))
            .child(note("Arguments").font_family(SANS).mt(px(8.)))
            .child(row().child(field(&self.args)))
            .child(note(hint).text_color(rgb(color)))
    }

    fn extra_count(&self, cx: &App) -> usize {
        self.extra
            .read(cx)
            .value()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count()
    }

    fn extra_directories(&self, cx: &Context<Self>) -> Div {
        let count = self.extra_count(cx);
        let open = self.show_extra;
        let toggle = button(
            "additional-directories",
            if count == 0 {
                "Additional directories".to_owned()
            } else {
                format!("Additional directories ({count})")
            },
            false,
            cx,
            |this, w, cx| {
                this.show_extra = !this.show_extra;
                if this.show_extra {
                    this.extra.update(cx, |input, cx| input.focus(w, cx));
                }
            },
        )
        .aria_expanded(open)
        .border_0()
        .px_0()
        .gap(px(6.))
        .flex_row_reverse()
        .text_color(rgb(MUTED))
        .child(icon(
            if open { "chevron-down" } else { "chevron" },
            14.,
            MUTED,
        ));
        col()
            .mt(px(10.))
            .child(row().child(toggle))
            .when(open, |el| {
                el.child(
                    note("Other folders the harness may work in, if it supports them.")
                        .font_family(SANS)
                        .mb(px(4.)),
                )
                .child(
                    div()
                        .relative()
                        .border_b_1()
                        .border_color(rgb(EDGE))
                        .py(px(8.))
                        .child(
                            div().mx(px(-4.)).child(
                                Textarea::new(&self.extra)
                                    .xsmall()
                                    .appearance(false)
                                    .bordered(false)
                                    .p_0()
                                    .font_family(MONO)
                                    .text_size(scaled(13.))
                                    .line_height(scaled(16.)),
                            ),
                        ),
                )
            })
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
            ui::control(
                ("toggle", i),
                Role::CheckBox,
                format!("{}, {detail}", p.name),
            )
            .toggled(enabled)
            .gap(px(12.))
            .px(px(12.))
            .py(px(9.))
            .min_h(px(44.))
            .border_t_1()
            .border_color(rgb(EDGE))
            .hover(|el| el.bg(rgb(HOVER)))
            .child(
                row()
                    .flex_none()
                    .justify_center()
                    .size(px(14.))
                    .border_1()
                    .border_color(rgb(MUTED))
                    .when(enabled, |el| {
                        el.bg(amber_fill())
                            .border_color(rgb(AMBER))
                            .child(icon("check", 12., ON_AMBER))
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
                    .child(note(detail).text_size(scaled(12.))),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle(i, cx);
                cx.notify();
            }))
        }))
    }

    /// Try to start. When something is missing, say so and go to it.
    fn submit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.start(Page::Form, cx);
        if self.refused && cfg!(desktop) && !self.unready(cx) && self.cwd(cx).is_err() {
            self.cwd.update(cx, |input, cx| input.focus(w, cx));
        }
    }

    /// Plain Enter starts from the form, the task and the single-line fields. A focused
    /// control keeps Enter for itself, where the secondary shortcut still starts.
    fn form_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if ui::activates(key, w)
            || key.key != "enter"
            || self.page != Page::Form
            || key.modifiers.shift
        {
            return;
        }
        let fields = [&self.cwd, &self.executable, &self.args];
        let task = self.task.read(cx);
        if task.is_composing() || fields.iter().any(|input| input.read(cx).is_composing()) {
            return;
        }
        // A phone keyboard has no other key for a new line.
        let task = cfg!(desktop) && self.task.focus_handle(cx).is_focused(w);
        let plain = !key.modifiers.modified()
            && (task
                || self.focus.is_focused(w)
                || fields
                    .iter()
                    .any(|input| input.focus_handle(cx).is_focused(w)));
        // Enter is easy to press by accident. Only Start and its shortcut begin a
        // session without a task.
        if plain && self.task.read(cx).value().trim().is_empty() && self.blocked(cx).is_none() {
            cx.stop_propagation();
            self.untasked = true;
            self.task.update(cx, |input, cx| input.focus(w, cx));
            cx.notify();
        } else if plain || key.modifiers.secondary(cx) {
            cx.stop_propagation();
            self.submit(w, cx);
        }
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
                "Choose which harnesses to offer. To set up a missing one, tick it, choose Done and select it.",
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
                        this.dismiss_dialog(cx);
                        this.focus(w, cx);
                    },
                )
                .text_size(scaled(12.)),
            )
            .when(profiles, |el| {
                el.child(
                    button("save-profiles", "Save", true, cx, |this, w, cx| {
                        this.save_profiles(cx);
                        if this.page == Page::Form {
                            this.focus(w, cx);
                        }
                    })
                    .text_size(scaled(12.)),
                )
            });
        col()
            .w(px((width - 48.).clamp(1., 540.)))
            .max_w_full()
            .max_h_full()
            .overflow_hidden()
            .child(toolbar)
            .child(
                note(description)
                    .text_size(scaled(12.))
                    .px(px(14.))
                    .pb(px(12.)),
            )
            .when(!self.error.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(14.))
                        .pb(px(10.))
                        .child(notices::Problem::new("workspace-problem", &self.error)),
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
            ui::control(id, Role::Button, name.clone())
                .min_h(px(44.))
                .px(px(12.))
                .gap(px(8.))
                .border_b_1()
                .border_color(rgb(LINE))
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
                        button("dismiss-folder", "Cancel", false, cx, |this, w, cx| {
                            this.dismiss_dialog(cx);
                            this.focus(w, cx);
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
                    .text_size(scaled(12.))
                    .line_height(scaled(18.))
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
                        .disabled(!home_enabled),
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
                        .disabled(current.is_none()),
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
            String::new(),
            cx,
        );
    }

    fn session_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if ui::activates(&event.keystroke, w) || self.session_filter.read(cx).is_composing() {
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
            .role(Role::ListBox)
            .aria_label("Sessions")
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
                    .role(Role::ListBoxOption)
                    .aria_label(format!("{label}, {harness} {age}"))
                    .aria_selected(self.session_index == index)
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
                    .child(notices::Problem::new("workspace-problem", &self.error)),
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
                    .text_size(scaled(13.))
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
                                    .text_size(scaled(12.5))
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
            .children(self.hosts.iter().enumerate().filter(|(_,host)|**host!=self.host).map(|(i,host)|button(("dest",i),format!("Copy to {}",label(host)),false,cx,move|this,_,cx|this.transfer(this.host.clone(),this.hosts[i].clone(),false,cx))))
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(window.viewport_size().width);
        let height = f32::from(window.viewport_size().height);
        if !matches!(self.page, Page::Transfer | Page::Preparing) {
            self.reveal_missing(cx);
            self.learn(cx);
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
                        .text_size(scaled(if mobile { 21. } else { 24. }))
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
                        .text_size(scaled(11.))
                        .text_color(rgb(DIM))
                        .gap(px(10.))
                        .child("esc")
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                    )
                });
            let blocked = self.blocked(cx);
            let launching = self.launching();
            let ready = blocked.is_none() && !launching;
            let empty = self.task.read(cx).value().trim().is_empty();
            let start = button(
                "start",
                if launching {
                    "Checking folder…"
                } else if empty && ready {
                    "Start without a task"
                } else if ready && self.copying().is_some() {
                    "Copy and start"
                } else {
                    "Start session"
                },
                true,
                cx,
                Self::submit,
            )
            .shortcut(shortcuts::format(START))
            .justify_center()
            .gap(px(10.))
            .when(cfg!(desktop), |b| {
                b.child(mono().child(shortcuts::format(START)))
            })
            .px(px(16.))
            .min_h(px(if mobile { 44. } else { 36. }))
            .font_weight(FontWeight::MEDIUM)
            .when(ready && !empty, |b| {
                b.bg(amber_fill())
                    .border_1()
                    .border_color(rgb(AMBER))
                    .text_color(rgb(ON_AMBER))
                    .hover(|b| b.bg(amber_fill()))
            })
            .when(!ready || empty, |b| {
                b.border_color(rgb(EDGE)).text_color(rgb(TX))
            })
            .disabled(launching)
            .when_some(blocked.clone(), |b, reason| b.blocked(Some(reason)))
            .when(mobile, |b| b.w_full());
            let refused = self.refused;
            let untasked = self.untasked && empty;
            let gutter = px(if mobile { 16. } else { 32. });
            let form = col()
                .flex_none()
                .w_full()
                .max_w(px(620.))
                .gap(px(if mobile { 18. } else { 28. }))
                .child(heading)
                .children(self.approval_banner(cx))
                .child(self.form(width, cx));
            let error =
                Some(self.error.clone()).filter(|e| self.page == Page::Form && !e.is_empty());
            // Outside the part that scrolls, so Start is always in reach.
            let actions = row()
                .flex_none()
                .w_full()
                .max_w(px(620.))
                .flex_wrap()
                .gap(px(14.))
                .child(start)
                .map(|el| match (error, blocked) {
                    (Some(error), _) => el.child(problem(error, true)),
                    (None, Some(reason)) => el.child(problem(reason, refused)),
                    (None, None) if untasked => el.child(problem(
                        "Write a task first, or start without one to attach files or use commands."
                            .into(),
                        false,
                    )),
                    (None, None) => el,
                });
            let form = col().size_full().relative().child(
                col()
                    .id("start-session")
                    .track_focus(&self.focus)
                    // The directories field takes plain Enter for new lines.
                    .capture_action(cx.listener(
                        |this, enter: &gpui_kit::component::input::Enter, w, cx| {
                            if enter.secondary && this.page == Page::Form {
                                cx.stop_propagation();
                                this.submit(w, cx);
                            }
                        },
                    ))
                    .on_key_down(cx.listener(Self::form_key))
                    .size_full()
                    .text_size(scaled(13.))
                    .child(
                        col()
                            .id("start-form")
                            .min_h_0()
                            .w_full()
                            .items_center()
                            .overflow_y_scroll()
                            .px(gutter)
                            .pb(px(20.))
                            .child(form),
                    )
                    .child(
                        col()
                            .flex_none()
                            .w_full()
                            .items_center()
                            .px(gutter)
                            .py(px(if mobile { 12. } else { 16. }))
                            .child(actions),
                    ),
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
                            .text_size(scaled(14.))
                            .text_color(rgb(TX))
                            .occlude(),
                    ),
            );
        }
        let (title, body) = match self.page {
            Page::Form | Page::Profiles | Page::Manage | Page::Folder | Page::Sessions => {
                unreachable!()
            }
            Page::Transfer => ("Copy workspace to another machine", self.destinations(cx)),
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
            .text_size(scaled(13.))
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
                    .child(notices::Problem::new("workspace-problem", &self.error)),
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
    use gpui_kit::Focusable;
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
    fn arguments_accept_spaces_quotes_and_json() {
        use super::{format_args, parse_args};
        let parse = |text: &str| parse_args(text).unwrap();
        assert!(parse("  ").is_empty());
        assert_eq!(parse("acp  --port 1"), ["acp", "--port", "1"]);
        assert_eq!(
            parse(r#"--root "/my project" --x='a "b"' ''"#),
            ["--root", "/my project", r#"--x=a "b""#, ""]
        );
        assert_eq!(parse(r"C:\new\tool"), [r"C:\new\tool"]);
        assert_eq!(parse(r#"["a b","c"]"#), ["a b", "c"]);
        assert!(parse_args("\"open").unwrap_err().contains("quote"));
        assert!(parse_args("[acp]").unwrap_err().contains("Example"));
        for args in [
            vec![],
            vec!["acp", "--root", "/my project", ""],
            vec![r#"it's "both""#, "[x"],
            vec!["[x"],
            vec![r"C:\a b\"],
        ] {
            let args: Vec<String> = args.into_iter().map(String::from).collect();
            assert_eq!(parse_args(&format_args(&args)).unwrap(), args);
        }
    }
    #[::core::prelude::v1::test]
    fn folders_are_checked_before_launch() {
        use super::{check_folder, folder_path};
        assert_eq!(folder_path(" ~/app/ ", Some("/me")).unwrap(), "/me/app");
        assert!(folder_path("~/app", None).is_err());
        assert!(folder_path("~other", Some("/me")).is_err());
        assert!(folder_path("app", Some("/me")).is_err());
        assert!(folder_path("", None).unwrap_err().contains("Choose"));
        assert_eq!(folder_path("/", None).unwrap(), "/");
        assert_eq!(folder_path(r"C:\", None).unwrap(), r"C:\");
        assert_eq!(folder_path(r"C:\app\", None).unwrap(), r"C:\app");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert!(check_folder(path, true).is_ok());
        let missing = format!("{path}/missing");
        assert!(
            check_folder(&missing, false)
                .unwrap_err()
                .contains("doesn’t exist")
        );
        let file = format!("{path}/file");
        std::fs::write(&file, "").unwrap();
        assert!(
            check_folder(&file, true)
                .unwrap_err()
                .contains("Choose a folder")
        );
        // Remote hosts send the same OS error as text.
        assert!(
            super::folder_error("/x", "Permission denied (os error 13)").contains("permissions")
        );
    }
    #[gpui_kit::test]
    fn enter_starts_once_and_closing_keeps_edits(cx: &mut gpui_kit::TestAppContext) {
        use super::{Choice, Workspace, WorkspaceEvent, set};
        use gpui_kit::{AppContext as _, VisualTestContext};
        cx.update(gpui_kit::init);
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let events = opened.clone();
        let mut form = None;
        let window = cx.add_window(|w, cx| {
            let view = cx.new(|cx| Workspace::new(w, cx));
            cx.subscribe(&view, move |_, _, event: &WorkspaceEvent, _| {
                if let WorkspaceEvent::Open { task, .. } = event {
                    events.borrow_mut().push(task.clone());
                }
            })
            .detach();
            form = Some(view.clone());
            gpui_kit::component::Root::new(view, w, cx)
        });
        let form = form.unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_str().unwrap().to_owned();
        let open = |cx: &mut VisualTestContext| {
            form.update_in(cx, |p, w, cx| {
                p.open("".into(), vec!["".into()], json!({"cwd":""}), w, cx);
                p.focus(w, cx);
            });
            cx.run_until_parked();
        };
        // Edits survive closing and reopening the form.
        open(cx);
        form.update_in(cx, |p, w, cx| {
            p.selection = Choice::Custom;
            set(&p.executable, "agent", w, cx);
            p.select_path(path.clone(), w, cx);
        });
        cx.simulate_input("Fix it");
        open(cx);
        form.update_in(cx, |p, _, cx| assert_eq!(p.cwd(cx).unwrap(), path));

        cx.simulate_keystrokes("enter");
        assert_eq!(opened.take(), ["Fix it"], "form");
        // The next form starts clean, and a missing folder never launches. The
        // task waits until a session has it.
        open(cx);
        form.update_in(cx, |p, w, cx| {
            assert_eq!(p.task.read(cx).value().as_str(), "Fix it");
            assert!(p.cwd(cx).is_err());
            p.selection = Choice::Custom;
            set(&p.executable, "agent", w, cx);
            p.select_path(format!("{path}/missing"), w, cx);
        });
        cx.simulate_keystrokes("enter");
        assert!(opened.take().is_empty());
        form.update_in(cx, |p, w, cx| {
            assert!(p.error.contains("doesn’t exist"));
            assert_eq!(p.task.read(cx).value().as_str(), "Fix it");
            p.clear_task(w, cx);
            p.select_path(path.clone(), w, cx);
            p.show_extra = true;
            p.extra.update(cx, |input, cx| input.focus(w, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert!(opened.take().is_empty(), "new line");
        cx.simulate_keystrokes(super::START);
        assert_eq!(opened.take(), [""], "directories field");
        // Enter alone never starts an empty session. It asks for the task.
        open(cx);
        form.update_in(cx, |p, w, cx| {
            p.selection = Choice::Custom;
            set(&p.executable, "agent", w, cx);
            p.select_path(path.clone(), w, cx);
            p.cwd.update(cx, |input, cx| input.focus(w, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter enter");
        assert!(opened.take().is_empty(), "no task");
        form.update_in(cx, |p, w, cx| {
            assert!(p.untasked && p.task.focus_handle(cx).is_focused(w));
        });
        cx.simulate_input("Go");
        cx.simulate_keystrokes("enter");
        assert_eq!(opened.take(), ["Go"], "with a task");
    }

    #[gpui_kit::test]
    fn first_run_asks_for_the_agent_before_the_folder(cx: &mut gpui_kit::TestAppContext) {
        use super::{Choice, Workspace};
        use gpui_kit::{AppContext as _, VisualTestContext};
        cx.update(gpui_kit::init);
        let mut form = None;
        let window = cx.add_window(|w, cx| {
            let view = cx.new(|cx| Workspace::new(w, cx));
            form = Some(view.clone());
            gpui_kit::component::Root::new(view, w, cx)
        });
        let form = form.unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let claude = PRESETS.iter().position(|p| p.id == "claude").unwrap();
        form.update_in(cx, |p, w, cx| {
            p.hosts = vec!["".into()];
            p.paths = json!({});
            assert_eq!(p.blocked(cx).unwrap(), "Choose a harness to set up.");
            p.focus(w, cx);
            assert!(p.focus.is_focused(w) && !p.cwd.focus_handle(cx).is_focused(w));
            p.selection = Choice::Preset(claude);
            assert!(p.blocked(cx).unwrap().starts_with("Finish setting up"));
            // Installed: the folder is what is left.
            p.paths = json!({"claude":"/bin/claude","claude-agent-acp":"/bin/a"});
            assert!(p.blocked(cx).unwrap().contains("project folder"));
            p.submit(w, cx);
            assert!(p.cwd.focus_handle(cx).is_focused(w));
        });
    }

    #[gpui_kit::test]
    fn a_returning_user_gets_the_last_choices_and_missing_ones_open(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{Choice, Workspace, preferences::Profile};
        use gpui_kit::{AppContext as _, VisualTestContext};
        cx.update(gpui_kit::init);
        let mut form = None;
        let window = cx.add_window(|w, cx| {
            let view = cx.new(|cx| Workspace::new(w, cx));
            form = Some(view.clone());
            gpui_kit::component::Root::new(view, w, cx)
        });
        let form = form.unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let profile = |name: &str, harness: &str| {
            Profile::sample(
                name,
                json!({"harnessId":harness,"executable":harness,"args":[]}),
            )
        };
        form.update_in(cx, |p, w, cx| {
            p.hosts = vec!["".into()];
            p.recent = vec!["/work".into()];
            p.profiles = vec![profile("Deep work", "kit"), profile("Review", "claude")];
            p.last_profile = Some("Review".into());
            p.template = json!({"cwd":"/work","executable":"/bin/claude-agent-acp","args":[],"harnessId":"claude"});
            p.reset(w, cx);
            assert!(p.selection == Choice::Profile(1));
            assert_eq!(p.harness_label(), "Review · Claude Code");
            // Another harness was used last, so its profile does not apply.
            p.template["harnessId"] = json!("kit");
            p.reset(w, cx);
            assert!(p.selection == Choice::Template);
            p.reveal_missing(cx);
            assert!(!p.folder_open && !p.harness_open);
            // An answer that is missing opens, and stays open while it is typed.
            super::set(&p.cwd, "wor", w, cx);
            p.reveal_missing(cx);
            super::set(&p.cwd, "/work", w, cx);
            p.reveal_missing(cx);
            assert!(p.folder_open && !p.harness_open);
        });
    }
    #[gpui_kit::test]
    fn the_machine_model_and_mode_are_chosen_before_a_task_is_sent(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{Choice, PRESETS, Place, Workspace, WorkspaceEvent, preferences::Profile};
        use gpui_kit::{AppContext as _, VisualTestContext};
        cx.update(gpui_kit::init);
        let heard = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let events = heard.clone();
        let mut form = None;
        let window = cx.add_window(|w, cx| {
            let view = cx.new(|cx| Workspace::new(w, cx));
            cx.subscribe(&view, move |_, _, event: &WorkspaceEvent, _| match event {
                WorkspaceEvent::Open { harness, task, .. } => events
                    .borrow_mut()
                    .push((task.clone(), harness["launchOptions"].clone())),
                WorkspaceEvent::Machine { host, folder } => {
                    events.borrow_mut().push((host.clone(), json!(folder)))
                }
                _ => (),
            })
            .detach();
            form = Some(view.clone());
            gpui_kit::component::Root::new(view, w, cx)
        });
        let form = form.unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_str().unwrap().to_owned();
        let option = |kind: &str, value: &str| json!({"configId":kind,"name":kind,"category":kind,"type":"select","value":value,"label":value});
        form.update_in(cx, |p, w, cx| {
            p.machines = vec![("".into(), "This computer".into()), ("peer".into(), "Studio".into())];
            let harness = json!({"harnessId":"kit-test","executable":"/bin/agent-for-this-test","args":[],"cwd":path});
            p.open("".into(), vec!["".into(), "peer".into()], harness.clone(), w, cx);
            p.learn(cx);
            assert!(p.launch_options().is_none(), "the agent decides");
            assert!(p.setting("mode").is_none());
            p.picks.insert("mode", Some(option("mode", "plan")));
            assert_eq!(p.launch_options().unwrap(), [option("mode", "plan")]);
            // A profile gives the rest. What was changed here goes first.
            let mut profile = Profile::sample("Deep", harness.clone());
            profile.options = vec![option("model", "big"), option("mode", "auto")];
            p.profiles = vec![profile];
            p.selection = Choice::Profile(0);
            assert_eq!(p.setting("model").unwrap()["value"], "big");
            assert_eq!(p.setting("mode").unwrap()["value"], "plan");
            p.picks.insert("mode", None);
            assert_eq!(p.launch_options().unwrap(), [option("model", "big")]);
            p.selection = Choice::Template;
            p.learn(cx);
            p.picks.insert("mode", Some(option("mode", "plan")));
            // Another machine keeps the task and can take a copy of the folder.
            p.set_task("Go", w, cx);
            p.move_to(1, cx);
            // The app answers with a form for that machine, which knows no folder.
            let template = json!({"cwd":""});
            p.open("peer".into(), vec!["".into(), "peer".into()], template, w, cx);
            assert_eq!(p.origin.as_ref().unwrap().place, Place::Undecided, "nothing is copied unasked");
            p.paths = json!({"kit":"/bin/kit"});
            p.selection = Choice::Preset(PRESETS.iter().position(|p| p.id == "kit").unwrap());
            let name = super::folder_name(&path);
            assert_eq!(
                p.blocked(cx).unwrap(),
                format!("Choose a folder on Studio, or copy {name} from this computer.")
            );
            p.reveal_missing(cx);
            assert!(p.folder_open && p.welcome().is_none());
            p.origin.as_mut().unwrap().place = Place::Copy;
            assert_eq!(p.harness(cx).unwrap()["cwd"], path, "what is copied");
            assert!(p.blocked(cx).is_none());
            super::set(&p.cwd, "/srv/project", w, cx);
            p.keep_folder(cx);
            assert_eq!(p.origin.as_ref().unwrap().place, Place::There);
            assert_eq!(p.harness(cx).unwrap()["cwd"], "/srv/project");
            p.selection = Choice::Custom;
            super::set(&p.executable, "agent", w, cx);
            p.origin.as_mut().unwrap().place = Place::Copy;
            assert_eq!(p.harness(cx).err().unwrap(), "A custom command can’t start in a copy. Choose a harness.");
            assert_eq!(p.task(cx), "Go");
            p.move_to(0, cx);
            assert!(p.origin.is_none(), "back where the project is");
            p.open("".into(), vec!["".into(), "peer".into()], harness, w, cx);
            p.learn(cx);
            p.picks.insert("mode", Some(option("mode", "plan")));
        });
        cx.run_until_parked();
        assert_eq!(
            heard.take(),
            [
                ("peer".to_owned(), json!(path)),
                (String::new(), json!(path))
            ]
        );
        form.update_in(cx, |p, w, cx| p.submit(w, cx));
        cx.run_until_parked();
        assert_eq!(
            heard.take(),
            [("Go".to_owned(), json!([option("mode", "plan")]))]
        );
    }

    #[::core::prelude::v1::test]
    fn setup_lists_only_what_is_missing() {
        let steps = |i: usize, paths: serde_json::Value, windows| {
            PRESETS[i]
                .setup(&paths, windows)
                .into_iter()
                .map(|s| s.command.unwrap_or_default())
                .collect::<Vec<_>>()
        };
        let adapter = "npm install -g @agentclientprotocol/claude-agent-acp";
        assert_eq!(
            steps(1, json!({}), false),
            [
                "curl -fsSL https://claude.ai/install.sh | bash",
                adapter,
                "claude auth login"
            ]
        );
        assert_eq!(
            steps(1, json!({"claude":"/claude"}), false),
            [adapter, "claude auth login"]
        );
        assert_eq!(
            steps(1, json!({"claude-agent-acp":"/a"}), true)[0],
            "irm https://claude.ai/install.ps1 | iex"
        );
        // Kit publishes no Windows installer, so none is offered.
        assert_eq!(steps(0, json!({}), true)[0], "");
        // Every preset can explain itself, with or without a verified command.
        for preset in PRESETS.iter() {
            let steps = preset.setup(&json!({}), false);
            assert!((2..=3).contains(&steps.len()), "{}", preset.id);
        }
    }
    #[::core::prelude::v1::test]
    fn sign_in_failures_name_the_command_and_machine() {
        let auth = "Agent authentication is required or failed. Sign in.".to_owned();
        let harness = json!({"harnessId":"codex"});
        assert_eq!(
            super::sign_in_error(&harness, "", auth.clone()),
            "Codex isn’t signed in. Run `codex login` in a terminal, then reconnect this session."
        );
        assert!(super::sign_in_error(&harness, "100.64.0.1", auth).contains("on 100.64.0.1"));
        assert_eq!(super::sign_in_error(&harness, "", "Other".into()), "Other");
        let error = r#"Agent authentication is required or failed. Sign in.
Agent error: {"code":-32000}"#;
        assert!(
            super::sign_in_error(&harness, "", error.into())
                .ends_with("this session.\nAgent error: {\"code\":-32000}")
        );
    }
    #[::core::prelude::v1::test]
    fn typed_arguments_and_remote_separators() {
        assert!(custom("test", "[1]", "/").is_err());
        assert!(custom("kit acp", "", "/").is_err());
        assert!(custom("~/bin/kit", "", "/").is_err());
        assert_eq!(
            custom(" test ", r#"["a b"]"#, "/").unwrap()["args"],
            json!(["a b"])
        );
        assert_eq!(split_path("/"), ("/", "/".into()));
        assert_eq!(split_path("/dev/project"), ("/dev", "/dev/project/".into()));
        assert_eq!(split_path(r"C:\data"), ("C:\\", "C:\\data\\".into()));
    }
}
