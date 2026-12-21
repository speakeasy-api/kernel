import { useEffect, useSyncExternalStore } from "react";
import { emptySession, type ForceScope, type Item, type PromptBlock, type SessionState } from "../lib/acp";
import type { Agent, Agents } from "../lib/agents";
import { activeApproval, store as selectedStore } from "../lib/store";

export type { Attach, ModelSwitch, PendingSteer } from "../lib/store";

const blank = emptySession();
const none: never[] = [];
const noChildren: Record<string, SessionState> = {};
const noAgents: Agents = {};
const healthy = { pending: false, exhausted: false };

/**
 * The session on screen, out of however many are live. Only its record drives
 * rendering; the rest are reached through `summaries` for the sidebar.
 */
export function useKernel(viewId: string | null) {
  const store = selectedStore;
  const ready = useSyncExternalStore(store.subscribe, () => store.ready);
  const live = useSyncExternalStore(store.subscribe, () =>
    viewId ? store.get(viewId) : undefined,
  );
  useSyncExternalStore(store.subscribe, () => store.summaryVersion);
  useEffect(() => store.view(viewId), [viewId, live?.lifecycle]);

  const root = live?.root ?? blank;
  const working = root.activity === "running" || root.activity === "requires_action";
  const connection = live?.lifecycle === "connected" && !live.restoring ? live.connection : null;
  const status = !live
    ? "offline"
    : live.lifecycle === "closing"
      ? "disconnecting"
      : live.lifecycle === "connecting" || live.restoring
        ? "connecting"
        : working
          ? "working"
          : "ready";
  const id = viewId ?? "";
  useEffect(() => {
    // Older hosts still support ordinary permission replies.
    if (connection) void store.refreshApprovals(id).catch(() => {});
  }, [store, id, connection?.sessionId]);
  const forceScope = activeApproval(live);

  return {
    ready,
    connection,
    status,
    changing: live?.changing ?? false,
    pendingModel: live?.pendingModel?.model,
    acceptCurrentModel: () => store.acceptCurrentModel(id),
    root,
    children: live?.children ?? noChildren,
    agents: live?.agents ?? noAgents,
    permissions: live?.permissions ?? none,
    elicitations: live?.elicitations ?? none,
    steers: live?.steers ?? none,
    modelSwitch: live?.modelSwitch ?? null,
    storage: live?.storage ?? healthy,
    compacting: live?.compacting ?? false,
    historyTruncated: live?.historyTruncated,
    error: live?.error ?? "",
    summaries: store.summaries(),
    liveCount: store.all().length,
    setError: (error: string) => store.setError(id, error),
    disconnect: () => store.disconnect(id),
    prompt: (blocks: PromptBlock[]) => store.prompt(id, blocks),
    steer: (blocks: PromptBlock[]) => store.steer(id, blocks),
    replaceSteer: (steerId: string, text: string) => store.replaceSteer(id, steerId, text),
    revokeSteer: (steerId: string) => store.revokeSteer(id, steerId),
    cancel: () => store.cancel(id),
    forceScope,
    supportsForce: !!live?.approvals,
    disableForce: async () => {
      if (forceScope) await store.setApproval({ scope: forceScope, enabled: false, connectionId: id });
    },
    permission: (requestId: string, optionId?: string, scope?: ForceScope) =>
      store.permission(id, requestId, optionId, scope),
    answerElicitation: (requestId: string, response: object) =>
      store.answerElicitation(id, requestId, response),
    setConfigOption: (configId: string, value: string | boolean) => store.setConfigOption(id, configId, value),
    resolveModelSwitch: (action: "continue" | "compact" | "cancel") =>
      store.resolveModelSwitch(id, action),
    searchFiles: (query: string, activation: number) => store.searchFiles(id, query, activation),
    detachCompose: (callId: string) => store.backgroundCall(id, "detach", callId),
    cancelBackground: (callId: string) => store.backgroundCall(id, "cancel", callId),
    steerAgent: (agent: Agent, text: string) => store.steerAgent(id, agent, text),
    addLocal: (item: Extract<Item, { kind: "local" }>) => store.addLocal(id, item),
  };
}
