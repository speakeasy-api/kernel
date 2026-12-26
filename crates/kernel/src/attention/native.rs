//! Operating system notifications and the unread count. In-app toasts do not
//! depend on this module.
use super::Target;
use gpui_kit::{App, Window};

#[cfg(target_vendor = "apple")]
mod platform {
    use super::*;
    use std::ffi::{CStr, CString, c_char};
    unsafe extern "C" {
        fn kernel_notification_request();
        fn kernel_notification_send(
            title: *const c_char,
            body: *const c_char,
            target: *const c_char,
        );
        fn kernel_notification_take() -> *mut c_char;
        fn kernel_notification_badge(count: usize);
    }
    // Attention.m registers its delegate as the app finishes launching.
    pub fn init(_: &mut App) {}
    pub fn request() {
        unsafe { kernel_notification_request() }
    }
    pub fn badge(count: usize, _: &mut Window) {
        unsafe { kernel_notification_badge(count) }
    }
    pub fn send(title: &str, body: &str, target: &Target, _: &App) {
        let title = CString::new(title.replace('\0', " ")).unwrap();
        let body = CString::new(body.replace('\0', " ")).unwrap();
        let target = CString::new(serde_json::to_vec(target).unwrap()).unwrap();
        // The bridge copies all strings before returning.
        unsafe { kernel_notification_send(title.as_ptr(), body.as_ptr(), target.as_ptr()) }
    }
    pub fn take() -> Option<Target> {
        // Ownership of a strdup buffer passes to this caller.
        unsafe {
            let p = kernel_notification_take();
            if p.is_null() {
                return None;
            }
            let target = serde_json::from_slice(CStr::from_ptr(p).to_bytes()).ok();
            libc::free(p.cast());
            target
        }
    }
}

/// GPUI delivers through WinRT toasts on Windows and the freedesktop
/// notification service on Linux. Neither asks for permission. Clicks arrive
/// only while Kernel is running. GPUI has no taskbar badge, so the count goes
/// in the window title, which both taskbars show.
#[cfg(any(test, not(target_vendor = "apple")))]
#[cfg_attr(target_vendor = "apple", allow(dead_code))]
mod gpui_backend {
    use super::*;
    use gpui_kit::SystemNotification;
    use std::cell::RefCell;

    thread_local! {static OPENED: RefCell<Option<Target>> = const {RefCell::new(None)};}

    pub fn init(cx: &mut App) {
        // Windows refuses toasts from an unidentified app; set before any window.
        cx.set_app_identity(kernel_core::IDENTIFIER, "Kernel");
        cx.on_system_notification_response(|response, _| {
            if let Ok(target) = serde_json::from_str(&response.tag) {
                OPENED.set(Some(target));
            }
        });
    }
    pub fn request() {}
    pub(super) fn title(count: usize) -> String {
        match count {
            0 => "Kernel".into(),
            n => format!("({n}) Kernel"),
        }
    }
    pub fn badge(count: usize, w: &mut Window) {
        w.set_window_title(&title(count));
    }
    /// Linux notification servers read the body as markup.
    pub(super) fn escape(body: &str) -> String {
        body.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    pub fn send(title: &str, body: &str, target: &Target, cx: &App) {
        cx.show_system_notification(SystemNotification {
            // A newer notice about the same session replaces the older one
            // where the platform can. The tag comes back when it is clicked.
            tag: serde_json::to_string(target).unwrap().into(),
            title: title.to_owned().into(),
            body: if cfg!(windows) {
                body.to_owned().into()
            } else {
                escape(body).into()
            },
            actions: Vec::new(),
        });
    }
    pub fn take() -> Option<Target> {
        OPENED.take()
    }
}

#[cfg(not(target_vendor = "apple"))]
use gpui_backend as platform;
pub(super) use platform::{badge, take};

// Demo scenes show in-app alerts only.
pub(super) fn request() {
    if !crate::demo::active() {
        platform::request()
    }
}
pub(super) fn send(title: &str, body: &str, target: &Target, cx: &App) {
    if !crate::demo::active() {
        platform::send(title, body, target, cx)
    }
}

/// Call once, before opening a window.
pub(crate) fn init(cx: &mut App) {
    platform::init(cx);
}

#[cfg(test)]
mod tests {
    use super::{Target, gpui_backend as backend};
    use gpui_kit::{SystemNotificationResponse, TestAppContext};

    #[gpui_kit::test]
    fn portable_notice_opens_its_thread_when_clicked(cx: &mut TestAppContext) {
        let target = Target {
            host: "host".into(),
            network: "mesh".into(),
            key: "key".into(),
        };
        cx.update(|cx| {
            backend::init(cx);
            backend::send("Needs approval · Fix", "cat <a> && ls", &target, cx);
        });
        let shown = cx.delivered_system_notifications();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].body.as_ref(), "cat &lt;a&gt; &amp;&amp; ls");
        assert!(backend::take().is_none());
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: shown[0].tag.clone(),
            action_id: None,
        });
        cx.run_until_parked();
        let opened = backend::take().unwrap();
        assert_eq!((opened.key, opened.host), (target.key, target.host));
        assert!(backend::take().is_none());
        assert_eq!(backend::title(0), "Kernel");
        assert_eq!(backend::title(3), "(3) Kernel");
    }
}
