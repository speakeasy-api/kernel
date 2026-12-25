use super::*;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};

pub(super) struct Answer {
    pub command: String,
    pub args: Value,
}

impl EventEmitter<Answer> for Questions {}

#[derive(PartialEq, Eq)]
enum Kind {
    Text,
    Number,
    Integer,
    Boolean,
    Single,
    Multi,
}

struct OptionLabel {
    value: Value,
    label: String,
    description: Option<String>,
}

struct Field {
    name: String,
    schema: Value,
    kind: Kind,
    required: bool,
    choices: Vec<OptionLabel>,
    value: Value,
    other: Option<Box<Field>>,
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn choices(schema: &Value) -> Vec<OptionLabel> {
    let options = ["oneOf", "anyOf", "enum"]
        .into_iter()
        .find_map(|key| schema[key].as_array());
    options
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let value = item.as_str().or_else(|| item["const"].as_str())?;
            Some(OptionLabel {
                value: json!(value),
                label: item["title"].as_str().unwrap_or(value).into(),
                description: item["description"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                    .map(String::from),
            })
        })
        .collect()
}

fn fields(schema: &Value) -> Vec<Field> {
    let Some(properties) = schema["properties"].as_object() else {
        return vec![];
    };
    let meta = &schema["_meta"]["kit/questions"];
    let mut names: Vec<_> = properties.keys().collect();
    let order = items(&meta["order"]);
    names.sort_by_key(|key| {
        order
            .iter()
            .position(|v| v == key.as_str())
            .unwrap_or(usize::MAX)
    });
    let groups = items(&meta["require_answer"]);
    let build = |name: &str| {
        let property = &properties[name];
        let mut options = choices(property);
        let kind = match property["type"].as_str() {
            Some("array") => {
                options = choices(&property["items"]);
                Kind::Multi
            }
            Some("boolean") => {
                options = [(true, "Yes"), (false, "No")]
                    .into_iter()
                    .map(|(v, label)| OptionLabel {
                        value: json!(v),
                        label: label.into(),
                        description: None,
                    })
                    .collect();
                Kind::Boolean
            }
            Some("integer") => Kind::Integer,
            Some("number") => Kind::Number,
            _ if !options.is_empty() => Kind::Single,
            _ => Kind::Text,
        };
        Field {
            name: name.into(),
            kind,
            schema: property.clone(),
            choices: options,
            required: items(&schema["required"]).iter().any(|key| key == name),
            value: property["default"].clone(),
            other: None,
        }
    };
    names
        .into_iter()
        .filter(|name| {
            !groups.iter().any(|g| {
                g["custom"] == name.as_str()
                    && g["selection"]
                        .as_str()
                        .is_some_and(|s| properties.contains_key(s))
            })
        })
        .map(|name| {
            let mut field = build(name);
            if let Some(custom) = groups
                .iter()
                .find(|g| g["selection"] == name.as_str())
                .and_then(|g| g["custom"].as_str())
                .filter(|s| properties.contains_key(*s))
            {
                field.required = true;
                field.other = Some(Box::new(build(custom)));
            }
            field
        })
        .collect()
}

