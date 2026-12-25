use super::*;
use questions::button as choice;
use std::cell::Cell;

#[derive(Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Motion {
    #[default]
    System,
    Reduce,
    Allow,
}
impl Motion {
    /// GPUI's own flag also covers library components. Reads the system
    /// preference again when following it.
    pub(super) fn apply(self, cx: &mut App) {
        use gpui_kit::base::{ReduceMotionPreference as Choice, set_reduce_motion_preference};
        #[cfg(target_os = "ios")]
        if self == Motion::System {
            // GPUI Kit reads the preference on desktop only.
            unsafe extern "C" {
                fn kernel_reduce_motion() -> bool;
            }
            // SAFETY: a UIKit query without arguments, on the main thread.
            cx.set_reduce_motion(unsafe { kernel_reduce_motion() });
            return;
        }
        let choice = match self {
            Motion::System => Choice::System,
            Motion::Reduce => Choice::Reduce,
            Motion::Allow => Choice::Allow,
        };
        set_reduce_motion_preference(choice, cx);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum TextSize {
    Small,
    #[default]
    Default,
    Large,
    Larger,
}
impl TextSize {
    // Beyond this range single-line controls with a fixed height would clip.
    const RANGE: (f32, f32) = (0.9, 1.25);

    fn scale(self, system: f32) -> f32 {
        let own = match self {
            TextSize::Small => 0.9,
            TextSize::Default => 1.,
            TextSize::Large => 1.12,
            TextSize::Larger => 1.25,
        };
        (own * system).clamp(Self::RANGE.0, Self::RANGE.1)
    }
}

/// Dynamic Type on iOS. Desktop systems scale the whole window instead.
fn system_text_scale() -> f32 {
    #[cfg(target_os = "ios")]
    {
        unsafe extern "C" {
            fn kernel_text_scale() -> f32;
        }
        // SAFETY: a UIKit query without arguments, on the main thread.
        unsafe { kernel_text_scale() }
    }
    #[cfg(not(target_os = "ios"))]
    1.
}

const REM: f32 = 16.;
/// A font size or line height in design pixels that follows the text size
/// setting. Use `px` only for boxes, icons and gaps.
pub(super) fn scaled(size: f32) -> Rems {
    rems(size / REM)
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    pub theme: Appearance,
    pub motion: Motion,
    pub text_size: TextSize,
    pub notifications: bool,
    /// Also when a session finishes. Requests and failures come regardless.
    pub finished_alerts: bool,
    /// The name of the editor for files. Empty means whichever is running.
    pub editor: String,
    pub inline: bool,
    pub collapse_activity: bool,
    pub sidebar_hidden: bool,
    /// The profile that started the last session, by machine.
    pub last_profiles: std::collections::BTreeMap<String, String>,
    pub hidden_workspaces: HashSet<String>,
    pub folded_workspaces: HashSet<String>,
    pub expanded_workspaces: HashSet<String>,
    pub sidebar_width: f32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Appearance::System,
            motion: Motion::System,
            text_size: TextSize::Default,
            notifications: true,
            finished_alerts: true,
            editor: String::new(),
            inline: false,
            collapse_activity: false,
            sidebar_hidden: false,
            last_profiles: Default::default(),
            hidden_workspaces: HashSet::new(),
            folded_workspaces: HashSet::new(),
            expanded_workspaces: HashSet::new(),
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
    themed(color, is_light())
}
/// The same for a stated theme. Only the window thread knows the current one.
pub(super) fn themed(color: u32, light: bool) -> Rgba {
    gpui_kit::rgb(if light {
        match color {
            BG => 0xf5f4f0,
            PANEL => 0xeeede8,
            HOVER => 0xe6e4de,
            LINE => 0xe0ded7,
            EDGE => 0xcbc8bf,
            TX => 0x151514,
            MUTED => 0x4a4843,
            DIM => 0x65625c,
            AMBER => 0x875400,
            GREEN => 0x25693a,
            RED => 0xa8322d,
            _ => color,
        }
    } else {
        color
    })
}
/// The contrast that text needs to be read, by WCAG 2 level AA.
pub(super) const READABLE: f32 = 4.5;
pub(super) fn luminance(color: Rgba) -> f32 {
    let linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}
/// The contrast of two luminances.
pub(super) fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}
/// The accent as a solid fill, under [`ON_AMBER`]. As text or a thin line on a
/// light page it needs the darker `rgb(AMBER)`, which looks brown when filled.
pub(super) fn amber_fill() -> Rgba {
    gpui_kit::rgb(AMBER)
}
impl Kernel {
    /// GPUI Kit sets the window's rem size from the theme before each frame,
    /// so library controls and `scaled` text grow together.
    pub(super) fn apply_text_size(&self, cx: &mut Context<Self>) {
        let size = px(REM * self.catalog.settings.text_size.scale(system_text_scale()));
        if Theme::global(cx).font_size != size {
            let theme = Theme::global_mut(cx);
            theme.font_size = size;
            theme.mono_font_size = size * (13. / REM);
            cx.refresh_windows();
        }
    }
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
        self.apply_text_size(cx);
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
        let text = segmented(
            "Text size",
            settings.text_size,
            [
                ("Small", TextSize::Small),
                ("Default", TextSize::Default),
                ("Large", TextSize::Large),
                ("Larger", TextSize::Larger),
            ],
            cx,
            |app, value, _, cx| {
                app.catalog.settings.text_size = value;
                app.apply_text_size(cx);
            },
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
            (
                settings.notifications,
                settings.notifications && settings.finished_alerts,
            ),
            [
                ("All", (true, true)),
                ("Needs you", (true, false)),
                ("Off", (false, false)),
            ],
            cx,
            |app, (on, finished), _, cx| {
                app.catalog.settings.notifications = on;
                app.catalog.settings.finished_alerts = finished || !on;
                app.notification_setting(cx);
            },
        );
        let motion = segmented(
            "Reduce motion",
            settings.motion,
            [
                ("System", Motion::System),
                ("On", Motion::Reduce),
                ("Off", Motion::Allow),
            ],
            cx,
            |app, value, _, cx| {
                app.catalog.settings.motion = value;
                value.apply(cx);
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
            .child(text.mt(px(16.)))
            .when(cfg!(target_os = "ios"), |body| {
                body.child(hint("Adds to the text size chosen in iOS Settings.").mt(px(14.)))
            })
            // A phone has no room for the inspector.
            .when(cfg!(desktop), |el| {
                el.child(diffs.mt(px(16.)))
                    .child(hint("Narrow windows always show diffs inline.").mt(px(14.)))
            })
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
                hint(if cfg!(mobile) {
                    "“Needs you” leaves out replies and finished sessions. Your phone stops Kernel soon after you leave it or lock the screen. No alerts \
                     arrive after that. Agents keep working on your computer, and you see what \
                     needs you when you open Kernel again."
                } else {
                    "Sent while Kernel is in the background. “Needs you” covers requests, failures \
                     and lost connections. “All” adds replies and finished sessions."
                })
                .mt(px(14.)),
            );

        // With one editor there is nothing to choose.
        if self.editors.found.len() > 1 {
            let names = self.editors.found.iter().map(|e| e.name);
            let mut names: Vec<_> = names.collect();
            names.sort_unstable();
            let chosen = names.iter().find(|name| **name == settings.editor).copied();
            let options = std::iter::once(None).chain(names.into_iter().map(Some));
            let options = options.enumerate().map(|(index, name)| {
                let label = name.unwrap_or("Automatic");
                ui::radio(("editor", index), label, name == chosen).on_click(cx.listener(
                    move |app, _, _, cx| {
                        app.catalog.settings.editor = name.unwrap_or_default().to_owned();
                        app.dirty = true;
                        cx.notify();
                    },
                ))
            });
            body = body.child(
                section()
                    .child(caption("Editor"))
                    .child(
                        ui::radio_group("editor", "Editor")
                            .mt(px(8.))
                            .flex()
                            .flex_wrap()
                            .gap(px(12.))
                            .children(options),
                    )
                    .child(
                        hint("Opens files from changes and links. Automatic takes the one that is running.")
                            .mt(px(8.)),
                    ),
            );
        }

        if cfg!(desktop) && self.host.is_empty() {
            let enabled = self.management.enabled;
            let management = ui::checkbox("management", "Session management", enabled).on_click(
                cx.listener(move |app, _, _, cx| {
                    app.management.enabled = !enabled;
                    app.catalog.management_enabled = !enabled;
                    app.dirty = true;
                    cx.notify();
                }),
            );
            let help = hint(concat!(
                "Allow agents to start, prompt, close or archive local sessions. ",
                "Related sessions can share progress and messages. Parents can answer child questions. ",
                "Applies to new connections."
            ));
            body = body.child(section().child(management).child(help.mt(px(8.))));
        }
        let machine = self.machine_name(&self.host);
        let warning = hint(format!(
            "Approve requests on {machine} without asking you, including commands that delete or publish."
        ));
        let approvals = section()
            .child(caption("Force approve all"))
            .child(warning.mt(px(8.)))
            .child(ApprovalSettings {
                kernel: cx.entity(),
                host: self.approval_host().to_owned(),
                epoch: self.network_epoch,
                machine,
            });
        body.child(approvals).child(section().child(motion))
    }

