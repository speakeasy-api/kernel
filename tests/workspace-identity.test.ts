import { expect, test } from "bun:test";
import { combineCatalogs } from "../src/hooks/useCatalog";
import { saveSession, type SessionReference } from "../src/lib/acp";
import { workspaceIndex, workspaceKey, workspaceName } from "../src/lib/workspaceIdentity";

const source: SessionReference = {
  sessionId: "a", cwd: "/projects/project", executable: "kit", args: [],
  title: "Source", workspaceId: "project-1", workspaceName: "My project", savedAt: "2026-01-01",
};
const environment = {
  ...source, environmentId: "env-1", title: "Remote", cwd: "/cache/isolated", savedAt: "2026-01-02",
};

test("a single logical workspace retains machine-specific paths and its original + template", () => {
  const storage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const data = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => data.set(key, value),
  }});
  try {
    const remote = "mini";
    const local = { ...source, draft: true };
    saveSession(local, "");
    const worktree = { ...environment, sessionId: "b", cwd: "/cache/feature" };
    const current = {
      sessions: [environment, worktree],
      workspaces: new Map([[environment.cwd, environment], [worktree.cwd, worktree]]),
      refresh() {}, drop() {},
    };
    const all = combineCatalogs(current, remote, ["", remote], null);
    expect(all.workspaces.size).toBe(1);
    expect(all.workspaces.get(workspaceKey(environment))).toEqual({ ...local, host: "" });
    expect(all.sessions).toEqual([{ ...environment, host: remote }, { ...worktree, host: remote }]);
    expect(workspaceName(worktree)).toBe("My project");
    const filtered = combineCatalogs(current, remote, ["", remote], remote);
    expect(filtered.workspaces.get(workspaceKey(environment))?.host).toBe(remote);
  } finally {
    if (storage) Object.defineProperty(globalThis, "localStorage", storage);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
});

test("neither matching names nor identical paths on different machines establish identity", () => {
  const legacy = { ...source, workspaceId: undefined, workspaceName: undefined };
  const other = { ...source, workspaceId: "project-2" };
  const remote = { ...legacy, host: "other" };
  expect(workspaceKey(remote)).not.toBe(workspaceKey(legacy));
  expect(workspaceKey(other)).not.toBe(workspaceKey(source));
  const identify = workspaceIndex([source, remote, legacy]);
  expect(workspaceKey(identify(legacy))).toBe(workspaceKey(source));
  expect(identify(remote)).toBe(remote);
  expect(workspaceIndex([source, other])(legacy)).toBe(legacy);
  expect(legacy.workspaceId).toBeUndefined();
});
