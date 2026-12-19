import { expect, test } from "bun:test";
import {
  agentSummary,
  agentTree,
  applyChildState,
  applyRuntimeEvent,
  applySubagentUpdate,
  type Agents,
} from "../src/lib/agents";

const changed = (id: string, extra: object = {}) => ({
  event: "subagent_state_changed",
  id,
  name: id.toUpperCase(),
  status: "working",
  generation: 1,
  task: "t",
  harness: "kit",
  ...extra,
});

test("state changes build a nested tree with active siblings first", () => {
  let agents: Agents = {};
  agents = applyRuntimeEvent(agents, changed("a", { status: "idle", generation_started_at_unix_ms: 1 }));
  agents = applyRuntimeEvent(agents, changed("b", { generation_started_at_unix_ms: 2 }));
  agents = applyRuntimeEvent(agents, changed("c", { parent_id: "a" }));
  expect(agentTree(agents).map((r) => [r.agent.id, r.depth])).toEqual([["b", 0], ["a", 0], ["c", 1]]);
  expect(agentSummary(agents)).toEqual({ total: 3, working: 2, idle: 1 });
});

test("an orphan stays a root until its parent arrives", () => {
  let agents = applyRuntimeEvent({}, changed("child", { parent_id: "late", parent_name: "Late" }));
  expect(agentTree(agents)[0].depth).toBe(0);
  agents = applyRuntimeEvent(agents, changed("late"));
  expect(agentTree(agents).map((r) => r.agent.id)).toEqual(["late", "child"]);
});

test("steering grants do not survive a new generation or going idle", () => {
  let agents = applyRuntimeEvent({}, changed("a"));
  agents = applyRuntimeEvent(agents, { event: "subagent_capabilities", id: "a", generation: 1, can_steer: true });
  expect(agents.a.canSteer).toBe(true);
  agents = applyRuntimeEvent(agents, changed("a", { generation: 2 }));
  expect(agents.a.canSteer).toBe(false);
  agents = applyRuntimeEvent(agents, { event: "subagent_capabilities", id: "a", generation: 1, can_steer: true });
  expect(agents.a.canSteer).toBe(false);
  agents = applySubagentUpdate(agents, { sessionUpdate: "subagent_update", sessionId: "a", _meta: { "kit/subagent/steer": { generation: 2, canSteer: true } } });
  expect(agents.a.canSteer).toBe(true);
  agents = applyChildState(agents, "a", "idle");
  expect(agents.a).toMatchObject({ status: "idle", canSteer: false });
});

test("usage, activity, and removal", () => {
  let agents = applyRuntimeEvent({}, changed("a"));
  agents = applyRuntimeEvent(agents, changed("b", { parent_id: "a" }));
  agents = applyRuntimeEvent(agents, changed("c", { parent_id: "b" }));
  agents = applyRuntimeEvent(agents, { event: "subagent_usage", id: "a", used: 5, size: 10 });
  agents = applyRuntimeEvent(agents, { event: "subagent_activity", id: "a", activity: { kind: "tool", id: "t", title: "Reading" } });
  expect(agents.a).toMatchObject({ used: 5, size: 10, activity: "Reading" });
  agents = applyRuntimeEvent(agents, { event: "subagent_descendants_removed", ancestor_id: "a" });
  expect(Object.keys(agents)).toEqual(["a"]);
  agents = applyRuntimeEvent(agents, changed("a", { status: "removed" }));
  expect(agents).toEqual({});
});

test("other runtime events leave the roster untouched", () => {
  const agents = applyRuntimeEvent({}, changed("a"));
  expect(applyRuntimeEvent(agents, { event: "storage_status", pending: true, exhausted: false })).toBe(agents);
});
