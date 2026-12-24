import { negotiateSession } from "../src/lib/kernel";
import { expect, test } from "bun:test";
import { emptySession, type SessionUpdate } from "../src/lib/acp";
import { activeApproval, sessionKey, SessionStore, hibernationCandidates, isDormant, liveState, type Live } from "../src/lib/store";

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

test("partial history is informational and preserves genuine replay errors", async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const legacy = { kind: "error", data: {
    message: "Only the latest part of this live session is available. Disconnect all viewers and resume for full history.",
  } };
  const failure = { kind: "error", data: { message: "Agent failed" } };
  try {
    for (const replay of [
      { meshReplayTruncated: true, meshReplay: [] },
      { meshReplay: [legacy] },
      { meshReplay: [legacy, failure] },
    ]) {
      const invoke = async () => ({ sessionId: "s", capabilities: {}, ...replay });
      Object.defineProperty(globalThis, "window", {
        configurable: true, value: { __TAURI_INTERNALS__: { invoke } },
      });
      const store = new SessionStore();
      const { id, connection } = store.open(live("a").harness);
      await connection;
      const state = store.get(id)!;
      expect(state.historyTruncated).toBe(true);
      expect(state.error).toBe(replay.meshReplay.includes(failure) ? "Agent failed" : "");
      expect(isDormant(state)).toBe(!state.error);
    }
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else Reflect.deleteProperty(globalThis, "window");
  }
});

test("rewind waits for the inherited transcript before sending the correction", async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const invoke = async (_cmd: string, { command }: { command: string }) => command === "acp_connect"
    ? { sessionId: "branch", capabilities: {}, rewindUpdates: 2 }
    : { messageId: "correction" };
  Object.defineProperty(globalThis, "window", {
    configurable: true, value: { __TAURI_INTERNALS__: { invoke } },
  });
  try {
    for (const timing of ["early", "split", "late", "exit"]) {
      const store = new SessionStore();
      const { id, connection } = store.open(live("a").harness, { rewind: "cursor" }, "source");
      const replay = (messageId: string) => store["receive"]({
        connectionId: id, kind: "update", data: { sessionId: "branch", update: {
          sessionUpdate: "agent_message", messageId, content: [{ type: "text", text: messageId }],
        } },
      });
      const sent = connection.then(() => store.prompt(id, [{ type: "text", text: "edited" }]));
      if (timing === "early" || timing === "split") replay("first");
      if (timing === "early") replay("last");
      store["receive"]({ connectionId: id, kind: "turn-state", data: { active: false } });
      await Bun.sleep(0);
      if (timing === "exit") {
        store["receive"]({ connectionId: id, kind: "exit", data: { message: "gone" } });
        await expect(sent).rejects.toThrow("gone");
        expect(store.get(id)).toBeUndefined();
        continue;
      }
      if (timing !== "early") {
        expect(store.get(id)?.lifecycle).toBe("connecting");
        if (timing === "late") replay("first");
        replay("last");
      }
      await sent;
      expect(store.get(id)?.root.items.map(item => item.kind === "message" && item.id))
        .toEqual(["first", "last", "correction"]);
    }
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else Reflect.deleteProperty(globalThis, "window");
  }
});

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

test("a lost session detaches once and returns the prompt for manual retry", async () => {
  for (const exitFirst of [true, false]) {
    await withTurn(async ({ store, id, calls }) => {
      const exits: string[] = [];
      store.onAttention = event => exits.push(event.kind);
      const pending = store.prompt(id, [{ type: "text", text: "hello" }]);
      const exit = () => store["receive"]({ connectionId: id, kind: "exit", data: { message: lostSession } });
      if (exitFirst) exit();
      expect(await pending).toBe("session-lost");
      if (!exitFirst) exit();
      expect(store.get(id)).toBeUndefined();
      expect(exits).toEqual(["exit"]);
      expect(calls.filter(call => call.args.method === "session/prompt")).toHaveLength(1);
    }, false, lostSession);
  }
});

const lostSession = 'Agent error: {"code":-32002,"message":"Session not found: s"}';

