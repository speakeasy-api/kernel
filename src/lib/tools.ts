import { diffLines, diffStats, patchDiffs, type DiffLine } from "./diff";
import type { Content, ToolCall } from "./acp";

const kindLabels: Record<string, string> = {
  read: "read",
  edit: "edit",
  delete: "delete",
  move: "move",
  search: "search",
  execute: "run",
  think: "think",
  fetch: "fetch",
  switch_mode: "mode",
};

export function toolKind(tool: ToolCall) {
  return (tool.kind && kindLabels[tool.kind]) ?? "tool";
}

export function relativePath(path: string, cwd?: string) {
  if (!cwd) return path;
  const root = cwd.endsWith("/") ? cwd : `${cwd}/`;
  return path.startsWith(root) ? path.slice(root.length) : path;
}

export function toolTitle(tool: ToolCall, cwd?: string) {
  if (tool.title) return tool.title;
  const path = tool.locations?.[0]?.path;
  return path ? relativePath(path, cwd) : tool.toolCallId;
}

export interface ToolDiff {
  path?: string;
  lines: DiffLine[];
}

/** v2 diffs carry full texts when the agent can supply them, otherwise a Git patch. */
export function contentDiffs(content: Content): ToolDiff[] {
  const path = content.changes?.[0]?.path ?? content.path;
  if (content.oldText != null || content.newText != null)
    return [{ path, lines: diffLines(content.oldText, content.newText) }];
  if (content.patch?.text) return patchDiffs(content.patch.text);
  return [{ path, lines: [] }];
}

export function toolDiffs(tool: ToolCall): ToolDiff[] {
  return (tool.content ?? [])
    .filter((content) => content.type === "diff")
    .flatMap((content) => contentDiffs(content));
}

export function toolStats(diffs: ToolDiff[]) {
  return diffs.reduce(
    (total, diff) => {
      const stats = diffStats(diff.lines);
      return {
        added: total.added + stats.added,
        removed: total.removed + stats.removed,
      };
    },
    { added: 0, removed: 0 },
  );
}

export function hasToolDetail(tool: ToolCall) {
  return (
    (tool.content?.length ?? 0) > 0 ||
    tool.rawInput !== undefined ||
    tool.rawOutput !== undefined
  );
}

export function formatTime(date: Date) {
  return date.toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
}

export function formatAge(iso: string, now = Date.now()) {
  const seconds = Math.max(0, (now - new Date(iso).getTime()) / 1000);
  if (seconds < 60) return "now";
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  if (seconds < 604800) return `${Math.floor(seconds / 86400)}d`;
  return `${Math.floor(seconds / 604800)}w`;
}

export function formatDuration(ms: number) {
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m${String(seconds % 60).padStart(2, "0")}s`;
  return `${Math.floor(minutes / 60)}h${String(minutes % 60).padStart(2, "0")}m`;
}

/** The latest heading in streamed reasoning, used as its folded label. */
export function thoughtHeading(text: string) {
  const headings = [...text.matchAll(/^\s*(?:#{1,6}\s+(.+)|\*\*(.+?)\*\*\s*)$/gm)];
  const last = headings[headings.length - 1];
  return last ? (last[1] ?? last[2]).trim() : null;
}
