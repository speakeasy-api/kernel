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

export interface WorkspaceSource { host: string; path: string }

// Resolve again on submit: another client or a previous attempt may have
// registered this folder while the session form was open.
export async function prepareWorkspace(source: WorkspaceSource, destination: string, active: () => boolean) {
  if (source.host === destination) return source.path;
  const list = await listWorkspaces(source.host);
  if (!active()) return;
  if (list.error) throw new Error(list.error);
  const existing = resolveWorkspace(list.workspaces, undefined, source.path);
  if (existing?.paused) throw new Error(`${existing.name}: sync is paused on the source machine.`);
  const name = source.path.split(/[\\/]/).filter(Boolean).pop() ?? "";
  const id = existing?.id ?? await transport(source.host)<string>("workspace_add", { path: source.path, name });
  return waitForWorkspace(destination, { id, name }, active);
}

export async function waitForWorkspace(host: string, choice: WorkspaceChoice, active: () => boolean) {
  const deadline = Date.now() + 10 * 60_000;
  while (active()) {
    const list = await listWorkspaces(host);
    if (!active()) return;
    if (list.error) throw new Error(list.error);
    const replica = resolveWorkspace(list.workspaces, choice, "");
    if (replica?.ready || replica?.paused) return launchDirectory(list, choice, replica.path);
    if (replica && !["Syncing", "Waiting for first sync", "Waiting for peer index"].includes(replica.state)) {
      throw new Error(`${choice.name}: ${replica.state}`);
    }
    if (Date.now() >= deadline) throw new Error(`${choice.name} is still syncing. Try again later.`);
    await new Promise(resolve => setTimeout(resolve, 1000));
  }
}
