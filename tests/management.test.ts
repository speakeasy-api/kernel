import { expect, spyOn, test } from "bun:test";
import { readArchive, readSessions, saveSession, type SessionUpdate } from "../src/lib/acp";
import { SessionManagement } from "../src/lib/management";
import { setMachine } from "../src/lib/mesh";
import { writeProfiles } from "../src/lib/profiles";
import { SessionStore, sessionKey } from "../src/lib/store";

const harness = { executable: "kit", cwd: "/w", args: ["acp"] };

async function fixture(
  run: (store: SessionStore, manager: SessionManagement, id: string, events: unknown[]) => Promise<void>,
  refusals: Record<string, string> = {},
) {
  const values = new Map<string, string>();
  const localStorage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
  };
  const events: unknown[] = [];
  let sequence = 0;
  const sessions = new Map<string, Record<string, string | boolean>>();
  const models = ({ model: currentValue = "fast", reasoning_effort = "medium", toggle = true }: Record<string, string | boolean> = {}) => [{
    configId: "model", type: "select", name: "Model", currentValue,
    options: [{ name: "Fast", value: "fast" }, { name: "Opus", value: "opus[1m]" }],
  }, {
    configId: "reasoning_effort", type: "select", name: "Effort", currentValue: reasoning_effort,
    options: (currentValue === "fast" ? ["medium"] : ["medium", "high"]).map(value => ({ name: value, value })),
  }, { configId: "toggle", type: "boolean", name: "Toggle", currentValue: toggle }];
  const invoke = async (command: string, call: { command: string; args: Record<string, unknown> }) => {
    if (command === "discover_harnesses") return { kit: "/bin/kit", claude: "/bin/claude", "claude-agent-acp": "/bin/adapter", codex: "/bin/codex" };
    expect(command).toBe("local_session");
    if (call.command === "acp_management_notify") events.push(call.args);
    const refusal = refusals[String(call.args.sessionId)];
    if (call.command === "acp_connect" && refusal) throw refusal;
    if (call.command === "acp_connect") return {
      sessionId: call.args.sessionId ?? `s${++sequence}`,
      management: call.args.management,
      configOptions: models(),
      capabilities: { session: { resume: {} } },
    };
    if (call.args.method === "session/set_config_option") {
      const { sessionId, configId, value } = call.args.params as { sessionId: string; configId: string; value: string | boolean };
      const state = { ...sessions.get(sessionId), [configId]: value };
      if (configId === "model") state.reasoning_effort = "medium";
      sessions.set(sessionId, state);
      return { configOptions: models(state) };
    }
    return null;
  };
  const originals = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: { __TAURI_INTERNALS__: { invoke } }, localStorage })) {
    originals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, value });
  }
  try {
    const store = new SessionStore();
    const manager = new SessionManagement(store);
    store.managementEnabled = true;
    const opened = store.open(harness);
    const { sessionId } = await opened.connection;
    saveSession({ ...harness, sessionId, savedAt: "2026-02-01" });
    await run(store, manager, opened.id, events);
  } finally {
    setMachine("");
    for (const [key, original] of originals) {
      if (original) Object.defineProperty(globalThis, key, original);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
}

function call(name: string, args = {}) {
  return { requestId: crypto.randomUUID(), name, arguments: args };
}

function update(store: SessionStore, id: string, update: SessionUpdate) {
  const sessionId = store.get(id)!.connection!.sessionId;
  store["receive"]({ connectionId: id, kind: "update", data: { sessionId, update } });
}

test("spawn blocks through the child turn, preserves parentage, and archives only after its reply", () =>
  fixture(async (store, manager, id) => {
    const parent = readSessions()[0];
    const task = manager.execute(id, call("spawn_session", { prompt: "Review", name: "Reviewer" }));
    setMachine("phone");
    await Bun.sleep(0);
    const child = readSessions("")[0];
    expect(child.title).toBe("Reviewer");
    expect(child.parentKey).toBe(sessionKey(parent));
    expect(readSessions()).toHaveLength(0);
    const childId = store.find(child)!.id;
    expect(store.get(childId)?.management).toBe("child");
    await expect(manager.execute(childId, call("spawn_session", { prompt: "again" }))).rejects.toThrow("Child");
    await expect(manager.execute(childId, call("archive_session", { sessionId: parent.sessionId }))).rejects.toThrow("Child");
    await manager.execute(childId, call("archive_session", { sessionId: "self" }));
    expect(readArchive("")).toHaveLength(0);
    update(store, childId, { sessionUpdate: "agent_message", messageId: "a", content: [{ type: "text", text: "Done" }] });
    update(store, childId, { sessionUpdate: "state_update", state: "idle" });
    expect(await task).toEqual({ sessionId: child.sessionId, output: "Done" });
    expect(readArchive("")[0].sessionId).toBe(child.sessionId);
    expect(readArchive()).toHaveLength(0);
  }));


const ask = {
  requestId: "req", mode: "form" as const, message: "Choose an approach",
  requestedSchema: {
    properties: {
      question_0: { type: "string", title: "Plan", oneOf: [{ const: "fast", title: "Fast" }] },
      question_1: { type: "array", title: "Checks", items: { anyOf: [{ const: "all", title: "All" }] } },
      question_1_custom: { type: "string", maxLength: 4000 },
    },
    required: ["question_0"],
    _meta: { "kit/questions": { require_answer: [{ selection: "question_1", custom: "question_1_custom" }] } },
  },
};

test("blocking spawn yields on ask_user; only the parent can submit validated answers", () =>
  fixture(async (store, manager, id) => {
    const task = manager.execute(id, call("spawn_session", { prompt: "Review" }));
    await Bun.sleep(0);
    const child = store.find(readSessions()[0])!;
    await expect(manager.execute(id, call("prompt_session", { sessionId: child.connection!.sessionId, prompt: "Again" }))).rejects.toThrow("busy");
    const answer = spyOn(store, "answerElicitation");
    const attention = spyOn(store, "questionAttention");
    store["receive"]({ connectionId: child.id, kind: "elicitation", data: ask });
    const sessionId = child.connection!.sessionId;
    expect(await task).toMatchObject({ sessionId, status: "question", question: { requestId: "req" } });
    expect(attention).not.toHaveBeenCalled();
    const reply = (from: string, option = "fast") => manager.execute(from, call("answer_question", {
      sessionId, requestId: "req", answers: [
        { questionId: "question_0", optionIds: [option] },
        { questionId: "question_1", optionIds: [], custom: "Unit tests" },
      ],
    }));
    const other = store.open(harness);
    await other.connection;
    await expect(reply(other.id)).rejects.toThrow("family");
    await expect(reply(id, "unknown")).rejects.toThrow("Invalid option");
    expect(answer).not.toHaveBeenCalled();
    await reply(id);
    expect(answer).toHaveBeenCalledWith(child.id, "req", {
      action: "accept", content: { question_0: "fast", question_1_custom: "Unit tests" },
    });
    await expect(reply(id)).rejects.toThrow("expired");
    update(store, child.id, { sessionUpdate: "state_update", state: "idle" });
  }));

test("nonblocking child resources publish changes and omit thoughts, unrelated sessions and raw tool data", () =>
  fixture(async (store, manager, id, notifications) => {
    const spawned = await manager.execute(id, call("spawn_session", { wait: false, prompt: "Review" })) as { resourceUri: string };
    const child = store.find(readSessions()[0])!;
    const uri = spawned.resourceUri;
    expect(await manager.execute(id, call("resources/list"))).toMatchObject({ resources: [{ uri }] });
    await manager.execute(id, call("resources/subscribe", { uri }));
    const other = store.open(harness);
    await other.connection;
    await expect(manager.execute(other.id, call("resources/read", { uri }))).rejects.toThrow("unavailable");
    update(store, child.id, { sessionUpdate: "agent_thought_chunk", messageId: "t", content: { type: "text", text: "private" } });
    update(store, child.id, { sessionUpdate: "tool_call", toolCallId: "c", name: "test", rawInput: { data: "private" } });
    update(store, child.id, { sessionUpdate: "agent_message", messageId: "progress", content: [{ type: "text", text: "Checking" }] });
    manager["refreshResources"]();
    expect(notifications).toEqual([]);
    const progress = await manager.execute(id, call("resources/read", { uri })) as { contents: { text: string }[] };
    expect(progress.contents[0].text).toContain("Checking");
    update(store, child.id, { sessionUpdate: "agent_message_chunk", messageId: "a", content: { type: "text", text: "Do" } });
    manager["refreshResources"]();
    update(store, child.id, { sessionUpdate: "agent_message", messageId: "a", content: [{ type: "text", text: "Done" }] });
    manager["refreshResources"]();
    expect(notifications).toEqual([]);
    update(store, child.id, { sessionUpdate: "state_update", state: "idle" });
    await Bun.sleep(300);
    expect(notifications).toEqual([{ connectionId: id, uri }]);
    const snapshot = await manager.execute(id, call("resources/read", { uri })) as { contents: { text: string }[] };
    expect(snapshot.contents[0].text).not.toContain("private");
    expect(JSON.parse(snapshot.contents[0].text)).toMatchObject({ state: "ready", messages: [{ id: "progress", text: "Checking" }, { id: "a", text: "Done" }] });
  }));

test("a turn entirely between refreshes wakes the subscriber once", () =>
  fixture(async (store, manager, id, events) => {
    const { resourceUri: uri } = await manager.execute(id, call("spawn_session", { wait: false, prompt: "Review" })) as { resourceUri: string };
    const child = store.find(readSessions()[0])!;
    update(store, child.id, { sessionUpdate: "state_update", state: "idle" });
    await manager.execute(id, call("resources/subscribe", { uri }));
    update(store, child.id, { sessionUpdate: "state_update", state: "running" });
    update(store, child.id, { sessionUpdate: "agent_message", messageId: "a", content: [{ type: "text", text: "Done" }] });
    update(store, child.id, { sessionUpdate: "state_update", state: "idle" });
    manager["refreshResources"]();
    manager["refreshResources"]();
    expect(events).toEqual([{ connectionId: id, uri }]);
  }));

test("subscription updates skip private changes and include new and removed child resources", () =>
  fixture(async (store, manager, id, events) => {
    await manager.execute(id, call("resources/list"));
    const task = manager.execute(id, call("spawn_session", { prompt: "Review" }));
    await Bun.sleep(0);
    const child = store.find(readSessions()[0])!;
    manager["refreshResources"]();
    expect(events).toContainEqual({ connectionId: id, uri: null });
    events.length = 0;
    update(store, child.id, { sessionUpdate: "agent_thought_chunk", messageId: "t", content: { type: "text", text: "private" } });
    manager["refreshResources"]();
    expect(events).toEqual([]);
    update(store, child.id, { sessionUpdate: "state_update", state: "idle" });
    await task;
    await manager.execute(id, call("close_session", { sessionId: child.connection!.sessionId }));
    manager["refreshResources"]();
    expect(events).toContainEqual({ connectionId: id, uri: null });
  }));

test("DM wakes the parent, queues on a busy sibling, and cannot reach outside the family", () =>
  fixture(async (store, manager, id) => {
    const spawn = async () => {
      await manager.execute(id, call("spawn_session", { prompt: "Check", wait: false }));
      return store.find(readSessions()[0])!;
    };
    const first = await spawn();
    const second = await spawn();
    const send = (sessionId: string) => manager.execute(first.id, call("send_message", { sessionId, message: "Done" }));
    const prompt = spyOn(store, "prompt");
    const steer = spyOn(store, "steer");
    await expect(send("parent")).resolves.toMatchObject({ status: "queued" });
    expect(prompt).toHaveBeenCalledWith(id, [{ type: "text", text: expect.stringContaining(first.connection!.sessionId) }]);
    await send(second.connection!.sessionId);
    expect(steer).toHaveBeenCalledWith(second.id, [{ type: "text", text: expect.stringContaining("Done") }]);
    const other = await store.open(harness).connection;
    await expect(send(other.sessionId)).rejects.toThrow("family");
    await expect(send(first.connection!.sessionId)).rejects.toThrow("family");
  }));

test("async ask_user wakes parent; unrelated elicitation forms remain with the human", () =>
  fixture(async (store, manager, id) => {
    await manager.execute(id, call("spawn_session", { prompt: "Review", wait: false }));
    const child = store.find(readSessions()[0])!;
    const prompt = spyOn(store, "prompt");
    const attention = spyOn(store, "questionAttention");
    store["receive"]({ connectionId: child.id, kind: "elicitation", data: ask });
    expect(prompt).toHaveBeenCalledWith(id, [{ type: "text", text: expect.stringContaining("answer_question") }]);
    const form = { ...ask, requestId: "other", requestedSchema: { properties: {} } };
    store["receive"]({ connectionId: child.id, kind: "elicitation", data: form });
    expect(attention).toHaveBeenCalledWith(child.id, form);
    await expect(manager.execute(id, call("answer_question", {
      sessionId: child.connection!.sessionId, requestId: "other", answers: [],
    }))).rejects.toThrow("Kit question");
  }));

test("legacy hosts can still manage sessions through the updated desktop", () =>
  fixture(async (store, manager, id) => {
    expect(await manager.execute(id, call("_krnl_list_sessions"))).toMatchObject([{ self: true }]);
    const task = manager.execute(id, call("_krnl_spawn", { prompt: "Check" }));
    await Bun.sleep(0);
    const child = store.find(readSessions()[0])!;
    await expect(manager.execute(child.id, call("_krnl_list_sessions"))).rejects.toThrow("Child");
    await manager.execute(child.id, call("_krnl_archive", { sessionId: "self" }));
    update(store, child.id, { sessionUpdate: "state_update", state: "idle" });
    await task;
    expect(readArchive()).toHaveLength(1);
  }));

test("active and inactive sessions can be listed, activated, prompted, closed, and archived", () =>
  fixture(async (store, manager, id) => {
    const sessionId = "other";
    const other = { ...harness, sessionId, savedAt: "2026-02-01" };
    saveSession(other);
    const execute = (name: string) => manager.execute(id, call(name, { sessionId, prompt: "Check" }));
    expect(await execute("list_sessions")).toMatchObject([{ state: "inactive" }, { self: true }]);
    await expect(execute("prompt_session")).rejects.toThrow("Activate");
    await execute("activate_session");
    const target = store.find(other)!.id;
    const answer = execute("prompt_session");
    await expect(execute("prompt_session")).rejects.toThrow("busy");
    await expect(execute("close_session")).rejects.toThrow("busy");
    update(store, target, { sessionUpdate: "state_update", state: "idle", stopReason: "cancelled" });
    await expect(answer).rejects.toThrow("cancelled");
    await execute("close_session");
    expect(store.find(other)).toBeUndefined();
    await execute("archive_session");
    await expect(execute("activate_session")).rejects.toThrow("archived");
    store.managementEnabled = false;
    await expect(execute("list_sessions")).rejects.toThrow("disabled");
  }));

test("discover and launch local presets and profiles while viewing another host", () =>
  fixture(async (store, manager, id) => {
    const options = [{ configId: "model", type: "select", name: "Model", value: "fast", label: "Fast" }];
    writeProfiles([
      { id: "p1", name: "Reviewer", harness: { ...harness, harnessId: "claude" }, options },
      { id: "p2", name: "Custom", harness: { executable: "/custom", args: ["--private"] }, options: [] },
    ]);
    setMachine("phone");
    expect(await manager.execute(id, call("list_harnesses"))).toEqual([
      { id: "kit", name: "Kit", current: true, profiles: [], options: [
        { configId: "model", name: "Model", type: "select", currentValue: "fast", choices: ["fast", "opus[1m]"] },
        { configId: "reasoning_effort", name: "Effort", type: "select", currentValue: "medium", choices: ["medium"] },
        { configId: "toggle", name: "Toggle", type: "boolean", currentValue: true },
      ] },
      { id: "claude", name: "Claude Code", current: false, profiles: [
        { id: "p1", name: "Reviewer", settings: { model: "fast" } },
      ] },
      { id: null, name: "Custom profiles", profiles: [{ id: "p2", name: "Custom", settings: {} }] },
    ]);
    const open = spyOn(store, "open");
    for (const [selector, executable, args, settings] of [
      [{ harness: "claude" }, "/bin/adapter", [], []],
      [{ profile: "p1" }, "/bin/adapter", [], options],
      [{ profile: "p2" }, "/custom", ["--private"], []],
      [{ harness: "kit" }, "/bin/kit", ["acp", "--protocol-version", "2", "--root", "/w"], []],
    ] as const) {
      const task = manager.execute(id, call("spawn_session", { prompt: "Check", ...selector }));
      await Bun.sleep(0);
      expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ executable, args, cwd: "/w" }),
        "new", undefined, settings, false, "child");
      const child = store.find(readSessions("")[0])!;
      await expect(manager.execute(child.id, call("list_harnesses"))).rejects.toThrow("Child");
      update(store, child.id, { sessionUpdate: "state_update", state: "idle" });
      await task;
    }
  }));

