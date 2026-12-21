import { expect, test } from "bun:test";
import { formContent, formFields, validateForm } from "../src/lib/forms";

const schema = {
  properties: {
    question_1: { type: "string", title: "Size", oneOf: [{ const: "small", title: "Small patch" }] },
    question_0: { type: "array", title: "Scope", items: { type: "string", anyOf: [{ const: "tui", title: "TUI" }, { const: "acp", title: "ACP" }] } },
    question_0_custom: { type: "string", title: "Other", maxLength: 5 },
    count: { type: "integer", minimum: 1, maximum: 3 },
    agree: { type: "boolean" },
  },
  required: ["question_1"],
  _meta: {
    "kit/questions": {
      order: ["question_0", "question_0_custom", "question_1"],
      require_answer: [{ selection: "question_0", custom: "question_0_custom" }],
    },
  },
};

test("fields follow Kit's order and link Other to its question", () => {
  const fields = formFields(schema);
  expect(fields.map((f) => f.name)).toEqual(["question_0", "question_0_custom", "question_1", "count", "agree"]);
  expect(fields[0]).toMatchObject({ kind: "multi", custom: "question_0_custom" });
  expect(fields[0].options[0]).toEqual({ value: "tui", label: "TUI", description: undefined });
  expect(fields[1].customOf).toBe("question_0");
  expect(fields[2].kind).toBe("single");
  expect(fields[3].kind).toBe("integer");
  expect(fields[4].kind).toBe("boolean");
});

test("a required question accepts its Other text instead of a choice", () => {
  const fields = formFields({ ...schema, required: [] });
  expect(validateForm(fields, {}).question_0).toContain("custom answer");
  expect(validateForm(fields, { question_0_custom: "abc" })).toEqual({});
  expect(validateForm(fields, { question_0: ["tui"] })).toEqual({});
});

test("constraints are enforced", () => {
  const fields = formFields(schema);
  const base = { question_1: "small", question_0: ["acp"] };
  expect(validateForm(fields, {}).question_1).toBeDefined();
  expect(validateForm(fields, { ...base, count: "2.5" }).count).toContain("whole");
  expect(validateForm(fields, { ...base, count: "9" }).count).toContain("at most");
  expect(validateForm(fields, { ...base, question_0_custom: "toolong" }).question_0_custom).toContain("at most");
  expect(validateForm(fields, { ...base, count: "2" })).toEqual({});
});

test("content is typed and omits blanks", () => {
  const fields = formFields(schema);
  expect(
    formContent(fields, { question_1: "small", question_0: [], question_0_custom: "  ", count: "2", agree: false }),
  ).toEqual({ question_1: "small", count: 2, agree: false });
});

test("ACP choices preserve optional descriptions without Kit metadata", () => {
  const option = { const: "hold", title: "Hold", description: "Review before sending." };
  const fields = formFields({ properties: {
    queue: { type: "string", oneOf: [option] },
    actions: { type: "array", items: { anyOf: [option] } },
  } });
  for (const field of fields) {
    expect(field.options[0]).toEqual({ value: "hold", label: "Hold", description: option.description });
    expect(field.required).toBe(false);
  }
});
