import { useEffect, useRef, useState, type FormEvent } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { invoke } from "@tauri-apps/api/core";
import type { Harness } from "../lib/acp";
import {
  checkHarnesses,
  defaultHarnesses,
  harnessBinaries,
  launchPreset,
  type HarnessChoice,
} from "../lib/registry";
import "./HarnessPicker.css";

const visibilityKey = "kernel.harnesses.v1";

function readVisibility(): string[] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(visibilityKey) ?? "null");
    if (Array.isArray(saved) && saved.every((id) => typeof id === "string")) return saved;
  } catch {
    // Settings may be unavailable; keep the picker usable in memory.
  }
  return defaultHarnesses;
}

function useDiscovery() {
  const [paths, setPaths] = useState<Record<string, string>>({});
  const [checking, setChecking] = useState(true);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!checking) return;
    let current = true;
    invoke<Record<string, string>>("discover_harnesses", { names: harnessBinaries })
      .then((found) => {
        if (!current) return;
        setPaths(found);
        setFailed(false);
      })
      .catch(() => { if (current) setFailed(true); })
      .finally(() => { if (current) setChecking(false); });
    return () => { current = false; };
  }, [checking]);
  return { choices: checkHarnesses(paths), checking, failed, refresh: () => setChecking(true) };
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

export function ConnectPanel({
  defaultCwd,
  recent,
  locked,
  ready,
  connecting,
  onStart,
  onClose,
  run,
}: {
  defaultCwd: string;
  /** Workspaces that already hold sessions, most recent first. */
  recent: string[];
  locked: boolean;
  ready: boolean;
  connecting: boolean;
  onStart: (harness: Harness) => Promise<unknown>;
  onClose?: () => void;
  run: (action: () => Promise<unknown>) => void;
}) {
  const { choices, checking, failed, refresh } = useDiscovery();
  const [enabled, setEnabled] = useState(readVisibility);
  const [selection, setSelection] = useState<string>();
  const menu = useRef<HTMLDialogElement>(null);
  const shown = choices.filter((choice) => enabled.includes(choice.id));
  const selected = shown.find((choice) => choice.id === selection)
    ?? (selection !== "custom" ? shown.find((choice) => choice.executable) : undefined);
  const custom = selection === "custom" || (!selected && !checking);
  const unavailable = !custom && (checking || failed || !selected?.executable);
  const [cwd, setCwd] = useState(defaultCwd);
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
    if (unavailable || !ready || locked) return;
    run(async () => {
      let launch: Harness;
      if (selected) {
        launch = launchPreset(selected, cwd);
      } else {
        const parsed: unknown = JSON.parse(args);
        if (!Array.isArray(parsed) || !parsed.every((arg) => typeof arg === "string"))
          throw new Error("Arguments must be a JSON array of strings.");
        launch = { cwd, executable: executable.trim(), args: parsed };
      }
      const harness = {
        ...launch,
        additionalDirectories: extraDirs
          .split("\n")
          .map((line) => line.trim())
          .filter(Boolean),
      };
      if (!harness.cwd.trim() || !harness.executable.trim())
        throw new Error("Choose a workspace and executable first.");
      await onStart(harness);
    });
  }

  return (
    <form className="connect" onSubmit={submit}>
      <div className="connect-head" data-tauri-drag-region>
        <h1 data-tauri-drag-region>Start a session</h1>
        {onClose && (
          <button type="button" className="quiet" onClick={onClose}>
            Back to session <kbd>esc</kbd>
          </button>
        )}
      </div>

      <fieldset className="connect-row harness-picker" disabled={locked}>
        <div className="harness-toolbar">
          <span className="cap" id="harness-heading">Harness</span>
          <button type="button" className="quiet" disabled={checking} onClick={refresh}>
            {checking ? "Checking…" : "Refresh"}
          </button>
          <button type="button" aria-haspopup="dialog" onClick={() => menu.current?.showModal()}>
            Manage harnesses…
          </button>
        </div>
        {failed && <p role="alert">Couldn’t check installed harnesses. Retry or enter a custom executable.</p>}
        <div className="harness-list" role="radiogroup" aria-labelledby="harness-heading">
          {shown.map((choice) => (
            <label className="harness-row" key={choice.id}>
              <input
                type="radio"
                name="harness"
                checked={selected?.id === choice.id}
                disabled={checking || failed || !choice.executable}
                onChange={() => setSelection(choice.id)}
              />
              <HarnessInfo choice={choice} checking={checking} failed={failed} />
            </label>
          ))}
          <label className="harness-row">
            <input type="radio" name="harness" checked={custom} onChange={() => setSelection("custom")} />
            <span className="harness-info">
              <strong>Other ACP harness</strong>
              <small>Custom executable and arguments</small>
            </span>
          </label>
        </div>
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
        <label className="cap" htmlFor="workspace">
          Workspace
        </label>
        <div className="field-with-action">
          <input
            id="workspace"
            autoFocus={!defaultCwd}
            value={cwd}
            disabled={locked}
            onChange={(event) => setCwd(event.target.value)}
            placeholder="/path/to/project"
          />
          <button
            type="button"
            disabled={locked}
            onClick={() =>
              run(async () => {
                const path = await open({ directory: true, multiple: false });
                if (typeof path === "string") setCwd(path);
              })
            }
          >
            Choose…
          </button>
        </div>
        {recent.length > 1 && (
          <div className="recent">
            {recent.map((path) => (
              <button
                type="button"
                key={path}
                className={path === cwd ? "on" : undefined}
                title={path}
                disabled={locked}
                onClick={() => setCwd(path)}
              >
                {path.split(/[\\/]/).filter(Boolean).pop() ?? path}
              </button>
            ))}
          </div>
        )}
      </div>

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
          disabled={!ready || locked || unavailable || !cwd.trim() || (custom && !executable.trim())}
        >
          {connecting ? "Connecting…" : "Start session"}
          {!connecting && <kbd>↵</kbd>}
        </button>
      </div>
    </form>
  );
}
