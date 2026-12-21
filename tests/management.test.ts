import { expect, test } from "bun:test";
import { readArchive, readSessions, saveSession, type SessionUpdate } from "../src/lib/acp";
import { SessionManagement } from "../src/lib/management";
import { setMachine } from "../src/lib/mesh";
import { SessionStore, sessionKey } from "../src/lib/store";

const harness = { executable: "kit", cwd: "/w", args: ["acp"] };

async function fixture(run: (store: SessionStore, manager: SessionManagement, id: string) => Promise<void>) {
  const values = new Map<string, string>();
  const localStorage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
  };
  let sequence = 0;
  const invoke = async (command: string, call: { command: string; args: Record<string, unknown> }) => {
    expect(command).toBe("local_session");
    if (call.command === "acp_connect") return {
      sessionId: call.args.sessionId ?? `s${++sequence}`,
      management: call.args.management,
      capabilities: { session: { resume: {} } },
    };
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
  return { requestId: crypto.randomUUID(), name: `_krnl_${name}`, arguments: args };
}

function update(store: SessionStore, id: string, update: SessionUpdate) {
  const sessionId = store.get(id)!.connection!.sessionId;
  store["receive"]({ connectionId: id, kind: "update", data: { sessionId, update } });
}

test("spawn blocks through the child turn, preserves parentage, and archives only after its reply", () =>
  fixture(async (store, manager, id) => {
    const parent = readSessions()[0];
    const task = manager.execute(id, call("spawn", { prompt: "Review", name: "Reviewer" }));
    setMachine("phone");
    await Bun.sleep(0);
    const child = readSessions("")[0];
    expect(child.title).toBe("Reviewer");
    expect(child.parentKey).toBe(sessionKey(parent));
    expect(readSessions()).toHaveLength(0);
    const childId = store.find(child)!.id;
    expect(store.get(childId)?.management).toBe("child");
    await expect(manager.execute(childId, call("spawn", { prompt: "again" }))).rejects.toThrow("Child");
    await expect(manager.execute(childId, call("archive", { sessionId: parent.sessionId }))).rejects.toThrow("Child");
    await manager.execute(childId, call("archive", { sessionId: "self" }));
    expect(readArchive("")).toHaveLength(0);
    update(store, childId, { sessionUpdate: "agent_message", messageId: "a", content: [{ type: "text", text: "Done" }] });
    update(store, childId, { sessionUpdate: "state_update", state: "idle" });
    expect(await task).toEqual({ sessionId: child.sessionId, output: "Done" });
    expect(readArchive("")[0].sessionId).toBe(child.sessionId);
    expect(readArchive()).toHaveLength(0);
  }));

test("active and inactive sessions can be listed, activated, prompted, closed, and archived", () =>
  fixture(async (store, manager, id) => {
    const sessionId = "other";
    const other = { ...harness, sessionId, savedAt: "2026-02-01" };
    saveSession(other);
    const execute = (name: string) => manager.execute(id, call(name, { sessionId, prompt: "Check" }));
    expect(await execute("list_sessions")).toMatchObject([{ state: "inactive" }, { self: true }]);
    await expect(execute("prompt")).rejects.toThrow("Activate");
    await execute("activate");
    const target = store.find(other)!.id;
    const answer = execute("prompt");
    await expect(execute("prompt")).rejects.toThrow("busy");
    await expect(execute("close")).rejects.toThrow("busy");
    update(store, target, { sessionUpdate: "state_update", state: "idle", stopReason: "cancelled" });
    await expect(answer).rejects.toThrow("cancelled");
    await execute("close");
    expect(store.find(other)).toBeUndefined();
    await execute("archive");
    await expect(execute("activate")).rejects.toThrow("archived");
    store.managementEnabled = false;
    await expect(execute("list_sessions")).rejects.toThrow("disabled");
  }));
