//! Keyboard focus for dialogs. Tab stays inside the open one, and closing it
//! returns to the control that opened it.
use gpui_kit::{prelude::*, *};

pub(super) struct Focus {
    pub handle: FocusHandle,
    back: Option<FocusHandle>,
}

impl Focus {
    pub fn new(cx: &mut App) -> Self {
        Self {
            handle: cx.focus_handle(),
            back: None,
        }
    }
    /// Remember where the user was. One dialog can lead to another.
    pub fn remember(&mut self, w: &Window, cx: &App) {
        if self.back.is_none() {
            self.back = w.focused(cx);
        }
    }
    /// The page behind changed, so the old place no longer applies.
    pub fn forget(&mut self) {
        self.back = None;
    }
    /// Go back, unless that control has gone or was only the window itself.
    pub fn restore(&mut self, root: &FocusHandle, w: &mut Window, cx: &mut App) -> bool {
        let Some(back) = self
            .back
            .take()
            .filter(|back| back != root && root.contains(back, w))
        else {
            return false;
        };
        w.focus(&back, cx);
        true
    }
    /// `layer` covers the window and holds everything reachable while it is open.
    pub fn layer(&self, title: impl Into<SharedString>, layer: Div) -> impl IntoElement {
        use gpui_kit::base::FocusTrapElement;
        layer
            .id("dialog-layer")
            .role(Role::Dialog)
            .aria_label(title)
            .focus_trap("dialog", &self.handle)
    }
}

#[cfg(test)]
mod tests {
    use super::Focus;
    use crate::ui;
    use gpui_kit::{
        Context, FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext,
        VisualTestContext, Window, div, prelude::*, px,
    };

    struct Shell {
        root: FocusHandle,
        opener: FocusHandle,
        focus: Focus,
        open: bool,
    }
    impl Render for Shell {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let button = |id: &'static str| ui::button(id, id, ui::Kind::Quiet).h(px(20.));
            div()
                .size_full()
                .track_focus(&self.root)
                .child(button("sidebar"))
                .child(
                    div()
                        .id("opener")
                        .size(px(20.))
                        .track_focus(&self.opener)
                        .tab_index(0),
                )
                .when(self.open, |el| {
                    el.child(self.focus.layer(
                        "Rename",
                        div().size_full().child(button("one")).child(button("two")),
                    ))
                })
                .child(button("behind"))
        }
    }
    fn tab(cx: &mut VisualTestContext, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke });
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn tab_stays_in_the_dialog_and_closing_returns_to_the_opener(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut shell = None;
        let window = cx.add_window(|w, cx| {
            let view = cx.new(|cx| Shell {
                root: cx.focus_handle(),
                opener: cx.focus_handle(),
                focus: Focus::new(cx),
                open: false,
            });
            shell = Some(view.clone());
            gpui_kit::component::Root::new(view, w, cx)
        });
        let shell = shell.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        shell.update_in(&mut cx, |s, w, cx| {
            w.focus(&s.opener, cx);
            s.focus.remember(w, cx);
            s.open = true;
            w.focus(&s.focus.handle, cx);
            // A second dialog opened from the first keeps the original place.
            s.focus.remember(w, cx);
            cx.notify();
        });
        cx.run_until_parked();
        let mut seen = Vec::new();
        for key in ["tab", "tab", "tab", "shift-tab", "shift-tab", "shift-tab"] {
            tab(&mut cx, key);
            shell.update_in(&mut cx, |s, w, cx| {
                assert!(
                    s.focus.handle.contains_focused(w, cx),
                    "{key} left the dialog"
                );
                seen.push(w.focused(cx).unwrap());
            });
        }
        assert_ne!(seen[0], seen[1]);
        assert_eq!(seen[0], seen[2], "focus wraps");
        shell.update_in(&mut cx, |s, w, cx| {
            s.open = false;
            let root = s.root.clone();
            assert!(s.focus.restore(&root, w, cx));
            assert!(s.opener.is_focused(w));
            assert!(!s.focus.restore(&root, w, cx), "only once");
        });
    }
}
