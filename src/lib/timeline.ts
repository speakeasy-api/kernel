import { toolParent, type Item, type ToolCall } from "./acp";
import { agentNotice } from "./agentMessage";
import type { ProviderRetry } from "./providerRetry";

export interface RetryGroup {
  kind: "retry";
  key: string;
  notices: Extract<Item, { kind: "notice" }>[];
  latest: ProviderRetry;
}

export type Group =
  | { kind: "tools"; key: string; tools: ToolCall[] }
  | { kind: "item"; key: string; item: Exclude<Item, { kind: "tool" }> };

/** Consecutive top-level calls share one table; nested calls render under their parent. */
export function groupItems(items: Item[], collapseActivity = false) {
  const groups: (Group | RetryGroup)[] = [];
  const nested = new Map<string, ToolCall[]>();
  items.forEach((item, position) => {
    if (item.kind === "tool") {
      const parent = toolParent(item.tool);
      if (parent) {
        nested.set(parent, [...(nested.get(parent) ?? []), item.tool]);
        return;
      }
      const last = groups[groups.length - 1];
      if (last?.kind === "tools") last.tools.push(item.tool);
      else groups.push({ kind: "tools", key: `tools:${item.tool.toolCallId}`, tools: [item.tool] });
      return;
    }
    if (item.kind === "notice" && item.retry) {
      const last = groups[groups.length - 1];
      const retry = item.retry;
      // No request ID on the wire. Only join adjacent observations of an open request.
      if (last?.kind === "retry" && last.latest.status === "scheduled" &&
          last.latest.route === retry.route &&
          (retry.attempts > last.latest.attempts ||
            (retry.status === "stopped" && retry.attempts === last.latest.attempts))) {
        last.notices.push(item);
        last.latest = retry;
      } else {
        groups.push({ kind: "retry", key: `retry:${item.id}:${position}`, notices: [item], latest: retry });
      }
      return;
    }
    groups.push({ kind: "item", key: `${item.kind}:${item.id}:${position}`, item: agentNotice(item) ?? item });
  });
  return { groups: collapseActivity ? groupActivity(groups) : groups, nested };
}

export interface ContextGroup {
  kind: "context";
  key: string;
  groups: Group[];
}

/** Fold tools, thoughts and background results without crossing turn boundaries. */
function groupActivity(groups: (Group | RetryGroup)[]) {
  const rows: (Group | RetryGroup | ContextGroup)[] = [];
  for (const group of groups) {
    if (group.kind === "retry") {
      rows.push(group);
      continue;
    }
    const activity = group.kind === "tools" || group.item.kind === "landed" ||
      (group.item.kind === "message" && group.item.role === "thought");
    if (!activity) {
      rows.push(group);
      continue;
    }
    const last = rows[rows.length - 1];
    if (last?.kind === "context") last.groups.push(group);
    else rows.push({ kind: "context", key: `context:${group.key}`, groups: [group] });
  }
  return rows;
}
