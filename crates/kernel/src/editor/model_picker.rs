use super::*;

type Harnesses = Result<Vec<(String, Value)>, String>;

#[derive(Default)]
pub(super) struct ModelPicker {
    request: u64,
    harnesses: Option<Harnesses>,
    pub(super) save: bool,
}

impl ModelPicker {
    pub(super) fn reset(&mut self) {
        self.request += 1;
        self.harnesses = None;
        self.save = false;
    }
}

fn visible_models<'a>(model: &'a Value, harness: &str, query: &str) -> Vec<(&'a str, &'a Value)> {
    let all = query.is_empty() || harness.to_lowercase().contains(query);
    choices(model)
        .into_iter()
        .filter(|(provider, option)| {
            all || [*provider, string(&option["name"]), string(&option["value"])]
                .join(" ")
                .to_lowercase()
                .contains(query)
        })
        .collect()
}

fn model_row(model: &Value, v: &Value) -> OptionRow {
    OptionRow {
        title: string(&v["name"]).into(),
        detail: string(&v["description"]).into(),
        value: v["value"].clone(),
        current: v["value"] == model["currentValue"],
    }
}

impl Editor {
    fn model(&self) -> Option<&Value> {
        self.config
            .iter()
            .find(|c| category(c) == "model" && c["type"] == "select")
    }

    pub(super) fn discover_harnesses(&mut self, cx: &mut Context<Self>) {
        self.model_picker.reset();
        if self.preview {
            self.model_picker.harnesses = Some(Ok(vec![]));
            return;
        }
        cx.emit(EditorEvent::DiscoverHarnesses(self.model_picker.request));
    }

    pub(crate) fn resume_model_picker(
        &mut self,
        query: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_model(w, cx);
        if self.menu == Some(Menu::Model) && !query.is_empty() {
            self.filter.update(cx, |s, cx| s.set_value(query, w, cx));
            self.select_initial(cx);
        }
    }

    pub(crate) fn set_harnesses(
        &mut self,
        request: u64,
        result: Harnesses,
        cx: &mut Context<Self>,
    ) {
        if self.menu == Some(Menu::Model) && self.model_picker.request == request {
            self.model_picker.harnesses = Some(result);
            cx.notify();
        }
    }

    pub(super) fn can_save_model(&self) -> bool {
        self.model().is_some()
            && !self.running
            && self.gate.lock.is_none()
            && preferences::kit_defaults(&self.wire)
    }

    pub(super) fn choose_model_option(&mut self, item: OptionRow, cx: &mut Context<Self>) {
        let Some(model) = self.model().filter(|c| self.can_set(c)) else {
            return;
        };
        let id = config_id(model).to_owned();
        if self.model_picker.save && self.can_save_model() {
            cx.emit(EditorEvent::SaveDefault {
                id,
                value: item.value,
            });
        } else if !item.current {
            cx.emit(EditorEvent::Config {
                id,
                value: item.value,
            });
        }
    }

    pub(super) fn model_options(&self, cx: &App) -> Vec<OptionRow> {
        let Some(model) = self.model() else {
            return Vec::new();
        };
        let query = self.filter.read(cx).value().trim().to_lowercase();
        visible_models(
            model,
            workspace::harness_name(&self.wire["harness"]),
            &query,
        )
        .into_iter()
        .map(|(_, v)| model_row(model, v))
        .collect()
    }

