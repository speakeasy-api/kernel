//! Shared accessible controls.
//!
//! Every control is a tab stop with a role, a name and a keyboard focus ring.
//! GPUI turns Enter or Space, pressed and released on the focused element, into
//! a click, so one `on_click` serves pointer, keyboard and assistive technology.
use super::*;
use gpui_kit::{base::A11yDisabledExt, component::tooltip::Tooltip};
use std::rc::Rc;

const CONTEXT: &str = "KernelControl";
const RADIOS: &str = "radios";
/// Smallest comfortable touch target on mobile.
pub(super) const TOUCH: f32 = 44.;

type Click = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type Tip = Rc<dyn Fn(&mut Window, &mut App) -> AnyView>;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    /// The one main action of a view.
    Primary,
    /// An outlined alternative.
    Secondary,
    /// No outline: toolbars, menus and dismissals.
    Quiet,
    /// Destroys something that cannot be restored.
    Danger,
}

/// A clickable element. It takes the same builders as `div().id(..)`, but holds
/// click, hover and tooltip until render so [`Control::disabled`] always wins.
#[derive(gpui_kit::IntoElement)]
pub(super) struct Control {
    base: Stateful<Div>,
    hover: StyleRefinement,
    clicks: Vec<Click>,
    tooltip: Option<Tip>,
    icon_only: bool,
    label: SharedString,
    shortcut: Option<SharedString>,
    disabled: bool,
    unfaded: bool,
    reason: Option<SharedString>,
    focus: Option<FocusHandle>,
    stop: bool,
    /// Set for a radio button. In a [`radio_group`], only one is a tab stop and
    /// arrow keys move between them.
    radio: Option<Radio>,
}

struct Radio {
    id: ElementId,
    selected: bool,
}

/// The radio buttons of one [`radio_group`], in render order.
#[derive(Default)]
struct Group {
    options: Vec<GroupOption>,
    collecting: bool,
    /// The option that Tab reaches: the selected one, or else the first.
    stop: Option<ElementId>,
}

struct GroupOption {
    id: ElementId,
    focus: FocusHandle,
    clicks: Vec<Click>,
    selected: bool,
}

/// A radio button's place in its group while it renders.
struct Member {
    focus: FocusHandle,
    stop: bool,
    group: Entity<Group>,
    id: ElementId,
}

/// The step an unmodified arrow key takes through a list of choices.
pub(super) fn arrow(key: &Keystroke) -> Option<isize> {
    match key.key.as_str() {
        _ if key.modifiers.modified() => None,
        "up" | "left" => Some(-1),
        "down" | "right" => Some(1),
        _ => None,
    }
}

impl Radio {
    fn join(self, clicks: &[Click], skip: bool, w: &mut Window, cx: &mut App) -> Option<Member> {
        // GPUI may add an ID for this component between the option and its group.
        let grouped =
            w.with_global_id("radio-group".into(), |path, _| {
                path.iter().rev().skip(1).take(2).any(
                    |id| matches!(id, ElementId::NamedChild(_, name) if name.as_ref() == RADIOS),
                )
            });
        if !grouped {
            return None;
        }
        // Keyed by the group's ID, so every option of a group finds the same state.
        let group = w.use_keyed_state("radio-group", cx, |_, _| Group::default());
        let key = ElementId::NamedChild(Box::new(self.id.clone()).into(), "focus".into());
        let focus = w.use_keyed_state(key, cx, |_, cx| cx.focus_handle());
        let focus = focus.read(cx).clone();
        let start = group.update(cx, |g, _| {
            let start = !std::mem::replace(&mut g.collecting, true);
            if start {
                g.options.clear();
            }
            if !skip {
                g.options.push(GroupOption {
                    id: self.id.clone(),
                    focus: focus.clone(),
                    clicks: clicks.to_vec(),
                    selected: self.selected,
                });
            }
            start
        });
        if start {
            // Runs once the whole group has rendered.
            let group = group.downgrade();
            cx.defer(move |cx| {
                let _ = group.update(cx, |g, cx| {
                    g.collecting = false;
                    let stop = g.options.iter().find(|o| o.selected);
                    let stop = stop.or(g.options.first()).map(|o| o.id.clone());
                    if g.stop != stop {
                        g.stop = stop;
                        cx.notify();
                    }
                });
            });
        }
        Some(Member {
            focus,
            stop: group.read(cx).stop.as_ref() == Some(&self.id),
            group,
            id: self.id,
        })
    }
}

