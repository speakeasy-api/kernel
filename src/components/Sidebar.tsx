import { useEffect, useRef, useState } from "react";
import type { SessionReference } from "../lib/acp";
import { formatAge } from "../lib/tools";
import type { Settings } from "../hooks/useSettings";
import { Icon } from "./Icon";

export type SessionState = "attention" | "working" | "unread" | "ready" | "idle";

function sameSession(a: SessionReference, b: SessionReference | null) {
  return (
    !!b &&
    a.sessionId === b.sessionId &&
    a.cwd === b.cwd &&
    a.executable === b.executable
  );
}

function baseName(path: string) {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function workspaceName(cwd: string) {
  return cwd.split(/[\\/]/).filter(Boolean).pop() ?? cwd;
}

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

function SettingsMenu({
  settings,
  onChange,
}: {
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
            label="Notifications"
            value={settings.notifications ? "on" : "off"}
            options={[
              ["on", "On"],
              ["off", "Off"],
            ]}
            onChange={(value) => onChange({ notifications: value === "on" })}
          />
          <p className="hint">Sent when a session finishes or needs you and Kernel is in the background.</p>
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
  note,
  disabled,
  canRename,
  canFork,
  onResume,
  onRename,
  onFork,
  onDelete,
}: {
  session: SessionReference;
  on: boolean;
  state: SessionState;
  /** Shown in place of the age, e.g. the workspace in the cross-workspace list. */
  note?: string;
  disabled: boolean;
  canRename: boolean;
  canFork: boolean;
  onResume: () => void;
  onRename: (name: string) => void;
  onFork: () => void;
  onDelete: () => void;
}) {
  const [renaming, setRenaming] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const title = session.title ?? `Session ${session.sessionId.slice(0, 8)}`;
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
    <div className={on ? "session on" : "session"} onMouseLeave={() => setConfirming(false)}>
      <button
        className="session-open"
        disabled={disabled && !on}
        aria-current={on ? "true" : undefined}
        title={`${title}\n${session.cwd}\n${session.sessionId}`}
        onClick={onResume}
        onDoubleClick={canRename && on ? () => setRenaming(true) : undefined}
      >
        <i className={`state ${state}`} />
        <span>{title}</span>
        <small>{note ?? formatAge(session.savedAt)}</small>
      </button>
      <div className="session-tools">
        {confirming ? (
          <button className="quiet danger" onClick={onDelete}>
            Delete?
          </button>
        ) : (
          <>
            {canRename && (
              <button className="tool" title="Rename" aria-label={`Rename ${title}`} onClick={() => setRenaming(true)}>
                <Icon name="pencil" size={14} />
              </button>
            )}
            {canFork && (
              <button className="tool" title="Fork into a new session" aria-label={`Fork ${title}`} disabled={disabled} onClick={onFork}>
                <Icon name="fork" size={14} />
              </button>
            )}
            {!on && (
              <button className="tool" title="Delete" aria-label={`Delete ${title}`} disabled={disabled} onClick={() => setConfirming(true)}>
                <Icon name="trash" size={14} />
              </button>
            )}
          </>
        )}
      </div>
    </div>
  );
}

const foldedKey = "kernel.sidebar.folded.v1";
// Longer workspaces show this many sessions until asked for the rest.
const shownPerWorkspace = 6;

function readFolded(): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(foldedKey) ?? "[]");
    return Array.isArray(value) ? value.filter((v) => typeof v === "string") : [];
  } catch {
    return [];
  }
}

