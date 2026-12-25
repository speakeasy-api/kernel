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
        _ => "file",
    }
}

pub(super) fn external(path: &str) -> Result<(), String> {
    #[cfg(desktop)]
    {
        let path = std::path::Path::new(path);
        if !path.is_absolute() || !path.is_file() {
            return Err("Could not open file externally.".into());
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

pub(super) fn html_preview(text: &str) -> Result<(), String> {
    #[cfg(target_vendor = "apple")]
    {
        unsafe extern "C" {
            fn kernel_preview_html(bytes: *const u8, len: usize) -> bool;
        }
        // The platform copies UTF-8 synchronously and presents on the UI thread.
        if unsafe { kernel_preview_html(text.as_ptr(), text.len()) } {
            return Ok(());
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = text;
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
