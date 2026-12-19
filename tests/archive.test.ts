import { expect, test } from "bun:test";
import { mergeCatalog } from "../src/hooks/useCatalog";
import { readArchive, readSessions, saveSession, setArchived } from "../src/lib/acp";
import { sessionKey } from "../src/lib/store";

const session = {
  executable: "agent",
  args: ["acp"],
  cwd: "/one",
  sessionId: "a",
  savedAt: "2026-01-01",
  title: "First",
};

test("archive filters both saved and agent-listed sessions after refresh", () => {
  const other = { ...session, cwd: "/two" };
  const listed = { "/one": [session, { ...session, sessionId: "b" }] };
  const archived = new Set([sessionKey(session), sessionKey({ ...session, sessionId: "b" })]);
  expect(mergeCatalog([session, other], listed, archived)).toEqual([other]);
  archived.delete(sessionKey(session));
  expect(mergeCatalog([session, other], listed, archived)).toEqual([session, other]);
});

test("archive survives recent-session eviction and restores without duplicates", () => {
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
    saveSession(session);
    setArchived(session, true);
    setArchived(session, true);
    expect(readSessions()).toEqual([session]);
    for (let i = 0; i < 50; i++) saveSession({ ...session, sessionId: String(i) });
    expect(readSessions()).not.toContainEqual(session);
    expect(readArchive()).toEqual([session]);
    saveSession(session);
    setArchived(session, false);
    expect(readArchive()).toEqual([]);
    expect(readSessions()[0]).toEqual(session);
  } finally {
    if (previous) Object.defineProperty(globalThis, "localStorage", previous);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
});
