import type { ConfigOption, Connection, Harness } from "./acp";
import { configSections, configValueName, sessionPickers } from "./config";
import { scoped } from "./mesh";

export interface SavedOption {
  configId: string;
  name: string;
  category?: string | null;
  type: string;
  value: string | boolean;
  label: string;
}

export interface Profile {
  id: string;
  name: string;
  harness: Pick<Harness, "executable" | "args" | "harnessId">;
  options: SavedOption[];
}

export function captureOptions(connection: Pick<Connection, "configOptions">): SavedOption[] {
  return sessionPickers(connection).map(option => ({
    configId: option.configId,
    name: option.name,
    category: option.category,
    type: option.type,
    value: option.currentValue,
    label: configValueName(option),
  }));
}

export function isModel(option: Pick<SavedOption, "category" | "configId">) {
  return (option.category ?? option.configId) === "model";
}

export function accepts(option: ConfigOption, saved: SavedOption) {
  if (option.configId !== saved.configId || option.type !== saved.type ||
      (option.category ?? null) !== (saved.category ?? null)) return false;
  if (option.type === "boolean") return typeof saved.value === "boolean";
  return option.type === "select" && typeof saved.value === "string" &&
    (option.currentValue === saved.value || configSections(option).some(section =>
      section.options.some(entry => entry.value === saved.value)));
}

function validOptions(value: unknown): value is SavedOption[] {
  return Array.isArray(value) && value.every(o => o && typeof o.configId === "string" &&
    typeof o.name === "string" && typeof o.label === "string" &&
    ((o.type === "select" && typeof o.value === "string") ||
      (o.type === "boolean" && typeof o.value === "boolean")));
}

const profilesKey = "kernel.profiles.v1";

export function readProfiles(host?: string): Profile[] {
  try {
    const data = JSON.parse(localStorage.getItem(scoped(profilesKey, host)) ?? "[]");
    return Array.isArray(data) ? data.filter(p => p && typeof p.id === "string" &&
      typeof p.name === "string" && typeof p.harness?.executable === "string" &&
      Array.isArray(p.harness.args) && p.harness.args.every((a: unknown) => typeof a === "string") &&
      validOptions(p.options)) : [];
  } catch {
    return [];
  }
}

export function writeProfiles(profiles: Profile[], host?: string) {
  localStorage.setItem(scoped(profilesKey, host), JSON.stringify(profiles));
}

// Each session owns its values independently of the originating profile.
export interface SessionSettings {
  options: SavedOption[];
  customized: boolean;
}

export function readSettings(key: string): SessionSettings | undefined {
  try {
    const data = JSON.parse(localStorage.getItem(key) ?? "null");
    if (validOptions(data?.options) && typeof data.customized === "boolean") return data;
  } catch {
    // Missing or unreadable storage must not prevent a connection.
  }
}
