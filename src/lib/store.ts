import { PickerCache } from "./pickerCache";
import type { Picker } from "./config";
import { negotiateSession, type KernelSession } from "./kernel";
import { accepts, captureOptions, isModel, readSettings, type SavedOption } from "./profiles";
import { scoped, transport } from "./mesh";
import { listen } from "@tauri-apps/api/event";
import {
  readSessions,
  applyChildUpdate,
  applyUpdate,
  confirmUserMessage,
  emptySession,
  modelSwitchWarning,
  parseAgentError,
  steeringMethod,
  toolIsBackgrounded,
  toolIsRunning,
  toolParent,
  type AcpEvent,
  type ApprovalRules,
  type ApprovalState,
  type ForceScope,
  type Connection,
  type ElicitationRequest,
  type Harness,
  type Item,
  type ManagementCall,
  type ModelSwitchWarning,
  type Permission,
  type PromptBlock,
  type SessionState,
} from "./acp";
import {
  applyChildState,
  applyRuntimeEvent,
  applySubagentUpdate,
  type Agent,
  type Agents,
} from "./agents";

export type Attach = "new" | "resume" | "fork" | { rewind: string };

export interface PendingSteer {
  sending?: boolean;
  id: string;
  text: string;
  /** Present only until the client hands this message to the harness. */
  blocks?: PromptBlock[];
  /** Modern Kit acknowledges insertion, not admission. Withdraw by request id until then. */
  native?: { blocks: PromptBlock[]; withdrawn: Promise<boolean>; withdrawing: boolean };
  editable: boolean;
  removable: boolean;
}

export interface ModelSwitch {
  configId: string;
  value: string;
  warning: ModelSwitchWarning;
}

/** One live session: an agent process and everything it has reported. */
export interface Live {
  id: string;
  harness: Harness;
  management?: "manager" | "child";
  /** Known up front for a resume; otherwise set once the agent answers. */
  sessionId?: string;
  lifecycle: "connecting" | "connected" | "closing";
  connection: KernelSession | null;
  root: SessionState;
  children: Record<string, SessionState>;
  agents: Agents;
  approvals?: ApprovalState;
  permissions: Permission[];
  elicitations: ElicitationRequest[];
  steers: PendingSteer[];
  modelSwitch: ModelSwitch | null;
  storage: { pending: boolean; exhausted: boolean };
  compacting: boolean;
  changing: boolean;
  restoring?: boolean;
  launchPickers?: Picker[];
  pendingModel?: { model: SavedOption; remaining: SavedOption[] };
  /** A customized draft cannot stand in for a fresh launch with defaults. */
  customized?: boolean;
  historyTruncated?: boolean;
  legacyHost?: boolean;
  error: string;
  /** Last time it was looked at or did something; the oldest idle ones hibernate. */
  touchedAt: number;
}

export type RowState = "attention" | "working" | "unread" | "ready" | "idle";

/** Something a session did that its owner may want to hear about. */
export interface Attention {
  kind: "done" | "failed" | "permission" | "question" | "exit";
  live: Live;
  text: string;
}

interface Extras {
  managed?: { messageId?: string; resolve: (text: string) => void; reject: (error: Error) => void };
  archiveAfterTurn?: boolean;
  steering?: ReturnType<typeof steeringMethod>;
  heldSteer?: string;
  stopping?: "sending" | "waiting";
  backlog: AcpEvent[];
  rewind?: { remaining: number; finish: (error?: Error) => void };
  fileSearch: boolean | null;
  localIds: number;
}

// Idle sessions beyond this many give their process back; opening one resumes it.
export const maxIdleLive = 12;
const hibernateEvery = 30_000;
const legacyIdleGrace = 60_000;

export function sessionKey(session: { executable: string; cwd: string; sessionId: string }) {
  return `${session.executable}\n${session.cwd}\n${session.sessionId}`;
}

export function activeApproval(live?: Live): ForceScope | "global" | undefined {
  if (!live?.approvals) return;
  const { approvals, harness } = live;
  const key = JSON.stringify([harness.executable, harness.args]);
  const saved = approvals.harnesses.includes(key);
  // Saved rules are visible before the first tool call after reconnecting.
  if (approvals.global && (approvals.seen || saved || approvals.session)) return "global";
  if (saved) return "harness";
  if (approvals.session) return "session";
}

function liveKey(live: Live) {
  const sessionId = live.connection?.sessionId ?? live.sessionId;
  return sessionId ? sessionKey({ ...live.harness, sessionId }) : null;
}

function hasForegroundTool(root: SessionState) {
  for (let i = root.items.length - 1; i >= 0; i--) {
    const item = root.items[i];
    if (item.kind === "turn") break;
    if (item.kind === "tool" && toolIsRunning(item.tool) && !toolIsBackgrounded(item.tool)) return true;
  }
  return false;
}

function isWorking(live: Live) {
  return (
    live.lifecycle === "connecting" ||
    live.compacting ||
    live.root.activity === "running" ||
    live.root.activity === "requires_action"
  );
}

export function liveState(live: Live): RowState {
  if (live.permissions.length || live.elicitations.length) return "attention";
  return isWorking(live) ? "working" : "ready";
}

// A completed error prevents unattended reuse, but is not work to cancel.
function activityBlocker(live: Live): string | undefined {
  if (live.lifecycle !== "connected") return `Session is ${live.lifecycle}.`;
  if (live.permissions.length) return "Session is waiting for permission.";
  if (live.elicitations.length || live.root.activity === "requires_action") return "Session is waiting for user input.";
  if (live.compacting) return "Session is compacting its context.";
  if (live.root.activity === "running") return "Session is busy running a turn.";
  if (live.steers.length) return "Session has queued messages.";
  if (live.pendingModel) return `Session needs a replacement for model ${live.pendingModel.model.label}.`;
  if (live.modelSwitch) return "Session is waiting for confirmation of a model change.";
  if (live.changing || live.restoring) return "Session settings are being applied.";
  if (Object.values(live.agents).some(a => a.status === "working" || a.status === "starting"))
    return "Session has active subagents.";
  if (live.root.items.some(item => item.kind === "tool" && toolIsRunning(item.tool) &&
    toolIsBackgrounded(item.tool) && !toolParent(item.tool))) return "Session has an active background tool.";
}

