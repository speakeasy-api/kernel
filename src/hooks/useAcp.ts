import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  applyUpdate,
  type AcpEvent,
  type Connection,
  type Harness,
  type Item,
  type Permission,
} from "../lib/acp";

export function useAcp() {
  const [ready, setReady] = useState(false);
  const mounted = useRef(false);
  const [changing, setChanging] = useState(false);
  const [connection, setConnection] = useState<Connection | null>(null);
  const active = useRef<Connection | null>(null);
  const connecting = useRef(false);
  const disconnecting = useRef(false);
  const buffered = useRef<AcpEvent[]>([]);
  const [status, setStatus] = useState<
    "offline" | "connecting" | "disconnecting" | "ready" | "working"
  >("offline");
  const [items, setItems] = useState<Item[]>([]);
  const [permissions, setPermissions] = useState<Permission[]>([]);
  const [error, setError] = useState("");
  const [commands, setCommands] = useState<
    { name: string; description: string }[]
  >([]);
  const busy = useRef(false);

  function receive(event: AcpEvent) {
    if (event.connectionId !== active.current?.connectionId) return;
    if (event.kind === "update") {
      if (event.data.sessionId !== active.current.sessionId) return;
      if (event.data.update.sessionUpdate === "available_commands_update")
        setCommands(event.data.update.availableCommands);
      else if (event.data.update.sessionUpdate === "current_mode_update") {
        const modeId = event.data.update.currentModeId;
        setConnection((previous) =>
          previous?.modes
            ? {
                ...previous,
                modes: { ...previous.modes, currentModeId: modeId },
              }
            : previous,
        );
      } else setItems((previous) => applyUpdate(previous, event.data.update));
    } else if (event.kind === "permission") {
      if (event.data.sessionId === active.current.sessionId)
        setPermissions((previous) => [
          ...previous.filter((p) => p.requestId !== event.data.requestId),
          event.data,
        ]);
    } else {
      setError(event.data.message);
      if (event.kind === "exit") {
        active.current = null;
        setConnection(null);
        setStatus("offline");
        setPermissions([]);
        busy.current = false;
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

  async function disconnect() {
    const current = active.current;
    if (!current || disconnecting.current) return;
    disconnecting.current = true;
    active.current = null;
    setConnection(null);
    setStatus("disconnecting");
    setPermissions([]);
    try {
      await invoke("acp_disconnect", { connectionId: current.connectionId });
    } finally {
      disconnecting.current = false;
      setStatus("offline");
      busy.current = false;
    }
  }

  async function connect(harness: Harness, sessionId?: string) {
    if (!ready || connecting.current || disconnecting.current || busy.current)
      throw new Error("Wait for the current operation to finish.");
    connecting.current = true;
    setError("");
    setStatus("connecting");
    buffered.current = [];
    try {
      await disconnect();
      setStatus("connecting");
      setItems([]);
      setCommands([]);
      const next = await invoke<Connection>("acp_connect", {
        ...harness,
        sessionId: sessionId ?? null,
      });
      if (!mounted.current) {
        await invoke("acp_disconnect", { connectionId: next.connectionId });
        throw new Error("Client closed while connecting.");
      }
      active.current = next;
      setConnection(next);
      setStatus("ready");
      buffered.current.forEach(receive);
      return next;
    } catch (e) {
      setStatus("offline");
      throw e;
    } finally {
      buffered.current = [];
      connecting.current = false;
    }
  }

  async function prompt(text: string) {
    const current = active.current;
    if (!current || busy.current) return;
    busy.current = true;
    setStatus("working");
    setError("");
    setItems((previous) => [
      ...previous,
      { kind: "message", role: "user", content: { type: "text", text } },
    ]);
    try {
      await invoke("acp_prompt", {
        connectionId: current.connectionId,
        sessionId: current.sessionId,
        text,
      });
    } catch (e) {
      if (active.current?.connectionId === current.connectionId)
        setError(String(e));
    } finally {
      if (active.current?.connectionId === current.connectionId) {
        busy.current = false;
        setStatus("ready");
        setPermissions([]);
      }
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
    setPermissions((previous) =>
      previous.filter((p) => p.requestId !== requestId),
    );
  }

  async function setOption(kind: "mode" | "model", id: string) {
    const current = active.current;
    if (!current || busy.current) return;
    busy.current = true;
    setChanging(true);
    try {
      await invoke(`acp_set_${kind}`, {
        connectionId: current.connectionId,
        sessionId: current.sessionId,
        [kind === "mode" ? "modeId" : "modelId"]: id,
      });
      setConnection((previous) => {
        if (previous?.connectionId !== current.connectionId) return previous;
        if (kind === "mode" && previous.modes)
          return {
            ...previous,
            modes: { ...previous.modes, currentModeId: id },
          };
        if (kind === "model" && previous.models)
          return {
            ...previous,
            models: { ...previous.models, currentModelId: id },
          };
        return previous;
      });
    } finally {
      busy.current = false;
      setChanging(false);
    }
  }

  return {
    ready,
    connection,
    status,
    changing,
    items,
    permissions,
    commands,
    error,
    setError,
    connect,
    disconnect,
    prompt,
    cancel,
    permission,
    setOption,
  };
}
