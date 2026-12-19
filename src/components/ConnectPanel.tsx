import { useState, type FormEvent } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import type { Harness } from "../lib/acp";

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
  const [preset, setPreset] = useState<"kit" | "custom">("kit");
  const [cwd, setCwd] = useState(defaultCwd);
  const [executable, setExecutable] = useState("");
  const [args, setArgs] = useState("[]");
  const [extraDirs, setExtraDirs] = useState("");

  function submit(event: FormEvent) {
    event.preventDefault();
    run(async () => {
      const parsed: unknown =
        preset === "kit"
          ? ["acp", "--protocol-version", "2", "--root", cwd]
          : JSON.parse(args);
      if (
        !Array.isArray(parsed) ||
        !parsed.every((arg) => typeof arg === "string")
      )
        throw new Error("Arguments must be a JSON array of strings.");
      const harness = {
        cwd,
        executable: preset === "kit" ? "kit" : executable.trim(),
        args: parsed,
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

      <fieldset className="connect-row">
        <legend className="cap">Harness</legend>
        <div className="choices">
          <label className={preset === "kit" ? "choice on" : "choice"}>
            <input
              type="radio"
              name="harness"
              checked={preset === "kit"}
              disabled={locked}
              onChange={() => setPreset("kit")}
            />
            <strong>Kit</strong>
            <small>
              Runs <code>kit acp --protocol-version 2</code> with your existing
              Kit sign-in.
            </small>
          </label>
          <label className={preset === "custom" ? "choice on" : "choice"}>
            <input
              type="radio"
              name="harness"
              checked={preset === "custom"}
              disabled={locked}
              onChange={() => setPreset("custom")}
            />
            <strong>Other ACP harness</strong>
            <small>Any executable that speaks ACP v2 over stdio.</small>
          </label>
        </div>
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

      {preset === "custom" && (
        <>
          <div className="connect-row">
            <label className="cap" htmlFor="executable">
              Executable
            </label>
            <input
              id="executable"
              value={executable}
              disabled={locked}
              onChange={(event) => setExecutable(event.target.value)}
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
              onChange={(event) => setArgs(event.target.value)}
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
          disabled={!ready || locked || !cwd.trim()}
        >
          {connecting ? "Connecting…" : "Start session"}
          {!connecting && <kbd>↵</kbd>}
        </button>
      </div>
    </form>
  );
}
