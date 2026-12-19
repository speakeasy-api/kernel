import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  applyUpdate,
  confirmUserMessage,
  emptySession,
  modelSwitchWarning,
  type AcpEvent,
  type Connection,
  type ElicitationRequest,
  type Harness,
  type Item,
  type ModelSwitchWarning,
  type Permission,
  type PromptBlock,
  type SessionState,
} from "../lib/acp";
import {
  applyChildState,
  applyRuntimeEvent,
  applySubagentUpdate,
  type Agent,
  type Agents,
} from "../lib/agents";

export type Attach = "new" | "resume" | "fork";

export interface PendingSteer {
  id: string;
  text: string;
  /** Replacement is text-only, so media steers can only be removed. */
  editable: boolean;
}

export interface ModelSwitch {
  configId: string;
  value: string;
  warning: ModelSwitchWarning;
}

function isDelivered(state: SessionState, id: string) {
  return state.items.some((item) => item.kind === "message" && item.id === id);
}

export function useAcp() {
  const [ready, setReady] = useState(false);
  const mounted = useRef(false);
  const [changing, setChanging] = useState(false);
  const [connection, setConnection] = useState<Connection | null>(null);
  const active = useRef<Connection | null>(null);
  const connecting = useRef(false);
  const disconnecting = useRef(false);
  const buffered = useRef<AcpEvent[]>([]);
  const [lifecycle, setLifecycle] = useState<
    "offline" | "connecting" | "disconnecting" | "connected"
  >("offline");
  const [root, setRootState] = useState<SessionState>(emptySession);
  const rootRef = useRef(root);
  const [children, setChildren] = useState<Record<string, SessionState>>({});
  const [agents, setAgents] = useState<Agents>({});
  const [permissions, setPermissions] = useState<Permission[]>([]);
  const [elicitations, setElicitations] = useState<ElicitationRequest[]>([]);
  const [steers, setSteers] = useState<PendingSteer[]>([]);
  const [modelSwitch, setModelSwitch] = useState<ModelSwitch | null>(null);
  const [storage, setStorage] = useState({ pending: false, exhausted: false });
  const [compacting, setCompacting] = useState(false);
  const [error, setError] = useState("");
  const fileSearch = useRef<boolean | null>(null);
  const localIds = useRef(0);

  function setRoot(update: (previous: SessionState) => SessionState) {
    rootRef.current = update(rootRef.current);
    setRootState(rootRef.current);
  }

  function reset() {
    setRoot(() => emptySession());
    setChildren({});
    setAgents({});
    setSteers([]);
    setPermissions([]);
    setElicitations([]);
    setModelSwitch(null);
    setCompacting(false);
    fileSearch.current = null;
  }

  function receive(event: AcpEvent) {
    const current = active.current;
    if (event.connectionId !== current?.connectionId) return;
    switch (event.kind) {
      case "update": {
        const { sessionId, update } = event.data;
        if (update.sessionUpdate === "subagent_update") {
          setAgents((previous) => applySubagentUpdate(previous, update));
          return;
        }
        if (sessionId !== current.sessionId) {
          setChildren((previous) => ({
            ...previous,
            [sessionId]: applyUpdate(previous[sessionId] ?? emptySession(), update),
          }));
          if (update.sessionUpdate === "state_update")
            setAgents((previous) => applyChildState(previous, sessionId, update.state));
          return;
        }
        if (update.sessionUpdate === "config_option_update") {
          setConnection((previous) =>
            previous
              ? { ...previous, configOptions: update.configOptions as Connection["configOptions"] }
              : previous,
          );
          return;
        }
        setRoot((previous) => applyUpdate(previous, update));
        if (update.sessionUpdate === "user_message" || update.sessionUpdate === "user_message_chunk")
          setSteers((previous) => previous.filter((steer) => steer.id !== update.messageId));
        return;
      }
      case "permission":
        setPermissions((previous) => [
          ...previous.filter((p) => p.requestId !== event.data.requestId),
          event.data,
        ]);
        return;
      case "elicitation":
        setElicitations((previous) => [...previous, event.data]);
        return;
      case "elicitation-complete":
        return;
      case "turn-state":
        if (event.data.error) setError(event.data.error);
        if (event.data.active)
          setRoot((previous) =>
            previous.activity === "idle"
              ? applyUpdate(previous, { sessionUpdate: "state_update", state: "running" })
              : previous,
          );
        return;
      case "runtime": {
        const runtime = event.data;
        if (runtime.event === "storage_status") {
          setStorage({
            pending: runtime.pending === true,
            exhausted: runtime.exhausted === true,
          });
          return;
        }
        if (runtime.event === "compaction_started") {
          setCompacting(true);
          return;
        }
        if (runtime.event === "compaction_finished") {
          setCompacting(false);
          if (runtime.ok === true && runtime.compacted === true)
            setRoot((previous) => ({
              ...previous,
              // Reported occupancy described the replaced transcript.
              usage: { ...previous.usage, used: undefined, size: undefined },
            }));
          return;
        }
        setAgents((previous) => applyRuntimeEvent(previous, runtime));
        return;
      }
      default:
        setError(event.data.message);
        if (event.kind === "exit") {
          active.current = null;
          setConnection(null);
          setLifecycle("offline");
          setPermissions([]);
          setElicitations([]);
          setRoot((previous) => ({ ...previous, activity: "idle", turnStartedAt: undefined }));
        }
    }
  }

  useEffect(() => {
    let disposed = false;
    mounted.current = true;
    const unsubscribe = listen<AcpEvent>("acp-event", ({ payload }) => {
      if (disposed) return;
      if (connecting.current) buffered.current.push(payload);
      else receive(payload);
    });
    unsubscribe
      .then((unlisten) => {
        if (disposed) unlisten();
        else setReady(true);
      })
      .catch((e) => {
        if (!disposed) setError(String(e));
      });
    return () => {
      disposed = true;
      mounted.current = false;
      void unsubscribe.then((unlisten) => unlisten()).catch(() => {});
      const current = active.current;
      active.current = null;
      if (current)
        void invoke("acp_disconnect", {
          connectionId: current.connectionId,
        }).catch(() => {});
    };
  }, []);

  useEffect(() => {
    if (root.stopError) setError(root.stopError);
  }, [root.stopError]);

  async function disconnect() {
    const current = active.current;
    if (!current || disconnecting.current) return;
    disconnecting.current = true;
    active.current = null;
    setConnection(null);
    setLifecycle("disconnecting");
    setPermissions([]);
    setElicitations([]);
    try {
      await invoke("acp_disconnect", { connectionId: current.connectionId });
    } finally {
      disconnecting.current = false;
      setLifecycle("offline");
      setRoot((previous) => ({ ...previous, activity: "idle", turnStartedAt: undefined }));
    }
  }

  async function connect(harness: Harness, attach: Attach = "new", sessionId?: string) {
    if (!ready || connecting.current || disconnecting.current)
      throw new Error("Wait for the current operation to finish.");
    connecting.current = true;
    setError("");
    setLifecycle("connecting");
    buffered.current = [];
    try {
      await disconnect();
      setLifecycle("connecting");
      reset();
      const next = await invoke<Connection>("acp_connect", {
        executable: harness.executable,
        args: harness.args,
        cwd: harness.cwd,
        attach,
        sessionId: sessionId ?? null,
        additionalDirectories: harness.additionalDirectories ?? [],
      });
      if (!mounted.current) {
        await invoke("acp_disconnect", { connectionId: next.connectionId });
        throw new Error("Client closed while connecting.");
      }
      active.current = next;
      setConnection(next);
      setLifecycle("connected");
      buffered.current.forEach(receive);
      return next;
    } catch (e) {
      setLifecycle("offline");
      throw e;
    } finally {
      buffered.current = [];
      connecting.current = false;
    }
  }

  function request<T>(method: string, params: object) {
    const current = active.current;
    if (!current) return Promise.reject(new Error("No session is connected."));
    return invoke<T>("acp_request", {
      connectionId: current.connectionId,
      method,
      params,
    });
  }

  async function prompt(blocks: PromptBlock[], connectionOverride?: Connection) {
    const current = connectionOverride ?? active.current;
    if (!current) return;
    const localId = `local:${++localIds.current}`;
    setError("");
    setRoot((previous) => {
      const shown = applyUpdate(previous, {
        sessionUpdate: "user_message",
        messageId: localId,
        content: blocks,
      });
      return applyUpdate(
        { ...shown, turnStartedAt: Date.now() },
        { sessionUpdate: "state_update", state: "running" },
      );
    });
    try {
      const result = await invoke<{ messageId?: string } | null>("acp_request", {
        connectionId: current.connectionId,
        method: "session/prompt",
        params: { sessionId: current.sessionId, prompt: blocks },
      });
      if (result?.messageId) {
        const { messageId } = result;
        setRoot((previous) => confirmUserMessage(previous, localId, messageId));
      }
    } catch (e) {
      if (active.current?.connectionId === current.connectionId) {
        setError(String(e));
        setRoot((previous) => ({ ...previous, activity: "idle", turnStartedAt: undefined }));
      }
    }
  }

  /** Queues input for the running turn's next safe boundary. */
  async function steer(blocks: PromptBlock[]) {
    const current = active.current;
    if (!current) return;
    const { messageId } = await request<{ messageId: string }>("session/inject", {
      sessionId: current.sessionId,
      mode: "steer",
      content: blocks,
    });
    // Delivery can overtake the response on a busy connection.
    if (isDelivered(rootRef.current, messageId)) return;
    const text = blocks.flatMap((b) => (b.type === "text" ? [b.text] : [])).join("\n");
    setSteers((previous) => [
      ...previous,
      {
        id: messageId,
        text: text || "(attachments)",
        editable:
          !!current.capabilities?.session?.inject?.pending?.replace &&
          blocks.every((b) => b.type === "text"),
      },
    ]);
  }

  async function replaceSteer(id: string, text: string) {
    const current = active.current;
    if (!current) return;
    await request("session/replace_inject", {
      sessionId: current.sessionId,
      messageId: id,
      content: [{ type: "text", text }],
    });
    setSteers((previous) => previous.map((s) => (s.id === id ? { ...s, text } : s)));
  }

  async function revokeSteer(id: string) {
    const current = active.current;
    if (!current) return;
    try {
      await request("session/revoke_inject", { sessionId: current.sessionId, messageId: id });
    } finally {
      // A failure means it was already delivered, so the entry is stale either way.
      setSteers((previous) => previous.filter((s) => s.id !== id));
    }
  }

  async function cancel() {
    const current = active.current;
    if (current) {
      await invoke("acp_cancel", {
        connectionId: current.connectionId,
        sessionId: current.sessionId,
      });
      setPermissions([]);
      setElicitations([]);
    }
  }

  async function permission(requestId: string, optionId?: string) {
    const current = active.current;
    if (!current) return;
    await invoke("acp_permission", {
      connectionId: current.connectionId,
      requestId,
      optionId: optionId ?? null,
    });
    setPermissions((previous) => previous.filter((p) => p.requestId !== requestId));
  }

  async function answerElicitation(requestId: string, response: object) {
    const current = active.current;
    if (!current) return;
    try {
      await invoke("acp_elicitation", {
        connectionId: current.connectionId,
        requestId,
        response,
      });
    } finally {
      setElicitations((previous) => previous.filter((e) => e.requestId !== requestId));
    }
  }

  async function setConfigOption(
    configId: string,
    value: string,
    decision?: { token: number; action: "continue" | "compact" },
  ) {
    const current = active.current;
    if (!current) return;
    setChanging(true);
    try {
      const result = await request<{ configOptions?: Connection["configOptions"] }>(
        "session/set_config_option",
        {
          sessionId: current.sessionId,
          configId,
          type: "id",
          value,
          ...(decision ? { _meta: { "kit.model_switch": decision } } : {}),
        },
      );
      setModelSwitch(null);
      setConnection((previous) =>
        previous?.connectionId === current.connectionId && result?.configOptions
          ? { ...previous, configOptions: result.configOptions }
          : previous,
      );
    } catch (e) {
      const warning = modelSwitchWarning(e);
      if (!warning) throw e;
      setModelSwitch({ configId, value, warning });
    } finally {
      setChanging(false);
    }
  }

  async function resolveModelSwitch(action: "continue" | "compact" | "cancel") {
    const pending = modelSwitch;
    if (!pending) return;
    if (action === "cancel") {
      setModelSwitch(null);
      return;
    }
    await setConfigOption(pending.configId, pending.value, {
      token: pending.warning.token,
      action,
    });
  }

  /** Kit-only workspace search for `@` mentions; [] once the agent declines. */
  async function searchFiles(query: string, activation: number) {
    if (fileSearch.current === false) return [];
    try {
      const result = await request<{ matches?: { relative_path: string }[] }>(
        "kit/files/search",
        { query, activation },
      );
      fileSearch.current = true;
      return (result?.matches ?? []).map((match) => match.relative_path);
    } catch (e) {
      if (String(e).includes("-32601")) fileSearch.current = false;
      return [];
    }
  }

  function backgroundCall(method: string, callId: string) {
    const current = active.current;
    if (!current) return Promise.resolve();
    return request(method, { session_id: current.sessionId, call_id: callId });
  }

  function steerAgent(agent: Agent, text: string) {
    const current = active.current;
    if (!current) return Promise.resolve();
    return request("kit/subagent/steer", {
      session_id: current.sessionId,
      id: agent.id,
      generation: agent.generation,
      prompt: text,
    });
  }

  function addLocal(item: Extract<Item, { kind: "local" }>) {
    setRoot((previous) => {
      const index = previous.items.findIndex((i) => i.kind === "local" && i.id === item.id);
      const items = previous.items.slice();
      if (index >= 0) items[index] = item;
      else items.push(item);
      return { ...previous, items };
    });
  }

  const working = root.activity === "running" || root.activity === "requires_action";
  const status =
    lifecycle === "connected" ? (working ? "working" : "ready") : lifecycle;

  return {
    ready,
    connection,
    status,
    changing,
    root,
    children,
    agents,
    permissions,
    elicitations,
    steers,
    modelSwitch,
    storage,
    compacting,
    error,
    setError,
    connect,
    disconnect,
    prompt,
    steer,
    replaceSteer,
    revokeSteer,
    cancel,
    permission,
    answerElicitation,
    setConfigOption,
    resolveModelSwitch,
    searchFiles,
    detachCompose: (callId: string) => backgroundCall("kit/compose/detach", callId),
    cancelBackground: (callId: string) => backgroundCall("kit/background/cancel", callId),
    steerAgent,
    addLocal,
  };
}
