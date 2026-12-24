import { expect, spyOn, test } from "bun:test";
import { readArchive, readSessions, saveSession, type SessionUpdate } from "../src/lib/acp";
import { SessionManagement } from "../src/lib/management";
import { setMachine } from "../src/lib/mesh";
import { writeProfiles } from "../src/lib/profiles";
import { SessionStore, sessionKey } from "../src/lib/store";

const harness = { executable: "kit", cwd: "/w", args: ["acp"] };

async function fixture(run: (store: SessionStore, manager: SessionManagement, id: string) => Promise<void>) {
  const values = new Map<string, string>();
  const localStorage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
  };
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
    await run(store, manager, opened.id);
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
