import { catalogFeatures } from "../lib/kernel";
import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { sessionKey } from "../lib/store";
import type { Harness, SessionReference } from "../lib/acp";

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
