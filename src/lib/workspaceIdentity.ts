import type { SessionReference } from "./acp";

type WorkspaceLocation = Pick<SessionReference, "cwd" | "host" | "workspaceId" | "workspaceName" | "environmentId">;

// Keep the existing local key for legacy sessions (and their folded state).
// A path on another computer is never evidence of shared identity.
function locationKey({ host, cwd }: WorkspaceLocation) {
  return host ? JSON.stringify([host, cwd]) : cwd;
}

export function workspaceKey(location: WorkspaceLocation) {
  return location.workspaceId ? `workspace:${location.workspaceId}` : locationKey(location);
}

export function workspaceName({ workspaceName, cwd }: WorkspaceLocation) {
  return (typeof workspaceName === "string" && workspaceName.trim()) || cwd.split(/[\\/]/).filter(Boolean).pop() || cwd;
}

// A tagged session can establish the identity of older history in the same
// physical checkout. Never guess if the path has hosted more than one project.
export function workspaceIndex(rows: WorkspaceLocation[]) {
  const byLocation = new Map<string, WorkspaceLocation | null>();
  for (const row of rows) {
    if (!row.workspaceId) continue;
    const key = locationKey(row);
    const known = byLocation.get(key);
    if (known !== undefined && known?.workspaceId !== row.workspaceId) byLocation.set(key, null);
    else if (!known?.workspaceName) byLocation.set(key, row);
  }
  return (row: SessionReference): SessionReference => {
    if (row.workspaceId) return row;
    const known = byLocation.get(locationKey(row));
    if (!known) return row;
    const { workspaceId, workspaceName, environmentId } = known;
    return { ...row, workspaceId, workspaceName, environmentId };
  };
}

// A new session should start from the original checkout rather than the most
// recently edited isolated environment. Prefer this device when both qualify.
export function preferTemplate(next: WorkspaceLocation, current: WorkspaceLocation, selected: string) {
  if (!!next.environmentId !== !!current.environmentId) return !next.environmentId;
  if (next.host === current.host) return false;
  if (!next.host || !current.host) return !next.host;
  return next.host === selected;
}
