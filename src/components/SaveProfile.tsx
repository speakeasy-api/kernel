import { useMemo, useRef, useState, type FormEvent } from "react";
import { createPortal } from "react-dom";
import type { Connection, Harness } from "../lib/acp";
import { captureOptions, readProfiles, writeProfiles, type Profile } from "../lib/profiles";
import { harnessName } from "../lib/registry";
import "./SaveProfile.css";

function sameHarness(saved: Profile["harness"], current: Harness) {
  if (saved.harnessId || current.harnessId) return saved.harnessId === current.harnessId;
  return saved.executable === current.executable && JSON.stringify(saved.args) === JSON.stringify(current.args);
}

export function SaveProfile({ harness, connection, disabled, labeled }: {
  labeled?: boolean;
  harness: Harness;
  connection: Connection;
  disabled: boolean;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [existing, setExisting] = useState<Profile[]>([]);
  const [name, setName] = useState("");
  const [target, setTarget] = useState("");
  const [error, setError] = useState("");
  const options = useMemo(() => captureOptions(connection), [connection]);

  function open() {
    setExisting(readProfiles().filter((p) => sameHarness(p.harness, harness)));
    setTarget("");
    setName("");
    setError("");
    dialog.current?.showModal();
  }

  function save(event: FormEvent) {
    event.preventDefault();
    event.stopPropagation(); // Do not submit the enclosing composer through the portal.
    if (disabled || !options.length || (!target && !name.trim())) return;
    try {
      const profiles = readProfiles();
      if (target) {
        if (!profiles.some((p) => p.id === target && sameHarness(p.harness, harness))) {
          setError("This profile is no longer available. Reopen this dialog to refresh the list.");
          return;
        }
        writeProfiles(profiles.map((p) => p.id === target ? { ...p, options } : p));
      } else {
        if (profiles.some((p) => p.name.toLowerCase() === name.trim().toLowerCase())) {
          setError("A profile already uses this name. Choose another name.");
          return;
        }
        const { executable, harnessId, args } = harness;
        writeProfiles([...profiles, {
          id: crypto.randomUUID(), name: name.trim(), options,
          // Presets resolve their arguments, including Kit's --root, at launch.
          harness: { executable, harnessId, args: harnessId ? [] : args },
        }]);
      }
      dialog.current?.close();
    } catch {
      setError("Could not save the profile in local storage.");
    }
  }

  return (
    <>
      <button type="button" className="icon" title="Save as profile" aria-label="Save as profile"
        aria-haspopup="dialog" disabled={disabled || !options.length} onClick={open}>
        <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinejoin="round" aria-hidden>
          <path d="M3.5 2h9v12L8 11l-4.5 3z" />
        </svg>
        {labeled && "Save as profile"}
      </button>
      {createPortal(
        <dialog ref={dialog} className="save-profile" aria-labelledby="save-profile-title" onKeyDown={(event) => event.stopPropagation()}>
          <form onSubmit={save} onChange={() => setError("")}>
            <h2 id="save-profile-title">Save as profile</h2>
            <strong>{harnessName(harness)}</strong>
            <dl>
              {options.map((option) => (
                <div key={option.configId}><dt>{option.name}</dt><dd>{option.label}</dd></div>
              ))}
            </dl>
            <label className="cap" htmlFor="profile-name">New profile name</label>
            <input id="profile-name" type="text" value={target ? "" : name} autoComplete="off" placeholder="e.g. Code review"
              onFocus={() => setTarget("")} onChange={(event) => setName(event.target.value)} />
            {existing.length > 0 && (
              <fieldset>
                <legend className="cap">Or replace settings in</legend>
                {existing.map((profile) => (
                  <label key={profile.id}>
                    <input type="radio" name="profile" checked={target === profile.id} onChange={() => setTarget(profile.id)} />
                    {profile.name}
                  </label>
                ))}
              </fieldset>
            )}
            {error && <p role="alert">{error}</p>}
            <footer>
              <button type="button" onClick={() => dialog.current?.close()}>Cancel</button>
              <button className="primary" disabled={disabled || !options.length || (!target && !name.trim())}>
                {target ? "Update profile" : "Save profile"}
              </button>
            </footer>
          </form>
        </dialog>, document.body,
      )}
    </>
  );
}
