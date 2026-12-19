import { TimelineViewport } from "./components/TimelineViewport";
import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useAcp, type Attach, type PendingSteer } from "./hooks/useAcp";
import { useArrivals } from "./hooks/useArrivals";
import { findDraft, useCatalog } from "./hooks/useCatalog";
import { useSettings } from "./hooks/useSettings";
import {
  emptySession,
  forgetSession,
  steeringMethod,
  readSessions,
  readArchive,
  setArchived,
  saveSession,
  toolIsBackgrounded,
  toolIsRunning,
  toolParent,
  type Content,
  type Harness,
  type PromptBlock,
  type SessionReference,
  type ToolCall,
} from "./lib/acp";
import { agentSummary } from "./lib/agents";
import { ensureNotifications, notify, setBadge } from "./lib/notify";
import { liveState, sessionKey, store, type Attention, type Live } from "./lib/store";
import { parseLocalCommand, type LocalCommand } from "./lib/commands";
import { defaultCommand, sessionPickers, type Picker } from "./lib/config";
import { contentText } from "./components/prompt/AcpContent";
import { Sidebar, type SessionState as RowState } from "./components/Sidebar";
import { AgentRoster } from "./components/AgentRoster";
import { ChildComposer, ChildHeader } from "./components/ChildView";
import { CommandPalette, type PaletteItem } from "./components/CommandPalette";
import { ConnectPanel } from "./components/ConnectPanel";
import { Composer } from "./components/Composer";
import { Dock } from "./components/Dock";
import { Icon } from "./components/Icon";
import { ModelSwitchDialog } from "./components/ModelSwitchDialog";
import { PlanList, PlanStrip } from "./components/Plan";
import { QuestionForm } from "./components/QuestionForm";
import { ArchiveDialog } from "./components/ArchiveDialog";
import { SessionsDialog } from "./components/SessionsDialog";
import { TerminalsContext } from "./components/TerminalsContext";
import { ToolDetail } from "./components/ToolDetail";
import { PermissionGate, Timeline, permissionShortcuts } from "./components/Timeline";
import { formatAge, formatDuration } from "./lib/tools";

function isTyping(target: EventTarget | null) {
  return (
    target instanceof HTMLElement &&
    (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))
  );
}

function isKit(executable?: string) {
  return !!executable && executable.split(/[\\/]/).pop() === "kit";
}

const loginProviders = ["openai", "openrouter", "speakeasy", "typesafe", "anthropic"];

/** Kit's CLI reports errors with Rust's debug formatting around the message. */
function cliError(error: unknown) {
  const text = String(error);
  return /error: "(.*)" \}$/.exec(text)?.[1] ?? text;
}

function firstUserLine(blocks: { type: string; text?: string }[] | undefined) {
  const line = blocks?.find((b) => b.type === "text")?.text?.trim().split("\n")[0];
  return line && line.length > 80 ? `${line.slice(0, 79).trimEnd()}…` : line;
}

function workspaceOf(cwd: string) {
  return cwd.split(/[\\/]/).filter(Boolean).pop() ?? cwd;
}

const attentionLabels: Record<Attention["kind"], string> = {
  done: "Finished",
  failed: "Failed",
  permission: "Needs approval",
  question: "Has a question",
  exit: "Stopped",
};

interface Toast {
  id: number;
  liveId: string;
  kind: Attention["kind"];
  title: string;
  text: string;
}

