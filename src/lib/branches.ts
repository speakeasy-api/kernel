import type { SessionReference } from "./acp";
import { sessionKey } from "./store";

export function conversationKey(session: SessionReference) {
  return sessionKey({ ...session, sessionId: session.branch?.root ?? session.sessionId });
}

// saveSession puts the last visited version first, including after a restart.
export function conversations(references: SessionReference[]) {
  const seen = new Set<string>();
  return references.filter((session) => {
    const key = conversationKey(session);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

// The catalog is newest first. Activity in a child moves the whole family up.
// A child whose parent is archived or filtered out remains a normal row.
export function sessionFamilies(sessions: SessionReference[]) {
  const parents = new Map<string, SessionReference>();
  for (const session of sessions) {
    if (session.parentKey) continue;
    const host = session.host ?? "";
    parents.set(`${host}:${sessionKey(session)}`, session);
    if (session.branch) parents.set(`${host}:${conversationKey(session)}`, session);
  }
  const families = new Map<SessionReference, SessionReference[]>();
  for (const session of sessions) {
    const parent = session.parentKey && parents.get(`${session.host ?? ""}:${session.parentKey}`);
    const root = parent || session;
    const family = families.get(root) ?? [root];
    if (parent) family.push(session);
    families.set(root, family);
  }
  return [...families.values()];
}

export interface Versions {
  index: number;
  sessions: SessionReference[];
}

// Replayed forks can assign different message IDs. Use user turn positions for
// navigation only; the agent-issued cursor is always authoritative for forking.
export function branchPoints(active: SessionReference, references: SessionReference[]) {
  const key = conversationKey(active);
  let family = references.filter((s) => conversationKey(s) === key)
    .map((session) => ({ session, choices: new Map(session.branch?.path) }));
  const points = new Map<number, Versions>();
  const path = new Map(active.branch?.path);
  const turns = new Set(family.flatMap(({ choices }) => [...choices.keys()]));
  for (const turn of [...turns].sort((a, b) => a - b)) {
    const versions = new Map<number, SessionReference>();
    for (const { session, choices } of family) {
      const version = choices.get(turn) ?? 0;
      // Return to the most recently viewed continuation of each version.
      if (!versions.has(version)) versions.set(version, session);
    }
    const selected = path.get(turn) ?? 0;
    if (versions.size > 1) {
      const order = [...versions.keys()].sort((a, b) => a - b);
      points.set(turn, { index: order.indexOf(selected), sessions: order.map((v) => versions.get(v)!) });
    }
    // Later edits only belong to this continuation.
    family = family.filter(({ choices }) => (choices.get(turn) ?? 0) === selected);
    if (family.length < 2) break;
  }
  return points;
}

export function newBranch(active: SessionReference, turn: number, references: SessionReference[]) {
  const root = active.branch?.root ?? active.sessionId;
  const path = active.branch?.path.filter(([at]) => at < turn) ?? [];
  const key = conversationKey(active);
  let version = 1;
  for (const session of references) {
    if (conversationKey(session) !== key) continue;
    for (const [at, value] of session.branch?.path ?? []) {
      if (at === turn) version = Math.max(version, value + 1);
    }
  }
  path.push([turn, version]);
  return { root, path };
}
