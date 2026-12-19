import type { Plan, PlanEntry } from "../lib/acp";
import { MarkdownMessage } from "./prompt/MarkdownMessage";

function currentIndex(entries: PlanEntry[]) {
  const running = entries.findIndex((entry) => entry.status === "in_progress");
  return running >= 0
    ? running
    : entries.findIndex((entry) => entry.status !== "completed");
}

function marker(entry: PlanEntry, index: number) {
  return entry.status === "completed" ? "✓" : String(index + 1).padStart(2, "0");
}

function entriesOf(plan: Plan) {
  return plan.type === "items" ? (plan as { entries: PlanEntry[] }).entries : null;
}

export function PlanList({ plan }: { plan: Plan }) {
  const entries = entriesOf(plan);
  if (!entries)
    return (
      <section className="plan-list" aria-label="Plan">
        <div className="cap">
          <span>Plan</span>
        </div>
        {plan.type === "markdown" ? (
          <MarkdownMessage content={(plan as { content: string }).content} role="assistant" />
        ) : plan.type === "file" ? (
          <p className="hint">{(plan as { uri: string }).uri}</p>
        ) : (
          <p className="hint">This plan format is not supported yet.</p>
        )}
      </section>
    );
  const current = currentIndex(entries);
  const done = entries.filter((entry) => entry.status === "completed").length;
  return (
    <section className="plan-list" aria-label="Plan">
      <div className="cap">
        <span>Plan</span>
        <span>
          {done} / {entries.length}
        </span>
      </div>
      <ol>
        {entries.map((entry, i) => (
          <li
            key={i}
            className={entry.status === "completed" ? "ok" : i === current ? "run" : undefined}
          >
            <span>{marker(entry, i)}</span>
            {entry.content}
          </li>
        ))}
      </ol>
    </section>
  );
}

export function PlanStrip({ plan }: { plan: Plan }) {
  const entries = entriesOf(plan);
  if (!entries) return null;
  const current = currentIndex(entries);
  return (
    <ol className="plan-strip" aria-label="Plan">
      {entries.map((entry, i) => (
        <li
          key={i}
          title={entry.content}
          className={entry.status === "completed" ? "ok" : i === current ? "run" : undefined}
        >
          <span>{marker(entry, i)}</span>
          {entry.content}
        </li>
      ))}
    </ol>
  );
}
