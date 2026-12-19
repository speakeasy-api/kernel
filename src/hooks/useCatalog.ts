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

/**
 * The sessions the agent itself knows about for each workspace, merged with
 * the ones this client started. Sessions with no title never received a prompt
 * and subagent sessions belong to their parent, so neither is listed.
 */
export function mergeCatalog(
  references: SessionReference[],
  listed: Record<string, ListedSession[]>,
  archived: ReadonlySet<string>,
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
        draft: known?.draft,
        sessionId: session.sessionId,
        title: session.title?.trim() || known?.title,
        savedAt: session.updatedAt ?? known?.savedAt ?? template.savedAt,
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
  const workspacePaths = [...new Set(references.map((r) => r.cwd))].join("\n");

  const refresh = useCallback(() => {
    for (const cwd of workspacePaths ? workspacePaths.split("\n") : []) {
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
  }, [workspacePaths]);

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
        [session.cwd]: (previous[session.cwd] ?? []).filter(
          (s) => s.sessionId !== session.sessionId,
        ),
      })),
  };
}