impl Member {
    /// Focus the neighbouring option and choose it, wrapping at the ends.
    fn step(&self, by: isize, w: &mut Window, cx: &mut App) {
        let options = &self.group.read(cx).options;
        let Some(i) = options.iter().position(|o| o.id == self.id) else {
            return;
        };
        let next = &options[(i as isize + by).rem_euclid(options.len() as isize) as usize];
        let (focus, clicks) = (next.focus.clone(), next.clicks.clone());
        focus.focus(w, cx);
        for click in clicks {
            click(&ClickEvent::Keyboard(Default::default()), w, cx);
        }
    }
}

/// An unstyled control for rows, cards and other bespoke shapes.
pub(super) fn control(
    id: impl Into<ElementId>,
    role: Role,
    label: impl Into<SharedString>,
) -> Control {
    let (id, label) = (id.into(), label.into());
    Control {
        radio: (role == Role::RadioButton).then(|| Radio {
            id: id.clone(),
            selected: false,
        }),
        base: row().id(id).role(role).aria_label(label.clone()),
        hover: StyleRefinement::default(),
        clicks: Vec::new(),
        tooltip: None,
        icon_only: false,
        label,
        shortcut: None,
        disabled: false,
        unfaded: false,
        reason: None,
        focus: None,
        stop: true,
    }
}

/// A text button. The visible text is also its accessible name.
pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: Kind,
) -> Control {
    let label = label.into();
    control(id, Role::Button, label.clone())
        .flex_none()
        .justify_center()
        .min_h(px(if cfg!(mobile) { TOUCH } else { 32. }))
        .px(px(12.))
        .gap(px(6.))
        .when(kind != Kind::Quiet, |s| s.border_1())
        .map(|s| match kind {
            Kind::Primary => s
                .border_color(rgb(TX))
                .bg(rgb(TX))
                .text_color(rgb(BG))
                .hover(|s| s.bg(amber_fill()).text_color(rgb(ON_AMBER))),
            Kind::Secondary => s
                .border_color(rgb(EDGE))
                .text_color(rgb(TX))
                .hover(|s| s.bg(rgb(HOVER)).border_color(rgb(MUTED))),
            Kind::Quiet => s.text_color(rgb(TX)).hover(|s| s.bg(rgb(EDGE))),
            Kind::Danger => s
                .border_color(rgb(EDGE))
                .text_color(rgb(RED))
                .hover(|s| s.bg(rgb(HOVER)).border_color(rgb(RED))),
        })
        .child(label)
}

/// An icon with no visible text. `label` names it and is its desktop tooltip.
pub(super) fn icon_button(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
) -> Control {
    let mut control = control(id, Role::Button, label)
        .flex_none()
        .size(px(if cfg!(mobile) { TOUCH } else { 30. }))
        .justify_center()
        .hover(|s| s.bg(rgb(EDGE)))
        .child(icon(name, 16., MUTED));
    control.icon_only = true;
    control
}

/// An independent on/off choice. The whole row is the target.
pub(super) fn checkbox(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
) -> Control {
    let label = label.into();
    let mark = row()
        .flex_none()
        .size(px(14.))
        .justify_center()
        .border_1()
        .border_color(rgb(DIM))
        .when(checked, |s| s.bg(rgb(TX)).child(icon("check", 12., BG)));
    control(id, Role::CheckBox, label.clone())
        .toggled(checked)
        .min_h(px(if cfg!(mobile) { TOUCH } else { 24. }))
        .gap(px(8.))
        .child(mark)
        .child(label)
}

