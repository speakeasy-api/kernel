import { toolParent, type Item, type ToolCall } from "./acp";
import { agentNotice } from "./agentMessage";

export type Group =
  | { kind: "tools"; key: string; tools: ToolCall[] }
  | { kind: "item"; key: string; item: Exclude<Item, { kind: "tool" }> };

/** Consecutive top-level calls share one table; nested calls render under their parent. */
export function groupItems(items: Item[], collapseActivity = false) {
  const groups: Group[] = [];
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
function groupActivity(groups: Group[]) {
  const rows: (Group | ContextGroup)[] = [];
  for (const group of groups) {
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
