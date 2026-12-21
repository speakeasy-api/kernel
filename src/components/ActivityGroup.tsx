import { useLayoutEffect, useRef, type ReactNode } from "react";
import type { ContextGroup, Group } from "../lib/timeline";
import { formatDuration, thoughtHeading, toolKind, toolTitle } from "../lib/tools";
import { ApprovalBolt, Icon } from "./Icon";
import { contentText } from "./prompt/AcpContent";
import "./ActivityGroup.css";

function caption(group: Group, cwd?: string) {
  if (group.kind === "tools") {
    const tool = group.tools[group.tools.length - 1];
    return `${toolKind(tool)} ${toolTitle(tool, cwd)}`;
  }
  if (group.item.kind === "landed") {
    return `↩ ${group.item.title} ${group.item.failed ? "failed" : "finished"} after ${formatDuration(group.item.ms)}`;
  }
  const text = group.item.kind === "message" ? group.item.content.map(contentText).join("\n") : "";
  return thoughtHeading(text) ?? "Thought";
}

function ActivityLabel({ text, thought }: { text: string; thought: boolean }) {
  const current = useRef<HTMLSpanElement>(null);
  const outgoing = useRef<HTMLSpanElement>(null);
  const previous = useRef({ text, thought });

  useLayoutEffect(() => {
    const from = outgoing.current!;
    const to = current.current!;
    const last = previous.current;
    previous.current = { text, thought };
    if (last.text === text || to.closest("details")?.open) return;
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;

    from.textContent = last.text;
    from.className = last.thought ? "reasoning" : "";
    const options = { duration: 220, easing: "cubic-bezier(.22,.7,.3,1)" };
    const exit = from.animate({ transform: ["translateY(0)", "translateY(-85%)"], opacity: [1, 0] }, options);
    const enter = to.animate({ transform: ["translateY(85%)", "translateY(0)"], opacity: [0, 1] }, options);
    exit.onfinish = () => { from.textContent = ""; };
    return () => {
      exit.cancel();
      enter.cancel();
    };
  }, [text, thought]);

  return (
    <span className="activity-label" title={text}>
      <span aria-hidden="true" ref={outgoing} />
      <span ref={current} className={thought ? "reasoning" : undefined}>{text}</span>
    </span>
  );
}

export function ActivityGroup({
  group,
  autoApproved,
  cwd,
  live,
  elapsed,
  inlineId,
  children,
}: {
  group: ContextGroup;
  autoApproved: boolean;
  cwd?: string;
  live: boolean;
  elapsed: number;
  inlineId: string | null;
  children: ReactNode;
}) {
  const last = group.groups[group.groups.length - 1];
  const tools = group.groups.filter((row) => row.kind === "tools");
  const results = group.groups.flatMap((row) =>
    row.kind === "item" && row.item.kind === "landed" ? [row.item] : [],
  );
  const thoughts = group.groups.length - tools.length - results.length;
  const failed = tools.reduce(
    (count, row) => count + row.tools.filter((tool) => tool.status === "failed").length,
    results.filter((result) => result.failed).length,
  );
  const counts = [
    tools.length && `${tools.length} tool group${tools.length === 1 ? "" : "s"}`,
    thoughts && `${thoughts} thought${thoughts === 1 ? "" : "s"}`,
    results.length && `${results.length} background result${results.length === 1 ? "" : "s"}`,
  ].filter(Boolean).join(" · ");

  // Ctrl+O can select an inline tool while its enclosing group is folded.
  const details = useRef<HTMLDetailsElement>(null);
  const selected = inlineId && tools.some((row) => row.tools.some((tool) => tool.toolCallId === inlineId));
  useLayoutEffect(() => {
    if (selected) details.current!.open = true;
  }, [selected]);

  return (
    <details ref={details} className="event activity-group">
      <summary aria-busy={live}>
        <svg className="activity-stack" aria-hidden="true" width="17" height="17" viewBox="0 0 20 20"
          fill="none" stroke="currentColor" strokeWidth="1.35" strokeLinejoin="round">
          <path d="M1 14L10 18L19 14" />
          <path d="M1 10L10 14L19 10" />
          <path d="M1 6L10 2L19 6L10 10Z" />
        </svg>
        <ActivityLabel text={caption(last, cwd)} thought={last.kind === "item" && last.item.kind === "message"} />
        {failed > 0 && <small className="failed">{failed} failed</small>}
        <small className="activity-counts">{counts}</small>
        {(live || elapsed >= 500) && <time>{formatDuration(elapsed)}</time>}
        {autoApproved && <ApprovalBolt applied />}
        <Icon name="chevron" size={12} />
      </summary>
      <div className="activity-body">{children}</div>
    </details>
  );
}
