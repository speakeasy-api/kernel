import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { SessionReference } from "../lib/acp";
import { machine, transport } from "../lib/mesh";
import { prepareEnvironment } from "../lib/workspaces";
import { Icon } from "./Icon";
import { useMachines } from "./Machines";
import "./EnvironmentChanges.css";

type Review = { git: false } | {
  git: true;
  worktrees?: string[];
  status: string;
  base: string | null;
  patch: string;
  truncated: boolean;
};

export function EnvironmentChanges({ session }: { session: SessionReference }) {
  const machines = useMachines();
  const host = session.host ?? machine;
  const source = host || machines.status.hosting;
  const [open, setOpen] = useState(false);
  if (!source) return null;
  return <>
    <button className="quiet" type="button" aria-haspopup="dialog" onClick={() => setOpen(true)}>Changes</button>
    {open && createPortal(<ReviewDialog key={JSON.stringify([source, session.cwd, session.sessionId])}
      host={source} label={machines.label(host)} path={session.cwd}
      destination={machines.status.hosting} close={() => setOpen(false)} />, document.body)}
  </>;
}

function ReviewDialog({ host, label, path: initialPath, destination, close }: {
  host: string;
  label: string;
  path: string;
  destination: string | null;
  close: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const transfer = useRef<AbortController | undefined>(undefined);
  const [path, setPath] = useState(initialPath);
  const [review, setReview] = useState<Review>();
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [progress, setProgress] = useState("");
  const [copy, setCopy] = useState("");
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    dialog.current?.showModal();
    return () => transfer.current?.abort();
  }, []);
  useEffect(() => {
    let current = true;
    setReview(undefined);
    setError("");
    transport(host)<Review>("workspace_review", { path })
      .then(result => { if (current) setReview(result); })
      .catch(reason => { if (current) setError(String(reason)); });
    return () => { current = false; };
  }, [refresh, host, path]);

  async function bringBack() {
    if (!destination || destination === host || transfer.current) return;
    const controller = new AbortController();
    transfer.current = controller;
    setError("");
    setProgress("Creating a local copy…");
    try {
      const result = await prepareEnvironment({ host, path }, destination, controller.signal, setProgress);
      if (!controller.signal.aborted) setCopy(result.cwd);
    } catch (reason) {
      if (!controller.signal.aborted) setError(String(reason));
    } finally {
      setProgress("");
      transfer.current = undefined;
    }
  }

  async function copyPath() {
    try {
      await navigator.clipboard.writeText(copy);
      setCopied(true);
    } catch { setError("Select the path to copy it manually."); }
  }

  return <dialog className="machine-dialog environment-changes" ref={dialog} aria-labelledby="environment-title"
    onClose={close} onKeyDown={event => event.stopPropagation()}>
    <div className="machine-name">
      <div className="environment-heading">
        <h2 id="environment-title">Changes on {label}</h2>
        <button type="button" className="tool" aria-label="Refresh changes" disabled={!!progress || !!copy}
          onClick={() => setRefresh(value => value + 1)}><Icon name="refresh" /></button>
        <button type="button" className="tool" aria-label="Close" onClick={() => dialog.current?.close()}><Icon name="x" /></button>
      </div>
      {review?.git && review.worktrees && review.worktrees.length > 1 ? (
        <label>Working directory
          <select aria-label="Working directory" value={path} disabled={!!progress || !!copy}
            onChange={event => setPath(event.currentTarget.value)}>
            {review.worktrees.map(tree => <option key={tree} value={tree}>{tree}</option>)}
          </select>
        </label>
      ) : <code>{path}</code>}
      {!review && !error && <p role="status">Checking the working directory…</p>}
      {review?.git === false && <p>This folder has no Git history to compare.</p>}
      {review?.git && <div className="environment-preview" tabIndex={0}>
        {review.status && <>
          <h3>Working tree</h3>
          <pre>{review.status}</pre>
        </>}
        <h3>{review.base ? `Tracked changes since ${review.base.slice(0, 10)}` : "Tracked changes since HEAD"}</h3>
        {review.patch ? <pre>{review.patch}</pre> : <p>No tracked changes.</p>}
        {review.truncated && <p>The preview is truncated. The copy includes the full working state.</p>}
      </div>}
      {error && <p role="alert">{error}</p>}
      {copy ? <>
        <p role="status">Saved as a separate folder on this computer.</p>
        <code>{copy}</code>
        <footer><button type="button" onClick={() => void copyPath()}>{copied ? "Copied" : "Copy path"}</button></footer>
      </> : destination && destination !== host && <>
        <p>Create a separate copy of the current working directory. Your original folder stays unchanged.</p>
        <footer>{progress ? <>
          <span role="status">{progress}</span>
          <button type="button" onClick={() => transfer.current?.abort()}>Cancel</button>
        </> : <button className="primary" type="button" onClick={() => void bringBack()}>Copy to this computer</button>}</footer>
      </>}
    </div>
  </dialog>;
}
