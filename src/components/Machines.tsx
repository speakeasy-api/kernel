import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useSettings } from "../hooks/useSettings";
import { machine, setMachine, transport, type MeshStatus } from "../lib/mesh";
import type { Profile } from "../lib/profiles";
import { syncCatalog, type Harness, type SessionReference } from "../lib/acp";
import { selectStore, removeHost } from "../lib/store";
import { openUrl } from "@tauri-apps/plugin-opener";
import { QRCodeSVG } from "qrcode.react";
import { Icon } from "./Icon";
import { PairScanner } from "./PairScanner";
import "./Machines.css";
import { ConnectMachine, MachineDiscovery, PairingRequests, type Peer } from "./MachineDiscovery";

const standalone: MeshStatus = { mobile: false, local: null, hosting: null, inviting: false, joined: false, known: [], reconnecting: false, hosts: {} };
interface Info {
  name: string;
  states: Record<string, 'attention' | 'working'>;
}
type Action = {
  kind: "launch";
  session: Harness & { host: string };
  profile?: Profile;
} | {
  kind: 'resume' | 'fork' | 'rename' | 'archive';
  session: SessionReference;
  name?: string;
};

function nameKey(network: string, id: string) {
  return `mesh:${network}:${id}:name`;
}

function cachedName(network: string | undefined, id: string) {
  if (!network) return "";
  try { return localStorage.getItem(nameKey(network, id)) ?? ""; }
  catch { return ""; }
}

function useMachineState() {
  const [status, setStatus] = useState<MeshStatus>(standalone);
  const [loaded, setLoaded] = useState(false);
  const initialized = useRef(false);
  const [failure, setFailure] = useState("");
  const [info, setInfo] = useState<Record<string, Info>>({});
  const [filter, setFilter] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [showSessions, setShowSessions] = useState(false);
  const [revision, setRevision] = useState(0);
  const current = useRef(standalone);
  const action = useRef<Action | undefined>(undefined);
  const sequence = useRef(0);
  const seeded = useRef(new Set<string>());
  const polling = useRef(false);
  const lastStatus = useRef(0);
  const syncing = useRef(new Map<string, symbol>());

  function choose(id: string, next?: Action) {
    const { network, hosting } = current.current;
    action.current = next;
    setMachine(id, network, hosting ?? "");
    selectStore(id);
    setRevision(n => n + 1);
  }
  // One refresh per reachable host, independent of status checks. A stalled
  // peer must not block another host or detection of a new route.
  async function refreshHost(next: MeshStatus, id: string) {
    if (syncing.current.has(id)) return;
    const token = Symbol();
    syncing.current.set(id, token);
    const valid = () => syncing.current.get(id) === token;
    const meta = transport(id)<Info>("mesh_info").then(value => {
      if (!value || !valid()) return;
      setInfo(old => ({ ...old, [id]: value }));
      if (next.network && cachedName(next.network, id) !== value.name) {
        try { localStorage.setItem(nameKey(next.network, id), value.name); }
        catch { /* Continue with the live name if storage is unavailable. */ }
      }
    });
    const sync = syncCatalog(id, id === next.hosting ? "" : id, !seeded.current.has(id)).then(ok => {
      if (ok && valid()) {
        seeded.current.add(id);
        setRevision(n => n + 1);
      }
    });
    await Promise.allSettled([meta, sync]);
    if (valid()) syncing.current.delete(id);
  }

  async function refresh() {
    const request = ++sequence.current;
    polling.current = true;
    try {
      const next = "__TAURI_INTERNALS__" in window ? await invoke<MeshStatus>("mesh_status") : standalone;
      if (request !== sequence.current) return;
      const previous = current.current;
      const reset = previous.network !== next.network || previous.joined !== next.joined;
      // A backgrounded phone can miss both halves of a network handoff.
      // Reattach its viewer even if the host has already become reachable.
      const stale = initialized.current && (previous.local !== next.local || Date.now() - lastStatus.current > 30000);
      lastStatus.current = Date.now();
      current.current = next;
      if (reset) {
        seeded.current.clear();
        syncing.current.clear();
        setInfo({});
        setFilter(null);
      }
      for (const id of Object.keys(previous.hosts)) {
        if (reset || stale || !(id in next.hosts)) {
          syncing.current.delete(id);
          removeHost(id);
        }
      }
      // Keep the selected host during an outage, including when some other
      // peer is still live. Never send a command to a fallback machine.
      const ids = Object.keys(next.hosts);
      const target = !reset && machine ? machine : next.mobile ? ids[0] ?? next.known?.[0] ?? "" : "";
      const restored = target && target in next.hosts && (stale || !(target in previous.hosts));
      if (next.mobile && !machine && target) setShowSessions(true);
      if (!initialized.current || reset || restored || target !== machine || previous.hosting !== next.hosting) {
        choose(target);
      }
      initialized.current = true;
      setStatus(next);
      setLoaded(true);
      setFailure("");
      for (const id of ids) void refreshHost(next, id);
    } catch (error) { setFailure(String(error)); }
    finally { if (request === sequence.current) polling.current = false; }
  }
  useEffect(() => {
    const poll = () => {
      if (!document.hidden && !polling.current) void refresh();
    };
    void refresh();
    const timer = setInterval(poll, 3000);
    document.addEventListener("visibilitychange", poll);
    window.addEventListener("online", poll);
    window.addEventListener("pageshow", poll);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", poll);
      window.removeEventListener("online", poll);
      window.removeEventListener("pageshow", poll);
    };
  }, []);
  const peers = new Set([...Object.keys(status.hosts), ...(status.known ?? [])]);
  if (machine) peers.add(machine);
  if (status.hosting) peers.delete(status.hosting);
  const hosts = status.mobile ? [...peers] : ["", ...peers];
  const online = (id: string) => id ? id in status.hosts : !status.mobile;
  const label = (id: string) => id ? info[id]?.name || cachedName(status.network, id) || id : "This computer";
  const color = (id: string) => {
    const hue = [...id].reduce((hash, c) => ((hash + c.charCodeAt(0)) * 137) % 360, 0);
    return `light-dark(hsl(${hue} 38% 36%), hsl(${hue} 49% 76%))`;
  };
  return { status, loaded, failure, refresh, choose, action, info, hosts, online, label, color,
    filter, setFilter, open, setOpen, revision, showSessions, setShowSessions };
}
const Mesh = createContext<ReturnType<typeof useMachineState> | null>(null);
export function useMachines() { return useContext(Mesh)!; }

