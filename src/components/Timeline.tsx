import { useVirtualizer } from "@tanstack/react-virtual";
import { Fragment, useCallback, useContext, useImperativeHandle, useMemo, useRef, useState, type ReactNode, type Ref } from "react";
import { TimelineScroll } from "./TimelineViewport";
import {
  toolIsBackgrounded,
  toolIsRunning,
  type Content,
  type SessionReference,
  type Item,
  type Permission,
  type SessionState,
  type ToolCall,
} from "../lib/acp";
import {
  formatDuration,
  formatTime,
  hasToolDetail,
  thoughtHeading,
  toolDiffs,
  toolKind,
  toolStats,
  toolTitle,
} from "../lib/tools";
import { AcpContent, contentText } from "./prompt/AcpContent";
import { CopyButton } from "./CopyButton";
import { ApprovalBolt, Icon } from "./Icon";
import type { Versions } from "../lib/branches";
import { ToolDetail } from "./ToolDetail";
import { groupItems, type Group } from "../lib/timeline";
import { RetryNotice } from "./RetryNotice";
import { ActivityGroup } from "./ActivityGroup";

const statusGlyph: Record<string, string> = {
  pending: "·",
  in_progress: "…",
  completed: "✓",
  failed: "✕",
};

function ToolRow({
  tool,
  cwd,
  calls,
  autoApproved,
  selected,
  onSelect,
}: {
  tool: ToolCall;
  cwd?: string;
  calls: number;
  autoApproved: boolean;
  selected: boolean;
  onSelect: () => void;
}) {
  const stats = useMemo(() => toolStats(toolDiffs(tool)), [tool]);
  const status = tool.status ?? "pending";
  const changed = stats.added + stats.removed > 0;
  const selectable = hasToolDetail(tool);
  const background = toolIsBackgrounded(tool) && toolIsRunning(tool);
  const took = tool.finishedAt && tool.startedAt ? tool.finishedAt - tool.startedAt : 0;
  return (
    <tr
      className={[selected && "sel", selectable && "selectable"].filter(Boolean).join(" ")}
      tabIndex={selectable ? 0 : undefined}
      aria-selected={selected}
      onClick={selectable ? onSelect : undefined}
      onKeyDown={(event) => {
        if (selectable && (event.key === "Enter" || event.key === " ")) {
          event.preventDefault();
          onSelect();
        }
      }}
    >
      <td className="op">{toolKind(tool)}</td>
      <td className="title">
        {autoApproved && <ApprovalBolt applied />}
        {toolTitle(tool, cwd)}
      </td>
      <td className="delta">
        {background ? (
          "◔ background"
        ) : changed ? (
          <>
            <i>+{stats.added}</i> <u>−{stats.removed}</u>
          </>
        ) : calls > 0 ? (
          `${calls} call${calls === 1 ? "" : "s"}`
        ) : took >= 1000 ? (
          formatDuration(took)
        ) : null}
      </td>
      <td className={`state ${status}`} title={status.split("_").join(" ")}>
        {status === "in_progress" ? <span className="spin" /> : (statusGlyph[status] ?? "·")}
      </td>
    </tr>
  );
}

/** A program's nested calls, as bars on the program's own clock. */
function Lanes({ parent, calls, now, approved }: {
  parent: ToolCall;
  calls: ToolCall[];
  now: number;
  approved: ReadonlySet<string>;
}) {
  const start = parent.startedAt ?? now;
  const span = Math.max(1, (parent.finishedAt ?? now) - start);
  return (
    <tr className="lanes">
      <td colSpan={4}>
        {calls.map((call) => {
          const from = (call.startedAt ?? start) - start;
          const to = (call.finishedAt ?? now) - start;
          return (
            <div className="lane" key={call.toolCallId}>
              <span className="lane-kind">
                {approved.has(call.toolCallId) && <ApprovalBolt applied />}
                {call.name ?? toolKind(call)}
              </span>
              <span className="lane-track">
                <i
                  className={call.status === "failed" ? "failed" : toolIsRunning(call) ? "running" : undefined}
                  style={{
                    left: `${Math.min(100, (from / span) * 100)}%`,
                    width: `${Math.max(1, ((to - from) / span) * 100)}%`,
                  }}
                />
              </span>
              <span className="lane-time">{formatDuration(to - from)}</span>
            </div>
          );
        })}
      </td>
    </tr>
  );
}

