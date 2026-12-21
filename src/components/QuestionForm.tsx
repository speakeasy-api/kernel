import { useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import type { ElicitationRequest } from "../lib/acp";
import {
  formContent,
  formFields,
  validateForm,
  type FormField,
  type FormValue,
  type FormValues,
} from "../lib/forms";

function Field({
  field,
  value,
  change,
}: {
  field: FormField;
  value?: FormValue;
  change: (value: FormValue) => void;
}) {
  if (field.kind === "text") {
    return (
      <textarea
        className="question-input"
        aria-label={field.label}
        rows={3}
        value={String(value ?? "")}
        onChange={(event) => change(event.target.value)}
      />
    );
  }
  if (field.kind === "number" || field.kind === "integer") {
    return (
      <input
        type="text"
        className="question-input"
        aria-label={field.label}
        inputMode="decimal"
        value={String(value ?? "")}
        onChange={(event) => change(event.target.value)}
      />
    );
  }

  const multiple = field.kind === "multi";
  const selected = Array.isArray(value) ? value : [];
  const options =
    field.kind === "boolean"
      ? [
          { value: true, label: "Yes", description: null },
          { value: false, label: "No", description: null },
        ]
      : field.options;
  return options.map((option, index) => {
    const checked = multiple ? selected.includes(String(option.value)) : value === option.value;
    return (
      <label className="question-option" key={String(option.value)}>
        <input
          type={multiple ? "checkbox" : "radio"}
          name={`question-${field.name}`}
          checked={checked}
          onChange={() => {
            if (!multiple) return change(option.value);
            const item = String(option.value);
            change(checked ? selected.filter((v) => v !== item) : [...selected, item]);
          }}
        />
        <span>
          {option.label}
          {option.description && <small>{option.description}</small>}
        </span>
        {index < 9 && <kbd>{index + 1}</kbd>}
      </label>
    );
  });
}

export function QuestionForm({
  request,
  from,
  onAnswer,
}: {
  request: ElicitationRequest;
  from?: string;
  onAnswer: (response: object) => void;
}) {
  const fields = useMemo(() => formFields(request.requestedSchema), [request]);
  const questions = fields.filter((field) => !field.customOf);
  const [step, setStep] = useState(0);
  const [values, setValues] = useState<FormValues>(() =>
    Object.fromEntries(fields.map((field) => [field.name, field.defaultValue])),
  );
  const [attempted, setAttempted] = useState(false);
  const body = useRef<HTMLDivElement>(null);
  const field = questions[step];
  const custom = fields.find((other) => other.name === field?.custom);
  const last = step + 1 >= questions.length;
  const errors = validateForm(fields, values);
  const error = field && (errors[field.name] || (custom && errors[custom.name]));

  useLayoutEffect(() => {
    if (!body.current) return;
    body.current.scrollTop = 0;
    // An agent can ask a question while the user is composing a follow-up.
    const active = document.activeElement;
    if (active === document.body || active?.closest("form") === body.current.closest("form")) {
      body.current.focus({ preventScroll: true });
    }
  }, [step]);

  function move(next: number) {
    setAttempted(false);
    setStep(next);
  }

  function advance() {
    if (error) setAttempted(true);
    else if (!last) move(step + 1);
    else onAnswer({ action: "accept", content: formContent(fields, values) });
  }

  function shortcuts(event: KeyboardEvent<HTMLFormElement>) {
    if (event.metaKey || event.ctrlKey || event.altKey || event.nativeEvent.isComposing) return;
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      onAnswer({ action: "cancel" });
      return;
    }
    const target = event.target as HTMLElement;
    if (target.matches("textarea, input[type=text]")) return;
    if (event.key === "Enter" && !target.matches("button")) {
      event.preventDefault();
      if (!event.repeat) advance();
    } else if (/^[1-9]$/.test(event.key)) {
      const input =
        body.current?.querySelectorAll<HTMLInputElement>(".question-option input")[Number(event.key) - 1];
      if (!input) return;
      event.preventDefault();
      if (event.repeat) return;
      input.focus({ preventScroll: true });
      input.closest("label")?.scrollIntoView({ block: "nearest" });
      if (input.type !== "text") input.click();
    }
  }

  return (
    <form
      className="question-form"
      aria-label="Question from the agent"
      onKeyDown={shortcuts}
      onSubmit={(event) => {
        event.preventDefault();
        advance();
      }}
    >
      <div className="question-header">
        <span className="cap">Question{from ? ` — ${from}` : ""}</span>
        {questions.length > 1 && (
          <small aria-live="polite">
            {step + 1} / {questions.length}
          </small>
        )}
      </div>
      {questions.length > 1 && (
        <div className="question-progress" aria-hidden="true">
          {questions.map((q, i) => (
            <span key={q.name} className={i <= step ? "active" : undefined} />
          ))}
        </div>
      )}
      <div
        className="question-body"
        ref={body}
        tabIndex={-1}
        aria-label={field?.label ?? request.message}
        role="group"
      >
        <p className="question-message">{request.message}</p>
        {field && (
          <fieldset key={field.name}>
            <legend>
              {field.label}
              {field.required && <span aria-label="required"> *</span>}
            </legend>
            {field.description && <p className="question-description">{field.description}</p>}
            {field.kind === "multi" && <p className="question-description">Select all that apply.</p>}
            <div className="question-options">
              <Field
                field={field}
                value={values[field.name]}
                change={(value) => {
                  const next = { ...values, [field.name]: value };
                  if (custom && field.kind === "single") next[custom.name] = undefined;
                  setValues(next);
                }}
              />
              {custom && (
                <label className="question-option question-other">
                  Other
                  <input
                    type="text"
                    aria-label={custom.label}
                    placeholder="Type your answer…"
                    value={String(values[custom.name] ?? "")}
                    onChange={(event) => {
                      const next = { ...values, [custom.name]: event.target.value };
                      if (field.kind === "single" && event.target.value.trim()) next[field.name] = undefined;
                      setValues(next);
                    }}
                  />
                  {field.options.length < 9 && <kbd>{field.options.length + 1}</kbd>}
                </label>
              )}
            </div>
          </fieldset>
        )}
      </div>
      <div className="question-footer">
        {attempted && error ? (
          <p role="alert" className="question-error">
            {error}
          </p>
        ) : (
          <p className="hint">Do not enter passwords, API keys, or other credentials here.</p>
        )}
        <div className="gate-actions">
          <button type="button" onClick={() => onAnswer({ action: "cancel" })}>
            Dismiss <kbd>Esc</kbd>
          </button>
          <button type="button" onClick={() => onAnswer({ action: "decline" })}>
            Decline
          </button>
        </div>
        <div className="gate-actions">
          {step > 0 && (
            <button type="button" onClick={() => move(step - 1)}>
              Back
            </button>
          )}
          <button className="primary" type="submit">
            {last ? "Submit" : "Next"} <kbd>↵</kbd>
          </button>
        </div>
      </div>
    </form>
  );
}