export function isDormant(live: Live) {
  return !live.error && !activityBlocker(live);
}

/** Keep a warm pool on the current host only. Older hosts retire when drained. */
export function hibernationCandidates(lives: Live[], viewed: string | null, keep = maxIdleLive, now = Date.now()) {
  const current: Live[] = [];
  const draining: Live[] = [];
  const busyFamilies = new Set<string>();
  const family = (live: Live) => live.harness.parentKey ?? liveKey(live) ?? live.id;
  for (const live of lives) {
    if (activityBlocker(live) || live.root.activity !== "idle") {
      // An idle parent may still need to receive a child's question or final DM.
      busyFamilies.add(family(live));
      continue;
    }
    if (live.id === viewed || !live.connection?.features.resume || live.error ||
        live.storage.pending || live.storage.exhausted) continue;
    if (!live.legacyHost) current.push(live);
    else if (now - live.touchedAt >= legacyIdleGrace) draining.push(live);
  }
  const overflow = current.sort((a, b) => b.touchedAt - a.touchedAt).slice(keep);
  return [...overflow, ...draining].filter(live => !busyFamilies.has(family(live)));
}

function isDelivered(state: SessionState, id: string) {
  return state.items.some((item) => item.kind === "message" && item.id === id);
}

function lastReply(state: SessionState) {
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i];
    if (item.kind === "message" && item.role === "assistant") {
      const text = item.content.find((c) => c.type === "text")?.text?.trim() ?? "";
      return text.length > 140 ? `${text.slice(0, 139).trimEnd()}…` : text;
    }
    if (item.kind === "message" && item.role === "user") break;
  }
  return "";
}

export function missingSession(error: unknown) {
  const agent = parseAgentError(error);
  return agent?.code === -32002 && typeof agent.message === "string" && /^session not found/i.test(agent.message);
}

function permissionText(permission: Permission) {
  const subject = permission.subject as { type?: string; command?: string } | null | undefined;
  return (subject?.type === "command" && subject.command) || permission.title || "Requested action";
}

/**
 * Every live session at once. Events from all of them arrive in batches; each
 * is folded into its own record, and React is told at most once per frame, so
 * sessions nobody is looking at cost a reducer call and no rendering.
 */
export class SessionStore {
  private readonly invoke;
  private readonly events: string;
  private readonly settingsPrefix: string;
  private readonly pickerCache: PickerCache;
  constructor(host = "") {
    this.pickerCache = new PickerCache(host);
    this.settingsPrefix = scoped("kernel.session-options.v1:", host);
    const call = transport(host);
    this.invoke = host ? call : <T>(command: string, args: Record<string, unknown> = {}) =>
      call<T>("local_session", { command, args });
    this.events = host ? `mesh-events-${host.replace(/\./g, "-")}` : "acp-events";
  }
  ready = false;
  /** Bumps when any session's sidebar state changes. */
  summaryVersion = 0;
  viewed: string | null = null;
  onAttention?: (attention: Attention) => void;
  managementEnabled = false;
  onManagement?: (id: string, call: ManagementCall) => void;
  onChildQuestion?: (id: string, request: ElicitationRequest) => boolean;
  onIdleArchive?: (id: string) => void;
  private lives = new Map<string, Live>();
  private extras = new Map<string, Extras>();
  private unread = new Set<string>();
  private listeners = new Set<() => void>();
  private scheduled = false;
  private summaryCache: { version: number; value: Map<string, RowState> } | null = null;

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  /** Attaches to the backend's event stream; returns the detach function. */
  start() {
    let disposed = false;
    const unsubscribe = listen<AcpEvent[]>(this.events, ({ payload }) => {
      if (disposed) return;
      for (const event of payload) this.receive(event);
    });
    unsubscribe
      .then(async (unlisten) => {
        if (!disposed && this.events === "acp-events") {
          try {
            await this.reattach();
          } catch (error) {
            console.error("Could not restore local sessions", error);
          }
        }
        if (disposed) unlisten();
        else {
          this.ready = true;
          this.schedule();
        }
      })
      .catch(() => {});
    const timer = setInterval(() => this.hibernate(), hibernateEvery);
    return () => {
      disposed = true;
      clearInterval(timer);
      void unsubscribe.then((unlisten) => unlisten()).catch(() => {});
    };
  }

  /** Subscribe after installing the listener so updates during replay enter the backlog. */
  async reattach() {
    const running = await this.invoke<(Harness & { sessionId: string })[]>("acp_running");
    const saved = readSessions("");
    // Each replay can include megabytes of media. Consume one at a time.
    for (const session of running) {
      if (this.find(session)) continue;
      const reference = saved.find(s => sessionKey(s) === sessionKey(session));
      const harness = { ...session, harnessId: reference?.harnessId, parentKey: reference?.parentKey };
      // A process can exit between discovery and subscription. Never launch
      // a replacement (or send a second prompt) during automatic recovery.
      await this.open(harness, "resume", session.sessionId, undefined, true).connection.catch(() => {});
    }
  }

  get(id: string) {
    return this.lives.get(id);
  }

  all() {
    return [...this.lives.values()];
  }

  find(session: { executable: string; cwd: string; sessionId: string }) {
    const key = sessionKey(session);
    for (const live of this.lives.values())
      if (live.lifecycle !== "closing" && liveKey(live) === key) return live;
    return undefined;
  }

  /** Sidebar state for every session that is live or has unseen results. */
  summaries() {
    if (this.summaryCache?.version !== this.summaryVersion) {
      const value = new Map<string, RowState>();
      for (const key of this.unread) value.set(key, "unread");
      for (const live of this.lives.values()) {
        const key = liveKey(live);
        if (!key || live.lifecycle === "closing") continue;
        const state = liveState(live);
        value.set(key, state === "ready" && this.unread.has(key) ? "unread" : state);
      }
      this.summaryCache = { version: this.summaryVersion, value };
    }
    return this.summaryCache.value;
  }

