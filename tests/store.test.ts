import { expect, test } from "bun:test";
import { emptySession } from "../src/lib/acp";
import { hibernationCandidates, isDormant, liveState, type Live } from "../src/lib/store";

function live(id: string, patch: Partial<Live> = {}): Live {
  return {
    id,
    harness: { executable: "kit", args: [], cwd: "/w" },
    lifecycle: "connected",
    connection: { connectionId: id, sessionId: `s-${id}` },
    root: emptySession(),
    children: {},
    agents: {},
    permissions: [],
    elicitations: [],
    steers: [],
    modelSwitch: null,
    storage: { pending: false, exhausted: false },
    compacting: false,
    changing: false,
    error: "",
    touchedAt: 0,
    ...patch,
  };
}

test("a session waiting on the user outranks one that is working", () => {
  const running = { ...emptySession(), activity: "running" as const };
  expect(liveState(live("a"))).toBe("ready");
  expect(liveState(live("a", { root: running }))).toBe("working");
  expect(liveState(live("a", { lifecycle: "connecting" }))).toBe("working");
  expect(
    liveState(
      live("a", { root: running, permissions: [{ requestId: "p", sessionId: "s", options: [] }] }),
    ),
  ).toBe("attention");
});

test("only sessions with nothing running or queued are dormant", () => {
  expect(isDormant(live("a"))).toBe(true);
  expect(isDormant(live("a", { root: { ...emptySession(), activity: "running" } }))).toBe(false);
  expect(isDormant(live("a", { steers: [{ id: "m", text: "t", editable: true, removable: true }] }))).toBe(false);
  expect(isDormant(live("a", { error: "boom" }))).toBe(false);
  expect(
    isDormant(
      live("a", {
        agents: { c: { id: "c", name: "c", status: "working", generation: 0, canSteer: false } },
      }),
    ),
  ).toBe(false);
  const background = {
    ...emptySession(),
    items: [
      {
        kind: "tool" as const,
        tool: { toolCallId: "t", status: "in_progress", rawInput: { background: true } },
      },
    ],
  };
  expect(isDormant(live("a", { root: background }))).toBe(false);
});

test("hibernation spares the viewed session, busy ones, and the most recent idle ones", () => {
  const lives = [
    live("viewed", { touchedAt: 1 }),
    live("busy", { touchedAt: 2, root: { ...emptySession(), activity: "running" } }),
    live("old", { touchedAt: 3 }),
    live("older", { touchedAt: 2 }),
    live("recent", { touchedAt: 9 }),
  ];
  expect(hibernationCandidates(lives, "viewed", 1).map((l) => l.id)).toEqual(["old", "older"]);
  expect(hibernationCandidates(lives, "viewed", 3)).toEqual([]);
});
