import { providerRetry, type ProviderRetry } from "./providerRetry";
import { scoped, embedded, transport, machine } from "./mesh";
/** Shared session data, normalized at the process boundary before reduction. */
export interface Harness {
  workspaceId?: string;
  workspaceName?: string;
  environmentId?: string;
  /** Saved identity of the Kernel session that spawned this child. */
  parentKey?: string;
  harnessId?: string;
  executable: string;
  args: string[];
  cwd: string;
  additionalDirectories?: string[];
}
export interface AgentCapabilities {
  session?: {
    prompt?: {
      image?: object;
      audio?: object;
      embeddedContext?: object;
      delivery?: { steer?: object | null; queue?: object };
    };
    inject?: {
      modes?: string[];
      steerInStream?: string[];
      pending?: { replace?: boolean };
    };
    list?: object;
    resume?: object;
    subagents?: object;
    fork?: object;
    delete?: object;
  };
  _meta?: Record<string, unknown>;
}
export interface AuthMethod {
  type?: string;
  methodId: string;
  name: string;
  description?: string | null;
}
export interface Connection {
  connectionId: string;
  sessionId: string;
  info?: { name: string; title?: string | null; version: string };
  capabilities?: AgentCapabilities;
  authMethods?: AuthMethod[] | null;
  configOptions?: ConfigOption[] | null;
}
export interface ConfigValue {
  value: string;
  name: string;
  description?: string | null;
}
export interface ConfigGroup {
  groupId: string;
  name: string;
  options: ConfigValue[];
}
export interface ConfigOption {
  configId: string;
  name: string;
  description?: string | null;
  category?: string | null;
  type: string;
  currentValue: string | boolean;
  options?: (ConfigValue | ConfigGroup)[];
}
export interface Cost {
  amount: number;
  currency: string;
}
export interface Usage {
  used?: number;
  size?: number;
  cost?: Cost | null;
  totalTokens?: number;
}
export interface Command {
  name: string;
  description: string;
  input?: { hint?: string } | null;
}
export type PromptBlock =
  | { type: "text"; text: string }
  | { type: "resource_link"; uri: string; name: string }
  | { type: "image"; mimeType: string; data: string; uri?: string }
  | { type: "audio"; mimeType: string; data: string };
export interface Content {
  type: string;
  text?: string;
  path?: string;
  oldText?: string | null;
  newText?: string;
  changes?: { operation?: string; path?: string; oldPath?: string }[];
  patch?: { format?: string; text?: string } | null;
  content?: Content;
  resource?: { uri?: string; text?: string };
  uri?: string;
  name?: string;
  mimeType?: string;
  data?: string;
  terminalId?: string;
}
export interface ToolCall {
  toolCallId: string;
  name?: string | null;
  title?: string | null;
  kind?: string | null;
  status?: string | null;
  locations?: { path: string; line?: number | null }[] | null;
  content?: Content[] | null;
  rawInput?: unknown;
  rawOutput?: unknown;
  _meta?: Record<string, unknown> | null;
  startedAt?: number;
  finishedAt?: number;
}
export type ForceScope = "session" | "harness";
export interface ApprovalRules {
  global: boolean;
  harnesses: string[];
}
export interface ApprovalState extends ApprovalRules {
  session: boolean;
  seen: boolean;
}

export interface PermissionOption {
  optionId: string;
  name: string;
  kind: string;
}
export interface Permission {
  requestId: string;
  sessionId: string;
  title?: string;
  subject?:
    | { type: "tool_call"; toolCall: ToolCall }
    | { type: "command"; command: string; cwd: string }
    | { type: string }
    | null;
  options: PermissionOption[];
}
export interface PlanEntry {
  content: string;
  status: string;
  priority?: string;
}
export type Plan =
  | { type: "items"; planId: string; entries: PlanEntry[] }
  | { type: "file"; planId: string; uri: string }
  | { type: "markdown"; planId: string; content: string }
  | { type: string; planId: string };
