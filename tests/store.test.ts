import { negotiateSession } from "../src/lib/kernel";
import { expect, test } from "bun:test";
import { emptySession } from "../src/lib/acp";
import { SessionStore, hibernationCandidates, isDormant, liveState, type Live } from "../src/lib/store";

function live(id: string, patch: Partial<Live> = {}): Live {
  const harness = { executable: "kit", args: [], cwd: "/w" };
  return {
    id,
    harness,
    lifecycle: "connected",
    connection: negotiateSession(harness, {
      connectionId: id, sessionId: `s-${id}`, capabilities: { session: { resume: {} } },
    }),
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

test("steers appear before acknowledgement and keep submission order", async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const replies: ((value: { messageId: string }) => void)[] = [];
  const invoke = (_cmd: string, { command }: { command: string }) => command === "acp_connect"
    ? Promise.resolve({ sessionId: "s", capabilities: { session: { prompt: { delivery: { steer: {} } } } } })
    : new Promise((resolve) => replies.push(resolve));
  Object.defineProperty(globalThis, "window", {
    configurable: true, value: { __TAURI_INTERNALS__: { invoke } },
  });
  try {
    const store = new SessionStore();
    const { id, connection } = store.open(live("a").harness);
    await connection;
    const send = (text: string) => store.steer(id, [{ type: "text", text }]);
    const first = send("first");
    const second = send("second");
    const queue = () => store.get(id)!.steers;
    expect(queue().map((s) => s.text)).toEqual(["first", "second"]);
    expect(queue().every((s) => s.sending)).toBe(true);
    replies[1]({ messageId: "b" });
    await second;
    expect(queue()[0].sending).toBe(true);
    replies[0]({ messageId: "a" });
    await first;
    expect(queue().map((s) => s.id)).toEqual(["a", "b"]);
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else Reflect.deleteProperty(globalThis, "window");
  }
});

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

test("sessions without resume never hibernate", () => {
  const agent = live("temp");
  agent.connection!.features.resume = false;
  expect(hibernationCandidates([agent], null, 0)).toEqual([]);
});
