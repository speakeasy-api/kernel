import { ExpandableImage, ImageViewer } from "./ExpandableImage";
import {
  createContext,
  isValidElement,
  memo,
  useContext,
  useEffect,
  useState,
  type ReactNode,
} from "react";
import { invoke, remote, scoped } from "../../lib/mesh";
import { openPath, openUrl } from "@tauri-apps/plugin-opener";
import ReactMarkdown, { defaultUrlTransform } from "react-markdown";
import { common } from "lowlight";
import rehypeHighlight from "rehype-highlight";
import remarkGfm from "remark-gfm";
import type { Components } from "react-markdown";
import { runlet } from "../../lib/highlight";
import { CopyButton } from "../CopyButton";
import { MermaidDiagram } from "./MermaidDiagram";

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

// Previews already read from disk, so an image that mounts again shows at once.
const previews = new Map<string, Promise<string | null>>();

function loadPreview(path: string) {
  const key = scoped(path);
  let preview = previews.get(key);
  if (!preview) {
    preview = invoke<{ mimeType: string; data: string }>("acp_read_media", { path })
      .then(({ mimeType, data }) =>
        mimeType.startsWith("image/") ? `data:${mimeType};base64,${data}` : null,
      )
      .catch(() => {
        // The file may not exist yet; let a later mount try again.
        previews.delete(key);
        return null;
      });
    previews.set(key, preview);
  }
  return preview;
}

const CwdContext = createContext<string | undefined>(undefined);

/** Local and remote previews, matching the TUI: failures fall back to the label. */
function AgentImage({ src, alt }: { src?: string; alt?: string }) {
  const cwd = useContext(CwdContext);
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
    void loadPreview(path).then((preview) => {
      if (cancelled) return;
      if (preview) setLocal(preview);
      else setFailed(true);
    });
    return () => {
      cancelled = true;
    };
  }, [src, remote, cwd]);
  const shown = remote ? src : local;
  if (failed || !shown) return <span className="muted">{alt || src}</span>;
  return (
    <ExpandableImage className="content-image" src={shown} alt={alt ?? ""} onError={() => setFailed(true)} />
  );
}

// Unlabelled fences stay plain; guessing a language miscolours shell output.
const plugins = [remarkGfm];
const highlight = [
  [rehypeHighlight, { detect: false, ignoreMissing: true, languages: { ...common, runlet } }],
] as never;

function localPath(href: string) {
  if (!/^file:\/\/|^\/(?!\/)/i.test(href)) return;
  try {
    const url = new URL(href, "file:///");
    if (url.hostname || /%2f|%5c/i.test(url.pathname)) return;
    const path = decodeURIComponent(url.pathname);
    if (path.includes("\\") || path.includes("\0") || path.startsWith("//")) return;
    return path.replace(/^\/([a-z]:\/)/i, "$1");
  } catch {
    return;
  }
}

function fileKind(path: string) {
  if (/\.(png|jpe?g|gif|webp|svg)$/i.test(path)) return "image";
  if (/\.html?$/i.test(path)) return "html";
  if (/\.pdf$/i.test(path)) return "pdf";
  return "file";
}

function FileIcon({ kind }: { kind: ReturnType<typeof fileKind> }) {
  const paths = {
    html: "M2 4h20v16H2z M2 9h20 M6 6.5h1 M10 6.5h1",
    image: "M2 3h20v18H2z M2 17l6-6 5 5 3-3 6 6 M16 8h1",
    file: "M5 2h9l5 5v15H5z M14 2v6h5 M9 13h6 M9 17h4",
    pdf: "M5 2h9l5 5v15H5z M14 2v6h5 M8 17q7-12 4-8t4 6q-7-2-8 2",
  };
  return (
    <svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor"
      strokeWidth="1.7" strokeLinejoin="round" strokeLinecap="round">
      <path d={paths[kind]} />
    </svg>
  );
}

function MessageLink({ href = "", children }: { href?: string; children?: ReactNode }) {
  const cwd = useContext(CwdContext);
  const relative = cwd && !/^(?:[\w+.-]+:|[/#?])/.test(href) && /\.\w+$/.test(href.split(/[?#]/)[0]);
  const path = relative ? localPath(`${cwd.replace(/\/$/, "")}/${href}`) : localPath(href);
  if (path) return <FileLink key={scoped(path)} path={path} href={href}>{children}</FileLink>;
  if (!/^(https?|mailto):/i.test(href)) return <>{children}</>;
  return <OpenLink href={href} open={() => openUrl(href)}>{children}</OpenLink>;
}

function OpenLink({ open, children, ...props }: {
  open: () => Promise<void>;
  href: string;
  children: ReactNode;
  title?: string;
  className?: string;
}) {
  const [failed, setFailed] = useState(false);
  return (
    <>
      <a {...props} onClick={(event) => {
        event.preventDefault();
        setFailed(false);
        void open().catch(() => setFailed(true));
      }}>{children}</a>
      {failed && <span role="status"> Could not open link</span>}
    </>
  );
}

function FileLink({ path, href, children }: { path: string; href: string; children: ReactNode }) {
  const kind = fileKind(path);
  const [thumbnail, setThumbnail] = useState<string>();
  const [expanded, setExpanded] = useState(false);
  useEffect(() => {
    if (kind !== "image") return;
    let cancelled = false;
    void loadPreview(path).then((url) => {
      if (url && !cancelled) setThumbnail(url);
    });
    return () => { cancelled = true; };
  }, [kind, path]);

  const className = `file-link file-${kind}`;
  const label = <>
    {thumbnail ? <img src={thumbnail} alt="" onError={() => setThumbnail(undefined)} /> : <FileIcon kind={kind} />}
    {children}
  </>;
  async function open() {
    if (thumbnail) setExpanded(true);
    else await openPath(path);
  }
  return (
    <>
      {remote && !thumbnail ? (
        <span className={className} title={path}>{label}</span>
      ) : (
        <OpenLink href={href} title={path} className={className} open={open}>{label}</OpenLink>
      )}
      <CopyButton className="copy-path" label="Copy path" text={() => path} />
      {expanded && thumbnail && (
        <ImageViewer src={thumbnail} alt={nodeText(children) || path} close={() => setExpanded(false)} />
      )}
    </>
  );
}

// Defined once: a new function here is a new component type to React, which
// would unmount and reload every image and code block on each render.
const components: Components = {
  a: MessageLink,
  table: ({ children }) => (
    <div className="table-scroll">
      <table>{children}</table>
    </div>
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
        {language?.toLowerCase() === "mermaid" ? (
          <MermaidDiagram source={nodeText(children)} />
        ) : (
          <pre>{children}</pre>
        )}
      </div>
    );
  },
  img: ({ src, alt }) => <AgentImage src={typeof src === "string" ? src : undefined} alt={alt} />,
};

// Image sources are loaded by AgentImage, which accepts file:// URLs too.
const urlTransform = (url: string, key: string) =>
  key === "src" || (key === "href" && localPath(url)) ? url : defaultUrlTransform(url);

/** Memoized: the timeline re-renders every second while a turn runs. */
export const MarkdownMessage = memo(function MarkdownMessage({
  content,
  role,
  cwd,
}: MarkdownMessageProps) {
  return (
    <CwdContext.Provider value={cwd}>
      <div className={`markdown ${role}`}>
        <ReactMarkdown
          remarkPlugins={plugins}
          rehypePlugins={role === "assistant" ? highlight : undefined}
          components={components}
          urlTransform={urlTransform}
        >
          {content}
        </ReactMarkdown>
      </div>
    </CwdContext.Provider>
  );
});