async function withTurn(run: (context: {
  store: SessionStore;
  id: string;
  update: (update: SessionUpdate) => void;
  calls: { command: string; args: { method?: string; params?: unknown } }[];
}) => Promise<void>, native: boolean | "kit" | "inserted" = false, promptError?: string) {
  let finish: (() => void) | undefined;
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const calls: { command: string; args: { method?: string; params?: unknown } }[] = [];
  const invoke = async (_cmd: string, call: typeof calls[number]) => {
    if (call.command === "acp_connect") return {
      sessionId: "s",
      info: typeof native === "string" ? { name: "kit" } : undefined,
      capabilities: native ? { session: { prompt: { delivery: { steer: {} } } } } : {},
    };
    calls.push(call);
    if (call.args.method === "session/prompt" && promptError) throw promptError;
    if (call.args.method === "kernel/steer" && !finish) {
      return new Promise((resolve, reject) => {
        finish = () => native === "inserted" ? resolve({ messageId: "original" })
          : reject('Agent error: {"code":-32800,"message":"Request cancelled"}');
      });
    }
    if (call.args.method === "kernel/withdraw_steer") finish?.();
    return { messageId: "m" };
  };
  Object.defineProperty(globalThis, "window", {
    configurable: true, value: { __TAURI_INTERNALS__: { invoke } },
  });
  try {
    const store = new SessionStore();
    const { id, connection } = store.open(live("a").harness);
    await connection;
    const update = (update: SessionUpdate) => store["receive"]({
      connectionId: id, kind: "update", data: { sessionId: "s", update },
    });
    update({ sessionUpdate: "state_update", state: "running" });
    await run({ store, id, update, calls });
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else Reflect.deleteProperty(globalThis, "window");
  }
}

test("Kit withdraws the original request before sending edited content and attachments", () =>
  withTurn(async ({ store, id, calls }) => {
    const file = { type: "resource_link", uri: "file:///a", name: "a" } as const;
    const sent = store.steer(id, [{ type: "text", text: "old" }, file]);
    const [first] = store.get(id)!.steers;
    expect(first.editable).toBe(true);
    await store.replaceSteer(id, first.id, "new");
    await sent;
    expect(calls.map(c => c.args.method)).toEqual(["kernel/steer", "kernel/withdraw_steer", "kernel/steer"]);
    expect(calls[1].args.params).toEqual({ sessionId: "s", steerId: first.id });
    expect(calls[2].args.params).toMatchObject({ prompt: [{ type: "text", text: "new" }, file] });
  }, "kit"));

test("Kit insertion winning the withdrawal race never duplicates the message", () =>
  withTurn(async ({ store, id, calls }) => {
    const sent = store.steer(id, [{ type: "text", text: "old" }]);
    await expect(store.replaceSteer(id, store.get(id)!.steers[0].id, "new")).rejects.toThrow("No replacement");
    await sent;
    expect(calls.map(c => c.args.method)).toEqual(["kernel/steer", "kernel/withdraw_steer"]);
    expect(store.get(id)!.steers).toEqual([]);
  }, "inserted"));

test("fallback waits for all foreground tools and idle, then sends the edited queue once", () =>
  withTurn(async ({ store, id, update, calls }) => {
    const tool = (toolCallId: string, status: string) => update({ sessionUpdate: "tool_call_update", toolCallId, status });
    tool("a", "in_progress");
    tool("b", "pending");
    update({ sessionUpdate: "tool_call", toolCallId: "bg", rawInput: { background: true } });
    const file = { type: "resource_link", uri: "file:///a", name: "a" } as const;
    await store.steer(id, [{ type: "text", text: "old" }, file]);
    await store.steer(id, [{ type: "text", text: "remove" }]);
    const [first, second] = store.get(id)!.steers;
    expect(first.editable).toBe(true);
    await store.revokeSteer(id, second.id);
    tool("a", "completed");
    await Promise.resolve();
    expect(calls).toHaveLength(0);
    const release = store.holdSteer(id, first.id)!;
    tool("b", "failed");
    await store.replaceSteer(id, first.id, "new");
    expect(calls).toHaveLength(0);
    release();
    await Promise.resolve();
    await store.steer(id, [{ type: "text", text: "next" }]);
    expect(calls.map(c => c.command)).toEqual(["acp_cancel"]);
    update({ sessionUpdate: "state_update", state: "idle", stopReason: "cancelled" });
    await Bun.sleep(0);
    expect(calls.map(c => c.command)).toEqual(["acp_cancel", "acp_request"]);
    expect(calls[1].args).toMatchObject({ method: "session/prompt", params: {
      sessionId: "s", prompt: [{ type: "text", text: "new" }, file, { type: "text", text: "next" }],
    } });
    expect(store.get(id)!.steers).toEqual([]);
  }));

