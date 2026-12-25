//! One table of shortcuts. Key bindings, the macOS menu bar, tooltips, the
//! palette and the shortcut list all read it, so they cannot disagree.
use super::*;
use gpui_kit::base::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use palette::{Command, SessionAction};

const APPLE: bool = cfg!(target_vendor = "apple");

#[derive(Clone, PartialEq, Action)]
#[action(namespace = kernel, no_json)]
struct Run(Command);

pub(super) struct Shortcut {
    command: Command,
    // The first key is shown. The rest are alternatives.
    keys: &'static [&'static str],
    label: &'static str,
    group: &'static str,
}

macro_rules! primary {
    ($key:literal) => {
        if APPLE {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

// macOS reserves ⌃K, ⌃T and ⌃Y for kill-line, transpose and yank in text fields,
// and Ctrl+Y is redo elsewhere, so none of them may be bound here.
pub(super) fn all() -> Vec<Shortcut> {
    let mut list = Vec::new();
    let mut add = |command, label, group, keys| {
        list.push(Shortcut {
            command,
            keys,
            label,
            group,
        })
    };
    const GENERAL: &str = "General";
    const SESSIONS: &str = "Move between sessions";
    const SESSION: &str = "This session";
    add(
        Command::Panel(Panel::Search),
        "Search sessions, messages and commands",
        GENERAL,
        const { &[primary!("k")] },
    );
    add(
        Command::Panel(Panel::Workspace),
        "New session",
        GENERAL,
        const { &[primary!("n")] },
    );
    add(
        Command::Panel(Panel::Settings),
        "Settings",
        GENERAL,
        const { &[primary!(",")] },
    );
    add(
        Command::Panel(Panel::Shortcuts),
        "Keyboard shortcuts",
        GENERAL,
        const { &[primary!("/")] },
    );
    add(
        Command::Sidebar,
        "Show or hide the sidebar",
        GENERAL,
        const { &[primary!("\\")] },
    );
    add(
        Command::Region(true),
        "Go to the next part: sidebar, conversation, request, composer, changes",
        GENERAL,
        &["f6"],
    );
    add(
        Command::Region(false),
        "Go to the previous part",
        GENERAL,
        &["shift-f6"],
    );
    add(
        Command::Waiting,
        "Next session that needs you, then the next unread one",
        SESSIONS,
        const { &[primary!("j")] },
    );
    // AppKit reports ⇧⌘] as ⌘}, and the menu bar shows the first form.
    add(
        Command::Step(true),
        "Next session in the sidebar",
        SESSIONS,
        if APPLE {
            &["cmd-shift-]", "cmd-}", "ctrl-tab"]
        } else {
            &["ctrl-tab"]
        },
    );
    add(
        Command::Step(false),
        "Previous session in the sidebar",
        SESSIONS,
        if APPLE {
            &["cmd-shift-[", "cmd-{", "ctrl-shift-tab"]
        } else {
            &["ctrl-shift-tab"]
        },
    );
    const JUMPS: [&[&str]; 9] = [
        &[primary!("1")],
        &[primary!("2")],
        &[primary!("3")],
        &[primary!("4")],
        &[primary!("5")],
        &[primary!("6")],
        &[primary!("7")],
        &[primary!("8")],
        &[primary!("9")],
    ];
    for (index, keys) in JUMPS.into_iter().enumerate() {
        add(
            Command::Jump(index),
            if APPLE {
                "Open a session by its number (hold ⌘ to see them)"
            } else {
                "Open a session by its number (hold Ctrl to see them)"
            },
            SESSIONS,
            keys,
        );
    }
    add(
        Command::Answer,
        "Go to the request, then to the next one",
        SESSION,
        const { &[primary!("shift-j")] },
    );
    add(
        Command::Find,
        "Find in conversation",
        SESSION,
        const { &[primary!("f")] },
    );
    add(
        Command::FindStep(true),
        "Next match",
        SESSION,
        if APPLE { &["cmd-g"] } else { &["f3"] },
    );
    add(
        Command::FindStep(false),
        "Previous match",
        SESSION,
        if APPLE {
            &["cmd-shift-g"]
        } else {
            &["shift-f3"]
        },
    );
    add(
        Command::Changes,
        "Review workspace changes",
        SESSION,
        const { &[primary!("shift-d")] },
    );
    add(
        Command::Copy,
        "Copy the last reply",
        SESSION,
        const { &[primary!("shift-c")] },
    );
    add(
        Command::Thoughts,
        "Expand or fold thoughts",
        SESSION,
        const { &[primary!("shift-t")] },
    );
    add(
        Command::Roster,
        "Show or hide agents and tasks",
        SESSION,
        &["ctrl-r"],
    );
    add(
        Command::Session(SessionAction::Rename, None),
        "Rename",
        SESSION,
        const { &[primary!("shift-r")] },
    );
    if cfg!(target_os = "macos") {
        for (command, label, keys) in [
            (Command::Hide, "Hide Kernel", &["cmd-h"]),
            (Command::HideOthers, "Hide other apps", &["cmd-alt-h"]),
            (Command::Minimize, "Minimize", &["cmd-m"]),
            (
                Command::FullScreen,
                "Enter or exit full screen",
                &["ctrl-cmd-f"],
            ),
            (Command::CloseView, "Close what is open", &["cmd-w"]),
            (Command::Quit, "Quit Kernel", &["cmd-q"]),
        ] {
            add(command, label, "Window", keys);
        }
    }
    list
}

fn format_for(keys: &str, apple: bool) -> String {
    let mut parts: Vec<&str> = keys.split('-').collect();
    let key = parts.pop().unwrap_or_default();
    let mut text = String::new();
    // Apple's order is ⌃⌥⇧⌘. Elsewhere it is Ctrl+Alt+Shift.
    for (name, symbol, word) in [
        ("ctrl", "⌃", "Ctrl"),
        ("alt", "⌥", "Alt"),
        ("shift", "⇧", "Shift"),
        ("cmd", "⌘", if cfg!(windows) { "Win" } else { "Super" }),
    ] {
        if parts.contains(&name) {
            text.push_str(if apple { symbol } else { word });
            if !apple {
                text.push('+');
            }
        }
    }
    text.push_str(match (key, apple) {
        ("enter", true) => "↵",
        ("enter", false) => "Enter",
        ("escape", _) => "Esc",
        ("tab", true) => "⇥",
        ("tab", false) => "Tab",
        ("up", _) => "↑",
        ("down", _) => "↓",
        ("pageup", _) => "Page Up",
        ("pagedown", _) => "Page Down",
        ("home", _) => "Home",
        ("end", _) => "End",
        _ => return text + &key.to_uppercase(),
    });
    text
}

/// Write a keystroke such as `shift-enter` the way this platform does.
pub(super) fn format(keys: &str) -> String {
    format_for(keys, APPLE)
}

/// The shortcut to show for a command, or nothing if it has none.
pub(super) fn keys(command: &Command) -> String {
    keys_in(&all(), command)
}
pub(super) fn keys_in(list: &[Shortcut], command: &Command) -> String {
    list.iter()
        .find(|s| s.command == *command)
        .map(|s| format(s.keys[0]))
        .unwrap_or_default()
}

/// Tooltip text for an icon that runs a command.
pub(super) fn tip(label: &str, command: &Command) -> String {
    format!("{label} ({})", keys(command))
}

/// Everything the shortcut list shows, including keys handled by the editor.
fn reference() -> Vec<(&'static str, String, String)> {
    let mut rows: Vec<_> = all()
        .into_iter()
        .filter(|s| !matches!(s.command, Command::Jump(1..)))
        .map(|s| {
            let keys = if s.command == Command::Jump(0) {
                format!("{} – {}", format(s.keys[0]), format(primary!("9")))
            } else {
                format(s.keys[0])
            };
            (s.group, s.label.to_owned(), keys)
        })
        .collect();
    for (label, keys) in [
        ("Send, or steer a running turn", "enter"),
        (
            "Send after this turn, when the agent could take it now",
            if cfg!(target_vendor = "apple") {
                "cmd-enter"
            } else {
                "ctrl-enter"
            },
        ),
        ("New line", "shift-enter"),
        (
            "Refuse the request and send your message instead",
            if cfg!(target_vendor = "apple") {
                "cmd-enter"
            } else {
                "ctrl-enter"
            },
        ),
        ("Recall an earlier prompt", "up"),
        ("Clear the draft", "ctrl-c"),
        ("Close what is open, or stop the turn", "escape"),
        ("Edit the next queued message", "f2"),
        ("Scroll up a page", "pageup"),
        ("Scroll down a page", "pagedown"),
        ("Go to the start of the conversation", "ctrl-home"),
        ("Go to the end of the conversation", "ctrl-end"),
    ] {
        rows.push(("Conversation", label.into(), format(keys)));
    }
    // These work only while the request has the keyboard.
    for (label, keys) in [
        ("Allow once", "y"),
        ("Reject", "n"),
        ("Always allow, then confirm with Enter", "a"),
        ("Scroll up", "up"),
        ("Scroll down", "down"),
        ("Send your answer to a question", "enter"),
        ("Cancel the request, or dismiss the question", "escape"),
    ] {
        rows.push(("Answer a request", label.into(), format(keys)));
    }
    rows.push((
        "Answer a request",
        "Choose an answer".into(),
        "1 – 9".into(),
    ));
    // These work only while the session list has the keyboard.
    for (label, keys) in [
        ("Move between the rows", ["up", "down"]),
        ("Fold or show a project or a family", ["left", "right"]),
    ] {
        let keys = keys.map(format).join(" ");
        rows.push(("Session list", label.into(), keys));
    }
    for (label, keys) in [
        ("Open the session", "enter"),
        ("Go to the actions of the row", "tab"),
    ] {
        rows.push(("Session list", label.into(), format(keys)));
    }
    // These work only while the changes have the keyboard.
    const REVIEW: &str = "Review changes";
    for (label, keys) in [
        ("Fold or show the file", ["left", "right"]),
        ("Next or previous file", ["]", "["]),
        ("Next or previous change", ["n", "p"]),
        ("Pick a line, and more with Shift", ["down", "up"]),
    ] {
        let keys = keys.map(format).join("  ");
        rows.push((REVIEW, label.into(), keys));
    }
    for (label, keys) in [
        ("Add the picked lines to your message", "enter"),
        ("Mark the file as viewed, and go on", "v"),
        ("Open the file in your editor", "e"),
        ("Clear the picked lines, or close", "escape"),
    ] {
        rows.push((REVIEW, label.into(), format(keys)));
    }
    rows.push((
        "New session",
        "Start from any field".into(),
        format(workspace::START),
    ));
    rows.push((
        "Conversation",
        "Open a file link in your editor".into(),
        format!("{}click", if APPLE { "⌘ " } else { "Ctrl+" }),
    ));
    rows.push(("Conversation", "Commands".into(), "/".into()));
    rows.push(("Conversation", "Mention a file".into(), "@".into()));
    rows
}

pub(super) fn list() -> Div {
    let mut body = col().w_full().px(px(10.)).pb(px(10.));
    let mut previous = "";
    for (group, label, keys) in reference() {
        if group != previous {
            body = body.child(settings::caption(group).mt(px(14.)).mb(px(4.)));
            previous = group;
        }
        body = body.child(
            row()
                .min_h(px(28.))
                .gap(px(16.))
                .justify_between()
                .child(div().min_w_0().child(label))
                .child(mono().flex_none().text_color(rgb(MUTED)).child(keys)),
        );
    }
    body
}

/// Bind the table and install the menu bar. Actions are handled globally, so
/// they work whatever has focus, including nothing.
pub(super) fn init(kernel: WeakEntity<Kernel>, window: AnyWindowHandle, cx: &mut App) {
    cx.bind_keys(all().into_iter().flat_map(|s| {
        s.keys
            .iter()
            .map(move |keys| KeyBinding::new(keys, Run(s.command.clone()), None))
    }));
    cx.on_action(move |Run(command): &Run, cx| {
        let command = command.clone();
        let kernel = kernel.clone();
        // The window is already borrowed while it dispatches a keystroke.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, w, cx| {
                kernel.update(cx, |app, cx| app.run(command, w, cx))
            });
        });
    });
    if cfg!(target_os = "macos") {
        cx.set_menus(menus());
    }
}

