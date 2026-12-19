import { useMemo, useState } from "react";
import type { ToolCall } from "../lib/acp";
import { relativePath, toolDiffs, toolStats, toolTitle } from "../lib/tools";
import { AcpContent } from "./prompt/AcpContent";
import { DiffLines } from "./DiffLines";

type Tab = "diff" | "output" | "source" | "input";

function Raw({ value }: { value: unknown }) {
  return (
    <pre className="raw">
      {typeof value === "string" ? value : JSON.stringify(value, null, 2)}
    </pre>
  );
}

export function ToolDetail({
  tool,
  cwd,
  variant,
}: {
  tool: ToolCall;
  cwd?: string;
  variant: "inspector" | "inline";
}) {
  const diffs = useMemo(() => toolDiffs(tool), [tool]);
  const stats = toolStats(diffs);
  const other = tool.content?.filter((content) => content.type !== "diff") ?? [];
  const tabs: Tab[] = [];
  if (diffs.length) tabs.push("diff");
  if (other.length || (tool.rawOutput !== undefined && tool.rawOutput !== null))
    tabs.push("output");
  const script = (tool.rawInput as { script?: unknown } | null | undefined)?.script;
  if (typeof script === "string") tabs.push("source");
  if (tool.rawInput !== undefined && tool.rawInput !== null) tabs.push("input");
  const [tab, setTab] = useState<Tab>();
  const active = tab && tabs.includes(tab) ? tab : tabs[0];

  const tabBar = (
    <div className="tool-tabs" role="tablist">
      {tabs.map((name) => (
        <button
          key={name}
          role="tab"
          aria-selected={name === active}
          className={name === active ? "on" : undefined}
          onClick={() => setTab(name)}
        >
          {name[0].toUpperCase() + name.slice(1)}
        </button>
      ))}
    </div>
  );

  const body = (
    <div className="tool-body">
      {active === "diff" &&
        diffs.map((diff, i) => (
          <section key={i} className="tool-diff">
            {diffs.length > 1 && (
              <header>
                <span>{diff.path ? relativePath(diff.path, cwd) : "File change"}</span>
              </header>
            )}
            <DiffLines lines={diff.lines} />
          </section>
        ))}
      {active === "output" && (
        <div className="pad">
          {other.map((content, i) => (
            <AcpContent key={i} content={content} />
          ))}
          {tool.rawOutput !== undefined && tool.rawOutput !== null && (
            <Raw value={tool.rawOutput} />
          )}
        </div>
      )}
      {active === "source" && (
        <div className="pad">
          <Raw value={script} />
        </div>
      )}
      {active === "input" && (
        <div className="pad">
          <Raw value={tool.rawInput} />
        </div>
      )}
      {!active && <p className="muted pad">Nothing to show yet.</p>}
    </div>
  );

  if (variant === "inline")
    return (
      <div className="tool-detail inline">
        <div className="tool-detail-head">
          <span>
            {diffs.length === 1 && diffs[0].path
              ? relativePath(diffs[0].path, cwd)
              : toolTitle(tool, cwd)}
          </span>
          {tabBar}
        </div>
        {body}
      </div>
    );

  return (
    <div className="tool-detail">
      <div className="tool-detail-head">
        {tabBar}
      </div>
      <div className="tool-detail-title">
        <span>{toolTitle(tool, cwd)}</span>
        {diffs.length > 0 && (
          <span className="stat">
            <i>+{stats.added}</i> <u>−{stats.removed}</u>
          </span>
        )}
      </div>
      {body}
    </div>
  );
}