export interface Terminal {
  terminalId: string;
  command?: string | null;
  cwd?: string | null;
  output: string;
  exitStatus?: { exitCode?: number | null; signal?: string | null } | null;
}
export type Activity = "idle" | "running" | "requires_action" | "unknown";
export type Role = "user" | "assistant" | "thought";
export type Item =
  | { kind: "message"; id: string; role: Role; content: Content[] }
  | { kind: "tool"; tool: ToolCall }
  | {
      kind: "notice";
      retry?: ProviderRetry;
      id: string;
      severity: string;
      title: string;
      description?: string | null;
    }
  | {
      kind: "compaction";
      id: string;
      status: string;
      summary: Content[];
      error?: string | null;
      startedAt: number;
      finishedAt?: number;
    }
  | { kind: "turn"; id: string; ms: number; background: number; stopReason?: string }
  | { kind: "landed"; id: string; title: string; ms: number; failed: boolean }
  | { kind: "local"; id: string; title: string; text: string; failed?: boolean };
export type SessionUpdate = { sessionUpdate: string } & Record<string, unknown>;
interface ForkCursor {
  before?: string;
  forkable: boolean;
}
export interface SessionState {
  autoApproved: ReadonlySet<string>;
  cursors: Map<string, ForkCursor>;
  items: Item[];
  plans: Plan[];
  terminals: Record<string, Terminal>;
  activity: Activity;
  usage: Usage;
  title: string | null;
  commands: Command[];
  turnStartedAt?: number;
  stopError?: string;
}
export interface ManagementCall {
  requestId: string;
  name: string;
  arguments: Record<string, unknown>;
}
export type AcpEvent = { connectionId: string } & (
  | { kind: "management"; data: ManagementCall }
  | { kind: "update"; data: { sessionId: string; update: SessionUpdate } }
  | { kind: "action-resolved"; data: { requestId: string | null } }
  | { kind: "approval-state"; data: ApprovalState }
  | { kind: "permission-auto"; data: { sessionId: string; title: string; toolCallId?: string | null } }
  | { kind: "permission"; data: Permission }
  | { kind: "elicitation"; data: ElicitationRequest }
  | { kind: "elicitation-complete"; data: { elicitationId?: string } }
  | {
      kind: "turn-state";
      data: { turn_id?: number; active?: boolean; error?: string | null };
    }
  | { kind: "runtime"; data: RuntimeEvent }
  | { kind: "exit" | "error"; data: { message: string } }
);
export interface ElicitationRequest {
  requestId: string;
  sessionId?: string;
  toolCallId?: string | null;
  mode: "form";
  message: string;
  requestedSchema: {
    properties?: Record<string, unknown>;
    required?: string[] | null;
    _meta?: Record<string, unknown> | null;
  };
}
export type RuntimeEvent = { event: string } & Record<string, unknown>;

export function emptySession(): SessionState {
  return {
    autoApproved: new Set(),
    cursors: new Map(),
    items: [],
    plans: [],
    terminals: {},
    activity: "idle",
    usage: {},
    title: null,
    commands: [],
  };
}

function replaceItem(items: Item[], index: number, item: Item) {
  const next = items.slice();
  next[index] = item;
  return next;
}

const messageRoles: Record<string, Role> = {
  user_message: "user",
  user_message_chunk: "user",
  agent_message: "assistant",
  agent_message_chunk: "assistant",
  agent_thought: "thought",
  agent_thought_chunk: "thought",
};

function applyMessage(items: Item[], update: SessionUpdate): Item[] {
  const role = messageRoles[update.sessionUpdate];
  const id = String(update.messageId ?? "");
  const chunk = update.sessionUpdate.endsWith("_chunk");
  let index = -1;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i];
    if (item.kind === "message" && item.id === id && item.role === role) {
      index = i;
      break;
    }
  }
  const existing = index >= 0 ? (items[index] as Extract<Item, { kind: "message" }>) : null;
  let content: Content[];
  if (chunk) {
    const block = update.content as Content;
    const previous = existing?.content ?? [];
    const last = previous[previous.length - 1];
    content =
      block?.type === "text" && last?.type === "text"
        ? [
            ...previous.slice(0, -1),
            { ...last, text: (last.text ?? "") + (block.text ?? "") },
          ]
        : [...previous, block];
  } else if ("content" in update) {
    // An upsert replaces; explicit null clears; omission preserves.
    content = (update.content as Content[] | null) ?? [];
  } else content = existing?.content ?? [];
  const next: Item = { kind: "message", id, role, content };
  return existing ? replaceItem(items, index, next) : [...items, next];
}