  /** Marks which session is on screen; looking at one clears its unread mark. */
  view(id: string | null) {
    this.viewed = id;
    const live = id ? this.lives.get(id) : undefined;
    if (!live) return;
    this.patch(live.id, (previous) => ({ ...previous, touchedAt: Date.now() }));
    this.seen(live);
  }

  private seen(live: Live) {
    const key = liveKey(live);
    if (key && this.unread.delete(key)) {
      this.summaryVersion++;
      this.schedule();
    }
  }

  private schedule() {
    if (this.scheduled) return;
    this.scheduled = true;
    // A timer, not an animation frame: hidden windows still need their state.
    setTimeout(() => {
      this.scheduled = false;
      for (const listener of [...this.listeners]) listener();
    }, 16);
  }

  private patch(id: string, update: (live: Live) => Live) {
    const live = this.lives.get(id);
    if (!live) return;
    const next = update(live);
    if (next === live) return;
    if (next.connection && (!live.connection || next.connection.configOptions !== live.connection.configOptions)) {
      this.pickerCache.update(next.harness, next.connection);
    }
    this.lives.set(id, next);
    if (liveState(next) !== liveState(live) || liveKey(next) !== liveKey(live)) this.summaryVersion++;
    this.schedule();
  }

  private patchRoot(id: string, update: (root: SessionState) => SessionState) {
    this.patch(id, (live) => ({ ...live, root: update(live.root) }));
  }

  private drop(id: string) {
    if (!this.lives.delete(id)) return;
    this.failTurn(id, "Session disconnected.");
    this.extras.get(id)?.rewind?.finish(new Error("Session disconnected during rewind."));
    this.extras.delete(id);
    this.summaryVersion++;
    this.schedule();
  }

  private attend(kind: Attention["kind"], id: string, text: string) {
    const live = this.lives.get(id);
    if (!live) return;
    const key = liveKey(live);
    if (key && this.viewed !== id && kind !== "exit" && !this.unread.has(key)) {
      this.unread.add(key);
      this.summaryVersion++;
      this.schedule();
    }
    this.onAttention?.({ kind, live, text });
  }

  private receive(event: AcpEvent) {
    const live = this.lives.get(event.connectionId);
    const extras = this.extras.get(event.connectionId);
    if (!live || !extras) return;
    // Until the agent answers, the session these updates belong to is unknown.
    if (live.lifecycle === "connecting") {
      extras.backlog.push(event);
      const rewind = extras.rewind;
      if (rewind && event.kind === "update" && --rewind.remaining === 0) rewind.finish();
      if (event.kind === "exit") rewind?.finish(new Error(event.data.message));
      return;
    }
    this.apply(live.id, event, false);
    // Process the whole batch first: parallel tools can start together.
    if (event.kind === "update" && event.data.sessionId === live.connection?.sessionId &&
        ["tool_call", "tool_call_update", "state_update"].includes(event.data.update.sessionUpdate) &&
        (extras.stopping || live.steers.some(s => s.blocks))) {
      queueMicrotask(() => this.flushSteers(live.id));
    }
  }

  private apply(id: string, event: AcpEvent, replaying: boolean) {
    const current = this.lives.get(id)?.connection;
    if (!current) return;
    switch (event.kind) {
      case "management":
        if (!replaying && this.events === "acp-events") this.onManagement?.(id, event.data);
        return;
      case "update": {
        const { sessionId, update } = event.data;
        if (update.sessionUpdate === "subagent_update") {
          this.patch(id, (live) => ({ ...live, agents: applySubagentUpdate(live.agents, update) }));
          return;
        }
        if (sessionId !== current.sessionId) {
          this.patch(id, (live) => ({
            ...live,
            children: {
              ...live.children,
              [sessionId]: applyChildUpdate(live.children[sessionId] ?? emptySession(), update, replaying),
            },
            agents:
              update.sessionUpdate === "state_update"
                ? applyChildState(live.agents, sessionId, update.state)
                : live.agents,
          }));
          return;
        }
        if (update.sessionUpdate === "config_option_update") {
          this.patch(id, (live) =>
            live.connection
              ? {
                  ...live,
                  connection: {
                    ...live.connection,
                    configOptions: update.configOptions as Connection["configOptions"],
                  },
                }
              : live,
          );
          const updated = this.lives.get(id);
          if (!replaying && updated && updated.customized !== undefined && !updated.changing && !updated.restoring && !updated.pendingModel) {
            this.saveOptions(id, true);
          }
          return;
        }
        const managed = this.extras.get(id)?.managed;
        if (managed && (update.sessionUpdate === "agent_message" || update.sessionUpdate === "agent_message_chunk")) {
          managed.messageId = String(update.messageId ?? "");
        }
        const before = this.lives.get(id)?.root;
        this.patch(id, (live) => {
          const root = applyUpdate(live.root, update, Date.now(), replaying);
          const delivered =
            update.sessionUpdate === "user_message" || update.sessionUpdate === "user_message_chunk";
          return {
            ...live,
            root,
            error: root.stopError && root.stopError !== live.root.stopError ? root.stopError : live.error,
            steers: delivered
              ? live.steers.filter((steer) => steer.id !== update.messageId)
              : live.steers,
          };
        });
        const after = this.lives.get(id)?.root;
        // A turn just ended: the one moment a background session wants attention.
        if (!replaying && before && after && before.activity !== "idle" && after.activity === "idle") {
          this.patch(id, (live) => ({ ...live, touchedAt: Date.now() }));
          if (after.stopError || update.stopReason === "cancelled") {
            this.failTurn(id, after.stopError ?? "Turn cancelled.");
          } else {
            this.finishTurn(id, after);
          }
          if (update.stopReason !== "cancelled" && !this.lives.get(id)?.steers.some((s) => s.blocks))
            this.attend(
              after.stopError ? "failed" : "done",
              id,
              after.stopError ?? lastReply(after),
            );
        }
        return;
      }
      case "action-resolved": {
        const requestId = event.data.requestId;
        this.patch(id, live => ({
          ...live,
          permissions: live.permissions.filter(p => requestId && p.requestId !== requestId),
          elicitations: live.elicitations.filter(e => requestId && e.requestId !== requestId),
        }));
        return;
      }
      case "approval-state":
        this.patch(id, live => ({ ...live, approvals: event.data }));
        return;
      case "permission-auto": {
        const { sessionId, toolCallId } = event.data;
        if (!toolCallId) return;
        // Permissions can arrive before the corresponding tool_call.
        this.patch(id, (live) => {
          const root = sessionId === current.sessionId;
          const session = root ? live.root : live.children[sessionId] ?? emptySession();
          if (session.autoApproved.has(toolCallId)) return live;
          const next = { ...session, autoApproved: new Set(session.autoApproved).add(toolCallId) };
          return root ? { ...live, root: next } : { ...live, children: { ...live.children, [sessionId]: next } };
        });
        return;
      }
      case "permission":
        this.patch(id, (live) => ({
          ...live,
          permissions: [
            ...live.permissions.filter((p) => p.requestId !== event.data.requestId),
            event.data,
          ],
        }));
        if (!replaying) this.attend("permission", id, permissionText(event.data));
        return;
      case "elicitation":
        this.patch(id, (live) => ({ ...live, elicitations: [...live.elicitations, event.data] }));
        if (!replaying && !this.onChildQuestion?.(id, event.data)) this.questionAttention(id, event.data);
        return;
      case "elicitation-complete":
        return;
      case "turn-state":
        if (event.data.error) this.failTurn(id, event.data.error);
        this.patch(id, (live) => ({
          ...live,
          error: event.data.error ?? live.error,
          root:
            event.data.active && live.root.activity === "idle"
              ? applyUpdate(live.root, { sessionUpdate: "state_update", state: "running" })
              : live.root,
        }));
        return;
      case "runtime": {
        const runtime = event.data;
        if (runtime.event === "storage_status") {
          this.patch(id, (live) => ({
            ...live,
            storage: { pending: runtime.pending === true, exhausted: runtime.exhausted === true },
          }));
          return;
        }
        if (runtime.event === "compaction_started") {
          this.patch(id, (live) => ({ ...live, compacting: true }));
          return;
        }
        if (runtime.event === "compaction_finished") {
          this.patch(id, (live) => ({
            ...live,
            compacting: false,
            root:
              runtime.ok === true && runtime.compacted === true
                ? // Reported occupancy described the replaced transcript.
                  { ...live.root, usage: { ...live.root.usage, used: undefined, size: undefined } }
                : live.root,
          }));
          return;
        }
        this.patch(id, (live) => ({ ...live, agents: applyRuntimeEvent(live.agents, runtime) }));
        return;
      }
      case "error":
        this.failTurn(id, event.data.message);
        this.patch(id, (live) => ({ ...live, error: event.data.message }));
        return;
      case "exit": {
        const live = this.lives.get(id);
        // A disconnect we asked for is tidied up by `disconnect` itself.
        if (!live || live.lifecycle === "closing") return;
        this.attend("exit", id, event.data.message);
        this.drop(id);
      }
    }
  }