test("invalid child selectors never launch a fallback session", () =>
  fixture(async (store, manager, id) => {
    const open = spyOn(store, "open");
    for (const selector of [{ harness: "codex" }, { profile: "missing" }, { harness: "kit", profile: "p1" }]) {
      await expect(manager.execute(id, call("spawn_session", { prompt: "Check", ...selector }))).rejects.toThrow();
    }
    await expect(manager.execute(id, call("fork_session", { prompt: "Check", harness: "kit" }))).rejects.toThrow("inherit");
    expect(open).not.toHaveBeenCalled();
  }));

test("failed children report the cause, block prompts and allow explicit cleanup", () =>
  fixture(async (store, manager, id) => {
    const message = "API Error: Request rejected (429) · Rate limit exceeded.";
    for (const action of ["close_session", "archive_session"]) {
      const task = manager.execute(id, call("spawn_session", { prompt: "Check" }));
      await Bun.sleep(0);
      const child = store.all().find(live => live.id !== id)!;
      const sessionId = child.connection!.sessionId;
      const cleanup = () => manager.execute(id, call(action, { sessionId }));
      await expect(cleanup()).rejects.toThrow("busy");
      update(store, child.id, { sessionUpdate: "state_update", state: "idle", stopReason: "error", error: { message } });
      await expect(task).rejects.toThrow(`Session ${sessionId}: ${message}`);
      expect(await manager.execute(id, call("list_sessions"))).toContainEqual(expect.objectContaining({
        sessionId, state: "error", error: { message, code: 429 },
      }));
      await expect(manager.execute(id, call("prompt_session", { sessionId, prompt: "Retry" }))).rejects.toThrow(message);
      expect(await cleanup()).toMatchObject({ sessionId, status: action === "close_session" ? "closed" : "archived" });
    }
  }));

