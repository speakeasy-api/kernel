import type { ElicitationRequest } from "./acp";

export interface FormOption {
  value: string;
  label: string;
  description?: string | null;
}
export interface FormField {
  name: string;
  label: string;
  description?: string | null;
  kind: "text" | "number" | "integer" | "boolean" | "single" | "multi";
  options: FormOption[];
  required: boolean;
  minimum?: number | null;
  maximum?: number | null;
  minLength?: number | null;
  maxLength?: number | null;
  minItems?: number | null;
  maxItems?: number | null;
  /** An "Other" text field rendered beneath this question's choices. */
  custom?: string;
  /** This field is the "Other" text of a question, so it is not rendered alone. */
  customOf?: string;
  defaultValue?: FormValue;
}
export type FormValue = string | number | boolean | string[];
export type FormValues = Record<string, FormValue | undefined>;

type Schema = Record<string, unknown>;

function options(schema: Schema): FormOption[] {
  const titled = (schema.oneOf ?? schema.anyOf) as
    | { const: string; title?: string; description?: string | null }[]
    | undefined;
  if (Array.isArray(titled))
    return titled.map((o) => ({ value: o.const, label: o.title ?? o.const, description: o.description }));
  const plain = schema.enum as string[] | undefined;
  return Array.isArray(plain) ? plain.map((value) => ({ value, label: value })) : [];
}

/** Reads a form schema, including Kit's ordering and "Other" metadata. */
export function formFields(schema: ElicitationRequest["requestedSchema"]): FormField[] {
  const properties = (schema.properties ?? {}) as Record<string, Schema>;
  const meta = schema._meta?.["kit/questions"] as
    | { order?: string[]; require_answer?: { selection: string; custom: string }[] }
    | undefined;
  const names = [
    ...(meta?.order ?? []).filter((name) => name in properties),
    ...Object.keys(properties).filter((name) => !meta?.order?.includes(name)),
  ];
  const required = new Set(schema.required ?? []);
  const customs = new Map((meta?.require_answer ?? []).map((g) => [g.selection, g.custom]));
  const customOwners = new Map((meta?.require_answer ?? []).map((g) => [g.custom, g.selection]));
  return names.map((name) => {
    const property = properties[name];
    const type = property.type as string;
    const single = options(property);
    const multi = type === "array" ? options((property.items ?? {}) as Schema) : [];
    const kind: FormField["kind"] =
      type === "array"
        ? "multi"
        : type === "boolean" || type === "number" || type === "integer"
          ? type
          : single.length
            ? "single"
            : "text";
    return {
      name,
      label: (property.title as string | undefined) ?? name,
      description: property.description as string | null | undefined,
      kind,
      options: kind === "multi" ? multi : single,
      required: required.has(name) || customs.has(name),
      minimum: property.minimum as number | null | undefined,
      maximum: property.maximum as number | null | undefined,
      minLength: property.minLength as number | null | undefined,
      maxLength: property.maxLength as number | null | undefined,
      minItems: property.minItems as number | null | undefined,
      maxItems: property.maxItems as number | null | undefined,
      custom: customs.get(name),
      customOf: customOwners.get(name),
      defaultValue: (property.default ?? undefined) as FormValue | undefined,
    };
  });
}

function blank(value: FormValue | undefined) {
  return (
    value === undefined ||
    (typeof value === "string" && !value.trim()) ||
    (Array.isArray(value) && value.length === 0)
  );
}

/** Field name to message; empty means the form can be submitted. */
export function validateForm(fields: FormField[], values: FormValues) {
  const errors: Record<string, string> = {};
  for (const field of fields) {
    const value = values[field.name];
    const other = field.custom ? values[field.custom] : undefined;
    if (blank(value)) {
      if (field.required && blank(other))
        errors[field.name] = field.custom
          ? "Select an option or enter a custom answer."
          : "This answer is required.";
      continue;
    }
    if (field.kind === "number" || field.kind === "integer") {
      const number = Number(value);
      if (!Number.isFinite(number) || (field.kind === "integer" && !Number.isInteger(number)))
        errors[field.name] = field.kind === "integer" ? "Enter a whole number." : "Enter a number.";
      else if (field.minimum != null && number < field.minimum)
        errors[field.name] = `Must be at least ${field.minimum}.`;
      else if (field.maximum != null && number > field.maximum)
        errors[field.name] = `Must be at most ${field.maximum}.`;
    }
    if (typeof value === "string" && field.kind === "text") {
      if (field.minLength != null && value.length < field.minLength)
        errors[field.name] = `Must be at least ${field.minLength} characters.`;
      if (field.maxLength != null && value.length > field.maxLength)
        errors[field.name] = `Must be at most ${field.maxLength} characters.`;
    }
    if (Array.isArray(value)) {
      if (field.minItems != null && value.length < field.minItems)
        errors[field.name] = `Select at least ${field.minItems}.`;
      if (field.maxItems != null && value.length > field.maxItems)
        errors[field.name] = `Select at most ${field.maxItems}.`;
    }
  }
  return errors;
}

/** Builds the accept payload: typed values, with blank answers omitted. */
export function formContent(fields: FormField[], values: FormValues) {
  const content: Record<string, string | number | boolean | string[]> = {};
  for (const field of fields) {
    const value = values[field.name];
    if (blank(value)) continue;
    content[field.name] =
      field.kind === "number" || field.kind === "integer" ? Number(value) : (value as FormValue);
  }
  return content;
}
