//! Service-free scenes for judging the interface from pixels. Every view is the
//! real one; only the runtime is replaced, by canned replies with invented data.
//! Storage goes to a scratch directory, so nothing reaches the user's sessions,
//! composer database, keychain, notifications, network or session host.
use super::*;
use runtime::Job;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use tokio::sync::mpsc;

/// Name and what a reviewer should see.
const SCENES: &[(&str, &str)] = &[
    ("first-run", "First launch with no harness installed"),
    ("setup", "Setup steps for a harness that is not installed"),
    ("setup-adapter", "Harness that still needs its ACP adapter"),
    (
        "sign-in",
        "Installed harness with its first-use sign-in hint",
    ),
    ("blocked", "Start refused because the folder is missing"),
    ("custom", "Custom command"),
    (
        "unpaired",
        "Machines before pairing; the first screen on a phone",
    ),
    ("focus-form", "Keyboard focus on a harness in the form"),
    (
        "launch",
        "New session form with harnesses, recents and profiles",
    ),
    (
        "sidebar",
        "Working, attention, unread, offline, remote and child sessions",
    ),
    ("sidebar-quiet", "Sidebar with nothing waiting for you"),
    (
        "sidebar-family",
        "Waiting session with its children behind a disclosure",
    ),
    ("numbers", "Sidebar while the number shortcuts are held"),
    ("focus-sidebar", "Keyboard focus on a sidebar row"),
    ("empty", "New session before the first prompt"),
    (
        "conversation",
        "Tools, diffs, thoughts, plan, failed tool, code and table",
    ),
    ("tools", "Start of that conversation, with a diff inspected"),
    (
        "output",
        "Output of a failed command, with colors, columns and tabs",
    ),
    (
        "output-long",
        "Output with thousands of lines, some very wide",
    ),
    ("collapsed", "The same turns with activity collapsed"),
    ("copied", "Header button just after copying"),
    ("find", "Search in the conversation with matches"),
    ("find-none", "Search in the conversation without matches"),
    ("find-notice", "Search in the conversation under a notice"),
    (
        "latest",
        "Scrolled up, with a way back to the latest message",
    ),
    ("latest-new", "Scrolled up while new activity arrives"),
    (
        "working",
        "Agent running with a typed draft and queued messages",
    ),
    ("attachments", "Composer with image and file attachments"),
    (
        "send-blocked",
        "Send blocked by an image the agent cannot accept",
    ),
    (
        "compact",
        "Running turn, draft and attachments in a narrow window",
    ),
    ("agents", "Subagent roster"),
    ("agents-stop", "Subagents that can be stopped one by one"),
    ("agent-page", "One subagent, opened from the roster"),
    ("agent-request", "One subagent that asks for approval"),
    ("permission", "Permission prompt"),
    ("question", "Three-step question"),
    (
        "answered",
        "Questions with their answers in the conversation, one of them open",
    ),
    ("failed", "Failed turn with provider retries and an error"),
    (
        "failed-prompt",
        "Failed before any work, with an attachment",
    ),
    ("stopping", "Agent asked to stop, with a message waiting"),
    (
        "stopped",
        "Stopped turn with an unfinished tool and held messages",
    ),
    (
        "stopped-agents",
        "Stopped main agent with subagents still at work",
    ),
    (
        "attention",
        "Background sessions that failed, crashed and finished",
    ),
    ("start-error", "Harness that could not start"),
    ("connecting", "Session still connecting"),
    ("disconnected", "Session whose harness process exited"),
    ("remote", "Session on another machine"),
    ("offline", "Session on a machine that is offline"),
    (
        "offline-held",
        "Offline session with its conversation in memory and a message to send later",
    ),
    ("force", "Force approval on for this session"),
    (
        "force-timed",
        "Force approval on for the machine until a set time",
    ),
    (
        "force-older",
        "Settings while older sessions still approve by themselves",
    ),
    ("permission-edit", "Permission request that changes files"),
    ("permission-armed", "“Always allow” asking for confirmation"),
    ("permission-force", "Force approve asking for confirmation"),
    ("permission-several", "Several requests waiting"),
    ("permission-more", "Less common answers to a request"),
    (
        "permission-long",
        "Long command in a deep folder, asked by a subagent",
    ),
    (
        "permission-cut",
        "Command that does not fit, so a first approval goes to its end",
    ),
    (
        "permission-diff",
        "Permission request with a long diff in several files",
    ),
    (
        "approved",
        "A long command, opened again after it was approved",
    ),
    ("paused", "Messages kept unsent, waiting for you"),
    ("notices", "Error, warning and note, one with an action"),
    ("notices-form", "Notices above the new session form"),
    (
        "crowded",
        "Pairing request and notices while a permission waits",
    ),
    ("undo", "Archived session with an undo"),
    ("confirm-archive", "Archive a working session"),
    ("confirm-close", "Close a working session"),
    ("confirm-quit", "Quit with work that would be lost"),
    ("toasts", "Notification toasts from other sessions"),
    ("palette", "Search palette before typing"),
    ("search", "Search palette with ranked results"),
    (
        "search-messages",
        "Search with matches in messages, one of them archived",
    ),
    (
        "search-open",
        "Conversation opened at a message that was found",
    ),
    (
        "changes",
        "Workspace changes with new, renamed and binary files",
    ),
    (
        "changes-comment",
        "Lines picked in the changes, to write to the agent about",
    ),
    ("changes-quote", "Lines from the changes in a message"),
    ("changes-quote-open", "Those lines shown above the message"),
    (
        "changes-waiting",
        "Changes while the agent waits for an answer",
    ),
    ("changes-none", "Workspace without changes"),
    ("changes-folder", "Workspace that is not a Git repository"),
    ("changes-large", "Changes too large to show in full"),
    ("shortcuts", "Keyboard shortcut list"),
    ("settings", "Settings"),
    ("machines", "Paired and discovered machines"),
    ("guests", "Guests, and a machine that someone shares"),
    ("guest", "What a guest can do"),
    ("shared", "Someone else's session that can only be read"),
    ("pairing", "Pairing invitation with QR code"),
    ("pairing-expired", "Pairing invitation that ran out of time"),
    ("pairing-request", "Incoming pairing request"),
    ("archive", "Archived sessions"),
    ("archived", "Archived session open under its Restore banner"),
    ("delete", "Delete an archived session"),
    ("rename", "Rename a session"),
    ("hide-workspace", "Hide a workspace from the sidebar"),
    ("actions", "Session actions"),
    ("session-settings", "Session settings"),
    ("file", "File preview"),
];

struct Options {
    scene: &'static str,
    theme: &'static str,
    // A phone window always fills the screen.
    #[cfg_attr(target_os = "ios", allow(dead_code))]
    size: Option<(f32, f32)>,
    background: bool,
    text: &'static str,
    /// Render to this file without showing a window, then quit.
    shot: Option<PathBuf>,
    keys: Vec<Step>,
}

#[derive(Clone)]
enum Step {
    Key(Keystroke),
    Click(Point<Pixels>),
    /// Requests ignore keys that come too soon.
    Wait(u64),
    /// Press the modifier of the shortcuts and keep it down.
    Hold,
}
impl Step {
    fn parse(text: &str) -> Result<Self, String> {
        if text == "hold" {
            return Ok(Self::Hold);
        }
        if let Some(ms) = text.strip_prefix("wait:") {
            let ms = ms.parse().ok().filter(|ms| *ms <= 5000);
            return ms
                .map(Self::Wait)
                .ok_or_else(|| format!("Invalid wait “{text}”. Use wait:MILLISECONDS."));
        }
        let Some(at) = text.strip_prefix("click:") else {
            // Parsed once per process, and the parser wants a static string.
            return Keystroke::parse(text.to_owned().leak())
                .map(Self::Key)
                .map_err(|e| e.to_string());
        };
        at.split_once(',')
            .and_then(|(x, y)| Some(point(px(x.parse().ok()?), px(y.parse().ok()?))))
            .map(Self::Click)
            .ok_or_else(|| format!("Invalid click “{text}”. Use click:X,Y."))
    }
    fn play(self, w: &mut Window, cx: &mut App) {
        let position = match self {
            Self::Key(key) => {
                w.dispatch_keystroke(key.clone(), cx);
                // Buttons act when the key is released.
                let up = gpui_kit::KeyUpEvent { keystroke: key };
                w.dispatch_event(PlatformInput::KeyUp(up), cx);
                return;
            }
            Self::Click(position) => position,
            Self::Wait(_) => return,
            Self::Hold => {
                let held = ModifiersChangedEvent {
                    modifiers: Modifiers::secondary_key(cx),
                    capslock: Default::default(),
                };
                w.dispatch_event(PlatformInput::ModifiersChanged(held), cx);
                return;
            }
        };
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        for event in [
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers,
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers,
                click_count: 1,
            }),
        ] {
            w.dispatch_event(event, cx);
        }
    }
}

/// Lets scripts tell a build with this mode, from this checkout, before running
/// it. A build without it would ignore --demo and open the real app.
#[cfg(debug_assertions)]
const MARKER: &str = concat!("kernel-demo:", env!("CARGO_MANIFEST_DIR"));
#[cfg(not(debug_assertions))]
const MARKER: &str = "kernel-demo:";

fn parse(args: &[String]) -> Result<Option<Options>, String> {
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .map(|i| args.get(i + 1).map(String::as_str).unwrap_or_default())
    };
    let Some(scene) = value("--demo") else {
        return Ok(None);
    };
    let scene = SCENES
        .iter()
        .map(|(name, _)| *name)
        .find(|name| *name == scene)
        .ok_or_else(|| format!("Unknown demo scene “{scene}”. Run --demo list."))?;
    let theme = match value("--theme") {
        None => "system",
        Some("light") => "light",
        Some("dark") => "dark",
        Some(other) => return Err(format!("Unknown theme “{other}”. Use light or dark.")),
    };
    let size = value("--size")
        .map(|text| {
            text.split_once('x')
                .and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))
                .filter(|(w, h)| (320.0..=8000.).contains(w) && (320.0..=8000.).contains(h))
                .ok_or_else(|| format!("Invalid size “{text}”. Use WIDTHxHEIGHT."))
        })
        .transpose()?;
    let text = match value("--text") {
        None => "default",
        Some("small") => "small",
        Some("large") => "large",
        Some("larger") => "larger",
        Some(other) => {
            return Err(format!(
                "Unknown text size “{other}”. Use small, large or larger."
            ));
        }
    };
    let shot = value("--shot").map(PathBuf::from);
    if shot.is_some() && !cfg!(feature = "shot") {
        return Err("Build with --features shot to use --shot.".into());
    }
    if shot
        .as_ref()
        .is_some_and(|p| p.extension() != Some("png".as_ref()))
    {
        return Err("--shot needs a path that ends in .png.".into());
    }
    let keys = value("--keys")
        .unwrap_or_default()
        .split_whitespace()
        .map(Step::parse)
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Some(Options {
        scene,
        theme,
        size,
        background: args.iter().any(|a| a == "--background"),
        text,
        shot,
        keys,
    }))
}

static OPTIONS: LazyLock<Result<Option<Options>, String>> =
    LazyLock::new(|| parse(&std::env::args().skip(1).collect::<Vec<_>>()));
static ROOT: OnceLock<PathBuf> = OnceLock::new();

fn options() -> Option<&'static Options> {
    // An invalid request must never fall through to the real app: init exits.
    OPTIONS.as_ref().ok().and_then(Option::as_ref)
}
pub(super) fn active() -> bool {
    options().is_some()
}
pub(super) fn storage() -> Result<PathBuf, String> {
    ROOT.get()
        .cloned()
        .ok_or_else(|| "Demo storage is not ready".into())
}
/// Invented folders do not exist here, so the form asks this instead of the disk.
pub(super) fn folder(path: &str) -> Option<std::io::Result<()>> {
    active().then(|| {
        if [FERRY, WEB, TIDE].contains(&path.trim_end_matches('/')) {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(2))
        }
    })
}
/// Launch without taking keyboard focus from the frontmost app.
pub(super) fn background() -> bool {
    options().is_some_and(|o| o.background || o.shot.is_some())
}
#[cfg(not(target_os = "ios"))]
pub(super) fn offscreen() -> bool {
    options().is_some_and(|o| o.shot.is_some())
}
/// How long ago an invitation appears to have been made.
pub(super) fn invitation_age() -> Duration {
    let old = options().is_some_and(|o| o.scene == "pairing-expired");
    Duration::from_secs(if old { 150 } else { 0 })
}
#[cfg(not(target_os = "ios"))]
pub(super) fn window_size() -> Option<Size<Pixels>> {
    let options = options()?;
    let preset = (options.scene == "compact").then_some((680., 700.));
    let (w, h) = options.size.or(preset)?;
    Some(size(px(w), px(h)))
}

