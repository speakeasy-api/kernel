import { expect, test } from "bun:test";
import { catalogKey, findDraft, mergeCatalog } from "../src/hooks/useCatalog";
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

test("harness listings refresh Kernel sessions without importing other clients' sessions", () => {
  const listed = {
    [catalogKey(session)]: [
      { ...session, title: "Renamed", updatedAt: "2026-02-01" },
      { ...session, sessionId: "external", title: "From the terminal" },
    ],
  };
  expect(mergeCatalog([session], listed, new Set())).toEqual([
    { ...session, title: "Renamed", savedAt: "2026-02-01" },
  ]);
});

test("archive filters both saved and agent-listed sessions after refresh", () => {
  const other = { ...session, cwd: "/two" };
  const listed = { [catalogKey(session)]: [session, { ...session, sessionId: "b" }] };
  const archived = new Set([sessionKey(session), sessionKey({ ...session, sessionId: "b" })]);
  expect(mergeCatalog([session, other], listed, archived)).toEqual([other]);
  archived.delete(sessionKey(session));
  expect(mergeCatalog([session, other], listed, archived)).toEqual([session, other]);
});

test("Kernel retains older sessions and drafts and restores archives without duplicates", () => {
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
    const draft = { ...session, sessionId: "blank", draft: true, title: undefined };
    saveSession(draft);
    for (let i = 0; i < 50; i++) saveSession({ ...session, sessionId: String(i) });
    expect(readSessions()).toContainEqual(session);
    expect(findDraft(readSessions(), session)?.sessionId).toBe("blank");
    saveSession({ ...draft, draft: false, title: "First prompt" });
    expect(findDraft(readSessions(), session)).toBeUndefined();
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

test("only a matching workspace's unprompted Kernel session is reusable", () => {
  const blank = { ...session, draft: true, title: undefined };
  const legacy = { ...session, sessionId: "old", title: undefined };
  const other = { ...blank, cwd: "/two" };
  const refs = [legacy, other, blank];
  expect(findDraft(refs, session)).toBe(blank);
  expect(findDraft(refs, other)).toBe(other);
  expect(findDraft(refs, { ...session, args: ["other"] })).toBeUndefined();
  expect(findDraft(refs, { ...session, executable: "kit" })).toBeUndefined();
  expect(findDraft([legacy], session)).toBeUndefined();
});

test("drafts and old untitled references stay hidden until a prompt gives them a title", () => {
  const blank = { ...session, draft: true, title: undefined };
  const legacy = { ...session, sessionId: "old", title: undefined };
  const listed = { [catalogKey(session)]: [{ ...session, title: "New session" }, legacy] };
  expect(mergeCatalog([blank, legacy], listed, new Set())).toEqual([]);
  const prompted = { ...blank, draft: false, title: "First prompt" };
  expect(mergeCatalog([prompted, legacy], {}, new Set())).toEqual([prompted]);
});

test("two harnesses can list the same ID in the same workspace", () => {
  const other = { ...session, executable: "another", title: "Unrelated" };
  const listed = { [catalogKey(session)]: [{ ...session, title: "Updated" }] };
  expect(mergeCatalog([session, other], listed, new Set())).toEqual([
    { ...session, title: "Updated" }, other,
  ]);
  expect(mergeCatalog([session, other], listed, new Set([sessionKey(other)])))
    .toEqual([{ ...session, title: "Updated" }]);
});