  /**
   * Starts a session's agent. The record exists at once, so the caller can
   * show it connecting; `connection` settles when the agent has answered.
   */
  open(
    harness: Harness, attach: Attach = "new", sessionId?: string, options?: SavedOption[],
    reattachOnly = false, role?: Live["management"],
  ) {
    const id = crypto.randomUUID();
    // A fresh launch can use a child's harness as a template without being its sibling.
    if (attach === "new" && role !== "child" && harness.parentKey) {
      harness = { ...harness, parentKey: undefined };
    }
    const management = this.events === "acp-events" && this.managementEnabled
      ? role ?? (harness.parentKey ? "child" : "manager")
      : undefined;
    this.lives.set(id, {
      id,
      harness,
      management,
      sessionId: attach === "resume" ? sessionId : undefined,
      lifecycle: "connecting",
      launchPickers: reattachOnly ? undefined : this.pickerCache.read(harness),
      connection: null,
      root: emptySession(),
      children: {},
      agents: {},
      permissions: [],
      elicitations: [],
      steers: [],
      modelSwitch: null,
      storage: { pending: false, exhausted: false },
      compacting: false,
      changing: false,
      error: "",
      touchedAt: Date.now(),
    });
    this.extras.set(id, { backlog: [], fileSearch: null, localIds: 0 });
    this.summaryVersion++;
    this.schedule();
    return { id, connection: this.handshake(id, harness, attach, sessionId, options, reattachOnly) };
  }

  chooseLaunchOption(id: string, configId: string, value: string) {
    this.patch(id, live => {
      if (live.lifecycle !== "connecting") return live;
      const launchPickers = live.launchPickers?.map(picker =>
        picker.configId === configId ? { ...picker, currentValue: value } : picker);
      return { ...live, launchPickers };
    });
  }