function isBackgrounded(tool: ToolCall) {
  const input = tool.rawInput as { background?: unknown } | null | undefined;
  if (input && typeof input === "object" && input.background === true) return true;
  return JSON.stringify(tool.rawOutput ?? tool.content ?? "").includes(
    "is now running in the background",
  );
}

export function toolIsBackgrounded(tool: ToolCall) {
  return isBackgrounded(tool);
}

export function toolIsRunning(tool: ToolCall) {
  return tool.status === "pending" || tool.status === "in_progress" || !tool.status;
}

export function toolParent(tool: ToolCall) {
  const parent = tool._meta?.["kit/parentToolCallId"];
  return typeof parent === "string" ? parent : null;
}

function applyTool(state: SessionState, update: SessionUpdate, now: number): SessionState {
  const { sessionUpdate: _kind, ...patch } = update;
  const id = String(patch.toolCallId ?? "");
  const items = state.items;
  const index = items.findIndex(
    (item) => item.kind === "tool" && item.tool.toolCallId === id,
  );
  const previous = index >= 0 ? (items[index] as Extract<Item, { kind: "tool" }>).tool : null;
  // Omitted fields preserve state; explicit null clears them.
  const merged = { ...(previous ?? { startedAt: now }), ...patch } as ToolCall;
  const wasRunning = previous ? toolIsRunning(previous) : true;
  if (wasRunning && !toolIsRunning(merged)) merged.finishedAt = now;
  const toolItem: Item = { kind: "tool", tool: merged };
  let nextItems = previous ? replaceItem(items, index, toolItem) : [...items, toolItem];
  // A detached program's result landing after its turn ended gets its own marker.
  if (
    previous &&
    wasRunning &&
    !toolIsRunning(merged) &&
    isBackgrounded(merged) &&
    !toolParent(merged) &&
    nextItems.slice(index + 1).some((item) => item.kind === "turn")
  )
    nextItems = [
      ...nextItems,
      {
        kind: "landed",
        id: `landed:${id}`,
        title: merged.title ?? merged.name ?? "Background program",
        ms: now - (merged.startedAt ?? now),
        failed: merged.status === "failed",
      },
    ];
  return { ...state, items: nextItems };
}

function applyToolContent(state: SessionState, update: SessionUpdate, now: number) {
  const id = String(update.toolCallId ?? "");
  const item = state.items.find(
    (entry) => entry.kind === "tool" && entry.tool.toolCallId === id,
  );
  const previous = item?.kind === "tool" ? (item.tool.content ?? []) : [];
  const block = update.content as Content;
  const last = previous[previous.length - 1];
  const appendable =
    block?.type === "content" &&
    block.content?.type === "text" &&
    last?.type === "content" &&
    last.content?.type === "text";
  const content = appendable
    ? [
        ...previous.slice(0, -1),
        {
          ...last,
          content: {
            type: "text",
            text: (last.content?.text ?? "") + (block.content?.text ?? ""),
          },
        },
      ]
    : [...previous, block];
  return applyTool(
    state,
    { sessionUpdate: "tool_call_update", toolCallId: id, content },
    now,
  );
}

function decodeBase64(data: unknown) {
  if (typeof data !== "string") return "";
  try {
    const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
    return new TextDecoder().decode(bytes);
  } catch {
    return "";
  }
}

const maxTerminalOutput = 256 * 1024;

function applyTerminal(state: SessionState, update: SessionUpdate): SessionState {
  const id = String(update.terminalId ?? "");
  const previous = state.terminals[id] ?? { terminalId: id, output: "" };
  const next: Terminal = { ...previous };
  if (update.sessionUpdate === "terminal_output_chunk")
    next.output = previous.output + decodeBase64(update.data);
  else {
    if ("command" in update) next.command = update.command as string | null;
    if ("cwd" in update) next.cwd = update.cwd as string | null;
    if ("exitStatus" in update) next.exitStatus = update.exitStatus as Terminal["exitStatus"];
    if ("output" in update)
      next.output = decodeBase64((update.output as { data?: string } | null)?.data);
  }
  next.output = next.output.slice(-maxTerminalOutput);
  return { ...state, terminals: { ...state.terminals, [id]: next } };
}

