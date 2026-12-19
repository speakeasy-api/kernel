import { expect, test } from "bun:test";
import {
  applyChildUpdate,
  applyUpdate,
  confirmUserMessage,
  emptySession,
  steeringMethod,
  modelSwitchWarning,
  type SessionState,
  type SessionUpdate,
} from "../src/lib/acp";

const fold = (updates: SessionUpdate[], state = emptySession(), now = 1000) =>
  updates.reduce((s, u) => applyUpdate(s, u, now), state);
const message = (state: SessionState, index = 0) => {
  const item = state.items[index];
  if (item.kind !== "message") throw new Error("not a message");
  return item;
};

test("rewind cursors retain anchors across capability revocation and reissue", () => {
  const cursor = { sessionUpdate: "cursor_update", cursorId: "c" };
  const anchor = { type: "user_message", position: "before", messageId: "m" };
  const capabilities = { fork: {} };
  const state = fold([{ ...cursor, anchor }, { ...cursor, capabilities }, cursor]);
  expect(state.cursors.get("c")).toEqual({ before: "m", forkable: true });
  const revoked = applyUpdate(state, { ...cursor, capabilities: null });
  expect(revoked.cursors.get("c")?.forkable).toBe(false);
  expect(applyUpdate(revoked, { ...cursor, capabilities }).cursors.get("c")?.before).toBe("m");
  expect(applyUpdate(state, { ...cursor, anchor: null }).cursors.get("c")?.before).toBeUndefined();
});

test("inter-session messages appear only in child transcripts", () => {
  for (const [senderSessionId, recipientSessionId] of [["root", "child"], ["child", "root"]]) {
    const updates = [
      {
        sessionUpdate: "session_message", messageId: "m", senderSessionId, recipientSessionId,
        content: [{ type: "text", text: "private " }],
      },
      { sessionUpdate: "session_message_chunk", messageId: "m", content: { type: "text", text: "task" } },
      { sessionUpdate: "agent_message_chunk", messageId: "a", content: { type: "text", text: "reply" } },
    ];
    const root = fold(updates);
    expect(root.items).toHaveLength(1);
    expect(message(root).content).toEqual([{ type: "text", text: "reply" }]);
    const child = updates.reduce(applyChildUpdate, emptySession());
    expect(child.items[0]).toMatchObject({ kind: "local", text: "private task" });
    expect(message(child, 1)).toEqual(message(root));
  }
});

test("chunks append by message id and upserts replace", () => {
  const text = (t: string) => ({ type: "text", text: t });
  let state = fold([
    { sessionUpdate: "agent_message_chunk", messageId: "a", content: text("Hi ") },
    { sessionUpdate: "agent_thought_chunk", messageId: "t", content: text("hmm") },
    { sessionUpdate: "agent_message_chunk", messageId: "a", content: text("there") },
  ]);
  expect(state.items).toHaveLength(2);
  expect(message(state).content).toEqual([text("Hi there")]);
  state = applyUpdate(state, { sessionUpdate: "agent_message", messageId: "a", content: [text("Replaced")] });
  expect(message(state).content).toEqual([text("Replaced")]);
  state = applyUpdate(state, { sessionUpdate: "agent_message", messageId: "a" });
  expect(message(state).content).toEqual([text("Replaced")]);
  state = applyUpdate(state, { sessionUpdate: "agent_message", messageId: "a", content: null });
  expect(message(state).content).toEqual([]);
});

test("the same id under another role is a separate message", () => {
  const state = fold([
    { sessionUpdate: "agent_message_chunk", messageId: "x", content: { type: "text", text: "a" } },
    { sessionUpdate: "agent_thought_chunk", messageId: "x", content: { type: "text", text: "b" } },
  ]);
  expect(state.items).toHaveLength(2);
});