  private async handshake(id: string, harness: Harness, attach: Attach, sessionId?: string, options?: SavedOption[], reattachOnly = false) {
    try {
      const wire = await this.invoke<Connection & {
        management?: Live["management"] | null;
        rewindUpdates?: number;
        meshReplay?: AcpEvent[];
        meshReplayTruncated?: boolean;
        legacyHost?: boolean;
      }>("acp_connect", {
        executable: harness.executable,
        args: harness.args,
        cwd: harness.cwd,
        attach,
        ...(reattachOnly && { reattachOnly }),
        management: this.lives.get(id)?.management,
        sessionId: sessionId ?? null,
        additionalDirectories: harness.additionalDirectories ?? [],
        connectionId: id,
      });
      const { rewindUpdates, meshReplay = [], meshReplayTruncated, legacyHost, ...handshake } = wire;
      // Only the initiating viewer receives the prefix as streamed updates.
      // Reattached viewers get a separate (possibly truncated) mesh replay.
      if (typeof attach === "object" && rewindUpdates) {
        try {
          await this.waitForRewind(id, rewindUpdates);
        } catch (error) {
          await this.invoke("acp_disconnect", { connectionId: id }).catch(() => {});
          throw error;
        }
      }
      const live = this.lives.get(id);
      if (!live || live.lifecycle === "closing") {
        await this.invoke("acp_disconnect", { connectionId: id }).catch(() => {});
        throw new Error("The session was closed while it was connecting.");
      }
      // Older hosts prepend a synthetic error to a partial replay.
      const first = meshReplay[0];
      const legacyNotice = meshReplayTruncated === undefined && first?.kind === "error" &&
        first.data.message === "Only the latest part of this live session is available. Disconnect all viewers and resume for full history.";
      const connection = negotiateSession(harness, handshake);
      const extras = this.extras.get(id);
      if (extras) extras.steering = steeringMethod(wire);
      this.patch(id, (previous) => ({
        ...previous,
        connection,
        lifecycle: "connected",
        launchPickers: undefined,
        management: this.events === "acp-events" ? wire.management ?? undefined : undefined,
        historyTruncated: meshReplayTruncated ?? legacyNotice,
        legacyHost: this.events === "acp-events" && legacyHost === true,
      }));
      const backlog = this.extras.get(id)?.backlog.splice(0) ?? [];
      for (const event of legacyNotice ? meshReplay.slice(1) : meshReplay) this.apply(id, event, true);
      for (const event of backlog) this.apply(id, event, event.kind !== "management");
      // The running harness already owns its settings, even mid-turn.
      if (reattachOnly) return this.connected(id) ?? connection;
      const key = this.settingsPrefix + sessionKey({ ...harness, sessionId: connection.sessionId });
      const saved = attach === "resume" ? readSettings(key) : undefined;
      // Only explicit clicks override saved settings. restoreOptions validates
      // each against the live catalog, including changes caused by the model.
      const picks = captureOptions({ configOptions: live.launchPickers?.filter(o => o.currentValue !== "") });
      const desired = options ?? saved?.options ?? [];
      if (desired.length || picks.length) {
        const retained = desired.filter(o => !picks.some(p => p.configId === o.configId));
        await this.restoreOptions(id, [...retained, ...picks], picks.length > 0 || (saved?.customized ?? true));
      } else if (attach !== "resume" || "savedAt" in harness) {
        // Older Kernel references predate snapshots. Start retaining them now.
        this.saveOptions(id, saved?.customized ?? false);
      }
      const ready = this.connected(id);
      if (!ready) throw new Error("Session closed while restoring settings.");
      return ready;
    } catch (e) {
      this.drop(id);
      throw e;
    }
  }

  private async waitForRewind(id: string, expected: number) {
    const extras = this.extras.get(id);
    if (!extras) throw new Error("Session disconnected during rewind.");
    // Keep the connection pending until the event stream catches up to the
    // fork reply. The caller sends the correction as soon as open resolves.
    let remaining = expected;
    for (const event of extras.backlog) {
      if (event.kind === "exit") throw new Error(event.data.message);
      if (event.kind === "update") remaining--;
    }
    if (remaining <= 0) return;
    await new Promise<void>((resolve, reject) => {
      const finish = (error?: Error) => {
        clearTimeout(timer);
        extras.rewind = undefined;
        if (error) reject(error);
        else resolve();
      };
      const timer = setTimeout(() => finish(new Error("Timed out loading the rewound conversation.")), 30_000);
      extras.rewind = { remaining, finish };
    });
  }

  async disconnect(id: string) {
    const live = this.lives.get(id);
    if (!live || live.lifecycle === "closing") return;
    this.failTurn(id, "Session disconnected.");
    this.patch(id, (previous) => ({
      ...previous,
      lifecycle: "closing",
      permissions: [],
      elicitations: [],
    }));
    try {
      await this.invoke("acp_disconnect", { connectionId: id });
    } finally {
      this.drop(id);
    }
  }

  hibernate() {
    for (const live of hibernationCandidates(this.all(), this.viewed)) {
      if (!this.cleanupBlocker(live)) void this.disconnect(live.id).catch(() => {});
    }
  }

  private connected(id: string) {
    const live = this.lives.get(id);
    return live?.lifecycle === "connected" ? live.connection : null;
  }

  private request<T>(id: string, method: string, params: object) {
    if (!this.connected(id)) return Promise.reject(new Error("No session is connected."));
    return this.invoke<T>("acp_request", { connectionId: id, method, params });
  }

  setError(id: string, error: string) {
    this.patch(id, (live) => ({ ...live, error }));
  }

  cleanupBlocker(live: Live) {
    const extras = this.extras.get(live.id);
    if (extras?.stopping) return "Session is stopping a turn.";
    return activityBlocker(live) ?? (extras?.managed ? "Session is busy finishing a managed turn." : undefined);
  }

  /** V2 acknowledges insertion; v1 synthesizes idle from the response. In both
   * cases install the waiter before sending and settle on the root turn only. */
  managedPrompt(id: string, text: string): Promise<string> {
    const live = this.lives.get(id);
    const extras = this.extras.get(id);
    if (!live || !extras || !this.connected(id)) return Promise.reject(new Error("Session disconnected."));
    const blocker = live.error || this.cleanupBlocker(live);
    if (blocker) return Promise.reject(new Error(blocker));
    return new Promise((resolve, reject) => {
      extras.managed = { resolve, reject };
      void this.prompt(id, [{ type: "text", text }]).catch(error => this.failTurn(id, String(error)));
    });
  }

  deferArchive(id: string) {
    const extras = this.extras.get(id);
    if (!extras || !this.connected(id) || this.lives.get(id)?.root.activity === "idle") {
      throw new Error("No active turn to archive.");
    }
    extras.archiveAfterTurn = true;
  }

  private failTurn(id: string, message: string) {
    const extras = this.extras.get(id);
    if (!extras) return;
    extras.managed?.reject(new Error(message));
    extras.managed = undefined;
    extras.archiveAfterTurn = false;
  }

  private finishTurn(id: string, root: SessionState) {
    const extras = this.extras.get(id);
    if (!extras) return;
    if (extras.managed) {
      const { messageId, resolve } = extras.managed;
      const reply = root.items.find(item =>
        item.kind === "message" && item.role === "assistant" && item.id === messageId);
      const blocks = reply?.kind === "message" ? reply.content : [];
      resolve(blocks.filter(c => c.type === "text").map(c => c.text).join("\n"));
      extras.managed = undefined;
    }
    if (extras.archiveAfterTurn) {
      extras.archiveAfterTurn = false;
      // Let the result consumer run before the archive handler detaches the session.
      queueMicrotask(() => {
        const live = this.lives.get(id);
        if (live?.lifecycle === "connected" && live.root.activity === "idle" && !live.steers.length) {
          this.onIdleArchive?.(id);
        }
      });
    }
  }

