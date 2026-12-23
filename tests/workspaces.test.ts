import { expect, test } from "bun:test";
import { prepareWorkspace, waitForWorkspace, launchDirectory, resolveWorkspace, type Workspace } from "../src/lib/workspaces";

const source: Workspace = {
  id: "one", name: "Film", path: "/home/a/Film", state: "Ready", ready: true,
  paused: false, bytes: 1024, files: 2, neededBytes: 0, replicas: 2,
};
const target = { ...source, path: "/Volumes/Media/Film" };
const other = { ...source, id: "two" };

test("replicas follow workspace ID even when names and source paths collide", () => {
  const choice = resolveWorkspace([source], undefined, source.path);
  expect(resolveWorkspace([other, target], choice, source.path)).toBe(target);
  expect(resolveWorkspace([other], choice, source.path)).toBeUndefined();
  expect(launchDirectory({ workspaces: [other, target] }, source, target.path)).toBe(target.path);
});

test("an ordinary folder is not mistaken for a same-named shared workspace", () => {
  expect(resolveWorkspace([source], undefined, "/other/Film")).toBeUndefined();
});

test("recheck replica readiness and path at session launch", () => {
  for (const list of [
    { workspaces: [] },
    { workspaces: [source] },
    { workspaces: [target], error: "Unavailable" },
    { workspaces: [{ ...target, paused: true }] },
    { workspaces: [{ ...target, ready: false, state: "Waiting for first sync" }] },
  ]) expect(() => launchDirectory(list, source, target.path)).toThrow();
});


test("switching back to the original host needs no workspace service", async () => {
  const folder = { host: "book", path: source.path };
  expect(await prepareWorkspace(folder, "book", () => true)).toBe(source.path);
});

test("closing the launch form stops waiting for the remote copy", async () => {
  expect(await waitForWorkspace("mini", source, () => false)).toBeUndefined();
});
