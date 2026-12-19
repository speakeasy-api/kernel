import { useMemo, useState, type FormEvent } from "react";
import type { ElicitationRequest } from "../lib/acp";
import {
  formContent,
  formFields,
  validateForm,
  type FormField,
  type FormValue,
  type FormValues,
} from "../lib/forms";

function initialValues(fields: FormField[]): FormValues {
  return Object.fromEntries(fields.map((field) => [field.name, field.defaultValue]));
}

function Field({
  field,
  value,
  error,
  onChange,
}: {
  field: FormField;
  value: FormValue | undefined;
  error?: string;
  onChange: (value: FormValue | undefined) => void;
}) {
  const id = `question-${field.name}`;
  const selected = Array.isArray(value) ? value : [];
  return (
    <div className="question">
      <label className="question-label" htmlFor={id}>
        {field.label}
        {field.required && <span aria-hidden> *</span>}
      </label>
      {field.description && <p className="hint">{field.description}</p>}
      {field.kind === "single" &&
        field.options.map((option) => (
          <label className="question-option" key={option.value}>
            <input
              type="radio"
              name={id}
              checked={value === option.value}
              onChange={() => onChange(option.value)}
            />
            <span>{option.label}</span>
            {option.description && <small>{option.description}</small>}
          </label>
        ))}
      {field.kind === "multi" &&
        field.options.map((option) => (
          <label className="question-option" key={option.value}>
            <input
              type="checkbox"
              checked={selected.includes(option.value)}
              onChange={(event) =>
                onChange(
                  event.target.checked
                    ? [...selected, option.value]
                    : selected.filter((v) => v !== option.value),
                )
              }
            />
            <span>{option.label}</span>
            {option.description && <small>{option.description}</small>}
          </label>
        ))}
      {field.kind === "boolean" && (
        <label className="question-option">
          <input
            id={id}
            type="checkbox"
            checked={value === true}
            onChange={(event) => onChange(event.target.checked)}
          />
          <span>{value === true ? "Yes" : "No"}</span>
        </label>
      )}
      {(field.kind === "number" || field.kind === "integer") && (
        <input
          id={id}
          className="question-input"
          inputMode={field.kind === "integer" ? "numeric" : "decimal"}
          value={value === undefined ? "" : String(value)}
          onChange={(event) => onChange(event.target.value)}
        />
      )}
      {field.kind === "text" && (
        <textarea
          id={id}
          className="question-input"
          rows={1}
          value={typeof value === "string" ? value : ""}
          onChange={(event) => onChange(event.target.value)}
        />
      )}
      {error && <p className="question-error">{error}</p>}
    </div>
  );
}

/** A form the agent is waiting on. Answers stay local until submitted. */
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
  const [values, setValues] = useState(() => initialValues(fields));
  const [errors, setErrors] = useState<Record<string, string>>({});

  function submit(event: FormEvent) {
    event.preventDefault();
    const found = validateForm(fields, values);
    setErrors(found);
    if (!Object.keys(found).length)
      onAnswer({ action: "accept", content: formContent(fields, values) });
  }

  return (
    <form className="question-form" onSubmit={submit} aria-label="Question from the agent">
      <span className="cap">Question{from ? ` — ${from}` : ""}</span>
      <p className="question-message">{request.message}</p>
      <div className="question-fields">
        {fields
          .filter((field) => !field.customOf)
          .map((field) => {
            const custom = fields.find((f) => f.name === field.custom);
            const change = (name: string) => (value: FormValue | undefined) =>
              setValues((previous) => ({ ...previous, [name]: value }));
            return (
              <div key={field.name}>
                <Field
                  field={field}
                  value={values[field.name]}
                  error={errors[field.name]}
                  onChange={change(field.name)}
                />
                {custom && (
                  <Field
                    field={custom}
                    value={values[custom.name]}
                    error={errors[custom.name]}
                    onChange={change(custom.name)}
                  />
                )}
              </div>
            );
          })}
      </div>
      <p className="hint">Do not enter passwords, API keys, or other credentials here.</p>
      <div className="gate-actions">
        <button className="primary">Submit</button>
        <button type="button" onClick={() => onAnswer({ action: "decline" })}>
          Decline
        </button>
        <button type="button" onClick={() => onAnswer({ action: "cancel" })}>
          Dismiss
        </button>
      </div>
    </form>
  );
}