export function Sidebar({
  sessions,
  active,
  stateOf,
  disabled,
  footer,
  settings,
  onSettings,
  onNew,
  onNewIn,
  onPalette,
  onHide,
  onResume,
  onRename,
  onFork,
  onDelete,
}: {
  sessions: SessionReference[];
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
  onHide: () => void;
  onResume: (session: SessionReference) => void;
  onRename: (session: SessionReference, name: string) => void;
  onFork: (session: SessionReference) => void;
  onDelete: (session: SessionReference) => void;
}) {
  const [folded, setFolded] = useState(readFolded);
  const [expanded, setExpanded] = useState<string[]>([]);
  const groups = new Map<string, SessionReference[]>();
  for (const session of sessions)
    groups.set(session.cwd, [...(groups.get(session.cwd) ?? []), session]);
  // Whatever is running or waiting, across every workspace, most urgent first.
  const rank: Record<SessionState, number> = { attention: 0, unread: 1, working: 2, ready: 3, idle: 3 };
  const busy = sessions
    .filter((session) => rank[stateOf(session)] < 3)
    .sort((a, b) => rank[stateOf(a)] - rank[stateOf(b)]);
  const row = (session: SessionReference, note?: string) => (
    <SessionRow
      key={`${session.executable}:${session.sessionId}`}
      session={session}
      on={sameSession(session, active)}
      state={stateOf(session)}
      note={note}
      disabled={disabled}
      canRename={baseName(session.executable) === "kit"}
      canFork={baseName(session.executable) === "kit"}
      onResume={() => onResume(session)}
      onRename={(name) => onRename(session, name)}
      onFork={() => onFork(session)}
      onDelete={() => onDelete(session)}
    />
  );

  function fold(cwd: string) {
    setFolded((previous) => {
      const next = previous.includes(cwd) ? previous.filter((c) => c !== cwd) : [...previous, cwd];
      try {
        localStorage.setItem(foldedKey, JSON.stringify(next));
      } catch {
        // Folding still applies for this window.
      }
      return next;
    });
  }

  return (
    <aside className="sidebar">
      <div className="wordmark" data-tauri-drag-region>
        <strong data-tauri-drag-region>
          <i />
          kernel
        </strong>
        <button className="tool" title="Hide sidebar (⌘\)" aria-label="Hide sidebar" onClick={onHide}>
          <Icon name="sidebar" />
        </button>
      </div>
      <div className="sidebar-actions">
        <button className="sidebar-action" disabled={disabled} onClick={onNew}>
          <Icon name="plus" size={14} />
          <span>New session</span>
          <kbd>⌘N</kbd>
        </button>
        <button className="sidebar-action" onClick={onPalette}>
          <Icon name="search" size={14} />
          <span>Search</span>
          <kbd>⌘K</kbd>
        </button>
      </div>
      <nav className="sessions" aria-label="Recent sessions">
        {sessions.length === 0 && (
          <p className="hint pad">
            Sessions you start appear here. Kit keeps the conversation.
          </p>
        )}
        {busy.length > 0 && (
          <section>
            <h2 className="cap">
              <span className="workspace-label">Active</span>
              <span className="count">{busy.length}</span>
            </h2>
            {busy.map((session) => row(session, workspaceName(session.cwd)))}
          </section>
        )}
        {[...groups].map(([cwd, list]) => {
          const closed = folded.includes(cwd);
          const hasActive = list.some((session) => sameSession(session, active));
          const limit = expanded.includes(cwd) ? list.length : shownPerWorkspace;
          const live = list.find((session) => stateOf(session) !== "idle");
          const shown = list.filter(
            (session, i) => i < limit || sameSession(session, active),
          );
          return (
            <section key={cwd}>
              <h2 className="cap" title={cwd}>
                <button
                  className={closed ? "workspace" : "workspace open"}
                  aria-expanded={!closed}
                  onClick={() => fold(cwd)}
                >
                  <Icon name="chevron" size={10} />
                  <span>{workspaceName(cwd)}</span>
                  {closed && (hasActive || live) && (
                    <i className={`state ${stateOf(live ?? list[0])}`} />
                  )}
                </button>
                <button
                  className="tool"
                  title={`New session in ${workspaceName(cwd)}`}
                  aria-label={`New session in ${workspaceName(cwd)}`}
                  disabled={disabled}
                  onClick={() => onNewIn(list[0])}
                >
                  <Icon name="plus" size={14} />
                </button>
              </h2>
              {!closed && shown.map((session) => row(session))}
              {!closed && list.length > shown.length && (
                <button
                  className="quiet show-more"
                  onClick={() => setExpanded((previous) => [...previous, cwd])}
                >
                  Show {list.length - shown.length} more
                </button>
              )}
            </section>
          );
        })}
      </nav>
      <footer className="sidebar-foot">
        <span title={footer}>{footer}</span>
        <SettingsMenu settings={settings} onChange={onSettings} />
      </footer>
    </aside>
  );
}