test("spawn applies the requested model before prompting and never falls back on an unknown model", () =>
  fixture(async (store, manager, id) => {
    const prompt = spyOn(store, "managedPrompt");
    const spawn = (model: string) => manager.execute(id, call("spawn_session", { harness: "claude", prompt: "Check", model }));
    await expect(spawn("unknown")).rejects.toThrow("Available models: fast, opus[1m]");
    expect(prompt).not.toHaveBeenCalled();
    expect(store.all()).toHaveLength(1);
    const task = spawn("opus");
    await Bun.sleep(0);
    const [childId] = prompt.mock.calls[0];
    expect(store.get(childId)?.connection?.configOptions?.[0].currentValue).toBe("opus[1m]");
    update(store, childId, { sessionUpdate: "state_update", state: "idle" });
    await task;
  }));

test("managed children apply model-dependent selectors and toggles before prompting", () =>
  fixture(async (store, manager, id) => {
    const prompt = spyOn(store, "managedPrompt");
    const task = manager.execute(id, call("spawn_session", {
      prompt: "Check", model: "opus", settings: { reasoning_effort: "high", toggle: false },
    }));
    await Bun.sleep(0);
    const [child] = prompt.mock.calls[0];
    expect(store.get(child)?.connection?.configOptions?.map(o => o.currentValue)).toEqual(["opus[1m]", "high", false]);
    expect(store.get(id)?.connection?.configOptions?.map(o => o.currentValue)).toEqual(["fast", "medium", true]);
    expect(readSessions("")[0].parentKey).toBeTruthy();
    update(store, child, { sessionUpdate: "state_update", state: "idle" });
    await task;
  }));