function runningBackground(items: Item[]) {
  return items.filter(
    (item) =>
      item.kind === "tool" &&
      toolIsRunning(item.tool) &&
      isBackgrounded(item.tool) &&
      !toolParent(item.tool),
  ).length;
}

function applyState(state: SessionState, update: SessionUpdate, now: number): SessionState {
  const activity = update.state as Activity;
  if (activity !== "idle") {
    return {
      ...state,
      activity: ["running", "requires_action"].includes(activity) ? activity : "unknown",
      turnStartedAt: state.turnStartedAt ?? (activity === "running" ? now : undefined),
    };
  }
  const usage = update.usage as { totalTokens?: number } | null | undefined;
  const failure = update.error as { message?: string; data?: unknown } | null | undefined;
  const stopReason = update.stopReason as string | undefined;
  const wasActive = state.activity !== "idle";
  const started = state.turnStartedAt;
  return {
    ...state,
    activity: "idle",
    turnStartedAt: undefined,
    stopError:
      stopReason === "error"
        ? (failure?.message ?? "The turn ended with an error")
        : undefined,
    usage:
      typeof usage?.totalTokens === "number"
        ? { ...state.usage, totalTokens: usage.totalTokens }
        : state.usage,
    items:
      wasActive && started !== undefined
        ? [
            ...state.items,
            {
              kind: "turn",
              id: `turn:${state.items.length}:${now}`,
              ms: now - started,
              background: runningBackground(state.items),
              stopReason,
            },
          ]
        : state.items,
  };
}

function applyCompaction(state: SessionState, update: SessionUpdate, now: number): SessionState {
  const id = String(update.compactionId ?? "");
  const index = state.items.findIndex((item) => item.kind === "compaction" && item.id === id);
  const previous: Extract<Item, { kind: "compaction" }> =
    index >= 0
      ? (state.items[index] as Extract<Item, { kind: "compaction" }>)
      : { kind: "compaction", id, status: "in_progress", summary: [], startedAt: now };
  const next: Item =
    update.sessionUpdate === "compaction_summary_chunk"
      ? { ...previous, summary: [...previous.summary, update.content as Content] }
      : {
          ...previous,
          status: String(update.status ?? previous.status),
          error: (update.error as string | null | undefined) ?? previous.error,
          summary: (update.summary as Content[] | null | undefined) ?? previous.summary,
          finishedAt: update.status === "in_progress" ? undefined : now,
        };
  return {
    ...state,
    items: index >= 0 ? replaceItem(state.items, index, next) : [...state.items, next],
  };
}

/** Only child transcripts display messages exchanged between sessions. */
export function applyChildUpdate(state: SessionState, update: SessionUpdate, replaying = false): SessionState {
  if (update.sessionUpdate !== "session_message" && update.sessionUpdate !== "session_message_chunk") {
    return applyUpdate(state, update, Date.now(), replaying);
  }

  const id = `directed:${String(update.messageId ?? "")}`;
  const index = state.items.findIndex((item) => item.kind === "local" && item.id === id);
  const previous = index >= 0 ? (state.items[index] as Extract<Item, { kind: "local" }>) : null;
  const text = (block: Content | undefined) => block?.text ?? "[Non-text session content]";
  const body =
    update.sessionUpdate === "session_message_chunk"
      ? (previous?.text ?? "") + text(update.content as Content)
      : "content" in update
        ? ((update.content as Content[] | null) ?? []).map(text).join("")
        : (previous?.text ?? "");
  const sender = update.senderSessionId as string | null | undefined;
  const next: Item = {
    kind: "local",
    id,
    title: previous?.title ?? (sender ? `From ${sender}` : "Session message"),
    text: body,
  };
  return {
    ...state,
    items: previous ? replaceItem(state.items, index, next) : [...state.items, next],
  };
}

