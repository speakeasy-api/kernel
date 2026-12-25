use super::*;

#[derive(Default)]
pub(crate) struct Sheet {
    pub(crate) open: Option<String>,
    filter: OnceCell<Entity<InputState>>,
    save_default: bool,
    profile: Option<ProfileForm>,
    standalone: bool,
}

struct ProfileForm {
    name: Entity<InputState>,
    existing: Vec<String>,
    replace: Option<String>,
    error: Option<String>,
}

fn controls(config: &[Value]) -> Vec<&Value> {
    let mut options = pickers(config);
    options.retain(|o| o["type"] == "boolean" || !model(o));
    options.sort_by_key(|o| o["type"] == "boolean");
    options
}

fn enabled(o: &Value, running: bool, locked: bool) -> bool {
    !locked && (!running || o["category"].as_str().unwrap_or(text(&o["configId"])) == "mode")
}

fn trigger(id: impl Into<ElementId>, role: Role, label: impl Into<SharedString>) -> ui::Control {
    ui::control(id, role, label)
        .hover(|s| s.bg(rgb(HOVER)))
        .min_h(px(44.))
        .px(px(8.))
        .gap(px(8.))
        .justify_between()
        .flex_none()
}

impl Kernel {
    fn choose_setting(&mut self, id: &str, value: Value, w: &mut Window, cx: &mut Context<Self>) {
        let save = self.preferences.sheet.save_default;
        self.preferences.sheet = Sheet::default();
        // The chosen row is gone. Focus on the dialog also closes a phone keyboard.
        w.focus(&self.dialog.handle, cx);
        cx.notify();
        let Some(key) = self.active() else { return };
        let Some(session) = self.sessions.get(key).filter(|s| s.connected()) else {
            return;
        };
        let Some(o) = session.state.config.iter().find(|o| o["configId"] == id) else {
            return;
        };
        if enabled(o, session.state.running, self.preferences_blocked(key))
            && (save || o["currentValue"] != value)
        {
            self.configure_option(key, id, &value, None, save);
        }
    }

