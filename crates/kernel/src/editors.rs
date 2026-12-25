//! Opening a file at a line in the user's own editor. Only programs of installed
//! apps are run, found by their place on disk: never `$EDITOR`, a project's
//! settings or anything inside a workspace. The path is always an argument of its
//! own, so no shell reads it, and it is always that of one file. An editor that
//! gets a folder or a project could trust it and run its tasks.
#![cfg_attr(mobile, allow(dead_code))]
use super::*;
use std::process::{Command, Stdio};

/// How a program is told where to go in the file.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Style {
    /// `-g path:line`. Without `-g`, a colon is a part of the name.
    Goto,
    /// `path:line`. A path that exists is taken as it is.
    Colon,
    /// `path:line`, and a number after a colon is always a line.
    Suffix,
    /// `--line line path`
    Line,
    /// `-t path`, for the text editor of the system, which gets no line.
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Editor {
    pub name: &'static str,
    program: PathBuf,
    style: Style,
}

impl Editor {
    /// Nothing if the program would take the path for something else.
    fn arguments(&self, path: &str, line: Option<usize>) -> Option<Vec<String>> {
        // A full path cannot be an option, whatever the names in it are.
        if !path.starts_with('/') {
            return None;
        }
        let colon = path.contains(':');
        let path = path.to_owned();
        Some(match (self.style, line) {
            (Style::Suffix, _) if colon => return None,
            (Style::Goto, Some(line)) if !colon => vec!["-g".into(), format!("{path}:{line}")],
            (Style::Colon | Style::Suffix, Some(line)) if !colon => vec![format!("{path}:{line}")],
            (Style::Line, Some(line)) => vec!["--line".into(), line.to_string(), path],
            (Style::Text, _) => vec!["-t".into(), path],
            _ => vec![path],
        })
    }
}

/// Whether an editor could open more than this file. These describe a project,
/// and editors open the project instead of the text.
fn describes_project(path: &str) -> bool {
    path.to_ascii_lowercase().split('/').any(|name| {
        name == "package.swift"
            || [
                ".code-workspace",
                ".sublime-project",
                ".sublime-workspace",
                ".xcodeproj",
                ".xcworkspace",
                ".playground",
                ".swiftpm",
            ]
            .iter()
            .any(|end| name.ends_with(end))
    })
}

#[derive(Default)]
pub(super) struct Editors {
    /// Installed editors, with those that are running first.
    pub found: Vec<Editor>,
    #[cfg(test)]
    pub opened: Vec<(PathBuf, Vec<String>)>,
}

#[cfg(test)]
pub(super) fn sample() -> Vec<Editor> {
    let editor = |name, program: &str, style| Editor {
        name,
        program: program.into(),
        style,
    };
    vec![
        editor("Cursor", "/Applications/Cursor.app/cursor", Style::Goto),
        editor("Zed", "/Applications/Zed.app/cli", Style::Colon),
    ]
}

/// Apps with the program that opens a file at a line. General editors first,
/// because a machine can have Xcode without anybody using it as an editor.
#[cfg(target_os = "macos")]
const APPS: [(&str, &str, &str, Style); 5] = [
    (
        "VS Code",
        "Visual Studio Code",
        "Contents/Resources/app/bin/code",
        Style::Goto,
    ),
    (
        "Cursor",
        "Cursor",
        "Contents/Resources/app/bin/cursor",
        Style::Goto,
    ),
    ("Zed", "Zed", "Contents/MacOS/cli", Style::Colon),
    (
        "Sublime Text",
        "Sublime Text",
        "Contents/SharedSupport/bin/subl",
        Style::Suffix,
    ),
    (
        "Xcode",
        "Xcode",
        "Contents/Developer/usr/bin/xed",
        Style::Line,
    ),
];

/// Look in the places where the user installs apps, and nowhere else. An app that
/// a project contains is never found, even if the system has noticed it.
#[cfg(target_os = "macos")]
fn installed() -> Vec<Editor> {
    use std::ffi::{CString, c_char};
    unsafe extern "C" {
        fn kernel_app_running(bundle: *const c_char) -> bool;
    }
    let home = std::env::home_dir().map(|home| home.join("Applications"));
    let places: Vec<_> = std::iter::once(PathBuf::from("/Applications"))
        .chain(home)
        .collect();
    let mut found: Vec<_> = APPS
        .into_iter()
        .filter_map(|(name, app, program, style)| {
            let mut bundles = places.iter().map(|place| place.join(format!("{app}.app")));
            let bundle = bundles.find(|b| b.join(program).is_file())?;
            let running = CString::new(bundle.to_str()?).ok()?;
            // SAFETY: an AppKit query on the main thread, which copies the string.
            let running = unsafe { kernel_app_running(running.as_ptr()) };
            let program = bundle.join(program);
            Some((
                running,
                Editor {
                    name,
                    program,
                    style,
                },
            ))
        })
        .collect();
    found.sort_by_key(|(running, _)| !running);
    found.into_iter().map(|(_, editor)| editor).collect()
}

