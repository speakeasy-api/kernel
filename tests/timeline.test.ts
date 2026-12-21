import { expect, test } from "bun:test";
import type { Item, Role } from "../src/lib/acp";
import { groupItems } from "../src/lib/timeline";

function message(role: Role, id: string): Item {
  return { kind: "message", role, id, content: [{ type: "text", text: id }] };
}

function tool(toolCallId: string): Item {
  return { kind: "tool", tool: { toolCallId } };
}

test("activity is opt-in and preserves the original tool groups and thoughts", () => {
  const items = [tool("a"), tool("b"), message("thought", "checking"), tool("c")];
  const original = groupItems(items).groups;
  expect(original.map((row) => row.kind)).toEqual(["tools", "item", "tools"]);
  const { groups } = groupItems(items, true);
  expect(groups).toEqual([{ kind: "context", key: "context:tools:a", groups: original }]);
  for (let length = 1; length < items.length; length++) {
    expect(groupItems(items.slice(0, length), true).groups[0].key).toBe(groups[0].key);
  }
});

test("background results stay in order inside a single activity stack", () => {
  const result: Item = { kind: "landed", id: "result", title: "Build", ms: 1200, failed: false };
  const items = [tool("a"), result, tool("b"), { ...result, id: "error", failed: true }];
  const original = groupItems(items).groups;
  expect(original.map((row) => row.kind)).toEqual(["tools", "item", "tools", "item"]);
  expect(groupItems(items, true).groups).toEqual([
    { kind: "context", key: "context:tools:a", groups: original },
  ]);
});

test("messages, notices and turns break activity runs and stay visible", () => {
  const boundaries: Item[] = [
    message("assistant", "update"),
    message("user", "follow-up"),
    { kind: "notice", id: "error", severity: "error", title: "Failed" },
    { kind: "turn", id: "done", background: 0, ms: 2000 },
  ];
  for (const boundary of boundaries) {
    const { groups } = groupItems([message("thought", "plan"), boundary, tool("a")], true);
    expect(groups.map((row) => row.kind)).toEqual(["context", "item", "context"]);
    expect(groups[1]).toMatchObject({ item: boundary });
  }
});

test("nested calls stay under their parent without introducing a context row", () => {
  const child = { toolCallId: "child", _meta: { "kit/parentToolCallId": "parent" } };
  const { groups, nested } = groupItems([
    tool("parent"), message("assistant", "update"), { kind: "tool", tool: child },
  ], true);
  expect(groups.map((row) => row.kind)).toEqual(["context", "item"]);
  expect(nested.get("parent")).toEqual([child]);
});
