import { useMemo, useState } from "react";
import type { ToolCall } from "../lib/acp";
import { relativePath, toolDiffs, toolStats, toolTitle } from "../lib/tools";
import { highlight } from "../lib/highlight";
import { AcpContent, contentText } from "./prompt/AcpContent";
import { CopyButton } from "./CopyButton";
import { DiffLines } from "./DiffLines";

type Tab = "diff" | "output" | "source" | "input";

function Code({ text, language, label }: { text: string; language?: "json" | "runlet"; label?: string }) {
  const html = useMemo(() => (language ? highlight(text, language) : null), [text, language]);
  return (
    <div className="code-block">
      {label && (
        <header>
          <span>{label}</span>
          <CopyButton text={() => text} />
        </header>
      )}
      {html === null ? (
        <pre className="raw">{text}</pre>
      ) : (
        <pre className="raw" dangerouslySetInnerHTML={{ __html: html }} />
      )}
    </div>
  );
}

/** Parses text that is a JSON object or array; anything else is not structured. */
function structured(text: string): unknown {
  const trimmed = text.trim();
  if (!/^[[{]/.test(trimmed)) return undefined;
  try {
    return JSON.parse(trimmed);
  } catch {
    return undefined;
  }
}

/** What a shell-like tool reports: streams and an exit status, nothing else. */
function shellResult(value: unknown) {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const { stdout, stderr, exit_code, success, ...rest } = value as Record<string, unknown>;
  if (Object.keys(rest).length || (typeof stdout !== "string" && typeof stderr !== "string"))
    return null;
  return {
    stdout: typeof stdout === "string" ? stdout.replace(/\n$/, "") : "",
    stderr: typeof stderr === "string" ? stderr.replace(/\n$/, "") : "",
    exit: typeof exit_code === "number" ? exit_code : undefined,
    failed: success === false || (typeof exit_code === "number" && exit_code !== 0),
  };
}

function Value({ value }: { value: unknown }) {
  const parsed = typeof value === "string" ? structured(value) : value;
  if (parsed === undefined) return <Code text={String(value)} />;
  const shell = shellResult(parsed);
  if (shell)
    return (
      <>
        {shell.stdout && <Code text={shell.stdout} label="stdout" />}
        {shell.stderr && <Code text={shell.stderr} label="stderr" />}
        {!shell.stdout && !shell.stderr && <p className="muted">No output.</p>}
        {(shell.exit !== undefined || shell.failed) && (
          <p className={shell.failed ? "exit failed" : "exit"}>
            {shell.exit !== undefined ? `exit ${shell.exit}` : "failed"}
          </p>
        )}
      </>
    );
  return <Code text={JSON.stringify(parsed, null, 2)} language="json" label="json" />;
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
  const hasRaw = tool.rawOutput !== undefined && tool.rawOutput !== null;
  // Agents often send the result twice: as text content and as raw output.
  const rawKey = hasRaw
    ? JSON.stringify(typeof tool.rawOutput === "string" ? (structured(tool.rawOutput) ?? tool.rawOutput) : tool.rawOutput)
    : undefined;
  const other = (tool.content ?? []).filter((content) => {
    if (content.type === "diff") return false;
    if (!hasRaw) return true;
    const text = contentText(content);
    return JSON.stringify(structured(text) ?? text) !== rawKey;
  });
  const tabs: Tab[] = [];
  if (diffs.length) tabs.push("diff");
  if (other.length || hasRaw)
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
          {other.map((content, i) =>
            structured(contentText(content)) !== undefined ? (
              <Value key={i} value={contentText(content)} />
            ) : (
              <AcpContent key={i} content={content} />
            ),
          )}
          {hasRaw && <Value value={tool.rawOutput} />}
        </div>
      )}
      {active === "source" && (
        <div className="pad">
          <Code text={String(script)} language="runlet" label="runlet" />
        </div>
      )}
      {active === "input" && (
        <div className="pad">
          <Code
            text={typeof tool.rawInput === "string" ? tool.rawInput : JSON.stringify(tool.rawInput, null, 2)}
            language="json"
            label="json"
          />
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
