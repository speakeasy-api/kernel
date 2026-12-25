import { Machines, useMachines } from "./Machines";
import { catalogFeatures } from "../lib/kernel";
import { harnessName } from "../lib/registry";
import { machine } from "../lib/mesh";
import { sessionKey, store as selectedStore } from "../lib/store";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { defaultRangeExtractor, useVirtualizer } from "@tanstack/react-virtual";
import { sessionFamilies } from "../lib/branches";
import { workspaceKey, workspaceName } from "../lib/workspaceIdentity";
import type { ApprovalRules, SessionReference } from "../lib/acp";
import type { Settings } from "../hooks/useSettings";
import { HarnessIcon } from "./HarnessIcon";
import { Icon } from "./Icon";
import "./Sidebar.css";

export type SessionState = "attention" | "working" | "unread" | "ready" | "idle";

const workspaceOrder = new Intl.Collator(undefined, { sensitivity: "base" });

function Segmented<T extends string>({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: T;
  options: [T, string][];
  onChange: (value: T) => void;
}) {
  return (
    <div className="setting">
      <span className="cap">{label}</span>
      <div className="segmented" role="radiogroup" aria-label={label}>
        {options.map(([id, name]) => (
          <button
            key={id}
            role="radio"
            aria-checked={value === id}
            className={value === id ? "on" : undefined}
            onClick={() => onChange(id)}
          >
            {name}
          </button>
        ))}
      </div>
    </div>
  );
}

function ruleName(key: string) {
  try {
    const [executable, args] = JSON.parse(key);
    return harnessName({ executable, args, cwd: "" });
  } catch {
    // Leave invalid saved rules removable.
    return "Unknown harness";
  }
}

function ApprovalSettings() {
  const store = selectedStore;
  const { label } = useMachines();
  const [rules, setRules] = useState<ApprovalRules>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    let current = true;
    store.approvalRules().then(result => {
      if (current) setRules(result);
    }).catch(() => {
      if (current) setError("Cannot load approvals from this host.");
    });
    return () => { current = false; };
  }, [store]);

  async function change(harnessKey?: string) {
    if (busy || !rules) return;
    setBusy(true);
    setError("");
    try {
      await store.setApproval(harnessKey
        ? { scope: "harness", harnessKey, enabled: false }
        : { scope: "global", enabled: !rules.global });
      setRules(await store.approvalRules());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="approval-settings">
      <span className="cap">Force approve all</span>
      <p className="hint">Approve requests without asking, including destructive commands. Applies to all current and future sessions on {machine ? label(machine) : "this computer"}.</p>
      {rules && <>
        <button role="switch" aria-label="Force approve all sessions" aria-checked={rules.global}
          disabled={busy} onClick={() => void change()}>
          All sessions <strong>{rules.global ? "On" : "Off"}</strong>
        </button>
        {rules.harnesses.length > 0 && <p className="hint">{rules.global
          ? "These rules stay on if you turn off All sessions."
          : "Always approve for these harnesses:"}</p>}
        {rules.harnesses.map(key => {
          const name = ruleName(key);
          return <button key={key} disabled={busy} aria-label={`Remove ${name} approval rule`}
            onClick={() => void change(key)}>{name} <span>Remove</span></button>;
        })}
      </>}
      {error && <p role="alert" className="hint">{error}</p>}
    </section>
  );
}

interface ManagementSettings {
  managementEnabled: boolean;
  onManagementChange?: (enabled: boolean) => void;
}

