import { useEffect, useMemo, useRef, useState } from "react";
import type { CatalogEntry } from "../hooks/useCatalog";
import { formatAge } from "../lib/tools";

/** The `/sessions` picker: newest first, for one workspace. */
export function SessionsDialog({
  sessions,
  activeId,
  canRename,
  onResume,
  onRename,
  onClose,
}: {
  sessions: CatalogEntry[];
  activeId?: string;
  canRename: boolean;
  onResume: (session: CatalogEntry) => void;
  onRename: (session: CatalogEntry, name: string) => void;
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const [renaming, setRenaming] = useState<string | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const shown = useMemo(() => {
    const needle = query.trim().toLowerCase();
    return needle
      ? sessions.filter((s) => `${s.title ?? ""} ${s.sessionId}`.toLowerCase().includes(needle))
      : sessions;
  }, [sessions, query]);
  const current = shown[Math.min(index, Math.max(0, shown.length - 1))];

  useEffect(() => {
    root.current?.querySelector(".active")?.scrollIntoView({ block: "nearest" });
  }, [index]);

  return (
    <div className="dialog-backdrop" onMouseDown={onClose}>
      <div
        className="dialog"
        role="dialog"
        aria-label="Sessions"
        ref={root}
        onMouseDown={(event) => event.stopPropagation()}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (renaming) {
            if (event.key === "Escape") setRenaming(null);
            return;
          }
          if (event.key === "Escape") onClose();
          else if (event.key === "ArrowDown") {
            event.preventDefault();
            setIndex(Math.min(shown.length - 1, index + 1));
          } else if (event.key === "ArrowUp") {
            event.preventDefault();
            setIndex(Math.max(0, index - 1));
          } else if (event.key === "Enter" && current) {
            event.preventDefault();
            onResume(current);
          } else if (event.key === "F2" && current && canRename) {
            event.preventDefault();
            setRenaming(current.sessionId);
          }
        }}
      >
        <input
          autoFocus
          className="picker-search"
          placeholder={`Filter ${sessions.length} sessions`}
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setIndex(0);
          }}
        />
        <div className="dialog-list">
          {shown.map((session, i) =>
            renaming === session.sessionId ? (
              <input
                key={session.sessionId}
                autoFocus
                className="picker-search"
                maxLength={100}
                defaultValue={session.title ?? ""}
                placeholder="Name (empty restores the generated title)"
                onKeyDown={(event) => {
                  if (event.key === "Enter") {
                    event.preventDefault();
                    onRename(session, event.currentTarget.value);
                    setRenaming(null);
                  }
                }}
              />
            ) : (
              <button
                key={session.sessionId}
                className={i === index ? "active" : undefined}
                onMouseEnter={() => setIndex(i)}
                onClick={() => onResume(session)}
              >
                <span>{session.title ?? `Session ${session.sessionId.slice(0, 12)}`}</span>
                <small>
                  {session.sessionId === activeId ? "active · " : ""}
                  {session.savedAt ? formatAge(session.savedAt) : ""}
                </small>
              </button>
            ),
          )}
          {!shown.length && <p className="hint pad">No sessions.</p>}
        </div>
        <p className="hint dialog-hint">
          ↑↓ to move · ↵ to resume{canRename ? " · F2 to rename" : ""} · esc to close
        </p>
      </div>
    </div>
  );
}