    fn setting_choices(
        &self,
        o: &Value,
        can_save: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let sheet = &self.preferences.sheet;
        let mut menu = col().border_1().border_color(rgb(EDGE)).bg(rgb(BG));
        let options = choices(o);
        let mut query = String::new();
        if options.len() > 10 {
            let input = sheet.filter.get_or_init(|| {
                let field = cx.new(|cx| {
                    InputState::new(w, cx).placeholder(format!(
                        "Filter {} {}s",
                        options.len(),
                        text(&o["name"]).to_lowercase()
                    ))
                });
                cx.subscribe(&field, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify()
                    }
                })
                .detach();
                field
            });
            query = input.read(cx).value().trim().to_lowercase();
            menu = menu.child(Input::new(input));
        }
        let mut list = col()
            .id("setting-choices")
            .role(Role::ListBox)
            .aria_label(text(&o["name"]).to_owned())
            .max_h(w.viewport_size().height * 0.4)
            .overflow_y_scroll();
        let mut last = None;
        for (i, (group, item)) in options.into_iter().enumerate() {
            let name = text(&item["name"]);
            let value = item["value"].clone();
            if !query.is_empty()
                && !format!("{group} {name} {}", label(&value))
                    .to_lowercase()
                    .contains(&query)
            {
                continue;
            }
            if last != Some(group) && !group.is_empty() {
                list = list.child(settings::caption(group).p(px(8.)));
            }
            last = Some(group);
            let id = text(&o["configId"]).to_owned();
            list = list.child(
                trigger(
                    ("setting-choice", i),
                    Role::ListBoxOption,
                    if name.is_empty() {
                        label(&value)
                    } else {
                        name.to_owned()
                    },
                )
                .aria_selected(value == o["currentValue"])
                .when_some(item["description"].as_str(), |el, d| {
                    el.aria_description(d.to_owned())
                })
                .child(
                    col()
                        .min_w_0()
                        .flex_1()
                        .child(if name.is_empty() {
                            label(&value)
                        } else {
                            name.to_owned()
                        })
                        .when_some(item["description"].as_str(), |el, d| {
                            el.child(
                                div()
                                    .text_size(scaled(11.))
                                    .text_color(rgb(MUTED))
                                    .child(d.to_owned()),
                            )
                        }),
                )
                .when(value == o["currentValue"], |el| {
                    el.child(icon("check", 16., TX))
                })
                .on_click(
                    cx.listener(move |app, _, w, cx| app.choose_setting(&id, value.clone(), w, cx)),
                ),
            );
        }
        if last.is_none() {
            list = list.child(div().p(px(8.)).child("No matches."));
        }
        menu.child(list).when(can_save, |el| {
            el.child(
                ui::checkbox("setting-default", "Save as default", sheet.save_default)
                    .min_h(px(if cfg!(mobile) { ui::TOUCH } else { 38. }))
                    .px(px(8.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.preferences.sheet.save_default ^= true;
                        cx.notify();
                    })),
            )
        })
    }

    pub(crate) fn configuration_overlay(
        &self,
        width: f32,
        height: f32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.preferences.sheet.standalone
            && let Some(profile) = &self.preferences.sheet.profile
        {
            return self.profile_dialog(profile, width, height, cx);
        }
        let mut body = col()
            .px(px(12.))
            .pt(px(6.))
            .pb(px(12.))
            .font_family(MONO)
            .text_size(scaled(13.))
            .child(
                row()
                    .min_h(px(44.))
                    .flex_none()
                    .justify_between()
                    .pl(px(8.))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child("Session settings")
                    .child(view::dialog_close(cx)),
            );
        if let Some(s) = self.session() {
            let locked = !s.connected()
                || self
                    .active()
                    .is_none_or(|key| self.preferences_blocked(key));
            let waiting = if locked {
                "The agent is not ready to change this."
            } else {
                "This can change when the turn ends."
            };
            let force = dock::force(&s.state.approvals, &s.wire["harness"]).is_some();
            let harness = workspace::harness_name(&s.wire["harness"]);
            for (i, o) in controls(&s.state.config).into_iter().enumerate() {
                let id = text(&o["configId"]).to_owned();
                let on = o["currentValue"] == true;
                let boolean = o["type"] == "boolean";
                let open = self.preferences.sheet.open.as_ref() == Some(&id);
                let disabled = !enabled(o, s.state.running, locked);
                let forced = force && !boolean && o["category"] == "mode";
                let name = match text(&o["category"]) {
                    "thought_level" if !boolean => "Effort".to_owned(),
                    // Kernel's rule decides now, so this is only the agent's own.
                    "mode" if forced => format!("{harness}’s own mode"),
                    "mode" if !boolean => "Mode".to_owned(),
                    _ => text(&o["name"]).to_owned(),
                };
                let name = name.as_str();
                let mut row = if boolean {
                    trigger(("configuration", i), Role::Switch, name.to_owned()).toggled(on)
                } else {
                    trigger(
                        ("configuration", i),
                        Role::Button,
                        format!("{name}: {}", value_name(o)),
                    )
                    .aria_expanded(open)
                }
                .child(
                    div()
                        .text_color(rgb(if boolean { TX } else { MUTED }))
                        .child(name.to_owned()),
                );
                if boolean {
                    row = row.child(
                        div()
                            .w(px(24.))
                            .p(px(2.))
                            .rounded_full()
                            .bg(rgb(if on { TX } else { DIM }))
                            .child(
                                div()
                                    .size(px(10.))
                                    .when(on, |el| el.ml(px(10.)))
                                    .rounded_full()
                                    .bg(rgb(BG)),
                            ),
                    );
                } else {
                    row = row
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_right()
                                .child(value_name(o)),
                        )
                        .child(icon("chevron-down", 14., MUTED));
                }
                body = body.child(
                    row.blocked(disabled.then_some(waiting))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            a.preferences.sheet = Sheet::default();
                            if boolean {
                                a.choose_setting(&id, json!(!on), w, cx);
                            } else {
                                if !open {
                                    a.preferences.sheet.open = Some(id.clone());
                                }
                                cx.notify();
                            }
                        })),
                );
                if forced {
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .px(px(8.))
                            .pb(px(8.))
                            .gap(px(6.))
                            .text_size(scaled(12.))
                            .text_color(rgb(AMBER))
                            .child(approval_bolt(true))
                            .child(div().min_w_0().child(format!(
                                "Force approve is on. Kernel approves what {harness} asks."
                            ))),
                    );
                }
                if open && !disabled {
                    body = body.child(self.setting_choices(o, kit_defaults(&s.wire), w, cx));
                }
            }
            body = body.child(
                trigger("save-as-profile", Role::Button, "Save as profile")
                    .justify_start()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(icon("bookmark", 16., TX))
                    .child("Save as profile")
                    .blocked(locked.then_some(waiting))
                    .on_click(cx.listener(|a, _, w, cx| a.open_profile_form(false, w, cx))),
            );
        }
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_end()
            .justify_center()
            .bg(rgba(0x00000080))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|a, _, w, cx| a.show(Panel::None, w, cx)),
            )
            .child(
                div()
                    .id("configuration-sheet")
                    .w(px(width.min(480.)))
                    .max_h(px(height.min(f32::from(w.viewport_size().height) * 0.8)))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(rgb(EDGE))
                    .bg(rgb(PANEL))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(body),
            )
            .when_some(self.preferences.sheet.profile.as_ref(), |el, profile| {
                el.child(self.profile_dialog(profile, width, height, cx))
            })
    }

    pub(crate) fn open_profile_form(
        &mut self,
        standalone: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.session() else { return };
        let existing = load_profiles(text(&s.wire["network"]), text(&s.wire["host"]))
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.name)
            .collect();
        let name = cx.new(|cx| InputState::new(w, cx).placeholder("e.g. Code review"));
        cx.subscribe(&name, |app, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(p) = app.preferences.sheet.profile.as_mut()
            {
                p.replace = None;
                p.error = None;
                cx.notify();
            }
        })
        .detach();
        self.preferences.sheet = Sheet {
            standalone,
            profile: Some(ProfileForm {
                name,
                existing,
                replace: None,
                error: None,
            }),
            ..Default::default()
        };
        cx.notify();
    }

    fn dismiss_profile(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.preferences.sheet.standalone {
            self.show(Panel::None, w, cx);
        } else {
            self.preferences.sheet.profile = None;
            w.focus(&self.dialog.handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn configuration_key(
        &mut self,
        key: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.preferences.sheet.profile.is_some() {
            if key.key == "escape" {
                self.dismiss_profile(w, cx);
                return true;
            }
            return false;
        }
        if self.preferences.sheet.open.is_some() {
            if key.key == "escape" {
                self.preferences.sheet = Sheet::default();
                w.focus(&self.dialog.handle, cx);
                cx.notify();
                return true;
            }
        }
        false
    }

    fn profile_dialog(
        &self,
        p: &ProfileForm,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut form = col()
            .p(px(20.))
            .gap(px(10.))
            .text_size(scaled(14.))
            .child(div().text_size(scaled(18.)).child("Save as profile"));
        if let Some(s) = self.session() {
            form = form.child(workspace::harness_name(&s.wire["harness"]).to_owned());
            for o in pickers(&s.state.config) {
                form = form.child(
                    row()
                        .justify_between()
                        .child(text(&o["name"]).to_owned())
                        .child(value_name(o)),
                );
            }
        }
        form = form
            .child(settings::caption("New profile name"))
            .child(Input::new(&p.name));
        if !p.existing.is_empty() {
            form = form.child(settings::caption("Or replace settings in"));
        }
        let mut existing = ui::radio_group("existing-profiles", "Replace an existing profile")
            .flex()
            .flex_col()
            .gap(px(4.));
        for (i, name) in p.existing.iter().cloned().enumerate() {
            existing = existing.child(
                ui::radio(
                    ("existing-profile", i),
                    name.clone(),
                    p.replace.as_ref() == Some(&name),
                )
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(p) = app.preferences.sheet.profile.as_mut() {
                        p.replace = Some(name.clone());
                        p.error = None;
                        cx.notify();
                    }
                })),
            );
        }
        form = form.when(!p.existing.is_empty(), |el| el.child(existing));
        let overwrite = p.replace.is_some();
        let name = p
            .replace
            .clone()
            .unwrap_or_else(|| p.name.read(cx).value().trim().to_owned());
        let disabled = name.is_empty();
        form = form
            .when_some(p.error.as_ref(), |el, e| {
                el.child(div().text_color(rgb(RED)).child(e.clone()))
            })
            .child(
                row()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button("cancel-profile", "Cancel", false).on_click(cx.listener(
                            |a, _, w, cx| {
                                a.dismiss_profile(w, cx);
                            },
                        )),
                    )
                    .child(
                        button(
                            "save-profile",
                            if overwrite {
                                "Update profile"
                            } else {
                                "Save profile"
                            },
                            true,
                        )
                        .disabled(disabled)
                        .when(!disabled, |el| {
                            el.on_click(cx.listener(move |a, _, w, cx| {
                                let Some(s) = a.session().filter(|s| s.connected()) else {
                                    return;
                                };
                                match save_profile(s, &name, overwrite) {
                                    Ok(()) => {
                                        a.dismiss_profile(w, cx);
                                    }
                                    Err(e) => {
                                        if let Some(p) = a.preferences.sheet.profile.as_mut() {
                                            p.error = Some(e)
                                        }
                                    }
                                }
                                cx.notify();
                            }))
                        }),
                    ),
            );
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .pt(px(self.notice_inset.get()))
            .bg(rgba(0x00000066))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("profile-form")
                    .w(px((width - 32.).min(400.)))
                    .max_h(px(height - 32.))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(rgb(EDGE))
                    .bg(rgb(PANEL))
                    .child(form),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{controls, enabled, json};
    #[::core::prelude::v1::test]
    fn compact_controls_exclude_model_and_stack_switches_last() {
        let options = [
            json!({"configId":"fast","type":"boolean"}),
            json!({"configId":"mode","type":"select"}),
            json!({"configId":"engine","category":"model","type":"select"}),
            json!({"configId":"effort","category":"thought_level","type":"select"}),
        ];
        let rows = controls(&options);
        assert_eq!(rows, vec![&options[3], &options[1], &options[0]]);
        assert!(enabled(rows[1], true, false));
        assert!(!enabled(rows[1], true, true));
        assert!(!enabled(rows[0], true, false));
    }
}