impl Field {
    fn blank(&self) -> bool {
        self.value.is_null()
            || self.value.as_str().is_some_and(|s| s.trim().is_empty())
            || self.value.as_array().is_some_and(Vec::is_empty)
    }
    fn selected(&self, value: &Value) -> bool {
        if self.kind == Kind::Multi {
            items(&self.value).contains(value)
        } else {
            self.value == *value
        }
    }
    fn select(&mut self, index: usize) {
        let value = &self.choices[index].value;
        if self.kind == Kind::Multi {
            let mut selected = items(&self.value).to_vec();
            if selected.contains(value) {
                selected.retain(|v| v != value)
            } else {
                selected.push(value.clone())
            }
            self.value = Value::Array(selected);
        } else {
            self.value = value.clone();
            if let Some(other) = &mut self.other {
                other.value = Value::Null;
            }
        }
    }
    fn edit(&mut self, text: String) {
        if let Some(other) = &mut self.other {
            other.value = Value::String(text);
            if self.kind == Kind::Single && !other.blank() {
                self.value = Value::Null;
            }
        } else {
            self.value = Value::String(text)
        }
    }
    fn content(&self, into: &mut Value) -> Result<(), String> {
        if self.blank() {
            if self.required && self.other.as_ref().is_none_or(|v| v.blank()) {
                return Err(if self.other.is_some() {
                    "Select an option or enter a custom answer."
                } else {
                    "This answer is required."
                }
                .into());
            }
        } else {
            let p = &self.schema;
            into[&self.name] = match self.kind {
                Kind::Integer | Kind::Number => {
                    let n = self
                        .value
                        .as_f64()
                        .or_else(|| self.value.as_str()?.trim().parse().ok())
                        .filter(|n| {
                            n.is_finite() && (self.kind != Kind::Integer || n.fract() == 0.)
                        })
                        .ok_or_else(|| {
                            if self.kind == Kind::Integer {
                                "Enter a whole number."
                            } else {
                                "Enter a number."
                            }
                        })?;
                    if let Some(min) = p["minimum"].as_f64().filter(|min| n < *min) {
                        return Err(format!("Must be at least {min}."));
                    }
                    if let Some(max) = p["maximum"].as_f64().filter(|max| n > *max) {
                        return Err(format!("Must be at most {max}."));
                    }
                    if n.fract() == 0. && n.abs() < i64::MAX as f64 {
                        json!(n as i64)
                    } else {
                        json!(n)
                    }
                }
                Kind::Text => {
                    let len = self
                        .value
                        .as_str()
                        .unwrap_or_default()
                        .encode_utf16()
                        .count() as u64;
                    if let Some(min) = p["minLength"].as_u64().filter(|min| len < *min) {
                        return Err(format!("Must be at least {min} characters."));
                    }
                    if let Some(max) = p["maxLength"].as_u64().filter(|max| len > *max) {
                        return Err(format!("Must be at most {max} characters."));
                    }
                    self.value.clone()
                }
                Kind::Multi => {
                    let len = items(&self.value).len() as u64;
                    if let Some(min) = p["minItems"].as_u64().filter(|min| len < *min) {
                        return Err(format!("Select at least {min}."));
                    }
                    if let Some(max) = p["maxItems"].as_u64().filter(|max| len > *max) {
                        return Err(format!("Select at most {max}."));
                    }
                    self.value.clone()
                }
                _ => self.value.clone(),
            };
        }
        if let Some(other) = &self.other {
            other.content(into)?;
        }
        Ok(())
    }
}

fn force_option(options: &[Value]) -> Option<usize> {
    let mut once = options
        .iter()
        .enumerate()
        .filter(|(_, o)| o["kind"] == "allow_once");
    let (index, option) = once.next()?;
    let id = option["optionId"].as_str()?;
    (once.next().is_none()
        && !id.trim().is_empty()
        && options.iter().filter(|o| o["optionId"] == id).count() == 1)
        .then_some(index)
}

fn shortcut(options: &[Value], index: usize) -> Option<&'static str> {
    let kind = &options[index]["kind"];
    if options[..index].iter().any(|o| o["kind"] == *kind) {
        return None;
    }
    match kind.as_str()? {
        "allow_once" => Some("y"),
        "allow_always" => Some("a"),
        "reject_once" => Some("n"),
        _ => None,
    }
}