test("natural completion while editing resumes with the saved message without a cancel", () =>
  withTurn(async ({ store, id, update, calls }) => {
    update({ sessionUpdate: "tool_call", toolCallId: "a", status: "in_progress" });
    await store.steer(id, [{ type: "text", text: "old" }]);
    const message = store.get(id)!.steers[0];
    const release = store.holdSteer(id, message.id)!;
    update({ sessionUpdate: "state_update", state: "idle" });
    await store.replaceSteer(id, message.id, "edited");
    expect(calls).toHaveLength(0);
    release();
    await Promise.resolve();
    expect(calls).toHaveLength(1);
    expect(calls[0].args.params).toEqual({ sessionId: "s", prompt: [{ type: "text", text: "edited" }] });
  }));

test("explicit stop prevents a queued restart", () =>
  withTurn(async ({ store, id, update, calls }) => {
    await store.steer(id, [{ type: "text", text: "discard" }]);
    await store.cancel(id);
    update({ sessionUpdate: "state_update", state: "idle" });
    await Bun.sleep(0);
    expect(calls.map(c => c.command)).toEqual(["acp_cancel"]);
    expect(store.get(id)!.steers).toEqual([]);
  }));

test("non-replaceable native steering stays editable during a tool and never cancels", () =>
  withTurn(async ({ store, id, update, calls }) => {
    update({ sessionUpdate: "tool_call", toolCallId: "a", status: "in_progress" });
    await store.steer(id, [{ type: "text", text: "old" }]);
    await store.replaceSteer(id, store.get(id)!.steers[0].id, "new");
    update({ sessionUpdate: "tool_call_update", toolCallId: "a", status: "completed" });
    await Bun.sleep(0);
    expect(calls).toHaveLength(1);
    expect(calls[0].args.params).toEqual({ sessionId: "s", delivery: "steer", prompt: [{ type: "text", text: "new" }] });
  }, true));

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

test("older hosts drain resumable idle sessions without using the current host's idle budget", () => {
  const old = (id: string, patch: Partial<Live> = {}) => live(id, { legacyHost: true, ...patch });
  const nonresumable = old("temporary");
  nonresumable.connection!.features.resume = false;
  const lives = [
    live("current"), old("ready"), old("viewed"), old("recent", { touchedAt: 500 }), nonresumable,
    old("running", { root: { ...emptySession(), activity: "running" } }),
    old("blocked", { root: { ...emptySession(), activity: "requires_action" } }),
    old("failed", { error: "unsaved" }),
    old("pending", { storage: { pending: true, exhausted: false } }),
    old("queued", { steers: [{ id: "q", text: "later", editable: true, removable: true }] }),
  ];
  expect(hibernationCandidates(lives, "viewed", 1, 60_000).map(l => l.id)).toEqual(["ready"]);
  expect(hibernationCandidates(lives, "viewed", 1, 61_000).map(l => l.id)).toEqual(["ready", "recent"]);
});

test("a legacy parent stays reachable while a managed child is working", () => {
  const parent = live("parent", { legacyHost: true });
  const child = live("child", {
    harness: { ...parent.harness, parentKey: sessionKey({ ...parent.harness, sessionId: parent.connection!.sessionId }) },
    root: { ...emptySession(), activity: "running" },
  });
  expect(hibernationCandidates([parent, child], null)).toEqual([]);
  child.root.activity = "idle";
  expect(hibernationCandidates([parent, child], null)).toEqual([parent]);
});

test("sessions without resume never hibernate", () => {
  const agent = live("temp");
  agent.connection!.features.resume = false;
  expect(hibernationCandidates([agent], null, 0)).toEqual([]);
});

