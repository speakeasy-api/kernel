import { expect, test } from "bun:test";
import { applyUpdate, type Item, type SessionUpdate } from "../src/lib/acp";

test("streams consecutive text chunks without merging different roles", () => {
  let items: Item[] = [
    { kind: "message", role: "user", content: { type: "text", text: "Hello" } },
  ];
  items = applyUpdate(items, {
    sessionUpdate: "agent_message_chunk",
    content: { type: "text", text: "Hi " },
  });
  items = applyUpdate(items, {
    sessionUpdate: "agent_message_chunk",
    content: { type: "text", text: "there" },
  });
  expect(items).toHaveLength(2);
  expect(items[1]).toEqual({
    kind: "message",
    role: "assistant",
    content: { type: "text", text: "Hi there" },
  });
});

test("merges partial tool updates by ID and preserves input and diff content", () => {
  const input = { file: "hello.txt" };
  const content = [
    { type: "diff", path: "hello.txt", oldText: "", newText: "hello" },
  ];
  let items = applyUpdate([], {
    sessionUpdate: "tool_call",
    toolCallId: "one",
    title: "Write file",
    status: "pending",
    rawInput: input,
  });
  items = applyUpdate(items, {
    sessionUpdate: "tool_call_update",
    toolCallId: "one",
    content,
  });
  items = applyUpdate(items, {
    sessionUpdate: "tool_call_update",
    toolCallId: "one",
    status: "completed",
  });
  expect(items).toHaveLength(1);
  expect(items[0].kind === "tool" && items[0].tool).toMatchObject({
    title: "Write file",
    status: "completed",
    rawInput: input,
    content,
  });
});

test("retains non-text content and separates thought from assistant text", () => {
  let items = applyUpdate([], {
    sessionUpdate: "agent_thought_chunk",
    content: { type: "text", text: "Thinking" },
  });
  items = applyUpdate(items, {
    sessionUpdate: "agent_message_chunk",
    content: { type: "resource_link", uri: "file:///tmp/a" },
  });
  expect(items).toHaveLength(2);
  expect(items[1].kind === "message" && items[1].content.uri).toBe(
    "file:///tmp/a",
  );
});

test("updates plans and ignores unknown future updates", () => {
  let items = applyUpdate([], {
    sessionUpdate: "plan",
    entries: [{ content: "Test", status: "pending", priority: "high" }],
  });
  items = applyUpdate(items, {
    sessionUpdate: "plan",
    entries: [{ content: "Test", status: "completed", priority: "high" }],
  });
  expect(items).toHaveLength(1);
  expect(
    applyUpdate(items, {
      sessionUpdate: "future_extension",
    } as unknown as SessionUpdate),
  ).toBe(items);
});