  async prompt(id: string, blocks: PromptBlock[]) {
    const state = this.lives.get(id);
    if (state?.restoring || state?.pendingModel) throw new Error("Resolve session settings before sending.");
    const current = this.connected(id);
    const extras = this.extras.get(id);
    if (!current || !extras) return;
    if (extras.stopping === "sending") return this.steer(id, blocks);
    const sequence = ++extras.localIds;
    const localId = `local:${sequence}`;
    this.patch(id, (live) => {
      const shown = applyUpdate(live.root, {
        sessionUpdate: "user_message",
        messageId: localId,
        content: blocks,
      });
      return {
        ...live,
        error: "",
        touchedAt: Date.now(),
        root: applyUpdate(
          { ...shown, turnStartedAt: Date.now() },
          { sessionUpdate: "state_update", state: "running" },
        ),
      };
    });
    try {
      const result = await this.invoke<{ messageId?: string } | null>("acp_request", {
        connectionId: id,
        method: "session/prompt",
        params: { sessionId: current.sessionId, prompt: blocks },
      });
      const messageId = result?.messageId;
      if (messageId) this.patchRoot(id, (root) => confirmUserMessage(root, localId, messageId));
    } catch (e) {
      if (missingSession(e)) {
        // Exit and the failed request can arrive in either order. Older hosts
        // only reject the request, so detach from those explicitly too.
        if (this.lives.get(id)?.lifecycle === "connected") {
          this.attend("exit", id, String(e));
          this.drop(id);
          void this.invoke("acp_disconnect", { connectionId: id }).catch(() => {});
        }
        return "session-lost" as const;
      }
      // A late cancellation error must not mark the replacement turn idle.
      if (sequence !== extras.localIds) return;
      this.failTurn(id, String(e));
      this.patch(id, (live) => ({
        ...live,
        error: String(e),
        root: { ...live.root, activity: "idle", turnStartedAt: undefined },
      }));
      if (extras.stopping) this.flushSteers(id);
    }
  }

  /** Queues input for the running turn's next safe boundary. */
  async steer(id: string, blocks: PromptBlock[]) {
    const state = this.lives.get(id);
    if (state?.restoring || state?.pendingModel) throw new Error("Resolve session settings before sending.");
    const current = this.connected(id);
    if (!current) throw new Error("No session is connected.");
    const method = this.extras.get(id)?.steering;
    const live = this.lives.get(id)!;
    const text = blocks.flatMap((b) => b.type === "text" ? [b.text] : []).join("\n");
    // Keep input editable during tool execution when ACP cannot replace it.
    const tracked = method === "session/prompt" && current.features.editSteer;
    const replaceable = tracked || (current.features.editSteer && blocks.every(b => b.type === "text"));
    if (!method || live.steers.some(s => s.blocks) || (!replaceable && hasForegroundTool(live.root))) {
      const pending: PendingSteer = {
        id: crypto.randomUUID(), blocks, text, editable: true, removable: true,
      };
      this.patch(id, (live) => ({ ...live, steers: [...live.steers, pending] }));
      this.flushSteers(id);
      return;
    }
    const { sessionId } = current;
    const legacy = method === "session/inject";
    const steerId = crypto.randomUUID();
    const params = legacy
      ? { sessionId, mode: "steer", content: blocks }
      : { sessionId, delivery: "steer", prompt: blocks, ...(tracked ? { steerId } : {}) };
    const response = this.request<{ messageId: string }>(id, tracked ? "kernel/steer" : method, params);
    const pending: PendingSteer = {
      id: steerId, text,
      sending: !tracked,
      editable: tracked,
      removable: tracked,
      native: tracked ? {
        blocks,
        withdrawing: false,
        withdrawn: response.then(() => false, error => parseAgentError(error)?.code === -32800),
      } : undefined,
    };
    this.patch(id, (live) => ({ ...live, steers: [...live.steers, pending] }));
    try {
      const { messageId } = await response;
      const queued: PendingSteer = {
        id: messageId,
        text: pending.text,
        removable: legacy,
        editable: legacy && replaceable,
      };
      // Delivery can overtake the response. Never resurrect an inserted prompt.
      this.patch(id, (live) => ({
        ...live,
        steers: tracked || isDelivered(live.root, messageId)
          ? live.steers.filter((s) => s !== pending)
          : live.steers.map((s) => s === pending ? queued : s),
      }));
    } catch (error) {
      this.patch(id, (live) => ({ ...live, steers: live.steers.filter((s) => s !== pending) }));
      if (pending.native?.withdrawing && parseAgentError(error)?.code === -32800) return;
      throw error;
    }
  }

  private async withdrawSteer(id: string, pending: PendingSteer) {
    const native = pending.native;
    const current = this.connected(id);
    if (!current || !native || native.withdrawing) throw new Error("This message is no longer available.");
    native.withdrawing = true;
    try {
      await this.request(id, "kernel/withdraw_steer", { sessionId: current.sessionId, steerId: pending.id });
      // Sending $/cancel_request is not proof of cancellation. Insertion can win.
      if (!await native.withdrawn) throw new Error("The message could not be withdrawn. No replacement was sent.");
    } finally {
      native.withdrawing = false;
    }
  }

  holdSteer(id: string, steerId: string) {
    const extras = this.extras.get(id);
    if (!extras) return;
    extras.heldSteer = steerId;
    return () => {
      extras.heldSteer = undefined;
      queueMicrotask(() => this.flushSteers(id));
    };
  }

