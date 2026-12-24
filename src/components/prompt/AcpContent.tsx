import { useContext, useMemo } from "react";
import { linkedPath } from "../../lib/filePreview";
import { FileLink, MarkdownMessage } from "./MarkdownMessage";
import type { Content } from "../../lib/acp";
import { contentDiffs, relativePath } from "../../lib/tools";
import { DiffLines } from "../DiffLines";
import { TerminalsContext } from "../TerminalsContext";

function Diff({ content, cwd }: { content: Content; cwd?: string }) {
  const diffs = useMemo(() => contentDiffs(content), [content]);
  return (
    <>
      {diffs.map((diff, i) => (
        <section className="tool-diff" key={i}>
          <header>
            <span>{diff.path ? relativePath(diff.path, cwd) : "File change"}</span>
          </header>
          <DiffLines lines={diff.lines} />
        </section>
      ))}
    </>
  );
}

function TerminalOutput({ id }: { id?: string }) {
  const terminal = useContext(TerminalsContext)[id ?? ""];
  if (!terminal) return <p className="muted">Terminal output is not available.</p>;
  const exit = terminal.exitStatus;
  return (
    <section className="terminal">
      {terminal.command && <header>$ {terminal.command}</header>}
      <pre className="raw">{terminal.output || " "}</pre>
      {exit && (
        <footer>
          {exit.signal ? `signal ${exit.signal}` : `exit ${exit.exitCode ?? "unknown"}`}
        </footer>
      )}
    </section>
  );
}

/** The original text of a block, for copying; rendered chrome is not included. */
export function contentText(content: Content): string {
  if (content.type === "text") return content.text ?? "";
  if (content.type === "content" && content.content) return contentText(content.content);
  if (content.type === "resource") return content.resource?.text ?? "";
  return content.name ?? content.uri ?? "";
}

export function AcpContent({
  content,
  role = "assistant",
  cwd,
}: {
  content: Content;
  role?: "user" | "assistant";
  cwd?: string;
}) {
  if (content.type === "text")
    return <MarkdownMessage content={content.text ?? ""} role={role} cwd={cwd} />;
  if (content.type === "content" && content.content)
    return <AcpContent content={content.content} role={role} cwd={cwd} />;
  if (content.type === "diff") return <Diff content={content} cwd={cwd} />;
  if (content.type === "terminal") return <TerminalOutput id={content.terminalId} />;
  if (content.type === "image" && content.data && content.mimeType?.startsWith("image/"))
    return (
      <img
        className="content-image"
        src={`data:${content.mimeType};base64,${content.data}`}
        alt={content.name ?? "Attached image"}
      />
    );
  if (content.type === "audio")
    return (
      <span className="content-link">
        <span className="kind">audio</span>
        {content.name ?? content.mimeType ?? "Attached audio"}
      </span>
    );
  if (content.type === "resource_link") {
    const path = content.uri && linkedPath(content.uri, cwd);
    if (path && content.uri) return (
      <span className="markdown">
        <FileLink key={path} href={content.uri} path={path}>{content.name ?? path}</FileLink>
      </span>
    );
    return (
      <span className="content-link" title={content.uri}>
        <span className="kind">file</span>
        {content.name ?? content.uri}
      </span>
    );
  }
  if (content.type === "resource" && content.resource?.text)
    return <pre className="raw">{content.resource.text}</pre>;
  return (
    <p className="muted">
      {content.name ??
        content.resource?.uri ??
        content.uri ??
        `${content.type} content (preview unavailable)`}
    </p>
  );
}