/** Folds one `session/update` into a session's state. Unknown variants are ignored. */
export function applyUpdate(
  state: SessionState,
  update: SessionUpdate,
  now = Date.now(),
  replaying = false,
): SessionState {
  switch (update.sessionUpdate) {
    case "cursor_update": {
      const { cursorId, anchor, capabilities } = update as {
        cursorId?: string;
        anchor?: { type: string; position: string; messageId: string } | null;
        capabilities?: { fork?: object } | null;
      };
      if (!cursorId) return state;
      // Cursor updates are patches: omitted fields survive, null revokes them.
      const previous = state.cursors.get(cursorId);
      const before = anchor === undefined ? previous?.before :
        anchor?.type === "user_message" && anchor.position === "before" ? anchor.messageId : undefined;
      const forkable = capabilities === undefined ? previous?.forkable ?? false : !!capabilities?.fork;
      const cursors = new Map(state.cursors);
      cursors.set(cursorId, { before, forkable });
      return { ...state, cursors };
    }
    case "user_message":
    case "user_message_chunk":
    case "agent_message":
    case "agent_message_chunk":
    case "agent_thought":
    case "agent_thought_chunk":
      return { ...state, items: applyMessage(state.items, update) };
    case "tool_call":
    case "tool_call_update":
      return applyTool(state, update, now);
    case "tool_call_content_chunk":
      return applyToolContent(state, update, now);
    case "terminal_update":
    case "terminal_output_chunk":
      return applyTerminal(state, update);
    case "plan_update": {
      const plan = update.plan as Plan;
      const index = state.plans.findIndex((p) => p.planId === plan.planId);
      const plans = state.plans.slice();
      if (index >= 0) plans[index] = plan;
      else plans.push(plan);
      return { ...state, plans };
    }
    case "plan_removed":
      return { ...state, plans: state.plans.filter((p) => p.planId !== update.planId) };
    case "state_update":
      return applyState(state, update, now);
    case "usage_update":
      return {
        ...state,
        usage: {
          ...state.usage,
          used: update.used as number,
          size: update.size as number,
          // Omitted cost keeps the last known total; null clears it.
          cost: "cost" in update ? (update.cost as Cost | null) : state.usage.cost,
        },
      };
    case "session_info_update":
      return "title" in update ? { ...state, title: (update.title as string | null) ?? null } : state;
    case "available_commands_update":
      return { ...state, commands: (update.availableCommands as Command[]) ?? [] };
    case "notice":
      return {
        ...state,
        items: [
          ...state.items,
          {
            kind: "notice",
            retry: providerRetry(update._meta, replaying ? undefined : now),
            id: `notice:${now}:${state.items.length}`,
            severity: String(update.severity ?? "info"),
            title: String(update.title ?? ""),
            description: update.description as string | null | undefined,
          },
        ],
      };
    case "compaction_update":
    case "compaction_summary_chunk":
      return applyCompaction(state, update, now);
    default:
      return state;
  }
}

/**
 * Swaps a prompt's optimistic message for the agent's id. If the agent's own
 * echo already arrived, the optimistic copy is dropped instead.
 */
export function confirmUserMessage(state: SessionState, localId: string, messageId: string) {
  const echoed = state.items.some(
    (item) => item.kind === "message" && item.id === messageId,
  );
  return {
    ...state,
    items: echoed
      ? state.items.filter((item) => !(item.kind === "message" && item.id === localId))
      : state.items.map((item) =>
          item.kind === "message" && item.id === localId ? { ...item, id: messageId } : item,
        ),
  };
}

export function steeringMethod(connection: Connection | null) {
  const session = connection?.capabilities?.session;
  const steer = session?.prompt?.delivery?.steer;
  if (steer && typeof steer === "object" && !Array.isArray(steer)) return "session/prompt";
  const inject = session?.inject;
  if (inject?.modes?.includes("steer") && inject.steerInStream?.includes("finish")) {
    return "session/inject";
  }
  return null;
}

/** Kit's model-switch confirmation, carried in a JSON-RPC error's data. */
export interface ModelSwitchWarning {
  token: number;
  guarded_tokens: string;
  target_window: number;
}

