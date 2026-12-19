import { expect, test } from "bun:test";
import { availableCommands, negotiateSession } from "../src/lib/kernel";
import { completionCommands } from "../src/lib/commands";

const harness = { executable: "/bin/agy", args: ["acp"], cwd: "/work" };
const ids = { connectionId: "conn", sessionId: "session" };

test("the view receives supported operations, not protocol metadata", () => {
  const session = negotiateSession(harness, {
    ...ids,
    capabilities: { session: { prompt: { image: {} }, fork: {} } },
  });
  expect(session).not.toHaveProperty("capabilities");
  expect(session.features).toMatchObject({
    image: true, audio: false, steer: false, fork: false, resume: false,
    fileSearch: false, providerCommands: false, terminalResume: false,
  });
  const local = availableCommands(session, false);
  expect(local.map((command) => command.name)).toEqual(["new", "sessions", "close"]);
  const login = { name: "login", description: "Agent-provided login" };
  expect(completionCommands([login], local)).toContain(login);
});

test("non-Kit harnesses get advertised features and dynamic model controls", () => {
  const session = negotiateSession(harness, {
    ...ids,
    capabilities: { session: { resume: {}, fork: {}, list: {}, prompt: { delivery: { steer: {} } } } },
    configOptions: [{ configId: "m", category: "model", type: "select", name: "Model", currentValue: "a" }],
  });
  expect(session.features).toMatchObject({ fork: true, rewind: false, steer: true, editSteer: false, list: true });
  expect(availableCommands(session, true).map((c) => c.name)).toContain("model");
  session.configOptions = [];
  expect(availableCommands(session, false).map((c) => c.name)).not.toContain("model");
});

test("Kit extensions are independent of basic session support", () => {
  const session = negotiateSession({ ...harness, executable: "/bin/kit" }, {
    ...ids, info: { name: "kit", version: "1" },
    capabilities: { session: { resume: {}, fork: {} }, _meta: { "kit/fork/replay": {} } },
  });
  expect(session.features).toMatchObject({ rewind: true, steer: false, saveDefaults: true, terminalResume: true });
});
