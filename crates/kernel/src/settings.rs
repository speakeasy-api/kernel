use super::*;
use std::cell::Cell;

#[derive(Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    pub theme: Appearance,
    pub notifications: bool,
    pub inline: bool,
    pub collapse_activity: bool,
    pub sidebar_hidden: bool,
    pub hidden_workspaces: HashSet<String>,
    pub sidebar_width: f32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Appearance::System,
            notifications: true,
            inline: false,
            collapse_activity: false,
            sidebar_hidden: false,
            hidden_workspaces: HashSet::new(),
            sidebar_width: 320.,
        }
    }
}
impl Settings {
    pub(super) fn import(&mut self, v: &Value) {
        self.theme = serde_json::from_value(v["theme"].clone()).unwrap_or_default();
        self.inline = v["diffPlacement"] == "inline";
        self.notifications = v["notifications"] != false;
        self.collapse_activity = v["collapseActivity"] == true;
        self.sidebar_hidden = v["sidebarHidden"] == true;
    }
}

// GPUI Kit's theme is app-wide. Keep the Kernel token projection on the
// rendering thread too; syntax colors and image data are not theme tokens.
thread_local! {static LIGHT: Cell<bool> = const {Cell::new(false)};}
pub(super) fn is_light() -> bool {
    LIGHT.get()
}
pub(super) fn rgb(color: u32) -> Rgba {
    gpui_kit::rgb(if is_light() {
        match color {
            BG => 0xf5f4f0,
            PANEL => 0xeeede8,
            HOVER => 0xe6e4de,
            LINE => 0xe0ded7,
            EDGE => 0xcbc8bf,
            TX => 0x151514,
            MUTED => 0x57554f,
            DIM => 0x77746e,
            AMBER => 0xc8660a,
            GREEN => 0x2d7a45,
            RED => 0xb8413b,
            _ => color,
        }
    } else {
        color
    })
}
impl Kernel {
    pub(super) fn apply_theme(&self, w: &mut Window, cx: &mut Context<Self>) {
        let light = match self.catalog.settings.theme {
            Appearance::Light => true,
            Appearance::Dark => false,
            Appearance::System => matches!(
                w.appearance(),
                WindowAppearance::Light | WindowAppearance::VibrantLight
            ),
        };
        LIGHT.set(light);
        Theme::change(
            if light {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            },
            Some(w),
            cx,
        );
        let theme = Theme::global_mut(cx);
        theme.font_family = SANS.into();
        theme.mono_font_family = MONO.into();
        theme.muted_foreground = rgb(DIM).into();
        #[cfg(target_os = "ios")]
        {
            use gpui_platform_ios::{StatusBarContentStyle, ios::set_status_bar_style};
            set_status_bar_style(if light {
                StatusBarContentStyle::Dark
            } else {
                StatusBarContentStyle::Light
            });
        }
        cx.refresh_windows();
    }
    pub(super) fn set_theme(&mut self, mode: Appearance, w: &mut Window, cx: &mut Context<Self>) {
        self.catalog.settings.theme = mode;
        self.dirty = true;
        self.apply_theme(w, cx);
    }
    pub(super) fn settings_controls(&self, cx: &mut Context<Self>) -> Div {
        let settings = &self.catalog.settings;
        let theme = segmented(
            "Theme",
            settings.theme,
            [
                ("System", Appearance::System),
                ("Dark", Appearance::Dark),
                ("Light", Appearance::Light),
            ],
            cx,
            Kernel::set_theme,
        );
        let diffs = segmented(
            "Diffs",
            settings.inline,
            [("Inspector", false), ("Inline", true)],
            cx,
            |app, value, _, _| app.catalog.settings.inline = value,
        );
        let collapse = segmented(
            "Collapse activity",
            settings.collapse_activity,
            ON_OFF,
            cx,
            |app, value, _, _| app.catalog.settings.collapse_activity = value,
        );
        let notifications = segmented(
            "Notifications",
            settings.notifications,
            ON_OFF,
            cx,
            |app, value, _, cx| {
                app.catalog.settings.notifications = value;
                app.notification_setting(cx);
            },
        );
        let motion = segmented(
            "Reduce motion",
            self.reduced_motion,
            ON_OFF,
            cx,
            |app, value, _, _| {
                app.reduced_motion = value;
                app.catalog.reduced_motion = value;
                app.slide = None;
            },
        );
        let mut body = col()
            .flex_none()
            .w_full()
            .bg(rgb(BG))
            .px(px(10.))
            .pt(px(8.))
            .pb(px(6.))
            .child(theme)
            .child(diffs.mt(px(16.)))
            .child(hint("Narrow windows always show diffs inline.").mt(px(14.)))
            .child(collapse.mt(px(16.)))
            .child(
                hint(concat!(
                    "Group tools, thoughts, and background results between ",
                    "agent messages into one expandable row."
                ))
                .mt(px(14.)),
            )
            .child(notifications.mt(px(16.)))
            .child(
                hint("Sent when a session finishes or needs you and Kernel is in the background.")
                    .mt(px(14.)),
            );

        if cfg!(desktop) && self.host.is_empty() {
            let enabled = self.management.enabled;
            let checkbox = row()
                .size(px(14.))
                .justify_center()
                .border_1()
                .border_color(rgb(DIM))
                .when(enabled, |s| s.bg(rgb(TX)).child(icon("check", 12., BG)));
            let management = row()
                .id("management")
                .gap(px(8.))
                .cursor_pointer()
                .child(checkbox)
                .child("Session management")
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.management.enabled = !enabled;
                    app.catalog.management_enabled = !enabled;
                    app.dirty = true;
                    cx.notify();
                }));
            let help = hint(concat!(
                "Allow agents to start, prompt, close or archive local sessions. ",
                "Related sessions can share progress and messages. Parents can answer child questions. ",
                "Applies to new connections."
            ));
            body = body.child(section().child(management).child(help.mt(px(8.))));
        }
        let label = if self.host.is_empty() {
            "this computer"
        } else {
            self.hosts
                .get(&self.host)
                .and_then(|info| info["name"].as_str())
                .unwrap_or(&self.host)
        };
        let warning = hint(format!(
            "Approve requests without asking, including destructive commands. Applies to all current and future sessions on {label}."
        ));
        let approvals = section()
            .child(caption("Force approve all"))
            .child(warning.mt(px(8.)))
            .child(ApprovalSettings {
                kernel: cx.entity(),
                host: self.approval_host().to_owned(),
                epoch: self.network_epoch,
            });
        body.child(approvals).child(section().child(motion))
    }

    // A local viewer can be attached through the other desktop's mesh host.
    // Read and modify rules on the keeper that actually serves that session.
    fn approval_host(&self) -> &str {
        if cfg!(desktop)
            && self.host.is_empty()
            && let Some(session) = self.session()
            && session.connected()
            && local_host(&self.mesh) == Some(session.route.as_str())
        {
            return &session.route;
        }
        &self.host
    }
}