/// Look where packages and the user install programs. The search path could lead
/// into a project.
#[cfg(target_os = "linux")]
fn installed() -> Vec<Editor> {
    let own = std::env::home_dir().map(|home| home.join(".local/bin"));
    let folders: Vec<_> = ["/usr/bin", "/usr/local/bin", "/snap/bin"]
        .into_iter()
        .map(PathBuf::from)
        .chain(own.clone())
        .collect();
    let mut found: Vec<Editor> = vec![];
    for (name, program, style) in [
        ("VS Code", "code", Style::Goto),
        ("Zed", "zeditor", Style::Colon),
        ("Zed", "zedit", Style::Colon),
        ("Zed", "zed", Style::Colon),
        ("Sublime Text", "subl", Style::Suffix),
    ] {
        let program = folders
            .iter()
            // Elsewhere, `zed` can be the event daemon of ZFS.
            .filter(|folder| program != "zed" || Some(*folder) == own.as_ref())
            .map(|folder| folder.join(program))
            .find(|p| p.is_file());
        if let Some(program) = program
            && found.iter().all(|e| e.name != name)
        {
            found.push(Editor {
                name,
                program,
                style,
            });
        }
    }
    found
}

/// On Windows these programs are batch files, which a shell would have to read.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn installed() -> Vec<Editor> {
    vec![]
}

/// Start the program and learn whether it could do it. Some of them stay until
/// the editor quits, so this has a thread of its own.
fn launch(
    program: PathBuf,
    args: Vec<String>,
) -> tokio::sync::oneshot::Receiver<Result<(), String>> {
    let (done, result) = tokio::sync::oneshot::channel();
    let mut command = Command::new(program);
    command
        .args(args)
        // The folder of a project can hold settings that a program would read.
        .current_dir(std::env::temp_dir())
        // Set in a terminal of VS Code, and leads to the machine that it is on.
        .env_remove("VSCODE_IPC_HOOK_CLI")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    std::thread::spawn(move || {
        let status = command.status().map_err(|e| e.to_string());
        let _ = done.send(status.and_then(|status| {
            if status.success() {
                Ok(())
            } else {
                Err(format!("The editor reported a problem ({status})."))
            }
        }));
    });
    result
}

impl Kernel {
    /// Editors come and go while Kernel runs, so look when one can be offered.
    pub(super) fn find_editors(&mut self) {
        if cfg!(any(test, mobile)) {
            return;
        }
        self.editors.found = if demo::active() {
            let editor = |name, style| Editor {
                name,
                program: PathBuf::new(),
                style,
            };
            vec![editor("Cursor", Style::Goto), editor("Zed", Style::Colon)]
        } else {
            installed()
        };
    }

    /// The one that was chosen, or else one that is running, or the first. A Mac
    /// always has a text editor. Elsewhere, what opens a file could run it.
    pub(super) fn editor(&self) -> Option<Editor> {
        let chosen = &self.catalog.settings.editor;
        let found = &self.editors.found;
        found
            .iter()
            .find(|e| e.name == chosen)
            .or_else(|| found.first())
            .cloned()
            .or_else(|| {
                cfg!(target_os = "macos").then(|| Editor {
                    name: "text editor",
                    program: "/usr/bin/open".into(),
                    style: Style::Text,
                })
            })
    }

    /// What `open_in_editor` does for a file of this session. A phone has nothing to offer.
    pub(super) fn edit_label(&self, key: &str) -> Option<SharedString> {
        let entry = self.catalog.get(key).filter(|_| cfg!(desktop))?;
        let editor = self.editor().filter(|_| entry.host.is_empty());
        Some(editor.map_or_else(
            || "Copy path".into(),
            |editor| format!("Open in {}", editor.name).into(),
        ))
    }

