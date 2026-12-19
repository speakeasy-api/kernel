import { isValidElement, useEffect, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import ReactMarkdown from "react-markdown";
import rehypeHighlight from "rehype-highlight";
import remarkGfm from "remark-gfm";
import type { Components } from "react-markdown";
import { CopyButton } from "../CopyButton";

interface MarkdownMessageProps {
  content: string;
  role: "user" | "assistant";
  cwd?: string;
}

function nodeText(node: ReactNode): string {
  if (typeof node === "string") return node;
  if (Array.isArray(node)) return node.map(nodeText).join("");
  if (node && typeof node === "object" && "props" in node)
    return nodeText((node.props as { children?: ReactNode }).children);
  return "";
}

/** Local and remote previews, matching the TUI: failures fall back to the label. */
function AgentImage({ src, alt, cwd }: { src?: string; alt?: string; cwd?: string }) {
  const [local, setLocal] = useState<string>();
  const [failed, setFailed] = useState(false);
  const remote = !!src && /^https?:\/\//i.test(src);
  useEffect(() => {
    if (!src || remote) return;
    const path = src.startsWith("file://")
      ? decodeURIComponent(src.slice("file://".length))
      : src.startsWith("/") || !cwd
        ? src
        : `${cwd.replace(/\/$/, "")}/${src}`;
    let cancelled = false;
    invoke<{ mimeType: string; data: string }>("acp_read_media", { path })
      .then(({ mimeType, data }) => {
        if (!cancelled && mimeType.startsWith("image/")) setLocal(`data:${mimeType};base64,${data}`);
        else if (!cancelled) setFailed(true);
      })
      .catch(() => {
        if (!cancelled) setFailed(true);
      });
    return () => {
      cancelled = true;
    };
  }, [src, remote, cwd]);
  const shown = remote ? src : local;
  if (failed || !shown) return <span className="muted">{alt || src}</span>;
  return (
    <img className="content-image" src={shown} alt={alt ?? ""} onError={() => setFailed(true)} />
  );
}

// Unlabelled fences stay plain; guessing a language miscolours shell output.
const highlight = [[rehypeHighlight, { detect: false, ignoreMissing: true }]] as never;

export function MarkdownMessage({ content, role, cwd }: MarkdownMessageProps) {
  const components: Components = {
    a: ({ href, children }) => (
      <a
        href={href}
        onClick={(event) => {
          event.preventDefault();
          if (href && /^(https?|mailto):/i.test(href)) void openUrl(href);
        }}
      >
        {children}
      </a>
    ),
    pre: ({ children }) => {
      const code = Array.isArray(children) ? children[0] : children;
      const className = isValidElement<{ className?: string }>(code) ? code.props.className : "";
      const language = /language-([\w+#-]+)/.exec(className ?? "")?.[1];
      return (
        <div className="code-block">
          <header>
            <span>{language ?? "text"}</span>
            <CopyButton text={() => nodeText(children).replace(/\n$/, "")} />
          </header>
          <pre>{children}</pre>
        </div>
      );
    },
    img: ({ src, alt }) => <AgentImage src={typeof src === "string" ? src : undefined} alt={alt} cwd={cwd} />,
  };
  return (
    <div className={`markdown ${role}`}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        rehypePlugins={role === "assistant" ? highlight : undefined}
        components={components}
      >
        {content}
      </ReactMarkdown>
    </div>
  );
}