fn menus() -> Vec<Menu> {
    let item = |name: &'static str, command| MenuItem::action(name, Run(command));
    let session = |name, action| item(name, Command::Session(action, None));
    vec![
        Menu::new("Kernel").items([
            item("Settings…", Command::Panel(Panel::Settings)),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            item("Hide Kernel", Command::Hide),
            item("Hide Others", Command::HideOthers),
            item("Show All", Command::ShowAll),
            MenuItem::separator(),
            item("Quit Kernel", Command::Quit),
        ]),
        Menu::new("File").items([
            item("New Session…", Command::Panel(Panel::Workspace)),
            item("Machines…", Command::Panel(Panel::Machines)),
            MenuItem::separator(),
            item("Archived Sessions…", Command::Panel(Panel::Archive)),
            MenuItem::separator(),
            item("Close View", Command::CloseView),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            item("Search…", Command::Panel(Panel::Search)),
            MenuItem::separator(),
            item("Find in Conversation…", Command::Find),
            item("Find Next", Command::FindStep(true)),
            item("Find Previous", Command::FindStep(false)),
            MenuItem::separator(),
            item("Go to Next Part of Window", Command::Region(true)),
            item("Go to Previous Part of Window", Command::Region(false)),
            MenuItem::separator(),
            item("Show or Hide Sidebar", Command::Sidebar),
            item("Show or Hide Agents and Tasks", Command::Roster),
            item("Expand or Fold Thoughts", Command::Thoughts),
            MenuItem::separator(),
            item("Enter or Exit Full Screen", Command::FullScreen),
        ]),
        Menu::new("Session").items([
            item("Next Waiting Session", Command::Waiting),
            item("Go to Request", Command::Answer),
            item("Next Session", Command::Step(true)),
            item("Previous Session", Command::Step(false)),
            MenuItem::separator(),
            item("Review Workspace Changes…", Command::Changes),
            item("Copy Last Reply", Command::Copy),
            MenuItem::separator(),
            session("Pin or Unpin", SessionAction::Pin),
            session("Rename…", SessionAction::Rename),
            session("Fork", SessionAction::Fork),
            session("Archive", SessionAction::Archive),
            session("End Agent or Reconnect", SessionAction::Connection),
        ]),
        Menu::new("Window").items([
            item("Minimize", Command::Minimize),
            item("Zoom", Command::Zoom),
        ]),
        Menu::new("Help").items([item("Keyboard Shortcuts", Command::Panel(Panel::Shortcuts))]),
    ]
}

