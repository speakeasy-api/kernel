import { transport } from "./mesh";

export interface WorkspaceLimits {
  reserve: number;
  days: number;
  upload: number;
  download: number;
}

export interface Workspace {
  id: string;
  name: string;
  path: string;
  state: string;
  ready: boolean;
  paused: boolean;
  bytes: number;
  files: number;
  neededBytes: number;
  replicas: number;
  otherReady?: number;
  limits?: WorkspaceLimits;
}

export type WorkspaceChoice = Pick<Workspace, "id" | "name">;
export interface WorkspaceList { error?: string; workspaces: Workspace[] }

export function listWorkspaces(host: string) {
  return transport(host)<WorkspaceList>("workspace_list");
}

// Never carry an absolute path from one host to another. A missing replica
// is a pending selection, not permission to launch in a different directory.
export function resolveWorkspace(workspaces: Workspace[], selected: WorkspaceChoice | undefined, path: string) {
  return selected ? workspaces.find(w => w.id === selected.id) : workspaces.find(w => w.path === path && path !== "");
}

export function launchDirectory(list: WorkspaceList, selected: WorkspaceChoice, expectedPath: string) {
  const replica = resolveWorkspace(list.workspaces, selected, "");
  if (list.error) throw new Error(list.error);
  if (!replica || replica.path !== expectedPath) throw new Error("Workspace changed. Check the folder and try again.");
  if (replica.paused || !replica.ready) throw new Error(`${replica.name}: ${replica.state}`);
  return replica.path;
}
