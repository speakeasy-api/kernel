import { expect, test } from "bun:test";
import { checkHarnesses } from "../src/lib/registry";
import { prepareEnvironment, environmentHarness, environmentPrompt, type Environment } from "../src/lib/workspaces";

const env: Environment = {
  workspaceId: "one", workspaceName: "Film", cwd: "/Volumes/Media/Film #2",
  environmentId: "independent", provider: "git",
};

test("launch uses the destination executable, environment and Kit root", () => {
  const choice = checkHarnesses({ kit: "/remote/bin/kit" }).find(c => c.id === "kit")!;
  const harness = environmentHarness(choice, env);
  expect(harness.executable).toBe("/remote/bin/kit");
  expect(harness.args.slice(-2)).toEqual(["--root", env.cwd]);
  expect(harness.cwd).toBe(env.cwd);
  expect(harness.workspaceId).toBe("one");
  expect(harness.environmentId).toBe("independent");
});

test("remote file mentions refer to the independent checkout, never a sibling folder", () => {
  const link = { type: "resource_link" as const, name: "a b", uri: "file:///home/a/Film/a%20b" };
  expect(environmentPrompt([link], "/home/a/Film", env.cwd)).toEqual([
    { ...link, uri: "file:///Volumes/Media/Film%20%232/a%20b" },
  ]);
  expect(() => environmentPrompt([link], "/home/a/Fil", env.cwd)).toThrow();
});

test("a cancelled draft or same-host launch never requests a transfer", async () => {
  const source = { host: "book", path: "/home/a/Film" };
  const controller = new AbortController();
  await expect(prepareEnvironment(source, "book", controller.signal, () => {})).rejects.toThrow();
  controller.abort();
  await expect(prepareEnvironment(source, "mini", controller.signal, () => {})).rejects.toThrow();
});
