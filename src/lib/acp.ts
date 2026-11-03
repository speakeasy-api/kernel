export interface Harness {
  executable: string;
  args: string[];
  cwd: string;
}
export interface Connection {
  connectionId: string;
  sessionId: string;
  agentInfo?: { name: string; title?: string; version: string };
  agentCapabilities?: { loadSession?: boolean };
  modes?: {
    currentModeId: string;
    availableModes: { id: string; name: string; description?: string }[];
  } | null;
  models?: {
    currentModelId: string;
    availableModels: { modelId: string; name: string; description?: string }[];
  } | null;
}
export interface Content {
  type: string;
  text?: string;
  path?: string;
  oldText?: string | null;
  newText?: string;
  content?: Content;
  resource?: { uri?: string; text?: string };
  uri?: string;
  name?: string;
}
export interface ToolCall {
  toolCallId: string;
  title?: string;
  status?: string;
  content?: Content[];
  rawInput?: unknown;
  rawOutput?: unknown;
}
export interface Permission {
  requestId: string;
  sessionId: string;
  toolCall: ToolCall;
  options: { optionId: string; name: string; kind: string }[];
}
export type SessionUpdate =
  | { sessionUpdate: "current_mode_update"; currentModeId: string }
  | {
      sessionUpdate:
        "agent_message_chunk" | "user_message_chunk" | "agent_thought_chunk";
      content: Content;
    }
  | ({ sessionUpdate: "tool_call" | "tool_call_update" } & ToolCall)
  | {
      sessionUpdate: "plan";
      entries: { content: string; status: string; priority: string }[];
    }
  | {
      sessionUpdate: "available_commands_update";
      availableCommands: { name: string; description: string }[];
    };
export type AcpEvent = {
  connectionId: string;
} & (
  | { kind: "update"; data: { sessionId: string; update: SessionUpdate } }
  | { kind: "permission"; data: Permission }
  | { kind: "exit" | "error"; data: { message: string } }
);
export type Item =
  | {
      kind: "message";
      role: "user" | "assistant" | "thought";
      content: Content;
    }
  | { kind: "tool"; tool: ToolCall }
  | {
      kind: "plan";
      entries: { content: string; status: string; priority: string }[];
    };

export function applyUpdate(items: Item[], update: SessionUpdate): Item[] {
  switch (update.sessionUpdate) {
    case "agent_message_chunk":
    case "user_message_chunk":
    case "agent_thought_chunk": {
      const role =
        update.sessionUpdate === "user_message_chunk"
          ? "user"
          : update.sessionUpdate === "agent_thought_chunk"
            ? "thought"
            : "assistant";
      const last = items[items.length - 1];
      if (
        update.content.type === "text" &&
        last?.kind === "message" &&
        last.role === role &&
        last.content.type === "text"
      ) {
        return [
          ...items.slice(0, -1),
          {
            ...last,
            content: {
              type: "text",
              text: (last.content.text ?? "") + (update.content.text ?? ""),
            },
          },
        ];
      }
      return [...items, { kind: "message", role, content: update.content }];
    }
    case "tool_call":
    case "tool_call_update": {
      const index = items.findIndex(
        (item) =>
          item.kind === "tool" && item.tool.toolCallId === update.toolCallId,
      );
      if (index < 0) return [...items, { kind: "tool", tool: update }];
      return items.map((item, i) =>
        i === index && item.kind === "tool"
          ? { kind: "tool", tool: { ...item.tool, ...update } }
          : item,
      );
    }
    case "plan": {
      const withoutPlan = items.filter((item) => item.kind !== "plan");
      return [...withoutPlan, { kind: "plan", entries: update.entries }];
    }
    default:
      return items;
  }
}

export interface SessionReference extends Harness {
  sessionId: string;
  savedAt: string;
}
const storageKey = "kernel.acp.sessions.v1";
export function readSessions(): SessionReference[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(storageKey) ?? "[]");
    if (!Array.isArray(value)) return [];
    return value
      .filter(
        (s): s is SessionReference =>
          s &&
          typeof s === "object" &&
          typeof s.sessionId === "string" &&
          typeof s.executable === "string" &&
          typeof s.cwd === "string" &&
          typeof s.savedAt === "string" &&
          Array.isArray(s.args) &&
          s.args.every((arg: unknown) => typeof arg === "string"),
      )
      .slice(0, 20);
  } catch {
    return [];
  }
}
export function saveSession(session: SessionReference): SessionReference[] {
  const sessions = [
    session,
    ...readSessions().filter(
      (s) =>
        !(
          s.sessionId === session.sessionId &&
          s.cwd === session.cwd &&
          s.executable === session.executable
        ),
    ),
  ].slice(0, 20);
  localStorage.setItem(storageKey, JSON.stringify(sessions));
  return sessions;
}
