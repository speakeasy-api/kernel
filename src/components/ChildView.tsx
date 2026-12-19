import { useState, type FormEvent } from "react";
import type { Agent } from "../lib/agents";

/** The header and steering box around an inspected subagent's transcript. */
export function ChildHeader({ agent, onBack }: { agent: Agent; onBack: () => void }) {
  return (
    <header className="session-header" data-tauri-drag-region>
      <div className="session-title" data-tauri-drag-region>
        <h1 data-tauri-drag-region>{agent.name}</h1>
        <span>
          {[agent.id, agent.generation ? `g${agent.generation}` : null, agent.task]
            .filter(Boolean)
            .join(" · ")}
        </span>
      </div>
      <div className="session-actions">
        <button className="quiet" onClick={onBack}>
          Back to main <kbd>esc</kbd>
        </button>
      </div>
    </header>
  );
}

export function ChildComposer({
  agent,
  onSteer,
}: {
  agent: Agent;
  onSteer: (text: string) => Promise<unknown>;
}) {
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState("");

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    const text = draft.trim();
    if (!text || busy) return;
    setBusy(true);
    setProblem("");
    try {
      await onSteer(text);
      setDraft("");
    } catch (e) {
      setProblem(String(e));
    } finally {
      setBusy(false);
    }
  }

  if (!agent.canSteer)
    return (
      <div className="composer read-only">
        <p className="hint">
          {agent.status === "working"
            ? "This agent does not accept steering. It is read-only here."
            : "This agent is idle and read-only. Return to main and ask the parent to continue it."}
        </p>
      </div>
    );
  return (
    <form className="composer" onSubmit={(event) => void submit(event)}>
      <div className="composer-card steering">
        <textarea
          aria-label={`Steer ${agent.name}`}
          value={draft}
          rows={2}
          placeholder={`Steer ${agent.name}`}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.shiftKey && !event.altKey) {
              event.preventDefault();
              void submit();
            }
          }}
        />
        {problem && <p className="question-error">{problem}</p>}
      </div>
    </form>
  );
}
