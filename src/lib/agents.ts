import type { Cost, RuntimeEvent, SessionUpdate } from "./acp";

/** One subagent, merged from `subagent_update` and Kit's runtime events. */
export interface Agent {
  id: string;
  name: string;
  status: string;
  outcome?: string | null;
  generation: number;
  task?: string;
  parentId?: string | null;
  parentName?: string | null;
  harness?: string;
  model?: string | null;
  startedAt?: number;
  finishedAt?: number | null;
  used?: number;
  size?: number;
  cost?: Cost | null;
  canSteer: boolean;
  activity?: string | null;
}

export type Agents = Record<string, Agent>;

function row(agents: Agents, id: string): Agent {
  return agents[id] ?? { id, name: id, status: "starting", generation: 0, canSteer: false };
}

/** Folds a root `subagent_update` into the roster. */
export function applySubagentUpdate(agents: Agents, update: SessionUpdate): Agents {
  const id = String(update.sessionId ?? "");
  if (!id) return agents;
  const next = { ...row(agents, id) };
  if (typeof update.title === "string") next.name = update.title;
  if (typeof update.description === "string") next.task = update.description;
  const state = update.state as { state?: string } | null | undefined;
  if (state?.state === "running" || state?.state === "requires_action") next.status = "working";
  else if (state?.state === "idle") next.status = "idle";
  // A past grant must not revive: only the incoming patch can allow steering.
  const steer = (update._meta as Record<string, unknown> | null | undefined)?.[
    "kit/subagent/steer"
  ] as { generation?: number; canSteer?: boolean } | undefined;
  if (steer) {
    if (typeof steer.generation === "number") {
      if (steer.generation < next.generation) return agents;
      next.generation = steer.generation;
    }
    next.canSteer = steer.canSteer === true;
  }
  return { ...agents, [id]: next };
}

/** Folds a child session's own state into its row. */
export function applyChildState(agents: Agents, id: string, state: unknown): Agents {
  if (!agents[id]) return agents;
  const status = state === "running" || state === "requires_action" ? "working" : "idle";
  return {
    ...agents,
    [id]: {
      ...agents[id],
      status,
      canSteer: status === "working" ? agents[id].canSteer : false,
    },
  };
}

function descendants(agents: Agents, ancestor: string) {
  const out = new Set<string>();
  let grew = true;
  while (grew) {
    grew = false;
    for (const agent of Object.values(agents)) {
      if (out.has(agent.id) || !agent.parentId) continue;
      if (agent.parentId === ancestor || out.has(agent.parentId)) {
        out.add(agent.id);
        grew = true;
      }
    }
  }
  return out;
}

/** Folds a Kit runtime event into the roster. Non-subagent events pass through. */
export function applyRuntimeEvent(agents: Agents, event: RuntimeEvent): Agents {
  const id = String(event.id ?? "");
  switch (event.event) {
    case "subagent_state_changed": {
      if (event.status === "removed") {
        const next = { ...agents };
        delete next[id];
        return next;
      }
      const generation = Number(event.generation ?? 0);
      const previous = row(agents, id);
      return {
        ...agents,
        [id]: {
          ...previous,
          name: String(event.name ?? previous.name),
          status: String(event.status ?? previous.status),
          outcome: event.outcome as string | null | undefined,
          generation,
          // A new generation invalidates any earlier steering grant.
          canSteer: generation === previous.generation ? previous.canSteer : false,
          task: event.task as string | undefined,
          parentId: event.parent_id as string | null | undefined,
          parentName: event.parent_name as string | null | undefined,
          harness: event.harness as string | undefined,
          model: event.model as string | null | undefined,
          startedAt: event.generation_started_at_unix_ms as number | undefined,
          finishedAt: event.generation_finished_at_unix_ms as number | null | undefined,
        },
      };
    }
    case "subagent_usage":
      return {
        ...agents,
        [id]: {
          ...row(agents, id),
          used: event.used as number,
          size: event.size as number,
          cost: "cost" in event ? (event.cost as Cost | null) : row(agents, id).cost,
        },
      };
    case "subagent_capabilities": {
      const previous = row(agents, id);
      const generation = Number(event.generation ?? 0);
      if (generation < previous.generation) return agents;
      return {
        ...agents,
        [id]: { ...previous, generation, canSteer: event.can_steer === true },
      };
    }
    case "subagent_activity": {
      const activity = event.activity as { kind?: string; title?: string | null; entry?: string | null };
      if (!agents[id]) return agents;
      const text =
        activity?.kind === "tool" || activity?.kind === "title"
          ? activity.title
          : activity?.kind === "plan"
            ? activity.entry
            : undefined;
      return text === undefined ? agents : { ...agents, [id]: { ...agents[id], activity: text } };
    }
    case "subagent_descendants_removed": {
      const removed = descendants(agents, String(event.ancestor_id ?? ""));
      if (!removed.size) return agents;
      return Object.fromEntries(Object.entries(agents).filter(([key]) => !removed.has(key)));
    }
    default:
      return agents;
  }
}

/** Depth-first, parents before children; orphans stay roots until their parent arrives. */
export function agentTree(agents: Agents) {
  const list = Object.values(agents);
  const rank = (status: string) => (status === "working" || status === "starting" ? 0 : 1);
  const order = (a: Agent, b: Agent) =>
    rank(a.status) - rank(b.status) || (a.startedAt ?? 0) - (b.startedAt ?? 0) || a.id.localeCompare(b.id);
  const out: { agent: Agent; depth: number }[] = [];
  const visit = (agent: Agent, depth: number) => {
    out.push({ agent, depth });
    list.filter((child) => child.parentId === agent.id).sort(order).forEach((child) => visit(child, depth + 1));
  };
  list
    .filter((agent) => !agent.parentId || !agents[agent.parentId])
    .sort(order)
    .forEach((agent) => visit(agent, 0));
  return out;
}

export function agentSummary(agents: Agents) {
  const list = Object.values(agents);
  const working = list.filter((a) => a.status === "working" || a.status === "starting").length;
  return { total: list.length, working, idle: list.length - working };
}