function SettingsMenu({
  settings,
  onChange,
  managementEnabled,
  onManagementChange,
}: ManagementSettings & {
  settings: Settings;
  onChange: (next: Partial<Settings>) => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const close = (event: MouseEvent | KeyboardEvent) => {
      if (event instanceof KeyboardEvent ? event.key === "Escape" : !root.current?.contains(event.target as Node))
        setOpen(false);
    };
    document.addEventListener("mousedown", close);
    document.addEventListener("keydown", close);
    return () => {
      document.removeEventListener("mousedown", close);
      document.removeEventListener("keydown", close);
    };
  }, [open]);
  return (
    <div className="settings" ref={root}>
      {open && (
        <div className="settings-menu" role="dialog" aria-label="Settings">
          <Segmented
            label="Theme"
            value={settings.theme}
            options={[
              ["system", "System"],
              ["dark", "Dark"],
              ["light", "Light"],
            ]}
            onChange={(theme) => onChange({ theme })}
          />
          <Segmented
            label="Diffs"
            value={settings.diffPlacement}
            options={[
              ["inspector", "Inspector"],
              ["inline", "Inline"],
            ]}
            onChange={(diffPlacement) => onChange({ diffPlacement })}
          />
          <p className="hint">Narrow windows always show diffs inline.</p>
          <Segmented
            label="Collapse activity"
            value={settings.collapseActivity ? "on" : "off"}
            options={[
              ["on", "On"],
              ["off", "Off"],
            ]}
            onChange={(value) => onChange({ collapseActivity: value === "on" })}
          />
          <p className="hint">Group tools, thoughts, and background results between agent messages into one expandable row.</p>
          <Segmented
            label="Notifications"
            value={settings.notifications ? "on" : "off"}
            options={[
              ["on", "On"],
              ["off", "Off"],
            ]}
            onChange={(value) => onChange({ notifications: value === "on" })}
          />
          <p className="hint">Sent when a session finishes or needs you and Kernel is in the background.</p>
          {onManagementChange && (
            <section className="management-settings">
              <label>
                <input
                  type="checkbox"
                  checked={managementEnabled}
                  aria-describedby="management-hint"
                  onChange={(event) => onManagementChange(event.target.checked)}
                />
                Session management
              </label>
              <p className="hint" id="management-hint">
                Allow agents to start, prompt, close or archive local sessions. Related sessions can share progress and messages. Parents can answer child questions. Applies to new connections.
              </p>
            </section>
          )}
          <ApprovalSettings />
        </div>
      )}
      <button
        className="quiet"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        Settings
      </button>
    </div>
  );
}

function SessionRow({
  session,
  on,
  state,
  disabled,
  canRename,
  canFork,
  onResume,
  onRename,
  onFork,
  onArchive,
}: {
  session: SessionReference;
  on: boolean;
  state: SessionState;
  disabled: boolean;
  canRename: boolean;
  canFork: boolean;
  onResume: () => void;
  onRename: (name: string) => void;
  onFork: () => void;
  onArchive: () => void;
}) {
  const { label, color, online } = useMachines();
  const host = session.host ?? "";
  const offline = !!host && !online(host);
  const name = host ? label(host) : "";
  const device = offline ? `${name} (offline)` : name;
  const [toolsOpen, setToolsOpen] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const title = session.title ?? `Session ${session.sessionId.slice(0, 8)}`;
  const description = [harnessName(session), title, device].filter(Boolean).join(" · ");
  if (renaming)
    return (
      <input
        autoFocus
        className="session-rename"
        aria-label={`Rename ${title}`}
        maxLength={100}
        defaultValue={session.title ?? ""}
        placeholder="Empty restores the generated title"
        onBlur={() => setRenaming(false)}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key === "Escape") setRenaming(false);
          else if (event.key === "Enter") {
            onRename(event.currentTarget.value);
            setRenaming(false);
          }
        }}
      />
    );
  return (
    <div className={on ? "session on" : "session"} data-offline={offline || undefined}>
      <button
        className="session-open"
        disabled={offline || (disabled && !on)}
        aria-current={on ? "true" : undefined}
        title={`${description}\n${session.cwd}\n${session.sessionId}`}
        onClick={onResume}
        onDoubleClick={canRename && on ? () => setRenaming(true) : undefined}
      >
        <HarnessIcon harness={session} state={state} />
        <span>{title}</span>
        {host && <small title={device} style={{ color: color(host) }}>{name}</small>}
      </button>
      {(host || canRename || canFork || catalogFeatures(session).resume) && (
        <button
          className="tool session-more"
          aria-label={`Actions for ${title}`}
          aria-expanded={toolsOpen}
          onClick={() => setToolsOpen(!toolsOpen)}
        >
          ⋯
        </button>
      )}
      <div className="session-tools">
        {host && <small className="device-detail">{device}</small>}
        {!offline && canRename && (
          <button className="tool" title="Rename" aria-label={`Rename ${title}`} onClick={() => setRenaming(true)}>
            <Icon name="pencil" size={14} />
          </button>
        )}
        {!offline && canFork && (
          <button className="tool" title="Fork into a new session" aria-label={`Fork ${title}`} disabled={disabled} onClick={onFork}>
            <Icon name="fork" size={14} />
          </button>
        )}
        {!offline && catalogFeatures(session).resume && <button className="tool" title="Archive" aria-label={`Archive ${title}`} disabled={disabled} onClick={onArchive}>
          <Icon name="archive" size={14} />
        </button>}
      </div>
    </div>
  );
}