test("tool updates merge, null clears, and timing is recorded", () => {
  let state = fold([
    { sessionUpdate: "tool_call_update", toolCallId: "t", title: "Edit", status: "in_progress", rawInput: { a: 1 } },
  ]);
  state = applyUpdate(state, { sessionUpdate: "tool_call_update", toolCallId: "t", status: "completed", rawInput: null }, 4000);
  const item = state.items[0];
  if (item.kind !== "tool") throw new Error("not a tool");
  expect(item.tool).toMatchObject({ title: "Edit", status: "completed", rawInput: null, startedAt: 1000, finishedAt: 4000 });
  expect(state.items).toHaveLength(1);
});

test("tool content chunks stream text into one block", () => {
  const chunk = (text: string): SessionUpdate => ({
    sessionUpdate: "tool_call_content_chunk",
    toolCallId: "t",
    content: { type: "content", content: { type: "text", text } },
  });
  const state = fold([{ sessionUpdate: "tool_call_update", toolCallId: "t" }, chunk("a"), chunk("b")]);
  const item = state.items[0];
  if (item.kind !== "tool") throw new Error("not a tool");
  expect(item.tool.content).toEqual([{ type: "content", content: { type: "text", text: "ab" } }]);
});

test("plans upsert by id and can be removed", () => {
  const plan = (status: string): SessionUpdate => ({
    sessionUpdate: "plan_update",
    plan: { type: "items", planId: "p", entries: [{ content: "x", status, priority: "high" }] },
  });
  let state = fold([plan("pending"), plan("completed")]);
  expect(state.plans).toHaveLength(1);
  state = applyUpdate(state, { sessionUpdate: "plan_removed", planId: "p" });
  expect(state.plans).toEqual([]);
});

test("terminal output decodes base64 and accumulates", () => {
  const state = fold([
    { sessionUpdate: "terminal_update", terminalId: "x", command: "ls" },
    { sessionUpdate: "terminal_output_chunk", terminalId: "x", data: btoa("one\n") },
    { sessionUpdate: "terminal_output_chunk", terminalId: "x", data: btoa("two") },
    { sessionUpdate: "terminal_update", terminalId: "x", exitStatus: { exitCode: 0 } },
  ]);
  expect(state.terminals.x).toMatchObject({ command: "ls", output: "one\ntwo", exitStatus: { exitCode: 0 } });
});

test("idle ends the turn with a duration, totals, and any failure", () => {
  let state = applyUpdate(emptySession(), { sessionUpdate: "state_update", state: "running" }, 1000);
  expect(state.activity).toBe("running");
  state = applyUpdate(state, { sessionUpdate: "state_update", state: "idle", stopReason: "end_turn", usage: { totalTokens: 42 } }, 5000);
  expect(state.activity).toBe("idle");
  expect(state.usage.totalTokens).toBe(42);
  expect(state.items[0]).toMatchObject({ kind: "turn", ms: 4000, background: 0 });
  state = applyUpdate(state, { sessionUpdate: "state_update", state: "running" }, 6000);
  state = applyUpdate(state, { sessionUpdate: "state_update", state: "idle", stopReason: "error", error: { message: "boom" } }, 7000);
  expect(state.stopError).toBe("boom");
  const replay = applyUpdate(emptySession(), { sessionUpdate: "state_update", state: "idle", stopReason: "end_turn" }, 1);
  expect(replay.items).toEqual([]);
});

test("a detached program landing after its turn gets a marker", () => {
  let state = fold([
    { sessionUpdate: "state_update", state: "running" },
    { sessionUpdate: "tool_call_update", toolCallId: "c", name: "compose", title: "Build", status: "in_progress", rawInput: { background: true } },
    { sessionUpdate: "state_update", state: "idle", stopReason: "end_turn" },
  ]);
  expect(state.items[1]).toMatchObject({ kind: "turn", background: 1 });
  state = applyUpdate(state, { sessionUpdate: "tool_call_update", toolCallId: "c", status: "completed" }, 9000);
  expect(state.items[2]).toMatchObject({ kind: "landed", title: "Build", ms: 8000, failed: false });
});

