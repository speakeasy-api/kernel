import { useEffect, useRef, type RefObject } from "react";
import type { ToolCall } from "../lib/acp";
import { formatDuration } from "../lib/tools";
import type { PendingSteer } from "../hooks/useKernel";

/** Everything alive outside the current turn: detached programs and queued steers. */
export function Dock({
  background,
  selectedBackground,
  steers,
  summary,
  now,
  focusRef,
  onSelectBackground,
  onStopBackground,
  onEditSteer,
  onRemoveSteer,
  onLeave,
  onSummary,
}: {
  background: ToolCall[];
  selectedBackground: string | null;
  steers: PendingSteer[];
  summary?: string;
  now: number;
  focusRef: RefObject<HTMLDivElement | null>;
  onSelectBackground: (id: string | null) => void;
  onStopBackground: (id: string) => void;
  onEditSteer: (steer: PendingSteer) => void;
  onRemoveSteer: (id: string) => void;
  onLeave: () => void;
  onSummary?: () => void;
}) {
  const hadRows = useRef(false);
  const rows = background.length + steers.length + (summary ? 1 : 0);
  useEffect(() => {
    // Delivery can empty the queue under the keyboard; give focus back cleanly.
    if (hadRows.current && !steers.length && focusRef.current?.contains(document.activeElement))
      onLeave();
    hadRows.current = steers.length > 0;
  });
  if (!rows) return null;

  function move(event: React.KeyboardEvent, delta: number) {
    event.preventDefault();
    const items = [
      ...(focusRef.current?.querySelectorAll<HTMLElement>("[data-steer]") ?? []),
    ];
    const index = items.indexOf(document.activeElement as HTMLElement);
    items[Math.max(0, Math.min(items.length - 1, index + delta))]?.focus();
  }

  return (
    <div className="dock" ref={focusRef}>
      {summary && (
        <button type="button" className="dock-row" onClick={onSummary}>
          <span className="dock-kind">agents</span>
          <span>{summary}</span>
        </button>
      )}
      {background.map((tool) => (
        <div
          key={tool.toolCallId}
          className={selectedBackground === tool.toolCallId ? "dock-row on" : "dock-row"}
          onClick={() =>
            onSelectBackground(selectedBackground === tool.toolCallId ? null : tool.toolCallId)
          }
        >
          <span className="dock-kind">◔ background</span>
          <span className="dock-text">{tool.title ?? tool.name ?? tool.toolCallId}</span>
          <span className="dock-time">{formatDuration(now - (tool.startedAt ?? now))}</span>
          <button
            type="button"
            className="quiet"
            onClick={(event) => {
              event.stopPropagation();
              onStopBackground(tool.toolCallId);
            }}
          >
            Stop{selectedBackground === tool.toolCallId && " ^K"}
          </button>
        </div>
      ))}
      {steers.map((steer) => (
        <div
          key={steer.id}
          data-steer
          tabIndex={0}
          className="dock-row"
          onKeyDown={(event) => {
            if (event.key === "ArrowDown") move(event, 1);
            else if (event.key === "ArrowUp") move(event, -1);
            else if (event.key === "Enter" && event.target === event.currentTarget && steer.editable) {
              event.preventDefault();
              onEditSteer(steer);
            } else if (steer.removable && (event.key === "Backspace" || event.key === "Delete")) {
              event.preventDefault();
              onRemoveSteer(steer.id);
            } else if (event.key === "Escape" || event.key === "F2") {
              event.preventDefault();
              event.stopPropagation();
              onLeave();
            }
          }}
        >
          <span className="dock-kind">⇥ {steer.sending ? "Sending" : "Queued"}</span>
          <span className="dock-text" title={steer.text}>
            {steer.text || "(attachments)"}
          </span>
          {steer.editable && (
            <button type="button" className="quiet" onClick={() => onEditSteer(steer)}>
              Edit
            </button>
          )}
          {steer.removable && (
            <button type="button" className="quiet" onClick={() => onRemoveSteer(steer.id)}>
              Remove
            </button>
          )}
        </div>
      ))}
    </div>
  );
}
