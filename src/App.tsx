import { agentNotice } from "./lib/agentMessage";
import { SessionManagement } from "./lib/management";
import { machine } from "./lib/mesh";
import { destinationHarness, environmentHarness, environmentPrompt, prepareEnvironment } from "./lib/workspaces";
import { workspaceName } from "./lib/workspaceIdentity";
import { EnvironmentChanges } from "./components/EnvironmentChanges";
import { useMachines } from "./components/Machines";
import { availableCommands, catalogFeatures } from "./lib/kernel";
import { harnessName } from "./lib/registry";
import { TimelineViewport, type TimelinePosition } from "./components/TimelineViewport";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { branchPoints, conversationKey, conversations, newBranch } from "./lib/branches";
import { deleteRemote, providerAction, renameRemote, savePreference } from "./lib/harnessActions";
import { useKernel, type Attach, type PendingSteer } from "./hooks/useKernel";
import { useArrivals } from "./hooks/useArrivals";
import { combineCatalogs, findDraft, useCatalog } from "./hooks/useCatalog";
import { useSettings } from "./hooks/useSettings";
import {
  emptySession,
  dropSession,
  readSessions,
  readArchive,
  sessionGone,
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
import { ensureNotifications, listenForThreadClicks, notify, setBadge, type ThreadTarget } from "./lib/notify";
import { hostStore, liveState, missingSession, sessionKey, store as selectedStore, type Attention, type Live } from "./lib/store";
import { parseLocalCommand, type LocalCommand } from "./lib/commands";
import { captureOptions, isModel, type Profile } from "./lib/profiles";
import { ConfigPicker } from "./components/ConfigPicker";
import { sessionPickers, type Picker } from "./lib/config";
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
import { PermissionGate, Timeline, type ScrollToTurn, permissionShortcuts } from "./components/Timeline";
import { formatAge, formatDuration } from "./lib/tools";

function isTyping(target: EventTarget | null) {
  return (
    target instanceof HTMLElement &&
    (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))
  );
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

function ThreadToast({ toast, dismiss, onOpen }: {
  toast: Toast;
  dismiss: (id: number) => void;
  onOpen: () => void;
}) {
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  useEffect(() => {
    if (hovered || focused) return;
    const timer = window.setTimeout(() => dismiss(toast.id), 8000);
    return () => window.clearTimeout(timer);
  }, [toast.id, dismiss, hovered, focused]);

  return (
    <div
      className={`toast ${toast.kind}`}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
    >
      <button className="toast-open" onClick={() => {
        dismiss(toast.id);
        onOpen();
      }}>
        <span className="cap">{attentionLabels[toast.kind]}</span>
        <strong>{toast.title}</strong>
        {toast.text && <span>{toast.text}</span>}
      </button>
      <button className="tool toast-close" aria-label="Dismiss notification" onClick={() => dismiss(toast.id)}>
        <Icon name="x" />
      </button>
    </div>
  );
}

// iOS shrinks only the visual viewport when the keyboard opens. Track the
// visible rectangle so the prompt and any open sheet stay above the keyboard.
function useKeyboardViewport() {
  useLayoutEffect(() => {
    const viewport = window.visualViewport;
    if (!viewport || !matchMedia("(pointer: coarse)").matches) return;
    const style = document.documentElement.style;
    function resize() {
      if (!viewport || viewport.scale !== 1) return;
      style.setProperty("--visible-height", `${viewport.height}px`);
      style.setProperty("--visible-top", `${viewport.offsetTop}px`);
    }
    resize();
    viewport.addEventListener("resize", resize);
    viewport.addEventListener("scroll", resize);
    return () => {
      viewport.removeEventListener("resize", resize);
      viewport.removeEventListener("scroll", resize);
      style.removeProperty("--visible-height");
      style.removeProperty("--visible-top");
    };
  }, []);
}

// Bind once, before MachineRoot selects a remote viewer. Local agents keep running.
const localStore = selectedStore;
const management = new SessionManagement(localStore);

function App() {
  const store = selectedStore;
  const machines = useMachines();
  const host = machine;
  function checkMachine() {
    if (store !== selectedStore) throw new Error("Machine changed during this action.");
  }
  useKeyboardViewport();
  // Which live session is on screen; the others keep running behind it.
  const [viewId, setViewId] = useState<string | null>(null);
  const viewRef = useRef(viewId);
  viewRef.current = viewId;
  const liveKernel = useKernel(viewId);
  const offline = !!host && !machines.online(host);
  // Preserve the timeline and mounted composer (including pending uploads)
  // until the replacement viewer has replayed the selected session.
  const [snapshot, setSnapshot] = useState<typeof liveKernel | null>(null);
  const [resumeError, setResumeError] = useState("");
  // The transcript on screen is all that is left; its harness deleted the session.
  const [deleted, setDeleted] = useState(false);
  const previous = useRef({ store, kernel: liveKernel });
  const replaced = !!host && previous.current.store !== store;
  const kernel = snapshot ?? (replaced ? previous.current.kernel : liveKernel);
  const interrupted = offline || replaced || !!snapshot;
  useLayoutEffect(() => { previous.current = { store, kernel: liveKernel }; });
  const [appError, setError] = useState("");
  const [toasts, setToasts] = useState<Toast[]>([]);
  const toastIds = useRef(0);
  const dismissToast = useCallback((id: number) => {
    setToasts((previous) => previous.filter((toast) => toast.id !== id));
  }, []);
  const { settings, update: updateSettings, diffPlacement, narrow } = useSettings();
  useLayoutEffect(() => {
    localStore.managementEnabled = settings.management;
  }, [settings.management]);
  // A drawer is transient: rotating the phone shouldn't change desktop settings.
  const [drawerOpen, setDrawerOpen] = useState(false);
  const sidebarHidden = narrow ? !drawerOpen : settings.sidebarHidden;
  function setSidebarHidden(hidden: boolean) {
    if (narrow) setDrawerOpen(!hidden);
    else updateSettings({ sidebarHidden: hidden });
  }
  useEffect(() => {
    if (!narrow) setDrawerOpen(false);
    else if (machines.showSessions) {
      setDrawerOpen(true);
      machines.setShowSessions(false);
    }
  }, [narrow, machines.showSessions]);
  const [references, setReferences] = useState(() => readSessions());
  const [archive, setArchive] = useState(() => readArchive());
  useEffect(() => {
    const updated = readSessions(host);
    const archived = readArchive(host);
    setArchive(previous => JSON.stringify(archived) === JSON.stringify(previous) ? previous : archived);
    setReferences(previous => JSON.stringify(updated) === JSON.stringify(previous) ? previous : updated);
  }, [machines.revision, host]);
  const [archiveOpen, setArchiveOpen] = useState(false);
  const archivedConversations = new Set(archive.map(conversationKey));
  const archivedKeys = new Set(archive.map(sessionKey));
  for (const session of references) {
    if (archivedConversations.has(conversationKey(session))) archivedKeys.add(sessionKey(session));
  }
  // Non-resumable harnesses have no saved reference after a desktop restart.
  const catalogReferences = [...references];
  const known = new Set(references.map(sessionKey));
  for (const live of store.all()) {
    if (!live.connection) continue;
    const reference = { ...live.harness, sessionId: live.connection.sessionId };
    if (!known.has(sessionKey(reference))) catalogReferences.push({
      ...reference, features: live.connection.features, savedAt: new Date(live.touchedAt).toISOString(),
    });
  }
  const currentCatalog = useCatalog(conversations(catalogReferences).filter((s) =>
    catalogFeatures(s).resume || !!store.find(s),
  ), archivedKeys);
  const catalog = combineCatalogs(currentCatalog, host, machines.hosts, machines.filter);
  const [active, setActive] = useState<SessionReference | null>(null);
  useLayoutEffect(() => {
    if (!offline && !replaced) return;
    if (kernel.connection && active?.sessionId === kernel.connection.sessionId) setSnapshot(kernel);
    setResumeError("");
  }, [offline, store]);

  useEffect(() => {
    if (offline || !snapshot || !active || !liveKernel.ready || resumeError) return;
    if (!catalogFeatures(active).resume) {
      setResumeError("This harness can’t resume a disconnected session.");
      return;
    }
    // Reattach by session ID only. Never retry a send, permission, or launch.
    const opened = store.open(active, "resume", active.sessionId);
    let cancelled = false;
    void opened.connection.then(connection => {
      if (cancelled || store !== selectedStore) return;
      if (connection.sessionId !== active.sessionId) {
        void store.disconnect(opened.id).catch(() => {});
        setResumeError("The host returned a different session.");
        return;
      }
      viewRef.current = opened.id;
      setViewId(opened.id);
      setSnapshot(null);
    }).catch(reason => {
      const gone = sessionGone(reason, active.sessionId);
      if (gone) forget(active);
      if (cancelled || store !== selectedStore) return;
      setDeleted(gone);
      setResumeError(gone
        ? `${harnessName(active)} no longer has this session. You can still read it here until you leave.`
        : String(reason));
    });
    return () => { cancelled = true; };
  }, [offline, snapshot, active, liveKernel.ready, store, resumeError]);

  const [starting, setStarting] = useState(false);
  const [execution, setExecution] = useState(host);
  const [preparing, setPreparing] = useState("");
  const transfer = useRef<AbortController | null>(null);
  useEffect(() => {
    setExecution(host);
    setPreparing("");
    return () => {
      transfer.current?.abort();
      transfer.current = null;
    };
  }, [viewId, host]);
  const [switchId, setSwitchId] = useState<string>();
  const [composerKey, setComposerKey] = useState(0);
  const [initialDraft, setInitialDraft] = useState<string>();
  // Only seed the first mount. A later remount must respect edits and cleared drafts.
  useEffect(() => { if (initialDraft !== undefined) setInitialDraft(undefined); }, [initialDraft]);
  const [responding, setResponding] = useState<string[]>([]);
  const [selectedId, setPick] = useState<string | null>(null);
  const [viewing, setViewing] = useState<string | null>(null);
  const [panel, setPanel] = useState<"tool" | "agents">("tool");
  const [sessionsOpen, setSessionsOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [expandThoughts, setExpandThoughts] = useState(false);
  const [selectedBackground, setSelectedBackground] = useState<string | null>(null);
  const [preview, setPreview] = useState<{
    cursor: string;
    content: Content[];
    turn: number;
    position: number;
  }>();
  const [branching, setBranching] = useState(false);
  const jump = useRef<{ key: string; turn: number } | null>(null);
  const branches = useMemo(() => active ? branchPoints(active, references) : undefined, [active, references]);
  const [editingSteer, setEditingSteer] = useState<PendingSteer | null>(null);
  useLayoutEffect(() => {
    if (!viewId || !editingSteer?.blocks) return;
    return store.holdSteer(viewId, editingSteer.id);
  }, [store, viewId, editingSteer]);
  useEffect(() => {
    if (editingSteer && !kernel.steers.some((s) => s.id === editingSteer.id)) setEditingSteer(null);
  }, [kernel.steers, editingSteer]);
  const [pickerSignal, setPickerSignal] = useState<{ category: string; nonce: number }>();
  const [now, setNow] = useState(Date.now());
  const timeline = useRef<HTMLDivElement>(null);
  const [positions] = useState(() => new Map<string, TimelinePosition>());
  const timelineKey = JSON.stringify([
    host, active?.executable, active?.cwd, kernel.connection?.sessionId ?? viewId, viewing, preview?.cursor,
  ]);
  const scrollToTurn = useRef<ScrollToTurn>(null);
  const prompt = useRef<HTMLTextAreaElement>(null);
  const dock = useRef<HTMLDivElement>(null);
  const roster = useRef<HTMLDivElement>(null);
  const localId = useRef(0);
  const arrival = useArrivals(`${viewId}:${viewing ?? ""}`);
  const connected = !!kernel.connection;
  const working = kernel.status === "working";
  const opening = kernel.status === "connecting";
  const launchId = switchId ?? (opening ? viewId : null);
  const launch = useSyncExternalStore(store.subscribe, () => launchId ? store.get(launchId) : undefined);
  const switching = switchId ? launch?.harness : undefined;
  const locked = interrupted || opening || !!switching || kernel.changing || branching;
  const launchOptions = launch?.launchPickers?.filter(picker => !switching || !isModel(picker));
  const launchMenu = launch && launchOptions?.length ? (
    <div className="launch-pickers" key={launch.id}>
      <small>Cached options · Refreshing…</small>
      {launchOptions.map(picker => (
        <ConfigPicker key={picker.configId} picker={picker} disabled={interrupted} canSaveDefault={false}
          onSelect={value => store.chooseLaunchOption(launch.id, picker.configId, value)} />
      ))}
    </div>
  ) : null;
  const showConnect = (!connected && !opening) || starting;
  const error = appError || kernel.error;
  const replacement = kernel.pendingModel && kernel.connection
    ? sessionPickers(kernel.connection).find(option => isModel(option) && option.type === "select")
    : undefined;
  const inline = diffPlacement === "inline";
  const child = viewing ? kernel.agents[viewing] : undefined;
  const shown = useMemo(() => {
    if (child) return kernel.children[child.id] ?? emptySession();
    if (preview) return { ...kernel.root, items: kernel.root.items.slice(0, preview.position) };
    return kernel.root;
  }, [child, kernel.children, kernel.root, preview]);
  const canBranch = !child && !preview && !locked && !editingSteer && !kernel.steers.length &&
    kernel.status === "ready" && active && active.sessionId === kernel.connection?.sessionId;

  useLayoutEffect(() => {
    if (!active || !jump.current || jump.current.key !== sessionKey(active)) return;
    if (scrollToTurn.current?.(jump.current.turn)) jump.current = null;
  }, [active, shown.items]);
  const summary = agentSummary(kernel.agents);
  const features = kernel.connection?.features;
  const hasRoster = features?.roster || summary.total > 0;
  const commands = kernel.connection ? availableCommands(kernel.connection, !!summary.total) : [];

  const tools = shown.items.flatMap((item) => (item.kind === "tool" ? [item.tool] : []));
  const topLevel = tools.filter((tool) => !toolParent(tool));
  const selected = tools.find((tool) => tool.toolCallId === selectedId);
  const rootTools = kernel.root.items.flatMap((item) => (item.kind === "tool" ? [item.tool] : []));
  const background = rootTools.filter(
    (tool) => toolIsBackgrounded(tool) && toolIsRunning(tool) && !toolParent(tool),
  );
  const firstPrompt = kernel.root.items.find(
    (item) => item.kind === "message" && item.role === "user" && !agentNotice(item),
  );
  const firstPromptText =
    firstPrompt?.kind === "message" ? firstUserLine(firstPrompt.content) : undefined;
  const title =
    (active?.branch ? active.title : kernel.root.title) ??
    active?.title ??
    firstPromptText ??
    "New session";
  const attention = kernel.permissions.length > 0 || kernel.elicitations.length > 0;
  const activeState: RowState = attention
    ? "attention"
    : working
      ? "working"
      : connected
        ? "ready"
        : "idle";
  const live =
    working || background.length > 0 || summary.working > 0 || kernel.compacting;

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
    if (interrupted || !active || active.sessionId !== kernel.connection?.sessionId) return;
    if (active.branch || (active.draft && !firstPrompt)) return;
    const fallback = firstPrompt ? firstPromptText || "Attachment" : undefined;
    const next = kernel.root.title?.trim() || active.title || fallback;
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
  }, [active, kernel.connection, kernel.root.title, firstPrompt, firstPromptText]);

  async function run(action: () => Promise<unknown>) {
    try {
      await action();
    } catch (e) {
      setError(String(e));
    }
  }

  function resetView() {
    setSnapshot(null);
    setResumeError("");
    setDeleted(false);
    setPickerSignal(undefined);
    setSwitchId(undefined);
    setInitialDraft(undefined);
    setPreview(undefined);
    setStarting(false);
    setPick(null);
    setViewing(null);
    setPanel("tool");
    setEditingSteer(null);
  }

  /** Puts a session that is already live on screen. */
  function showLive(id: string, reference: SessionReference, inPlace = false) {
    if (!inPlace) setComposerKey(key => key + 1);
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
      references.find((session) => sessionKey(session) === key) ?? {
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
    inPlace = false,
    profile?: Profile,
  ) {
    const before = { viewId: viewRef.current, active };
    const opened = store.open(harness, attach, sessionId, profile?.options);
    // A harness switch has a usable frame. Keep it until ACP has a replacement.
    if (inPlace) setSwitchId(opened.id);
    else {
      viewRef.current = opened.id;
      setViewId(opened.id);
      resetView();
    }
    let connection;
    try {
      connection = await opened.connection;
      checkMachine();
    } catch (e) {
      // Fall back to what was on screen, unless the user has moved on since.
      if (viewRef.current === opened.id) {
        viewRef.current = before.viewId;
        setViewId(before.viewId);
        setActive(before.active);
      }
      throw e;
    } finally {
      if (inPlace) setSwitchId(current => current === opened.id ? undefined : current);
    }
    const reference: SessionReference = {
      workspaceId: harness.workspaceId,
      workspaceName: harness.workspaceName,
      environmentId: harness.environmentId,
      harnessId: harness.harnessId,
      parentKey: attach === "new" ? undefined : harness.parentKey,
      features: {
        rename: connection.features.rename,
        resume: connection.features.resume,
        list: connection.features.list,
        fork: connection.features.fork,
        delete: connection.features.delete,
      },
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
    let savedReference = reference;
    try {
      const saved = saveSession(reference);
      setReferences(saved);
      savedReference = saved[0];
    } catch {
      setError("Connected, but the session reference could not be saved in local storage.");
    }
    if (inPlace && viewRef.current === viewId) showLive(opened.id, savedReference, true);
    else if (viewRef.current === opened.id) setActive(savedReference);
    catalog.refresh();
    void ensureNotifications();
    return connection;
  }

  // Transport changes remount this view. Wait for the new store’s event
  // listener before opening a session, and consume the intent only once.
  useEffect(() => {
    const next = machines.action.current;
    if (!kernel.ready || !next || next.session.host !== host) return;
    machines.action.current = undefined;
    switch (next.kind) {
      case "resume": resume(next.session); break;
      case "launch": void run(() => startSession(next.session, false, next.profile)); break;
      case "fork": fork(next.session); break;
      case "archive": archiveSession(next.session); break;
      case "rename": rename(next.session, next.name ?? ""); break;
    }
  }, [kernel.ready, machines.revision]);

  function route(session: SessionReference, kind: "resume" | "fork" | "archive" | "rename", name?: string) {
    const target = session.host ?? host;
    if (!machines.online(target)) setError(`${machines.label(target)} is offline.`);
    else if (target === host) return false;
    else machines.choose(target, { kind, session, name });
    return true;
  }

  function isActive(session: SessionReference) {
    return (
      (connected || opening) &&
      (session.host === undefined || session.host === host) &&
      active?.sessionId === session.sessionId &&
      active.cwd === session.cwd &&
      active.executable === session.executable
    );
  }

  /** Storage is per host, so this is safe after the user switches machines. */
  function forget(session: SessionReference) {
    const { references, archive } = dropSession(session, host);
    if (store !== selectedStore) return;
    setReferences(references);
    setArchive(archive);
    catalog.drop(session);
  }

  /** Forgets a session only when its harness says it is gone. */
  async function openStored<T>(session: SessionReference, action: () => Promise<T>) {
    try {
      return await action();
    } catch (error) {
      if (!sessionGone(error, session.sessionId)) throw error;
      forget(session);
      throw `${harnessName(session)} no longer has ${session.title ? `“${session.title}”` : "this session"}, so it was removed from the list.`;
    }
  }

  function resume(session: SessionReference) {
    if (route(session, "resume")) return;
    setSessionsOpen(false);
    const live = store.find(session);
    if (live) {
      if (session.branch) {
        try {
          setReferences(saveSession(session));
        } catch {
          setError("Could not save the selected version.");
          return;
        }
      }
      showLive(live.id, session);
      return;
    }
    if (!catalogFeatures(session).resume) {
      setError(`${harnessName(session)} cannot reopen closed sessions.`);
      return;
    }
    void run(() => openStored(session, () => connect(session, "resume", session.sessionId)));
  }

  function fork(session: SessionReference) {
    if (route(session, "fork")) return;
    if (!catalogFeatures(session).fork) return;
    void run(async () => {
      // Kit locks a session to one process, so a live copy has to let go first.
      const live = store.find(session);
      if (live) {
        if (liveState(live) !== "ready")
          throw new Error("Wait for this session to finish before forking it.");
        await store.disconnect(live.id);
      }
      checkMachine();
      const forked = await openStored(session, () => store.open(session, "fork", session.sessionId).connection);
      // A fork opens with no replay; resuming it shows the inherited transcript.
      await store.disconnect(forked.connectionId);
      checkMachine();
      await connect(session, "resume", forked.sessionId);
    });
  }

  async function startSession(harness: Harness, inPlace = false, profile?: Profile) {
    if (profile) return connect(harness, "new", undefined, inPlace, profile);
    const draft = findDraft(references.filter(s => !archivedKeys.has(sessionKey(s))), harness);
    if (draft && !store.hasCustomSettings(draft)) {
      const live = store.find(draft);
      // A blank left open before opt-in does not have the management tools.
      if (live && store.managementEnabled && !live.management) {
        return connect(harness, "new", undefined, inPlace);
      }
      if (live?.connection) {
        showLive(live.id, draft, inPlace);
        return live.connection;
      }
      if (catalogFeatures(draft).resume) {
        try {
          return await connect(draft, "resume", draft.sessionId, inPlace);
        } catch (error) {
          checkMachine();
          if (inPlace && viewRef.current !== viewId) throw error;
          // Some harnesses advertise resume but don't persist empty sessions.
          if (sessionGone(error, draft.sessionId)) forget(draft);
        }
      }
    }
    return connect(harness, "new", undefined, inPlace);
  }

  function switchHarness(target: Harness) {
    if (locked || working || preview) return;
    setError("");
    const draft = active?.draft ? prompt.current?.value : undefined;
    void run(async () => {
      const connection = await startSession(target, true);
      if (store.get(viewRef.current ?? "")?.connection !== connection) return;
      setInitialDraft(draft);
    });
  }

  function newIn(template: SessionReference) {
    const target = template.host ?? host;
    if (!machines.online(target)) setError(`${machines.label(target)} is offline.`);
    else if (target === host) void run(() => startSession(template));
    else machines.choose(target, { kind: "launch", session: { ...template, host: target } });
  }

  function archiveSession(session: SessionReference) {
    if (route(session, "archive")) return;
    if (!catalogFeatures(session).resume) return;
    void run(async () => {
      setArchive(setArchived(session, true));
      if (isActive(session)) await startSession(session);
    });
  }

  useLayoutEffect(() => {
    management.onError = setError;
    management.onChange = archived => {
      if (host) return;
      setReferences(readSessions(""));
      setArchive(readArchive(""));
      if (archived && active && conversationKey(active) === conversationKey(archived)) {
        void run(() => startSession(archived));
      }
    };
    return () => {
      management.onError = undefined;
      management.onChange = undefined;
    };
  });

  function cancelPreview() {
    if (!active || !preview || branching) return;
    jump.current = { key: sessionKey(active), turn: preview.turn };
    setPreview(undefined);
  }

  // A blank session is a draft, not a transferable ACP process. Leave it in
  // place until a fresh harness has opened the destination's native checkout.
  async function sendElsewhere(draft: SessionReference, blocks: PromptBlock[]) {
    const source = host || machines.status.hosting;
    const destination = execution || machines.status.hosting;
    if (!source || !destination || !machines.online(execution)) {
      throw new Error("Both machines must be hosting and online to prepare a new session.");
    }
    if (!kernel.connection || !draft.draft || firstPrompt || transfer.current) throw new Error("This session has already started.");
    const options = captureOptions(kernel.connection);
    const controller = new AbortController();
    const { signal } = controller;
    transfer.current = controller;
    setError("");
    setPreparing(`Checking ${machines.label(execution)}…`);
    try {
      const choice = await destinationHarness(execution, draft);
      const environment = await prepareEnvironment({ host: source, path: draft.cwd }, destination, signal, setPreparing);
      signal.throwIfAborted();
      const harness = environmentHarness(choice, environment);
      const promptBlocks = environmentPrompt(blocks, draft.cwd, harness.cwd);
      const target = hostStore(execution);
      setPreparing(`Starting ${choice.name}…`);
      const deadline = Date.now() + 10000;
      while (!target.ready) {
        signal.throwIfAborted();
        if (Date.now() > deadline) throw new Error("Could not subscribe to session events.");
        await new Promise(resolve => setTimeout(resolve, 50));
      }
      signal.throwIfAborted();
      const opened = target.open(harness, "new", undefined, options);
      const connection = await opened.connection;
      try {
        signal.throwIfAborted();
        checkMachine();
        if (viewRef.current !== viewId) throw new Error("The draft changed during preparation.");
        const session: SessionReference = {
          ...harness, sessionId: connection.sessionId, savedAt: new Date().toISOString(),
          features: connection.features, draft: false,
          title: firstUserLine(promptBlocks) || "Attachment",
        };
        // A non-resumable draft never enters the shared catalog. Tag it here
        // too so it groups with the new environment immediately.
        saveSession({ ...draft, workspaceId: environment.workspaceId, workspaceName: environment.workspaceName }, host);
        saveSession(session, execution);
        void target.prompt(opened.id, promptBlocks).catch(error => target.setError(opened.id, String(error)));
        machines.choose(execution, { kind: "resume", session: { ...session, host: execution } });
      } catch (error) {
        void target.disconnect(opened.id).catch(() => {});
        throw error;
      }
    } finally {
      if (transfer.current === controller) {
        transfer.current = null;
        setPreparing("");
      }
    }
  }

  function send(blocks: PromptBlock[]) {
    if (!preview && active?.draft && !firstPrompt && execution !== host) return sendElsewhere(active, blocks);
    if (!preview) {
      return kernel.prompt(blocks);
    }
    if (!active || locked || kernel.status !== "ready") return;
    const cursor = kernel.root.cursors.get(preview.cursor);
    const source = kernel.root.items[preview.position];
    if (!cursor?.forkable || source?.kind !== "message" || source.id !== cursor.before) {
      setError("That rewind point is no longer available. Cancel and choose another message.");
      return;
    }
    setError("");
    setBranching(true);
    void run(async () => {
      // Keep the original composer mounted until the fork succeeds, so a rejected
      // cursor or failed connection leaves the proposed edit intact.
      const opened = store.open(active, { rewind: preview.cursor }, active.sessionId);
      const connection = await opened.connection;
      checkMachine();
      const next = {
        ...active,
        sessionId: connection.sessionId,
        title,
        draft: false,
        savedAt: new Date().toISOString(),
        branch: newBranch(active, preview.turn, references),
      };
      try {
        setReferences(saveSession(next));
      } catch (error) {
        await store.disconnect(opened.id);
        throw error;
      }
      if (viewRef.current === viewId) showLive(opened.id, next);
      void store.prompt(opened.id, blocks);
    }).finally(() => setBranching(false));
  }

  function choose(picker: Picker, value: string | boolean, saveDefault: boolean) {
    void run(async () => {
      if (value !== picker.currentValue) await kernel.setConfigOption(picker.configId, value);
      if (features?.saveDefaults && saveDefault && active && typeof value === "string") {
        checkMachine();
        await savePreference(active, picker, value);
      }
    });
  }

  function report(titleText: string, text: string, failed = false, id?: string) {
    const key = id ?? `local-${++localId.current}`;
    kernel.addLocal({ kind: "local", id: key, title: titleText, text, failed });
    return key;
  }

  async function providerCommand(label: string, command: "usage" | "login", provider?: string) {
    if (!active || !features?.providerCommands) return;
    const id = report(label, "Working…");
    try {
      const output = await providerAction(active, command, provider);
      report(label, output || "Done.", false, id);
    } catch (e) {
      report(label, String(e), true, id);
    }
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
        void run(kernel.disconnect);
        return;
      case "model":
        setPickerSignal({ category: "model", nonce: Date.now() });
        return;
      case "effort": {
        const picker = kernel.connection && sessionPickers(kernel.connection).find((p) => p.category === "thought_level");
        if (!picker) {
          report("/effort", "This agent does not offer a reasoning-effort setting.", true);
        } else if (command.value) void run(() => kernel.setConfigOption(picker.configId, command.value ?? ""));
        else setPickerSignal({ category: "thought_level", nonce: Date.now() });
        return;
      }
      case "agents":
        setPanel((previous) => (previous === "agents" ? "tool" : "agents"));
        return;
      case "usage":
        void providerCommand("Provider usage", command.name, command.provider);
        return;
      case "login":
        void providerCommand(command.provider ? `Sign in to ${command.provider}` : "Sign-in status", command.name, command.provider);
        return;
    }
  }

  function onLocal(text: string) {
    const command = parseLocalCommand(text);
    if (!command || !commands.some((item) => item.name === command.name)) return false;
    runLocal(command);
    return true;
  }

  function rename(session: SessionReference, name: string) {
    if (route(session, "rename", name)) return;
    if (!catalogFeatures(session).rename) return;
    const trimmed = name.trim();
    void run(async () => {
      await renameRemote(session, trimmed);
      checkMachine();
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
    checkMachine();
    if (catalogFeatures(session).delete) await deleteRemote(session);
    checkMachine();
    forget(session);
  }

  async function respond(requestId: string, optionId?: string, scope?: "session" | "harness") {
    setResponding((previous) => [...previous, requestId]);
    try {
      await kernel.permission(requestId, optionId, scope);
    } finally {
      setResponding((previous) => previous.filter((id) => id !== requestId));
    }
  }

  function copyLatest() {
    for (let i = kernel.root.items.length - 1; i >= 0; i--) {
      const item = kernel.root.items[i];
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
    if (compose) void run(() => kernel.detachCompose(compose.toolCallId));
  }

  const openNotification = useRef<(target: ThreadTarget) => void>(() => {});
  openNotification.current = (target) => {
    // Only open known sessions. A live ID can expire when a session hibernates.
    const live = target.host === host ? store.get(target.liveId) : undefined;
    const session = (live && referenceOf(live)) ??
      readSessions(target.host).find(s => sessionKey(s) === target.key);
    if (!session) {
      setError("This notification’s thread is no longer available.");
      return;
    }
    setPaletteOpen(false);
    setArchiveOpen(false);
    machines.setOpen(false);
    resume({ ...session, host: target.host });
  };
  useEffect(() => {
    if (!machines.status.mobile) return listenForThreadClicks(target => openNotification.current(target));
  }, [machines.status.mobile]);

  // Sessions report from the background; how loudly depends on where the user is.
  const onAttention = useRef<(event: Attention) => void>(() => {});
  onAttention.current = (event) => {
    const reference = referenceOf(event.live);
    if (reference && archivedKeys.has(sessionKey(reference))) return;
    const name = reference?.title ?? workspaceOf(event.live.harness.cwd);
    const viewed = event.live.id === viewRef.current;
    if (event.kind === "exit" && viewed) {
      if (missingSession(event.text) && kernel.connection && active?.sessionId === kernel.connection.sessionId) {
        setSnapshot(kernel);
        setResumeError(catalogFeatures(active).resume
          ? "The agent lost this session. Retry to reload its history. Nothing will be resent."
          : "The agent lost this session and cannot resume it.");
      } else setError(event.text);
    }
    const focused = document.hasFocus();
    if (focused && viewed) return;
    if (!focused) {
      if (settings.notifications)
        void notify(`${attentionLabels[event.kind]} · ${name}`, event.text, {
          host, liveId: event.live.id, key: reference && sessionKey(reference),
        });
      return;
    }
    const id = ++toastIds.current;
    setToasts((previous) => [
      ...previous.slice(-3),
      { id, liveId: event.live.id, kind: event.kind, title: name, text: event.text },
    ]);
  };
  useEffect(() => {
    store.onAttention = (event) => onAttention.current(event);
    return () => {
      store.onAttention = undefined;
    };
  }, []);

  const shortcuts = useRef<(event: KeyboardEvent) => void>(() => {});
  shortcuts.current = (event) => {
    if (archiveOpen || document.querySelector(".machine-dialog[open]")) return;
    if (narrow && drawerOpen) {
      if (event.key === "Escape" && !event.defaultPrevented) setDrawerOpen(false);
      return;
    }
    const command = event.metaKey || event.ctrlKey;
    const key = event.key.toLowerCase();
    if (command && key === "k") {
      event.preventDefault();
      setPaletteOpen((value) => !value);
      return;
    }
    if (command && event.key === "\\") {
      event.preventDefault();
      setSidebarHidden(!sidebarHidden);
      return;
    }
    if (command && key === "n") {
      event.preventDefault();
      setStarting(true);
      return;
    }
    if (interrupted) return;
    if (event.key === "Escape" && preview && !child && !starting && !paletteOpen && !sessionsOpen) {
      event.preventDefault();
      cancelPreview();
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
    if (features?.backgroundTasks && event.metaKey && key === "b") {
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
      if (hasRoster && key === "r") {
        event.preventDefault();
        setPanel((previous) => (previous === "agents" ? "tool" : "agents"));
        return;
      }
      if (hasRoster && key === "g") {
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
      if (features?.backgroundTasks && key === "k" && selectedBackground) {
        event.preventDefault();
        void run(() => kernel.cancelBackground(selectedBackground));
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
    const permission = kernel.permissions[0];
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

  const statusLabel = interrupted
    ? offline ? "Offline" : resumeError ? "Disconnected" : "Reconnecting"
    : switching ? `Starting ${harnessName(switching)}…`
    : attention
    ? kernel.permissions.length
      ? "Awaiting approval"
      : "Question waiting"
    : kernel.compacting
      ? "Compacting"
      : working
        ? "Working"
        : kernel.status === "connecting"
          ? "Connecting"
          : kernel.status === "disconnecting"
            ? "Disconnecting"
            : "Ready";
  const agent = kernel.connection?.info;
  const showInspector = connected && !showConnect && !inline;
  const plan = preview ? undefined : shown.plans[shown.plans.length - 1];
  const question = kernel.elicitations[0];
  const agentName = (sessionId: string) => kernel.agents[sessionId]?.name ?? sessionId;
  const gates = child ? kernel.permissions.filter((p) => p.sessionId === child.id) : kernel.permissions;
  const stateOf = (session: SessionReference): RowState =>
    !machines.online(session.host ?? host) ? "idle" :
    (session.host === undefined || session.host === host ? kernel.summaries.get(sessionKey(session)) : undefined)
      ?? machines.info[session.host || machines.status.hosting || ""]?.states?.[session.sessionId] ?? "idle";
  const waiting = [...kernel.summaries].filter(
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
        action(`New session in ${workspaceName(template)}`, () => newIn(template)),
      ),
      ...(connected && !showConnect
        ? [
            ...(commands.some((c) => c.name === "model")
              ? [action("Choose model", () => setPickerSignal({ category: "model", nonce: Date.now() }))] : []),
            action("Browse this workspace's sessions", () => {
              catalog.refresh();
              setSessionsOpen(true);
            }),
            ...(hasRoster ? [action("Show or hide the agent roster", () => setPanel((p) => (p === "agents" ? "tool" : "agents")), "⌃R")] : []),
            action("Expand or fold thoughts", () => setExpandThoughts((value) => !value), "⌃T"),
            action("Copy the last reply", copyLatest, "⌃Y"),
            action("Disconnect", () => void run(kernel.disconnect)),
          ]
        : []),
      ...(waiting ? [action("Next session waiting on you", nextWaiting, "⌘J")] : []),
      action(sidebarHidden ? "Show sidebar" : "Hide sidebar", () => setSidebarHidden(!sidebarHidden), "⌘\\"),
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
        id: `session:${session.host}:${sessionKey(session)}`,
        group: workspaceName(session),
        label: session.title ?? `Session ${session.sessionId.slice(0, 8)}`,
        detail: `${session.host ? machines.label(session.host) + " · " : ""}${harnessName(session)} · ${session.cwd}`,
        hint: isActive(session)
          ? "open"
          : stateOf(session) === "idle"
            ? formatAge(session.savedAt)
            : stateOf(session),
        run: () => resume(session),
      })),
    ];
  }
  const drawerButton = (
    <button className="tool" aria-label="Show sidebar" onClick={() => setDrawerOpen(true)}>
      <Icon name="sidebar" size={19} />
    </button>
  );
  const searchButton = (
    <button className="tool" aria-label="Search sessions and actions" onClick={() => setPaletteOpen(true)}>
      <Icon name="search" size={19} />
    </button>
  );
  const rosterView = (
    <div ref={roster}>
      <AgentRoster
        agents={kernel.agents}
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
          sidebarHidden && "no-sidebar",
        ]
          .filter(Boolean)
          .join(" ")}
      >
        {narrow && drawerOpen && (
          <button className="drawer-scrim" aria-label="Dismiss sidebar" onClick={() => setDrawerOpen(false)} />
        )}
        {!sidebarHidden && (
          <Sidebar
            sessions={catalog.sessions}
            workspaces={catalog.workspaces}
            active={(connected || opening) && active ? { ...active, host } : null}
            stateOf={stateOf}
            disabled={!kernel.ready || opening || branching}
            footer={`${agent ? `${agent.name} ${agent.version}` : "kernel v2"} · ${kernel.liveCount} live`}
            settings={settings}
            onSettings={updateSettings}
            managementEnabled={settings.management}
            onManagementChange={host || machines.status.mobile ? undefined : management => updateSettings({ management })}
            onNew={() => { setDrawerOpen(false); setStarting(true); }}
            onNewIn={(session) => { setDrawerOpen(false); newIn(session); }}
            onPalette={() => { setDrawerOpen(false); setPaletteOpen(true); }}
            onHide={() => setSidebarHidden(true)}
            onResume={(session) => { setDrawerOpen(false); resume(session); }}
            onRename={rename}
            onFork={(session) => { setDrawerOpen(false); fork(session); }}
            onShowArchive={() => { setDrawerOpen(false); setArchiveOpen(true); }}
            onArchive={archiveSession}
          />
        )}

        <main className="main" inert={narrow && drawerOpen}>
          {narrow && (showConnect || opening) && (
            <header className="compact-bar" data-tauri-drag-region>
              {drawerButton}
              <strong>kernel</strong>
              {searchButton}
            </header>
          )}
          {!narrow && sidebarHidden && (
            <button
              className="tool sidebar-show"
              title="Show sidebar (⌘\)"
              aria-label="Show sidebar"
              onClick={() => updateSettings({ sidebarHidden: false })}
            >
              <Icon name="sidebar" />
            </button>
          )}
          {(kernel.storage.pending || kernel.storage.exhausted) && (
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
                  kernel.setError("");
                }}
              >
                Dismiss
              </button>
            </div>
          )}

          {interrupted && <div className="mesh-outage" role="status">
            <span>{offline ? `${machines.label(host)} is offline. Reconnecting…` : resumeError || "Restoring session…"}</span>
            {deleted && !offline && active
              ? <button onClick={() => newIn(active)}>New session</button>
              : resumeError && !offline && active && catalogFeatures(active).resume
              ? <button onClick={() => setResumeError("")}>Retry</button>
              : <button onClick={() => machines.setOpen(true)}>Machines</button>}
          </div>}
          {showConnect ? (
            <ConnectPanel
              defaultCwd={active?.cwd ?? references[0]?.cwd ?? ""}
              recent={[...currentCatalog.workspaces.keys()].slice(0, 6)}
              ready={liveKernel.ready}
              connecting={false}
              onStart={(harness, profile) => startSession(harness, false, profile)}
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
              {launchMenu}
            </div>
          ) : (
            <>
              {child ? (
                <ChildHeader agent={child} onBack={() => setViewing(null)} />
              ) : (
                <header className="session-header" data-tauri-drag-region>
                  {narrow && drawerButton}
                  <div className="session-title" data-tauri-drag-region>
                    <h1 data-tauri-drag-region>{title}</h1>
                    {narrow ? (
                      <span className={`status ${activeState}`}>
                        <i />{statusLabel}{active && ` · ${workspaceName(active)}`}
                      </span>
                    ) : <span>
                      {active && harnessName(active)} · <span title={active?.cwd}>{active && workspaceName(active)}</span>{host && ` · ${machines.label(host)}`} ·{" "}
                      <button
                        className="session-id"
                        title={features?.terminalResume ? "Copy the terminal resume command" : "Copy session ID"}
                        onClick={() =>
                          void navigator.clipboard.writeText(
                            features?.terminalResume
                              ? `kit tui --root ${active?.cwd} --resume ${kernel.connection?.sessionId}`
                              : kernel.connection?.sessionId ?? "",
                          )
                        }
                      >
                        {kernel.connection?.sessionId.slice(0, 12)}
                      </button>
                    </span>}
                  </div>
                  {active && !active.draft && (active.environmentId || host) && <EnvironmentChanges session={active} />}
                  {narrow ? searchButton : <div className="session-actions">
                    <span className={`status ${activeState}`}>
                      <i />
                      {statusLabel}
                    </span>
                    <button
                        className={inline ? "tool" : "tool on"}
                        title={inline ? "Show the inspector" : "Hide the inspector"}
                        aria-label="Toggle inspector"
                        aria-pressed={!inline}
                        onClick={() => updateSettings({ diffPlacement: inline ? "inspector" : "inline" })}
                      >
                      <Icon name="panel" />
                    </button>
                    <button
                      className="quiet"
                      disabled={interrupted || !!switching || kernel.status === "connecting"}
                      onClick={() => void run(kernel.disconnect)}
                    >
                      Disconnect
                    </button>
                  </div>}
                  {inline && plan && <PlanStrip plan={plan} />}
                </header>
              )}

              <TimelineViewport
                key={timelineKey}
                position={positions.get(timelineKey)}
                onLeave={saved => {
                  if (saved) positions.set(timelineKey, saved);
                  else positions.delete(timelineKey);
                }}
                viewport={timeline}
                items={shown.items}
              >
                <div className="column">
                  {kernel.historyTruncated && !child && (
                    <p className="hint">Earlier messages aren’t available in this live view.</p>
                  )}
                  {!preview && (!kernel.historyTruncated || child) && shown.items.length === 0 && kernel.permissions.length === 0 && (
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
                          {features?.fileSearch && <li><kbd>@</kbd> files</li>}
                          {!narrow && <li><kbd>⇧↵</kbd> new line</li>}
                          {!narrow && <li><kbd>⌘K</kbd> search</li>}
                        </ul>
                      )}
                    </div>
                  )}
                  <Timeline
                    scrollToTurn={scrollToTurn}
                    state={shown}
                    branches={child || preview ? undefined : branches}
                    onBranch={canBranch ? (session, turn) => {
                      jump.current = { key: sessionKey(session), turn };
                      resume(session);
                    } : undefined}
                    onRewind={canBranch && features?.rewind ? (cursor, content, turn, position) => {
                      setPick(null);
                      setPreview({ cursor, content, turn, position });
                    } : undefined}
                    cwd={active?.cwd}
                    selectedId={selectedId}
                    inline={inline}
                    expandThoughts={expandThoughts}
                    collapseActivity={settings.collapseActivity}
                    activityLive={!preview && (child
                      ? shown.activity === "running"
                      : working && !kernel.compacting && kernel.permissions.length === 0)}
                    now={now}
                    arrival={arrival}
                    onSelect={(id) => setPick(inline && id === selectedId ? null : id)}
                  >
                    {!child && working && kernel.permissions.length === 0 && (
                      <div className="turn-live" role="status">
                        <span className="spin" />
                        <span>{kernel.compacting ? "Compacting context" : "Working"}</span>
                        {kernel.root.turnStartedAt !== undefined && (
                          <time>{formatDuration(now - kernel.root.turnStartedAt)}</time>
                        )}
                      </div>
                    )}
                  </Timeline>
                </div>
              </TimelineViewport>

              <div style={{ display: "contents" }} inert={interrupted}>
              {gates.length > 0 && (
                <div className="pending">
                  {gates.map((permission) => (
                    <PermissionGate
                      key={permission.requestId}
                      permission={permission}
                      harnessName={active ? harnessName(active) : undefined}
                      onForce={kernel.supportsForce ? (optionId, scope) =>
                        void run(() => respond(permission.requestId, optionId, scope)) : undefined}
                      cwd={active?.cwd}
                      from={
                        permission.sessionId !== kernel.connection?.sessionId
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
                <ChildComposer agent={features?.childSteering ? child : { ...child, canSteer: false }} onSteer={(text) => kernel.steerAgent(child, text)} />
              ) : (
                <>
                  {kernel.modelSwitch && (
                    <ModelSwitchDialog
                      pending={kernel.modelSwitch}
                      busy={kernel.changing}
                      onResolve={(action) => void run(() => kernel.resolveModelSwitch(action))}
                    />
                  )}
                  {question && (
                    <QuestionForm
                      key={question.requestId}
                      request={question}
                      from={
                        question.sessionId && question.sessionId !== kernel.connection?.sessionId
                          ? agentName(question.sessionId)
                          : undefined
                      }
                      onAnswer={(response) =>
                        void run(() => kernel.answerElicitation(question.requestId, response))
                      }
                    />
                  )}
                  {preview && (
                    <div className="dock">
                      <div className="dock-row">
                        <Icon name="fork" size={14} />
                        <span className="dock-text" role="status">
                          {branching ? "Creating branch…" : "Rewound · Send to create a branch"}
                        </span>
                        <button className="quiet" disabled={branching} onClick={cancelPreview}>Cancel · Esc</button>
                      </div>
                    </div>
                  )}
                  <Dock
                    background={background}
                    selectedBackground={selectedBackground}
                    steers={kernel.steers}
                    summary={
                      inline && summary.total
                        ? `${summary.total} agent${summary.total === 1 ? "" : "s"} · ${summary.working} working · ${summary.idle} idle`
                        : undefined
                    }
                    now={now}
                    focusRef={dock}
                    onSelectBackground={setSelectedBackground}
                    onStopBackground={(id) => void run(() => kernel.cancelBackground(id))}
                    onEditSteer={setEditingSteer}
                    onRemoveSteer={(id) => void run(() => kernel.revokeSteer(id))}
                    onLeave={() => prompt.current?.focus()}
                    onSummary={() => setPanel((p) => (p === "agents" ? "tool" : "agents"))}
                  />
                  {inline && hasRoster && panel === "agents" && rosterView}
                  {switchId && launchMenu}
                  {kernel.pendingModel && !kernel.modelSwitch && (
                    <div className="model-recovery" role="alert">
                      <span>Could not restore {kernel.pendingModel.label}. {replacement && "Choose a replacement or keep the current model."}</span>
                      {replacement && (
                        <ConfigPicker picker={replacement} disabled={locked} canSaveDefault={false}
                          onSelect={value => void run(() => kernel.setConfigOption(replacement.configId, value))} />
                      )}
                      <button disabled={locked} onClick={() => void run(kernel.acceptCurrentModel)}>
                        {replacement ? "Keep current model" : "Use harness default"}
                      </button>
                    </div>
                  )}
                  {!kernel.pendingModel && kernel.connection && active && active.sessionId === kernel.connection.sessionId && (
                    <Composer
                      key={composerKey}
                      execution={active.draft && !firstPrompt && !preview && machines.hosts.length > 1 ? {
                        host: execution, onChange: setExecution, progress: preparing, cancel: () => transfer.current?.abort(),
                      } : undefined}
                      sessionKey={sessionKey(active)}
                      preview={preview?.content}
                      draftKey={active.draft
                        ? `kernel.workspace-draft.v1:${JSON.stringify([active.executable, active.cwd])}`
                        : `kernel.draft.v1:${active.harnessId ? sessionKey(active) : active.sessionId}`}
                      connection={kernel.connection}
                      harness={active}
                      forceLabel={kernel.forceScope === "global" ? "All sessions on this host"
                        : kernel.forceScope === "harness" ? `All ${harnessName(active)} sessions`
                        : kernel.forceScope === "session" ? "This session" : undefined}
                      onDisableForce={() => void run(kernel.disableForce)}
                      onSwitchHarness={switchHarness}
                      switching={switching && launch ? {
                        harness: switching,
                        model: launch.launchPickers?.find(isModel),
                        select: (id, value) => store.chooseLaunchOption(launch.id, id, value),
                      } : undefined}
                      status={switching ? "connecting" : kernel.status}
                      initialDraft={initialDraft}
                      locked={locked}
                      localCommands={commands}
                      commands={kernel.root.commands}
                      usage={kernel.root.usage}
                      turnStartedAt={kernel.root.turnStartedAt}
                      pickerSignal={pickerSignal}
                      editing={editingSteer}
                      inputRef={prompt}
                      onSend={send}
                      onSteer={kernel.steer}
                      onLocal={onLocal}
                      onCancel={() => void run(kernel.cancel)}
                      onPick={choose}
                      onSaveEdit={kernel.replaceSteer}
                      onEndEdit={() => setEditingSteer(null)}
                      searchFiles={kernel.searchFiles}
                      onError={setError}
                    />
                  )}
                </>
              )}
              </div>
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
              {hasRoster && <button
                role="tab"
                aria-selected={panel === "agents"}
                className={panel === "agents" ? "on" : undefined}
                onClick={() => setPanel("agents")}
              >
                Agents{summary.total ? ` ${summary.total}` : ""}
              </button>}
            </div>
            {hasRoster && panel === "agents" ? (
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
              <ThreadToast
                key={toast.id}
                toast={toast}
                dismiss={dismissToast}
                onOpen={() => {
                  const live = store.get(toast.liveId);
                  const reference = live && referenceOf(live);
                  if (live && reference) showLive(live.id, reference);
                }}
              />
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
            sessions={currentCatalog.sessions.filter((s) => s.cwd === active.cwd)}
            activeId={sessionKey(active)}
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