  private flushSteers(id: string) {
    const live = this.lives.get(id);
    const extras = this.extras.get(id);
    if (!live || !extras || !this.connected(id) || extras.stopping === "sending") return;
    const idle = live.root.activity === "idle";
    if (idle) extras.stopping = undefined;
    const queued = live.steers.filter(s => s.blocks);
    if (!queued.length || queued.some(s => s.id === extras.heldSteer)) return;
    if (!idle && (extras.stopping || hasForegroundTool(live.root))) return;
    if (!idle && !extras.steering) {
      // Cancel acknowledges the write, not turn completion. Wait for both
      // the write and the root session's idle event before restarting.
      extras.stopping = "sending";
      void this.stopTurn(id).then(() => {
        extras.stopping = "waiting";
        this.flushSteers(id);
      }, error => {
        extras.stopping = undefined;
        this.patch(id, live => ({ ...live, error: String(error) }));
      });
      return;
    }
    const blocks = queued.flatMap(s => s.blocks!);
    this.patch(id, live => ({ ...live, steers: live.steers.filter(s => !s.blocks) }));
    if (idle) void this.prompt(id, blocks);
    else void this.steer(id, blocks).catch(error => {
      this.patch(id, live => ({ ...live, error: String(error), steers: [...queued, ...live.steers] }));
    });
  }

  async replaceSteer(id: string, steerId: string, text: string) {
    const pending = this.lives.get(id)?.steers.find(s => s.id === steerId);
    if (!pending?.editable) throw new Error("This message is no longer editable.");
    const original = pending.blocks ?? pending.native?.blocks;
    if (original) {
      const blocks: PromptBlock[] = [{ type: "text", text }, ...original.filter(b => b.type !== "text")];
      if (pending.native) {
        await this.withdrawSteer(id, pending);
        // The corrected message joins the tail; do not hold the editor open until insertion.
        const send = this.lives.get(id)?.root.activity === "idle" ? this.prompt(id, blocks) : this.steer(id, blocks);
        void send.catch(error => this.patch(id, live => ({
          ...live, error: String(error),
          steers: [...live.steers, { id: crypto.randomUUID(), text, blocks, editable: true, removable: true }],
        })));
        return;
      }
      this.patch(id, live => ({
        ...live, steers: live.steers.map(s => s === pending ? { ...s, text, blocks } : s),
      }));
      return;
    }
    const current = this.connected(id);
    if (!current?.features.editSteer) return;
    await this.request(id, "session/replace_inject", {
      sessionId: current.sessionId,
      messageId: steerId,
      content: [{ type: "text", text }],
    });
    this.patch(id, (live) => ({
      ...live,
      steers: live.steers.map((s) => (s.id === steerId ? { ...s, text } : s)),
    }));
  }

  async revokeSteer(id: string, steerId: string) {
    const pending = this.lives.get(id)?.steers.find(s => s.id === steerId);
    if (pending?.native) return this.withdrawSteer(id, pending);
    if (pending?.blocks) {
      this.patch(id, live => ({ ...live, steers: live.steers.filter(s => s.id !== steerId) }));
      return;
    }
    const current = this.connected(id);
    if (!current || this.extras.get(id)?.steering !== "session/inject") return;
    try {
      await this.request(id, "session/revoke_inject", {
        sessionId: current.sessionId,
        messageId: steerId,
      });
    } finally {
      // A failure means it was already delivered, so the entry is stale either way.
      this.patch(id, (live) => ({ ...live, steers: live.steers.filter((s) => s.id !== steerId) }));
    }
  }

  async cancel(id: string) {
    // An explicit Stop must not restart with locally queued input.
    this.patch(id, live => ({ ...live, steers: live.steers.filter(s => !s.blocks) }));
    const extras = this.extras.get(id);
    if (!extras || extras.stopping) return;
    const sequence = extras.localIds;
    await this.stopTurn(id);
    // Some agents acknowledge cancellation before emitting their final idle update.
    if (sequence === extras.localIds) this.failTurn(id, "Turn cancelled.");
  }

  private async stopTurn(id: string) {
    const current = this.connected(id);
    if (!current) return;
    await this.invoke("acp_cancel", { connectionId: id, sessionId: current.sessionId });
    this.patch(id, (live) => ({ ...live, permissions: [], elicitations: [] }));
  }

  approvalRules() {
    return this.invoke<ApprovalRules>("acp_approvals", {});
  }

  async refreshApprovals(id: string) {
    const previous = this.get(id)?.approvals;
    const approvals = await this.invoke<ApprovalState>("acp_approvals", { connectionId: id });
    // A live update can arrive while the snapshot is in flight.
    this.patch(id, live => live.approvals === previous ? { ...live, approvals } : live);
  }

  setApproval(change:
    | { scope: "global"; enabled: boolean }
    | { scope: ForceScope | "global"; enabled: false; connectionId: string }
    | { scope: "harness"; enabled: false; harnessKey: string }
  ) {
    return this.invoke<void>("acp_set_approval", change);
  }

  async permission(id: string, requestId: string, optionId?: string, forceScope?: ForceScope) {
    if (!this.connected(id)) return;
    await this.invoke("acp_permission", {
      connectionId: id, requestId, optionId: optionId ?? null, ...(forceScope && { forceScope }),
    });
    this.patch(id, (live) => ({
      ...live,
      permissions: live.permissions.filter((p) => p.requestId !== requestId),
    }));
  }

  questionAttention(id: string, request: ElicitationRequest) {
    if (this.get(id)?.elicitations.includes(request)) this.attend("question", id, request.message);
  }

  async answerElicitation(id: string, requestId: string, response: object) {
    if (!this.connected(id)) return;
    try {
      await this.invoke("acp_elicitation", { connectionId: id, requestId, response });
    } finally {
      this.patch(id, (live) => ({
        ...live,
        elicitations: live.elicitations.filter((e) => e.requestId !== requestId),
      }));
    }
  }

  hasCustomSettings(session: Harness & { sessionId: string }) {
    return this.find(session)?.customized ?? readSettings(this.settingsPrefix + sessionKey(session))?.customized ?? false;
  }

  private saveOptions(id: string, customized: boolean, pending?: SavedOption[]) {
    const live = this.lives.get(id);
    if (!live?.connection) return;
    if (live.customized !== customized) this.patch(id, row => ({ ...row, customized }));
    const options = pending ?? captureOptions(live.connection);
    if (!live.connection.features.resume) return;
    const key = this.settingsPrefix + liveKey(live);
    try {
      if (options.length || customized) localStorage.setItem(key, JSON.stringify({ options, customized }));
      else if (readSettings(key)) localStorage.removeItem(key);
    } catch {
      this.setError(id, "Could not save session settings on this device.");
    }
  }

