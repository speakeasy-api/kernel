import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { SessionReference } from "../lib/acp";

export type CatalogEntry = SessionReference;

interface ListedSession {
  sessionId: string;
  cwd: string;
  title?: string | null;
  updatedAt?: string | null;
  _meta?: Record<string, unknown> | null;
}

/**
 * The sessions the agent itself knows about for each workspace, merged with
 * the ones this client started. Sessions with no title never received a prompt
 * and subagent sessions belong to their parent, so neither is listed.
 */
export function mergeCatalog(
  references: SessionReference[],
  listed: Record<string, ListedSession[]>,
): CatalogEntry[] {
  const merged = new Map<string, CatalogEntry>();
  for (const reference of references)
    merged.set(`${reference.cwd}:${reference.sessionId}`, reference);
  for (const [cwd, sessions] of Object.entries(listed)) {
    const template = references.find((r) => r.cwd === cwd);
    if (!template) continue;
    for (const session of sessions) {
      const key = `${cwd}:${session.sessionId}`;
      const known = merged.get(key);
      if (session._meta?.["dev.kit.subagent"] === true) {
        merged.delete(key);
        continue;
      }
      if (!known && !session.title) continue;
      merged.set(key, {
        ...(known ?? template),
        sessionId: session.sessionId,
        title: session.title ?? known?.title,
        savedAt: session.updatedAt ?? known?.savedAt ?? template.savedAt,
      });
    }
  }
  return [...merged.values()].sort((a, b) => b.savedAt.localeCompare(a.savedAt));
}

export function useCatalog(references: SessionReference[]) {
  const [listed, setListed] = useState<Record<string, ListedSession[]>>({});
  const workspaces = [...new Set(references.map((r) => r.cwd))].join("\n");

  const refresh = useCallback(() => {
    for (const cwd of workspaces ? workspaces.split("\n") : []) {
      const template = references.find((r) => r.cwd === cwd);
      if (!template) continue;
      // One workspace failing must not hide the others; local references remain.
      void invoke<ListedSession[]>("acp_list_sessions", {
        executable: template.executable,
        args: template.args,
        cwd,
      })
        .then((sessions) => setListed((previous) => ({ ...previous, [cwd]: sessions })))
        .catch(() => {});
    }
    // References change on every title update; only new workspaces need a refetch.
  }, [workspaces]);

  useEffect(refresh, [refresh]);

  return {
    sessions: mergeCatalog(references, listed),
    refresh,
    drop: (session: SessionReference) =>
      setListed((previous) => ({
        ...previous,
        [session.cwd]: (previous[session.cwd] ?? []).filter(
          (s) => s.sessionId !== session.sessionId,
        ),
      })),
  };
}