/// One of several exclusive choices. Put it in a [`radio_group`].
pub(super) fn radio(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Control {
    let label = label.into();
    control(id, Role::RadioButton, label.clone())
        .toggled(selected)
        .min_h(px(if cfg!(mobile) { TOUCH } else { 24. }))
        .gap(px(9.))
        .child(radio_mark(selected))
        .child(label)
}

/// The dot drawn inside radio rows, for rows that lay out their own text.
pub(super) fn radio_mark(selected: bool) -> Div {
    row()
        .flex_none()
        .size(px(14.))
        .rounded_full()
        .border_1()
        .border_color(rgb(if selected { AMBER } else { MUTED }))
        .justify_center()
        .when(selected, |s| {
            s.bg(amber_fill())
                .child(div().size(px(4.)).rounded_full().bg(rgb(ON_AMBER)))
        })
}

/// The ID of an element that acts as a [`radio_group`].
pub(super) fn radios(id: impl Into<ElementId>) -> ElementId {
    ElementId::NamedChild(id.into().into(), RADIOS.into())
}

/// Names a set of [`radio`]s or [`segment`]s and makes them one tab stop with
/// arrow keys. Give no element between the group and its options an ID.
pub(super) fn radio_group(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(radios(id))
        .role(Role::RadioGroup)
        .aria_label(label)
}

/// One cell of a segmented control. Lay cells out in a bordered [`radio_group`].
pub(super) fn segment(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Control {
    let label = label.into();
    control(id, Role::RadioButton, label.clone())
        .toggled(selected)
        .flex_1()
        .justify_center()
        .text_size(scaled(12.))
        .min_h(px(if cfg!(mobile) { TOUCH } else { 29. }))
        .when_else(
            selected,
            |s| s.bg(rgb(TX)).text_color(rgb(BG)),
            |s| s.text_color(rgb(MUTED)).hover(|s| s.text_color(rgb(TX))),
        )
        .child(label)
}

/// Whether this key belongs to the focused control. Ancestors that capture
/// Enter for their own selection must check this first, or it never clicks.
pub(super) fn activates(key: &Keystroke, w: &Window) -> bool {
    matches!(key.key.as_str(), "enter" | "space")
        && !key.modifiers.modified()
        && w.context_stack()
            .last()
            .is_some_and(|context| context.contains(CONTEXT))
}

/// Two inset bands. One of them contrasts with any fill, including the light
/// primary button, and neither is clipped by a scrolling or hidden overflow.
pub(super) fn focus_ring(s: StyleRefinement) -> StyleRefinement {
    let band = |color, width| {
        BoxShadow::new(px(0.), px(0.), rgb(color).into())
            .spread_radius(px(width))
            .inset()
    };
    s.opacity(1.).shadow(vec![band(BG, 4.), band(TX, 2.)])
}

impl Control {
    /// Rename the control, and its default tooltip, without changing its text.
    pub(super) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self.base = self.base.aria_label(self.label.clone());
        self
    }
    /// Expose on/off state. A button becomes a toggle button.
    pub(super) fn toggled(mut self, on: bool) -> Self {
        if let Some(radio) = &mut self.radio {
            radio.selected = on;
        }
        self.base = self.base.aria_toggled(if on {
            accesskit::Toggled::True
        } else {
            accesskit::Toggled::False
        });
        self
    }
    /// Announce a shortcut and add it to an icon button's tooltip.
    pub(super) fn shortcut(mut self, keys: impl Into<SharedString>) -> Self {
        let keys = keys.into();
        self.base = self.base.aria_keyshortcuts(keys.clone());
        self.shortcut = Some(keys);
        self
    }
    /// Take focus through this handle, so that a list can move it here.
    pub(super) fn handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }
    /// Whether Tab stops here. A list has one row that does.
    pub(super) fn stop(mut self, stop: bool) -> Self {
        self.stop = stop;
        self
    }
    /// Ignore activation and look and read as unavailable.
    pub(super) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// Keep full contrast while disabled, for text that people must read. The
    /// caller shows the state another way.
    pub(super) fn unfaded(mut self) -> Self {
        self.unfaded = true;
        self
    }
    /// Disable while there is a reason. The control stays a tab stop so its
    /// reason, which is the description and tooltip, can be found by keyboard.
    pub(super) fn blocked(mut self, reason: Option<impl Into<SharedString>>) -> Self {
        self.reason = reason.map(Into::into);
        self.disabled = self.reason.is_some();
        self
    }
    /// The tooltip used unless the caller supplied its own.
    fn hint(&self) -> Option<SharedString> {
        if self.disabled && self.reason.is_some() {
            return self.reason.clone();
        }
        self.icon_only.then(|| match &self.shortcut {
            Some(keys) => format!("{} ({keys})", self.label).into(),
            None => self.label.clone(),
        })
    }
}

