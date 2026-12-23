import { useEffect, useRef, useState, type ReactNode } from "react";
import { transport } from "../lib/mesh";
import { launchDirectory, listWorkspaces, resolveWorkspace, type WorkspaceChoice, type WorkspaceList, type WorkspaceLimits } from "../lib/workspaces";
import "./WorkspacePicker.css";

function bytes(n: number) {
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let i = 0;
  while (n >= 1024 && i + 1 < units.length) { n /= 1024; i++; }
  return `${Number(n.toFixed(1))} ${units[i]}`;
}

export function useWorkspace(host: string | null, initial?: WorkspaceChoice) {
  const [choice, select] = useState(initial);
  const [list, setList] = useState<WorkspaceList>();
  const [revision, setRevision] = useState(0);
  const [pending, setPending] = useState(false);
  const [problem, setProblem] = useState("");
  useEffect(() => {
    if (!host) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    async function poll(target: string) {
      try {
        const result = await listWorkspaces(target);
        if (!stopped) setList(previous => result.error && !result.workspaces.length && previous
          ? { ...previous, error: result.error } : result);
      } catch (reason) {
        if (!stopped) setList(previous => ({ workspaces: previous?.workspaces ?? [], error: String(reason) }));
      }
      if (!stopped) timer = setTimeout(() => void poll(target), 3000);
    }
    void poll(host);
    return () => { stopped = true; clearTimeout(timer); };
  }, [host, revision]);

  async function update(action: () => Promise<void>) {
    setProblem("");
    setPending(true);
    try {
      await action();
      setRevision(n => n + 1);
    } catch (reason) { setProblem(String(reason)); }
    finally { setPending(false); }
  }

  return { host, choice, select, list, pending, update, problem, setProblem, refresh: () => setRevision(n => n + 1) };
}

export function workspaceTarget(sync: ReturnType<typeof useWorkspace>, path: string) {
  const { list, choice, host } = sync;
  const replica = resolveWorkspace(list?.workspaces ?? [], choice, path);
  const selected = replica ?? choice;
  const cwd = selected ? replica?.path ?? "" : path;
  const blocked = sync.pending || (!!host && !list) || !!(selected && (!host || list?.error || !replica?.ready || replica.paused));
  return {
    cwd, selected, replica, blocked,
    async check() {
      if (host && selected) return launchDirectory(await listWorkspaces(host), selected, cwd);
      return cwd;
    },
  };
}

