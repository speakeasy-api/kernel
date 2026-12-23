import { WorkspacePicker, useWorkspace, workspaceTarget } from "./WorkspacePicker";
import { prepareWorkspace, type WorkspaceChoice, type WorkspaceSource } from "../lib/workspaces";
import { HostPicker, useMachines } from "./Machines";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { readVisibility, useDiscovery, visibilityKey } from "../hooks/useDiscovery";
import { ChoiceRail } from "./ChoiceRail";
import { isModel, readProfiles, writeProfiles, type Profile } from "../lib/profiles";
import { readSessions, type Harness } from "../lib/acp";
import {
  harnessName,
  launchPreset,
  type HarnessChoice,
} from "../lib/registry";
import { machine, transport } from "../lib/mesh";
import { Icon } from "./Icon";
import "./HarnessPicker.css";
import "./RemoteWorkspace.css";

type Directory = { path: string; directories: string[] };

function RemoteWorkspace({ host, cwd, onSelect, disabled }: {
  host: string;
  cwd: string;
  onSelect: (path: string) => void;
  disabled: boolean;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [path, setPath] = useState<string | null>(null);
  const [folder, setFolder] = useState<Directory>();
  const [error, setError] = useState<string>();

  useEffect(() => {
    if (path === null) return;
    let cancelled = false;
    transport(host)<Directory>("mesh_directories", { path })
      .then((result) => { if (!cancelled) setFolder(result); })
      .catch((reason) => { if (!cancelled) setError(String(reason)); });
    return () => { cancelled = true; };
  }, [host, path]);

  function browse(next: string) {
    setError(undefined);
    setFolder(undefined);
    setPath(next);
  }

  const current = folder?.path ?? "";
  const separator = current.startsWith("/") ? "/" : "\\";
  const root = current.startsWith("/") ? "/" : current.slice(0, 3);
  const parent = current.slice(0, Math.max(root.length, current.lastIndexOf(separator)));
  const prefix = current.endsWith(separator) ? current : current + separator;

  return (
    <>
      <button
        type="button"
        aria-haspopup="dialog"
        disabled={disabled}
        onClick={() => {
          browse(cwd);
          dialog.current?.showModal();
        }}
      >
        Browse…
      </button>
      <dialog
        ref={dialog}
        className="remote-workspace"
        aria-labelledby="remote-heading"
        onClose={() => setPath(null)}
        onKeyDown={(event) => event.stopPropagation()}
      >
        <header>
          <strong id="remote-heading">Remote workspace</strong>
          <button type="button" onClick={() => dialog.current?.close()}>Cancel</button>
        </header>
        <code dir="auto" aria-live="polite">{current || path || "Home"}</code>
        <div key={current} className="remote-folders">
          {error ? <p role="alert">{error}</p> : !folder ? <p role="status">Loading folders…</p> : (
            <>
              {current !== root && (
                <button type="button" onClick={() => browse(parent)}>
                  <Icon name="up" /> Parent folder
                </button>
              )}
              {folder.directories.map((name) => (
                <button type="button" key={name} onClick={() => browse(prefix + name)}>
                  <Icon name="folder" /> <span>{name}</span><Icon name="chevron" />
                </button>
              ))}
              {!folder.directories.length && <p>No subfolders</p>}
            </>
          )}
        </div>
        <footer>
          <button type="button" onClick={() => browse("")} disabled={!path}>Home</button>
          <button
            type="button"
            className="primary"
            disabled={!current || disabled}
            onClick={() => {
              onSelect(current);
              dialog.current?.close();
            }}
          >
            Use folder
          </button>
        </footer>
      </dialog>
    </>
  );
}

function HarnessInfo({ choice, checking, failed }: {
  choice: HarnessChoice;
  checking: boolean;
  failed: boolean;
}) {
  return (
    <span className="harness-info" title={choice.executable ?? undefined}>
      <strong>{choice.name}</strong>
      {checking ? <small>Checking…</small> : failed ? <small>Check failed</small> : (
        <small>{choice.requirement ?? <code>{choice.command}</code>}</small>
      )}
    </span>
  );
}

function ManageProfiles({ host, profiles, onSave }: { host: string; profiles: Profile[]; onSave: (next: Profile[]) => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [draft, setDraft] = useState(profiles);
  const [error, setError] = useState("");

  function save() {
    const next = draft.map((profile) => ({ ...profile, name: profile.name.trim() }));
    const names = new Set(next.map((profile) => profile.name.toLowerCase()));
    if (names.has("") || names.size !== next.length) {
      setError("Give each profile a unique name.");
      return;
    }
    try {
      writeProfiles(next, host);
      dialog.current?.close();
      onSave(next);
    } catch {
      setError("Could not save profile changes in local storage.");
    }
  }

  return (
    <>
      <button type="button" aria-haspopup="dialog" onClick={() => {
        setDraft(profiles);
        setError("");
        dialog.current?.showModal();
      }}>Manage profiles…</button>
      <dialog className="harness-menu" ref={dialog} aria-labelledby="profiles-title" onKeyDown={(event) => {
        event.stopPropagation();
        if (event.key === "Enter" && event.target instanceof HTMLInputElement) {
          event.preventDefault();
          save();
        }
      }}>
        <div className="harness-toolbar">
          <strong id="profiles-title">Manage profiles</strong>
          <button type="button" onClick={() => dialog.current?.close()}>Cancel</button>
          <button type="button" className="primary" onClick={save}>Save</button>
        </div>
        <p>Rename or remove profiles. Changes do not affect existing sessions.</p>
        {error && <p role="alert">{error}</p>}
        <div className="harness-list">
          {draft.map((profile, index) => (
            <div className="profile-edit" key={profile.id}>
              <input aria-label={"Profile name " + (index + 1)} value={profile.name} onChange={(event) => {
                setDraft(draft.map((item) => item === profile ? { ...item, name: event.target.value } : item));
              }} />
              <button type="button" aria-label={"Remove " + profile.name}
                onClick={() => setDraft(draft.filter((item) => item !== profile))}>Remove</button>
            </div>
          ))}
          {!draft.length && <p>Save to remove all profiles.</p>}
        </div>
      </dialog>
    </>
  );
}

function ProfileInfo({ profile, unavailable }: { profile: Profile; unavailable: boolean }) {
  const harness = harnessName({ ...profile.harness, cwd: "" });
  const model = profile.options.find(isModel);
  const details = profile.options.filter((option) => option !== model).map((option) =>
    option.type === "boolean" ? option.name + ": " + option.label : option.label,
  );
  const summary = model?.label ?? details.shift() ?? harness;
  const meta = unavailable ? harness + " unavailable" : [harness, ...details.slice(0, 2)].join(" · ");
  return (
    <span className="profile-info" title={[profile.name, summary, meta].join(" · ")}>
      <strong>{profile.name}</strong>
      <span>{summary}</span>
      <small>{meta}</small>
    </span>
  );
}

interface ConnectProps {
  defaultCwd: string;
  recent: string[];
  ready: boolean;
  connecting: boolean;
  onStart: (harness: Harness, profile?: Profile) => Promise<unknown>;
  onClose?: () => void;
  run: (action: () => Promise<unknown>) => void;
}

interface LaunchTarget {
  host: string;
  workspace?: WorkspaceChoice;
  source?: WorkspaceSource;
  preset?: string;
}

export function ConnectPanel(props: ConnectProps) {
  const [target, setTarget] = useState<LaunchTarget>({ host: machine });
  // Only the workspace ID travels across machines. Re-discover executables,
  // profiles and paths for the target without changing the active session.
  return <ConnectForm {...props} key={target.host} {...target} onTarget={setTarget} />;
}

function ConnectForm({ host, workspace, preset, onTarget, source, defaultCwd, recent, ready, connecting, onStart, onClose, run }: ConnectProps & LaunchTarget & {
  onTarget: (target: LaunchTarget) => void;
}) {
  const machines = useMachines();
  const remote = !!host;
  const [path, setPath] = useState(workspace || source || machine !== host ? "" : defaultCwd);
  const [origin, setOrigin] = useState(source);
  const [submitting, setSubmitting] = useState(false);
  const locked = !machines.online(host) || submitting;
  const sync = useWorkspace(machines.online(host) ? host || machines.status.hosting : null, workspace);
  const target = workspaceTarget(sync, path);
  const cwd = origin?.path ?? target.replica?.path ?? path;
  const [folders] = useState(() => host === machine ? recent : [...new Set(readSessions(host).map(s => s.cwd))].slice(0, 6));
  const { choices, checking, failed, refresh } = useDiscovery(host);
  const [enabled, setEnabled] = useState(readVisibility);
  const [profiles, setProfiles] = useState(() => readProfiles(host));
  const [selection, setSelection] = useState(preset);
  const menu = useRef<HTMLDialogElement>(null);
  const form = useRef<HTMLFormElement>(null);
  const shown = choices.filter((choice) => enabled.includes(choice.id));
  const profile = profiles.find((item) => selection === "profile:" + item.id);
  const selected = profile
    ? choices.find((choice) => choice.id === profile.harness.harnessId)
    : shown.find((choice) => choice.id === selection)
      ?? (selection !== "custom" ? shown.find((choice) => choice.executable) : undefined);
  const custom = !profile && (selection === "custom" || (!selected && !checking));
  const customProfile = profile && !profile.harness.harnessId;
  const unavailable = !custom && !customProfile && (checking || failed || !selected?.executable);
  const [executable, setExecutable] = useState("");
  const [args, setArgs] = useState("[]");
  const [extraDirs, setExtraDirs] = useState("");

  function toggle(id: string, visible: boolean) {
    const next = visible ? [...enabled, id] : enabled.filter((item) => item !== id);
    setEnabled(next);
    if (!visible && selection === id) setSelection(undefined);
    try {
      localStorage.setItem(visibilityKey, JSON.stringify(next));
    } catch {
      // Session-only settings.
    }
  }

  function submit(event: FormEvent) {
    event.preventDefault();
    if (unavailable || !ready || locked || target.blocked) return;
    run(async () => {
      let parsed: string[] = [];
      if (custom) {
        const values: unknown = JSON.parse(args);
        if (!Array.isArray(values) || !values.every(arg => typeof arg === "string"))
          throw new Error("Arguments must be a JSON array of strings.");
        parsed = values;
      }
      setSubmitting(true);
      try {
        const active = () => !!form.current;
        if (origin && !sync.host) throw new Error("The destination is offline.");
        const directory = origin && sync.host
          ? await prepareWorkspace(origin, sync.host, active)
          : await target.directory(active);
        if (!active() || directory === undefined) return;
        const launch = customProfile ? { ...profile.harness, cwd: directory }
          : selected ? launchPreset(selected, directory)
          : { cwd: directory, executable: executable.trim(), args: parsed };
        const harness = {
          ...launch,
          additionalDirectories: extraDirs
            .split("\n")
            .map((line) => line.trim())
            .filter(Boolean),
        };
        if (!harness.cwd.trim() || !harness.executable.trim())
          throw new Error("Choose a workspace and executable first.");
        if (host === machine) await onStart(harness, profile);
        else machines.choose(host, { kind: "launch", session: { ...harness, host }, profile });
      } finally { setSubmitting(false); }
    });
  }

  return (
    <form ref={form} className="connect" autoCapitalize="none" autoCorrect="off" spellCheck={false} onSubmit={submit}>
      <div className="connect-head" data-tauri-drag-region>
        <h1 data-tauri-drag-region>Start a session</h1>
        {onClose && (
          <button type="button" className="quiet" onClick={onClose}>
            Back to session <kbd>esc</kbd>
          </button>
        )}
      </div>

      <HostPicker host={host} disabled={sync.pending || submitting}
        onSelect={next => {
          const source = origin ?? (sync.host && !target.selected && path.trim()
            ? { host: sync.host, path } : undefined);
          onTarget({ host: next, workspace: target.selected, source, preset: selection && selected?.id });
        }} />
      {origin ? <div className="connect-row workspace-picker">
        <div className="workspace-heading"><span className="cap">Workspace</span>
          <button type="button" disabled={locked} onClick={() => setOrigin(undefined)}>Change folder</button>
        </div>
        <code>{origin.path}</code>
        {origin.host !== sync.host && <p>Starting here syncs this folder with all mesh hosts, including hidden files unless excluded by .stignore.</p>}
      </div> :
      <WorkspacePicker sync={sync} path={path} label={machines.label(host)} disabled={locked} onClear={() => setPath("")}>
        <div className="field-with-action">
          <input
            id="workspace"
            autoFocus={!path && !remote && !workspace}
            value={path}
            aria-label={remote ? "Remote folder" : "Folder"}
            disabled={locked}
            onChange={(event) => setPath(event.target.value)}
            placeholder="/path/to/project"
          />
          {remote ? (
            <RemoteWorkspace host={host} cwd={path} onSelect={setPath} disabled={locked} />
          ) : (
            <button
              type="button"
              disabled={locked}
              onClick={() =>
                run(async () => {
                  const path = await open({ directory: true, multiple: false });
                  if (typeof path === "string") setPath(path);
                })
              }
            >
              Choose…
            </button>
          )}
        </div>
        {folders.length > 0 && (
          <div className="recent">
            {folders.map((path) => (
              <button
                type="button"
                key={path}
                className={path === cwd ? "on" : undefined}
                title={path}
                disabled={locked}
                onClick={() => setPath(path)}
              >
                {path.split(/[\\/]/).filter(Boolean).pop() ?? path}
              </button>
            ))}
          </div>
        )}
      </WorkspacePicker>}
      {profiles.length > 0 && (
        <fieldset className="connect-row harness-picker" disabled={locked} aria-label="Profiles">
          <ChoiceRail title="Profiles" actions={<ManageProfiles host={host} profiles={profiles} onSave={setProfiles} />}>
            {profiles.map((item) => {
              const preset = item.harness.harnessId;
              const missing = !!preset && !choices.find((choice) => choice.id === preset)?.executable;
              return (
                <label className="harness-row profile-card" key={item.id}>
                  <input type="radio" name="harness" checked={profile === item}
                    disabled={!!preset && (checking || failed || missing)}
                    onChange={() => setSelection("profile:" + item.id)} />
                  <ProfileInfo profile={item} unavailable={!checking && missing} />
                </label>
              );
            })}
          </ChoiceRail>
        </fieldset>
      )}
      <fieldset className="connect-row harness-picker" disabled={locked} aria-label="Harness defaults">
        <ChoiceRail title="Harness" actions={
          <>
            <button type="button" className="quiet" disabled={checking} onClick={refresh}>
              {checking ? "Checking…" : "Refresh"}
            </button>
            <button type="button" aria-haspopup="dialog" onClick={() => menu.current?.showModal()}>
              Manage harnesses…
            </button>
          </>
        }>
          {shown.map((choice) => (
            <label className="harness-row" key={choice.id} title={choice.requirement ?? choice.command}>
              <input
                type="radio"
                name="harness"
                checked={!profile && selected?.id === choice.id}
                disabled={checking || failed || !choice.executable}
                onChange={() => setSelection(choice.id)}
              />
              {choice.name}
            </label>
          ))}
          <label className="harness-row" title="Custom executable and arguments">
            <input type="radio" name="harness" checked={custom} onChange={() => setSelection("custom")} />
            Other ACP harness
          </label>
        </ChoiceRail>
        {failed && <p role="alert">Couldn’t check installed harnesses. Retry or enter a custom executable.</p>}
        <dialog
          className="harness-menu"
          ref={menu}
          aria-labelledby="harness-menu-title"
          onKeyDown={(event) => {
            event.stopPropagation();
            if (event.key === "Enter" && event.target instanceof HTMLInputElement) event.preventDefault();
          }}
        >
          <div className="harness-toolbar">
            <strong id="harness-menu-title">Show in harness picker</strong>
            <button type="button" onClick={() => menu.current?.close()}>Done</button>
          </div>
          <p>Install missing commands on your PATH, then refresh the picker.</p>
          <div className="harness-list">
            {choices.map((choice) => (
              <div className="harness-entry" key={choice.id}>
                <label className="harness-row">
                  <input
                    type="checkbox"
                    checked={enabled.includes(choice.id)}
                    onChange={(event) => toggle(choice.id, event.target.checked)}
                  />
                  <HarnessInfo choice={choice} checking={checking} failed={failed} />
                </label>
                {!checking && !failed && choice.install && <code>{choice.install}</code>}
              </div>
            ))}
          </div>
        </dialog>
      </fieldset>

      <div className="connect-row">
        <label className="cap" htmlFor="additional-directories">
          Additional directories
        </label>
        <textarea
          id="additional-directories"
          value={extraDirs}
          disabled={locked}
          rows={1}
          onChange={(event) => setExtraDirs(event.target.value)}
          placeholder="Optional, one absolute path per line"
        />
      </div>

      {custom && (
        <>
          <div className="connect-row">
            <label className="cap" htmlFor="executable">
              Executable
            </label>
            <input
              id="executable"
              value={executable}
              disabled={locked}
              onChange={(event) => {
                setSelection("custom");
                setExecutable(event.target.value);
              }}
              placeholder="agent-binary"
            />
          </div>
          <div className="connect-row">
            <label className="cap" htmlFor="arguments">
              Arguments (JSON)
            </label>
            <textarea
              id="arguments"
              value={args}
              disabled={locked}
              onChange={(event) => {
                setSelection("custom");
                setArgs(event.target.value);
              }}
              placeholder={'["acp"]'}
              rows={2}
            />
            <p className="hint">
              Launched directly, not through a shell. Arguments are saved
              locally; keep credentials in the harness configuration.
            </p>
          </div>
        </>
      )}

      <div className="connect-row actions">
        <button
          className="primary"
          disabled={!ready || locked || target.blocked || unavailable || (origin && !sync.host) || (!target.selected && !cwd.trim()) || (custom && !executable.trim())}
        >
          {submitting ? "Preparing workspace…" : connecting ? "Connecting…" : "Start session"}
          {!connecting && !submitting && <kbd>↵</kbd>}
        </button>
        {!!profiles.length && !custom && (
          <span className="launch-summary" aria-live="polite">
            {profile ? profile.name + " · " + harnessName({ ...profile.harness, cwd })
              : selected && selected.name + " · Harness defaults"}
          </span>
        )}
      </div>
    </form>
  );
}