test("force approval hides unknown harnesses and shows saved rules before the first request", () => {
  const harness = { executable: "/bin/agy", args: ["acp"], cwd: "/one" };
  const approvals = { global: true, harnesses: ['["/bin/agy",["acp"]]'], seen: false, session: true };
  const first = live("a", { harness, approvals });
  expect(activeApproval(live("kit", { approvals: { ...approvals, session: false } }))).toBeUndefined();
  expect(activeApproval(first)).toBe("global");
  const resumed = { ...approvals, harnesses: [] };
  expect(activeApproval(live("resumed", { harness, approvals: resumed }))).toBe("global");
  resumed.global = false;
  expect(activeApproval(live("resumed", { harness, approvals: resumed }))).toBe("session");
  approvals.seen = true;
  expect(activeApproval(first)).toBe("global");
  approvals.global = false;
  expect(activeApproval(first)).toBe("harness");
  expect(activeApproval(live("b", { harness: { ...harness, cwd: "/two" }, approvals }))).toBe("harness");
  approvals.harnesses = [];
  expect(activeApproval(first)).toBe("session");
  approvals.session = false;
  expect(activeApproval(first)).toBeUndefined();
});

test("force scope travels with the reply; replay and automatic approvals never submit a second reply", () =>
  withTurn(async ({ store, id, calls, update }) => {
    let alerts = 0;
    store.onAttention = () => { alerts++; };
    const request = { connectionId: id, kind: "permission" as const, data: {
      sessionId: "s", requestId: "r", options: [{ kind: "allow_once", name: "Yes", optionId: "once-1" }],
    } };
    store["apply"](id, request, true);
    expect(alerts).toBe(0);
    expect(calls).toHaveLength(0);
    await store.permission(id, "r", "once-1", "session");
    store["receive"]({ connectionId: id, kind: "approval-state",
      data: { global: false, harnesses: [], session: true, seen: true } });
    update({ sessionUpdate: "tool_call", toolCallId: "a", title: "pwd" });
    const approve = (sessionId: string, toolCallId?: string) => store["receive"]({
      connectionId: id, kind: "permission-auto", data: { sessionId, title: "pwd", toolCallId },
    });
    approve("s", "b");
    update({ sessionUpdate: "tool_call", toolCallId: "b", title: "pwd" });
    approve("child", "a");
    approve("s");
    expect(calls).toEqual([{ command: "acp_permission", args: {
      connectionId: id, requestId: "r", optionId: "once-1", forceScope: "session",
    } }]);
    expect(alerts).toBe(0);
    expect(activeApproval(store.get(id))).toBe("session");
    expect(store.get(id)?.permissions).toEqual([]);
    expect(store.get(id)?.root.items.map(item => item.kind)).toEqual(["tool", "tool"]);
    expect(store.get(id)?.root.autoApproved).toEqual(new Set(["b"]));
    expect(store.get(id)?.children.child.autoApproved).toEqual(new Set(["a"]));
  }));

test("desktop recovery subscribes once to a running non-resumable session without sending input", async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const session = { ...live("a").harness, sessionId: "existing" };
  const commands: string[] = [];
  const invoke = async (_cmd: string, { command, args }: { command: string; args: Record<string, unknown> }) => {
    commands.push(command);
    if (command === "acp_running") return [session];
    expect(args.reattachOnly).toBe(true);
    expect(args.attach).toBe("resume");
    return {
      connectionId: args.connectionId, sessionId: session.sessionId, capabilities: {}, legacyHost: true,
      meshReplay: [{ kind: "update", data: {
        sessionId: session.sessionId, update: { sessionUpdate: "state_update", state: "running" },
      } }],
    };
  };
  Object.defineProperty(globalThis, "window", {
    configurable: true, value: { __TAURI_INTERNALS__: { invoke } },
  });
  try {
    const store = new SessionStore();
    await store.reattach();
    await store.reattach();
    expect(store.find(session)?.legacyHost).toBe(true);
    expect(store.find(session)?.root.activity).toBe("running");
    expect(store.find(session)?.connection?.features.resume).toBe(false);
    expect(commands).toEqual(["acp_running", "acp_connect", "acp_running"]);
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else Reflect.deleteProperty(globalThis, "window");
  }
});