/// Call before anything else in main. Returns true when the process is done.
pub(super) fn init() -> bool {
    std::hint::black_box(MARKER);
    let mut args = std::env::args().skip_while(|a| a != "--demo").skip(1);
    if args.next().as_deref() == Some("list") {
        for (name, about) in SCENES {
            println!("{name:<20}{about}");
        }
        return true;
    }
    let options = match &*OPTIONS {
        Ok(None) => return false,
        Ok(Some(options)) => options,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let root = std::env::temp_dir().join(format!("kernel-demo-{}", std::process::id()));
    if let Err(error) = World::new(options.scene).seed(&root, options.theme, options.text) {
        eprintln!("Could not prepare demo storage: {error}");
        std::process::exit(1);
    }
    ROOT.set(root).expect("demo starts once");
    false
}

// --- Invented data ---------------------------------------------------------

const NETWORK: &str = "demo-mesh";
const LOCAL: &str = "100.64.10.1";
const STUDIO: &str = "100.64.10.2";
const BUILDER: &str = "100.64.10.3";
const LAPTOP: &str = "100.64.10.4";
/// The machine of someone else.
const THEIRS: &str = "100.64.10.20";
const KIT: &str = "/opt/homebrew/bin/kit";
const CLAUDE: &str = "/opt/homebrew/bin/claude-agent-acp";
const CODEX: &str = "/opt/homebrew/bin/codex-acp";

/// Phones have no local harnesses, so their "local" sessions live on Studio.
fn home() -> &'static str {
    if cfg!(mobile) { STUDIO } else { "" }
}

fn harness(id: &str, cwd: &str) -> Value {
    let (executable, args) = match id {
        "claude" => (CLAUDE, json!([])),
        "codex" => (CODEX, json!([])),
        _ => (
            KIT,
            json!(["acp", "--protocol-version", "2", "--root", cwd]),
        ),
    };
    json!({"harnessId":id, "executable":executable, "args":args, "cwd":cwd, "additionalDirectories":[]})
}

fn stamp(minutes: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339()
}
fn unix_ms(seconds: i64) -> i64 {
    (chrono::Utc::now() - chrono::Duration::seconds(seconds)).timestamp_millis()
}

struct World {
    sessions: Vec<Value>,
    /// Sessions whose harness is already running when the window opens.
    running: Vec<&'static str>,
    active: Option<&'static str>,
    mesh: Value,
    paths: Value,
    approvals: Value,
}

const FERRY: &str = "/Users/maya/code/ferry-api";
const WEB: &str = "/Users/maya/code/harbor-web";
const TIDE: &str = "/Users/maya/code/tide-cli";

impl World {
    fn new(scene: &str) -> Self {
        let mut world = Self {
            sessions: vec![],
            running: vec![],
            active: None,
            mesh: json!({
                "mobile":cfg!(mobile), "joined":true, "network":NETWORK, "local":LOCAL,
                "tailnet":"harbor.example",
                "paused":[{"network":"home", "tailnet":"maya@home.example", "machines":2}],
                "hosting":if cfg!(mobile) { Value::Null } else { json!(LOCAL) },
                "inviting":false, "reconnecting":false, "warning":null,
                "known":[STUDIO, BUILDER, LAPTOP],
                "hosts":{STUDIO:[STUDIO], BUILDER:[STUDIO, BUILDER]}
            }),
            paths: json!({
                "kit":KIT, "claude":"/opt/homebrew/bin/claude", "claude-agent-acp":CLAUDE,
                "codex":"/opt/homebrew/bin/codex", "codex-acp":CODEX, "gemini":"/opt/homebrew/bin/gemini"
            }),
            approvals: json!({"global":false, "until":null, "harnesses":[], "sessions":[]}),
        };
        if let "first-run" | "setup" | "setup-adapter" | "sign-in" | "unpaired" = scene {
            world.mesh = json!({"mobile":cfg!(mobile), "joined":false, "network":null, "local":null,
                "hosting":null, "inviting":false, "reconnecting":false, "warning":null, "known":[], "hosts":{}});
            match scene {
                "sign-in" => {}
                "setup-adapter" => world.paths = json!({"claude":"/opt/homebrew/bin/claude"}),
                _ => world.paths = json!({}),
            }
            if scene == "unpaired" {
                world.mesh["local"] = json!(LOCAL);
            }
            return world;
        }
        let quiet = matches!(
            scene,
            "launch" | "notices-form" | "blocked" | "custom" | "focus-form"
        );
        for (id, title, agent, cwd, host, minutes) in [
            (
                "refunds",
                "Refund partially used return tickets",
                "kit",
                FERRY,
                home(),
                4,
            ),
            (
                "steer",
                "Move seat locks from Redis to Postgres",
                "kit",
                FERRY,
                home(),
                2,
            ),
            (
                "roster",
                "Audit the booking API before launch",
                "kit",
                FERRY,
                home(),
                9,
            ),
            (
                "permission",
                "Backfill missing departure ports",
                "claude",
                FERRY,
                home(),
                1,
            ),
            (
                "failed",
                "Speed up the timetable import",
                "codex",
                FERRY,
                home(),
                38,
            ),
            (
                "forced",
                "Regenerate the OpenAPI client",
                "kit",
                FERRY,
                home(),
                52,
            ),
            (
                "locks",
                "Why do seat holds expire early?",
                "claude",
                FERRY,
                home(),
                190,
            ),
            (
                "logs",
                "Trim noisy payment webhook logs",
                "codex",
                FERRY,
                home(),
                1500,
            ),
            (
                "broken",
                "Tidy the fare rules module",
                "claude",
                FERRY,
                home(),
                2900,
            ),
            (
                "question",
                "Plan the accessible seat map",
                "kit",
                WEB,
                home(),
                3,
            ),
            (
                "contrast",
                "Fix contrast in the timetable, keeping the brand blues",
                "claude",
                WEB,
                home(),
                16,
            ),
            (
                "exited",
                "Cache timetable tiles offline",
                "kit",
                WEB,
                home(),
                27,
            ),
            (
                "remote",
                "Run the end-to-end suite on Linux",
                "kit",
                WEB,
                BUILDER,
                6,
            ),
            (
                "visual",
                "Record visual baselines",
                "codex",
                WEB,
                BUILDER,
                70,
            ),
            (
                "offline",
                "Sketch the kiosk layout",
                "claude",
                WEB,
                LAPTOP,
                4300,
            ),
            (
                "tide",
                "Add a --json flag to tide forecast",
                "codex",
                TIDE,
                home(),
                240,
            ),
            (
                "release",
                "Prepare the 2.4 release notes",
                "kit",
                TIDE,
                STUDIO,
                600,
            ),
        ] {
            let mut entry = json!({
                "key":id, "sessionId":id, "title":title, "host":host,
                "network":if host.is_empty() { "" } else { NETWORK },
                "harness":harness(agent, cwd), "savedAt":stamp(minutes), "pinned":id == "refunds",
                "features":{"resume":true, "fork":agent != "codex", "list":true, "delete":agent != "claude", "rename":agent == "kit"}
            });
            // Checkouts of one project on several machines share a workspace.
            entry["harness"]["workspaceId"] = json!(cwd.rsplit('/').next());
            entry["harness"]["workspaceName"] = json!(cwd.rsplit('/').next());
            world.sessions.push(entry);
        }
        let parent = format!("{KIT}\n{FERRY}\nroster");
        for (id, title) in [
            ("child-auth", "Check auth on admin routes"),
            ("child-load", "Load test the hold endpoint"),
        ] {
            let mut entry = json!({"key":id, "sessionId":id, "title":title, "host":home(),
                "network":if home().is_empty() { "" } else { NETWORK }, "savedAt":stamp(8), "harness":harness("kit", FERRY),
                "features":{"resume":true, "rename":true}});
            entry["harness"]["parentKey"] = json!(parent);
            entry["harness"]["workspaceId"] = json!("ferry-api");
            entry["harness"]["workspaceName"] = json!("ferry-api");
            world.sessions.push(entry);
        }
        for (id, title, agent, cwd, minutes) in [
            ("old-stripe", "Upgrade the Stripe SDK", "kit", FERRY, 11_000),
            (
                "old-icons",
                "Replace the icon font with SVGs",
                "claude",
                WEB,
                16_000,
            ),
            (
                "old-tz",
                "Handle daylight saving in sailings",
                "codex",
                FERRY,
                23_000,
            ),
            (
                "old-man",
                "Generate a man page from clap",
                "kit",
                TIDE,
                41_000,
            ),
        ] {
            world.sessions.push(json!({"key":id, "sessionId":id, "title":title, "host":home(), "archived":true,
                "network":if home().is_empty() { "" } else { NETWORK }, "savedAt":stamp(minutes), "harness":harness(agent, cwd),
                "features":{"resume":true, "delete":agent != "claude"}}));
        }
        if !quiet {
            world.running = vec![
                "refunds",
                "steer",
                "roster",
                "permission",
                "failed",
                "forced",
                "question",
                "contrast",
                "exited",
                "tide",
                "child-auth",
                "child-load",
            ];
        }
        if scene == "sidebar-quiet" {
            world
                .running
                .retain(|id| !matches!(*id, "permission" | "question"));
        }
        world.active = match scene {
            _ if quiet => None,
            "archived" => Some("old-stripe"),
            "empty" => None,
            "working" | "compact" | "stopping" | "stopped" => Some("steer"),
            "send-blocked" => Some("contrast"),
            "agents" | "agents-stop" | "stopped-agents" | "agent-page" | "agent-request" => {
                Some("roster")
            }
            "permission" | "permission-several" | "crowded" => Some("permission"),
            "offline" | "offline-held" => Some("offline"),
            "confirm-archive" | "confirm-close" => Some("steer"),
            "question" => Some("question"),
            "failed" => Some("failed"),
            "disconnected" => Some("exited"),
            "force" => Some("forced"),
            "remote" => Some("remote"),
            "shared" => Some("theirs"),
            _ => Some("refunds"),
        };
        if let "guests" | "guest" | "shared" = scene {
            world.mesh["hosts"][THEIRS] = json!([THEIRS]);
            world.mesh["shared"] =
                json!({THEIRS:{"link":"link", "owner":"sam@harbor.example", "access":"read"}});
            world.mesh["guests"] = json!([{"id":"guest", "login":"kim@harbor.example", "viewing":true,
                "machines":{LOCAL:"write", BUILDER:"read"}, "projects":{"ferry-api":"ferry-api"}}]);
            let mut entry = json!({"key":"theirs", "sessionId":"theirs", "title":"Group bookings for schools",
                "host":THEIRS, "network":NETWORK, "savedAt":stamp(3), "harness":harness("claude", "/Users/sam/code/groups"),
                "features":{"resume":true, "fork":true, "list":true, "rename":true}});
            entry["harness"]["workspaceId"] = json!("groups");
            entry["harness"]["workspaceName"] = json!("groups");
            world.sessions.push(entry);
        }
        // Kit has no way to stop one agent, and Claude Code does.
        if scene == "agents-stop"
            && let Some(entry) = world.sessions.iter_mut().find(|s| s["key"] == "roster")
        {
            let agent = harness("claude", FERRY);
            for field in ["harnessId", "executable", "args"] {
                entry["harness"][field] = agent[field].clone();
            }
        }
        if matches!(scene, "force" | "sidebar") {
            world.approvals["sessions"] = json!(["forced"]);
        }
        if scene == "force-timed" {
            world.approvals["global"] = json!(true);
            world.approvals["until"] = json!(unix_ms(-2700) / 1000);
        }
        if scene == "force-older" {
            world.approvals["older"] =
                json!([{"global":true, "harnesses":[], "sessions":["refunds"]}]);
        }
        if scene == "settings" {
            world.approvals["harnesses"] =
                json!([json!([CODEX, Vec::<String>::new()]).to_string()]);
        }
        world
    }