const ON_OFF: [(&str, bool); 2] = [("On", true), ("Off", false)];

pub(super) fn caption(label: &str) -> Div {
    row()
        .text_size(px(10.5))
        .line_height(px(14.7))
        .text_color(rgb(DIM))
        .font_weight(FontWeight::MEDIUM)
        .children(
            label
                .to_uppercase()
                .chars()
                .map(|ch| div().mr(px(1.47)).child(ch.to_string())),
        )
}
fn section() -> Div {
    col()
        .mt(px(16.))
        .border_t_1()
        .border_color(rgb(EDGE))
        .pt(px(14.))
}
fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.5))
        .line_height(px(20.))
        .text_color(rgb(DIM))
        .child(text.into())
}
fn segmented<T: Copy + PartialEq + 'static, const N: usize>(
    label: &'static str,
    current: T,
    options: [(&'static str, T); N],
    cx: &Context<Kernel>,
    change: fn(&mut Kernel, T, &mut Window, &mut Context<Kernel>),
) -> Div {
    let mut buttons = row().id(label).w_full().border_1().border_color(rgb(EDGE));
    for (index, (name, value)) in options.into_iter().enumerate() {
        buttons = buttons.child(
            row()
                .id(name)
                .flex_1()
                .justify_center()
                .text_size(px(12.))
                .min_h(px(if cfg!(mobile) { 44. } else { 29. }))
                .when(index > 0, |b| b.border_l_1().border_color(rgb(EDGE)))
                .when_else(
                    value == current,
                    |b| b.bg(rgb(TX)).text_color(rgb(BG)),
                    |b| {
                        b.text_color(rgb(MUTED))
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(TX)))
                            .on_click(cx.listener(move |app, _, w, cx| {
                                change(app, value, w, cx);
                                app.dirty = true;
                                app.sync(w, cx);
                            }))
                    },
                )
                .child(name),
        );
    }
    col().gap(px(8.)).child(caption(label)).child(buttons)
}

#[derive(serde::Deserialize)]
struct Rules {
    global: bool,
    harnesses: Vec<String>,
}
#[derive(Default)]
struct RuleState {
    rules: Option<Rules>,
    busy: bool,
    error: Option<String>,
}

fn rule_name(key: &str) -> String {
    match serde_json::from_str::<(String, Vec<String>)>(key) {
        Ok((executable, args)) => {
            workspace::harness_name(&json!({"executable":executable,"args":args})).into()
        }
        Err(_) => "Unknown harness".into(),
    }
}