test("managed prompts await only this root turn's full final answer, before or after the prompt ack", () =>
  withTurn(async ({ store, id, update }) => {
    const idle = { sessionUpdate: "state_update", state: "idle" };
    await expect(store.managedPrompt(id, "too soon")).rejects.toThrow("busy");
    update(idle);
    const output: string[] = [];
    store.onIdleArchive = archived => output.push("archive:" + archived);
    const pending = store.managedPrompt(id, "review").then(text => output.push(text));
    store.deferArchive(id);
    await expect(store.managedPrompt(id, "concurrent")).rejects.toThrow("busy");
    update({ sessionUpdate: "agent_message", messageId: "progress", content: [{ type: "text", text: "working" }] });
    store["receive"]({ connectionId: id, kind: "update", data: { sessionId: "nested", update: idle } });
    await Promise.resolve();
    expect(output).toEqual([]);
    const long = "Here is my review. ".repeat(20);
    for (const text of [long, "Done."]) {
      update({ sessionUpdate: "agent_message_chunk", messageId: "answer", content: { type: "text", text } });
    }
    update(idle);
    await pending;
    expect(output).toEqual([long + "Done.", "archive:" + id]);
    const next = store.managedPrompt(id, "follow up");
    // V1 can deliver idle before acp_request resolves. Never return stale text.
    update(idle);
    expect(await next).toBe("");
  }));

test("failed managed turns reject and discard deferred archive", async () => {
  for (const reason of ["cancelled", "error", "disconnect", "request", "stop", "exit"]) {
    await withTurn(async ({ store, id, update }) => {
      const idle = { sessionUpdate: "state_update", state: "idle" };
      update(idle);
      expect(() => store.deferArchive(id)).toThrow("No active turn");
      let archived = false;
      store.onIdleArchive = () => { archived = true; };
      const pending = store.managedPrompt(id, "review");
      store.deferArchive(id);
      if (reason === "disconnect") void store.disconnect(id);
      else if (reason === "exit") store["receive"]({ connectionId: id, kind: "exit", data: { message: "gone" } });
      else if (reason === "stop") void store.cancel(id);
      else if (reason !== "request") update({ ...idle, stopReason: reason });
      const message = reason === "exit" ? "disconnect" : reason === "stop" ? "cancelled" : reason;
      await expect(pending).rejects.toThrow(message);
      update({ sessionUpdate: "state_update", state: "running" });
      update(idle);
      await Promise.resolve();
      expect(archived).toBe(false);
    }, false, reason === "request" ? "request failed" : undefined);
  }
});

test("only local connections request management; child resumes stay restricted and replay never runs tools", async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const roles: (string | undefined)[] = [];
  const call = { requestId: "1", name: "archive_session", arguments: { sessionId: "self" } };
  const invoke = async (_cmd: string, { args }: { args: { management?: string } }) => {
    roles.push(args.management);
    return { sessionId: "s", capabilities: {}, management: args.management ?? null,
      meshReplay: [{ kind: "management", data: call }] };
  };
  Object.defineProperty(globalThis, "window", {
    configurable: true, value: { __TAURI_INTERNALS__: { invoke } },
  });
  try {
    const seen: string[] = [];
    const harness = live("a").harness;
    const child = { ...harness, parentKey: "p" };
    const local = new SessionStore();
    const remote = new SessionStore("remote");
    await local.open(harness).connection;
    await local.open(child, "resume", "s").connection;
    local.managementEnabled = remote.managementEnabled = true;
    local.onManagement = remote.onManagement = id => seen.push(id);
    const resumed = local.open(child, "resume", "s");
    await resumed.connection;
    expect(local.get(resumed.id)?.management).toBe("child");
    const fresh = local.open(child);
    await fresh.connection;
    expect(local.get(fresh.id)?.harness.parentKey).toBeUndefined();
    await local.open(child, "new", undefined, undefined, false, "child").connection;
    const elsewhere = remote.open(harness);
    await elsewhere.connection;
    expect(roles).toEqual([undefined, undefined, "child", "manager", "child", undefined]);
    remote["receive"]({ connectionId: elsewhere.id, kind: "management", data: call });
    local["receive"]({ connectionId: fresh.id, kind: "management", data: call });
    expect(seen).toEqual([fresh.id]);
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
