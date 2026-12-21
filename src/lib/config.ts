import type { ConfigOption, ConfigValue, Connection } from "./acp";

export interface ConfigSection {
  name?: string;
  options: ConfigValue[];
}

export function configSections(option: ConfigOption): ConfigSection[] {
  const sections: ConfigSection[] = [];
  let loose: ConfigValue[] = [];
  for (const entry of option.options ?? []) {
    if ("groupId" in entry) {
      if (loose.length) sections.push({ options: loose });
      loose = [];
      sections.push({ name: entry.name, options: entry.options });
    } else loose.push(entry);
  }
  if (loose.length) sections.push({ options: loose });
  return sections;
}

export function configValueName(option: ConfigOption) {
  for (const section of configSections(option))
    for (const value of section.options)
      if (value.value === option.currentValue) return value.name;
  return String(option.currentValue);
}

const categoryLabels: Record<string, string> = {
  mode: "Mode",
  model: "Model",
  thought_level: "Effort",
};

export function configLabel(option: ConfigOption) {
  return (option.category && categoryLabels[option.category]) ?? option.name;
}

export type Picker = ConfigOption;

export function sessionPickers(connection: Pick<Connection, "configOptions">): Picker[] {
  const order = (picker: Picker) =>
    ["model", "thought_level", "mode"].indexOf(picker.category ?? "") + 1 || 9;
  return (connection.configOptions ?? [])
    .filter((option) => option.type === "select" || option.type === "boolean")
    .sort((a, b) => order(a) - order(b));
}

/** Preferences Kit keeps in `~/.kit/config.toml`, for "save as default". */
export function defaultCommand(picker: Picker, value: string): string[][] | null {
  if (picker.category === "thought_level")
    return value === "default"
      ? [["config", "unset", "reasoning_effort"]]
      : [["config", "set", "reasoning_effort", value]];
  if (picker.category !== "model") return null;
  const split = value.indexOf(":");
  if (split < 0) return [["config", "set", "model", value]];
  return [
    ["config", "set", "provider", value.slice(0, split)],
    ["config", "set", "model", value.slice(split + 1)],
  ];
}

export function formatTokens(count: number) {
  if (count < 1000) return String(count);
  if (count < 1_000_000) return `${(count / 1000).toFixed(count < 10_000 ? 1 : 0)}k`;
  return `${(count / 1_000_000).toFixed(1)}M`;
}

export function formatCost(cost: { amount: number; currency: string }) {
  try {
    return new Intl.NumberFormat(undefined, {
      style: "currency",
      currency: cost.currency,
      maximumFractionDigits: cost.amount < 1 ? 3 : 2,
    }).format(cost.amount);
  } catch {
    return `${cost.amount.toFixed(2)} ${cost.currency}`;
  }
}