// Snapshots live only as long as this dialog, never in the saved catalog.
#[derive(gpui_kit::IntoElement, Clone)]
struct ApprovalSettings {
    kernel: Entity<Kernel>,
    host: String,
    epoch: u64,
}
impl ApprovalSettings {
    fn load(app: &Kernel, host: &str, state: WeakEntity<RuleState>) {
        app.call(host, "acp_approvals", json!({}), move |_, result, _, cx| {
            let _ = state.update(cx, |state, cx| {
                state.busy = false;
                state.rules = result.ok().and_then(|v| serde_json::from_value(v).ok());
                if state.rules.is_none() {
                    state.error = Some("Cannot load approvals from this host.".into());
                }
                cx.notify();
            });
        });
    }
    fn change(&self, state: &Entity<RuleState>, args: Value, cx: &mut App) {
        let app = self.kernel.read(cx);
        if state.read(cx).busy
            || app.panel != Panel::Settings
            || self.epoch != app.network_epoch
            || self.host != app.approval_host()
        {
            return;
        }
        state.update(cx, |s, cx| {
            s.busy = true;
            s.error = None;
            cx.notify();
        });
        let host = self.host.clone();
        let state = state.downgrade();
        self.kernel.read(cx).call(
            &self.host,
            "acp_set_approval",
            args,
            move |app, result, _, cx| {
                if let Err(error) = result {
                    let _ = state.update(cx, |s, cx| {
                        s.busy = false;
                        s.error = Some(error);
                        cx.notify();
                    });
                } else if state.upgrade().is_some() && app.approval_host() == host {
                    Self::load(app, &host, state);
                }
            },
        );
    }
}
impl RenderOnce for ApprovalSettings {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        if cfg!(mobile) && self.host.is_empty() {
            return hint("Cannot load approvals from this host.").mt(px(8.));
        }
        let key = SharedString::from(format!("approval-settings:{}:{}", self.epoch, self.host));
        let state = w.use_keyed_state(key, cx, |_, cx| {
            Self::load(self.kernel.read(cx), &self.host, cx.weak_entity());
            RuleState::default()
        });
        let current = state.read(cx);
        let mut body = col().gap(px(8.)).mt(px(8.));
        if let Some(rules) = &current.rules {
            let button = |index: usize, args: Value| {
                let state = state.clone();
                let panel = self.clone();
                row()
                    .id(("approval-rule", index))
                    .w_full()
                    .min_h(px(44.))
                    .px(px(12.))
                    .gap(px(10.))
                    .border_1()
                    .border_color(rgb(EDGE))
                    .text_color(rgb(MUTED))
                    .justify_between()
                    .when_else(
                        current.busy,
                        |b| b.opacity(0.4),
                        |b| {
                            b.cursor_pointer()
                                .hover(|s| s.text_color(rgb(TX)).border_color(rgb(DIM)))
                                .on_click(move |_, _, cx| panel.change(&state, args.clone(), cx))
                        },
                    )
            };
            body = body.child(
                button(0, json!({"scope":"global","enabled":!rules.global}))
                    .when(rules.global, |b| {
                        let mut wash = rgb(AMBER);
                        wash.a = 0.1;
                        b.text_color(rgb(AMBER)).border_color(rgb(AMBER)).bg(wash)
                    })
                    .child("All sessions")
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if rules.global { "On" } else { "Off" }),
                    ),
            );
            if !rules.harnesses.is_empty() {
                body = body.child(hint(if rules.global {
                    "These rules stay on if you turn off All sessions."
                } else {
                    "Always approve for these harnesses:"
                }));
            }
            for (index, key) in rules.harnesses.iter().enumerate() {
                body = body.child(
                    button(
                        index + 1,
                        json!({"scope":"harness","harnessKey":key,"enabled":false}),
                    )
                    .child(div().flex_1().min_w_0().child(rule_name(key)))
                    .child("Remove"),
                );
            }
        }
        body.when_some(current.error.clone(), |b, error| {
            b.child(hint(error).text_color(rgb(RED)))
        })
    }
}
#[cfg(test)]
mod tests {
    use super::{Appearance, Settings, json, rule_name};
    #[test]
    fn rule_labels_match_known_harnesses_and_keep_invalid_rules_removable() {
        assert_eq!(rule_name(r#"["/bin/kit",["acp"]]"#), "Kit");
        assert_eq!(rule_name("invalid"), "Unknown harness");
    }
    #[test]
    fn imports_web_settings_without_granting_management() {
        let mut settings = Settings::default();
        settings.import(&json!({"theme":"light","notifications":false,"diffPlacement":"inline","collapseActivity":true,"sidebarHidden":true}));
        assert!(
            settings.theme == Appearance::Light
                && settings.inline
                && settings.sidebar_hidden
                && settings.collapse_activity
                && !settings.notifications
        );
        settings.import(&json!({"theme":"invalid"}));
        assert!(settings.theme == Appearance::System && !settings.inline && settings.notifications);
    }
}
