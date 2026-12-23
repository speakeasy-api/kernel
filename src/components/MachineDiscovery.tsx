import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { sendNotification } from "@tauri-apps/plugin-notification";
import { ensureNotifications } from "../lib/notify";
import { Icon } from "./Icon";
import "./MachineDiscovery.css";

export interface Peer {
  ip: string;
  name: string;
  os: string;
  online: boolean;
}

export function MachineDiscovery({ hosts, select }: { hosts: string[]; select: (peer: Peer) => void }) {
  const [peers, setPeers] = useState<Peer[]>([]);
  const [pending, setPending] = useState(true);
  const [error, setError] = useState("");
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    let disposed = false;
    setPending(true);
    invoke<Peer[]>("mesh_discover").then(list => {
      if (disposed) return;
      setPeers(list.sort((a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name)));
      setError("");
    }).catch(reason => {
      if (!disposed) { setPeers([]); setError(String(reason)); }
    }).finally(() => { if (!disposed) setPending(false); });
    return () => { disposed = true; };
  }, [revision]);

  const available = peers.filter(peer => !hosts.includes(peer.ip));
  const offline = available.filter(peer => !peer.online);
  const row = (peer: Peer) => <button key={peer.ip} disabled={!peer.online} onClick={() => select(peer)}>
    <Icon name={/ios|android/i.test(peer.os) ? "phone" : "monitor"} />
    <span>{peer.name}<small>{peer.os} · {peer.ip}</small></span>
    {peer.online && <span className="peer-action">Connect <Icon name="chevron" size={13} /></span>}
  </button>;
  return <section className="machine-discovery">
    <header><h3 className="cap">Discovered on Tailscale</h3>
      <button title="Refresh" aria-label="Refresh machines" disabled={pending} onClick={() => setRevision(n => n + 1)}><Icon name="refresh" size={15} /></button>
    </header>
    {error ? <p role="alert">{error}</p> : pending ? <p role="status">Checking Tailscale…</p> : !available.length && <p>No other machines found.</p>}
    <div className="discovery-peers">
      {available.filter(peer => peer.online).map(row)}
      {offline.length > 0 && <details>
        <summary><Icon name="chevron" size={14} />Offline ({offline.length})</summary>
        {offline.map(row)}
      </details>}
    </div>
  </section>;
}

interface ConnectProps {
  peer: Peer;
  hosting: boolean;
  paired: boolean;
  refresh: () => Promise<void>;
  back: () => void;
}

type Action = "request" | "check" | "install" | "connect";
const progress: Record<Action, string> = {
  request: "Waiting for approval on the other computer…",
  check: "Checking Kernel and harnesses…",
  install: "Installing Kernel on the other computer…",
  connect: "Pairing the remote host…",
};