function Limits({ limits, label, save }: {
  limits: WorkspaceLimits;
  label: string;
  save: (next: WorkspaceLimits) => Promise<void>;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [draft, setDraft] = useState(limits);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  function field(key: keyof WorkspaceLimits, title: string, min: number, max: number) {
    return <label>{title}<input type="number" min={min} max={max} required value={Number.isNaN(draft[key]) ? "" : draft[key]}
      onChange={e => setDraft({ ...draft, [key]: e.target.valueAsNumber })} /></label>;
  }
  async function apply() {
    if (saving || !dialog.current) return;
    for (const input of dialog.current.querySelectorAll("input")) if (!input.reportValidity()) return;
    setSaving(true);
    try { await save(draft); dialog.current?.close(); }
    catch (reason) { setError(String(reason)); }
    finally { setSaving(false); }
  }
  return <>
    <button type="button" onClick={() => { setDraft(limits); setError(""); dialog.current?.showModal(); }}>Limits</button>
    <dialog className="machine-dialog" ref={dialog} aria-label="Sync limits" onKeyDown={e => {
      e.stopPropagation();
      if (e.key === "Enter" && e.target instanceof HTMLInputElement) { e.preventDefault(); void apply(); }
    }}>
      <div className="machine-name workspace-limits">
        <h2>Sync limits · {label}</h2>
        <p>This workspace stops receiving files below the free space threshold. Set days to 0 to stop saving remote overwrites and deletions.</p>
        {field("reserve", "Keep free (%)", 1, 90)}
        {field("days", "Keep replaced files (days)", 0, 365)}
        <p>Bandwidth limits cover all workspaces on this machine. Use 0 for unlimited.</p>
        {field("upload", "Upload (KiB/s)", 0, 10000000)}
        {field("download", "Download (KiB/s)", 0, 10000000)}
        {error && <p role="alert">{error}</p>}
        <footer><button type="button" onClick={() => dialog.current?.close()}>Cancel</button>
          <button className="primary" type="button" disabled={saving} onClick={() => void apply()}>Save limits</button></footer>
      </div>
    </dialog>
  </>;
}

export function WorkspacePicker({ sync, path, label, onClear, disabled, children }: {
  sync: ReturnType<typeof useWorkspace>;
  path: string;
  label: string;
  onClear: () => void;
  disabled: boolean;
  children: ReactNode;
}) {
  const { choice, select, host, list, pending, problem, setProblem, update } = sync;
  const { replica, selected } = workspaceTarget(sync, path);
  const dialog = useRef<HTMLDialogElement>(null);
  const [name, setName] = useState("");
  const [scanning, setScanning] = useState(false);
  const files = replica?.files.toLocaleString();
  const error = list?.error;

  function share() {
    if (!host || !path.trim() || !name.trim() || pending || error || disabled) return;
    void update(async () => {
      const id = await transport(host)<string>("workspace_add", { path, name: name.trim() });
      select({ id, name: name.trim() });
      dialog.current?.close();
    });
  }

  return <div className="connect-row workspace-picker">
    <div className="workspace-heading">
      <label className="cap" htmlFor={selected || list?.workspaces.length ? "shared-workspace" : "workspace"}>Workspace</label>
      {host && !selected && !error && <button type="button" disabled={disabled || pending || !path.trim() || !list}
        aria-haspopup="dialog" onClick={() => {
          setProblem("");
          setName(path.split(/[\\/]/).filter(Boolean).pop() ?? "");
          dialog.current?.showModal();
        }}>Share folder…</button>}
    </div>
    {!!(selected || list?.workspaces.length) && <select id="shared-workspace" value={selected?.id ?? ""}
      disabled={pending || disabled} onChange={event => {
        const item = list?.workspaces.find(w => w.id === event.target.value);
        setProblem("");
        select(item);
        onClear();
      }}>
      <option value="">Folder on {label}</option>
      {choice && !replica && <option value={choice.id}>{choice.name}</option>}
      {list?.workspaces.map(w => <option key={w.id} value={w.id}>{w.name}{list.workspaces.some(other => other.id !== w.id && other.name === w.name) && ` · ${w.path}`}</option>)}
    </select>}
    {selected ? <div className="workspace-replica">
      <div role="status">
        {replica && <code>{replica.path}</code>}
        {!error && <p>{!host ? `${label} is offline` : !replica ? `Waiting for ${selected.name} on ${label}…` : <>
          <span data-ready={replica.ready}>{replica.state}</span>
          {!replica.paused && ` · ${files} ${replica.files === 1 ? "file" : "files"} · ${bytes(replica.bytes)}`}
          {replica.neededBytes > 0 && ` · ${bytes(replica.neededBytes)} remaining`}
          {replica.otherReady === undefined ? ` · ${replica.replicas} configured` :
            replica.otherReady ? ` · ${replica.otherReady} other ${replica.otherReady === 1 ? "host" : "hosts"} ready` : " · No other host ready"}
        </>}</p>}
      </div>
      {replica && host && <div className="workspace-actions">
        {replica.limits && <Limits key={replica.id} limits={replica.limits} label={label} save={async next => {
          await transport(host)("workspace_limits", { id: replica.id, ...next });
          sync.refresh();
        }} />}
        {!replica.paused && <button type="button" disabled={disabled || pending} onClick={() => {
          setScanning(true);
          void update(() => transport(host)<void>("workspace_scan", { id: replica.id }))
            .finally(() => setScanning(false));
        }}>{scanning ? "Scanning…" : "Sync now"}</button>}
        <button type="button" disabled={disabled || pending} onClick={() => void update(async () => {
          await transport(host)("workspace_pause", { id: replica.id, paused: !replica.paused });
        })}>{replica.paused ? "Resume sync" : "Pause sync"}</button>
      </div>}
    </div> : children}
    {error && <p className="workspace-issue">Sync unavailable on {label}: {error}</p>}
    {selected && problem && <p role="alert">{problem}</p>}
    <dialog ref={dialog} className="machine-dialog" aria-labelledby="share-title" onCancel={e => { if (pending) e.preventDefault(); }}
      onKeyDown={e => { e.stopPropagation(); if (e.key === "Enter" && e.target instanceof HTMLInputElement) { e.preventDefault(); share(); } }}>
      <div className="machine-name workspace-share">
        <h2 id="share-title">Share this folder?</h2>
        <code>{path}</code>
        <label>Workspace name<span><input maxLength={128} value={name} disabled={pending} onChange={e => setName(e.target.value)} /></span></label>
        <p>All computers hosting this mesh get a copy. Edits and deletions sync both ways. This includes hidden files and version control data unless excluded by <code>.stignore</code>.</p>
        <p>Syncthing saves conflicting edits as <code>.sync-conflict</code> copies.</p>
        {(problem || error) && <p role="alert">{problem || error}</p>}
        <footer>
          <button type="button" disabled={pending} onClick={() => dialog.current?.close()}>Cancel</button>
          <button type="button" className="primary" disabled={pending || !name.trim() || !!error} onClick={share}>{pending ? "Sharing…" : "Share folder"}</button>
        </footer>
      </div>
    </dialog>
  </div>;
}