test("usage keeps cost when omitted and clears it on null", () => {
  let state = fold([{ sessionUpdate: "usage_update", used: 1, size: 10, cost: { amount: 2, currency: "USD" } }]);
  state = applyUpdate(state, { sessionUpdate: "usage_update", used: 2, size: 10 });
  expect(state.usage).toMatchObject({ used: 2, cost: { amount: 2 } });
  state = applyUpdate(state, { sessionUpdate: "usage_update", used: 3, size: 10, cost: null });
  expect(state.usage.cost).toBeNull();
});

test("compaction tracks its lifecycle and summary in one block", () => {
  const state = fold([
    { sessionUpdate: "compaction_update", compactionId: "c", status: "in_progress" },
    { sessionUpdate: "compaction_summary_chunk", compactionId: "c", content: { type: "text", text: "sum" } },
    { sessionUpdate: "compaction_update", compactionId: "c", status: "completed" },
  ]);
  expect(state.items).toHaveLength(1);
  expect(state.items[0]).toMatchObject({ kind: "compaction", status: "completed", summary: [{ text: "sum" }] });
});

test("notices, titles, commands, and unknown variants", () => {
  let state = fold([
    { sessionUpdate: "notice", severity: "warning", title: "Retrying" },
    { sessionUpdate: "session_info_update", title: "Named" },
    { sessionUpdate: "available_commands_update", availableCommands: [{ name: "compact", description: "" }] },
  ]);
  expect(state.items[0]).toMatchObject({ kind: "notice", severity: "warning" });
  expect(state.title).toBe("Named");
  expect(state.commands[0].name).toBe("compact");
  state = applyUpdate(state, { sessionUpdate: "session_info_update", updatedAt: "x" });
  expect(state.title).toBe("Named");
  expect(applyUpdate(state, { sessionUpdate: "future_extension" })).toBe(state);
});

test("confirming a prompt renames or drops the optimistic copy", () => {
  const local: SessionUpdate = { sessionUpdate: "user_message", messageId: "local:1", content: [] };
  const renamed = confirmUserMessage(fold([local]), "local:1", "m");
  expect(message(renamed).id).toBe("m");
  const echoed = confirmUserMessage(
    fold([local, { sessionUpdate: "user_message", messageId: "m", content: [] }]),
    "local:1",
    "m",
  );
  expect(echoed.items).toHaveLength(1);
  expect(message(echoed).id).toBe("m");
});

test("ACP v2 prompt steering takes precedence and requires an advertised steer mode", () => {
  const connection = (delivery: { steer?: object | null; queue?: object }) => ({
    connectionId: "c",
    sessionId: "s",
    capabilities: { session: { prompt: { delivery } } },
  });
  const current = connection({ steer: {} });
  expect(steeringMethod(current)).toBe("session/prompt");
  expect(steeringMethod(connection({ queue: {} }))).toBeNull();
  expect(steeringMethod(connection({ steer: null }))).toBeNull();
  const inject = { modes: ["steer"], steerInStream: ["finish"] };
  expect(steeringMethod({ ...current, capabilities: { session: { ...current.capabilities.session, inject } } }))
    .toBe("session/prompt");
});

test("legacy steering requires both the steer mode and finish behaviour", () => {
  const connection = (inject: object) => ({
    connectionId: "c",
    sessionId: "s",
    capabilities: { session: { inject } },
  });
  expect(steeringMethod(connection({ modes: ["steer"], steerInStream: ["finish"] }))).toBe("session/inject");
  expect(steeringMethod(connection({ modes: ["steer"] }))).toBeNull();
  expect(steeringMethod(connection({ modes: [], steerInStream: ["finish"] }))).toBeNull();
  expect(steeringMethod(null)).toBeNull();
});

test("model switch confirmation is read from the agent error", () => {
  const error =
    'Agent error: {"code":-32000,"message":"occupied","data":{"kit.model_switch":{"token":7,"guarded_tokens":"90k","target_window":100000}}}';
  expect(modelSwitchWarning(error)).toEqual({ token: 7, guarded_tokens: "90k", target_window: 100000 });
  expect(modelSwitchWarning('Agent error: {"code":1,"message":"x"}')).toBeNull();
  expect(modelSwitchWarning("Agent connection ended")).toBeNull();
});