export function ConnectMachine({ peer, hosting, paired, refresh, back }: ConnectProps) {
  const [ssh, setSsh] = useState(paired);
  const [user, setUser] = useState("");
  const [pending, setPending] = useState<Action>();
  const [result, setResult] = useState("");
  const [error, setError] = useState("");
  const [checked, setChecked] = useState(false);
  const [done, setDone] = useState(false);
  async function run(action: Action) {
    setPending(action);
    if (action === "check") setChecked(false);
    setResult("");
    setError("");
    try {
      const pairing = action === "request" || action === "connect";
      if (pairing && !hosting) await invoke("mesh_join", { code: null });
      const ip = peer.ip;
      const message = action === "request"
        ? await invoke<string>("mesh_request", { ip })
        : await invoke<string>("mesh_provision", { ip, user: user.trim(), action });
      setResult(message);
      if (action === "check") setChecked(true);
      if (pairing) setDone(true);
    } catch (reason) { setError(String(reason)); }
    finally { await refresh(); setPending(undefined); }
  }
  return <div className="machine-list machine-connect">
    <header><h2>{peer.name}</h2><button disabled={!!pending} onClick={back}>{done ? "Done" : "Back"}</button></header>
    <p className="machine-address">{peer.os || "Tailscale"}<code>{peer.ip}</code></p>
    {!done && <>
      {!paired && <div className="connection-method">
        <button aria-pressed={!ssh} disabled={!!pending} onClick={() => { setSsh(false); setError(""); setResult(""); }}>In Kernel</button>
        <button aria-pressed={ssh} disabled={!!pending} onClick={() => { setSsh(true); setError(""); }}>Over SSH</button>
      </div>}
      {ssh ? <form className="machine-name" onSubmit={event => { event.preventDefault(); void run("check"); }}>
        <p>Use an existing SSH login that works without a password prompt.</p>
        <label>SSH username<span><input required autoCapitalize="none" spellCheck={false} disabled={!!pending} value={user} onChange={e => {
          setUser(e.target.value); setChecked(false); setError(""); setResult("");
        }} /></span></label>
        <button disabled={!!pending || !user.trim()}>Check connection</button>
      </form> : <p>Open Kernel on {peer.name} to approve the request within 90 seconds.</p>}
    </>}
    {pending && <p role="status">{progress[pending]}</p>}
    {result && <p role="status">{result}</p>}
    {error && <p role="alert">{error}</p>}
    {!done && !pending && (!ssh || checked) && <>
      {ssh && <>
        <p>Copy this build to {peer.name}. Updating Kernel restarts its login service if it’s already installed.</p>
        <button onClick={() => void run("install")}>Install or update Kernel</button>
      </>}
      {!paired && <>
        <p>{!hosting && "This computer will start hosting. "}All devices in this mesh can run commands and access files on both hosts.{ssh && " The remote host will start automatically at login."}</p>
        <button className="primary" onClick={() => void run(ssh ? "connect" : "request")}>
          {ssh ? "Pair installed host" : "Send pairing request"}
        </button>
      </>}
    </>}
  </div>;
}

interface Request { id: string; ip: string; name: string }

export function PairingRequests({ refresh }: { refresh: () => Promise<void> }) {
  const [request, setRequest] = useState<Request>();
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    let disposed = false;
    const listener = listen<Request>("mesh-request", ({ payload }) => {
      if (disposed) return;
      setRequest(payload);
      setError("");
      void ensureNotifications().then(granted => {
        if (granted) sendNotification({ title: "Kernel pairing request", body: `${payload.name} (${payload.ip}) wants to connect.` });
      });
    });
    const subscription = listener.catch(reason => console.error("Could not listen for pairing requests", reason));
    return () => { disposed = true; void subscription.then(stop => stop?.()); };
  }, []);
  useEffect(() => {
    if (!request) return;
    dialog.current?.showModal();
    const timer = setTimeout(() => setRequest(undefined), 90_000);
    return () => clearTimeout(timer);
  }, [request]);
  if (!request) return null;
  async function respond(id: string, allow: boolean) {
    setPending(true);
    try {
      await invoke("mesh_respond", { id, allow });
      setRequest(current => current?.id === id ? undefined : current);
      if (allow) await refresh();
    } catch (reason) { setError(String(reason)); }
    finally { setPending(false); }
  }
  return <dialog className="machine-dialog" ref={dialog} aria-labelledby="pairing-request" onKeyDown={e => e.stopPropagation()}
    onCancel={e => { e.preventDefault(); if (!pending) void respond(request.id, false); }}>
    <div className="machine-name machine-connect">
      <h2 id="pairing-request">Allow {request.name} to connect?</h2>
      <p>Tailscale address: {request.ip}</p>
      <p>This computer will start hosting. Every device in the requesting mesh can run commands as you and access your files.</p>
      {error ? <><p role="alert">{error}</p><button onClick={() => setRequest(undefined)}>Close</button></> :
        <footer>
          <button disabled={pending} onClick={() => void respond(request.id, false)}>Decline</button>
          <button className="primary" disabled={pending} onClick={() => void respond(request.id, true)}>Allow and host</button>
        </footer>}
    </div>
  </dialog>;
}