export function parseAgentError(error: unknown) {
  const text = String(error);
  const start = text.indexOf("{");
  if (!text.includes("Agent error:") || start < 0) return null;
  try {
    return JSON.parse(text.slice(start)) as {
      code?: number;
      message?: string;
      data?: unknown;
    };
  } catch {
    return null;
  }
}

/**
 * Whether an agent explicitly said it no longer has this stored session. Any
 * harness may clean up its own history. ACP reserves -32002 for this, but Kit
 * reports an internal error naming the session. Everything else, including
 * locks, timeouts and launch failures, may succeed later and must not match.
 */
export function sessionGone(error: unknown, sessionId: string) {
  const agent = parseAgentError(error);
  if (!agent || !sessionId) return false;
  const data = agent.data && typeof agent.data === "object" ? agent.data as Record<string, unknown> : {};
  if (agent.code === -32002) {
    if (data.sessionId !== undefined) return data.sessionId === sessionId;
    if (typeof agent.message === "string" && /^session not found\.?$/i.test(agent.message.trim()) && agent.data == null) return true;
  }
  const id = `${sessionId.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![\\w-])`;
  const gone = new RegExp([
    `^(?:loop error: )?session ${id} (?:was )?(?:not found|does not exist)`,
    `^(?:session|resource) not found: ${id}`,
    `\\bno conversation found with session id: ${id}`,
  ].join("|"), "i");
  return [agent.message, agent.data, data.message, data.details]
    .some(text => typeof text === "string" && gone.test(text.trim().replace(/["'`]/g, "")));
}

export function modelSwitchWarning(error: unknown): ModelSwitchWarning | null {
  const data = parseAgentError(error)?.data as Record<string, unknown> | null | undefined;
  const warning = data && typeof data === "object" ? data["kit.model_switch"] : null;
  return warning && typeof warning === "object" ? (warning as ModelSwitchWarning) : null;
}

export interface SessionReference extends Harness {
  /** Set only on rows in the combined catalog, never persisted as routing data. */
  host?: string;
  // Only edited turns appear in the path. An omitted turn is its original version.
  branch?: { root: string; path: [turn: number, version: number][] };
  features?: import("./kernel").CatalogFeatures;
  draft?: boolean;
  sessionId: string;
  savedAt: string;
  title?: string;
}
const storageKey = "kernel.acp.sessions.v2";
const legacyStorageKey = "kernel.acp.sessions.v1";
/** v1 references launched Kit without a protocol flag; the sessions themselves carry over. */
function migrateLegacy(host: string): unknown {
  const legacy: unknown = JSON.parse(localStorage.getItem(scoped(legacyStorageKey, host)) ?? "[]");
  if (!Array.isArray(legacy)) return [];
  return legacy.map((s) =>
    s?.executable === "kit" && typeof s.cwd === "string"
      ? { ...s, args: ["acp", "--protocol-version", "2", "--root", s.cwd] }
      : s,
  );
}
const archiveKey = "kernel.acp.archive.v1";

// A non-resumable reference is useful for switching live processes only.
const transient = new Map<string, SessionReference[]>();
export function readSessions(host = machine): SessionReference[] {
  return [...(transient.get(scoped(storageKey, host)) ?? []), ...readReferences(storageKey, host)];
}

export function readArchive(host = machine): SessionReference[] {
  return readReferences(archiveKey, host);
}

const archiveOutboxKey = "kernel.acp.archive-outbox.v1";
function archiveRoot(s: SessionReference) {
  return JSON.stringify([s.cwd, s.executable, s.branch?.root ?? s.sessionId]);
}

export function setArchived(session: SessionReference, archived: boolean, host = machine) {
  const root = archiveRoot(session);
  const sessions = readArchive(host).filter((s) => archiveRoot(s) !== root);
  if (archived) sessions.unshift(session);
  localStorage.setItem(scoped(archiveKey, host), JSON.stringify(sessions));
  const target = host || embedded;
  if (target || localStorage.getItem(scoped(outboxKey, host)) !== null) {
    queueChanges(target, { [root]: archived ? session.sessionId : null }, archiveOutboxKey, host);
  }
  return sessions;
}

function readReferences(key: string, host = machine): SessionReference[] {
  try {
    const stored = localStorage.getItem(scoped(key, host));
    const value: unknown = stored === null && key === storageKey ? migrateLegacy(host) : JSON.parse(stored ?? "[]");
    if (!Array.isArray(value)) return [];
    return value.filter(
      (s): s is SessionReference =>
        s &&
        typeof s === "object" &&
        typeof s.sessionId === "string" &&
        typeof s.executable === "string" &&
        typeof s.cwd === "string" &&
        typeof s.savedAt === "string" &&
        (s.parentKey === undefined || typeof s.parentKey === "string") &&
        (s.draft === undefined || typeof s.draft === "boolean") &&
        (s.branch === undefined || (typeof s.branch?.root === "string" &&
          Array.isArray(s.branch.path) && s.branch.path.every((pair: unknown) =>
            Array.isArray(pair) && pair.length === 2 && pair.every(Number.isSafeInteger)))) &&
        (s.title === undefined || typeof s.title === "string") &&
        Array.isArray(s.args) &&
        s.args.every((arg: unknown) => typeof arg === "string"),
    );
  } catch {
    return [];
  }
}
function writeSessions(sessions: SessionReference[], host = machine) {
  transient.set(scoped(storageKey, host), sessions.filter((s) => s.features?.resume === false));
  const saved = sessions.filter((s) => s.features?.resume !== false);
  const target = host || embedded;
  if (target || localStorage.getItem(scoped(outboxKey, host)) !== null) {
    const before = new Map(readReferences(storageKey, host).map(s => [referenceKey(s), s]));
    const changes: Record<string, SessionReference | null> = {};
    for (const s of saved) {
      const key = referenceKey(s);
      if (JSON.stringify(before.get(key)) !== JSON.stringify(s)) changes[key] = s;
      before.delete(key);
    }
    for (const key of before.keys()) changes[key] = null;
    if (Object.keys(changes).length) queueChanges(target, changes, outboxKey, host);
  }
  localStorage.setItem(scoped(storageKey, host), JSON.stringify(saved));
  return sessions;
}
function sameSession(a: SessionReference, b: SessionReference) {
  return a.sessionId === b.sessionId && a.cwd === b.cwd && a.executable === b.executable;
}
export function saveSession(session: SessionReference, host = machine): SessionReference[] {
  const previous = readSessions(host);
  const existing = previous.find((s) => sameSession(s, session));
  const title = session.title ?? existing?.title;
  const next = { ...session };
  delete next.host;
  if (title) next.title = title;
  if (existing?.parentKey) next.parentKey = existing.parentKey;
  if (existing?.branch) next.branch = existing.branch;
  const remaining = previous.filter((s) => !sameSession(s, session));
  // Keep one local conversation title, including on the unedited root. A
  // branch's agent-generated session title must not rename its siblings.
  if (next.branch) {
    for (const sibling of remaining) {
      if (sibling.cwd !== next.cwd || sibling.executable !== next.executable ||
          (sibling.branch?.root ?? sibling.sessionId) !== next.branch.root) continue;
      sibling.branch ??= { root: next.branch.root, path: [] };
      sibling.title = title;
    }
  }
  // The catalog needs every reference to identify sessions started in Kernel.
  return writeSessions([next, ...remaining], host);
}
export function forgetSession(session: SessionReference, host = machine): SessionReference[] {
  return writeSessions(readSessions(host).filter((s) => !sameSession(s, session)), host);
}

/** Forgets one deleted session. Its other versions stay, archived if they were. */
export function dropSession(session: SessionReference, host = machine) {
  const root = archiveRoot(session);
  const references = forgetSession(session, host);
  let archive = readArchive(host);
  if (archive.some(s => archiveRoot(s) === root)) {
    const sibling = references.find(s => archiveRoot(s) === root);
    archive = setArchived(sibling ?? session, !!sibling, host);
  }
  return { references, archive };
}

function referenceKey(s: SessionReference) {
  return JSON.stringify([s.cwd, s.executable, s.sessionId]);
}

// Scope queued changes to the mesh as well as the host. Polls must not
// replace a local write with an older snapshot while its RPC is in flight.
type Changes = Record<string, SessionReference | null>;
// Only catalog metadata is retryable. Never queue prompts or approvals:
// they may already have run when the transport lost their response.
const outboxKey = "kernel.acp.catalog-outbox.v1";
function queueChanges(target: string, changes: Changes | Record<string, string | null>, storage: string, host: string) {
  const key = scoped(storage, host);
  const pending = JSON.parse(localStorage.getItem(key) ?? "{}");
  localStorage.setItem(key, JSON.stringify({ ...pending, ...changes }));
  if (target) void syncCatalog(target, host, false).catch(() => {});
}

const syncing = new Set<string>();
export async function syncCatalog(target: string, host: string, seed: boolean) {
  const queue = scoped(storageKey, target);
  if (syncing.has(queue)) return;
  syncing.add(queue);
  try {
    const key = scoped(storageKey, host);
    const outbox = scoped(outboxKey, host);
    const snapshot = localStorage.getItem(outbox);
    const changes: Changes | undefined = snapshot && snapshot !== "{}" ? JSON.parse(snapshot) : undefined;
    const archiveOutbox = scoped(archiveOutboxKey, host);
    const archiveSnapshot = localStorage.getItem(archiveOutbox);
    const archiveChanges = archiveSnapshot && archiveSnapshot !== "{}" ? JSON.parse(archiveSnapshot) : undefined;
    const archive = readArchive(host);
    const local = readReferences(storageKey, host);
    // Older clients skipped archived sessions when seeding. Publish both the
    // missing references and their markers without overriding restores.
    const bootstrap = seed || snapshot === null || archiveSnapshot === null;
    const initial = bootstrap ? local.map(value => ({ key: referenceKey(value), value })) : undefined;
    const archiveSeed = bootstrap ? Object.fromEntries(archive.map(s => [archiveRoot(s), s.sessionId])) : undefined;
    type Catalog = { sessions: SessionReference[]; archives: Record<string, string | null> };
    const shared = await transport(target)<Catalog | SessionReference[]>("mesh_catalog", {
      seed: initial, changes, includeArchives: true, archiveSeed, archiveChanges,
    });
    if (queue !== scoped(storageKey, target) || localStorage.getItem(outbox) !== snapshot ||
        localStorage.getItem(archiveOutbox) !== archiveSnapshot || (host === "" && target !== embedded)) return;
    const sessions = Array.isArray(shared) ? shared : shared?.sessions;
    if (!Array.isArray(sessions)) return;
    const merged = new Map(sessions.map(s => [referenceKey(s), s]));
    if (Array.isArray(shared)) {
      // Legacy hosts cannot acknowledge archive edits. Retain them for upgrade.
      if (archiveSnapshot === null) localStorage.setItem(archiveOutbox, "{}");
      const archived = new Set(archive.map(referenceKey));
      for (const item of local) {
        if (archived.has(referenceKey(item))) merged.set(referenceKey(item), item);
      }
    }
    const sorted = [...merged.values()].sort((a,b) => b.savedAt.localeCompare(a.savedAt));
    if (!Array.isArray(shared)) {
      const hidden = new Map<string, SessionReference>();
      for (const session of sorted) {
        const root = archiveRoot(session);
        const id = shared.archives[root];
        if (id != null && (!hidden.has(root) || session.sessionId === id)) hidden.set(root, session);
      }
      const encodedArchive = JSON.stringify([...hidden.values()]);
      const archiveStorage = scoped(archiveKey, host);
      if (localStorage.getItem(archiveStorage) !== encodedArchive) localStorage.setItem(archiveStorage, encodedArchive);
      if (archiveSnapshot !== "{}") localStorage.setItem(archiveOutbox, "{}");
    }
    const encoded = JSON.stringify(sorted);
    if (localStorage.getItem(key) !== encoded) localStorage.setItem(key, encoded);
    if (snapshot !== "{}") localStorage.setItem(outbox, "{}");
    return true;
  } finally {
    syncing.delete(queue);
  }
}