fn target(data: &Value) -> &str {
    let subject = &data["subject"];
    let tool = subject.get("toolCall").unwrap_or(&data["toolCall"]);
    let input = &tool["rawInput"];
    [
        &subject["command"],
        &input["command"],
        &input["CommandLine"],
        &input["script"],
        &tool["title"],
        &tool["locations"][0]["path"],
        &tool["toolCallId"],
        &data["title"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|s| !s.trim().is_empty())
    .unwrap_or("Requested action")
}

pub(super) struct Questions {
    focus: FocusHandle,
    scroll: ScrollHandle,
    permission: bool,
    data: Value,
    source: String,
    harness: Option<String>,
    can_force: bool,
    expanded: bool,
    fields: Vec<Field>,
    step: usize,
    attempted: bool,
    text: Option<Entity<TextareaState>>,
    input: Option<Entity<InputState>>,
}

impl Questions {
    pub(super) fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            permission: false,
            data: Value::Null,
            source: String::new(),
            harness: None,
            can_force: false,
            expanded: false,
            fields: vec![],
            step: 0,
            attempted: false,
            text: None,
            input: None,
        }
    }
    pub(super) fn show(
        &mut self,
        event: &Value,
        wire: &Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let data = &event["data"];
        self.harness = [
            &wire["harnessName"],
            &wire["info"]["title"],
            &wire["info"]["name"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !s.is_empty())
        .map(String::from);
        self.can_force = wire["approvals"] != false && wire["supportsForce"] != false;
        if self.data == *data {
            return;
        }
        self.permission = event["kind"] == "permission";
        self.data = data.clone();
        self.source = data["sessionId"]
            .as_str()
            .filter(|id| wire["sessionId"] != *id)
            .map(|id| format!(" — {id}"))
            .unwrap_or_default();
        self.expanded = false;
        self.fields = fields(&data["requestedSchema"]);
        let focus = w.focused(cx).is_none() || self.focus.contains_focused(w, cx);
        self.move_to(0, focus, w, cx);
    }
    fn move_to(&mut self, step: usize, focus: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.step = step;
        self.scroll = ScrollHandle::new();
        self.attempted = false;
        self.text = None;
        self.input = None;
        if focus {
            self.focus.focus(w, cx);
        }
        if let Some(f) = self.fields.get(step) {
            if f.kind == Kind::Text {
                let value = f.value.as_str().unwrap_or_default().to_owned();
                let text = cx.new(|cx| TextareaState::new(w, cx).rows(3).default_value(value));
                cx.subscribe(&text, |this, e, event: &InputEvent, cx| {
                    if this.text.as_ref() == Some(&e) && matches!(event, InputEvent::Change) {
                        this.fields[this.step].edit(e.read(cx).value().to_string());
                        cx.notify();
                    }
                })
                .detach();
                self.text = Some(text);
            } else if f.other.is_some() || matches!(f.kind, Kind::Integer | Kind::Number) {
                let v = &f.other.as_deref().unwrap_or(f).value;
                let value = if v.is_number() {
                    v.to_string()
                } else {
                    v.as_str().unwrap_or_default().to_owned()
                };
                let placeholder = if f.other.is_some() {
                    "Type your answer…"
                } else {
                    "Enter a number…"
                };
                let input = cx.new(|cx| {
                    InputState::new(w, cx)
                        .placeholder(placeholder)
                        .default_value(value)
                });
                cx.subscribe_in(&input, w, |this, e, event: &InputEvent, w, cx| {
                    if this.input.as_ref() != Some(e) {
                        return;
                    }
                    match event {
                        InputEvent::Change => {
                            this.fields[this.step].edit(e.read(cx).value().to_string());
                            cx.notify();
                        }
                        InputEvent::PressEnter { shift: false, .. } => this.advance(w, cx),
                        _ => {}
                    }
                })
                .detach();
                self.input = Some(input);
            }
        }
        cx.notify();
    }
    fn select(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let f = &mut self.fields[self.step];
        if index >= f.choices.len() {
            if index == f.choices.len()
                && f.other.is_some()
                && let Some(input) = &self.input
            {
                input.update(cx, |s, cx| s.focus(w, cx));
            }
            return;
        }
        self.focus.focus(w, cx);
        f.select(index);
        if f.kind == Kind::Single
            && let Some(input) = &self.input
        {
            input.update(cx, |s, cx| s.set_value("", w, cx));
        }
        cx.notify();
    }
    fn permission(&self, index: Option<usize>, scope: Option<&str>, cx: &mut Context<Self>) {
        let options = items(&self.data["options"]);
        let mut args = json!({
            "requestId": self.data["requestId"],
            "optionId": index.map(|i| &options[i]["optionId"]),
        });
        if let Some(scope) = scope {
            if !self.can_force || index.is_none() || force_option(options) != index {
                return;
            }
            args["forceScope"] = json!(scope);
        }
        cx.emit(Answer {
            command: "acp_permission".into(),
            args,
        });
    }
    fn answer(&self, response: Value, cx: &mut Context<Self>) {
        cx.emit(Answer {
            command: "acp_elicitation".into(),
            args: json!({"requestId":self.data["requestId"],"response":response}),
        });
    }
    fn advance(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let mut content = json!({});
        for (index, f) in self.fields.iter().take(self.step + 1).enumerate() {
            if f.content(&mut content).is_err() {
                if index != self.step {
                    self.move_to(index, true, w, cx);
                }
                self.attempted = true;
                cx.notify();
                return;
            }
        }
        if self.step + 1 < self.fields.len() {
            self.move_to(self.step + 1, true, w, cx)
        } else {
            self.answer(json!({"action":"accept","content":content}), cx)
        }
    }
    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.platform || k.modifiers.control || k.modifiers.alt || k.key == "tab" {
            return;
        }
        if k.key == "escape" {
            if self.permission {
                self.permission(None, None, cx)
            } else {
                self.answer(json!({"action":"cancel"}), cx)
            }
        } else if !self.focus.is_focused(w) {
            return;
        } else if !e.is_held {
            if self.permission {
                let options = items(&self.data["options"]);
                if let Some(i) =
                    (0..options.len()).find(|&i| shortcut(options, i) == Some(k.key.as_str()))
                {
                    self.permission(Some(i), None, cx);
                }
            } else if k.key == "enter" {
                self.advance(w, cx);
            } else if let Ok(i @ 1..=9) = k.key.parse::<usize>()
                && self.step < self.fields.len()
            {
                let field = &self.fields[self.step];
                if i <= field.choices.len() + usize::from(field.other.is_some()) {
                    // Child zero is the question text. The numbered rows follow it.
                    self.scroll.scroll_to_item(i);
                    self.select(i - 1, w, cx);
                }
            }
        }
        cx.stop_propagation();
    }
}
fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
) -> Stateful<Div> {
    row()
        .id(id)
        .gap(px(6.))
        .justify_center()
        .px(px(10.))
        .py(px(6.))
        .border_1()
        .border_color(rgb(if primary { TX } else { EDGE }))
        .bg(rgb(if primary { TX } else { PANEL }))
        .text_color(rgb(if primary { BG } else { TX }))
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(if primary { AMBER } else { EDGE })))
        .child(label.into())
}
fn actions() -> Div {
    row().flex_wrap().gap(px(6.))
}
fn hint(label: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .text_color(rgb(MUTED))
        .child(label.into())
}
fn keycap(index: usize) -> Div {
    mono().text_color(rgb(MUTED)).child(if index < 9 {
        (index + 1).to_string()
    } else {
        String::new()
    })
}

