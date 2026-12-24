import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { Timeline } from "../src/components/Timeline";
import { TimelineViewport } from "../src/components/TimelineViewport";
import { emptySession, type Item, type Role } from "../src/lib/acp";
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

test("long histories stamp every arrival but mount only a window of messages", () => {
  const state = emptySession();
  state.items = Array.from({ length: 1000 }, (_, i) => message(i % 2 ? "assistant" : "user", String(i)));
  const arrivals = new Set<string>();
  const html = renderToStaticMarkup(createElement(Timeline, {
    state, selectedId: null, inline: false, collapseActivity: true, expandThoughts: false,
    activityLive: false, now: 0, onSelect: () => {},
    arrival: (key) => {
      arrivals.add(key);
      return new Date(0);
    },
  }));
  expect(arrivals.size).toBe(state.items.length);
  expect(html).toContain('data-turn="0"');
  expect(html.match(/class="timeline-row"/g)!.length).toBeLessThan(50);
});

test("returning to a timeline uses both its saved offset and measured row heights", () => {
  const state = emptySession();
  state.items = Array.from({ length: 100 }, (_, i) => message("user", String(i)));
  const first = groupItems(state.items).groups[0];
  const html = renderToStaticMarkup(createElement(TimelineViewport, {
    viewport: { current: null }, items: state.items, onLeave: () => {},
    position: {
      offset: 5500,
      measurements: [{ key: first.key, index: 0, start: 0, size: 3300, end: 3300, lane: 0 }],
    },
    children: createElement(Timeline, {
      state, selectedId: null, inline: false, collapseActivity: true, expandThoughts: false,
      activityLive: false, now: 0, arrival: () => new Date(0), onSelect: () => {},
    }),
  }));
  // The tall first row and twenty estimated rows precede the saved position.
  expect(html).toContain('data-turn="21"');
  expect(html).not.toContain('data-turn="0"');
});

test("timeline notices name severity without repeating it in visible text", () => {
  const state = emptySession();
  state.items = [
    tool("a"),
    { kind: "notice", id: "1", severity: "warning", title: "Retrying", description: "Provider busy" },
    { kind: "notice", id: "2", severity: "error", title: "ERROR", description: "Connection lost" },
    { kind: "local", id: "3", failed: true, title: "Usage", text: "Unavailable" },
    { kind: "compaction", id: "4", status: "failed", startedAt: 0, error: "Timeout", summary: [] },
    { kind: "notice", id: "5", severity: "info", title: "Restored" },
  ];
  const html = renderToStaticMarkup(createElement(Timeline, {
    state, selectedId: null, inline: true, collapseActivity: true, expandThoughts: false,
    activityLive: false, now: 0, arrival: () => new Date(0), onSelect: () => {},
  }));
  expect(html).toContain('role="img" aria-label="Warning"');
  expect(html.match(/role="img" aria-label="Error"/g)).toHaveLength(3);
  const text = html.replace(/<[^>]+>/g, " ");
  expect(text).not.toMatch(/warning|error/i);
  expect(text).toMatch(/Retrying.*Provider busy.*Connection lost.*Usage.*Unavailable.*Compaction failed: Timeout.*Restored/);
});

test("nested calls stay under their parent without introducing a context row", () => {
  const child = { toolCallId: "child", _meta: { "kit/parentToolCallId": "parent" } };
  const { groups, nested } = groupItems([
    tool("parent"), message("assistant", "update"), { kind: "tool", tool: child },
  ], true);
  expect(groups.map((row) => row.kind)).toEqual(["context", "item"]);
  expect(nested.get("parent")).toEqual([child]);
});

test("agent deliveries render as notices without adding a user turn", () => {
  const state = emptySession();
  const delivery = '[Kernel message from agent "worker-1"]\nCompiled.\nTests passed.';
  state.items = [message("user", delivery), message("user", "Continue")];
  const html = renderToStaticMarkup(createElement(Timeline, {
    state, selectedId: null, inline: true, collapseActivity: true, expandThoughts: false,
    activityLive: false, now: 0, arrival: () => new Date(0), onSelect: () => {},
  }));
  expect(html).toContain('class="event notice"');
  expect(html).toContain("Message from agent worker-1");
  expect(html).toContain("Compiled.\nTests passed.");
  expect(html).not.toContain("[Kernel message");
  expect(html.match(/data-turn="\d+"/g)).toEqual(['data-turn="0"']);
});

test("quoted, malformed and mixed-content messages remain intact", () => {
  const delivery = '[Kernel message from agent "worker-1"]\nDone';
  const attached = message("user", delivery);
  if (attached.kind === "message") attached.content.push({ type: "image" });
  const items = [
    message("assistant", delivery),
    message("user", "Example: " + delivery),
    message("user", "[Kernel message from agent invalid]\nDone"),
    attached,
  ];
  expect(groupItems(items).groups.map(group => group.kind === "item" && group.item)).toEqual(items);
});
