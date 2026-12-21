import type { ConfigOption, Connection, Harness } from "./acp";
import { sessionPickers } from "./config";
import { scoped } from "./mesh";

// Config catalogs arrive with the handshake. Cache only the menu, never a
// session's current settings, capabilities, or identity.
const maxSize = 256_000;

function key(harness: Harness) {
  return JSON.stringify([harness.harnessId, harness.executable, harness.args,
    harness.cwd, harness.additionalDirectories ?? []]);
}

function validValue(value: unknown): boolean {
  if (!value || typeof value !== "object") return false;
  return "value" in value && typeof value.value === "string" &&
    "name" in value && typeof value.name === "string" && !("groupId" in value) &&
    (!("description" in value) || value.description == null || typeof value.description === "string");
}

function validPicker(option: ConfigOption) {
  return option?.type === "select" && typeof option.configId === "string" &&
    typeof option.name === "string" && option.currentValue === "" &&
    (option.category == null || typeof option.category === "string") &&
    (option.description == null || typeof option.description === "string") &&
    Array.isArray(option.options) && option.options.every(entry =>
      entry && typeof entry === "object" && ("groupId" in entry
        ? (entry.name == null || typeof entry.name === "string") && Array.isArray(entry.options) && entry.options.every(validValue)
        : validValue(entry)));
}

export class PickerCache {
  private readonly storageKey: string;
  private readonly entries = new Map<string, string>();

  constructor(host: string) {
    this.storageKey = scoped("kernel.pickers.v1", host);
    try {
      const rows = JSON.parse(localStorage.getItem(this.storageKey) ?? "[]");
      for (const [id, data] of rows)
        if (typeof id === "string" && typeof data === "string") this.entries.set(id, data);
    } catch { /* Storage is optional. */ }
  }

  read(harness: Harness): ConfigOption[] {
    const data = this.entries.get(key(harness));
    if (data) {
      try {
        const options = JSON.parse(data);
        if (Array.isArray(options) && options.every(validPicker)) return options;
      } catch { /* Treat damaged entries as cold starts. */ }
    }
    return [];
  }

  update(harness: Harness, connection: Connection) {
    const id = key(harness);
    const options = sessionPickers(connection)
      .filter(option => option.type === "select" && option.options?.length)
      .map(option => ({ ...option, currentValue: "" }));
    const data = options.length ? JSON.stringify(options) : undefined;
    if (this.entries.get(id) === data) return;
    this.entries.delete(id);
    if (data) this.entries.set(id, data);
    // Leave room for drafts and session settings even with large model lists.
    let size = 0;
    for (const [name, value] of [...this.entries].reverse()) {
      const length = name.length + value.length;
      if (size + length > maxSize) this.entries.delete(name);
      else size += length;
    }
    try {
      localStorage.setItem(this.storageKey, JSON.stringify([...this.entries]));
    } catch { /* Keep the in-memory cache. */ }
  }
}
