import { expect, test } from "bun:test";
import { readSessions, saveSession, setArchived, readArchive } from "../src/lib/acp";
import { SessionStore } from "../src/lib/store";
import { scoped, setMachine, transport } from "../src/lib/mesh";

test("catalog, drafts and transport stay bound to their machine and mesh", async () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const browser = Object.getOwnPropertyDescriptor(globalThis, "window");
  const data = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => data.set(key, value),
  }});
  Object.defineProperty(globalThis, "window", { configurable: true, value: {
    __TAURI_INTERNALS__: { invoke: async (command: string, args: object) => ({ command, args }) },
  }});
  try {
    const session = { cwd: "/same", executable: "kit", args: [], sessionId: "same", savedAt: "2026-01-01" };
    setMachine("100.64.0.1", "one");
    const background = transport("100.64.0.1");
    const phone = new SessionStore("100.64.0.1");
    const draft = scoped("draft");
    saveSession(session);
    setArchived(session, true);
    for (const [host, mesh] of [["100.64.0.2", "one"], ["100.64.0.1", "two"], ["", ""]]) {
      setMachine(host, mesh);
      expect(readSessions()).toEqual([]);
      expect(readArchive()).toEqual([]);
      expect(scoped("draft")).not.toBe(draft);
    }
    const change = { scope: "global", enabled: true } as const;
    expect(await phone.setApproval(change)).toEqual({
      command: "mesh_call", args: { host: "100.64.0.1", command: "acp_set_approval", args: change },
    });
    expect(await background("acp_cancel", { connectionId: "a" })).toEqual({
      command: "mesh_call", args: { host: "100.64.0.1", command: "acp_cancel", args: { connectionId: "a" } },
    });
    setMachine("100.64.0.1", "one");
    expect(readSessions()).toEqual([session]);
    expect(readArchive()).toEqual([session]);
  } finally {
    setMachine("");
    for (const [key, original] of [["window", browser], ["localStorage", previous]] as const) {
      if (original) Object.defineProperty(globalThis, key, original);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});

test("existing Mac history seeds the host; equal session IDs stay separate across hosts", async () => {
  const { syncCatalog } = await import("../src/lib/acp");
  const { combineCatalogs } = await import("../src/hooks/useCatalog");
  const storage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const browser = Object.getOwnPropertyDescriptor(globalThis, "window");
  const data = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => data.set(key, value),
  }});
  const mac = "100.64.0.5";
  const mini = "100.64.0.6";
  const local = { executable: "kit", args: [], cwd: "/repo", sessionId: "s", title: "Local", savedAt: "2026-06-01" };
  const other = { ...local, title: "Remote" };
  const renamed = { ...local, title: "Updated offline" };
  let pending: unknown;
  Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: {
    invoke: async (command: string, { host, args }: { host: string; args: { seed: { value: unknown }[]; changes?: Record<string, unknown> } }) => {
      expect(command).toBe("mesh_call");
      if (host === mac) {
        if (args.changes) {
          pending = Object.values(args.changes);
          return [renamed];
        }
        expect(args.seed.map(entry => entry.value)).toEqual([local]);
        return [local];
      }
      expect(host).toBe(mini);
      return [other];
    },
  }}});
  try {
    setMachine("");
    saveSession(local);
    setMachine("", "group", mac);
    await syncCatalog(mac, "", true);
    await syncCatalog(mini, mini, true);
    const current = { sessions: readSessions(), workspaces: new Map(), refresh() {}, drop() {} };
    const all = combineCatalogs(current, "", ["", mini], null);
    expect(all.sessions).toEqual([{ ...local, host: "" }, { ...other, host: mini }]);
    expect(combineCatalogs(current, "", ["", mini], mini).sessions).toEqual([{ ...other, host: mini }]);
    expect(readSessions()).toEqual([local]);
    // The local Mac keeps working without Tailscale. Its next sync must
    // publish edits rather than overwrite them with the old host snapshot.
    setMachine("", "group");
    saveSession(renamed);
    expect(pending).toBeUndefined();
    setMachine("", "group", mac);
    await syncCatalog(mac, "", false);
    expect(pending).toEqual([renamed]);
    expect(readSessions()).toEqual([renamed]);
    expect(readSessions(mini)).toEqual([other]);
  } finally {
    setMachine("");
    for (const [key, original] of [["window", browser], ["localStorage", storage]] as const) {
      if (original) Object.defineProperty(globalThis, key, original);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});

test("desktop archives migrate to the phone and restores survive stale desktop seeds", async () => {
  const { syncCatalog } = await import("../src/lib/acp");
  const storage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const browser = Object.getOwnPropertyDescriptor(globalThis, "window");
  const data = new Map<string, string>();
  const mac = "100.64.0.5";
  const session = { executable: "kit", args: [], cwd: "/repo", sessionId: "s", title: "Thread", savedAt: "2026-06-01" };
  const archives: Record<string, string | null> = {};
  const sessions = new Map<string, typeof session>();
  type Request = {
    seed?: { key: string; value: typeof session }[];
    archiveSeed?: Record<string, string>;
    archiveChanges?: Record<string, string | null>;
  };
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => data.set(key, value),
  }});
  Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: {
    invoke: async (_command: string, { args }: { args: Request }) => {
      for (const item of args.seed ?? []) sessions.set(item.key, item.value);
      for (const [root, id] of Object.entries(args.archiveSeed ?? {})) {
        if (!(root in archives)) archives[root] = id;
      }
      Object.assign(archives, args.archiveChanges);
      return { sessions: [...sessions.values()], archives: { ...archives } };
    },
  }}});
  try {
    setMachine("");
    saveSession(session);
    setArchived(session, true);
    setMachine("", "group", mac);
    await syncCatalog(mac, "", true);
    setMachine(mac, "group");
    await syncCatalog(mac, mac, true);
    expect(readArchive()).toEqual([session]);
    expect(readSessions()).toEqual([session]);
    setArchived(session, false);
    await Bun.sleep(0);
    setMachine("", "group", mac);
    await syncCatalog(mac, "", true);
    expect(readArchive()).toEqual([]);

    setMachine("", "group");
    setArchived(session, true);
    setMachine("", "group", mac);
    await syncCatalog(mac, "", false);
    await syncCatalog(mac, mac, false);
    expect(readArchive(mac)).toEqual([session]);
  } finally {
    setMachine("");
    for (const [key, original] of [["window", browser], ["localStorage", storage]] as const) {
      if (original) Object.defineProperty(globalThis, key, original);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});
