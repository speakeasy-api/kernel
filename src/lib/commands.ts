import type { Command } from "./acp";

/** Commands the client handles itself; agent commands stay ordinary prompts. */
export const localCommands: Command[] = [
  { name: "new", description: "Start a new session" },
  { name: "resume", description: "Resume a session by ID", input: { hint: "Session ID" } },
  { name: "sessions", description: "Browse saved sessions" },
  { name: "close", description: "Close the current session" },
  { name: "model", description: "Choose a model" },
  { name: "effort", description: "Set the reasoning effort", input: { hint: "default, low, medium, or high" } },
  { name: "agents", description: "Show the agent roster" },
  { name: "usage", description: "Show provider usage and quota", input: { hint: "Optional provider" } },
  { name: "login", description: "Sign in to a provider", input: { hint: "openai, openrouter, speakeasy, typesafe, or anthropic" } },
];

export type LocalCommand =
  | { name: "new"; prompt?: string }
  | { name: "resume"; sessionId?: string }
  | { name: "sessions" | "close" | "model" | "agents" }
  | { name: "effort"; value?: string }
  | { name: "usage"; provider?: string }
  | { name: "login"; provider?: string };

/** The exact-token rule the TUI uses: a near miss remains an ordinary prompt. */
export function parseLocalCommand(input: string): LocalCommand | null {
  const match = /^\/(\S+)(?:\s+([\s\S]*))?$/.exec(input.trim());
  if (!match) return null;
  const rest = match[2]?.trim() || undefined;
  switch (match[1]) {
    case "new":
      return { name: "new", prompt: rest };
    case "resume":
      return { name: "resume", sessionId: rest };
    case "sessions":
    case "close":
    case "model":
      return { name: match[1] };
    case "agents":
      return rest ? null : { name: "agents" };
    case "effort":
      return { name: "effort", value: rest };
    case "usage":
      return { name: "usage", provider: rest };
    case "login":
      return { name: "login", provider: rest };
    default:
      return null;
  }
}

/** Local commands win when an agent advertises the same name. */
export function completionCommands(agent: Command[], enabled = localCommands) {
  const local = new Set(enabled.map((command) => command.name));
  return [...enabled, ...agent.filter((command) => !local.has(command.name))];
}