function rowId(session: SessionReference) {
  return `${session.host ?? ""}:${sessionKey(session)}`;
}

const widthKey = "kernel.sidebar.width.v1";
const defaultWidth = 320;
function readWidth() {
  try {
    const width = Number(localStorage.getItem(widthKey));
    if (width >= 256 && width <= 520) return width;
  } catch { /* Storage may be unavailable. */ }
  return defaultWidth;
}

const foldedKey = "kernel.sidebar.folded.v1";
// Keep each parent and its children together when truncating a workspace.
const shownPerWorkspace = 6;

function readFolded(): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(foldedKey) ?? "[]");
    return Array.isArray(value) ? value.filter((v) => typeof v === "string") : [];
  } catch {
    return [];
  }
}

interface SidebarRow {
  section: string;
  key: string;
  render: () => ReactNode;
}

function SessionList({ rows }: { rows: SidebarRow[] }) {
  const viewport = useRef<HTMLElement>(null);
  const [focused, setFocused] = useState<string | null>(null);
  const focusedIndex = useMemo(
    () => focused === null ? -1 : rows.findIndex((row) => row.key === focused),
    [rows, focused],
  );
  const getItemKey = useCallback((index: number) => rows[index].key, [rows]);
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => viewport.current,
    getItemKey,
    estimateSize: () => 38,
    overscan: 6,
    rangeExtractor(range) {
      const indices = defaultRangeExtractor(range);
      // Keep keyboard focus and in-progress renames intact when scrolling away.
      if (focusedIndex >= 0 && !indices.includes(focusedIndex)) {
        indices.push(focusedIndex);
        indices.sort((a, b) => a - b);
      }
      return indices;
    },
  });

  const sections = new Map<string, ReactNode[]>();
  for (const item of virtualizer.getVirtualItems()) {
    const row = rows[item.index];
    const section = sections.get(row.section) ?? [];
    section.push(
      <div
        key={row.key}
        className="sidebar-list-row"
        data-index={item.index}
        ref={virtualizer.measureElement}
        style={{ top: item.start }}
        onFocus={() => setFocused(row.key)}
        onBlur={() => setFocused(null)}
      >
        {row.render()}
      </div>,
    );
    sections.set(row.section, section);
  }
  return (
    <nav className="sessions" aria-label="Recent sessions" ref={viewport}>
      {rows.length === 0 && <p className="hint pad">Sessions you start appear here.</p>}
      <div style={{ height: virtualizer.getTotalSize(), position: "relative" }}>
        {Array.from(sections, ([key, content]) => <section key={key}>{content}</section>)}
      </div>
    </nav>
  );
}

