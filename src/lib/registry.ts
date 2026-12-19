import type { Harness } from "./acp";

interface Preset {
  id: string;
  name: string;
  /** First executable found wins. Never run an agent just to list it. */
  binaries: string[];
  args: string[];
  requires?: string;
  adapterPackage?: string;
}

export const defaultHarnesses = ["kit", "claude", "codex", "antigravity"];

const presets: Preset[] = [
  { id: "kit", name: "Kit", binaries: ["kit"], args: ["acp", "--protocol-version", "2"] },
  {
    id: "claude", name: "Claude Code", requires: "claude",
    binaries: ["claude-agent-acp"], args: [], adapterPackage: "@agentclientprotocol/claude-agent-acp",
  },
  {
    id: "codex", name: "Codex", requires: "codex",
    binaries: ["codex-acp"], args: [], adapterPackage: "@agentclientprotocol/codex-acp",
  },
  { id: "antigravity", name: "Antigravity", binaries: ["agy", "antigravity"], args: ["acp", "--process-per-session"] },
  { id: "amp", name: "Amp", requires: "amp", binaries: ["amp-acp"], args: [] },
  { id: "auggie", name: "Augment Code", binaries: ["auggie"], args: ["--acp"] },
  { id: "cline", name: "Cline", binaries: ["cline"], args: ["--acp"] },
  { id: "codebuddy", name: "CodeBuddy", binaries: ["codebuddy", "cbc"], args: ["--acp"] },
  { id: "cursor", name: "Cursor CLI", binaries: ["cursor-agent"], args: ["acp"] },
  { id: "deepagents", name: "Deep Agents", binaries: ["deepagents-acp"], args: [] },
  { id: "devin", name: "Devin", binaries: ["devin"], args: ["acp"] },
  { id: "droid", name: "Factory Droid", binaries: ["droid"], args: ["exec", "--output-format", "acp-daemon"] },
  { id: "gemini", name: "Gemini CLI", binaries: ["gemini"], args: ["--acp"] },
  { id: "copilot", name: "GitHub Copilot CLI", binaries: ["copilot"], args: ["--acp"] },
  { id: "duo", name: "GitLab Duo", binaries: ["duo"], args: ["acp"] },
  { id: "goose", name: "Goose", binaries: ["goose"], args: ["acp"] },
  { id: "grok", name: "Grok Build", binaries: ["grok"], args: ["agent", "stdio"] },
  { id: "bob", name: "IBM Bob", binaries: ["bob"], args: ["acp"] },
  { id: "junie", name: "JetBrains Junie", binaries: ["junie"], args: ["--acp=true"] },
  { id: "kilo", name: "Kilo Code", binaries: ["kilo"], args: ["acp"] },
  { id: "kimi", name: "Kimi Code", binaries: ["kimi"], args: ["acp"] },
  { id: "kiro", name: "Kiro CLI", binaries: ["kiro-cli"], args: ["acp"] },
  { id: "minimax", name: "MiniMax Code", binaries: ["code-acp"], args: ["acp"] },
  { id: "vibe", name: "Mistral Vibe", binaries: ["vibe-acp"], args: [] },
  { id: "opencode", name: "OpenCode", binaries: ["opencode"], args: ["acp"] },
  { id: "pi", name: "Pi", requires: "pi", binaries: ["pi-acp"], args: [], adapterPackage: "pi-acp" },
  { id: "qoder", name: "Qoder", binaries: ["qodercli", "qoder"], args: ["--acp"] },
  { id: "qwen", name: "Qwen Code", binaries: ["qwen"], args: ["--acp"] },
  { id: "stakpak", name: "Stakpak", binaries: ["stakpak"], args: ["acp"] },
];

export const harnessBinaries = presets.flatMap(({ binaries, requires }) =>
  requires ? [...binaries, requires] : binaries,
);

export function checkHarnesses(paths: Record<string, string>) {
  return presets.map(({ id, name, binaries, args, requires, adapterPackage }) => {
    const binary = binaries.find((key) => paths[key]);
    const missing: string[] = [];
    if (requires && !paths[requires]) missing.push(requires);
    if (!binary) missing.push(binaries.join(" or "));
    return {
      id,
      name,
      executable: binary && !missing.length ? paths[binary] : null,
      args,
      command: [binary ?? binaries[0], ...args].join(" "),
      requirement: missing.length ? `Requires ${missing.join(" and ")} on PATH` : null,
      install: !binary && adapterPackage ? `npm install -g ${adapterPackage}` : null,
    };
  }).sort((a, b) => Number(!!b.executable) - Number(!!a.executable));
}

export type HarnessChoice = ReturnType<typeof checkHarnesses>[number];

export function launchPreset(choice: HarnessChoice, cwd: string): Harness {
  if (!choice.executable) throw new Error(choice.requirement ?? "Harness unavailable");
  return {
    harnessId: choice.id,
    executable: choice.executable,
    args: choice.id === "kit" ? [...choice.args, "--root", cwd] : choice.args,
    cwd,
  };
}

function findPreset(harness: Harness): Preset | undefined {
  const file = harness.executable.split(/[\\/]/).pop() || harness.executable;
  const binary = file.replace(/\.(exe|cmd|bat)$/i, "");
  return presets.find((p) => p.id === harness.harnessId)
    ?? presets.find((p) => p.binaries.includes(binary));
}

/** Resolves a Harness or raw harness label/binary to its registered preset ID. */
export function harnessId(harness: Harness | string | null | undefined): string | null {
  if (!harness) return null;
  if (typeof harness !== "string") return findPreset(harness)?.id ?? null;
  const key = harness.trim().toLowerCase().replace(/\.(exe|cmd|bat)$/i, "");
  if (!key) return null;
  const preset = presets.find(
    (p) => p.id === key || p.requires === key || p.binaries.includes(key) || p.name.toLowerCase() === key,
  );
  return preset?.id ?? null;
}

/** Old references and custom commands may not have an ID. */
export function harnessName(harness: Harness): string {
  const file = harness.executable.split(/[\\/]/).pop() || harness.executable;
  return findPreset(harness)?.name ?? file;
}