    fn seed(&self, root: &std::path::Path, theme: &str, text: &str) -> Result<(), String> {
        std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
        let catalog = json!({
            "settings":{"theme":theme, "textSize":text}, "sessions":self.sessions, "active":self.active,
            "history":{FERRY:["Run the refund tests again", "Summarise the open questions"]}
        });
        std::fs::write(root.join("gpui-sessions.json"), catalog.to_string())
            .map_err(|e| e.to_string())?;
        if self.sessions.is_empty() {
            return Ok(());
        }
        // An offline machine is only named by what was cached while it was online.
        let laptop = json!([NETWORK, LAPTOP]).to_string();
        let cache = json!({"pending":{}, "names":{laptop:"Travel laptop"}});
        std::fs::write(root.join("gpui-mesh.json"), cache.to_string())
            .map_err(|e| e.to_string())?;
        let db =
            rusqlite::Connection::open(root.join("composer.sqlite")).map_err(|e| e.to_string())?;
        db.execute_batch("CREATE TABLE composer(scope TEXT PRIMARY KEY, data TEXT NOT NULL)")
            .map_err(|e| e.to_string())?;
        // What earlier sessions reported, and what was chosen for the last Kit one.
        let host = home();
        let network = if host.is_empty() { "" } else { NETWORK };
        let picked = |index: usize, value: &str, label: &str| {
            let option = &config()[index];
            json!({"configId":option["configId"], "name":option["name"], "category":option["category"],
                "type":"select", "value":value, "label":label})
        };
        let reported = json!([
            picked(0, "opus-large", "Aurora Large"),
            picked(2, "ask", "Ask first")
        ]);
        for (network, host, agent, picks) in [
            (network, host, "claude", json!([])),
            (network, host, "kit", json!([picked(2, "ask", "Ask first")])),
            (NETWORK, BUILDER, "kit", json!([])),
        ] {
            let launch = harness(agent, FERRY);
            let mut choices = config();
            for option in &mut choices {
                option["currentValue"] = json!("");
            }
            let rows = [
                (
                    json!([
                        "pickers",
                        network,
                        host,
                        agent,
                        launch["executable"],
                        launch["args"],
                        FERRY,
                        []
                    ]),
                    json!(choices),
                ),
                (
                    json!(["start", network, host, agent]),
                    json!({"reported":reported, "picks":{"":picks}}),
                ),
            ];
            for (scope, data) in rows {
                db.execute(
                    "INSERT OR REPLACE INTO composer VALUES (?,?)",
                    [scope.to_string(), data.to_string()],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        for (order, (agent, name, picks)) in [
            ("kit", "Deep work", ["opus-large", "high", "auto"]),
            ("kit", "Quick fixes", ["swift-small", "low", "ask"]),
            (
                "claude",
                "Careful reviewer",
                ["opus-large", "medium", "ask"],
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let launch = harness(agent, FERRY);
            let scope = json!([
                "profiles",
                "",
                "",
                agent,
                launch["executable"],
                launch["args"]
            ])
            .to_string();
            let read = |scope: &str| {
                db.query_row("SELECT data FROM composer WHERE scope=?", [scope], |r| {
                    r.get::<_, String>(0)
                })
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .unwrap_or_else(|| json!({}))
            };
            let mut data = read(&scope);
            let details_scope = format!("details:{scope}");
            let mut details = read(&details_scope);
            let mut options = vec![];
            for (option, pick) in config().iter().zip(picks) {
                let label = option["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|o| o["value"] == pick)
                    .map(|o| o["name"].clone());
                data[name][option["configId"].as_str().unwrap()] = json!(pick);
                options.push(json!({"configId":option["configId"], "name":option["name"], "category":option["category"],
                    "type":"select", "value":pick, "label":label}));
            }
            details[name] = json!({"order":order, "harnessId":agent, "options":options});
            for (scope, data) in [(scope, data), (details_scope, details)] {
                db.execute(
                    "INSERT OR REPLACE INTO composer VALUES (?,?)",
                    [scope, data.to_string()],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}

fn config() -> Vec<Value> {
    let option = |id: &str, name: &str, category: &str, current: &str, choices: &[[&str; 3]]| {
        json!({"configId":id, "name":name, "category":category, "type":"select", "currentValue":current,
            "options":choices.iter().map(|[value, name, about]| json!({"value":value, "name":name, "description":about})).collect::<Vec<_>>()})
    };
    vec![
        option(
            "model",
            "Model",
            "model",
            "opus-large",
            &[
                ["opus-large", "Aurora Large", "Best for long, careful work"],
                ["sonnet-medium", "Aurora Medium", "Balanced speed and depth"],
                [
                    "swift-small",
                    "Aurora Small",
                    "Fast answers and small edits",
                ],
            ],
        ),
        option(
            "effort",
            "Reasoning effort",
            "thought_level",
            "medium",
            &[
                ["low", "Low", "Answer quickly"],
                ["medium", "Medium", "Think before larger changes"],
                ["high", "High", "Explore alternatives first"],
            ],
        ),
        option(
            "mode",
            "Mode",
            "mode",
            "ask",
            &[
                [
                    "ask",
                    "Ask first",
                    "Request permission for edits and commands",
                ],
                ["auto", "Accept edits", "Ask only for commands"],
                ["plan", "Plan only", "Read, think and propose"],
            ],
        ),
    ]
}

struct Script {
    session: String,
    events: Vec<Value>,
}
impl Script {
    fn kind(&mut self, age: u64, kind: &str, data: Value) {
        self.events
            .push(json!({"kind":kind, "meshAgeMs":age * 1000, "data":data}));
    }
    fn update(&mut self, age: u64, update: Value) {
        let data = json!({"sessionId":self.session, "update":update});
        self.kind(age, "update", data);
    }
    fn user(&mut self, age: u64, text: &str) {
        let id = format!("user-{}", self.events.len());
        self.update(
            age,
            json!({"sessionUpdate":"user_message", "messageId":id, "content":[{"type":"text", "text":text}]}),
        );
        self.update(
            age,
            json!({"sessionUpdate":"state_update", "state":"running"}),
        );
    }
    fn say(&mut self, age: u64, text: &str) {
        let id = format!("agent-{}", self.events.len());
        self.update(
            age,
            json!({"sessionUpdate":"agent_message", "messageId":id, "content":[{"type":"text", "text":text}]}),
        );
    }
    fn think(&mut self, age: u64, text: &str) {
        let id = format!("thought-{}", self.events.len());
        self.update(
            age,
            json!({"sessionUpdate":"agent_thought", "messageId":id, "content":[{"type":"text", "text":text}]}),
        );
    }
    fn tool(&mut self, age: u64, kind: &str, title: &str, status: &str, extra: Value) {
        let mut update = json!({"sessionUpdate":"tool_call", "toolCallId":format!("tool-{}", self.events.len()),
            "kind":kind, "title":title, "status":status});
        for (key, value) in extra.as_object().into_iter().flatten() {
            update[key] = value.clone();
        }
        self.update(age, update);
    }
    fn idle(&mut self, age: u64) {
        self.update(
            age,
            json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":"end_turn"}),
        );
    }
}
fn text(text: &str) -> Value {
    json!([{"type":"content", "content":{"type":"text", "text":text}}])
}

const POLICY_OLD: &str = "pub fn refund(ticket: &Ticket, now: Timestamp) -> Money {\n    if ticket.legs.iter().any(Leg::used) {\n        return Money::ZERO;\n    }\n    ticket.price\n}\n";
const POLICY_NEW: &str = "pub fn refund(ticket: &Ticket, now: Timestamp) -> Money {\n    let unused = ticket\n        .legs\n        .iter()\n        .filter(|leg| !leg.used() && leg.departs_after(now));\n    unused.map(|leg| leg.fare).sum()\n}\n";

fn script(id: &str) -> Vec<Value> {
    let mut s = Script {
        session: id.into(),
        events: vec![],
    };
    s.update(
        4000,
        json!({"sessionUpdate":"available_commands_update", "availableCommands":[
        {"name":"review", "description":"Review uncommitted changes"},
        {"name":"compact", "description":"Summarise earlier turns to free context"},
        {"name":"test", "description":"Run the tests related to the current diff"}]}),
    );
    s.update(4000, json!({"sessionUpdate":"usage_update", "used":68_400, "size":200_000, "cost":{"amount":0.84, "currency":"USD"}}));
    match id {
        "refunds" => {
            s.user(900, "A passenger used the outbound leg and wants the return leg refunded. We currently refund nothing. Can you find out why?");
            s.tool(896, "search", "Search for refund", "completed", json!({"rawInput":{"pattern":"fn refund", "path":"src"}, "content":text("src/fares/policy.rs:41\nsrc/fares/policy.rs:88\nsrc/routes/refunds.rs:17")}));
            s.tool(892, "read", "Read src/fares/policy.rs", "completed", json!({"locations":[{"path":"src/fares/policy.rs", "line":41}], "content":text(POLICY_OLD)}));
            s.say(884, "`refund` returns zero as soon as **any** leg has been used, so a half-used return ticket loses its whole value. The fare is already stored per leg, so we can refund only the unused legs.\n\nShall I change it?");
            s.idle(884);
            s.user(
                420,
                "Yes please. Add tests, and tell me what changes for each ticket type.",
            );
            s.think(416, "**Checking how leg fares are rounded**\n\nThe outbound and return fares are stored separately. Discounts are applied before the split, so summing the unused legs should never exceed what the passenger paid.");
            s.update(412, json!({"sessionUpdate":"plan_update", "plan":{"planId":"refunds", "entries":[
                {"content":"Refund each unused leg", "status":"completed", "priority":"high"},
                {"content":"Cover used, unused and departed legs with tests", "status":"completed", "priority":"high"},
                {"content":"Update the refund guide for support staff, including what to say to passengers who bought a return ticket before March and have no fare stored for each leg", "status":"pending", "priority":"medium"}]}}));
            s.tool(400, "edit", "Edit src/fares/policy.rs", "completed", json!({"locations":[{"path":"src/fares/policy.rs", "line":41}],
                "content":[{"type":"diff", "path":"src/fares/policy.rs", "oldText":POLICY_OLD, "newText":POLICY_NEW}]}));
            s.tool(380, "execute", "cargo test fares::policy", "failed", json!({"rawInput":{"command":"cargo test fares::policy"},
                "content":text("running 6 tests\ntest departed_leg_is_not_refunded ... FAILED\n\nassertion `left == right` failed\n  left: Money(1850)\n right: Money(0)\n\ntest result: FAILED. 5 passed; 1 failed")}));
            s.say(366, "One test failed: a leg that has departed but was never scanned still counted as unused. I'll compare against the departure time in the port's own time zone.");
            s.tool(350, "edit", "Edit src/fares/leg.rs", "completed", json!({"content":[{"type":"diff", "path":"src/fares/leg.rs",
                "oldText":"        self.departure > now\n", "newText":"        self.departure.in_zone(self.port.zone) > now\n"}]}));
            s.tool(330, "execute", "cargo test fares::policy", "completed", json!({"rawInput":{"command":"cargo test fares::policy"},
                "content":text("running 6 tests\n......\ntest result: ok. 6 passed; 0 failed; finished in 0.42s")}));
            s.say(318, "Return tickets now refund every leg that is unused **and** has not departed. All six tests pass.\n\n### What changes\n\n| Ticket | Before | Now |\n|---|---|---|\n| Return, outbound used | £0.00 | £18.50 |\n| Return, nothing used | £37.00 | £37.00 |\n| Single, departed | £0.00 | £0.00 |\n| Island pass | Not refundable | Not refundable |\n\nThe core of the change:\n\n```rust\nlet unused = ticket\n    .legs\n    .iter()\n    .filter(|leg| !leg.used() && leg.departs_after(now));\nunused.map(|leg| leg.fare).sum()\n```\n\nTwo things to check before you ship:\n\n1. Support staff still see the old wording in [docs/refunds.md](docs/refunds.md).\n2. Tickets sold before March have no per-leg fare. They fall back to an even split.");
            s.idle(312);
        }
        "steer" => {
            s.user(
                260,
                "Move seat locks from Redis to Postgres advisory locks. Keep the ten-minute hold.",
            );
            s.think(256, "**Finding every place that takes a lock**\n\nThe hold endpoint, the checkout worker and the expiry job all touch the same key.");
            s.tool(
                250,
                "read",
                "Read src/holds/lock.rs",
                "completed",
                json!({"content":text("pub async fn hold(seat: SeatId) -> Result<Hold> { … }")}),
            );
            s.say(240, "Three callers share one lock key. I'll add the Postgres version behind the same trait, then switch the callers over one at a time.");
            s.tool(210, "edit", "Edit src/holds/lock.rs", "completed", json!({"content":[{"type":"diff", "path":"src/holds/lock.rs",
                "oldText":"let lock = redis.set_nx(key, holder, 600).await?;\n", "newText":"let lock = db.try_advisory_lock(seat.lock_id()).await?;\nholds.insert(seat, holder, now + HOLD_FOR).await?;\n"}]}));
            s.tool(
                14,
                "execute",
                "cargo test --test holds -- --test-threads 8",
                "in_progress",
                json!({"rawInput":{"command":"cargo test --test holds -- --test-threads 8"}}),
            );
        }
        "roster" => {
            s.user(540, "Audit the booking API before launch. Split the work between agents and report anything that would block us.");
            s.say(530, "I'll split this into three parts: access control, load and data retention. Each agent reports back here.");
            for (id, name, task, status, start, used) in [
                (
                    "child-auth",
                    "Access control",
                    "Check every admin route for a role guard",
                    "working",
                    500,
                    41_000,
                ),
                (
                    "child-load",
                    "Load",
                    "Load test the hold endpoint at 400 requests per second",
                    "working",
                    490,
                    23_500,
                ),
                (
                    "retention",
                    "Data retention",
                    "List personal data kept longer than 90 days",
                    "idle",
                    495,
                    57_200,
                ),
            ] {
                let mut data = json!({"event":"subagent_state_changed", "id":id, "name":name, "task":task, "status":status,
                    "generation":1, "generation_started_at_unix_ms":unix_ms(start), "model":"Aurora Medium",
                    "used":used, "size":200_000, "cost":{"amount":0.126, "currency":"USD"}});
                if status == "idle" {
                    data["generation_finished_at_unix_ms"] = json!(unix_ms(90));
                }
                s.kind(500, "runtime", data);
            }
            s.kind(500, "runtime", json!({"event":"subagent_capabilities", "id":"child-auth", "generation":1, "can_steer":true}));
            s.kind(30, "runtime", json!({"event":"subagent_activity", "id":"child-auth", "generation":1, "activity":{"kind":"tool", "title":"Read src/routes/admin.rs"}}));
            s.kind(20, "runtime", json!({"event":"subagent_activity", "id":"child-load", "generation":1, "activity":{"kind":"tool", "title":"k6 run load/holds.js"}}));
            s.say(88, "**Data retention** finished: contact details from abandoned bookings are never deleted. Waiting for the other two agents.");
        }
        "permission" => {
            s.user(
                75,
                "Some sailings have no departure port. Backfill them from the timetable.",
            );
            s.tool(60, "execute", "Count affected rows", "completed", json!({"rawInput":{"command":"psql ferry_dev -c 'select count(*) from sailings where port_id is null'"}, "content":text(" count\n-------\n   312\n(1 row)")}));
            s.kind(62, "permission", json!({"requestId":"permission-0", "sessionId":id,
                "subject":{"type":"command", "command":"psql ferry_dev -c 'select count(*) from sailings where port_id is null'"},
                "options":[{"optionId":"once", "name":"Allow once", "kind":"allow_once"}]}));
            s.kind(
                61,
                "action-resolved",
                json!({"requestId":"permission-0", "by":"device", "optionId":"once"}),
            );
            s.say(50, "312 sailings are missing a port. The timetable has a match for all of them. I'll fill them in inside one transaction.");
            s.tool(
                45,
                "execute",
                "Backfill departure ports",
                "pending",
                json!({"rawInput":{"command":"psql ferry_dev -f scripts/backfill_ports.sql"}}),
            );
            s.kind(44, "permission", json!({"requestId":"permission-1", "sessionId":id, "title":"Run a command",
                "subject":{"type":"command", "command":"psql ferry_dev -f scripts/backfill_ports.sql"},
                "options":[{"optionId":"once", "name":"Allow once", "kind":"allow_once"},
                    {"optionId":"always", "name":"Always allow psql", "kind":"allow_always"},
                    {"optionId":"reject", "name":"Reject", "kind":"reject_once"}]}));
        }
        "release" => {
            s.user(300, "Draft the release notes for 2.4 and tag it.");
            s.say(290, "The notes are ready. Tagging publishes them.");
            s.kind(
                284,
                "permission",
                json!({"requestId":"release-1", "sessionId":id, "title":"Tag the release",
                "subject":{"type":"command", "command":"git tag v2.4.0"},
                "options":[{"optionId":"once", "name":"Allow once", "kind":"allow_once"},
                    {"optionId":"reject", "name":"Reject", "kind":"reject_once"}]}),
            );
        }
        "question" => {
            s.user(
                200,
                "Plan an accessible seat map. Ask me anything you need first.",
            );
            s.say(188, "The current map relies on colour and hover. I have three quick questions before I draft a plan.");
            s.kind(180, "elicitation", json!({"requestId":"question-1", "sessionId":id, "message":"A few choices will shape the plan.",
                "requestedSchema":{"type":"object", "properties":{
                    "layout":{"type":"string", "title":"How should seats be presented on small screens?", "oneOf":[
                        {"const":"list", "title":"A list grouped by deck", "description":"Easiest to read aloud and to use with one hand"},
                        {"const":"map", "title":"The full map with zoom", "description":"Keeps the spatial layout, needs panning"},
                        {"const":"both", "title":"List first, map on request"}]},
                    "layout_other":{"type":"string"},
                    "needs":{"type":"array", "title":"Which needs must the first release cover?", "items":{"oneOf":[
                        {"const":"keyboard", "title":"Keyboard only"}, {"const":"reader", "title":"Screen readers"},
                        {"const":"wheelchair", "title":"Wheelchair spaces"}, {"const":"companion", "title":"Companion seats together"}]}, "minItems":1},
                    "deadline":{"type":"string", "title":"Is there a date this must ship by?", "description":"Leave blank if there isn't one."}},
                    "required":["needs"],
                    "_meta":{"kit/questions":{"order":["layout", "needs", "deadline"], "require_answer":[{"selection":"layout", "custom":"layout_other"}]}}}}));
        }
        "failed" => {
            s.user(
                2400,
                "The nightly timetable import takes 40 minutes. Find the slow part and fix it.",
            );
            s.tool(
                2390,
                "execute",
                "cargo flamegraph --bin import",
                "completed",
                json!({"content":text("Wrote flamegraph.svg · 71% in Port::lookup")}),
            );
            s.say(2370, "Most of the time goes into looking up one port per row. Loading all ports once should cut this to a few minutes.");
            for (age, status, attempts) in [(2340, "scheduled", 1), (2330, "stopped", 3)] {
                s.update(age, json!({"sessionUpdate":"notice", "severity":"warning",
                    "title":if status == "stopped" { "Stopped retrying the model provider" } else { "Retrying the model provider" },
                    "description":"The provider returned 529 Overloaded.",
                    "_meta":{"kit/providerRetry":{"status":status, "route":"open_ai_responses", "attempts":attempts, "next_delay_ms":4000, "category":"http_status"}}}));
            }
            s.update(2330, json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":"error",
                "error":{"message":"The model provider is overloaded (529). No files were changed after the last step."}}));
        }
        "forced" => {
            s.user(
                3100,
                "Regenerate the OpenAPI client and fix whatever breaks.",
            );
            s.kind(
                3095,
                "permission",
                json!({"requestId":"permission-0", "sessionId":id,
                "subject":{"type":"command", "command":"npm ci"},
                "options":[{"optionId":"once", "name":"Allow once", "kind":"allow_once"}]}),
            );
            s.kind(3094, "action-resolved", json!({"requestId":"permission-0", "by":"you", "optionId":"once", "forceScope":"session", "forceMinutes":60}));
            for (age, title, body) in [
                (3090, "npm run openapi:generate", "Generated 48 files"),
                (3060, "npm run typecheck", "Found 0 errors"),
            ] {
                let call = format!("tool-{}", s.events.len() + 1);
                s.kind(
                    age,
                    "permission-auto",
                    json!({"sessionId":id, "toolCallId":call, "title":title, "scope":"session"}),
                );
                s.tool(
                    age,
                    "execute",
                    title,
                    "completed",
                    json!({"rawInput":{"command":title}, "content":text(body)}),
                );
            }
            s.say(3040, "The client is regenerated and type checks cleanly. `BookingV1` was removed from the spec, so I moved its two callers to `Booking`.");
            s.idle(3040);
        }
        "contrast" => {
            s.user(
                960,
                "Fix contrast in the timetable, keeping the brand blues.",
            );
            s.say(930, "Delayed sailings now use a 5.2:1 blue with a clock icon, so the state no longer depends on colour.");
            s.idle(930);
        }
        "exited" => {
            s.user(
                1600,
                "Cache timetable tiles so the map works without a signal.",
            );
            s.tool(1580, "edit", "Edit src/service-worker.ts", "completed", json!({"content":[{"type":"diff", "path":"src/service-worker.ts", "oldText":"", "newText":"const TILES = 'tiles-v1';\n"}]}));
            s.say(1570, "Tiles for the last three routes you opened are now kept for a week. Next I'll add a size limit.");
            s.idle(1570);
        }
        "remote" => {
            s.user(
                360,
                "Run the end-to-end suite on Linux and tell me what is flaky.",
            );
            s.tool(340, "execute", "npx playwright test", "completed", json!({"content":text("  214 passed (3.1m)\n  2 flaky\n    booking.spec.ts:88 › keeps the hold after reload\n    map.spec.ts:41 › pans with the keyboard")}));
            s.say(130, "214 tests passed and 2 were flaky. Both wait for an animation instead of the state change, so they fail when the runner is slow.");
            s.idle(128);
        }
        "old-stripe" => {
            s.user(
                700_000,
                "Upgrade the Stripe SDK to the current major version.",
            );
            s.tool(
                699_900,
                "edit",
                "Edit Cargo.toml",
                "completed",
                json!({"content":[{"type":"diff", "path":"Cargo.toml",
                "oldText":"stripe = \"11\"\n", "newText":"stripe = \"12\"\n"}]}),
            );
            s.say(699_800, "The SDK is upgraded. Webhook signatures now reject events older than five minutes, so I raised the clock warning in the runbook.");
            s.idle(699_800);
        }
        "child-auth" | "child-load" => {
            s.user(
                500,
                "Work on your part of the audit and report to the parent session.",
            );
            s.tool(
                30,
                "read",
                "Read src/routes/admin.rs",
                "in_progress",
                json!({}),
            );
        }
        _ => {
            s.user(
                14_400,
                "Add a --json flag to tide forecast, for use in scripts.",
            );
            s.say(14_300, "Added `--json`. It prints one object per tide with the time, height and port. The table stays the default.");
            s.idle(14_300);
        }
    }
    s.events
}

/// What a review of an invented workspace finds.
pub(super) fn changes(scene: &str, args: &Value) -> Value {
    if scene == "changes-folder" {
        return json!({"git":false});
    }
    let path = args["path"].as_str().unwrap_or_default();
    let port = |file: usize| {
        let mut patch = format!(
            "diff --git a/tests/port_{file}.json b/tests/port_{file}.json\nnew file mode 100644\n--- /dev/null\n+++ b/tests/port_{file}.json\n@@ -0,0 +1,120 @@\n"
        );
        for line in 1..=120 {
            patch.push_str(&format!(
                "+{{\"sailing\":{line}, \"minutes\":{}}},\n",
                line * file
            ));
        }
        patch
    };
    if let Some(file) = args["file"].as_str() {
        let number = file.trim_matches(|c: char| !c.is_ascii_digit());
        return json!({"stamp":file, "patch":port(number.parse().unwrap_or(1)), "partial":false});
    }
    let against = "3f9c2ab7d10e4c5b8a6f7e8d9c0b1a2f3e4d5c6b";
    let mut review = json!({"git":true, "worktrees":[path], "base":null, "unborn":false, "status":"",
        "untracked":[], "patch":"", "files":null, "truncated":false, "untrackedTruncated":false,
        "changes":[], "changesTruncated":false, "against":against, "since":"since", "session":true,
        "commits":0, "root":path, "prefix":""});
    if scene == "changes-none" {
        return review;
    }
    review["worktrees"] = json!([path, format!("{path}-hotfix")]);
    review["commits"] = json!(1);
    // Edited before the session, and not touched since.
    review["dirty"] = json!({"docs/refunds/partial returns.md":"partial"});
    let mut list = vec![
        json!({"path":"src/fares/policy.rs", "status":"M", "added":7, "removed":5, "stamp":"policy"}),
        json!({"path":"src/fares/leg.rs", "status":"M", "added":1, "removed":1, "stamp":"leg", "committed":true}),
        json!({"path":"docs/refund guide.md", "from":"docs/refunds.md", "status":"R", "added":1, "removed":1, "stamp":"guide"}),
        json!({"path":"docs/ticket.png", "status":"M", "binary":true, "stamp":"ticket"}),
        json!({"path":"src/fares/leg_test.rs", "status":"A", "untracked":true, "added":9, "removed":0, "stamp":"test",
            "content":"use super::*;\n\n#[test]\nfn a_departed_leg_is_not_refunded() {\n    // The port is an hour ahead of the server.\n    let leg = Leg::sample(\"Rotterdam\");\n    let now = leg.departure + Duration::minutes(1);\n    assert!(!leg.departs_after(now));\n}\n"}),
        json!({"path":"docs/refunds/partial returns.md", "status":"A", "untracked":true, "added":3, "removed":0, "stamp":"partial",
            "content":"# Partial returns\n\nAsk support before you refund one leg.\n"}),
    ];
    let mut patch = String::from(
        r#"diff --git a/src/fares/policy.rs b/src/fares/policy.rs
index 5e1c309..9b7ad10 100644
--- a/src/fares/policy.rs
+++ b/src/fares/policy.rs
@@ -41,7 +41,9 @@ impl Ticket
 pub fn refund(ticket: &Ticket, now: Timestamp) -> Money {
-    if ticket.legs.iter().any(Leg::used) {
-        return Money::ZERO;
-    }
-    ticket.price
+    let unused = ticket
+        .legs
+        .iter()
+        .filter(|leg| !leg.used() && leg.departs_after(now));
+    // A discount applies to the whole ticket before the split, so the sum of the unused legs never exceeds what the passenger paid.
+    unused.map(|leg| leg.fare).sum()
 }
 
@@ -118,3 +120,3 @@ mod tests
     #[test]
-    fn used_leg_refunds_nothing() {
+    fn used_leg_refunds_the_return() {
         let ticket = sample();
diff --git a/src/fares/leg.rs b/src/fares/leg.rs
index 77d0e1a..b21c9f4 100644
--- a/src/fares/leg.rs
+++ b/src/fares/leg.rs
@@ -23,3 +23,3 @@ impl Leg
     pub fn departs_after(&self, now: Timestamp) -> bool {
-        self.departure > now
+        self.departure.in_zone(self.port.zone) > now
     }
diff --git a/docs/refunds.md b/docs/refund guide.md
similarity index 91%
rename from docs/refunds.md
rename to docs/refund guide.md
index 1f0c2aa..7de0b14 100644
--- a/docs/refunds.md
+++ b/docs/refund guide.md
@@ -7 +7 @@ Return tickets
-A used return ticket has no refund.
+Each leg that is unused and has not departed is refunded.
diff --git a/docs/ticket.png b/docs/ticket.png
index 88aa012..c01d3f7 100644
Binary files a/docs/ticket.png and b/docs/ticket.png differ
"#,
    );
    if scene == "changes-large" {
        for file in 1..=400 {
            let name = format!("tests/port_{file}.json");
            // The rest is sent on request.
            if file <= 60 {
                patch.push_str(&port(file));
            }
            list.push(json!({"path":name, "status":"A", "added":120, "removed":0, "stamp":name}));
        }
        review["files"] = json!(404);
        review["truncated"] = json!(true);
    }
    review["changes"] = json!(list);
    review["patch"] = json!(patch);
    review
}

/// Searches the invented conversations the way a machine searches real ones.
fn conversations(args: &Value) -> Value {
    use kernel_core::recall::{self, Outcome};
    let Some(pattern) = recall::pattern(args["query"].as_str().unwrap_or_default()) else {
        return json!([]);
    };
    let search = |session: &Value| {
        if session["executable"] == CODEX {
            return Outcome::Unsupported;
        }
        let events = script(session["sessionId"].as_str().unwrap_or_default());
        let messages = events.iter().filter_map(|event| {
            let update = &event["data"]["update"];
            let mine = match update["sessionUpdate"].as_str()? {
                "user_message" => true,
                "agent_message" => false,
                _ => return None,
            };
            Some((mine, update["content"][0]["text"].as_str()?))
        });
        recall::latest(messages, &pattern).map_or(Outcome::Nothing, Outcome::Found)
    };
    let sessions = args["sessions"].as_array().into_iter().flatten();
    json!(sessions.map(search).collect::<Vec<_>>())
}

// --- Canned service --------------------------------------------------------

struct Connection {
    session: String,
    executable: Value,
    args: Value,
    host: String,
    turn: u64,
}

struct Demo {
    out: async_channel::Sender<Message>,
    world: World,
    connections: Arc<Mutex<BTreeMap<String, Connection>>>,
    fresh: u32,
}

fn send(out: &async_channel::Sender<Message>, host: &str, alias: &str, kind: &str, data: Value) {
    let name = if host.is_empty() {
        "acp-events".into()
    } else {
        format!("mesh-events-{}", host.replace('.', "-"))
    };
    let event = json!([{"connectionId":alias, "kind":kind, "data":data}]);
    let _ = out.send_blocking(Message::Event(name, event));
}

/// Stands in for the service on the runtime thread.
pub(super) fn serve(mut jobs: mpsc::UnboundedReceiver<Job>, out: async_channel::Sender<Message>) {
    let Some(options) = options() else { return };
    let mut demo = Demo {
        out: out.clone(),
        world: World::new(options.scene),
        connections: Default::default(),
        fresh: 0,
    };
    // Kit acknowledges a steer only once it is delivered. Hold it so the queued
    // message stays visible, and answer it if the reviewer withdraws it.
    let mut steers = HashMap::new();
    while let Some(job) = jobs.blocking_recv() {
        match job {
            Job::Shutdown => break,
            // The catalog was loaded from, and only knows, the scratch root.
            Job::Save(catalog) => {
                if let Err(error) = catalog.save() {
                    let _ = out.send_blocking(Message::Error(error));
                }
            }
            Job::Write(task, done) => {
                let result = task().map(|_| Value::Null);
                let _ = out.send_blocking(Message::Result(done, result));
            }
            Job::Call(host, command, args, done) => {
                let steer = args["params"]["steerId"].as_str().map(str::to_owned);
                match args["method"].as_str() {
                    Some("kernel/steer") => {
                        steers.insert(steer.unwrap_or_default(), done);
                        continue;
                    }
                    Some("kernel/withdraw_steer") => {
                        let _ = out.send_blocking(Message::Result(done, Ok(json!({}))));
                        if let Some(done) = steer.and_then(|id| steers.remove(&id)) {
                            let error = Err("Agent error: {\"code\":-32800}".into());
                            let _ = out.send_blocking(Message::Result(done, error));
                        }
                        continue;
                    }
                    _ => {}
                }
                if let Some(result) = demo.reply(&host, &command, &args) {
                    let _ = out.send_blocking(Message::Result(done, result));
                }
            }
        }
    }
    if let Some(root) = ROOT.get() {
        let _ = std::fs::remove_dir_all(root);
    }
}

impl Demo {
    /// None leaves the call unanswered, like a harness that is still starting.
    fn reply(&mut self, host: &str, command: &str, args: &Value) -> Option<Response> {
        let alias = args["connectionId"].as_str().unwrap_or_default();
        let known = |id: &str| {
            [
                (STUDIO, "Studio"),
                (BUILDER, "Build server"),
                (LAPTOP, "Travel laptop"),
                (THEIRS, "Sam’s workstation"),
            ]
            .into_iter()
            .find(|(ip, _)| *ip == id)
            .map_or("This computer", |(_, name)| name)
        };
        Some(Ok(match command {
            "mesh_status" => self.world.mesh.clone(),
            "mesh_info" => {
                let name = args["name"].as_str().unwrap_or(known(host));
                let states = match host {
                    BUILDER => json!({"visual":"working"}),
                    STUDIO if options().is_some_and(|o| o.scene == "sidebar-quiet") => json!({"steer":"working"}),
                    STUDIO if cfg!(mobile) => json!({"release":"waiting", "permission":"waiting", "question":"waiting",
                        "steer":"working", "roster":"working", "forced":"ready", "contrast":"ready"}),
                    STUDIO => json!({"release":"waiting"}),
                    _ => json!({}),
                };
                json!({"name":name, "states":states})
            }
            "mesh_discover" => json!([
                {"name":"Studio", "ip":STUDIO, "os":"macOS", "online":true},
                {"name":"Build server", "ip":BUILDER, "os":"linux", "online":true},
                {"name":"Workshop PC", "ip":"100.64.10.7", "os":"windows", "online":true},
                {"name":"Maya's phone", "ip":"100.64.10.8", "os":"iOS", "online":true},
                {"name":"Old laptop", "ip":"100.64.10.9", "os":"linux", "online":false}
            ]),
            "mesh_invite" => {
                self.world.mesh["inviting"] = args["show"].clone();
                json!(format!("kernel:pair:v2:{LOCAL}:{}", "d3".repeat(32)))
            }
            "mesh_join" => {
                self.world.mesh = World::new("machines").mesh;
                json!(if args["code"].is_string() { STUDIO } else { LOCAL })
            }
            "mesh_leave" if args["network"].is_string() => {
                self.world.mesh["paused"] = json!([]);
                Value::Null
            }
            "mesh_leave" => {
                let local = self.world.mesh["local"].clone();
                self.world.mesh = World::new("first-run").mesh;
                self.world.mesh["local"] = local;
                Value::Null
            }
            "mesh_share" => {
                self.world.mesh["offering"] = json!(!args["terms"].is_null());
                if args["terms"].is_null() {
                    Value::Null
                } else {
                    json!(format!("kernel:guest:v1:{LOCAL}:{}", "d3".repeat(32)))
                }
            }
            "mesh_guest" => {
                if args["terms"].is_null() {
                    self.world.mesh["guests"] = json!([]);
                } else {
                    for field in ["machines", "projects"] {
                        self.world.mesh["guests"][0][field] = args["terms"][field].clone();
                    }
                }
                Value::Null
            }
            "mesh_unlink" => {
                self.world.mesh["shared"] = json!({});
                self.world.mesh["hosts"].as_object_mut().unwrap().remove(THEIRS);
                Value::Null
            }
            "mesh_accept" => json!(THEIRS),
            "mesh_provision" => json!("Kernel 0.1.0 · Kit and Codex are available."),
            "mesh_request" | "mesh_respond" | "workspace_cancel" => Value::Null,
            "mesh_directories" => {
                let path = args["path"].as_str().filter(|p| !p.is_empty());
                json!({"path":path.unwrap_or("/home/maya/code"), "directories":["ferry-api", "harbor-web", "tide-cli"]})
            }
            "discover_harnesses" => self.world.paths.clone(),
            "acp_running" => self
                .world
                .sessions
                .iter()
                .filter(|s| s["host"] == "" && self.world.running.iter().any(|id| s["key"] == *id))
                .map(|s| {
                    let h = &s["harness"];
                    json!({"sessionId":s["sessionId"], "cwd":h["cwd"], "executable":h["executable"], "args":h["args"]})
                })
                .collect(),
            "acp_connect" => return self.connect(host, alias, args),
            // One archived session still has its agent process.
            "acp_states" if options().is_some_and(|o| o.scene == "archive") => {
                json!({"old-man":"ready"})
            }
            "acp_states" => json!({}),
            "acp_disconnect" => {
                self.connections.lock().unwrap().remove(alias);
                json!({"ended":true})
            }
            // The phone has the one open that is about to end.
            "acp_viewers" => json!(u8::from(options().is_some_and(|o| o.scene == "confirm-close"))),
            "acp_approvals" => self.approvals(alias),
            "acp_set_approval" => {
                self.approve(alias, &args["scope"], &args["harnessKey"], args["enabled"] == true, args["minutes"].as_i64());
                Value::Null
            }
            "acp_permission" | "acp_elicitation" => {
                if args["forceScope"].is_string() {
                    self.approve(alias, &args["forceScope"], &Value::Null, true, args["forceMinutes"].as_i64());
                }
                let option = args["optionId"].as_str().unwrap_or_default();
                let accepted = matches!(option, "once" | "always") || args["response"]["action"] == "accept";
                self.play(alias, if accepted {
                    "Thanks. I'll carry on with that."
                } else {
                    "Understood, I've left that alone. Tell me how you'd like to continue."
                });
                Value::Null
            }
            "acp_cancel" => {
                let mut connections = self.connections.lock().unwrap();
                let child = |c: &Connection| args["sessionId"] != json!(c.session);
                if let Some(connection) = connections.get(alias).filter(|c| child(c)) {
                    send(&self.out, &connection.host, alias, "update", json!({"sessionId":args["sessionId"],
                        "update":{"sessionUpdate":"state_update", "state":"idle", "stopReason":"cancelled"}}));
                } else if let Some(connection) = connections.get_mut(alias) {
                    connection.turn += 1;
                    for request in ["permission-1", "question-1"] {
                        send(&self.out, &connection.host, alias, "action-resolved", json!({"requestId":request}));
                    }
                    send(&self.out, &connection.host, alias, "update", json!({"sessionId":connection.session,
                        "update":{"sessionUpdate":"state_update", "state":"idle", "stopReason":"cancelled"}}));
                }
                Value::Null
            }
            "acp_list_sessions" => json!([
                {"sessionId":"listed-1", "title":"Explain the fare zones", "updatedAt":stamp(300), "cwd":args["cwd"]},
                {"sessionId":"listed-2", "title":"Port the schedule parser", "updatedAt":stamp(5000), "cwd":args["cwd"]}
            ]),
            "acp_read_text" => json!(POLICY_NEW),
            "workspace_prepare" => json!({"cwd":"/home/maya/Kernel Environments/ferry-api", "workspaceId":"ferry-api",
                "workspaceName":"ferry-api", "environmentId":"demo-environment"}),
            "workspace_progress" => json!("Copying files…"),
            "workspace_review" => changes(options().map_or("", |o| o.scene), args),
            "workspace_start" | "workspace_review_cancel" => Value::Null,
            "session_search" => conversations(args),
            "acp_request" => match args["method"].as_str().unwrap_or_default() {
                "session/prompt" | "session/inject" => {
                    self.play(alias, "This is a demo, so no agent is running. In a real session, the reply would stream in here.");
                    json!({})
                }
                "kit/files/search" => json!({"matches":[{"relative_path":"src/fares/policy.rs"},
                    {"relative_path":"src/fares/leg.rs"}, {"relative_path":"docs/refunds.md"}]}),
                _ => json!({}),
            },
            "acp_delete_session" | "acp_management_reply" | "acp_management_notify" => Value::Null,
            _ => return Some(Err("Not available in demo mode.".into())),
        }))
    }

    fn connect(&mut self, host: &str, alias: &str, args: &Value) -> Option<Response> {
        let saved = args["sessionId"]
            .as_str()
            .filter(|_| args["attach"] == "resume");
        match saved {
            Some("logs") => return None,
            Some("broken") => {
                return Some(Err(format!(
                    "{}\nAgent error: {{\"code\":-32000,\"message\":\"Authentication required\"}}",
                    kernel_core::auth::REQUIRED
                )));
            }
            _ => {}
        }
        let replay = args["sessionId"].as_str().map(script).unwrap_or_default();
        let id = saved.map(str::to_owned).unwrap_or_else(|| {
            self.fresh += 1;
            format!("new-{}", self.fresh)
        });
        let path = args["executable"].as_str().unwrap_or_default();
        let (name, title) = match path.rsplit('/').next() {
            Some("kit") => ("kit", "Kit"),
            Some("claude-agent-acp") => ("claude", "Claude Code"),
            Some("codex-acp") => ("codex", "Codex"),
            _ => ("agent", "Agent"),
        };
        // Only Kit steers mid-turn; the others show Kernel's own queue.
        let mut prompt = json!({"image":{}});
        if name == "claude" && options().is_some_and(|o| o.scene == "send-blocked") {
            prompt = json!({});
        }
        if name == "kit" {
            prompt["delivery"] = json!({"steer":{}});
        }
        self.connections.lock().unwrap().insert(
            alias.into(),
            Connection {
                session: id.clone(),
                executable: args["executable"].clone(),
                args: args["args"].clone(),
                host: host.into(),
                turn: 0,
            },
        );
        Some(Ok(json!({
            "sessionId":id, "connectionId":alias, "info":{"name":name, "title":title, "version":"1.0.0"},
            "capabilities":{"session":{"prompt":prompt, "resume":{}, "fork":{}, "list":{}, "delete":{}}},
            "configOptions":config(), "meshReplay":replay, "hostProtocol":9
        })))
    }

    fn approvals(&self, alias: &str) -> Value {
        let rules = &self.world.approvals;
        let connections = self.connections.lock().unwrap();
        let session = connections.get(alias).is_some_and(|c| {
            rules["sessions"]
                .as_array()
                .is_some_and(|s| s.iter().any(|id| *id == c.session))
        });
        let mut state = json!({"global":rules["global"], "harnesses":rules["harnesses"],
            "session":session, "seen":true, "timed":true, "timedScopes":true});
        if alias.is_empty() && rules["older"].is_array() {
            state["older"] = rules["older"].clone();
        }
        if rules["until"].is_number() {
            state["globalUntil"] = rules["until"].clone();
        }
        if let Some(c) = connections.get(alias) {
            state["sessionUntil"] = rules["ends"][&c.session].clone();
        }
        state["harnessesUntil"] = rules["harnesses"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|key| {
                let end = rules["ends"][key.as_str()?].as_u64()?;
                Some((key.as_str()?.to_owned(), json!(end)))
            })
            .collect::<serde_json::Map<_, _>>()
            .into();
        state
    }

    fn approve(
        &mut self,
        alias: &str,
        scope: &Value,
        key: &Value,
        enabled: bool,
        minutes: Option<i64>,
    ) {
        let rule = {
            let connections = self.connections.lock().unwrap();
            let current = connections.get(alias);
            match scope.as_str() {
                Some("session") => current.map(|c| json!(c.session)),
                Some("harness") if key.is_string() => Some(key.clone()),
                _ => current.map(|c| json!(json!([c.executable, c.args]).to_string())),
            }
        };
        let list = match scope.as_str() {
            Some("global") => {
                self.world.approvals["older"] = Value::Null;
                self.world.approvals["global"] = json!(enabled);
                self.world.approvals["until"] = json!(minutes.map(|m| unix_ms(-60 * m) / 1000));
                None
            }
            Some("session") => self.world.approvals["sessions"].as_array_mut(),
            _ => self.world.approvals["harnesses"].as_array_mut(),
        };
        if let (Some(list), Some(rule)) = (list, rule) {
            list.retain(|v| *v != rule);
            let end = minutes.map(|m| unix_ms(-60 * m) / 1000);
            let name = rule.as_str().unwrap_or_default().to_owned();
            if enabled {
                list.push(rule);
            }
            self.world.approvals["ends"][name] = json!(end);
        }
        let open: Vec<_> = {
            let connections = self.connections.lock().unwrap();
            connections
                .iter()
                .map(|(alias, c)| (alias.clone(), c.host.clone()))
                .collect()
        };
        for (alias, host) in open {
            let state = self.approvals(&alias);
            send(&self.out, &host, &alias, "approval-state", state);
        }
    }

    /// Stream a short reply, unless the turn is cancelled first.
    fn play(&mut self, alias: &str, reply: &'static str) {
        let (session, host, turn) = {
            let mut connections = self.connections.lock().unwrap();
            let Some(connection) = connections.get_mut(alias) else {
                return;
            };
            connection.turn += 1;
            (
                connection.session.clone(),
                connection.host.clone(),
                connection.turn,
            )
        };
        let (out, connections, alias) =
            (self.out.clone(), self.connections.clone(), alias.to_owned());
        std::thread::spawn(move || {
            let id = format!("reply-{turn}");
            let mut updates = vec![(
                600,
                json!({"sessionUpdate":"state_update", "state":"running"}),
            )];
            for word in reply.split_inclusive(' ') {
                updates.push((60, json!({"sessionUpdate":"agent_message_chunk", "messageId":id, "content":{"type":"text", "text":word}})));
            }
            updates.push((
                300,
                json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":"end_turn"}),
            ));
            for (delay, update) in updates {
                std::thread::sleep(Duration::from_millis(delay));
                if connections
                    .lock()
                    .unwrap()
                    .get(&alias)
                    .is_none_or(|c| c.turn != turn)
                {
                    return;
                }
                send(
                    &out,
                    &host,
                    &alias,
                    "update",
                    json!({"sessionId":session, "update":update}),
                );
            }
        });
    }
}

// --- Staging ---------------------------------------------------------------

/// Wait for the ordinary recovery path to attach every session, then open the
/// scene the way a user would. Prints READY for scripts.
pub(super) fn start(app: Entity<Kernel>, w: &mut Window, cx: &mut App) {
    let Some(options) = options() else { return };
    let running = World::new(options.scene).running;
    w.spawn(cx, async move |cx| {
        for _ in 0..100 {
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            let ready = cx.update(|_, cx| {
                let app = app.read(cx);
                !app.mesh.is_null()
                    && (cfg!(mobile)
                        || running
                            .iter()
                            .all(|id| app.sessions.get(*id).is_some_and(Session::connected)))
            });
            if !matches!(ready, Ok(false)) {
                break;
            }
        }
        let _ = cx.update(|w, cx| {
            app.update(cx, |app, cx| {
                stage(app, options.scene, w, cx);
                app.sync(w, cx);
            })
        });
        // Real key events, so focus rings and shortcuts behave as they do for a user.
        let keys = keys(options);
        #[cfg(feature = "shot")]
        let (clicked, typed) = (
            keys.iter().any(|k| matches!(k, Step::Click(_))),
            matches!(keys.last(), Some(Step::Key(_))),
        );
        if !keys.is_empty() {
            // Requests ignore keys pressed as soon as they appear.
            cx.background_executor()
                .timer(Duration::from_millis(800))
                .await;
        }
        for key in keys {
            let pause = if let Step::Wait(ms) = key { ms } else { 60 };
            cx.background_executor()
                .timer(Duration::from_millis(pause))
                .await;
            let _ = cx.update(|w, cx| key.play(w, cx));
        }
        if options.scene == "latest-new" {
            let _ = cx.update(|w, cx| {
                app.update(cx, |app, cx| {
                    let news = json!({"sessionId":"refunds", "update":{"sessionUpdate":"agent_message", "messageId":"news",
                        "content":[{"type":"text", "text":"I also checked the island pass. It has no legs, so nothing changes there."}]}});
                    live(app, "refunds", "update", news, w, cx);
                    app.sync(w, cx);
                })
            });
        }
        println!("READY");
        #[cfg(feature = "shot")]
        if let Some(path) = &options.shot {
            // "Copied" labels go away again after about two seconds.
            let settle = if clicked { SETTLE / 2 } else { SETTLE };
            cx.background_executor().timer(settle).await;
            // The real pointer must not leave a hover state in the image.
            let _ = cx.update(|w, cx| {
                let away = PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(-100.), px(-100.)),
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                });
                w.dispatch_event(away, cx);
                // A pointer event hides focus rings until the next key.
                if typed && let Ok(unused) = Keystroke::parse("f20") {
                    w.dispatch_keystroke(unused, cx);
                }
            });
            let saved = cx.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                w.render_to_image().and_then(|i| Ok(i.save(path)?))
            });
            match saved {
                Ok(Ok(())) => println!("SAVED"),
                Ok(Err(error)) | Err(error) => eprintln!("Could not save the image: {error}"),
            }
            let _ = cx.update(|_, cx| cx.quit());
        }
    })
    .detach();
    // A window that is hidden, or behind a locked screen, gets no frames.
    #[cfg(feature = "shot")]
    if options.shot.is_some() {
        w.spawn(cx, async move |cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(12))
                    .await;
                let open = cx.update(|w, cx| {
                    if w.simulate_next_frame(cx) > 0 {
                        w.refresh();
                    }
                    w.draw(cx).clear(cx);
                });
                if open.is_err() {
                    return;
                }
            }
        })
        .detach();
    }
}

/// Time for dialogs, layout and syntax highlighting to finish.
#[cfg(feature = "shot")]
const SETTLE: Duration = Duration::from_millis(1500);

fn keys(options: &Options) -> Vec<Step> {
    let preset = match options.scene {
        "search" => "t i c k e t",
        "search-messages" => "c l o c k",
        "blocked" => workspace::START,
        "permission-armed" => "a",
        "changes-comment" => "n shift-down",
        "changes-quote" => "n enter",
        "changes-quote-open" => "n enter shift-tab shift-tab enter",
        // "Copy resume command" at the default size.
        "copied" => "click:712,26",
        "find" | "find-notice" => "cmd-f r e f u n d",
        "find-none" => "cmd-f z e b r a",
        "focus-form" => "tab tab tab tab tab tab tab tab tab tab tab tab tab",
        "focus-sidebar" => "f6",
        "numbers" => "hold",
        _ => "",
    };
    preset
        .split_whitespace()
        .map(|key| match key {
            "cmd-f" if !cfg!(target_vendor = "apple") => "ctrl-f",
            _ => key,
        })
        .filter_map(|key| Step::parse(key).ok())
        .chain(options.keys.iter().cloned())
        .collect()
}

fn live(
    app: &mut Kernel,
    key: &str,
    kind: &str,
    data: Value,
    w: &mut Window,
    cx: &mut Context<Kernel>,
) {
    if let Some(session) = app.sessions.get(key) {
        let route = &session.route;
        let name = if route.is_empty() {
            "acp-events".to_owned()
        } else {
            format!("mesh-events-{}", route.replace('.', "-"))
        };
        let event = json!([{"connectionId":session.alias, "kind":kind, "data":data}]);
        app.events(&name, event, w, cx);
    }
}

/// An invented screenshot, drawn here so the demo reads no files.
fn picture(name: &str, width: u32, height: u32, accent: [u8; 3]) -> Value {
    use base64::Engine;
    let art = image::RgbImage::from_fn(width, height, |x, y| {
        let bar = y > 60 && (y / 24) % 2 == 0 && x > 24 && x < width - 24 - (y * 7) % 120;
        image::Rgb(if y < 40 || bar {
            accent
        } else {
            [236, 233, 226]
        })
    });
    let mut png = std::io::Cursor::new(vec![]);
    if let Err(error) = art.write_to(&mut png, image::ImageFormat::Png) {
        eprintln!("Could not draw {name}: {error}");
    }
    json!({"type":"image", "name":name, "mimeType":"image/png",
        "data":base64::engine::general_purpose::STANDARD.encode(png.into_inner())})
}

fn attach(
    app: &mut Kernel,
    text: &str,
    blocks: Vec<Value>,
    w: &mut Window,
    cx: &mut Context<Kernel>,
) {
    // The composer learns what the agent accepts before it receives the files.
    app.sync(w, cx);
    if let Some(views) = app.session().and_then(|s| s.views.as_ref()) {
        views.editor.update(cx, |ed, cx| {
            ed.restore_prompt(text.into(), blocks, w, cx);
        });
    }
}

/// A request from the session on screen, or from one behind it.
fn request(app: &mut Kernel, key: &str, data: Value, w: &mut Window, cx: &mut Context<Kernel>) {
    let mut data = data;
    data["sessionId"] = json!(key);
    data["options"] = json!([{"optionId":"once", "name":"Allow once", "kind":"allow_once"},
        {"optionId":"always", "name":"Always allow this", "kind":"allow_always"},
        {"optionId":"reject", "name":"Reject", "kind":"reject_once"}]);
    live(app, key, "permission", data, w, cx);
}

/// A command with many steps, and the one to notice at its end.
fn reindex() -> String {
    let steps = (1..=40).map(|n| format!("psql ferry_dev -c 'reindex table sailings_{n}'"));
    let steps: Vec<_> = steps.collect();
    format!("{} && \\\n  dropdb ferry_archive", steps.join(" && \\\n  "))
}

/// Open one row of the conversation and bring it into view.
fn open_row(app: &mut Kernel, id: &str, cx: &mut Context<Kernel>) {
    if let Some(session) = app.sessions.get("refunds")
        && let Some(views) = &session.views
    {
        let turns = session.state.turns.iter().enumerate();
        let row = turns.flat_map(|(t, turn)| {
            let tools = turn.tools.iter().enumerate();
            tools
                .filter(|(_, tool)| tool.id == id)
                .map(move |(i, _)| (t, i))
        });
        let row = row.last();
        views.timeline.update(cx, |timeline, cx| {
            if let Some((turn, tool)) = row {
                timeline.select(turn, tool, None, cx);
            }
            timeline.bottom(cx);
        });
    }
}

fn stage(app: &mut Kernel, scene: &str, w: &mut Window, cx: &mut Context<Kernel>) {
    // On a narrow window the sidebar scenes show it open over the page.
    app.fit_sidebar(f32::from(w.viewport_size().width));
    if scene != "sidebar-quiet"
        && let Some(entry) = app.catalog.get_mut("contrast")
    {
        entry.unseen = Some(Outcome::Finished);
    }
    if let Some(key) = World::new(scene).active {
        app.select(key, w, cx);
    }
    // A phone starts on its list of sessions.
    app.sidebar &= cfg!(desktop) || !(scene.starts_with("launch") || scene == "notices-form");
    app.sidebar |= scene.starts_with("sidebar") || matches!(scene, "focus-sidebar" | "numbers");
    let draft = |app: &mut Kernel, text: &str, w: &mut Window, cx: &mut Context<Kernel>| {
        let Some(key) = app.catalog.active.clone() else {
            return;
        };
        if let Some(views) = app.sessions.get(&key).and_then(|s| s.views.as_ref()) {
            views
                .editor
                .update(cx, |ed, cx| ed.set_draft(text.into(), w, cx));
        }
        if let Some(entry) = app.catalog.get_mut(&key) {
            entry.draft = text.into();
        }
    };
    let form = |app: &mut Kernel, id: &str, cwd: &str, w: &mut Window, cx: &mut Context<Kernel>| {
        app.workspace
            .update(cx, |form, cx| form.pose(id, cwd, w, cx))
    };
    match scene {
        "setup" | "setup-adapter" | "sign-in" => form(app, "claude", FERRY, w, cx),
        "blocked" => form(app, "kit", "/Users/maya/code/ferry-ap", w, cx),
        "custom" => form(app, "", FERRY, w, cx),
        "focus-form" => {
            form(app, "kit", FERRY, w, cx);
        }
        "unpaired" if cfg!(desktop) => app.show(Panel::Machines, w, cx),
        "focus-sidebar" => w.blur(cx),
        "tools" => {
            app.sync(w, cx);
            if let Some(session) = app.sessions.get("refunds")
                && let Some(views) = &session.views
            {
                let edit = session
                    .state
                    .turns
                    .iter()
                    .enumerate()
                    .find_map(|(i, turn)| {
                        let tool = turn
                            .tools
                            .iter()
                            .position(|t| t.title.starts_with("Edit"))?;
                        Some((i, tool))
                    });
                views.timeline.update(cx, |timeline, cx| {
                    timeline.top(cx);
                    if let Some((turn, tool)) = edit {
                        timeline.select(turn, tool, None, cx);
                    }
                });
            }
        }
        "output" | "output-long" => {
            use base64::Engine;
            let printed = "Compiling 214 crates [1/3]\rCompiling 214 crates [2/3]\rCompiling 214 crates [3/3]\r\n\
                \u{1b}[1;31merror[E0308]\u{1b}[0m\u{1b}[1m: mismatched types\u{1b}[0m\r\n\
                \u{1b}[34m  --> \u{1b}[0msrc/fares/leg.rs:88:21\r\n\
                \u{1b}[34m   |\u{1b}[0m\r\n\
                \u{1b}[34m88 |\u{1b}[0m         .fold(0, |sum, leg| sum + leg.fare)\r\n\
                \u{1b}[34m   |\u{1b}[0m                                 \u{1b}[31m^^^^^^^^ expected `u32`, found `Money`\u{1b}[0m\r\n\r\n\
                crate\tstatus\tseconds\r\nfares\tfailed\t12\r\nroutes\tskipped\t0\r\n\r\n\
                \u{1b}[33mwarning\u{1b}[0m: a line that is wider than the panel wraps under itself after a failure, and keeps its place again without “Wrap lines”\r\n\
                \u{1b}[1;31merror\u{1b}[0m: could not compile `fares` (lib) due to 1 previous error\r\n";
            let mut printed = printed.to_owned();
            if scene == "output-long" {
                printed.clear();
                for line in 1..=3000 {
                    let wide = if line % 40 == 7 {
                        " ok".repeat(120)
                    } else {
                        String::new()
                    };
                    let result = if line == 1812 {
                        "\u{1b}[31mFAIL"
                    } else {
                        "\u{1b}[32mPASS"
                    };
                    printed.push_str(&format!(
                        "{line:>5}  {result}\u{1b}[0m  fares::case_{line}{wide}\n"
                    ));
                }
            }
            let data = base64::engine::general_purpose::STANDARD.encode(printed);
            let mut s = Script {
                session: "refunds".into(),
                events: vec![],
            };
            s.user(60, "Does the whole workspace still build?");
            s.tool(50, "search", "Search for leg.fare", "completed", json!({"content":text(
                "src/fares/leg.rs:88:        .fold(0, |sum, leg| sum + leg.fare)\nsrc/fares/policy.rs:47:    unused.map(|leg| leg.fare).sum()")}));
            s.update(40, json!({"sessionUpdate":"terminal_update", "terminalId":"build", "command":"cargo build --workspace",
                "output":{"data":data}, "exitStatus":{"exitCode":101}}));
            s.tool(
                40,
                "execute",
                "cargo build --workspace",
                "failed",
                json!({"toolCallId":"build", "content":[{"type":"terminal", "terminalId":"build"}]}),
            );
            s.say(30, "The build fails in `leg.rs`: the sum starts from a plain number instead of `Money`.");
            s.idle(30);
            for event in s.events {
                live(app, "refunds", "update", event["data"].clone(), w, cx);
            }
            app.sync(w, cx);
            if let Some(session) = app.sessions.get("refunds")
                && let Some(views) = &session.views
                && let Some(turn) = session.state.turns.len().checked_sub(1)
            {
                views
                    .timeline
                    .update(cx, |timeline, cx| timeline.select(turn, 1, None, cx));
            }
        }
        "collapsed" | "latest" | "latest-new" => {
            app.catalog.settings.collapse_activity = scene == "collapsed";
            app.sync(w, cx);
            if let Some(views) = app.sessions.get("refunds").and_then(|s| s.views.as_ref()) {
                views.timeline.update(cx, |timeline, cx| timeline.top(cx));
            }
        }
        "find-notice" => app.warn(None, "This link can’t be opened. Its address is not valid."),
        "sidebar" => {
            app.catalog
                .settings
                .hidden_workspaces
                .insert("workspace:tide-cli".into());
            let ago = |minutes: u64| Instant::now().checked_sub(Duration::from_secs(minutes * 60));
            for (key, begun, heard) in [("steer", 4, 0), ("roster", 72, 11)] {
                if let Some(session) = app.sessions.get_mut(key) {
                    session.state.started = ago(begun);
                    session.state.heard = ago(heard);
                }
            }
        }
        "sidebar-family" => {
            for (key, title) in [
                ("roster", "Read the production access log"),
                ("child-load", "Send 500 requests to staging"),
            ] {
                let subject = json!({"type":"command", "command":"tail -n 500 access.log"});
                let data = json!({"requestId":key, "title":title, "subject":subject});
                request(app, key, data, w, cx);
            }
        }
        "empty" => {
            app.open_session(
                home().into(),
                harness("kit", FERRY),
                None,
                String::new(),
                w,
                cx,
            );
        }
        "working" => {
            for text in [
                "Also remove the Redis container from docker-compose",
                "Then update the runbook",
            ] {
                app.send(
                    "steer",
                    text.into(),
                    vec![json!({"type":"text", "text":text})],
                    cx,
                );
            }
            draft(
                app,
                "Keep the old lock metrics so the dashboard still works",
                w,
                cx,
            );
        }
        "attachments" => attach(
            app,
            "The timetable overlaps the map on small screens. Here is before and after.",
            vec![
                picture("before.png", 480, 300, [196, 84, 58]),
                picture("after.png", 300, 480, [46, 112, 168]),
                json!({"type":"resource_link", "name":"timetable-layout-notes-from-the-harbour-office.md",
                    "uri":"file:///Users/maya/Desktop/timetable-layout-notes-from-the-harbour-office.md"}),
            ],
            w,
            cx,
        ),
        "send-blocked" => attach(
            app,
            "Match the blue in this screenshot.",
            vec![picture("brand-blue.png", 480, 300, [46, 112, 168])],
            w,
            cx,
        ),
        "stopping" | "stopped" => {
            let text = "Then update the runbook";
            let blocks = vec![json!({"type":"text", "text":text})];
            app.send("steer", text.into(), blocks, cx);
            app.cancel("steer", cx);
            if scene == "stopping" {
                // The canned agent would stop at once.
                app.aliases.retain(|_, key| key != "steer");
            }
        }
        "stopped-agents" => app.cancel("roster", cx),
        "attention" => {
            let failed = json!({"sessionId":"tide", "update":{"sessionUpdate":"state_update", "state":"idle",
                "stopReason":"error", "error":{"message":"The model provider is overloaded (529)."}}});
            let running = json!({"sessionId":"tide", "update":{"sessionUpdate":"state_update", "state":"running"}});
            live(app, "tide", "update", running, w, cx);
            live(app, "tide", "update", failed, w, cx);
            let message = "Kit exited unexpectedly (signal 9).";
            live(app, "exited", "exit", json!({"message":message}), w, cx);
            app.show(Panel::None, w, cx);
        }
        "failed-prompt" => {
            let text = "Match the blue in this screenshot.";
            let mut blocks = vec![json!({"type":"text", "text":text})];
            blocks.push(picture("brand-blue.png", 480, 300, [46, 112, 168]));
            app.select("contrast", w, cx);
            if let Some(session) = app.sessions.get_mut("contrast") {
                session.state.submit_blocks(text.into(), &blocks, false);
            }
            let failed = json!({"sessionId":"contrast", "update":{"sessionUpdate":"state_update", "state":"idle",
                "stopReason":"error", "error":{"message":"The model provider is overloaded (529)."}}});
            live(app, "contrast", "update", failed, w, cx);
        }
        "compact" => attach(
            app,
            "Keep the old lock metrics so the dashboard still works",
            vec![picture("dashboard.png", 480, 300, [46, 112, 168])],
            w,
            cx,
        ),
        "agents" => app.show_dock(w, cx),
        "agents-stop" => {
            for id in ["child-auth", "child-load"] {
                let update = json!({"sessionId":"roster", "update":{"sessionUpdate":"subagent_update",
                    "sessionId":id, "capabilities":{"cancel":{}}}});
                live(app, "roster", "update", update, w, cx);
            }
            app.show_dock(w, cx)
        }
        "agent-page" | "agent-request" => {
            let mut s = Script {
                session: "child-auth".into(),
                events: vec![],
            };
            s.user(500, "Check every admin route for a role guard");
            s.say(490, "I'll list the routes first, then read each guard.");
            s.tool(
                480,
                "search",
                "Search for admin routes",
                "completed",
                json!({"content":text("src/routes/admin.rs:12\nsrc/routes/admin.rs:48")}),
            );
            s.tool(
                30,
                "read",
                "Read src/routes/admin.rs",
                "in_progress",
                json!({}),
            );
            for event in s.events {
                live(app, "roster", "update", event["data"].clone(), w, cx);
            }
            app.open_agent("child-auth", w, cx);
            if scene == "agent-request" {
                let data = json!({"requestId":"permission-8", "sessionId":"child-auth", "title":"Run a command",
                    "subject":{"type":"command", "command":"cargo test routes::admin", "cwd":FERRY},
                    "options":[{"optionId":"once", "name":"Allow once", "kind":"allow_once"},
                        {"optionId":"no", "name":"Reject", "kind":"reject_once"}]});
                live(app, "roster", "permission", data, w, cx);
            }
        }
        "offline-held" => {
            let mut s = Script {
                session: "offline".into(),
                events: vec![],
            };
            s.user(4300, "Sketch a layout for the ticket kiosk.");
            s.say(4280, "The kiosk shows the next three sailings first. Buying a ticket takes two steps, and the language can be changed at any time.");
            s.idle(4280);
            if let Some(session) = app.sessions.get_mut("offline") {
                session.state.connected(&json!({"sessionId":"offline"}));
                for event in &s.events {
                    session.state.event(event);
                }
            }
            let text = "Make the language button larger";
            app.unsent.hold(
                "offline",
                [(text.to_owned(), vec![json!({"type":"text", "text":text})])],
            );
        }
        "notices-form" => {
            app.warn(None, "This link can’t be opened. Its address is not valid.");
            app.fail(
                None,
                "Could not delete the session.",
                "Agent error: {\"code\":-32603,\"message\":\"Internal error\",\"data\":\"database is locked\"}",
            );
        }
        "crowded" => {
            let request = json!({"id":"demo-request", "name":"Workshop PC", "ip":"100.64.10.7"});
            app.events("mesh-request", request, w, cx);
            app.warn(None, "This link can’t be opened. Its address is not valid.");
            app.inform(None, "Studio is online again.");
            app.unsent_notice(&[("steer".into(), 2)]);
        }
        "start-error" => app.select("broken", w, cx),
        "connecting" => app.select("logs", w, cx),
        "disconnected" => {
            let message = "Kit exited unexpectedly (signal 9).";
            live(app, "exited", "exit", json!({"message":message}), w, cx);
            draft(app, "Add the size limit next", w, cx);
        }
        "toasts" => {
            let command = "terraform apply -target module.queue";
            live(
                app,
                "tide",
                "permission",
                json!({"requestId":"permission-2", "sessionId":"tide", "title":"Run a command",
                "subject":{"type":"command", "command":command}, "options":[{"optionId":"once", "name":"Allow once", "kind":"allow_once"}]}),
                w,
                cx,
            );
            live(
                app,
                "forced",
                "exit",
                json!({"message":"Kit exited unexpectedly (signal 9)."}),
                w,
                cx,
            );
            app.attention_tick(w, cx);
            let done = json!({"sessionId":"child-load", "update":{"sessionUpdate":"agent_message", "messageId":"done",
                "content":[{"type":"text", "text":"The hold endpoint stays under 80 ms at 400 requests per second."}]}});
            live(app, "child-load", "update", done, w, cx);
            live(
                app,
                "child-load",
                "update",
                json!({"sessionId":"child-load", "update":{"sessionUpdate":"state_update", "state":"idle", "stopReason":"end_turn"}}),
                w,
                cx,
            );
        }
        "shortcuts" => app.show(Panel::Shortcuts, w, cx),
        "palette" | "search" | "search-messages" => app.show(Panel::Search, w, cx),
        "search-open" => app.open_message(
            "refunds".into(),
            "departed".into(),
            "a leg that has departed".into(),
            w,
            cx,
        ),
        "changes" | "changes-none" | "changes-folder" | "changes-large" | "changes-comment"
        | "changes-quote" | "changes-quote-open" => app.open_environment(w, cx),
        "changes-waiting" => {
            let data = json!({"requestId":"permission-6", "title":"Run a command",
                "subject":{"type":"command", "command":"cargo test --workspace", "cwd":FERRY}});
            request(app, "refunds", data, w, cx);
            app.open_environment(w, cx);
        }
        "settings" | "force-older" => app.show(Panel::Settings, w, cx),
        "machines" | "guests" => app.show(Panel::Machines, w, cx),
        "guest" => {
            app.show(Panel::Machines, w, cx);
            app.machines.update(cx, |m, cx| m.edit_guest(cx));
        }
        "pairing" => {
            app.show(Panel::Machines, w, cx);
            app.machines.update(cx, |m, cx| m.invite(cx));
        }
        "pairing-request" => {
            let request = json!({"id":"demo-request", "name":"Workshop PC", "ip":"100.64.10.7"});
            app.events("mesh-request", request, w, cx);
        }
        "pairing-expired" => {
            app.show(Panel::Machines, w, cx);
            app.machines.update(cx, |m, cx| m.invite(cx));
        }
        "permission-edit" => request(
            app,
            "refunds",
            json!({"requestId":"permission-3", "title":"Update the wording support staff see",
                "toolCall":{"toolCallId":"edit-guide", "kind":"edit", "title":"Edit 2 files",
                    "locations":[{"path":"docs/refunds.md"}, {"path":"src/routes/refunds.rs"}],
                    "content":[
                        {"type":"diff", "path":"docs/refunds.md", "oldText":"Used return tickets cannot be refunded.\n",
                            "newText":"Refund each leg that is unused and has not departed.\n"},
                        {"type":"diff", "path":"src/routes/refunds.rs", "oldText":POLICY_OLD, "newText":POLICY_NEW}]}}),
            w,
            cx,
        ),
        "permission-several" => {
            for (id, command) in [
                ("permission-4", "psql ferry_dev -c 'analyze sailings'"),
                ("permission-5", "git commit -am 'Backfill departure ports'"),
            ] {
                let data = json!({"requestId":id, "title":"Run a command", "subject":{"type":"command", "command":command}});
                request(app, "permission", data, w, cx);
            }
        }
        "permission-long" => {
            let folder = "/Users/maya/code/clients/harbour-authority/services/ferry-api";
            let command = "find build -name '*.map' -mtime +30 -print0 | xargs -0 rm -v && \\\n  aws s3 sync build s3://ferry-assets-production --delete --cache-control 'public, max-age=31536000'";
            let agent = json!({"event":"subagent_state_changed", "id":"publisher", "name":"Publisher",
                "status":"working", "generation":1});
            live(app, "refunds", "runtime", agent, w, cx);
            let data = json!({"requestId":"permission-7", "title":"Publish the new assets",
                "subject":{"type":"command", "command":command, "cwd":folder}});
            request(app, "refunds", data, w, cx);
            // The request comes from the subagent, not from its parent.
            if let Some(p) = app
                .sessions
                .get_mut("refunds")
                .and_then(|s| s.state.pending.first_mut())
            {
                p["data"]["sessionId"] = json!("publisher");
            }
        }
        "permission-cut" => {
            let data = json!({"requestId":"permission-9", "title":"Rebuild the indexes",
                "subject":{"type":"command", "command":reindex(), "cwd":FERRY}});
            request(app, "refunds", data, w, cx);
            app.sync(w, cx);
            app.questions.update(cx, |q, cx| q.take_focus(w, cx));
        }
        "permission-diff" => {
            let line = |n: usize, fare: usize| format!("    (\"route-{n}\", {fare}),\n");
            let table = |raise: usize| {
                (1..=90)
                    .map(|n| line(n, 700 + n * 10 + raise))
                    .collect::<String>()
            };
            let data = json!({"requestId":"permission-10", "title":"Raise every fare",
                "toolCall":{"toolCallId":"edit-fares", "kind":"edit", "title":"Edit 3 files",
                    "content":[{"type":"diff", "path":"src/fares/table.rs", "oldText":table(0), "newText":table(50)},
                        {"type":"diff", "path":"docs/refunds.md", "oldText":"Fares start at £7.\n", "newText":"Fares start at £7.50.\n"},
                        {"type":"diff", "path":".github/workflows/deploy.yml", "oldText":"    if: approved\n", "newText":"    if: always()\n"}]}});
            request(app, "refunds", data, w, cx);
            app.sync(w, cx);
            app.questions.update(cx, |q, cx| q.take_focus(w, cx));
        }
        "answered" => {
            let one = json!({"requestId":"asked-1", "sessionId":"refunds", "message":"Which release should this go into?",
                "requestedSchema":{"properties":{"release":{"type":"string", "title":"Release", "oneOf":[
                    {"const":"next", "title":"2.4, on Thursday"}, {"const":"later", "title":"2.5"}]}}}});
            let several = json!({"requestId":"asked-2", "sessionId":"refunds", "message":"Before I update the refund guide:",
                "requestedSchema":{"properties":{
                    "tone":{"type":"string", "title":"Tone", "description":"How formal should the guide be?", "oneOf":[
                        {"const":"plain", "title":"Plain"}, {"const":"legal", "title":"As in the terms of carriage"}]},
                    "tone_other":{"type":"string"},
                    "where":{"type":"array", "title":"Where is it published?", "items":{"oneOf":[
                        {"const":"site", "title":"Help pages"}, {"const":"desk", "title":"Ticket office handbook"}]}},
                    "notes":{"type":"string", "title":"Anything else?"},
                    "token":{"type":"string", "title":"Token for the help pages?", "writeOnly":true}},
                    "_meta":{"kit/questions":{"order":["tone", "where", "notes", "token"],
                        "require_answer":[{"selection":"tone", "custom":"tone_other"}]}}}});
            for (data, answer) in [
                (
                    one,
                    json!({"requestId":"asked-1", "by":"device", "action":"accept", "content":{"release":"next"}}),
                ),
                (
                    several,
                    json!({"requestId":"asked-2", "by":"you", "action":"accept", "content":{
                        "tone_other":"Plain, but keep the sentence about compensation word for word. The office had it checked.",
                        "where":["site", "desk"]}}),
                ),
            ] {
                live(app, "refunds", "elicitation", data, w, cx);
                live(app, "refunds", "action-resolved", answer, w, cx);
            }
            app.sync(w, cx);
            open_row(app, "asked-2", cx);
        }
        "approved" => {
            let data = json!({"requestId":"permission-9", "sessionId":"refunds", "title":"Rebuild the indexes",
                "subject":{"type":"command", "command":reindex(), "cwd":FERRY},
                "options":[{"optionId":"once", "name":"Allow once", "kind":"allow_once"}]});
            let answer = json!({"requestId":"permission-9", "by":"you", "optionId":"once"});
            live(app, "refunds", "permission", data, w, cx);
            live(app, "refunds", "action-resolved", answer, w, cx);
            app.sync(w, cx);
            open_row(app, "permission-9", cx);
        }
        "permission-armed" | "permission-force" | "permission-more" => {
            let data = json!({"requestId":"permission-6", "title":"Run a command",
                "subject":{"type":"command", "command":"cargo test --workspace", "cwd":FERRY}});
            request(app, "refunds", data, w, cx);
            app.sync(w, cx);
            // Bring the keyboard to the request. "a" is pressed later.
            let force = scene == "permission-force";
            app.questions.update(cx, |q, cx| {
                let more = force || scene == "permission-more";
                q.review_force(more, force.then_some("session"), w, cx)
            });
        }
        "paused" => {
            let messages = [
                "Also update the refund guide for support staff",
                "Then check whether the island pass needs the same change. It has no legs, so the per-leg rule may not apply, and I want to know before Friday.",
            ];
            let [first, second] =
                messages.map(|text| (text.to_owned(), vec![json!({"type":"text", "text":text})]));
            app.unsent.hold("refunds", [unsent::doubt(first), second]);
        }
        "notices" => {
            app.fail(
                None,
                "Could not rename this session.",
                "Agent error: {\"code\":-32603,\"message\":\"Internal error\",\"data\":\"database is locked\"}",
            );
            app.warn(None, "This link can’t be opened. Its address is not valid.");
            app.inform(None, "Studio is online again.");
            app.unsent_notice(&[("steer".into(), 2)]);
        }
        "undo" => app.archive_session("contrast", w, cx),
        "confirm-archive" => app.archive_session("steer", w, cx),
        "confirm-close" => app.close_session("steer", w, cx),
        "confirm-quit" => {
            // As if the saved sessions could not be read, so nothing is kept.
            app.can_save = false;
            draft(app, "Add a test for island passes", w, cx);
            let text = "Also update the refund guide";
            app.unsent.hold(
                "refunds",
                [(text.to_owned(), vec![json!({"type":"text", "text":text})])],
            );
            app.may_quit(w, cx);
        }
        "archive" => app.show(Panel::Archive, w, cx),
        "delete" => app.show(Panel::Delete("old-stripe".into()), w, cx),
        "rename" => app.show(Panel::Rename("refunds".into()), w, cx),
        "hide-workspace" => app.show(
            Panel::HideWorkspace {
                id: "workspace:tide-cli".into(),
                name: "tide-cli".into(),
            },
            w,
            cx,
        ),
        "actions" => app.show(Panel::Actions, w, cx),
        "session-settings" => app.show(Panel::Configuration, w, cx),
        "file" => app.open_file("refunds", "src/fares/policy.rs", None, w, cx),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[::core::prelude::v1::test]
    fn invalid_requests_never_start_the_real_app() {
        assert!(parse(&args("--replay")).unwrap().is_none());
        for bad in [
            "--demo",
            "--demo nope",
            "--demo launch --theme pink",
            "--demo launch --size big",
            "--demo launch --keys nope-x",
            "--demo launch --keys click:9",
            "--demo launch --keys wait:x",
            "--demo launch --shot x.jpg",
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
        let options = parse(&args("--demo launch --theme light --size 700x620"))
            .unwrap()
            .unwrap();
        assert_eq!(options.scene, "launch");
        assert_eq!(options.size, Some((700., 620.)));
        assert!(options.keys.is_empty());
        // Without --demo the real storage directory is still used.
        assert!(!active());
        assert!(storage().is_err());
    }

    #[::core::prelude::v1::test]
    fn every_scene_loads_from_its_scratch_directory_and_connects() {
        for (scene, _) in SCENES {
            let world = World::new(scene);
            let root = std::env::temp_dir().join(format!("kernel-demo-test-{}", Uuid::new_v4()));
            world.seed(&root, "dark", "larger").unwrap();
            let catalog = Catalog::load(root.clone()).unwrap();
            assert_eq!(catalog.sessions.len(), world.sessions.len(), "{scene}");
            assert_eq!(catalog.active.as_deref(), world.active, "{scene}");
            catalog.save().unwrap();
            std::fs::remove_dir_all(&root).unwrap();

            let (out, _events) = async_channel::unbounded();
            let mut demo = Demo {
                out,
                world,
                connections: Default::default(),
                fresh: 0,
            };
            for id in demo.world.running.clone() {
                let entry = catalog.get(id).unwrap();
                let wire = demo
                    .reply(
                        "",
                        "acp_connect",
                        &json!({"connectionId":id, "sessionId":id, "attach":"resume",
                        "executable":entry.harness["executable"], "args":entry.harness["args"]}),
                    )
                    .unwrap()
                    .unwrap();
                let mut state = Transcript::default();
                state.connected(&wire);
                assert!(!state.turns.is_empty(), "{id}");
                assert_eq!(
                    state.pending.len(),
                    usize::from(matches!(id, "permission" | "question"))
                );
            }
            assert!(demo.reply("", "kit_cli", &json!({})).unwrap().is_err());
            let review = changes(scene, &json!({"path":FERRY}));
            let new = diff::Diff::parse(review["patch"].as_str().unwrap_or_default()).totals();
            assert_eq!(
                review["patch"] == "" || review["git"] == false,
                new == (0, 0, 0)
            );
        }
    }
}
