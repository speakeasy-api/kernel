import { invoke as native } from "@tauri-apps/api/core";

export interface MeshStatus {
  mobile: boolean;
  local: string | null;
  hosting: string | null;
  inviting: boolean;
  joined: boolean;
  network?: string;
  known: string[];
  reconnecting: boolean;
  warning?: string | null;
  hosts: Record<string, string[]>;
}

export let machine = "";
export let remote = false;
let network = "";
export let embedded = "";
export function setMachine(host: string, group = "", hosting = "") {
  network = group;
  embedded = hosting;
  machine = host;
  remote = !!host;
}

export function scoped(key: string, host = machine) {
  return host ? `mesh:${network}:${host}:${key}` : key;
}

// Capture the host for long-lived stores: a background turn must never send
// cancellation, permission or cleanup commands to the newly selected host.
export function transport(host: string) {
  return <T>(command: string, args: Record<string, unknown> = {}): Promise<T> =>
    host ? native<T>("mesh_call", { host, command, args }) : native<T>(command, args);
}

export function invoke<T>(command: string, args?: Record<string, unknown>) {
  return transport(machine)<T>(command, args);
}