export function MachineRoot({ children }: { children: ReactNode }) {
  const state = useMachineState();
  const { loaded, failure, open, setOpen, status } = state;
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { if (open) dialog.current?.showModal(); }, [open]);
  if (!loaded) return <div className="machine-setup">{failure || "Opening Kernel…"}</div>;
  return <Mesh.Provider value={state}>
    {!status.mobile && <PairingRequests refresh={state.refresh} />}
    {status.mobile && !machine ? <main className="machine-setup"><Setup /></main> :
      <div key={machine ? `${status.network}:${machine}` : "local"} style={{ display: "contents" }}>{children}</div>}
    <dialog ref={dialog} className="machine-dialog" onClose={() => setOpen(false)} onKeyDown={e => e.stopPropagation()}>
      {open && <MachineList close={() => dialog.current?.close()} />}
    </dialog>
  </Mesh.Provider>;
}

function Setup() {
  useSettings();
  return <section><div className="cap">Kernel</div><MachineList /></section>;
}

export function Machines() {
  const { hosts, online, label, filter, setOpen, status } = useMachines();
  const connected = hosts.filter(online).length;
  const pending = status.joined && (!connected || status.reconnecting);
  const summary = !connected || !status.local ? "Reconnecting…" : `${connected}/${hosts.length} online`;
  return <button className="machine-switch" onClick={() => setOpen(true)}>
    <span>{filter === null ? "All machines" : label(filter)}</span>
    <span data-connected={status.joined && !pending || undefined}>
      {status.warning ? "Check mesh" : pending ? summary : status.joined ? `${connected} connected` : "Machines"} ⌄
    </span>
  </button>;
}

export function HostPicker({ host, onSelect, disabled }: {
  host: string;
  onSelect: (host: string) => void;
  disabled: boolean;
}) {
  const { hosts, label, online, info, status } = useMachines();
  if (hosts.length < 2 && hosts.includes(host) && !host) return null;
  return <label className="connect-row launch-host"><span className="cap">Run on</span>
    <select value={host} disabled={disabled} onChange={event => onSelect(event.target.value)}>
      {!hosts.includes(host) && <option value={host} disabled>{label(host)} · Offline</option>}
      {hosts.map(id => <option key={id} value={id} disabled={!online(id)}>
        {label(id)}{!id && status.hosting && info[status.hosting]?.name ? ` · ${info[status.hosting].name}` : ""}
        {!online(id) ? " · Offline" : ""}
      </option>)}
    </select>
  </label>;
}