const shortcut: Record<string, string> = {
  allow_once: "Y",
  allow_always: "A",
  reject_once: "N",
};

export function permissionShortcuts(permission: Permission) {
  const used = new Set<string>();
  return permission.options.map((option) => {
    const key = shortcut[option.kind];
    if (!key || used.has(key)) return undefined;
    used.add(key);
    return key;
  });
}

function permissionTarget(permission: Permission, cwd?: string) {
  const subject = permission.subject;
  if (subject?.type === "command") return (subject as { command: string }).command;
  if (subject?.type === "tool_call") {
    const { toolCall } = subject as { toolCall: ToolCall };
    const input = toolCall.rawInput as { command?: unknown; script?: unknown; CommandLine?: unknown } | null;
    const command = input?.command ?? input?.CommandLine ?? input?.script;
    return typeof command === "string" && command.trim() ? command : toolTitle(toolCall, cwd);
  }
  return permission.title ?? "Requested action";
}

export function PermissionGate({
  permission,
  cwd,
  from,
  disabled,
  onRespond,
  harnessName,
  onForce,
}: {
  permission: Permission;
  harnessName?: string;
  onForce?: (optionId: string, scope: "session" | "harness") => void;
  cwd?: string;
  from?: string;
  disabled: boolean;
  onRespond: (optionId?: string) => void;
}) {
  const keys = permissionShortcuts(permission);
  const primary = permission.options.findIndex((option) => option.kind.startsWith("allow"));
  const target = permissionTarget(permission, cwd);
  const once = permission.options.filter((option) => option.kind === "allow_once");
  const id = once.length === 1 ? once[0].optionId : undefined;
  const canForce = typeof id === "string" && id.trim() !== "" &&
    permission.options.filter((option) => option.optionId === id).length === 1;
  return (
    <div className="gate" role="group" aria-label="Permission required">
      <span className="cap">
        Permission{from ? ` — ${from}` : ""}
        {permission.title && permission.title !== target ? ` — ${permission.title}` : ""}
      </span>
      <span className="cmd permission-target">
        {target}
      </span>
      <div className="gate-actions">
        {permission.options.map((option, i) => (
          <button
            key={option.optionId}
            disabled={disabled}
            className={i === primary ? "primary" : undefined}
            onClick={() => onRespond(option.optionId)}
          >
            {option.name}
            {keys[i] && <kbd>{keys[i]}</kbd>}
          </button>
        ))}
        <button disabled={disabled} onClick={() => onRespond()}>
          Dismiss
        </button>
      </div>
      {onForce && canForce && (
        <details className="force-disclosure">
          <summary>Force approve all</summary>
          <p>
            Kernel will approve this request and future permission requests without asking,
            including destructive commands. This stays on when you resume the session.
          </p>
          <div className="force-scopes">
            <button disabled={disabled} onClick={() => onForce(id, "session")}>
              This session
            </button>
            {harnessName && (
              <button disabled={disabled} onClick={() => onForce(id, "harness")}>
                All {harnessName} sessions
              </button>
            )}
          </div>
          {harnessName && <p>The {harnessName} rule applies across projects until you turn it off.</p>}
        </details>
      )}
    </div>
  );
}

function Thought({ contents, expanded }: { contents: Content[]; expanded: boolean }) {
  const text = contents.map(contentText).join("\n");
  return (
    <details className="thought" open={expanded || undefined}>
      <summary>{thoughtHeading(text) ?? "Thought"}</summary>
      {contents.map((content, i) => (
        <AcpContent key={i} content={content} />
      ))}
    </details>
  );
}

