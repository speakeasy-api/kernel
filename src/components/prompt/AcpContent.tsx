import { MarkdownMessage } from "./MarkdownMessage";
import type { Content, ToolCall } from "../../lib/acp";

export function AcpContent({
  content,
  role = "assistant",
}: {
  content: Content;
  role?: "user" | "assistant";
}) {
  if (content.type === "text")
    return <MarkdownMessage content={content.text ?? ""} role={role} />;
  if (content.type === "content" && content.content)
    return <AcpContent content={content.content} role={role} />;
  if (content.type === "diff")
    return (
      <details className="acp-diff" open>
        <summary>{content.path ?? "File change"}</summary>
        {content.oldText != null && (
          <pre className="removed">{content.oldText}</pre>
        )}
        <pre className="added">{content.newText ?? ""}</pre>
      </details>
    );
  if (content.type === "resource" && content.resource?.text)
    return <pre>{content.resource.text}</pre>;
  return (
    <p className="muted">
      {content.name ??
        content.resource?.uri ??
        content.uri ??
        `${content.type} content (preview unavailable)`}
    </p>
  );
}

export function AcpTool({ tool }: { tool: ToolCall }) {
  return (
    <details
      className="acp-tool"
      open={tool.status === "in_progress" || tool.status === "pending"}
    >
      <summary>
        <span>{tool.title ?? tool.toolCallId}</span>
        <small>{tool.status ?? "pending"}</small>
      </summary>
      {tool.rawInput !== undefined && (
        <details>
          <summary>Input</summary>
          <pre>{JSON.stringify(tool.rawInput, null, 2)}</pre>
        </details>
      )}
      {tool.content?.map((content, i) => (
        <AcpContent key={i} content={content} />
      ))}
      {tool.rawOutput !== undefined && (
        <details>
          <summary>Output</summary>
          <pre>{JSON.stringify(tool.rawOutput, null, 2)}</pre>
        </details>
      )}
    </details>
  );
}