function App() {
  // Which live session is on screen; the others keep running behind it.
  const [viewId, setViewId] = useState<string | null>(null);
  const viewRef = useRef(viewId);
  viewRef.current = viewId;
  const acp = useAcp(viewId);
  const [appError, setError] = useState("");
  const [toasts, setToasts] = useState<Toast[]>([]);
  const toastIds = useRef(0);
  const { settings, update: updateSettings, diffPlacement, narrow } = useSettings();
  const [references, setReferences] = useState(readSessions);
  const [archive, setArchive] = useState(readArchive);
  const [archiveOpen, setArchiveOpen] = useState(false);
  const archivedKeys = new Set(archive.map(sessionKey));
  const catalog = useCatalog(references, archivedKeys);
  const [active, setActive] = useState<SessionReference | null>(null);
  const [starting, setStarting] = useState(false);
  const [responding, setResponding] = useState<string[]>([]);
  const [selectedId, setPick] = useState<string | null>(null);
  const [viewing, setViewing] = useState<string | null>(null);
  const [panel, setPanel] = useState<"tool" | "agents">("tool");
  const [sessionsOpen, setSessionsOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [expandThoughts, setExpandThoughts] = useState(false);
  const [selectedBackground, setSelectedBackground] = useState<string | null>(null);
  const [rewound, setRewound] = useState<{ sessionId: string; content: Content[] }>();
  const [editingSteer, setEditingSteer] = useState<PendingSteer | null>(null);
  const [pickerSignal, setPickerSignal] = useState<{ category: string; nonce: number }>();
  const [now, setNow] = useState(Date.now());
  const timeline = useRef<HTMLDivElement>(null);
  const prompt = useRef<HTMLTextAreaElement>(null);
  const dock = useRef<HTMLDivElement>(null);
  const roster = useRef<HTMLDivElement>(null);
  const localId = useRef(0);
  const arrival = useArrivals(`${acp.connection?.sessionId}:${viewing ?? ""}`);
  const connected = !!acp.connection;
  const working = acp.status === "working";
  const opening = acp.status === "connecting";
  const locked = opening || acp.changing;
  const showConnect = (!connected && !opening) || starting;
  const error = appError || acp.error;
  const inline = diffPlacement === "inline";
  const child = viewing ? acp.agents[viewing] : undefined;
  const shown = child ? (acp.children[child.id] ?? emptySession()) : acp.root;
  const summary = agentSummary(acp.agents);

  const tools = shown.items.flatMap((item) => (item.kind === "tool" ? [item.tool] : []));
  const topLevel = tools.filter((tool) => !toolParent(tool));
  const selected = tools.find((tool) => tool.toolCallId === selectedId);
  const rootTools = acp.root.items.flatMap((item) => (item.kind === "tool" ? [item.tool] : []));
  const background = rootTools.filter(
    (tool) => toolIsBackgrounded(tool) && toolIsRunning(tool) && !toolParent(tool),
  );
  const firstPrompt = acp.root.items.find(
    (item) => item.kind === "message" && item.role === "user",
  );
  const firstPromptText =
    firstPrompt?.kind === "message" ? firstUserLine(firstPrompt.content) : undefined;
  const title =
    acp.root.title ??
    active?.title ??
    firstPromptText ??
    "New session";
  const attention = acp.permissions.length > 0 || acp.elicitations.length > 0;
  const activeState: RowState = attention
    ? "attention"
    : working
      ? "working"
      : connected
        ? "ready"
        : "idle";
  const live =
    working || background.length > 0 || summary.working > 0 || acp.compacting;

  useEffect(() => {
    if (!live) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [live]);

  // Selecting a stopped or vanished program must not leave ^K aimed at it.
  useEffect(() => {
    if (selectedBackground && !background.some((t) => t.toolCallId === selectedBackground))
      setSelectedBackground(null);
  });

  // Prefer the agent's title (Kit sends session_info_update); otherwise name the
  // session after its first prompt so the sidebar is readable.
  useEffect(() => {
    if (!active || active.sessionId !== acp.connection?.sessionId) return;
    if (active.draft && !firstPrompt) return;
    const fallback = firstPrompt ? firstPromptText || "Attachment" : undefined;
    const next = acp.root.title?.trim() || active.title || fallback;
    if (!next || (next === active.title && !active.draft)) return;
    const named = {
      ...active,
      draft: false,
      title: next,
      savedAt: active.draft ? new Date().toISOString() : active.savedAt,
    };
    setActive(named);
    try {
      setReferences(saveSession(named));
    } catch {
      // The title is cosmetic; keep the in-memory name.
    }
  }, [active, acp.connection, acp.root.title, firstPrompt, firstPromptText]);

  async function run(action: () => Promise<unknown>) {
    try {
      await action();
    } catch (e) {
      setError(String(e));
    }
  }

  function resetView() {
    setStarting(false);
    setPick(null);
    setViewing(null);
    setPanel("tool");
    setEditingSteer(null);
  }

  /** Puts a session that is already live on screen. */
  function showLive(id: string, reference: SessionReference) {
    viewRef.current = id;
    setViewId(id);
    setActive(reference);
    resetView();
  }

  function referenceOf(live: Live): SessionReference | undefined {
    const sessionId = live.connection?.sessionId ?? live.sessionId;
    if (!sessionId) return undefined;
    const key = sessionKey({ ...live.harness, sessionId });
    return (
      catalog.sessions.find((session) => sessionKey(session) === key) ?? {
        ...live.harness,
        sessionId,
        savedAt: new Date().toISOString(),
      }
    );
  }

  /** Starts another agent beside the ones already running, and shows it. */
  async function connect(
    harness: Harness,
    attach: Attach = "new",
    sessionId?: string,
    content?: Content[],
  ) {
    const before = { viewId: viewRef.current, active };
    const opened = store.open(harness, attach, sessionId);
    viewRef.current = opened.id;
    setViewId(opened.id);
    resetView();
    let connection;
    try {
      connection = await opened.connection;
    } catch (e) {
      // Fall back to what was on screen, unless the user has moved on since.
      if (viewRef.current === opened.id) {
        viewRef.current = before.viewId;
        setViewId(before.viewId);
        setActive(before.active);
      }
      throw e;
    }
    if (content) setRewound({ sessionId: connection.sessionId, content });
    const reference: SessionReference = {
      executable: harness.executable,
      args: harness.args,
      cwd: harness.cwd,
      additionalDirectories: harness.additionalDirectories,
      sessionId: connection.sessionId,
      draft: attach === "new" || references.some((s) =>
        s.draft && s.sessionId === connection.sessionId &&
        s.cwd === harness.cwd && s.executable === harness.executable,
      ),
      savedAt: new Date().toISOString(),
    };
    const shown = viewRef.current === opened.id;
    try {
      const saved = saveSession(reference);
      setReferences(saved);
      if (shown) setActive(saved[0]);
    } catch {
      if (shown) setActive(reference);
      setError("Connected, but the session reference could not be saved in local storage.");
    }
    catalog.refresh();
    void ensureNotifications();
    return connection;
  }

  function isActive(session: SessionReference) {
    return (
      (connected || opening) &&
      active?.sessionId === session.sessionId &&
      active.cwd === session.cwd &&
      active.executable === session.executable
    );
  }

  function resume(session: SessionReference) {
    setSessionsOpen(false);
    const live = store.find(session);
    if (live) {
      showLive(live.id, session);
      return;
    }
    setActive(session);
    void run(() => connect(session, "resume", session.sessionId));
  }

  function fork(session: SessionReference) {
    void run(async () => {
      // Kit locks a session to one process, so a live copy has to let go first.
      const live = store.find(session);
      if (live) {
        if (liveState(live) !== "ready")
          throw new Error("Wait for this session to finish before forking it.");
        await store.disconnect(live.id);
      }
      const forked = await store.open(session, "fork", session.sessionId).connection;
      // A fork opens with no replay; resuming it shows the inherited transcript.
      await store.disconnect(forked.connectionId);
      await connect(session, "resume", forked.sessionId);
    });
  }

  async function startSession(harness: Harness) {
    const draft = findDraft(references, harness);
    if (draft) {
      const live = store.find(draft);
      if (live?.connection) {
        showLive(live.id, draft);
        return live.connection;
      }
      try {
        return await connect(draft, "resume", draft.sessionId);
      } catch {
        // The harness may not persist empty sessions or support resume.
        setReferences(forgetSession(draft));
      }
    }
    return connect(harness);
  }

  function newIn(template: SessionReference) {
    void run(() => startSession(template));
  }

  function archiveSession(session: SessionReference) {
    void run(async () => {
      setArchive(setArchived(session, true));
      if (isActive(session)) await startSession(session);
    });
  }

  function send(blocks: PromptBlock[]) {
    void acp.prompt(blocks);
  }

  function choose(picker: Picker, value: string | boolean, saveDefault: boolean) {
    void run(async () => {
      if (value !== picker.currentValue) await acp.setConfigOption(picker.configId, value);
      if (saveDefault && active && typeof value === "string") {
        for (const args of defaultCommand(picker, value) ?? [])
          await invoke("kit_cli", { executable: active.executable, args });
      }
    });
  }

  function report(titleText: string, text: string, failed = false, id?: string) {
    const key = id ?? `local-${++localId.current}`;
    acp.addLocal({ kind: "local", id: key, title: titleText, text, failed });
    return key;
  }

  async function kitCommand(label: string, args: string[]) {
    if (!active || !isKit(active.executable)) {
      report(label, "This command needs Kit; the current harness does not provide it.", true);
      return;
    }
    const id = report(label, "Working…");
    try {
      const output = await invoke<string>("kit_cli", { executable: active.executable, args });
      report(label, output || "Done.", false, id);
    } catch (e) {
      report(label, cliError(e), true, id);
    }
  }

  /** A provider list is all `kit auth status` can report, one provider at a time. */
  async function signInStatus() {
    if (!active || !isKit(active.executable)) {
      report("Sign-in status", "This command needs Kit; the current harness does not provide it.", true);
      return;
    }
    const { executable } = active;
    const id = report("Sign-in status", "Working…");
    const lines = await Promise.all(
      loginProviders.map(async (provider) => {
        try {
          const text = await invoke<string>("kit_cli", { executable, args: ["auth", "status", provider] });
          return `${provider}: ${text}`;
        } catch (e) {
          return `${provider}: ${cliError(e)}`;
        }
      }),
    );
    report("Sign-in status", `${lines.join("\n")}\n\nUse /login <provider> to sign in.`, false, id);
  }

  function runLocal(command: LocalCommand) {
    if (!active) return;
    switch (command.name) {
      case "new":
        void run(async () => {
          const connection = await startSession(active);
          if (command.prompt)
            void store.prompt(connection.connectionId, [{ type: "text", text: command.prompt }]);
        });
        return;
      case "resume":
        if (!command.sessionId) setSessionsOpen(true);
        else if (command.sessionId !== active.sessionId) {
          const key = sessionKey({ ...active, sessionId: command.sessionId });
          const session = references.find((s) => sessionKey(s) === key);
          if (session) resume(session);
          else setError("No Kernel session with that ID in this workspace.");
        }
        return;
      case "sessions":
        catalog.refresh();
        setSessionsOpen(true);
        return;
      case "close":
        void run(acp.disconnect);
        return;
      case "model":
        setPickerSignal({ category: "model", nonce: Date.now() });
        return;
      case "effort": {
        const picker = acp.connection && sessionPickers(acp.connection).find((p) => p.category === "thought_level");
        if (!picker) {
          report("/effort", "This agent does not offer a reasoning-effort setting.", true);
        } else if (command.value) void run(() => acp.setConfigOption(picker.configId, command.value ?? ""));
        else setPickerSignal({ category: "thought_level", nonce: Date.now() });
        return;
      }
      case "agents":
        setPanel((previous) => (previous === "agents" ? "tool" : "agents"));
        return;
      case "usage":
        void kitCommand("Provider usage", command.provider ? ["usage", command.provider] : ["usage"]);
        return;
      case "login":
        if (command.provider)
          void kitCommand(`Sign in to ${command.provider}`, ["auth", "login", command.provider]);
        else void signInStatus();
        return;
    }
  }

  function onLocal(text: string) {
    const command = parseLocalCommand(text);
    if (!command) return false;
    runLocal(command);
    return true;
  }

  function rename(session: SessionReference, name: string) {
    const trimmed = name.trim();
    void run(async () => {
      await invoke("kit_cli", {
        executable: session.executable,
        args: ["sessions", "rename", session.sessionId, trimmed || "--clear", "--root", session.cwd],
      });
      const next = { ...session, title: trimmed || undefined };
      setReferences(saveSession(next));
      if (isActive(session)) setActive(next);
      catalog.refresh();
    });
  }

  function restore(session: SessionReference) {
    setReferences(saveSession(session));
    setArchive(setArchived(session, false));
  }

  async function remove(session: SessionReference) {
    if (isActive(session) || !archivedKeys.has(sessionKey(session))) return;
    const live = store.find(session);
    if (live) await store.disconnect(live.id);
    await invoke("acp_delete_session", {
      executable: session.executable,
      args: session.args,
      cwd: session.cwd,
      sessionId: session.sessionId,
    });
    setReferences(forgetSession(session));
    catalog.drop(session);
    setArchive(setArchived(session, false));
  }

  async function respond(requestId: string, optionId?: string) {
    setResponding((previous) => [...previous, requestId]);
    try {
      await acp.permission(requestId, optionId);
    } finally {
      setResponding((previous) => previous.filter((id) => id !== requestId));
    }
  }

  function copyLatest() {
    for (let i = acp.root.items.length - 1; i >= 0; i--) {
      const item = acp.root.items[i];
      if (item.kind === "message" && item.role === "assistant") {
        void navigator.clipboard.writeText(item.content.map(contentText).join("\n\n"));
        return;
      }
    }
  }

  function detachNewest() {
    const compose = [...rootTools]
      .reverse()
      .find(
        (tool: ToolCall) =>
          (tool.name === "compose" || tool.title === "compose") &&
          toolIsRunning(tool) &&
          !toolIsBackgrounded(tool) &&
          !toolParent(tool),
      );
    if (compose) void run(() => acp.detachCompose(compose.toolCallId));
  }

  // Sessions report from the background; how loudly depends on where the user is.
  const onAttention = useRef<(event: Attention) => void>(() => {});
  onAttention.current = (event) => {
    const reference = referenceOf(event.live);
    if (reference && archivedKeys.has(sessionKey(reference))) return;
    const name = reference?.title ?? workspaceOf(event.live.harness.cwd);
    const viewed = event.live.id === viewRef.current;
    if (event.kind === "exit" && viewed) setError(event.text);
    const focused = document.hasFocus();
    if (focused && viewed) return;
    if (!focused) {
      if (settings.notifications)
        void notify(`${attentionLabels[event.kind]} · ${name}`, event.text);
      return;
    }
    const id = ++toastIds.current;
    setToasts((previous) => [
      ...previous.slice(-3),
      { id, liveId: event.live.id, kind: event.kind, title: name, text: event.text },
    ]);
    setTimeout(() => setToasts((previous) => previous.filter((t) => t.id !== id)), 8000);
  };
  useEffect(() => {
    store.onAttention = (event) => onAttention.current(event);
    return () => {
      store.onAttention = undefined;
    };
  }, []);

  const shortcuts = useRef<(event: KeyboardEvent) => void>(() => {});
  shortcuts.current = (event) => {
    if (archiveOpen) return;
    const command = event.metaKey || event.ctrlKey;
    const key = event.key.toLowerCase();
    if (command && key === "k") {
      event.preventDefault();
      setPaletteOpen((value) => !value);
      return;
    }
    if (command && event.key === "\\") {
      event.preventDefault();
      updateSettings({ sidebarHidden: !settings.sidebarHidden });
      return;
    }
    if (command && key === "n") {
      event.preventDefault();
      setStarting(true);
      return;
    }
    if (event.key === "Escape" && child) {
      setViewing(null);
      return;
    }
    if (command && key === "j") {
      event.preventDefault();
      nextWaiting();
      return;
    }
    if (event.key === "Escape" && starting && (connected || opening)) {
      setStarting(false);
      return;
    }
    if (event.key === "F2") {
      event.preventDefault();
      dock.current?.querySelector<HTMLElement>("[data-steer]")?.focus();
      return;
    }
    if (event.metaKey && key === "b") {
      event.preventDefault();
      detachNewest();
      return;
    }
    if (event.ctrlKey && !event.metaKey) {
      if (key === "t") {
        event.preventDefault();
        setExpandThoughts((value) => !value);
        return;
      }
      if (key === "r") {
        event.preventDefault();
        setPanel((previous) => (previous === "agents" ? "tool" : "agents"));
        return;
      }
      if (key === "g") {
        event.preventDefault();
        setPanel("agents");
        requestAnimationFrame(() => roster.current?.querySelector<HTMLElement>("button")?.focus());
        return;
      }
      if (key === "o") {
        event.preventDefault();
        setPick(selectedId ? null : (topLevel[topLevel.length - 1]?.toolCallId ?? null));
        return;
      }
      if (key === "y") {
        event.preventDefault();
        copyLatest();
        return;
      }
      if (key === "k" && selectedBackground) {
        event.preventDefault();
        void run(() => acp.cancelBackground(selectedBackground));
        return;
      }
      if (event.key === "Home" || event.key === "End") {
        event.preventDefault();
        const node = timeline.current;
        if (node) node.scrollTop = event.key === "Home" ? 0 : node.scrollHeight;
        return;
      }
    }
    if (event.key === "PageUp" || event.key === "PageDown") {
      const node = timeline.current;
      if (node) {
        event.preventDefault();
        node.scrollBy({ top: (event.key === "PageUp" ? -0.8 : 0.8) * node.clientHeight });
      }
      return;
    }
    if (command || event.altKey || isTyping(event.target)) return;
    const permission = acp.permissions[0];
    if (permission && !responding.includes(permission.requestId)) {
      const index = permissionShortcuts(permission).indexOf(event.key.toUpperCase());
      if (index >= 0) {
        event.preventDefault();
        void run(() => respond(permission.requestId, permission.options[index].optionId));
        return;
      }
    }
    // Typing anywhere lands in the prompt.
    if (event.key.length === 1 && event.key !== " ") prompt.current?.focus();
  };
  useEffect(() => {
    const listener = (event: KeyboardEvent) => shortcuts.current(event);
    window.addEventListener("keydown", listener);
    return () => window.removeEventListener("keydown", listener);
  }, []);

  const statusLabel = attention
    ? acp.permissions.length
      ? "Awaiting approval"
      : "Question waiting"
    : acp.compacting
      ? "Compacting"
      : working
        ? "Working"
        : acp.status === "connecting"
          ? "Connecting"
          : acp.status === "disconnecting"
            ? "Disconnecting"
            : "Ready";
  const agent = acp.connection?.info;
  const showInspector = connected && !showConnect && !inline;
  const plan = shown.plans[shown.plans.length - 1];
  const question = acp.elicitations[0];
  const agentName = (sessionId: string) => acp.agents[sessionId]?.name ?? sessionId;
  const gates = child ? acp.permissions.filter((p) => p.sessionId === child.id) : acp.permissions;
  const stateOf = (session: SessionReference): RowState =>
    acp.summaries.get(sessionKey(session)) ?? "idle";
  const waiting = [...acp.summaries].filter(
    ([key, state]) => !archivedKeys.has(key) && (state === "attention" || state === "unread"),
  ).length;

  useEffect(() => setBadge(waiting), [waiting]);

  /** Jumps to a session that wants the user: approvals first, then finished work. */
  function nextWaiting() {
    const pick = (wanted: RowState) =>
      catalog.sessions.find((session) => stateOf(session) === wanted && !isActive(session));
    const next = pick("attention") ?? pick("unread");
    if (next) resume(next);
  }

  function paletteItems(): PaletteItem[] {
    const { workspaces } = catalog;
    const action = (label: string, run: () => void, hint?: string): PaletteItem => ({
      id: `action:${label}`,
      group: "Actions",
      label,
      hint,
      run,
    });
    return [
      action("Archived sessions", () => setArchiveOpen(true)),
      action("New session…", () => setStarting(true), "⌘N"),
      ...[...workspaces.values()].map((template) =>
        action(`New session in ${workspaceOf(template.cwd)}`, () => newIn(template)),
      ),
      ...(connected && !showConnect
        ? [
            action("Choose model", () => setPickerSignal({ category: "model", nonce: Date.now() })),
            action("Browse this workspace's sessions", () => {
              catalog.refresh();
              setSessionsOpen(true);
            }),
            action("Show or hide the agent roster", () => setPanel((p) => (p === "agents" ? "tool" : "agents")), "⌃R"),
            action("Expand or fold thoughts", () => setExpandThoughts((value) => !value), "⌃T"),
            action("Copy the last reply", copyLatest, "⌃Y"),
            action("Disconnect", () => void run(acp.disconnect)),
          ]
        : []),
      ...(waiting ? [action("Next session waiting on you", nextWaiting, "⌘J")] : []),
      action(settings.sidebarHidden ? "Show sidebar" : "Hide sidebar", () => updateSettings({ sidebarHidden: !settings.sidebarHidden }), "⌘\\"),
      ...(narrow
        ? []
        : [
            action(inline ? "Show diffs in the inspector" : "Show diffs inline", () =>
              updateSettings({ diffPlacement: inline ? "inspector" : "inline" }),
            ),
          ]),
      ...(["system", "dark", "light"] as const)
        .filter((theme) => theme !== settings.theme)
        .map((theme) => action(`Theme: ${theme}`, () => updateSettings({ theme }))),
      ...catalog.sessions.map((session) => ({
        id: `session:${session.cwd}:${session.sessionId}`,
        group: workspaceOf(session.cwd),
        label: session.title ?? `Session ${session.sessionId.slice(0, 8)}`,
        detail: session.cwd,
        hint: isActive(session)
          ? "open"
          : stateOf(session) === "idle"
            ? formatAge(session.savedAt)
            : stateOf(session),
        run: () => resume(session),
      })),
    ];
  }
  const rosterView = (
    <div ref={roster}>
      <AgentRoster
        agents={acp.agents}
        selected={viewing}
        now={now}
        onSelect={(id) => {
          setViewing(id);
          setPick(null);
        }}
      />
    </div>
  );

  return (
    <TerminalsContext.Provider value={shown.terminals}>
      <div
        className={[
          "app",
          showInspector && "has-inspector",
          settings.sidebarHidden && "no-sidebar",
        ]
          .filter(Boolean)
          .join(" ")}
      >
        {!settings.sidebarHidden && (
          <Sidebar
            sessions={catalog.sessions}
            workspaces={catalog.workspaces}
            active={connected || opening ? active : null}
            stateOf={stateOf}
            disabled={!acp.ready || opening}
            footer={`${agent ? `${agent.name} ${agent.version}` : "acp v2"} · ${acp.liveCount} live`}
            settings={settings}
            onSettings={updateSettings}
            onNew={() => setStarting(true)}
            onNewIn={newIn}
            onPalette={() => setPaletteOpen(true)}
            onHide={() => updateSettings({ sidebarHidden: true })}
            onResume={resume}
            onRename={rename}
            onFork={fork}
            onShowArchive={() => setArchiveOpen(true)}
            onArchive={archiveSession}
          />
        )}

        <main className="main">
          {settings.sidebarHidden && (
            <button
              className="tool sidebar-show"
              title="Show sidebar (⌘\)"
              aria-label="Show sidebar"
              onClick={() => updateSettings({ sidebarHidden: false })}
            >
              <Icon name="sidebar" />
            </button>
          )}
          {(acp.storage.pending || acp.storage.exhausted) && (
            <div className="client-error" role="status">
              <span>
                Kit cannot write to disk and is holding changes in memory. Keep it running and free
                disk space; restarting now can lose them.
              </span>
            </div>
          )}
          {error && (
            <div className="client-error" role="alert">
              <span>{error}</span>
              <button
                className="quiet"
                aria-label="Dismiss error"
                onClick={() => {
                  setError("");
                  acp.setError("");
                }}
              >
                Dismiss
              </button>
            </div>
          )}

          {showConnect ? (
            <ConnectPanel
              key={active?.cwd ?? references[0]?.cwd ?? ""}
              defaultCwd={active?.cwd ?? references[0]?.cwd ?? ""}
              recent={[...catalog.workspaces.keys()].slice(0, 6)}
              locked={false}
              ready={acp.ready}
              connecting={false}
              onStart={startSession}
              onClose={connected || opening ? () => setStarting(false) : undefined}
              run={run}
            />
          ) : opening ? (
            <div className="opening" role="status" data-tauri-drag-region>
              <span className="spin" />
              <span>
                {active && store.get(viewId ?? "")?.sessionId === active.sessionId
                  ? `Resuming ${active.title ?? "session"}`
                  : "Starting a session"}
              </span>
              <small>{store.get(viewId ?? "")?.harness.cwd}</small>
            </div>
          ) : (
            <>
              {child ? (
                <ChildHeader agent={child} onBack={() => setViewing(null)} />
              ) : (
                <header className="session-header" data-tauri-drag-region>
                  <div className="session-title" data-tauri-drag-region>
                    <h1 data-tauri-drag-region>{title}</h1>
                    <span>
                      {active?.cwd} ·{" "}
                      <button
                        className="session-id"
                        title="Copy the command that resumes this session in the terminal"
                        onClick={() =>
                          void navigator.clipboard.writeText(
                            `kit tui --root ${active?.cwd} --resume ${acp.connection?.sessionId}`,
                          )
                        }
                      >
                        {acp.connection?.sessionId.slice(0, 12)}
                      </button>
                    </span>
                  </div>
                  <div className="session-actions">
                    <span className={`status ${activeState}`}>
                      <i />
                      {statusLabel}
                    </span>
                    {!narrow && (
                      <button
                        className={inline ? "tool" : "tool on"}
                        title={inline ? "Show the inspector" : "Hide the inspector"}
                        aria-label="Toggle inspector"
                        aria-pressed={!inline}
                        onClick={() => updateSettings({ diffPlacement: inline ? "inspector" : "inline" })}
                      >
                        <Icon name="panel" />
                      </button>
                    )}
                    <button
                      className="quiet"
                      disabled={acp.status === "connecting"}
                      onClick={() => void run(acp.disconnect)}
                    >
                      Disconnect
                    </button>
                  </div>
                  {inline && plan && <PlanStrip plan={plan} />}
                </header>
              )}

              <TimelineViewport
                key={JSON.stringify([acp.connection?.sessionId, viewing])}
                viewport={timeline}
                items={shown.items}
              >
                <div className="column">
                  {shown.items.length === 0 && acp.permissions.length === 0 && (
                    <div className="empty">
                      <h2>{child ? "No activity yet" : "What are we working on?"}</h2>
                      <p className="hint">
                        {child
                          ? "This agent's history appears here as it runs."
                          : `Tool calls, diffs, and permission requests show up here as ${agent?.title ?? agent?.name ?? "the harness"} works.`}
                      </p>
                      {!child && (
                        <ul className="tips">
                          <li>
                            <kbd>/</kbd> commands
                          </li>
                          <li>
                            <kbd>@</kbd> files
                          </li>
                          <li>
                            <kbd>⇧↵</kbd> new line
                          </li>
                          <li>
                            <kbd>⌘K</kbd> search
                          </li>
                        </ul>
                      )}
                    </div>
                  )}
                  <Timeline
                    state={shown}
                    onRewind={
                      !child && !locked && acp.status === "ready" && active &&
                      active.sessionId === acp.connection?.sessionId &&
                      acp.connection.capabilities?.session?.fork &&
                      acp.connection.capabilities._meta?.["kit/fork/replay"]
                        ? (rewind, content) => void run(() => connect(active, { rewind }, active.sessionId, content))
                        : undefined
                    }
                    cwd={active?.cwd}
                    selectedId={selectedId}
                    inline={inline}
                    expandThoughts={expandThoughts}
                    now={now}
                    arrival={arrival}
                    onSelect={(id) => setPick(inline && id === selectedId ? null : id)}
                  />
                  {!child && working && acp.permissions.length === 0 && (
                    <div className="turn-live" role="status">
                      <span className="spin" />
                      <span>{acp.compacting ? "Compacting context" : "Working"}</span>
                      {acp.root.turnStartedAt !== undefined && (
                        <time>{formatDuration(now - acp.root.turnStartedAt)}</time>
                      )}
                    </div>
                  )}
                </div>
              </TimelineViewport>

              {gates.length > 0 && (
                <div className="pending">
                  {gates.map((permission) => (
                    <PermissionGate
                      key={permission.requestId}
                      permission={permission}
                      cwd={active?.cwd}
                      from={
                        permission.sessionId !== acp.connection?.sessionId
                          ? agentName(permission.sessionId)
                          : undefined
                      }
                      disabled={responding.includes(permission.requestId)}
                      onRespond={(optionId) => void run(() => respond(permission.requestId, optionId))}
                    />
                  ))}
                </div>
              )}

              {child ? (
                <ChildComposer agent={child} onSteer={(text) => acp.steerAgent(child, text)} />
              ) : (
                <>
                  {acp.modelSwitch && (
                    <ModelSwitchDialog
                      pending={acp.modelSwitch}
                      busy={acp.changing}
                      onResolve={(action) => void run(() => acp.resolveModelSwitch(action))}
                    />
                  )}
                  {question && (
                    <QuestionForm
                      key={question.requestId}
                      request={question}
                      from={
                        question.sessionId && question.sessionId !== acp.connection?.sessionId
                          ? agentName(question.sessionId)
                          : undefined
                      }
                      onAnswer={(response) =>
                        void run(() => acp.answerElicitation(question.requestId, response))
                      }
                    />
                  )}
                  <Dock
                    background={background}
                    selectedBackground={selectedBackground}
                    steers={acp.steers}
                    summary={
                      inline && summary.total
                        ? `${summary.total} agent${summary.total === 1 ? "" : "s"} · ${summary.working} working · ${summary.idle} idle`
                        : undefined
                    }
                    now={now}
                    focusRef={dock}
                    onSelectBackground={setSelectedBackground}
                    onStopBackground={(id) => void run(() => acp.cancelBackground(id))}
                    onEditSteer={setEditingSteer}
                    onRemoveSteer={(id) => void run(() => acp.revokeSteer(id))}
                    onLeave={() => prompt.current?.focus()}
                    onSummary={() => setPanel((p) => (p === "agents" ? "tool" : "agents"))}
                  />
                  {inline && panel === "agents" && rosterView}
                  {acp.connection && active && active.sessionId === acp.connection.sessionId && (
                    <Composer
                      key={sessionKey(active)}
                      initialContent={rewound?.sessionId === active.sessionId ? rewound.content : undefined}
                      onRestored={() => setRewound(undefined)}
                      draftKey={active.draft
                        ? `kernel.workspace-draft.v1:${JSON.stringify([active.executable, active.cwd])}`
                        : `kernel.draft.v1:${active.sessionId}`}
                      connection={acp.connection}
                      cwd={active?.cwd}
                      status={acp.status}
                      locked={locked}
                      steering={steeringMethod(acp.connection) !== null}
                      commands={acp.root.commands}
                      usage={acp.root.usage}
                      turnStartedAt={acp.root.turnStartedAt}
                      pickerSignal={pickerSignal}
                      canSaveDefault={isKit(active?.executable)}
                      editing={editingSteer}
                      inputRef={prompt}
                      onSend={send}
                      onSteer={acp.steer}
                      onLocal={onLocal}
                      onCancel={() => void run(acp.cancel)}
                      onPick={choose}
                      onSaveEdit={acp.replaceSteer}
                      onEndEdit={() => setEditingSteer(null)}
                      searchFiles={acp.searchFiles}
                      onError={setError}
                    />
                  )}
                </>
              )}
            </>
          )}
        </main>

        {showInspector && (
          <aside className="inspector" aria-label="Inspector">
            <div className="inspector-tabs" role="tablist">
              <button
                role="tab"
                aria-selected={panel === "tool"}
                className={panel === "tool" ? "on" : undefined}
                onClick={() => setPanel("tool")}
              >
                Tool
              </button>
              <button
                role="tab"
                aria-selected={panel === "agents"}
                className={panel === "agents" ? "on" : undefined}
                onClick={() => setPanel("agents")}
              >
                Agents{summary.total ? ` ${summary.total}` : ""}
              </button>
            </div>
            {panel === "agents" ? (
              <div className="inspector-scroll">{rosterView}</div>
            ) : selected ? (
              <ToolDetail
                key={selected.toolCallId}
                tool={selected}
                cwd={active?.cwd}
                variant="inspector"
              />
            ) : (
              <div className="tool-detail">
                <p className="hint pad">Select a tool call to see its diff, input, and output.</p>
              </div>
            )}
            {panel === "tool" && plan && <PlanList plan={plan} />}
          </aside>
        )}

        {toasts.length > 0 && (
          <div className="toasts">
            {toasts.map((toast) => (
              <button
                key={toast.id}
                className={`toast ${toast.kind}`}
                onClick={() => {
                  setToasts((previous) => previous.filter((t) => t.id !== toast.id));
                  const live = store.get(toast.liveId);
                  const reference = live && referenceOf(live);
                  if (live && reference) showLive(live.id, reference);
                }}
              >
                <span className="cap">{attentionLabels[toast.kind]}</span>
                <strong>{toast.title}</strong>
                {toast.text && <span>{toast.text}</span>}
              </button>
            ))}
          </div>
        )}
        {paletteOpen && (
          <CommandPalette items={paletteItems()} onClose={() => setPaletteOpen(false)} />
        )}
        {archiveOpen && (
          <ArchiveDialog
            sessions={archive}
            isActive={isActive}
            onRestore={restore}
            onDelete={remove}
            onClose={() => setArchiveOpen(false)}
          />
        )}
        {sessionsOpen && active && (
          <SessionsDialog
            sessions={catalog.sessions.filter((s) => s.cwd === active.cwd)}
            activeId={acp.connection?.sessionId}
            canRename={isKit(active.executable)}
            onResume={resume}
            onRename={rename}
            onClose={() => setSessionsOpen(false)}
          />
        )}
      </div>
    </TerminalsContext.Provider>
  );
}
export default App;