function Notice({ when, severity, children }: {
  when: string;
  severity?: "warning" | "error";
  children: ReactNode;
}) {
  return (
    <div className={severity ? `event notice ${severity}` : "event notice"} title={when}>
      {severity && (
        <span role="img" aria-label={severity === "warning" ? "Warning" : "Error"}>
          <Icon name={severity} size={15} />
        </span>
      )}
      {children}
    </div>
  );
}

function Marker({ item, when }: { item: Exclude<Item, { kind: "tool" | "message" }>; when: string }) {
  switch (item.kind) {
    case "turn":
      return (
        <div className="turn-end">
          <span>
          {item.background > 0
            ? `◔ ${item.background} in background · ${formatDuration(item.ms)} so far`
            : `Worked for ${formatDuration(item.ms)}`}
          {item.stopReason && !["end_turn", "cancelled"].includes(item.stopReason) && ` · ${item.stopReason.split("_").join(" ")}`}
          {item.stopReason === "cancelled" && " · turn interrupted"}
          </span>
        </div>
      );
    case "landed":
      return (
        <div className={item.failed ? "turn-end failed" : "turn-end"}>
          <span>
            ↩ {item.title} {item.failed ? "failed" : "finished"} after {formatDuration(item.ms)}
          </span>
        </div>
      );
    case "notice": {
      const severity = item.severity === "warning" || item.severity === "error" ? item.severity : undefined;
      const redundant = severity && item.title.trim().toLowerCase() === severity;
      return (
        <Notice when={when} severity={severity}>
          <div>
            {item.title && !redundant && <strong>{item.title}</strong>}
            {item.description && <p>{item.description}</p>}
          </div>
        </Notice>
      );
    }
    case "compaction": {
      const failed = item.status === "failed" || !!item.error;
      const done = item.status !== "in_progress";
      return (
        <Notice when={when} severity={failed ? "error" : undefined}>
          <details>
            <summary>
              {!failed && "⇅ "}
              {!done
                ? "Compacting context…"
                : failed
                  ? `Compaction failed${item.error ? `: ${item.error}` : ""}`
                  : "Compacted context"}
              {done && item.finishedAt ? ` · ${formatDuration(item.finishedAt - item.startedAt)}` : ""}
            </summary>
            {item.summary.map((content, i) => (
              <AcpContent key={i} content={content} />
            ))}
          </details>
        </Notice>
      );
    }
    case "local":
      return (
        <Notice when={when} severity={item.failed ? "error" : undefined}>
          <div>
            <strong>{item.title}</strong>
            {item.text && <pre className="raw">{item.text}</pre>}
          </div>
        </Notice>
      );
  }
}

/** What a folded run did, e.g. "read 3 · search 2 · run 1". */
function runSummary(tools: ToolCall[]) {
  const counts = new Map<string, number>();
  for (const tool of tools) counts.set(toolKind(tool), (counts.get(toolKind(tool)) ?? 0) + 1);
  return [...counts].map(([kind, count]) => `${kind} ${count}`).join(" · ");
}

export type ScrollToTurn = (turn: number) => boolean;