    /// Open a file in the user's editor. The place of one that no editor here can
    /// open goes to the clipboard, to use somewhere else.
    pub(super) fn open_in_editor(
        &mut self,
        key: &str,
        path: &str,
        line: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.catalog.get(key).filter(|_| cfg!(desktop)) else {
            return;
        };
        cx.notify();
        let copy = |app: &mut Self, why: String, cx: &mut Context<Self>| {
            let place = line.map_or_else(|| path.to_owned(), |line| format!("{path}:{line}"));
            cx.write_to_clipboard(ClipboardItem::new_string(place));
            app.inform(None, format!("Path copied. {why}"));
        };
        if !entry.host.is_empty() {
            let machine = self.machine_name(&entry.host);
            let why =
                format!("The file is on {machine}, so an editor on this computer can’t open it.");
            return copy(self, why, cx);
        }
        if demo::active() {
            self.warn(None, "Demo mode does not open other apps.");
            return;
        }
        // An editor would offer to create a missing file, and a link can lead to
        // a folder or a project.
        let real = std::fs::canonicalize(path).ok().filter(|p| p.is_file());
        if real.is_none() && !cfg!(test) {
            self.warn(None, "This file is no longer on disk.");
            return;
        }
        let Some(editor) = self.editor() else {
            return copy(self, "Kernel found no editor to open it.".into(), cx);
        };
        if describes_project(path) || real.is_some_and(|p| describes_project(&p.to_string_lossy()))
        {
            let why = "An editor could open the whole project instead of this file.";
            return copy(self, why.into(), cx);
        }
        let Some(args) = editor.arguments(path, line) else {
            let why = format!("{} can’t open a file with this name.", editor.name);
            return copy(self, why, cx);
        };
        #[cfg(test)]
        self.editors
            .opened
            .push((editor.program.clone(), args.clone()));
        if cfg!(test) {
            return;
        }
        let name = editor.name;
        let result = launch(editor.program, args);
        cx.spawn(async move |this, cx| {
            let Ok(Err(error)) = result.await else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                app.fail(None, &format!("Could not open {name}."), &error);
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Editor, Style, describes_project};

    const ALL: [Style; 5] = [
        Style::Goto,
        Style::Colon,
        Style::Suffix,
        Style::Line,
        Style::Text,
    ];

    fn args(style: Style, path: &str, line: Option<usize>) -> Option<Vec<String>> {
        let editor = Editor {
            name: "",
            program: "/bin/editor".into(),
            style,
        };
        editor.arguments(path, line)
    }

    #[test]
    fn a_path_is_always_one_argument() {
        // Only a colon has a meaning, so the rest arrives as it is.
        for path in [
            "/w/a b; rm -rf $(x).rs",
            "/w/-rf.rs",
            "/w/--goto",
            "/-n/--add",
            "/w/a#L3.rs",
            "/w/a#3",
            "/w/a%23b.rs",
            "/w/a(3).rs",
        ] {
            let at = format!("{path}:7");
            let line = Some(7);
            assert_eq!(args(Style::Goto, path, line).unwrap(), ["-g", &at]);
            assert_eq!(args(Style::Colon, path, line).unwrap(), [at.as_str()]);
            assert_eq!(args(Style::Suffix, path, line).unwrap(), [at.as_str()]);
            assert_eq!(
                args(Style::Line, path, line).unwrap(),
                ["--line", "7", path]
            );
            assert_eq!(args(Style::Text, path, line).unwrap(), ["-t", path]);
            for style in [Style::Goto, Style::Colon, Style::Suffix, Style::Line] {
                assert_eq!(args(style, path, None).unwrap(), [path]);
            }
        }
    }

    #[test]
    fn a_colon_in_a_name_is_never_a_line() {
        for path in ["/w/a:3", "/w/a:3:4", "/w/a:3:4.rs", "/w:9/a.rs", "/w/a:"] {
            for line in [None, Some(7)] {
                // The right file without the line, and not another file.
                assert_eq!(args(Style::Goto, path, line).unwrap(), [path]);
                assert_eq!(args(Style::Colon, path, line).unwrap(), [path]);
                assert_eq!(args(Style::Suffix, path, line), None);
                assert_eq!(args(Style::Text, path, line).unwrap(), ["-t", path]);
            }
            let lined = args(Style::Line, path, Some(7)).unwrap();
            assert_eq!(lined, ["--line", "7", path]);
        }
    }

    #[test]
    fn only_a_full_path_reaches_an_editor() {
        for path in [
            "",
            "-g",
            "--add",
            "-",
            "a.rs",
            "./a.rs",
            "zed://x",
            "file:///w/a",
        ] {
            for style in ALL {
                assert_eq!(args(style, path, Some(7)), None, "{path}");
                assert_eq!(args(style, path, None), None, "{path}");
            }
        }
    }

    #[test]
    fn a_file_that_stands_for_a_project_is_known() {
        for path in [
            "/w/app.code-workspace",
            "/w/.code-workspace",
            "/w/App.CODE-WORKSPACE",
            "/w/a.sublime-project",
            "/w/Package.swift",
            "/w/A.xcodeproj/project.pbxproj",
            "/w/A.xcworkspace/contents.xcworkspacedata",
        ] {
            assert!(describes_project(path), "{path}");
        }
        for path in [
            "/w/a.rs",
            "/w/Package.swift.md",
            "/w/code-workspace",
            "/w/x.json",
        ] {
            assert!(!describes_project(path), "{path}");
        }
    }
}