  // A model change can replace the entire option list, including effort values.
  async restoreOptions(id: string, options: SavedOption[], customized: boolean) {
    this.patch(id, live => ({ ...live, restoring: true, pendingModel: undefined }));
    const remaining = options.filter(option => !isModel(option));
    const ordered = [...options.filter(isModel), ...remaining];
    const skipped: string[] = [];
    try {
      for (const saved of ordered) {
        const current = this.connected(id);
        if (!current) return;
        const option = current.configOptions?.find(o => accepts(o, saved));
        if (option) {
          if (option.currentValue === saved.value) continue;
          try {
            await this.changeOption(id, saved.configId, saved.value);
            const applied = this.connected(id)?.configOptions?.find(o => o.configId === saved.configId);
            if (applied?.currentValue === saved.value) continue;
          } catch {
            // The harness can reject an advertised value (e.g. account access).
          }
        }
        if (isModel(saved)) {
          this.patch(id, live => ({ ...live, pendingModel: { model: saved, remaining } }));
          this.saveOptions(id, true, ordered);
          return;
        }
        skipped.push(`${saved.name}: ${saved.label}`);
      }
      this.saveOptions(id, customized);
      if (skipped.length) this.setError(id, `Could not restore ${skipped.join(", ")}. Kept the harness settings for these options.`);
    } finally {
      this.patch(id, live => ({ ...live, restoring: false }));
    }
  }

  async acceptCurrentModel(id: string) {
    const pending = this.lives.get(id)?.pendingModel;
    if (pending) await this.restoreOptions(id, pending.remaining, true);
  }

  async setConfigOption(
    id: string,
    configId: string,
    value: string | boolean,
    decision?: { token: number; action: "continue" | "compact" },
  ) {
    const live = this.lives.get(id);
    if (!live || live.restoring || live.changing) return;
    await this.changeOption(id, configId, value, decision);
    if (this.lives.get(id)?.modelSwitch) return;
    if (live.pendingModel) {
      const applied = this.connected(id)?.configOptions?.find(o => o.configId === configId && isModel(o));
      if (applied?.currentValue === value) await this.acceptCurrentModel(id);
      else throw new Error("The harness did not confirm the replacement model.");
    } else this.saveOptions(id, true);
  }

  private async changeOption(
    id: string,
    configId: string,
    value: string | boolean,
    decision?: { token: number; action: "continue" | "compact" },
  ) {
    const current = this.connected(id);
    if (!current) return;
    this.patch(id, (live) => ({ ...live, changing: true }));
    try {
      const result = await this.request<{ configOptions?: Connection["configOptions"] }>(
        id,
        "session/set_config_option",
        {
          sessionId: current.sessionId,
          configId,
          type: typeof value === "boolean" ? "boolean" : "id",
          value,
          ...(decision ? { _meta: { "kit.model_switch": decision } } : {}),
        },
      );
      this.patch(id, (live) => ({
        ...live,
        modelSwitch: null,
        connection:
          live.connection && result?.configOptions
            ? { ...live.connection, configOptions: result.configOptions }
            : live.connection,
      }));
    } catch (e) {
      const warning = modelSwitchWarning(e);
      if (!warning || typeof value !== "string") throw e;
      this.patch(id, (live) => ({ ...live, modelSwitch: { configId, value, warning } }));
    } finally {
      this.patch(id, (live) => ({ ...live, changing: false }));
    }
  }

  async resolveModelSwitch(id: string, action: "continue" | "compact" | "cancel") {
    const pending = this.lives.get(id)?.modelSwitch;
    if (!pending) return;
    if (action === "cancel") {
      this.patch(id, (live) => ({ ...live, modelSwitch: null }));
      return;
    }
    await this.setConfigOption(id, pending.configId, pending.value, {
      token: pending.warning.token,
      action,
    });
  }

  /** Kit-only workspace search for `@` mentions; [] once the agent declines. */
  async searchFiles(id: string, query: string, activation: number) {
    const extras = this.extras.get(id);
    if (!this.connected(id)?.features.fileSearch || !extras || extras.fileSearch === false) return [];
    try {
      const result = await this.request<{ matches?: { relative_path: string }[] }>(
        id,
        "kit/files/search",
        { query, activation },
      );
      extras.fileSearch = true;
      return (result?.matches ?? []).map((match) => match.relative_path);
    } catch (e) {
      if (String(e).includes("-32601")) extras.fileSearch = false;
      return [];
    }
  }

  backgroundCall(id: string, action: "detach" | "cancel", callId: string) {
    const method = action === "detach" ? "kit/compose/detach" : "kit/background/cancel";
    const current = this.connected(id);
    if (!current?.features.backgroundTasks) return Promise.resolve();
    return this.request(id, method, { session_id: current.sessionId, call_id: callId });
  }

  steerAgent(id: string, agent: Agent, text: string) {
    const current = this.connected(id);
    if (!current?.features.childSteering) return Promise.resolve();
    return this.request(id, "kit/subagent/steer", {
      session_id: current.sessionId,
      id: agent.id,
      generation: agent.generation,
      prompt: text,
    });
  }

  addLocal(id: string, item: Extract<Item, { kind: "local" }>) {
    this.patchRoot(id, (root) => {
      const index = root.items.findIndex((i) => i.kind === "local" && i.id === item.id);
      const items = root.items.slice();
      if (index >= 0) items[index] = item;
      else items.push(item);
      return { ...root, items };
    });
  }
}

export let store = new SessionStore();
const stores = new Map([["", store]]);
const detach = new Map<string, () => void>();
export function selectStore(host: string) {
  store = hostStore(host);
}

// Subscribe before launching without moving the current view. If preparation
// fails, the user still has their original draft and live connection.
export function hostStore(host: string) {
  const target = stores.get(host) ?? new SessionStore(host);
  stores.set(host, target);
  if (!detach.has(host)) detach.set(host, target.start());
  return target;
}

export function removeHost(host: string) {
  if (!host) return;
  detach.get(host)?.();
  detach.delete(host);
  stores.delete(host);
}