export function Timeline({
  scrollToTurn,
  state,
  cwd,
  selectedId,
  inline,
  expandThoughts,
  collapseActivity,
  activityLive,
  children,
  now,
  arrival,
  onRewind,
  branches,
  onBranch,
  onSelect,
}: {
  scrollToTurn?: Ref<ScrollToTurn>;
  state: SessionState;
  cwd?: string;
  selectedId: string | null;
  inline: boolean;
  expandThoughts: boolean;
  collapseActivity: boolean;
  activityLive: boolean;
  children?: ReactNode;
  now: number;
  arrival: (key: string) => Date;
  onRewind?: (cursor: string, content: Content[], turn: number, position: number) => void;
  branches?: Map<number, Versions>;
  onBranch?: (session: SessionReference, turn: number) => void;
  onSelect: (toolCallId: string | null) => void;
}) {
  const rewindPoints = useMemo(() => {
    const points = new Map<string, string>();
    for (const [id, cursor] of state.cursors) {
      if (cursor.before && cursor.forkable) points.set(cursor.before, id);
    }
    return points;
  }, [state.cursors]);
  const { groups, nested } = useMemo(
    () => groupItems(state.items, collapseActivity),
    [state.items, collapseActivity],
  );
  const [toggled, setToggled] = useState<Record<string, boolean>>({});
  const approved = (tool: ToolCall) => state.autoApproved.has(tool.toolCallId);
  const hasApproval = (group: Group) => group.kind === "tools" && group.tools.some(
    tool => approved(tool) || nested.get(tool.toolCallId)?.some(approved),
  );
  // Stamp the entire replay and number turns before windowing the rendered rows.
  const { turns, turnRows } = useMemo(() => {
    const turns = new Map<string, number>();
    const turnRows: number[] = [];
    groups.forEach((group, index) => {
      arrival(group.key);
      if (group.kind === "context") {
        for (const entry of group.groups) arrival(entry.key);
      } else if (group.kind === "item" && group.item.kind === "message" && group.item.role === "user") {
        turns.set(group.key, turnRows.length);
        turnRows.push(index);
      }
    });
    return { turns, turnRows };
  }, [groups, arrival]);
  const list = useRef<HTMLDivElement>(null);
  const scroll = useContext(TimelineScroll);
  const rows = useVirtualizer({
    count: groups.length,
    getScrollElement: () => list.current?.closest<HTMLDivElement>(".timeline") ?? null,
    getItemKey: useCallback((index: number) => groups[index].key, [groups]),
    estimateSize: () => 110,
    initialOffset: scroll?.position?.offset,
    initialMeasurementsCache: scroll?.position?.measurements,
    initialRect: { width: 800, height: 800 },
    overscan: 6,
  });
  useImperativeHandle(scroll?.rows, () => rows, [rows]);
  useImperativeHandle(scrollToTurn, () => (turn) => {
    const index = turnRows[turn];
    if (index === undefined) return false;
    rows.scrollToIndex(index, { align: "center" });
    return true;
  }, [rows, turnRows]);

  function renderGroup(group: Group) {
    if (group.kind === "tools") {
      const when = formatTime(arrival(group.key));
      const selected = group.tools.some((tool) => tool.toolCallId === selectedId);
      const open = (inline && selected) || (toggled[group.key] ?? false);
      const stats = open ? null : toolStats(group.tools.flatMap(toolDiffs));
      const failed = group.tools.filter((tool) => tool.status === "failed").length;
      return (
        <div className="event tools" key={group.key} title={when}>
          <button
            type="button"
            className={open ? "run-fold open" : "run-fold"}
            aria-expanded={open}
            onClick={() => {
              if (inline && selected) onSelect(null);
              setToggled((previous) => ({ ...previous, [group.key]: !open }));
            }}
          >
            <Icon name="chevron" size={12} />
            <span>{group.tools.length} tool {group.tools.length === 1 ? "call" : "calls"}</span>
            <small>{runSummary(group.tools)}</small>
            {stats && stats.added + stats.removed > 0 && (
              <small className="stat">
                <i>+{stats.added}</i> <u>−{stats.removed}</u>
              </small>
            )}
            {failed > 0 && <small className="failed">{failed} failed</small>}
            {!open && hasApproval(group) && <ApprovalBolt applied />}
          </button>
          {open && (
            <table className="tool-table">
              <tbody>
                {group.tools.map((tool) => {
                  const selected = tool.toolCallId === selectedId;
                  const calls = nested.get(tool.toolCallId) ?? [];
                  const showCalls = calls.length > 0 && (toolIsRunning(tool) || selected);
                  return (
                    <Fragment key={tool.toolCallId}>
                      <ToolRow
                        tool={tool}
                        cwd={cwd}
                        calls={calls.length}
                        autoApproved={approved(tool) || (!showCalls && calls.some(approved))}
                        selected={selected}
                        onSelect={() => onSelect(tool.toolCallId)}
                      />
                      {showCalls && (
                        <Lanes parent={tool} calls={calls} now={now} approved={state.autoApproved} />
                      )}
                      {inline && selected && (
                        <tr className="inline-detail">
                          <td colSpan={4}>
                            <ToolDetail tool={tool} cwd={cwd} variant="inline" />
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      );
    }
    const { item } = group;
    const when = formatTime(arrival(group.key));
    if (item.kind !== "message")
      return <Marker key={group.key} item={item} when={when} />;
    if (item.role === "thought")
      return (
        <div className="event thought-row" key={group.key} title={when}>
          <Thought contents={item.content} expanded={expandThoughts} />
        </div>
      );
    const turn = turns.get(group.key);
    const cursor = turn !== undefined && rewindPoints.get(item.id);
    const versions = turn === undefined ? undefined : branches?.get(turn);
    return (
      <div className={`event ${item.role}`} key={group.key} data-turn={turn}>
        <div className="event-body">
          {item.content.map((content, i) => (
            <AcpContent key={i} content={content} role={item.role === "user" ? "user" : "assistant"} cwd={cwd} />
          ))}
        </div>
        <div className="event-meta" style={versions ? { opacity: 1 } : undefined}>
          {versions && turn !== undefined && (
            <>
              <button
                className="tool"
                aria-label="Previous version"
                title="Previous version"
                style={{ transform: "rotate(180deg)" }}
                disabled={!onBranch || versions.index === 0}
                onClick={() => onBranch?.(versions.sessions[versions.index - 1], turn)}
              >
                <Icon name="chevron" size={13} />
              </button>
              <span>{versions.index + 1}/{versions.sessions.length}</span>
              <button
                className="tool"
                aria-label="Next version"
                title="Next version"
                disabled={!onBranch || versions.index === versions.sessions.length - 1}
                onClick={() => onBranch?.(versions.sessions[versions.index + 1], turn)}
              >
                <Icon name="chevron" size={13} />
              </button>
            </>
          )}
          <time>{when}</time>
          {cursor && onRewind && (
            <button
              className="tool"
              title="Edit from here. Sending creates a branch. Files stay unchanged."
              aria-label="Rewind to before this message"
              onClick={() => onRewind(cursor, item.content, turn, state.items.indexOf(item))}
            >
              <Icon name="fork" size={14} />
            </button>
          )}
          <CopyButton text={() => item.content.map(contentText).join("\n\n")} />
        </div>
      </div>
    );
  }

  const liveContext = activityLive && groups[groups.length - 1]?.kind === "context";
  function renderRow(index: number) {
    const group = groups[index];
    if (group.kind === "retry") {
      return <RetryNotice key={group.key} group={group} when={formatTime(arrival(group.key))}
        live={activityLive && index === groups.length - 1} />;
    }
    if (group.kind !== "context") return renderGroup(group);
    const next = groups[index + 1];
    const live = liveContext && !next;
    const start = arrival(group.groups[0].key).getTime();
    const end = next ? arrival(next.key).getTime() : live ? now : start;
    return (
      <ActivityGroup
        key={group.key}
        group={group}
        autoApproved={group.groups.some(hasApproval)}
        cwd={cwd}
        live={live}
        elapsed={end - start}
        inlineId={inline ? selectedId : null}
      >
        {group.groups.map(renderGroup)}
      </ActivityGroup>
    );
  }

  return (
    <>
      <div ref={list} style={{ position: "relative", height: rows.getTotalSize() }}>
        {rows.getVirtualItems().map(({ key, index, start }) => (
          <div
            key={key}
            className="timeline-row"
            data-latest={index === groups.length - 1 || undefined}
            data-index={index}
            ref={rows.measureElement}
            style={{ top: start }}
          >
            {renderRow(index)}
          </div>
        ))}
      </div>
      {!liveContext && children}
    </>
  );
}
