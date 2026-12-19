import { catalogFeatures } from "../lib/kernel";
import { harnessName } from "../lib/registry";
import { useState } from "react";
import type { SessionReference } from "../lib/acp";
import { sessionKey } from "../lib/store";
import { Icon } from "./Icon";

export function ArchiveDialog({
  sessions,
  isActive,
  onRestore,
  onDelete,
  onClose,
}: {
  sessions: SessionReference[];
  isActive: (session: SessionReference) => boolean;
  onRestore: (session: SessionReference) => void;
  onDelete: (session: SessionReference) => Promise<void>;
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  const [confirming, setConfirming] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const needle = query.trim().toLowerCase();
  const shown = sessions.filter((s) =>
    `${s.title ?? ""} ${s.cwd} ${s.sessionId}`.toLowerCase().includes(needle),
  );

  async function apply(action: () => void | Promise<void>) {
    setPending(true);
    setError("");
    try {
      await action();
    } catch (e) {
      setError(String(e));
    } finally {
      setPending(false);
      setConfirming(null);
    }
  }

  function close() {
    if (!pending) onClose();
  }

  return (
    <div className="dialog-backdrop" onMouseDown={close}>
      <div
        className="dialog"
        role="dialog"
        aria-label="Archived sessions"
        onMouseDown={(event) => event.stopPropagation()}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key === "Escape") close();
        }}
      >
        <div className="archive-row">
          <span>Archived sessions</span>
          <button className="quiet" disabled={pending} onClick={close}>Close</button>
        </div>
        <input
          autoFocus
          className="picker-search"
          placeholder="Search archived sessions"
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setConfirming(null);
          }}
        />
        {error && <p className="hint pad" role="alert">{error}</p>}
        <div className="archive-list">
          {!shown.length && <p className="hint pad">{sessions.length ? "No matches" : "No archived sessions"}</p>}
          {shown.map((session) => {
            const key = sessionKey(session);
            const action = catalogFeatures(session).delete ? "Delete permanently" : "Forget in Kernel";
            const title = session.title ?? `Session ${session.sessionId.slice(0, 12)}`;
            return (
              <div className="archive-row" key={key}>
                <span title={`${title}\n${session.cwd}\n${session.sessionId}`}>
                  {title}
                  <small>{harnessName(session)} · {session.cwd}</small>
                </span>
                {confirming === key ? (
                  <>
                    <button className="quiet" disabled={pending} onClick={() => setConfirming(null)}>Cancel</button>
                    <button className="quiet danger" disabled={pending || isActive(session)} onClick={() => apply(() => onDelete(session))}>
                      {pending ? "Removing…" : `${action}?`}
                    </button>
                  </>
                ) : (
                  <>
                    <button className="quiet" disabled={pending} onClick={() => apply(() => onRestore(session))}>Unarchive</button>
                    <button className="tool" disabled={pending || isActive(session)} aria-label={`${action}: ${title}`} title={action} onClick={() => setConfirming(key)}>
                      <Icon name="trash" size={14} />
                    </button>
                  </>
                )}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