impl Questions {
    fn gate(&self, cx: &mut Context<Self>) -> Div {
        let options = items(&self.data["options"]);
        let primary = options
            .iter()
            .position(|o| o["kind"].as_str().is_some_and(|s| s.starts_with("allow")));
        let target = target(&self.data);
        let mut title = format!("Permission{}", self.source);
        if let Some(t) = self.data["title"]
            .as_str()
            .filter(|s| *s != target && !s.is_empty())
        {
            title.push_str(" — ");
            title.push_str(t);
        }
        let mut controls = actions();
        for (i, option) in options.iter().enumerate() {
            let Some(id) = option["optionId"].as_str() else {
                continue;
            };
            let label = option["name"].as_str().unwrap_or(id);
            controls = controls.child(
                button(("permission", i), label.to_owned(), Some(i) == primary)
                    .when_some(shortcut(options, i), |b, key| {
                        b.child(mono().text_color(rgb(DIM)).child(key.to_uppercase()))
                    })
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.permission(Some(i), None, cx)),
                    ),
            );
        }
        let mut gate = col()
            .gap(px(10.))
            .child(mono().text_color(rgb(AMBER)).child(title))
            .child(mono().text_size(px(13.)).child(target.to_owned()))
            .child(
                controls.child(
                    button("dismiss-permission", "Dismiss", false)
                        .on_click(cx.listener(|this, _, _, cx| this.permission(None, None, cx))),
                ),
            );
        if self.can_force
            && let Some(index) = force_option(options)
        {
            gate = gate.child(
                row()
                    .id("force-toggle")
                    .cursor_pointer()
                    .text_color(rgb(MUTED))
                    .hover(|s| s.text_color(rgb(TX)))
                    .child(if self.expanded {
                        "▾ Force approve all"
                    } else {
                        "▸ Force approve all"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.expanded = !this.expanded;
                        cx.notify();
                    })),
            );
            if self.expanded {
                let mut scopes = actions().child(
                    button("force-session", "This session", false).on_click(cx.listener(
                        move |this, _, _, cx| this.permission(Some(index), Some("session"), cx),
                    )),
                );
                if let Some(name) = &self.harness {
                    scopes = scopes.child(
                        button("force-harness", format!("All {name} sessions"), false).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.permission(Some(index), Some("harness"), cx)
                            }),
                        ),
                    );
                }
                gate=gate.child(hint("Kernel will approve this request and future permission requests without asking, including destructive commands. This stays on when you resume the session.").text_color(rgb(AMBER))).child(scopes)
                    .when_some(self.harness.as_ref(),|g,name|g.child(hint(format!("The {name} rule applies across projects until you turn it off."))));
            }
        }
        gate
    }
    fn form(&self, w: &Window, cx: &mut Context<Self>) -> Div {
        let count = self.fields.len();
        let limit = w.viewport_size().height * if cfg!(mobile) { 0.58 } else { 0.56 };
        let narrow = w.viewport_size().width <= px(520.);
        let header = col()
            .flex_none()
            .px(px(18.))
            .py(px(12.))
            .gap(px(12.))
            .child(
                row()
                    .justify_between()
                    .child(
                        sidebar::heading(&format!("Question{}", self.source).to_uppercase())
                            .min_w_0()
                            .text_color(rgb(AMBER)),
                    )
                    .when(count > 1, |r| {
                        r.child(
                            mono()
                                .text_color(rgb(MUTED))
                                .child(format!("{} / {count}", self.step + 1)),
                        )
                    }),
            )
            .when(count > 1, |s| {
                s.child(row().gap(px(4.)).children((0..count).map(|i| {
                    div()
                        .flex_1()
                        .h(px(2.))
                        .bg(rgb(if i <= self.step { AMBER } else { EDGE }))
                })))
            });
        let mut options = Vec::new();
        let mut form = col().flex_none().pb(px(12.)).child(
            div()
                .text_size(px(14.))
                .child(self.data["message"].as_str().unwrap_or_default().to_owned()),
        );
        let mut error = None;
        if let Some(field) = self.fields.get(self.step) {
            let mut title = field.schema["title"]
                .as_str()
                .unwrap_or(&field.name)
                .to_owned();
            if field.required {
                title.push_str(" *");
            }
            let multi = field.kind == Kind::Multi;
            form = form
                .child(
                    mono()
                        .mt(px(12.))
                        .text_size(px(15.))
                        .line_height(px(21.75))
                        .child(title),
                )
                .when_some(field.schema["description"].as_str(), |s, d| {
                    s.child(
                        hint(d.to_owned())
                            .mt(px(3.))
                            .text_size(px(13.))
                            .line_height(px(19.5)),
                    )
                })
                .when(multi, |s| s.child(hint("Select all that apply.")));
            for (i, choice) in field.choices.iter().enumerate() {
                let selected = field.selected(&choice.value);
                let mark = div()
                    .flex_none()
                    .size(px(14.))
                    .rounded(px(if multi { 3. } else { 7. }))
                    .border_1()
                    .border_color(rgb(if selected { AMBER } else { DIM }))
                    .p(px(2.))
                    .when(selected, |s| {
                        s.child(
                            div()
                                .size_full()
                                .rounded(px(if multi { 1. } else { 5. }))
                                .bg(rgb(AMBER)),
                        )
                    });
                options.push(
                    row()
                        .id(("choice", i))
                        .flex_none()
                        .border_x_1()
                        .border_t_1()
                        .border_color(rgb(EDGE))
                        .gap(px(12.))
                        .px(px(12.))
                        .py(px(9.))
                        .when(i + 1 == field.choices.len() && self.input.is_none(), |s| {
                            s.border_b_1()
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(HOVER)))
                        .when(selected, |s| {
                            s.bg(rgb(AMBER).opacity(0.05)).text_color(rgb(AMBER)).child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .h_full()
                                    .w(px(2.))
                                    .bg(rgb(AMBER)),
                            )
                        })
                        .child(mark)
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(choice.label.clone())
                                .when_some(choice.description.clone(), |s, d| {
                                    s.child(
                                        hint(d).mt(px(3.)).text_size(px(13.)).line_height(px(19.5)),
                                    )
                                }),
                        )
                        .child(keycap(i))
                        .on_click(cx.listener(move |this, _, w, cx| this.select(i, w, cx)))
                        .into_any_element(),
                );
            }
            if let Some(text) = &self.text {
                options.push(
                    div()
                        .flex_none()
                        .border_1()
                        .border_color(rgb(EDGE))
                        .child(
                            Textarea::new(text)
                                .appearance(false)
                                .bordered(false)
                                .text_size(px(13.)),
                        )
                        .into_any_element(),
                );
            }
            if let Some(input) = &self.input {
                options.push(
                    row()
                        .id("question-input")
                        .flex_none()
                        .border_1()
                        .border_color(rgb(EDGE))
                        .gap(px(12.))
                        .px(px(12.))
                        .py(px(5.))
                        .when(field.other.is_some(), |s| s.child("Other"))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(px(13.)),
                            ),
                        )
                        .when(field.other.is_some(), |s| {
                            s.child(keycap(field.choices.len()))
                        })
                        .into_any_element(),
                );
            }
            if self.attempted {
                error = field.content(&mut json!({})).err();
            }
        }
        let note = match error {
            Some(err) => hint(err).text_color(rgb(RED)),
            None => hint("Do not enter passwords, API keys, or other credentials here."),
        };
        let dismiss = button("dismiss-question", "Dismiss", false)
            .when(!narrow, |s| {
                s.child(mono().text_color(rgb(MUTED)).child("Esc"))
            })
            .on_click(cx.listener(|this, _, _, cx| this.answer(json!({"action":"cancel"}), cx)));
        let decline = button("decline", "Decline", false)
            .on_click(cx.listener(|this, _, _, cx| this.answer(json!({"action":"decline"}), cx)));
        let back = button("back", "Back", false).on_click(
            cx.listener(|this, _, w, cx| this.move_to(this.step.saturating_sub(1), true, w, cx)),
        );
        let next = button(
            "next",
            if self.step + 1 < count {
                "Next"
            } else {
                "Submit"
            },
            true,
        )
        .bg(rgb(AMBER))
        .border_color(rgb(AMBER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(gpui_kit::rgb(if is_light() { 0xffffff } else { 0x1a1102 }))
        .when(!narrow, |s| s.child(mono().opacity(0.65).child("↵")))
        .on_click(cx.listener(|this, _, w, cx| this.advance(w, cx)));
        let footer = col()
            .flex_none()
            .border_t_1()
            .border_color(rgb(EDGE))
            .gap(px(8.))
            .px(px(if narrow { 8. } else { 18. }))
            .py(px(if narrow { 8. } else { 12. }))
            .child(note)
            .child(
                actions()
                    .justify_between()
                    .child(actions().child(dismiss).child(decline))
                    .child(actions().when(self.step > 0, |s| s.child(back)).child(next)),
            );
        col()
            .w_full()
            .max_h(limit)
            .when(count > 1, |s| s.h(limit.min(px(480.))))
            .border_1()
            .border_color(rgb(AMBER))
            .bg(rgb(AMBER).opacity(0.05))
            .child(header)
            .child(
                col()
                    .id(("question-body", self.step))
                    .min_h_0()
                    .flex_grow(1.)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(px(18.))
                    .pb(px(12.))
                    .child(form)
                    .children(options),
            )
            .child(footer)
    }
}
impl Render for Questions {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if self.permission {
            col()
                .id("permission-body")
                .max_h(w.viewport_size().height * if cfg!(mobile) { 0.45 } else { 0.48 })
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(EDGE))
                .child(self.gate(cx).flex_none().p(px(12.)))
                .into_any_element()
        } else {
            self.form(w, cx).into_any_element()
        };
        col()
            .id("question-panel")
            .track_focus(&self.focus)
            .tab_index(0)
            .capture_key_down(cx.listener(Self::key))
            .w_full()
            .flex_none()
            .items_center()
            .px(editor::composer_edge(w))
            .pb(px(8.))
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(rgb(TX))
            .child(col().w_full().max_w(px(780.)).child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::{fields, force_option, json};
    #[test]
    fn custom_answer_replaces_single_and_honors_order() {
        let mut questions = fields(
            &json!({"properties":{"a":{"type":"string"},"b":{"oneOf":[{"const":"dog","title":"Dog"}]},"detail":{"type":"string","minLength":3}},"_meta":{"kit/questions":{"order":["b"],"require_answer":[{"selection":"b","custom":"detail"}]}}}),
        );
        assert_eq!(questions.len(), 2);
        let f = &mut questions[0];
        assert_eq!(f.name, "b");
        let mut out = json!({});
        assert!(f.content(&mut out).is_err());
        f.select(0);
        f.edit("xx".into());
        assert!(f.content(&mut out).is_err());
        f.edit("cat".into());
        f.content(&mut out).unwrap();
        assert_eq!(out, json!({"detail":"cat"}));
        f.select(0);
        out = json!({});
        f.content(&mut out).unwrap();
        assert_eq!(out, json!({"b":"dog"}));
    }
    #[test]
    fn typed_defaults_and_limits() {
        let mut questions = fields(
            &json!({"properties":{"a":{"type":"integer","minimum":0,"maximum":5},"b":{"type":"boolean","default":false},"c":{"type":"string","default":"  "},"d":{"type":"number","default":1.25}},"required":["a","b"]}),
        );
        let mut out = json!({});
        for invalid in ["", "0.5", "NaN", "1e900", "-1", "6"] {
            questions[0].edit(invalid.into());
            assert!(questions[0].content(&mut out).is_err());
        }
        questions[0].edit("0".into());
        for f in questions {
            f.content(&mut out).unwrap();
        }
        assert_eq!(out, json!({"a":0,"b":false,"d":1.25}));
    }
    #[test]
    fn multi_select_and_other_coexist() {
        let mut q = fields(
            &json!({"properties":{"p":{"type":"array","items":{"enum":["red","green","blue"]},"minItems":2,"maxItems":2},"other":{"type":"string"}},"_meta":{"kit/questions":{"require_answer":[{"selection":"p","custom":"other"}]}}}),
        );
        let mut out = json!({});
        let f = &mut q[0];
        f.select(2);
        assert!(f.content(&mut out).is_err());
        f.select(1);
        f.select(0);
        assert!(f.content(&mut out).is_err());
        f.select(1);
        f.edit("cyan".into());
        f.content(&mut out).unwrap();
        assert_eq!(out, json!({"p":["blue","red"],"other":"cyan"}));
    }
    #[test]
    fn force_requires_unambiguous_allow_once() {
        let once = json!({"kind":"allow_once","optionId":"yes"});
        assert_eq!(force_option(std::slice::from_ref(&once)), Some(0));
        assert_eq!(
            force_option(&[once.clone(), json!({"kind":"allow_once","optionId":"also"})]),
            None
        );
        assert_eq!(
            force_option(&[once, json!({"kind":"reject_once","optionId":"yes"})]),
            None
        );
        assert_eq!(
            force_option(&[json!({"kind":"allow_once","optionId":" "})]),
            None
        );
    }
}