    fn harness_tabs(
        &self,
        query: &str,
        rail: bool,
        w: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let current = &self.wire["harness"];
        let mut tabs = vec![(workspace::harness_name(current), current, true)];
        // The toolbar opens this menu only when the session can change.
        let can_switch = self.gate.lock.is_none() && !self.running && self.pending == 0;
        let status = match &self.model_picker.harnesses {
            None => Some("Checking harnesses…"),
            Some(Err(_)) => Some("Couldn’t check for harnesses."),
            Some(Ok(others)) => {
                tabs.extend(others.iter().map(|(name, h)| (name.as_str(), h, false)));
                tabs.sort_by_key(|(_, h, _)| workspace::registered(h));
                if others.is_empty() {
                    Some("No other enabled harnesses installed.")
                } else if self.pending > 0 {
                    Some("You can switch when your attachments are added.")
                } else if !self.fresh {
                    Some("Another harness opens a new session. This one stays here.")
                } else if self.has_input(cx) {
                    Some("Your draft and attachments move with you.")
                } else {
                    None
                }
            }
        };
        let mut bar = if rail {
            col().gap(px(2.))
        } else {
            row().flex_wrap().gap(px(4.))
        };
        for (i, (name, harness, active)) in tabs.into_iter().enumerate() {
            let target = harness.clone();
            let title = if self.fresh {
                format!("Switch to {name}")
            } else {
                format!("Open a new {name} session in this workspace")
            };
            // A search picks out the harnesses it matches; the rest stay readable.
            let matched = !query.is_empty() && name.to_lowercase().contains(query);
            let color = if active || matched { TX } else { MUTED };
            let label = if active {
                format!("{name}, current harness")
            } else {
                title.clone()
            };
            bar = bar.child(
                ui::control(("harness-tab", i), Role::Tab, label)
                    .aria_selected(active)
                    .flex_none()
                    .gap(px(if rail { 8. } else { 5. }))
                    .px(px(if rail { 8. } else { 6. }))
                    .min_h(px(if touch_targets(w) {
                        44.
                    } else if rail {
                        31.
                    } else {
                        25.
                    }))
                    .text_size(scaled(12.))
                    .line_height(scaled(15.))
                    .font_family(SANS)
                    .text_color(rgb(color))
                    .when(active, |s| s.bg(rgb(HOVER)))
                    .when(matched, |s| s.font_weight(FontWeight::MEDIUM).underline())
                    .disabled(!active && !can_switch)
                    .when(!active && can_switch, |s| {
                        s.hover(|s| s.bg(rgb(HOVER)).text_color(rgb(TX)))
                            .tooltip(tip(title))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.menu = None;
                                let query = this.filter.read(cx).value().to_string();
                                cx.emit(EditorEvent::SwitchHarness(target.clone(), query));
                                cx.notify();
                            }))
                    })
                    .child(harness_icon(workspace::harness_id(harness), 14., color))
                    .child(name.to_owned()),
            );
        }
        col()
            .id("harness-tabs")
            .flex_none()
            .overflow_y_scroll()
            .border_color(rgb(LINE))
            .when_else(
                rail,
                |s| s.w(relative(0.4)).max_w(px(156.)).border_r_1().p(px(6.)),
                |s| s.border_b_1().px(px(10.)).py(px(8.)).max_h(relative(0.45)),
            )
            .child(bar)
            .when_some(status, |s, msg| {
                s.child(
                    div()
                        .id("tab-status")
                        .mt(px(5.))
                        .text_size(scaled(11.))
                        .text_color(rgb(MUTED))
                        .child(msg),
                )
            })
            .when(matches!(self.model_picker.harnesses, Some(Err(_))), |s| {
                s.child(row().mt(px(5.)).text_size(scaled(12.)).child(
                    ui::button("retry-discovery", "Check again", ui::Kind::Secondary).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.discover_harnesses(cx);
                            cx.notify();
                        }),
                    ),
                ))
            })
    }

    fn model_list(&self, query: &str, w: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let name = workspace::harness_name(&self.wire["harness"]);
        let mut list = col()
            .id("models")
            .role(Role::ListBox)
            .aria_label("Models")
            .min_h_0()
            .flex_1()
            .py(px(4.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let hint = |msg: String| div().p(px(14.)).text_color(rgb(MUTED)).child(msg);
        let Some(model) = self.model() else {
            return list.child(hint(format!("No models available in {name}.")));
        };
        let visible = visible_models(model, name, query);
        let Some((first, _)) = visible.first() else {
            return list.child(hint(format!("No matching models in {name}.")));
        };
        let grouped = visible.iter().any(|(group, _)| group != first);
        let mut previous = "";
        for (i, (group, v)) in visible.into_iter().enumerate() {
            let item = model_row(model, v);
            let active = self.selected == i;
            let option = row()
                .id(("model", i))
                .cursor_pointer()
                .items_start()
                .px(px(14.))
                .py(px(6.))
                .gap(px(10.))
                .when(touch_targets(w), |s| s.min_h(px(44.)))
                .when(active, |s| s.bg(rgb(HOVER)))
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.selected != i {
                        this.selected = i;
                        cx.notify();
                    }
                }))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            mono()
                                .text_size(scaled(12.5))
                                .line_height(scaled(15.))
                                .truncate()
                                .text_color(rgb(if active || item.current { TX } else { MUTED }))
                                .child(item.title.clone()),
                        )
                        .when(!item.detail.is_empty(), |s| {
                            s.child(
                                div()
                                    .text_size(scaled(11.5))
                                    .line_height(scaled(16.))
                                    .text_color(rgb(DIM))
                                    .child(item.detail.clone()),
                            )
                        }),
                )
                .child(
                    mono()
                        .w(px(14.))
                        .text_size(scaled(12.5))
                        .line_height(scaled(15.))
                        .text_color(rgb(TX))
                        .child(if item.current { "✓" } else { "" }),
                )
                .role(Role::ListBoxOption)
                .aria_label(if item.detail.is_empty() {
                    item.title.clone()
                } else {
                    format!("{}, {}", item.title, item.detail)
                })
                .aria_selected(item.current)
                .when(active, |s| s.aria_active_descendant())
                .on_click(cx.listener(move |this, _, w, cx| this.choose(item.clone(), w, cx)));
            // Keep one scroll child per option so keyboard indices stay in sync.
            list = list.child(
                col()
                    .flex_none()
                    .when(grouped && group != previous && !group.is_empty(), |s| {
                        s.child(
                            sidebar::heading(&group.to_uppercase())
                                .pt(px(12.))
                                .pb(px(6.))
                                .px(px(14.))
                                .line_height(scaled(16.))
                                .text_color(rgb(DIM)),
                        )
                    })
                    .child(option),
            );
            previous = group;
        }
        list
    }

    pub(super) fn model_menu(&self, w: &Window, cx: &Context<Self>) -> Div {
        let count = 1 + self
            .model_picker
            .harnesses
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map_or(0, Vec::len);
        let rail = count >= 5;
        let width = if rail {
            476.
        } else if count == 4 {
            380.
        } else {
            320.
        };
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let tabs = self.harness_tabs(&query, rail, w, cx);
        let search = row()
            .flex_none()
            .h(px(if touch_targets(w) { 44. } else { 36. }))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                Input::new(&self.filter)
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false)
                    .font_family(MONO)
                    .text_size(scaled(12.5))
                    .px(px(14.)),
            );
        let results = col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(self.model_list(&query, w, cx))
            .when(self.can_save_model(), |s| {
                s.child(
                    ui::checkbox("save-default", "Save as default", self.model_picker.save)
                        .flex_none()
                        .h(px(if touch_targets(w) { 44. } else { 32. }))
                        .px(px(14.))
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .font_family(MONO)
                        .text_size(scaled(11.5))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.model_picker.save = !this.model_picker.save;
                            cx.notify();
                        })),
                )
            });
        let panel = col()
            .when_else(
                narrow_composer(w),
                |s| above_card(s, 4.),
                |s| {
                    s.absolute()
                        .left(px(44.))
                        .bottom(px(44.))
                        .w(px(width).min((self.toolbar_width - px(36.)).max(px(140.))))
                },
            )
            .h(picker_height(w))
            .occlude()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(EDGE))
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.dismiss(cx)));
        if rail {
            panel
                .child(search)
                .child(div().flex().flex_1().min_h_0().child(tabs).child(results))
        } else {
            panel.child(tabs).child(search).child(results)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{model_row, visible_models};
    use serde_json::json;

    #[test]
    fn model_search_keeps_provider_order_and_matches_current_harness() {
        let config = json!({"currentValue":"a:first","options":[
            {"name":"ChatGPT","options":[{"name":"First","value":"a:first"}]},
            {"name":"Vertex AI","options":[{"name":"Second","value":"b:flash"}]}
        ]});
        let all = visible_models(&config, "Kit", "kit");
        assert_eq!(all.len(), 2);
        assert!(model_row(&config, all[0].1).current);
        for query in ["vertex", "second", "b:flash"] {
            assert_eq!(visible_models(&config, "Kit", query), all[1..]);
        }
        assert!(visible_models(&config, "Kit", "claude").is_empty());
    }
}
