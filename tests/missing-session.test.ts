import { expect, test } from "bun:test";
import { dropSession, readArchive, readSessions, saveSession, sessionGone, setArchived } from "../src/lib/acp";
import { deleteRemote } from "../src/lib/harnessActions";

const id = "s-1-1-1";
const agent = (error: object) => `Agent error: ${JSON.stringify(error)}`;
const session = { executable: "kit", args: ["acp"], cwd: "/one", sessionId: id, savedAt: "2026-01-01", title: "First" };

async function withGlobals(values: Record<string, unknown>, run: () => unknown) {
  const originals = Object.keys(values).map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(values)) Object.defineProperty(globalThis, key, { configurable: true, value });
  try {
    await run();
  } finally {
    for (const [key, original] of originals) {
      if (original) Object.defineProperty(globalThis, key, original);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
}

function storage() {
  const data = new Map<string, string>();
  return {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
  };
}

test("recognizes each harness's report that a stored session is gone", () => {
  for (const error of [
    // Kit, on resume and on delete.
    { code: -32603, message: "Internal error", data: `session not found: ${id}` },
    { code: -32603, message: "Internal error", data: `loop error: session "${id}" does not exist` },
    // Claude's ACP adapter, then its CLI's own wording.
    { code: -32002, message: "Resource not found", data: { sessionId: id } },
    { code: -32603, message: "Internal error", data: { details: `No conversation found with session ID: ${id}` } },
    { code: -32002, message: "Session not found" },
    { code: -32002, message: `Session not found: ${id}` },
  ]) expect(sessionGone(agent(error), id)).toBe(true);
});

test("never treats other failures, or another missing resource, as a gone session", () => {
  for (const error of [
    "Agent did not respond within 30 seconds",
    `session not found: ${id}`,
    agent({ code: -32603, message: "Internal error", data: `session is actively locked by another Kit instance (/x/${id}.lock)` }),
    agent({ code: -32603, message: "Internal error", data: `session not found: ${id}-2` }),
    agent({ code: -32603, message: "Internal error", data: "session not found" }),
    agent({ code: -32002, message: "Resource not found", data: { sessionId: "other" } }),
    agent({ code: -32002, message: "Resource not found", data: { uri: "file:///x" } }),
    agent({ code: -32601, message: "Method not found" }),
    agent({ code: -32000, message: "Authentication required" }),
  ]) expect(sessionGone(error, id)).toBe(false);
});

test("dropping a gone session keeps its other versions, their archive state, and other hosts", () =>
  withGlobals({ localStorage: storage() }, () => {
    const edit = { ...session, sessionId: "edit", branch: { root: id, path: [[0, 1]] as [number, number][] } };
    for (const host of ["", "10.0.0.2"]) {
      saveSession(session, host);
      saveSession(edit, host);
      setArchived(session, true, host);
    }
    const { references, archive } = dropSession(session, "10.0.0.2");
    expect(references.map(s => s.sessionId)).toEqual(["edit"]);
    expect(archive.map(s => s.sessionId)).toEqual(["edit"]);
    expect(readSessions("").map(s => s.sessionId)).toEqual(["edit", id]);
    expect(readArchive("").map(s => s.sessionId)).toEqual([id]);
    expect(dropSession(edit, "10.0.0.2")).toEqual({ references: [], archive: [] });
  }));

test("dropping a version of an unarchived conversation does not archive the rest", () =>
  withGlobals({ localStorage: storage() }, () => {
    saveSession(session, "");
    saveSession({ ...session, sessionId: "edit", branch: { root: id, path: [[0, 1]] } }, "");
    expect(dropSession(session, "").archive).toEqual([]);
    expect(readSessions("")).toHaveLength(1);
  }));

test("deleting a session that is already gone succeeds; other failures surface", async () => {
  let error = agent({ code: -32603, message: "Internal error", data: `loop error: session "${id}" does not exist` });
  const invoke = async () => { throw error; };
  await withGlobals({ window: { __TAURI_INTERNALS__: { invoke } }, localStorage: storage() }, async () => {
    await deleteRemote(session);
    error = agent({ code: -32603, message: "Internal error", data: "session is actively locked by another Kit instance" });
    await expect(deleteRemote(session)).rejects.toBe(error);
  });
});
