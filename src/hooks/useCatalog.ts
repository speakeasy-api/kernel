import { catalogFeatures } from "../lib/kernel";
import { useCallback, useEffect, useState } from "react";
import { invoke } from "../lib/mesh";
import { sessionKey } from "../lib/store";
import { preferTemplate, workspaceIndex, workspaceKey } from "../lib/workspaceIdentity";
import { conversationKey, conversations } from "../lib/branches";
import { readArchive, readSessions, type Harness, type SessionReference } from "../lib/acp";

export type CatalogEntry = SessionReference;

interface ListedSession {
  sessionId: string;
  cwd: string;
  title?: string | null;
  updatedAt?: string | null;
  _meta?: Record<string, unknown> | null;
}

// A workspace may host unrelated agents with overlapping session IDs.
export function catalogKey(harness: Harness) {
  return JSON.stringify([harness.executable, harness.args, harness.cwd]);
}

// Only Kernel's saved references establish membership. The harness also lists
// conversations started by other clients, so use it only to refresh metadata.
export function mergeCatalog(
  references: SessionReference[],
  listed: Record<string, ListedSession[]>,
  archived: ReadonlySet<string>,
): CatalogEntry[] {
  const merged = new Map<string, CatalogEntry>();
  for (const reference of references)
    merged.set(`${catalogKey(reference)}:${reference.sessionId}`, reference);
  for (const [source, sessions] of Object.entries(listed)) {
    for (const session of sessions) {
      const key = `${source}:${session.sessionId}`;
      const known = merged.get(key);
      if (!known) continue;
      if (session._meta?.["dev.kit.subagent"] === true) {
        merged.delete(key);
        continue;
      }
      merged.set(key, {
        ...known,
        title: known.branch ? known.title : session.title?.trim() || known.title,
        savedAt: session.updatedAt ?? known.savedAt,
      });
    }
  }
  // Filter after merging so session/list cannot bring an archived session back.
  return [...merged.values()]
    .filter((session) => !session.draft && session.title?.trim() && !archived.has(sessionKey(session)))
    .sort((a, b) => b.savedAt.localeCompare(a.savedAt));
}

// Never resume an arbitrary untitled conversation as a fresh session. Only
// reuse a blank that Kernel created with the same launch configuration.
export function findDraft(references: SessionReference[], harness: Harness) {
  return references.find((s) =>
    s.draft && s.cwd === harness.cwd && s.executable === harness.executable &&
    JSON.stringify(s.args) === JSON.stringify(harness.args) &&
    JSON.stringify(s.additionalDirectories ?? []) === JSON.stringify(harness.additionalDirectories ?? []),
  );
}

export function useCatalog(references: SessionReference[], archived: Set<string>) {
  const [listed, setListed] = useState<Record<string, ListedSession[]>>({});
  // Depend on launch configurations, not titles or the number of references.
  const sources = [...new Set(references.filter((s) => catalogFeatures(s).list).map(catalogKey))]
    .sort().join("\n");
  const refresh = useCallback(() => {
    for (const source of sources ? sources.split("\n") : []) {
      const [executable, args, cwd] = JSON.parse(source);
      void invoke<ListedSession[]>("acp_list_sessions", { executable, args, cwd })
        .then((sessions) => setListed((previous) => ({ ...previous, [source]: sessions })))
        .catch(() => {});
    }
  }, [sources]);

  useEffect(refresh, [refresh]);

  const sessions = mergeCatalog(references, listed, archived);
  // A workspace still needs its + action when it has no visible conversations.
  const workspaces = new Map<string, SessionReference>();
  for (const session of [...sessions, ...references])
    if (!workspaces.has(session.cwd)) workspaces.set(session.cwd, session);

  return {
    sessions,
    workspaces,
    refresh,
    drop: (session: SessionReference) =>
      setListed((previous) => ({
        ...previous,
        [catalogKey(session)]: (previous[catalogKey(session)] ?? []).filter(
          (s) => s.sessionId !== session.sessionId,
        ),
      })),
  };
}

// Each host has its own session ID namespace. Deduplicate branches and
// apply archives within that namespace before combining workspace rows.
export function combineCatalogs(current: ReturnType<typeof useCatalog>, selected: string, hosts: string[], filter: string | null) {
  const sessions: SessionReference[] = [];
  const templates: SessionReference[] = [];
  for (const host of hosts) {
    if (filter !== null && filter !== host) continue;
    let rows = current.sessions;
    if (host === selected) {
      for (const row of current.workspaces.values()) templates.push({ ...row, host });
    } else {
      const archived = new Set(readArchive(host).map(conversationKey));
      const references = conversations(readSessions(host));
      // The original checkout may only have a blank draft when the first
      // published conversation ran on a different machine.
      for (const row of references) if (row.draft) templates.push({ ...row, host });
      rows = references.filter(s =>
        !s.draft && !!s.title?.trim() && !archived.has(conversationKey(s)));
    }
    for (const row of rows) sessions.push({ ...row, host });
  }
  sessions.sort((a, b) => b.savedAt.localeCompare(a.savedAt));
  const identify = workspaceIndex([...sessions, ...templates]);
  const workspaces = new Map<string, SessionReference>();
  const visible = sessions.map(identify);
  for (const row of [...visible, ...templates.map(identify)]) {
    const key = workspaceKey(row);
    const previous = workspaces.get(key);
    if (!previous || preferTemplate(row, previous, selected)) {
      workspaces.set(key, row);
    }
  }
  return { ...current, sessions: visible, workspaces };
}
