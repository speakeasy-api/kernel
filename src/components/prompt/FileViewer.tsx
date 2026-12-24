import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { openPath } from "@tauri-apps/plugin-opener";
import { highlightFile, isHtml, isMarkdown, lineRange } from "../../lib/filePreview";
import { invoke, remote } from "../../lib/mesh";
import { CopyButton } from "../CopyButton";
import "./FileViewer.css";

function Source({ path, href, text }: { path: string; href: string; text: string }) {
  const [html, setHtml] = useState<string>();
  const mark = useRef<HTMLDivElement>(null);
  const count = text.split("\n").length - Number(text.endsWith("\n"));
  const range = lineRange(href);
  useEffect(() => {
    let active = true;
    void highlightFile(path, text).then(value => { if (active) setHtml(value); }).catch(() => {});
    return () => { active = false; };
  }, [path, text]);
  useLayoutEffect(() => {
    mark.current?.scrollIntoView({ block: "center" });
  }, [href]);
  return (
    <div className="source-sheet">
      {range && range.start <= count && <div className="source-range" ref={mark} style={{
        top: `${range.start - 1}lh`, height: `${Math.min(count, range.end) - range.start + 1}lh`,
      }} />}
      <pre className="source-lines" aria-hidden="true">{Array.from({ length: count }, (_, i) => i + 1).join("\n")}</pre>
      <pre>{html ? <code dangerouslySetInnerHTML={{ __html: html }} /> : <code>{text}</code>}</pre>
    </div>
  );
}

export function FileViewer({ path, href, close, markdown }: {
  path: string;
  href: string;
  close: () => void;
  markdown: (text: string, cwd: string) => ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [text, setText] = useState<string>();
  const [error, setError] = useState("");
  const html = isHtml(path);
  const canPreview = html || isMarkdown(path);
  const [rendered, setRendered] = useState(canPreview && !lineRange(href));
  const name = path.slice(path.lastIndexOf("/") + 1);
  useLayoutEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);
  useEffect(() => {
    let active = true;
    void invoke<string>("acp_read_text", { path }).then(
      value => { if (active) setText(value); },
      reason => { if (active) setError(String(reason)); },
    );
    return () => { active = false; };
  }, [path]);

  return createPortal(
    <dialog ref={dialog} className="file-viewer" aria-label={`Preview ${name}`} onCancel={event => { event.stopPropagation(); close(); }}
      onKeyDown={event => event.stopPropagation()} onClick={event => {
        event.stopPropagation();
        if (event.target === event.currentTarget) close();
      }}>
      <div className="file-panel">
        <header>
          <strong title={path}>{name}</strong>
          {text !== undefined && <>
            {canPreview && <button onClick={() => setRendered(!rendered)}>{rendered ? "Source" : "Preview"}</button>}
            <CopyButton text={() => text} />
          </>}
          {!remote && <button onClick={() => void openPath(path).catch(() => setError("Could not open file externally."))}>Open externally</button>}
          <button onClick={close}>Close</button>
        </header>
        {error && <p role="alert">{error}</p>}
        {text === undefined ? (!error && <p role="status">Loading…</p>) : (
          <div key={String(rendered)} className="file-scroll" tabIndex={0}>
            {!text ? <p>Empty file</p>
              : !rendered ? <Source text={text} path={path} href={href} />
              : html ? <iframe title={name} sandbox="allow-scripts" referrerPolicy="no-referrer" srcDoc={text} />
              : markdown(text, path.slice(0, path.lastIndexOf("/")) || "/")}
          </div>
        )}
      </div>
    </dialog>, document.body,
  );
}
