import { expect, test } from "bun:test";
import { branchPoints, conversations, newBranch, sessionFamilies } from "../src/lib/branches";
import { type SessionReference, readSessions, saveSession } from "../src/lib/acp";
import { catalogKey, mergeCatalog } from "../src/hooks/useCatalog";
import { sessionKey } from "../src/lib/store";

const root: SessionReference = {
  executable: "kit", args: [], cwd: "/work", sessionId: "root", title: "Project", savedAt: "2026-05-01",
};

test("subagents follow their parent in recency order without crossing hosts", () => {
  const child = { ...root, sessionId: "worker", parentKey: sessionKey(root) };
  const sibling = { ...child, sessionId: "reviewer" };
  const other = { ...root, host: "remote" };
  expect(sessionFamilies([child, other, root, sibling])).toEqual([[root, child, sibling], [other]]);
  expect(sessionFamilies([child, other])).toEqual([[child], [other]]);
});

test("a child stays under the visible continuation of its parent", () => {
  const { sessions, fork } = family();
  const next = fork(root, 0, "edit");
  const child = { ...root, sessionId: "worker", parentKey: sessionKey(root) };
  expect(sessionFamilies(conversations([...sessions, child]))).toEqual([[next, child]]);
});

function family() {
  const sessions = [root];
  function fork(parent: SessionReference, turn: number, sessionId: string) {
    const branch = newBranch(parent, turn, sessions);
    const next = { ...parent, sessionId, branch };
    sessions.unshift(next);
    return next;
  }
  return { sessions, fork };
}

test("nested edits stay on their own path and retain the last visited continuation", () => {
  const { sessions, fork } = family();
  const a = fork(root, 0, "a");
  const b = fork(a, 2, "b");
  const c = fork(root, 2, "c");
  const d = fork(b, 0, "d");
  const points = branchPoints(d, sessions);
  expect(points.get(0)).toEqual({ index: 2, sessions: [c, b, d] });
  expect(points.has(2)).toBe(false);
  expect(branchPoints(b, sessions).get(2)).toEqual({ index: 1, sessions: [a, b] });
  expect(branchPoints(c, sessions).get(2)).toEqual({ index: 1, sessions: [root, c] });
  expect(conversations(sessions)).toEqual([d]);
  expect(conversations([...sessions, { ...root, cwd: "/other" }])).toHaveLength(2);
});

test("resuming a branch preserves its path and one catalog entry across storage reloads", () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const data = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => data.get(key) ?? null,
      setItem: (key: string, value: string) => data.set(key, value),
    },
  });
  try {
    saveSession(root);
    const branch = family().fork(root, 3, "child");
    saveSession(branch);
    saveSession({ ...root, title: "Renamed" });
    const resumed = saveSession({ ...root, sessionId: "child", title: undefined })[0];
    expect(resumed.branch).toEqual(branch.branch);
    expect(resumed.title).toBe("Renamed");
    const refs = readSessions();
    expect(branchPoints(resumed, refs).get(3)?.index).toBe(1);
    const listed = { [catalogKey(root)]: [root, { ...branch, title: "Auto-generated" }] };
    expect(mergeCatalog(conversations(refs), listed, new Set())).toEqual([resumed]);
    expect(mergeCatalog(conversations(refs), listed, new Set([sessionKey(resumed)]))).toEqual([]);
  } finally {
    if (previous) Object.defineProperty(globalThis, "localStorage", previous);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
});