test("a later setting cannot silently reset requested profile overrides", () =>
  fixture(async (store, manager, id) => {
    writeProfiles([{ id: "review", name: "Review", harness: { ...harness, harnessId: "kit" }, options: [
      { configId: "model", type: "select", name: "Model", value: "opus[1m]", label: "Opus" },
      { configId: "reasoning_effort", type: "select", name: "Effort", value: "medium", label: "Medium" },
    ] }]);
    const prompt = spyOn(store, "managedPrompt");
    const set = store.setConfigOption.bind(store);
    spyOn(store, "setConfigOption").mockImplementation(async (child, key, value) => {
      await set(child, key, value);
      if (key === "toggle") await set(child, "reasoning_effort", "medium");
    });
    await expect(manager.execute(id, call("spawn_session", {
      profile: "review", prompt: "Check", settings: { reasoning_effort: "high", toggle: false },
    }))).rejects.toThrow("did not confirm the requested reasoning_effort high");
    expect(prompt).not.toHaveBeenCalled();
    expect(store.all()).toHaveLength(1);
  }));

test("invalid settings disconnect the child without saving or prompting", () =>
  fixture(async (store, manager, id) => {
    const prompt = spyOn(store, "managedPrompt");
    for (const settings of [null, [], { toggle: 1 }, { toggle: "false" }, { missing: true },
      { reasoning_effort: "high" }, { model: false }]) {
      await expect(manager.execute(id, call("spawn_session", { prompt: "Check", settings }))).rejects.toThrow();
      expect(store.all()).toHaveLength(1);
      expect(readSessions("")).toHaveLength(1);
    }
    expect(prompt).not.toHaveBeenCalled();
  }));

test("activating a session its harness deleted forgets it, but a locked one stays", async () => {
  await fixture(async (store, manager, id) => {
    for (const sessionId of ["gone", "locked"]) saveSession({ ...harness, sessionId, savedAt: "2026-01-01" }, "");
    await expect(manager.execute(id, call("activate_session", { sessionId: "gone" }))).rejects.toThrow("no longer exists");
    await expect(manager.execute(id, call("activate_session", { sessionId: "locked" }))).rejects.toThrow();
    const ids = readSessions("").map(s => s.sessionId);
    expect(ids).not.toContain("gone");
    expect(ids).toContain("locked");
  }, {
    gone: 'Agent error: {"code":-32603,"message":"Internal error","data":"session not found: gone"}',
    locked: 'Agent error: {"code":-32603,"message":"Internal error","data":"session is actively locked by another Kit instance"}',
  });
});
