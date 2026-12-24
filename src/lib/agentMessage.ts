import type { Item } from "./acp";

const prefix = "[Kernel message from agent ";

export function agentMessage(sender: string, body: string) {
  return `${prefix}${JSON.stringify(sender)}]\n${body}`;
}

// ACP replays these deliveries as prompts. Keep the original item for message
// reconciliation, but present the envelope as a notice in the timeline.
export function agentNotice(item: Item): Extract<Item, { kind: "notice" }> | undefined {
  if (item.kind !== "message" || item.role !== "user" || item.content.length !== 1) return;
  const [block] = item.content;
  const text = block.type === "text" && block.text;
  if (!text || !text.startsWith(prefix)) return;
  const end = text.indexOf("]\n", prefix.length);
  if (end < 0) return;
  try {
    const sender = JSON.parse(text.slice(prefix.length, end));
    const description = text.slice(end + 2);
    if (typeof sender !== "string" || !sender.trim() || !description.trim()) return;
    return { kind: "notice", id: item.id, severity: "info", title: `Message from agent ${sender}`, description };
  } catch {
    return;
  }
}