function CopyInvitation({ code }: { code: string }) {
  const [copied, setCopied] = useState(false);
  const [manual, setManual] = useState(false);
  async function copy() {
    try { await navigator.clipboard.writeText(code); setCopied(true); }
    catch { setManual(true); }
  }
  return manual ? <label className="machine-name">Copy this invitation
    <input readOnly value={code} onFocus={e => e.target.select()} />
  </label> : <button onClick={() => void copy()}>{copied ? "Invitation copied" : "Copy invitation"}</button>;
}

function MachineList({ close }: { close?: () => void }) {
  const { status, choose, refresh, setFilter, filter, info, label, online, hosts } = useMachines();
  const [editing, setEditing] = useState<{ id: string; code?: string }>();
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [invite, setInvite] = useState("");
  const [connecting, setConnecting] = useState<Peer>();
  const [leaving, setLeaving] = useState(false);
  const [hosting, setHosting] = useState(false);
  const showing = useRef(false);
  function hideCode() {
    if (!showing.current) return;
    showing.current = false;
    void invoke("mesh_invite", { show: false }).catch(() => {});
  }
  useEffect(() => hideCode, []);
  useEffect(() => {
    if (invite && (!status.inviting || !status.local)) {
      hideCode();
      setInvite("");
    }
  }, [invite, status.inviting, status.local]);

  function select(id: string) {
    close?.();
    setFilter(null);
    choose(id === status.hosting ? "" : id);
  }
  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError("");
    try { await action(); }
    catch (reason) { setError(String(reason)); }
    finally { setBusy(false); }
  }
  async function showCode() {
    showing.current = true;
    const code = await invoke<string>("mesh_invite", { show: true });
    await refresh();
    if (showing.current) setInvite(code);
  }
  async function join(code: string) {
    const match = /^kernel:pair:v1:([\d.]+):[a-f0-9]{64}$/i.exec(code.trim());
    if (!match) { setError("Scan a Kernel QR code or paste a complete invitation."); return; }
    setError("");
    setName("");
    setEditing({ id: match[1], code: code.trim() });
  }
  if (connecting) return <ConnectMachine peer={connecting} paired={hosts.includes(connecting.ip)}
    hosting={!!status.hosting} refresh={refresh} back={() => setConnecting(undefined)} />;
  if (editing) return <form className="machine-name" onSubmit={event => {
    event.preventDefault();
    void run(async () => {
      const host = editing.code ? await invoke<string>("mesh_join", { code: editing.code }) : editing.id;
      if (editing.code) setEditing({ id: host });
      if (!editing.code || name.trim()) await transport(host)("mesh_info", { name: name.trim() });
      await refresh();
      setEditing(undefined);
      if (editing.code) select(host);
    });
  }}>
    <h2>{editing.code ? `Pair with ${editing.id}?` : "Rename machine"}</h2>
    <p>This name will appear beside its sessions on every paired device.</p>
    <label>Device name {editing.code && "(optional)"}
      <span><input value={name} placeholder={editing.id} onChange={e => setName([...e.target.value].slice(0, 64).join(""))} />
        <small>{[...name].length}/64</small></span>
    </label>
    <p>Leave blank to use {editing.id}.</p>
    {error && <p role="alert">{error}</p>}
    <footer><button type="button" disabled={busy} onClick={() => setEditing(undefined)}>Cancel</button>
      <button className="primary" disabled={busy}>{editing.code ? "Pair device" : "Save name"}</button></footer>
  </form>;
  const { mobile, local, joined } = status;
  if (leaving && joined) return <div className="machine-name machine-leave">
    <h2>{status.hosting ? "Stop hosting and leave?" : "Leave this mesh?"}</h2>
    <p>{status.hosting && "Other devices will lose access to this computer. "}You’ll need a new invitation to rejoin.</p>
    {error && <p role="alert">{error}</p>}
    <footer>
      <button disabled={busy} onClick={() => setLeaving(false)}>Cancel</button>
      <button disabled={busy} onClick={() => void run(async () => {
        await invoke("mesh_leave");
        await refresh();
        close?.();
      })}>Leave mesh</button>
    </footer>
  </div>;
  return <div className="machine-list">
    <header className="machine-title"><h2 tabIndex={-1} autoFocus>{invite ? "Pair a device" : mobile && !joined ? "Connect a computer" : "Machines"}</h2>
      {close && <button aria-label="Close" onClick={close}><Icon name="x" size={19} /></button>}
    </header>
    {local && <p className="machine-address">Tailscale <code>{local}</code></p>}
    {invite ? <div className="pair-actions">
      <QRCodeSVG value={invite} size={240} marginSize={4} level="M" title="Single-use Kernel pairing code" />
      <p>On your other device, scan this code or paste the invitation in Machines. Keep this window open. The invitation works once and expires in two minutes.</p>
      <CopyInvitation code={invite} />
      <button className="primary" onClick={() => select(status.hosting!)}>Open this host</button>
      <button className="quiet" onClick={() => { hideCode(); setInvite(""); }}>Hide code</button>
    </div> : <>
      {status.warning && <p role="alert">{status.warning}</p>}
      {hosts.length > 0 && <div className="machine-hosts">
        <button className="machine-all" aria-pressed={filter === null} onClick={() => { setFilter(null); close?.(); }}>
          <Icon name="grid" />All machines{filter === null && <Icon name="check" />}
        </button>
        {hosts.map(id => {
          const target = id || status.hosting;
          const path = status.hosts[id];
          return <div className="machine-entry" key={id}>
            <button disabled={!online(id)} aria-pressed={filter === id} onClick={() => {
              setFilter(id);
              if (id !== machine) choose(id);
              close?.();
            }}>
              <Icon name="monitor" />
              <span>{label(id)}
                <small>{!id ? target ? `Hosting · ${info[target]?.name || target}` : "Local" : !path ? "Offline" : path.length === 1 ? "Direct" : `Via ${label(path[0])}`}</small>
              </span>
              {filter === id && <Icon name="check" />}
            </button>
            {!mobile && local && id && <button aria-label={`Manage ${label(id)} over SSH`} onClick={() =>
              setConnecting({ name: label(id), ip: id, os: "", online: online(id) })}>SSH</button>}
            {target && online(id) && <button aria-label={`Rename ${label(id)}`} title="Rename" onClick={() => {
              setName(info[target]?.name || "");
              setEditing({ id: target });
            }}><Icon name="pencil" /></button>}
          </div>;
        })}
      </div>}
      {!mobile && local && !hosting && !busy && <MachineDiscovery hosts={[...hosts, local]} select={peer => {
        if (!/ios|android/i.test(peer.os)) setConnecting(peer);
        else if (status.hosting) void run(showCode);
        else setHosting(true);
      }} />}
      <div className="pair-actions">
        {!local ? <>
          <strong>Tailscale isn’t connected</strong>
          {joined ? <p>Kernel will reconnect automatically when Tailscale is back online.</p> : <>
            <p>Install Tailscale and connect both devices to the same tailnet to use the device mesh.{!mobile && " Local sessions still work without it."}</p>
            <button className="primary" onClick={() => void run(() => openUrl("https://tailscale.com/download"))}>Get Tailscale ↗</button>
          </>}
          <button onClick={() => void refresh()}>Check again</button>
        </> : busy ? <p role="status">Connecting…</p> : <>
          {joined && (status.reconnecting || !Object.keys(status.hosts).length) && <p>Reconnecting to your machines…</p>}
          {!mobile && !status.hosting && (hosting ? <>
            <p>Paired devices can run commands as you on this computer. Only pair devices you trust.</p>
            <button className="primary" onClick={() => void run(async () => {
              await invoke("mesh_join", { code: null });
              setHosting(false);
              await showCode();
            })}>Start hosting and show QR code</button>
            <button onClick={() => setHosting(false)}>Cancel</button>
          </> : <button className="primary" onClick={() => setHosting(true)}>Host this computer</button>)}
          {!joined && !hosting && <>
            <p>On the computer you want to connect to, open <strong>All machines → Host this computer</strong> to show its pairing code.</p>
            <PairScanner mobile={mobile} join={join} />
            <details className="machine-invitation">
              <summary>Paste invitation</summary>
              <form className="machine-name" onSubmit={event => {
                event.preventDefault();
                void join(String(new FormData(event.currentTarget).get("code")));
              }}>
                <label>Invitation<span><input type="password" name="code" required autoComplete="off" /></span></label>
                <button>Review invitation</button>
              </form>
            </details>
          </>}
        </>}
        {error && <p role="alert">{error}</p>}
      </div>
      {joined && !hosting && <footer className="machine-footer">
        <button disabled={busy} onClick={() => { setError(""); setLeaving(true); }}>Leave mesh</button>
        {local && status.hosting && <button disabled={busy} onClick={() => void run(showCode)}>
          <Icon name="qr" />Pair with QR code
        </button>}
      </footer>}
    </>}
  </div>;
}
