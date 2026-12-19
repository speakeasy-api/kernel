import { expect, test } from "bun:test";
import { completionCommands, parseLocalCommand } from "../src/lib/commands";

test("exact tokens are local, with arguments", () => {
  expect(parseLocalCommand("/new")).toEqual({ name: "new", prompt: undefined });
  expect(parseLocalCommand("/new Review the tests\nthen fix")).toEqual({ name: "new", prompt: "Review the tests\nthen fix" });
  expect(parseLocalCommand("/resume abc")).toEqual({ name: "resume", sessionId: "abc" });
  expect(parseLocalCommand("/effort high")).toEqual({ name: "effort", value: "high" });
  expect(parseLocalCommand("/usage openrouter")).toEqual({ name: "usage", provider: "openrouter" });
  expect(parseLocalCommand("/login anthropic")).toEqual({ name: "login", provider: "anthropic" });
  expect(parseLocalCommand("/agents")).toEqual({ name: "agents" });
});

test("near misses and agent commands stay prompts", () => {
  for (const input of ["/compact", "/newish", "/agents now", "hello /new", "/", " text"])
    expect(parseLocalCommand(input)).toBeNull();
});

test("local commands win a name collision", () => {
  const names = completionCommands([
    { name: "compact", description: "agent" },
    { name: "model", description: "agent" },
  ]);
  expect(names.filter((c) => c.name === "model")).toHaveLength(1);
  expect(names.find((c) => c.name === "model")?.description).toBe("Choose a model");
  expect(names.some((c) => c.name === "compact")).toBe(true);
});