export function Sidebar({
  sessions,
  workspaces,
  active,
  stateOf,
  disabled,
  footer,
  settings,
  onSettings,
  managementEnabled,
  onManagementChange,
  onNew,
  onNewIn,
  onPalette,
  onShowArchive,
  onHide,
  onResume,
  onRename,
  onFork,
  onArchive,
}: ManagementSettings & {
  sessions: SessionReference[];
  workspaces: ReadonlyMap<string, SessionReference>;
  active: SessionReference | null;
  /** Live sessions report their own state; the rest are idle. */
  stateOf: (session: SessionReference) => SessionState;
  disabled: boolean;
  footer: string;
  settings: Settings;
  onSettings: (next: Partial<Settings>) => void;
  onNew: () => void;
  /** Starts a session straight away in a workspace that already has one. */
  onNewIn: (template: SessionReference) => void;
  onPalette: () => void;
  onShowArchive: () => void;
  onHide: () => void;
  onResume: (session: SessionReference) => void;
  onRename: (session: SessionReference, name: string) => void;
  onFork: (session: SessionReference) => void;
  onArchive: (session: SessionReference) => void;
}) {
  const [width, setWidth] = useState(readWidth);
  function resize(value: number) {
    setWidth(Math.max(256, Math.min(520, value)));
  }
  useEffect(() => {
    const save = setTimeout(() => {
      try { localStorage.setItem(widthKey, String(width)); } catch { /* Window only. */ }
    }, 200);
    return () => clearTimeout(save);
  }, [width]);
  const [folded, setFolded] = useState(readFolded);
  const [expanded, setExpanded] = useState<string[]>([]);
  const sortedWorkspaces = [...workspaces].sort(([a, first], [b, second]) =>
    workspaceOrder.compare(workspaceName(first), workspaceName(second)) || a.localeCompare(b),
  );
  const groups = new Map<string, SessionReference[][]>();
  for (const key of workspaces.keys()) groups.set(key, []);
  for (const family of sessionFamilies(sessions)) groups.get(workspaceKey(family[0]))?.push(family);
  const isActive = (session: SessionReference) => !!active && rowId(session) === rowId(active);
  const visible = (family: SessionReference[], index: number) =>
    expanded.includes(workspaceKey(family[0])) || index < shownPerWorkspace || family.some(isActive);
  // Keep activity from collapsed or truncated groups in reach, without duplicating visible rows.
  const rank: Record<SessionState, number> = { attention: 0, unread: 1, working: 2, ready: 3, idle: 3 };
  const busy = [...groups.values()]
    .flatMap((list) => list.filter((family, i) => folded.includes(workspaceKey(family[0])) || !visible(family, i)).flat())
    .filter((session) => rank[stateOf(session)] < 3)
    .sort((a, b) => rank[stateOf(a)] - rank[stateOf(b)]);
  const row = (session: SessionReference) => (
    <SessionRow
      key={rowId(session)}
      session={session}
      on={isActive(session)}
      state={stateOf(session)}
      disabled={disabled}
      canRename={catalogFeatures(session).rename}
      canFork={catalogFeatures(session).fork}
      onResume={() => onResume(session)}
      onRename={(name) => onRename(session, name)}
      onFork={() => onFork(session)}
      onArchive={() => onArchive(session)}
    />
  );

  function fold(workspace: string) {
    setFolded((previous) => {
      const next = previous.includes(workspace) ? previous.filter((c) => c !== workspace) : [...previous, workspace];
      try {
        localStorage.setItem(foldedKey, JSON.stringify(next));
      } catch {
        // Folding still applies for this window.
      }
      return next;
    });
  }

  const rows: SidebarRow[] = [];
  if (busy.length) {
    rows.push({
      section: "active",
      key: "active",
      render: () => (
        <h2 className="cap">
          <span className="workspace-label">Active</span>
          <span className="count">{busy.length}</span>
        </h2>
      ),
    });
    for (const session of busy) {
      rows.push({ section: "active", key: rowId(session), render: () => row(session) });
    }
  }
  for (const [workspace, template] of sortedWorkspaces) {
    const families = groups.get(workspace) ?? [];
    const closed = folded.includes(workspace);
    const section = `workspace:${workspace}`;
    rows.push({
      section,
      key: section,
      render: () => {
        const list = closed ? families.flat() : [];
        const hasActive = list.some(isActive);
        const live = list.find((session) => stateOf(session) !== "idle");
        return (
          <h2 className="cap" title={template.cwd}>
            <button
              className={closed ? "workspace" : "workspace open"}
              aria-expanded={!closed}
              onClick={() => fold(workspace)}
            >
              <Icon name="chevron" size={10} />
              <span>{workspaceName(template)}</span>
              {closed && (hasActive || live) && (
                <HarnessIcon harness={live ?? list[0]} state={stateOf(live ?? list[0])} size={12} />
              )}
            </button>
            <button
              className="tool"
              title={`New session in ${workspaceName(template)}`}
              aria-label={`New session in ${workspaceName(template)}`}
              disabled={disabled}
              onClick={() => onNewIn(template)}
            >
              <Icon name="plus" size={14} />
            </button>
          </h2>
        );
      },
    });
    if (closed) continue;
    let hiddenCount = 0;
    families.forEach((family, index) => {
      if (!visible(family, index)) {
        hiddenCount += family.length;
        return;
      }
      const [parent] = family;
      for (const session of family) {
        rows.push({
          section,
          key: rowId(session),
          render: () => session === parent ? row(session) : (
            <div className="session-children" role="group" aria-label={`Subagents of ${parent.title ?? parent.sessionId}`}>
              {row(session)}
            </div>
          ),
        });
      }
    });
    if (hiddenCount) {
      rows.push({
        section,
        key: `more:${workspace}`,
        render: () => (
          <button
            className="quiet show-more"
            onClick={() => setExpanded((previous) => [...previous, workspace])}
          >
            Show {hiddenCount} more
          </button>
        ),
      });
    }
  }

  return (
    <aside className="sidebar" style={{ "--sidebar-width": `${width}px` } as React.CSSProperties}>
      <div
        className="sidebar-resize"
        role="separator"
        aria-label="Resize sidebar"
        aria-orientation="vertical"
        aria-valuemin={256}
        aria-valuemax={520}
        aria-valuenow={width}
        tabIndex={0}
        onPointerDown={(e) => e.currentTarget.setPointerCapture(e.pointerId)}
        onPointerMove={(e) => {
          if (e.currentTarget.hasPointerCapture(e.pointerId)) resize(e.clientX);
        }}
        onDoubleClick={() => resize(defaultWidth)}
        onKeyDown={(e) => {
          if (e.key === "ArrowLeft") resize(width - 16);
          else if (e.key === "ArrowRight") resize(width + 16);
          else return;
          e.preventDefault();
        }}
      />
      <div className="wordmark" data-tauri-drag-region>
        <strong data-tauri-drag-region>
          <i />
          <span className="sidebar-brand">kernel</span>
          <span className="sidebar-heading">Sessions</span>
        </strong>
        <button className="tool" title="Hide sidebar (⌘\)" aria-label="Hide sidebar" onClick={onHide}>
          <span className="sidebar-brand"><Icon name="sidebar" /></span>
          <span className="sidebar-heading"><Icon name="x" /></span>
        </button>
      </div>
      <Machines />
      <div className="sidebar-actions">
        <button className="sidebar-action" title="New session (⌘N)" disabled={disabled} onClick={onNew}>
          <Icon name="plus" size={14} />
          <span>New session</span>
        </button>
        <button className="sidebar-action" aria-label="Search" title="Search (⌘K)" onClick={onPalette}>
          <Icon name="search" size={14} />
        </button>
        <button className="sidebar-action" aria-label="Archived" title="Archived" onClick={onShowArchive}>
          <Icon name="archive" size={14} />
        </button>
      </div>
      <SessionList rows={rows} />
      <footer className="sidebar-foot">
        <span title={footer}>{sessions.length} {sessions.length === 1 ? "session" : "sessions"}</span>
        <SettingsMenu
          settings={settings}
          onChange={onSettings}
          managementEnabled={managementEnabled}
          onManagementChange={onManagementChange}
        />
      </footer>
    </aside>
  );
}