    /// How copy refers to the machine behind a route.
    pub(super) fn machine_name(&self, route: &str) -> String {
        if cfg!(desktop) && (route.is_empty() || local_host(&self.mesh) == Some(route)) {
            return "this computer".into();
        }
        self.hosts
            .get(route)
            .and_then(|info| info["name"].as_str())
            .unwrap_or(route)
            .to_owned()
    }

    /// Shown above the conversation for as long as Kernel approves its requests.
    pub(super) fn approval_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = self.active()?.to_owned();
        let session = self.session().filter(|s| s.connected())?;
        let machine = self.machine_name(&session.route);
        let (scope, text) =
            approval_notice(&session.state.approvals, &session.wire["harness"], &machine)?;
        Some(
            approval_banner(
                text,
                cx.listener(move |app, _, _, cx| app.disable_force(&key, scope, cx)),
            )
            .into_any_element(),
        )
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

/// The widest rule that approves this harness's requests, and how to say so.
pub(super) fn approval_notice(
    approvals: &Value,
    harness: &Value,
    machine: &str,
) -> Option<(&'static str, String)> {
    let scope = dock::force(approvals, harness)?;
    let subject = match scope {
        "global" => format!("Approving new requests on {machine} without asking"),
        "harness" => format!(
            "Approving new {} requests on {machine} without asking",
            workspace::harness_name(harness)
        ),
        _ => "Approving new requests in this session without asking".into(),
    };
    let text = match approval_end(approvals, harness, scope) {
        Some(until) => format!("{subject} until {}", clock(until)),
        None => subject,
    };
    Some((scope, text))
}

/// When the rule for this scope ends by itself, in Unix seconds.
pub(super) fn approval_end(approvals: &Value, harness: &Value, scope: &str) -> Option<u64> {
    match scope {
        "global" => &approvals["globalUntil"],
        "session" => &approvals["sessionUntil"],
        _ => {
            let key = json!([harness["executable"], harness["args"]]).to_string();
            &approvals["harnessesUntil"][key]
        }
    }
    .as_u64()
}

pub(super) fn approval_banner(
    text: String,
    turn_off: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    row()
        .id("approval-strip")
        .role(Role::Status)
        .aria_label(text.clone())
        .flex_none()
        .gap(px(8.))
        .px(px(16.))
        .py(px(if cfg!(mobile) { 0. } else { 3. }))
        .bg(rgb(AMBER).opacity(0.1))
        .border_b_1()
        .border_color(rgb(AMBER))
        .text_size(scaled(12.))
        .child(approval_bolt(true))
        .child(div().flex_1().min_w_0().text_color(rgb(TX)).child(text))
        .child(choice("approval-strip-off", "Turn off", false).on_click(turn_off))
}

const ON_OFF: [(&str, bool); 2] = [("On", true), ("Off", false)];

pub(super) fn caption(label: &str) -> Div {
    row()
        .text_size(scaled(10.5))
        .line_height(scaled(14.7))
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
        .text_size(scaled(12.5))
        .line_height(scaled(20.))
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
    let mut buttons = ui::radio_group(label, label)
        .flex()
        .w_full()
        .border_1()
        .border_color(rgb(EDGE));
    for (index, (name, value)) in options.into_iter().enumerate() {
        buttons = buttons.child(
            ui::segment(name, name, value == current)
                .aria_position_in_set(index + 1)
                .aria_size_of_set(N)
                .when(index > 0, |b| b.border_l_1().border_color(rgb(EDGE)))
                .when(value != current, |b| {
                    b.on_click(cx.listener(move |app, _, w, cx| {
                        change(app, value, w, cx);
                        app.dirty = true;
                        app.sync(w, cx);
                    }))
                }),
        );
    }
    col().gap(px(8.)).child(caption(label)).child(buttons)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rules {
    global: bool,
    harnesses: Vec<String>,
    // The host enforces time limits. Older hosts would ignore one.
    #[serde(default)]
    timed: bool,
    #[serde(default)]
    global_until: Option<u64>,
    #[serde(default)]
    harnesses_until: HashMap<String, u64>,
    #[serde(default)]
    older: Vec<OlderRules>,
}

/// Rules of a session host that an earlier version started. Its sessions keep
/// approving by these, whatever the current rules say.
#[derive(serde::Deserialize)]
struct OlderRules {
    global: bool,
    harnesses: Vec<String>,
    sessions: Vec<String>,
    /// The host did not answer, so its rules may still be on.
    #[serde(default)]
    unknown: bool,
}
impl OlderRules {
    fn notice(&self, title: impl Fn(&str) -> Option<String>) -> String {
        let names: Vec<_> = self.sessions.iter().filter_map(|id| title(id)).collect();
        let mut text = if self.unknown {
            "Sessions from an older version of Kernel don’t answer and may still approve by themselves"
        } else {
            "Still on for sessions from an older version of Kernel"
        }
        .to_owned();
        if !names.is_empty() {
            text += &format!(": {}", names.join(", "));
        }
        text + "."
    }
}

impl Rules {
    /// Never plain "Off" while a session may still approve by itself.
    fn status(&self) -> String {
        match self.global_until {
            _ if !self.global && self.older.iter().any(|o| o.global || o.unknown) => {
                "Off for new sessions only".into()
            }
            _ if !self.global => "Off".into(),
            Some(until) => format!("On until {} · Turn off", clock(until)),
            None => "On · Turn off".into(),
        }
    }
    fn next_end(&self) -> Option<u64> {
        let ends = self.harnesses_until.values().copied();
        ends.chain(self.global_until).min()
    }
    /// Durations this host can honour. `None` stays on until turned off.
    fn grants(&self) -> &'static [(&'static str, Option<u64>)] {
        const ALL: [(&str, Option<u64>); 2] = [
            ("Turn on for 1 hour", Some(60)),
            ("Turn on until I turn it off", None),
        ];
        if self.timed { &ALL } else { &ALL[1..] }
    }
}
pub(super) fn clock(unix: u64) -> String {
    chrono::DateTime::from_timestamp(unix as i64, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default()
}
#[derive(Default)]
struct RuleState {
    rules: Option<Rules>,
    busy: bool,
    error: Option<String>,
    // Set while the user reviews what turning on All sessions means.
    confirm: Option<questions::Guard>,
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
    machine: String,
}
impl ApprovalSettings {
    fn load(app: &Kernel, host: &str, state: WeakEntity<RuleState>) {
        let route = host.to_owned();
        app.call(host, "acp_approvals", json!({}), move |_, result, _, cx| {
            let rules: Option<Rules> = result.ok().and_then(|v| serde_json::from_value(v).ok());
            // Ask the host again when a temporary grant should have ended.
            if let Some(until) = rules.as_ref().and_then(Rules::next_end) {
                let left = until.saturating_sub(chrono::Utc::now().timestamp().max(0) as u64);
                let state = state.clone();
                cx.spawn(async move |app, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(left.max(5) + 1))
                        .await;
                    let _ = app.update(cx, |app, _| {
                        if state.upgrade().is_some() {
                            Self::load(app, &route, state);
                        }
                    });
                })
                .detach();
            }
            let _ = state.update(cx, |state, cx| {
                state.busy = false;
                state.rules = rules;
                if state.rules.is_none() {
                    state.error = Some("Cannot load approvals from that machine.".into());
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
            s.confirm = None;
            cx.notify();
        });
        let host = self.host.clone();
        let state = state.downgrade();
        self.kernel.read(cx).call(
            &self.host,
            "acp_set_approval",
            args,
            move |app, result, _, cx| {
                // Part of a change can succeed, so read the rules again either way.
                let reload = state.upgrade().is_some() && app.approval_host() == host;
                let _ = state.update(cx, |s, cx| {
                    s.busy = reload;
                    s.error = result.err();
                    cx.notify();
                });
                if reload {
                    Self::load(app, &host, state);
                }
            },
        );
    }
}
impl RenderOnce for ApprovalSettings {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        if cfg!(mobile) && self.host.is_empty() {
            return hint("Cannot load approvals from that machine.").mt(px(8.));
        }
        let key = SharedString::from(format!("approval-settings:{}:{}", self.epoch, self.host));
        let state = w.use_keyed_state(key, cx, |_, cx| {
            Self::load(self.kernel.read(cx), &self.host, cx.weak_entity());
            RuleState::default()
        });
        let current = state.read(cx);
        let machine = &self.machine;
        let mut body = col().gap(px(8.)).mt(px(8.));
        if let Some(rules) = &current.rules {
            let rule = |index: usize, label: String| {
                ui::control(("approval-rule", index), Role::Button, label)
                    .w_full()
                    .min_h(px(44.))
                    .px(px(12.))
                    .gap(px(10.))
                    .border_1()
                    .border_color(rgb(EDGE))
                    .text_color(rgb(MUTED))
                    .justify_between()
                    .hover(|s| s.text_color(rgb(TX)).border_color(rgb(DIM)))
                    .blocked(current.busy.then_some("Updating approvals."))
            };
            let button = |index: usize, label: String, args: Value| {
                let state = state.clone();
                let panel = self.clone();
                rule(index, label).on_click(move |_, _, cx| panel.change(&state, args.clone(), cx))
            };
            if let Some(guard) = current.confirm.filter(|_| !rules.global) {
                let mut buttons = row().flex_wrap().gap(px(8.)).child(
                    choice("approve-all-cancel", "Cancel", false).on_click({
                        let state = state.clone();
                        move |_, _, cx| {
                            state.update(cx, |s, cx| {
                                s.confirm = None;
                                cx.notify();
                            })
                        }
                    }),
                );
                for (index, (label, minutes)) in rules.grants().iter().enumerate() {
                    let mut args = json!({"scope":"global","enabled":true});
                    if let Some(minutes) = minutes {
                        args["minutes"] = json!(minutes);
                    }
                    let state = state.clone();
                    let panel = self.clone();
                    buttons = buttons.child(
                        choice(("approve-all-confirm", index), *label, false)
                            .border_color(rgb(AMBER))
                            .on_click(move |_, _, cx| {
                                if guard.open(Instant::now()) {
                                    panel.change(&state, args.clone(), cx)
                                }
                            }),
                    );
                }
                body = body.child(
                    col()
                        .id("approve-all-review")
                        .role(Role::Group)
                        .aria_label(format!("Approve everything on {machine}?"))
                        .gap(px(8.))
                        .p(px(12.))
                        .border_1()
                        .border_color(rgb(AMBER))
                        .bg(rgb(AMBER).opacity(0.05))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Approve everything on {machine}?")),
                        )
                        .child(
                            hint(format!(
                                "Every agent in every current and future session on {machine} can run commands, change files and delete data without asking you. This includes sessions started from your other devices. Requests already waiting still need your answer."
                            ))
                            .text_color(rgb(TX)),
                        )
                        .child(buttons),
                );
            } else {
                let state = state.clone();
                let status = rules.status();
                let on = rules.global;
                let label = format!("Force approve all sessions on {machine}: {status}");
                let toggle = if on {
                    button(0, label, json!({"scope":"global","enabled":false}))
                } else {
                    rule(0, label).on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| {
                            s.confirm = Some(questions::Guard::new(Instant::now()));
                            cx.notify();
                        })
                    })
                };
                body = body.child(
                    toggle
                        .toggled(on)
                        .when(rules.global, |b| {
                            b.text_color(rgb(AMBER))
                                .border_color(rgb(AMBER))
                                .bg(rgb(AMBER).opacity(0.1))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(format!("All sessions on {machine}")),
                        )
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(status)),
                );
            }
            if !rules.harnesses.is_empty() {
                body = body.child(hint(if rules.global {
                    "These rules stay on if you turn off All sessions."
                } else {
                    "Always approve for these harnesses:"
                }));
            }
            for (index, key) in rules.harnesses.iter().enumerate() {
                let name = rule_name(key);
                let (end, off) = match rules.harnesses_until.get(key) {
                    Some(until) => {
                        let end = format!(", on until {}", clock(*until));
                        (end, format!("On until {} · Turn off", clock(*until)))
                    }
                    None => (String::new(), "Turn off".to_owned()),
                };
                body = body.child(
                    button(
                        index + 1,
                        format!("Turn off force approve for all {name} sessions{end}"),
                        json!({"scope":"harness","harnessKey":key,"enabled":false}),
                    )
                    .child(div().flex_1().min_w_0().child(name))
                    .child(off),
                );
            }
            let mut index = rules.harnesses.len() + 1;
            for older in rules.older.iter().filter(|_| !rules.global) {
                let app = self.kernel.read(cx);
                let notice = older.notice(|id| {
                    let mut all = app.catalog.sessions.iter();
                    let e =
                        all.find(|e| e.host == self.host && e.session_id.as_deref() == Some(id));
                    e.map(|e| e.title.clone())
                });
                body = body.child(
                    hint(notice.clone())
                        .id(("approval-older", index))
                        .role(Role::Status)
                        .aria_label(notice)
                        .text_color(rgb(AMBER)),
                );
                let global = json!({"scope":"global","enabled":false});
                let mut rows = vec![];
                if older.unknown {
                    rows.push(("All older sessions".into(), "Try again", global));
                } else if older.global {
                    rows.push(("All older sessions".into(), "On · Turn off", global));
                }
                for key in older
                    .harnesses
                    .iter()
                    .filter(|k| !rules.harnesses.contains(k))
                {
                    rows.push((
                        format!("Older {} sessions", rule_name(key)),
                        "On · Turn off",
                        json!({"scope":"harness","harnessKey":key,"enabled":false}),
                    ));
                }
                for (name, action, args) in rows {
                    body = body.child(
                        button(index, format!("{name}: {action}"), args)
                            .child(div().flex_1().min_w_0().child(name))
                            .child(action),
                    );
                    index += 1;
                }
            }
        }
        body.when_some(current.error.clone(), |b, error| {
            b.child(hint(error).text_color(rgb(RED)))
        })
    }
}
#[cfg(test)]
mod tests {
    use super::approval_notice;
    use super::{
        AMBER, Appearance, BG, DIM, GREEN, HOVER, LIGHT, MUTED, Motion, ON_AMBER, PANEL, READABLE,
        RED, Rules, Settings, TX, TextSize, amber_fill, json, rgb, rule_name, sidebar,
    };
    use gpui_kit::Rgba;
    fn contrast(a: Rgba, b: Rgba) -> f32 {
        super::contrast(super::luminance(a), super::luminance(b))
    }
    #[test]
    fn text_on_a_tint_meets_aa_contrast_in_both_themes() {
        use crate::{content::output::Hue, diff};
        for light in [false, true] {
            LIGHT.set(light);
            let check = |what: &str, text: Rgba, ground: Rgba| {
                let ratio = contrast(text, ground);
                assert!(ratio >= READABLE, "{what} light={light}: {ratio:.2}");
            };
            for (sign, color) in [("+", GREEN), ("-", RED), (" ", TX)] {
                let tint = |amount| rgb(BG).blend(rgb(color).opacity(amount));
                if color != TX {
                    check(sign, rgb(color), tint(diff::TINT));
                    check("number", rgb(diff::number_color(false)), tint(diff::TINT));
                    check("changed", rgb(TX), tint(diff::TINT));
                }
                check(
                    "picked number",
                    rgb(diff::number_color(true)),
                    tint(diff::PICKED),
                );
                check("picked line", rgb(TX), tint(diff::PICKED));
                check("picked context", rgb(MUTED), tint(diff::PICKED));
            }
            for ground in [BG, PANEL, HOVER].map(rgb) {
                for hue in Hue::ALL {
                    check(&format!("{hue:?}"), hue.color(), ground);
                }
            }
        }
        LIGHT.set(false);
    }
    #[test]
    fn text_tokens_meet_aa_contrast_in_both_themes() {
        for light in [false, true] {
            LIGHT.set(light);
            for ground in [BG, PANEL, HOVER].map(rgb) {
                let ratios = [TX, MUTED, DIM].map(|c| contrast(rgb(c), ground));
                // Three visibly different steps, all of them readable.
                assert!(ratios[0] > ratios[1] * 1.4 && ratios[1] > ratios[2] * 1.4);
                for color in [TX, MUTED, DIM, AMBER, GREEN, RED] {
                    let ratio = contrast(rgb(color), ground);
                    assert!(ratio >= 4.5, "{color:06x} light={light}: {ratio:.2}");
                }
            }
            // Accent text also sits on a faint wash of its own colour.
            let (amber, panel) = (rgb(AMBER), rgb(PANEL));
            let mix = |a: f32, b: f32| a * 0.1 + b * 0.9;
            let wash = Rgba {
                r: mix(amber.r, panel.r),
                g: mix(amber.g, panel.g),
                b: mix(amber.b, panel.b),
                a: 1.,
            };
            assert!(contrast(amber, wash) >= 4.5);
            assert!(contrast(rgb(ON_AMBER), amber_fill()) >= 4.5);
            assert!(contrast(rgb(BG), rgb(TX)) >= 4.5);
            // The outline of a filled mark, and a session that is not running.
            assert!(contrast(rgb(AMBER), rgb(PANEL)) >= 3.);
            for ground in [PANEL, HOVER].map(rgb) {
                let (mark, a) = (rgb(DIM), sidebar::IDLE);
                let mix = |a1: f32, b: f32| a1 * a + b * (1. - a);
                let faded = Rgba {
                    r: mix(mark.r, ground.r),
                    g: mix(mark.g, ground.g),
                    b: mix(mark.b, ground.b),
                    a: 1.,
                };
                assert!(contrast(faded, ground) >= 3.);
            }
        }
        LIGHT.set(false);
    }
    #[test]
    fn notice_names_the_scope_machine_and_end() {
        let kit = json!({"executable":"/bin/kit","args":["acp"]});
        let mut approvals =
            json!({"global":true,"globalUntil":0,"harnesses":["[\"/bin/kit\",[\"acp\"]]"]});
        // The new-session form may not have a harness yet.
        let (scope, text) = approval_notice(&approvals, &json!(null), "Studio").unwrap();
        assert_eq!(scope, "global");
        assert!(text.starts_with("Approving new requests on Studio without asking until "));
        approvals["global"] = json!(false);
        assert_eq!(
            approval_notice(&approvals, &kit, "Studio"),
            Some((
                "harness",
                "Approving new Kit requests on Studio without asking".into()
            ))
        );
        assert_eq!(approval_notice(&approvals, &json!(null), "Studio"), None);
        approvals["harnessesUntil"] = json!({"[\"/bin/kit\",[\"acp\"]]":60});
        let (_, text) = approval_notice(&approvals, &kit, "Studio").unwrap();
        assert!(text.contains(" without asking until "));
        let session = json!({"session":true,"sessionUntil":60});
        let (scope, text) = approval_notice(&session, &kit, "Studio").unwrap();
        assert!(scope == "session" && text.contains(" until "));
        assert_eq!(approval_notice(&json!(null), &kit, "Studio"), None);
    }
    #[test]
    fn time_limits_are_offered_only_by_hosts_that_enforce_them() {
        let rules = |v| serde_json::from_value::<Rules>(v).unwrap();
        let old = rules(json!({"global":false,"harnesses":[]}));
        assert_eq!(old.grants(), [("Turn on until I turn it off", None)]);
        let new = rules(json!({"global":true,"harnesses":[],"timed":true,"globalUntil":1}));
        assert_eq!(new.grants()[0].1, Some(60));
        assert_eq!(new.global_until, Some(1));
    }
    #[test]
    fn approval_never_reads_as_off_while_older_sessions_may_approve() {
        let rules = |v| serde_json::from_value::<Rules>(v).unwrap();
        let title = |id: &str| (id == "s").then(|| "Fix the login".to_owned());
        assert_eq!(
            rules(json!({"global":false,"harnesses":[]})).status(),
            "Off"
        );
        for (older, says) in [
            (
                json!({"global":true,"harnesses":[],"sessions":["s"]}),
                "Still on",
            ),
            (
                json!({"unknown":true,"global":false,"harnesses":[],"sessions":["s"]}),
                "may still approve",
            ),
        ] {
            let rules = rules(json!({"global":false,"harnesses":[],"older":[older]}));
            assert_eq!(rules.status(), "Off for new sessions only");
            let notice = rules.older[0].notice(title);
            assert!(
                notice.contains(says) && notice.ends_with(": Fix the login."),
                "{notice}"
            );
        }
    }
    #[test]
    fn rule_labels_match_known_harnesses_and_keep_invalid_rules_removable() {
        assert_eq!(rule_name(r#"["/bin/kit",["acp"]]"#), "Kit");
        assert_eq!(rule_name("invalid"), "Unknown harness");
    }
    #[test]
    fn text_size_combines_with_the_system_within_a_safe_range() {
        assert_eq!(TextSize::Default.scale(1.), 1.);
        assert_eq!(TextSize::Large.scale(1.), 1.12);
        assert!(TextSize::Default.scale(1.18) > 1.);
        assert_eq!(TextSize::Larger.scale(3.), 1.25);
        assert_eq!(TextSize::Small.scale(0.5), 0.9);
        let old: Settings = serde_json::from_value(json!({"theme":"dark"})).unwrap();
        assert_eq!(
            (old.motion, old.text_size),
            (Motion::System, TextSize::Default)
        );
    }
    #[gpui_kit::test]
    fn motion_choice_reaches_library_components(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            for (choice, reduced) in [(Motion::Reduce, true), (Motion::Allow, false)] {
                choice.apply(cx);
                assert_eq!(cx.reduce_motion(), reduced);
            }
        });
    }
    #[test]
    fn saved_settings_without_the_newer_choices_keep_every_alert() {
        let old: Settings = serde_json::from_value(json!({"notifications":true})).unwrap();
        assert!(old.notifications && old.finished_alerts && old.editor.is_empty());
        let off: Settings = serde_json::from_value(json!({"notifications":false})).unwrap();
        assert!(!off.notifications);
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
