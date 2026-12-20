import { afterEach, beforeEach, expect, test } from "bun:test";
import type { ConfigOption } from "../src/lib/acp";
import { captureOptions, readProfiles, writeProfiles } from "../src/lib/profiles";
import { SessionStore } from "../src/lib/store";

const harness = { executable: "kit", args: [], cwd: "/test" };
const model = (value = "basic"): ConfigOption => ({
  configId: "m", category: "model", name: "Model", type: "select", currentValue: value,
  options: [{ groupId: "provider", options: ["basic", "pro"].map(value => ({ value, name: value })) }],
});
const effort = (value: string, advanced: boolean): ConfigOption => ({
  configId: "effort", category: "thought_level", name: "Effort", type: "select", currentValue: value,
  options: (advanced ? ["low", "high"] : ["low"]).map(value => ({ value, name: value })),
});
const toggle: ConfigOption = { configId: "toggle", name: "Toggle", type: "boolean", currentValue: false };
const options = captureOptions({ connectionId: "c", sessionId: "s", configOptions: [model("pro"), effort("high", true), { ...toggle, currentValue: true }] });
const original = ["window", "localStorage"].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
let calls: string[];
let defaults: ConfigOption[];

beforeEach(() => {
  calls = [];
  defaults = [model(), effort("low", false), toggle];
  const data = new Map<string, string>();
  let configOptions: ConfigOption[];
  async function invoke(_cmd: string, { command, args }: { command: string; args: any }) {
    if (command === "acp_connect") {
      configOptions = defaults;
      return { sessionId: "s", configOptions, capabilities: { session: { resume: {} } } };
    }
    if (command !== "acp_request") return;
    const { configId, value } = args.params;
    calls.push(configId);
    configOptions = configOptions.map(o => {
      if (configId === "m" && o.configId === "effort") return effort("low", value === "pro");
      return o.configId === configId ? { ...o, currentValue: value } : o;
    });
    return { configOptions };
  }
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: { __TAURI_INTERNALS__: { invoke } } },
    localStorage: { configurable: true, value: { getItem: data.get.bind(data), setItem: data.set.bind(data) } },
  });
});

afterEach(() => {
  for (const [key, descriptor] of original) {
    if (descriptor) Object.defineProperty(globalThis, key, descriptor);
    else Reflect.deleteProperty(globalThis, key);
  }
});

test("profile settings survive profile deletion and a store restart; recheck effort after model", async () => {
  writeProfiles([{ id: "p", name: "Review", harness, options }]);
  const store = new SessionStore();
  const { id, connection } = store.open(harness, "new", undefined, readProfiles()[0].options.reverse());
  await connection;
  expect(calls[0]).toBe("m");
  expect(calls).toContain("effort");
  expect(store.hasCustomSettings({ ...harness, sessionId: "s" })).toBe(true);
  await store.setConfigOption(id, "toggle", false);
  writeProfiles([]);
  await store.disconnect(id);
  calls = [];
  const resumed = await new SessionStore().open(harness, "resume", "s").connection;
  expect(calls).toEqual(["m", "effort"]);
  expect(resumed.configOptions?.map(o => o.currentValue)).toEqual(["pro", "high", false]);
});

test("unavailable models require a choice before sending and defer dependent options", async () => {
  const store = new SessionStore();
  const desired = [{ ...options[0], value: "gone" }, ...options.slice(1)];
  const { id, connection } = store.open(harness, "new", undefined, desired);
  await connection;
  expect(calls).toEqual([]);
  await expect(store.prompt(id, [])).rejects.toThrow("settings");
  await store.setConfigOption(id, "m", "pro");
  expect(calls).toEqual(["m", "effort", "toggle"]);
  expect(store.get(id)?.pendingModel).toBeUndefined();
});

test("removed and retyped options produce a warning without sending invalid requests", async () => {
  defaults = [model("pro"), { ...toggle, type: "select", currentValue: "false" }];
  const store = new SessionStore();
  const { id, connection } = store.open(harness, "new", undefined, options);
  await connection;
  expect(calls).toEqual([]);
  expect(store.get(id)?.error).toContain("Effort");
  expect(store.get(id)?.error).toContain("Toggle");
});

test("direct launch uses defaults; idle resume restores confirmed changes only in the same workspace", async () => {
  const store = new SessionStore();
  const { id, connection } = store.open(harness);
  await connection;
  expect(store.hasCustomSettings({ ...harness, sessionId: "s" })).toBe(false);
  await store.setConfigOption(id, "toggle", true);
  await store.disconnect(id);
  calls = [];
  await store.open({ ...harness, cwd: "/other" }, "resume", "s").connection;
  expect(calls).toEqual([]);
  await store.open(harness, "resume", "s").connection;
  expect(calls).toEqual(["toggle"]);
});
