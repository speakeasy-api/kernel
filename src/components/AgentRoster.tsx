import { agentSummary, agentTree, type Agent, type Agents } from "../lib/agents";
import { formatCost, formatTokens } from "../lib/config";
import { formatDuration } from "../lib/tools";
import { HarnessIcon } from "./HarnessIcon";

function statusLabel(agent: Agent) {
  if (agent.status === "working" || agent.status === "starting") return agent.status;
  return agent.outcome === "failed" ? "✕ failed · resumable" : "idle · resumable";
}

export function AgentRoster({
  agents,
  selected,
  now,
  onSelect,
}: {
  agents: Agents;
  selected: string | null;
  now: number;
  onSelect: (id: string) => void;
}) {
  const rows = agentTree(agents);
  const summary = agentSummary(agents);
  return (
    <section className="roster" aria-label="Agents">
      <div className="cap">
        <span>Agents</span>
        <span>
          {summary.working} working · {summary.idle} idle
        </span>
      </div>
      {rows.length === 0 && <p className="hint">Subagents appear here while they run.</p>}
      {rows.map(({ agent, depth }) => {
        const running = agent.status === "working" || agent.status === "starting";
        const elapsed =
          agent.startedAt !== undefined ? (agent.finishedAt ?? now) - agent.startedAt : undefined;
        return (
          <button
            key={agent.id}
            className={selected === agent.id ? "agent on" : "agent"}
            style={{ paddingLeft: 28 + depth * 14 }}
            onClick={() => onSelect(agent.id)}
          >
            <HarnessIcon
              harness={agent.harness}
              state={running ? "working" : agent.outcome === "failed" ? "failed" : "ready"}
            />
            <span className="agent-name">
              {agent.name}
              {agent.parentName && !agents[agent.parentId ?? ""] && ` · via ${agent.parentName}`}
            </span>
            <small>
              {[
                statusLabel(agent),
                agent.model ?? agent.harness,
                agent.generation ? `g${agent.generation}` : undefined,
                elapsed !== undefined ? formatDuration(elapsed) : undefined,
              ]
                .filter(Boolean)
                .join(" · ")}
            </small>
            {agent.activity && <small className="agent-activity">{agent.activity}</small>}
            {(agent.size || agent.cost) && (
              <small>
                {agent.size ? `${formatTokens(agent.used ?? 0)} / ${formatTokens(agent.size)}` : ""}
                {agent.cost ? ` · ${formatCost(agent.cost)}` : ""}
              </small>
            )}
          </button>
        );
      })}
    </section>
  );
}