#[cfg(test)]
mod tests {
    use super::{Command, HashSet, Keystroke, MenuItem, all, format_for, menus};

    #[test]
    fn keys_read_naturally_on_each_platform() {
        assert_eq!(format_for("cmd-shift-]", true), "⇧⌘]");
        assert_eq!(format_for("cmd-alt-h", true), "⌥⌘H");
        assert_eq!(format_for("shift-enter", true), "⇧↵");
        assert_eq!(format_for("ctrl-k", false), "Ctrl+K");
        assert_eq!(format_for("ctrl-shift-tab", false), "Ctrl+Shift+Tab");
        assert_eq!(format_for("shift-enter", false), "Shift+Enter");
        assert_eq!(format_for("ctrl-\\", false), "Ctrl+\\");
        assert_eq!(format_for("shift-f6", true), "⇧F6");
    }

    #[test]
    fn shortcuts_parse_are_unique_and_leave_text_editing_alone() {
        let mut seen = HashSet::new();
        for shortcut in all() {
            for keys in shortcut.keys {
                assert!(Keystroke::parse(keys).is_ok(), "{keys}");
                assert!(seen.insert(*keys), "{keys} is bound twice");
            }
        }
        #[cfg(target_vendor = "apple")]
        for keys in [
            "ctrl-k", "ctrl-a", "ctrl-e", "ctrl-f", "ctrl-b", "ctrl-n", "ctrl-p",
        ] {
            assert!(!seen.contains(keys), "{keys} edits text on macOS");
        }
        for keys in ["ctrl-t", "ctrl-y", "ctrl-z", "ctrl-c", "ctrl-x", "ctrl-v"] {
            assert!(!seen.contains(keys), "{keys} edits text");
        }
    }

    #[test]
    fn every_panel_and_navigation_shortcut_is_in_the_menu_bar() {
        let mut commands = Vec::new();
        for menu in menus() {
            for item in menu.items {
                if let MenuItem::Action { action, .. } = item
                    && let Some(run) = action.as_any().downcast_ref::<super::Run>()
                {
                    commands.push(run.0.clone());
                }
            }
        }
        for shortcut in all() {
            assert!(
                matches!(shortcut.command, Command::Jump(_))
                    || commands.contains(&shortcut.command),
                "{} is missing from the menus",
                shortcut.label
            );
        }
    }
}