impl Styled for Control {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}
impl ParentElement for Control {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(elements);
    }
}
impl InteractiveElement for Control {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
    /// Refines the hover style that the control already has.
    fn hover(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        self.hover = f(self.hover);
        self
    }
}
impl StatefulInteractiveElement for Control {
    fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.clicks.push(Rc::new(f));
        self
    }
    fn tooltip(mut self, f: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Rc::new(f));
        self
    }
}
impl RenderOnce for Control {
    fn render(mut self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        let member = self.radio.take().and_then(|radio| {
            // A blocked option takes focus to explain itself, but cannot be chosen.
            let clicks = if self.disabled { &[][..] } else { &self.clicks };
            radio.join(clicks, self.disabled && self.reason.is_none(), w, cx)
        });
        let hint = self.hint();
        let disabled = self.disabled;
        let custom = self.tooltip.filter(|_| !disabled || self.reason.is_none());
        let tooltip = custom.or_else(|| {
            hint.map(|text| {
                Rc::new(move |w: &mut Window, cx: &mut App| Tooltip::new(text.clone()).build(w, cx))
                    as Tip
            })
        });
        let mut base = self
            .base
            .key_context(CONTEXT)
            .map(|s| match member {
                Some(member) => s
                    .track_focus(&member.focus.clone().tab_index(0).tab_stop(member.stop))
                    .on_key_down(move |event, w, cx| {
                        if let Some(by) = arrow(&event.keystroke) {
                            member.step(by, w, cx);
                            cx.stop_propagation();
                        }
                    }),
                None => {
                    let stop = self.stop && (!disabled || self.reason.is_some());
                    match self.focus {
                        Some(focus) => s.track_focus(&focus.tab_index(0).tab_stop(stop)),
                        None => s.tab_index(0).tab_stop(stop),
                    }
                }
            })
            .focus_visible(focus_ring)
            .when_some(tooltip.filter(|_| cfg!(desktop)), |s, tip| {
                s.tooltip(move |w, cx| tip(w, cx))
            })
            .when_some(self.reason, |s, reason| s.aria_description(reason))
            // Keep typing in the composer after a pointer click, as before.
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                w.prevent_default();
                if disabled {
                    cx.stop_propagation();
                }
            });
        if disabled {
            base = base
                .when(!self.unfaded, |s| s.opacity(0.5))
                .cursor_default();
        } else {
            let hover = self.hover;
            base = base.cursor_pointer().hover(|_| hover);
            for click in self.clicks {
                base = base.on_click(move |event, w, cx| click(event, w, cx));
            }
        }
        base.a11y_disabled(disabled)
    }
}

#[cfg(test)]
mod tests {
    // A glob would shadow the standard #[test] with GPUI's.
    use super::{
        Control, Kind, activates, button, checkbox, col, icon_button, radio, radio_group, segment,
    };
    use gpui_kit::{
        App, ClickEvent, Context, Element as _, FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke,
        Modifiers, Role, TestAppContext, VisualTestContext, Window, accesskit, div, point,
        prelude::*, px,
    };
    use std::{cell::RefCell, rc::Rc};

