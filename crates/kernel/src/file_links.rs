//! The link parser leaves only literal hashes and percent signs escaped.
//! Resolve against the session host's path syntax, never the UI process's cwd.
pub(super) fn resolve(cwd: &str, target: &str) -> Option<String> {
    let raw = target
        .split('#')
        .next()?
        .replace("%23", "#")
        .replace("%25", "%");
    let path = raw.strip_prefix("file://").unwrap_or(&raw);
    if path.is_empty()
        || path.starts_with("//")
        || path.contains(['\0', '\\'])
        || (target.starts_with("file://") && !path.starts_with('/'))
    {
        return None;
    }
    let absolute = if path.starts_with('/') || drive(path) {
        path.to_owned()
    } else {
        if cwd.is_empty() || path.contains(':') {
            return None;
        }
        format!("{}/{}", cwd.replace('\\', "/"), path)
    };
    let absolute = absolute
        .strip_prefix('/')
        .filter(|s| drive(s))
        .unwrap_or(&absolute);
    let (root, tail) = if drive(absolute) {
        absolute.split_at(3)
    } else {
        ("/", absolute.strip_prefix('/')?)
    };
    let mut components = Vec::new();
    for part in tail.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                components.pop();
            }
            name => components.push(name),
        }
    }
    Some(format!("{root}{}", components.join("/")))
}
fn drive(path: &str) -> bool {
    path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && path.get(1..3) == Some(":/")
}

pub(super) fn kind(path: &str) -> &'static str {
    match path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg") => "image",
        Some("htm" | "html") => "html",
        Some("pdf") => "pdf",
        Some("wav" | "mp3") => "audio",
        _ => "file",
    }
}

/// Files that Kernel has no preview for, but another app has.
pub(super) fn external_only(path: &str) -> bool {
    matches!(kind(path), "pdf" | "audio")
        || matches!(
            path.rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase())
                .as_deref(),
            Some(
                "zip"
                    | "gz"
                    | "tar"
                    | "dmg"
                    | "mp4"
                    | "mov"
                    | "webm"
                    | "avi"
                    | "doc"
                    | "docx"
                    | "xls"
                    | "xlsx"
                    | "ppt"
                    | "pptx"
                    | "woff"
                    | "woff2"
                    | "ttf"
            )
        )
}

/// Whether the default app shows this file. A script or a program would run, so
/// only what is known to be a document counts.
pub(super) fn viewable(path: &str) -> bool {
    external_only(path) || matches!(kind(path), "image" | "html")
}

pub(super) fn external(path: &str) -> Result<(), String> {
    #[cfg(desktop)]
    {
        if crate::demo::active() {
            return Err("Demo mode does not open other apps.".into());
        }
        let path = std::path::Path::new(path);
        if !path.is_absolute() || !path.is_file() {
            return Err("Could not open file externally.".into());
        }
        // The system follows a link to what it stands for.
        let real = path.canonicalize().map_err(|e| e.to_string())?;
        if ![path, &real].iter().all(|p| viewable(&p.to_string_lossy())) {
            return Err("Kernel doesn’t open this kind of file in other apps, because it could run instead.".into());
        }
        #[cfg(target_os = "macos")]
        let opener = "open";
        #[cfg(target_os = "windows")]
        let opener = "explorer.exe";
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let opener = "xdg-open";
        let mut child = std::process::Command::new(opener)
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
    #[cfg(mobile)]
    {
        let _ = path;
        Err("This file belongs to a remote machine.".into())
    }
}

// iOS presents its own sheet because GPUI only embeds native views on macOS.
pub(super) fn html_preview(
    text: &str,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
) -> Result<Option<gpui_kit::NativeView>, String> {
    #[cfg(target_os = "macos")]
    {
        use std::{ffi::c_void, ptr::NonNull};
        unsafe extern "C" {
            fn kernel_preview_html(bytes: *const u8, len: usize) -> *mut c_void;
            fn kernel_release_preview(view: *mut c_void);
        }
        // WebKit copies the text and returns a retained, unattached NSView.
        if let Some(view) = NonNull::new(unsafe { kernel_preview_html(text.as_ptr(), text.len()) })
        {
            // GPUI takes its own retain on success. Balance ours in either case.
            let attached = unsafe { gpui_kit::NativeView::new(view, window, cx) };
            unsafe { kernel_release_preview(view.as_ptr()) };
            return attached.map(Some).map_err(|error| error.to_string());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (text, window, cx);
    #[cfg(target_os = "ios")]
    {
        unsafe extern "C" {
            fn kernel_preview_html(bytes: *const u8, len: usize) -> bool;
        }
        if unsafe { kernel_preview_html(text.as_ptr(), text.len()) } {
            return Ok(None);
        }
    }
    Err("Could not open HTML preview.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_on_the_session_host() {
        assert_eq!(
            resolve("/a/b", "../lib.rs#L7-L10").as_deref(),
            Some("/a/lib.rs")
        );
        assert_eq!(resolve("C:\\src", "x.md").as_deref(), Some("C:/src/x.md"));
        assert_eq!(
            resolve("", "file:///tmp/a.pdf").as_deref(),
            Some("/tmp/a.pdf")
        );
        for bad in [
            "//host/file",
            "file://host/a",
            "javascript:bad",
            "#L2",
            "a\0b",
        ] {
            assert!(resolve("/root", bad).is_none());
        }
    }
}
