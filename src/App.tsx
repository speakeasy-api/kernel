import { useEffect, useRef, useState, type FormEvent } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { useAcp } from "./hooks/useAcp";
import {
  readSessions,
  saveSession,
  type Harness,
  type SessionReference,
} from "./lib/acp";
import { AcpContent, AcpTool } from "./components/prompt/AcpContent";

function App() {
  const acp = useAcp();
  const [sessions, setSessions] = useState(readSessions);
  const [preset, setPreset] = useState("kit");
  const [cwd, setCwd] = useState(() => readSessions()[0]?.cwd ?? "");
  const [executable, setExecutable] = useState("");
  const [args, setArgs] = useState("[]");
  const [draft, setDraft] = useState("");
  const [activeHarness, setActiveHarness] = useState<Harness | null>(null);
  const [responding, setResponding] = useState<string[]>([]);
  const end = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const locked =
    acp.status === "connecting" || acp.status === "working" || acp.changing;

  useEffect(() => {
    if (follow.current) end.current?.scrollIntoView({ block: "end" });
  }, [acp.items, acp.permissions.length]);

  async function run(action: () => Promise<unknown>) {
    try {
      await action();
    } catch (e) {
      acp.setError(String(e));
    }
  }

  async function connect(reference?: SessionReference) {
    let harness: Harness;
    if (reference) harness = reference;
    else {
      const parsed: unknown =
        preset === "kit" ? ["acp", "--root", cwd] : JSON.parse(args);
      if (
        !Array.isArray(parsed) ||
        !parsed.every((arg) => typeof arg === "string")
      )
        throw new Error("Arguments must be a JSON array of strings.");
      harness = {
        cwd,
        executable: preset === "kit" ? "kit" : executable.trim(),
        args: parsed,
      };
    }
    if (!harness.cwd.trim() || !harness.executable.trim())
      throw new Error("Choose a workspace and executable first.");
    const connection = await acp.connect(harness, reference?.sessionId);
    setActiveHarness(harness);
    setCwd(harness.cwd);
    setDraft("");
    try {
      setSessions(
        saveSession({
          ...harness,
          sessionId: connection.sessionId,
          savedAt: new Date().toISOString(),
        }),
      );
    } catch {
      acp.setError(
        "Connected, but the session reference could not be saved in local storage.",
      );
    }
  }

  function submit(event: FormEvent) {
    event.preventDefault();
    if (!draft.trim() || acp.status !== "ready" || acp.changing) return;
    follow.current = true;
    const text = draft;
    setDraft("");
    void acp.prompt(text);
  }

  async function respond(requestId: string, optionId?: string) {
    setResponding((previous) => [...previous, requestId]);
    try {
      await acp.permission(requestId, optionId);
    } finally {
      setResponding((previous) => previous.filter((id) => id !== requestId));
    }
  }

  return (
    <div className="kernel-client">
      <aside className="client-sidebar">
        <div className="brand">
          Kernel <span>ACP client</span>
        </div>
        <form
          className="connection-form"
          onSubmit={(event) => {
            event.preventDefault();
            void run(() => connect());
          }}
        >
          <label>
            Harness
            <select
              value={preset}
              disabled={locked}
              onChange={(event) => setPreset(event.target.value)}
            >
              <option value="kit">Kit</option>
              <option value="custom">Other ACP harness</option>
            </select>
          </label>
          <label>
            Workspace
            <input
              value={cwd}
              disabled={locked}
              onChange={(event) => setCwd(event.target.value)}
              placeholder="/path/to/project"
            />
          </label>
          <button
            type="button"
            disabled={locked}
            onClick={() =>
              void run(async () => {
                const path = await open({ directory: true, multiple: false });
                if (typeof path === "string") setCwd(path);
              })
            }
          >
            Choose folder…
          </button>
          {preset === "custom" && (
            <>
              <label>
                Executable
                <input
                  value={executable}
                  disabled={locked}
                  onChange={(event) => setExecutable(event.target.value)}
                  placeholder="agent-binary"
                />
              </label>
              <label>
                Arguments (JSON)
                <textarea
                  value={args}
                  disabled={locked}
                  onChange={(event) => setArgs(event.target.value)}
                  placeholder={'["acp"]'}
                  rows={3}
                />
              </label>
              <p className="hint">
                Use an ACP stdio command. Arguments are saved locally; keep
                credentials in the harness configuration.
              </p>
            </>
          )}
          {preset === "kit" && (
            <p className="hint">
              Uses <code>kit acp</code> from PATH and your existing Kit
              configuration and sign-in.
            </p>
          )}
          <button
            className="primary"
            disabled={!acp.ready || locked || !cwd.trim()}
          >
            {acp.status === "connecting" ? "Connecting…" : "New session"}
          </button>
        </form>
        <section className="recent-sessions">
          <h2>Recent sessions</h2>
          {sessions.length === 0 && (
            <p className="hint">
              Session references appear here. Your harness keeps the
              conversation.
            </p>
          )}
          {sessions.map((session) => (
            <button
              key={`${session.executable}:${session.cwd}:${session.sessionId}`}
              disabled={locked || !acp.ready}
              title={`${session.cwd}\n${session.sessionId}`}
              onClick={() => void run(() => connect(session))}
            >
              <strong>
                {session.cwd.split(/[\\/]/).filter(Boolean).pop() ??
                  session.cwd}
              </strong>
              <span>
                {session.executable} · {session.sessionId.slice(0, 8)}
              </span>
            </button>
          ))}
          {sessions.length > 0 && (
            <p className="hint">
              Select to resume. Requires the harness to support session loading.
            </p>
          )}
        </section>
      </aside>
      <main className="conversation">
        <header className="session-header">
          <div>
            <strong>
              {acp.connection?.agentInfo?.title ??
                acp.connection?.agentInfo?.name ??
                "No harness connected"}
            </strong>
            <span title={activeHarness?.cwd}>
              {acp.connection
                ? activeHarness?.cwd
                : "Execution belongs to your harness"}
            </span>
          </div>
          <div className="session-actions">
            <span className={`status ${acp.status}`}>{acp.status}</span>
            {acp.connection && (
              <button
                disabled={acp.status === "connecting"}
                onClick={() => void run(acp.disconnect)}
              >
                Disconnect
              </button>
            )}
          </div>
        </header>
        {acp.error && (
          <div className="client-error" role="alert">
            <span>{acp.error}</span>
            <button aria-label="Dismiss error" onClick={() => acp.setError("")}>
              ×
            </button>
          </div>
        )}
        <div
          className="transcript"
          onScroll={(event) => {
            const node = event.currentTarget;
            follow.current =
              node.scrollHeight - node.clientHeight - node.scrollTop < 100;
          }}
        >
          {acp.items.length === 0 && (
            <div className="empty-state">
              <h1>
                {acp.connection
                  ? "What are we working on?"
                  : "Your workspace. Your harness."}
              </h1>
              <p>
                {acp.connection
                  ? "Send a prompt below. Tool activity and permission requests appear here."
                  : "Choose a folder and start Kit, or connect another ACP harness. Kernel is the window, not the runtime."}
              </p>
            </div>
          )}
          {acp.items.map((item, i) => (
            <article
              key={i}
              className={`transcript-item ${item.kind === "message" ? item.role : item.kind}`}
            >
              {item.kind === "message" &&
                (item.role === "thought" ? (
                  <details>
                    <summary>Thinking</summary>
                    <AcpContent content={item.content} />
                  </details>
                ) : (
                  <>
                    <h2>{item.role === "user" ? "You" : "Agent"}</h2>
                    <AcpContent content={item.content} role={item.role} />
                  </>
                ))}
              {item.kind === "tool" && <AcpTool tool={item.tool} />}
              {item.kind === "plan" && (
                <section className="agent-plan">
                  <h2>Plan</h2>
                  <ul>
                    {item.entries.map((entry, j) => (
                      <li key={j}>
                        <span>{entry.content}</span>
                        <small>{entry.status.split("_").join(" ")}</small>
                      </li>
                    ))}
                  </ul>
                </section>
              )}
            </article>
          ))}
          {acp.status === "working" && (
            <p className="working-label" role="status">
              Agent is working…
            </p>
          )}
          <div ref={end} />
        </div>
        {acp.permissions.length > 0 && (
          <section className="permissions" aria-label="Permission requests">
            {acp.permissions.map((permission) => (
              <div className="permission" key={permission.requestId}>
                <h2>Permission required</h2>
                <AcpTool tool={permission.toolCall} />
                <div className="permission-options">
                  {permission.options.map((option) => (
                    <button
                      disabled={responding.includes(permission.requestId)}
                      key={option.optionId}
                      onClick={() =>
                        void run(() =>
                          respond(permission.requestId, option.optionId),
                        )
                      }
                    >
                      {option.name}
                    </button>
                  ))}
                  <button
                    disabled={responding.includes(permission.requestId)}
                    onClick={() =>
                      void run(() => respond(permission.requestId))
                    }
                  >
                    Dismiss request
                  </button>
                </div>
              </div>
            ))}
          </section>
        )}
        <form className="composer" onSubmit={submit}>
          <div className="session-options">
            {acp.connection?.modes?.availableModes?.length ? (
              <label>
                Mode
                <select
                  disabled={locked}
                  aria-label="Mode"
                  value={acp.connection.modes.currentModeId}
                  onChange={(event) =>
                    void run(() => acp.setOption("mode", event.target.value))
                  }
                >
                  {acp.connection.modes.availableModes.map((mode) => (
                    <option key={mode.id} value={mode.id}>
                      {mode.name}
                    </option>
                  ))}
                </select>
              </label>
            ) : null}
            {acp.connection?.models?.availableModels?.length ? (
              <label>
                Model
                <select
                  disabled={locked}
                  aria-label="Model"
                  value={acp.connection.models.currentModelId}
                  onChange={(event) =>
                    void run(() => acp.setOption("model", event.target.value))
                  }
                >
                  {acp.connection.models.availableModels.map((model) => (
                    <option key={model.modelId} value={model.modelId}>
                      {model.name}
                    </option>
                  ))}
                </select>
              </label>
            ) : null}
          </div>
          {acp.commands.length > 0 && (
            <details className="agent-commands">
              <summary>Harness commands</summary>
              {acp.commands.map((command) => (
                <button
                  type="button"
                  key={command.name}
                  title={command.description}
                  disabled={acp.status !== "ready"}
                  onClick={() => setDraft(`/${command.name} `)}
                >
                  /{command.name}
                </button>
              ))}
            </details>
          )}
          <textarea
            aria-label="Prompt"
            value={draft}
            disabled={!acp.connection || acp.status === "connecting"}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                event.preventDefault();
                event.currentTarget.form?.requestSubmit();
              }
            }}
            placeholder={
              acp.connection
                ? "Ask your harness…"
                : "Connect a harness to begin"
            }
            rows={3}
          />
          <div className="composer-footer">
            <span>
              {acp.connection
                ? `Session ${acp.connection.sessionId.slice(0, 12)} · ⌘/Ctrl Enter to send`
                : "ACP over stdio · no built-in agent runtime"}
            </span>
            {acp.status === "working" ? (
              <button type="button" onClick={() => void run(acp.cancel)}>
                Cancel turn
              </button>
            ) : (
              <button
                className="primary"
                disabled={
                  acp.status !== "ready" || acp.changing || !draft.trim()
                }
              >
                Send
              </button>
            )}
          </div>
        </form>
      </main>
    </div>
  );
}
export default App;