    #[derive(Clone, Default)]
    struct Log(Rc<RefCell<Vec<String>>>);
    impl Log {
        fn push(&self, text: impl Into<String>) {
            self.0.borrow_mut().push(text.into());
        }
        fn take(&self) -> Vec<String> {
            self.0.take()
        }
    }

    struct Panel {
        log: Log,
        /// Stands in for the composer, which holds focus while people click.
        composer: FocusHandle,
    }
    impl Render for Panel {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let click = |name: &'static str| {
                let log = self.log.clone();
                move |event: &ClickEvent, _: &mut Window, _: &mut App| {
                    log.push(format!("{name} keyboard={}", event.is_keyboard()))
                }
            };
            let captured = self.log.clone();
            let parent = click("parent");
            col()
                .id("panel")
                .capture_key_down(move |event, w, cx| {
                    // The same shape as Kernel::key: Enter picks the selected row.
                    if event.keystroke.key == "enter" && !activates(&event.keystroke, w) {
                        captured.push("captured");
                        cx.stop_propagation();
                    }
                })
                .on_click(parent)
                .child(div().h(px(40.)).track_focus(&self.composer))
                .child(
                    button("save", "Save", Kind::Primary)
                        .h(px(40.))
                        .on_click(click("save")),
                )
                .child(
                    button("off", "Off", Kind::Secondary)
                        .h(px(40.))
                        .disabled(true)
                        .on_click(click("off")),
                )
                .child(
                    icon_button("fork", "fork", "Fork")
                        .size(px(40.))
                        .blocked(Some("Wait for the reply to finish."))
                        .on_click(click("fork")),
                )
                .child(
                    checkbox("notify", "Notify", true)
                        .h(px(40.))
                        .on_click(click("notify")),
                )
        }
    }

    fn open(cx: &mut TestAppContext) -> (&mut VisualTestContext, Log) {
        cx.update(gpui_kit::init);
        let log = Log::default();
        let events = log.clone();
        let window = cx.add_window(move |w, cx| {
            let composer = cx.focus_handle();
            w.focus(&composer, cx);
            let panel = cx.new(|_| Panel {
                log: events,
                composer,
            });
            gpui_kit::component::Root::new(panel, w, cx)
        });
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        cx.run_until_parked();
        (cx, log)
    }
    fn press(cx: &mut VisualTestContext, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke });
    }

    #[gpui_kit::test]
    fn tab_reaches_controls_and_enter_or_space_clicks_them(cx: &mut TestAppContext) {
        let (cx, log) = open(cx);
        press(cx, "enter");
        assert_eq!(log.take(), ["captured"]);
        press(cx, "tab");
        press(cx, "enter");
        press(cx, "space");
        assert_eq!(log.take(), ["save keyboard=true"; 2]);
        // A plain disabled button is skipped. One with a reason can be found,
        // but not used.
        press(cx, "tab");
        press(cx, "enter");
        press(cx, "space");
        assert!(log.take().is_empty());
        press(cx, "tab");
        press(cx, "space");
        assert_eq!(log.take(), ["notify keyboard=true"]);
    }

    #[gpui_kit::test]
    fn a_pointer_click_leaves_focus_where_it_was(cx: &mut TestAppContext) {
        let (cx, log) = open(cx);
        let before = cx.update(|w, cx| w.focused(cx));
        cx.simulate_click(point(px(10.), px(60.)), Modifiers::default());
        assert_eq!(log.take(), ["save keyboard=false", "parent keyboard=false"]);
        assert!(before.is_some() && before == cx.update(|w, cx| w.focused(cx)));
        // A disabled control absorbs the click instead of passing it to its row.
        cx.simulate_click(point(px(10.), px(100.)), Modifiers::default());
        assert!(log.take().is_empty());
    }

    #[gpui_kit::test]
    fn controls_describe_themselves(cx: &mut TestAppContext) {
        let (cx, _) = open(cx);
        cx.update(|w, cx| {
            let mut node = |control: Control| {
                let element = control.render(w, cx).into_element();
                let mut node = accesskit::Node::new(element.a11y_role().unwrap());
                element.write_a11y_info(&mut node);
                node
            };
            let blocked = node(
                icon_button("fork", "fork", "Fork")
                    .blocked(Some("Wait."))
                    .on_click(|_, _, _| {}),
            );
            assert_eq!(blocked.role(), Role::Button);
            assert_eq!(blocked.label(), Some("Fork"));
            assert_eq!(blocked.description(), Some("Wait."));
            assert!(blocked.is_disabled() && !blocked.supports_action(accesskit::Action::Click));

            let check = node(checkbox("a", "Notify", true));
            assert_eq!(check.role(), Role::CheckBox);
            assert_eq!(check.toggled(), Some(accesskit::Toggled::True));
            assert!(check.supports_action(accesskit::Action::Focus) && !check.is_disabled());

            for choice in [radio("b", "Dark", false), segment("c", "Dark", false)] {
                let choice = node(choice);
                assert_eq!(choice.role(), Role::RadioButton);
                assert_eq!(choice.toggled(), Some(accesskit::Toggled::False));
            }
        });
        let hint = icon_button("s", "search", "Search").shortcut("⌘K").hint();
        assert_eq!(hint.as_deref(), Some("Search (⌘K)"));
    }

    struct Choices {
        selected: Option<usize>,
        blocked: Option<usize>,
        explained: Option<usize>,
        before: FocusHandle,
    }
    impl Render for Choices {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            col()
                .child(div().track_focus(&self.before))
                .child(radio_group("size", "Size").children((0..3).map(|i| {
                    radio(("size", i), "Size", self.selected == Some(i))
                        .disabled(self.blocked == Some(i))
                        .when(self.explained == Some(i), |s| s.blocked(Some("Not yet.")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = Some(i);
                            cx.notify();
                        }))
                })))
                .child(
                    button("after", "After", Kind::Secondary).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.selected = None;
                            cx.notify();
                        },
                    )),
                )
        }
    }

    #[gpui_kit::test]
    fn a_radio_group_is_one_tab_stop_with_arrow_keys(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let slot = Rc::new(RefCell::new(None));
        let out = slot.clone();
        let window = cx.add_window(move |w, cx| {
            let before = cx.focus_handle();
            w.focus(&before, cx);
            let view = cx.new(|_| Choices {
                selected: Some(1),
                blocked: None,
                explained: None,
                before,
            });
            out.replace(Some(view.clone()));
            gpui_kit::component::Root::new(view, w, cx)
        });
        let view = slot.take().unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        cx.run_until_parked();
        let selected = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.selected);

        // Tab enters at the selected option. Arrows move, choose and wrap.
        press(cx, "tab");
        press(cx, "down");
        assert_eq!(selected(cx), Some(2));
        press(cx, "right");
        assert_eq!(selected(cx), Some(0));
        press(cx, "up");
        assert_eq!(selected(cx), Some(2));
        // The next Tab leaves the group.
        press(cx, "tab");
        press(cx, "enter");
        assert_eq!(selected(cx), None);

        // With no selection, Tab enters at the first option that works.
        view.update(cx, |v, cx| {
            v.blocked = Some(0);
            cx.notify();
        });
        cx.run_until_parked();
        press(cx, "shift-tab");
        press(cx, "space");
        assert_eq!(selected(cx), Some(1));
        press(cx, "up");
        assert_eq!(selected(cx), Some(2));

        // An option that explains why it is blocked takes focus, not selection.
        view.update(cx, |v, cx| {
            v.blocked = None;
            v.explained = Some(1);
            cx.notify();
        });
        cx.run_until_parked();
        press(cx, "up");
        press(cx, "space");
        assert_eq!(selected(cx), Some(2));
        press(cx, "up");
        assert_eq!(selected(cx), Some(0));
    }
}
