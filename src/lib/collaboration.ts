import type { ElicitationRequest, SessionReference } from "./acp";
import { conversationKey } from "./branches";
import { formContent, formFields, validateForm, type FormValues } from "./forms";
import { liveState, sessionKey, type Live } from "./store";

export interface Member {
  session: SessionReference;
  sessionId: string;
  live: Live;
}

export function resourceUri(session: SessionReference) {
  return `kernel://sessions/${encodeURIComponent(sessionKey(session))}`;
}

// Only Kit's structured ask_user questions are delegable. Other ACP forms and
// permission requests always stay in the desktop UI.
export function question(request: ElicitationRequest) {
  if (!request.requestedSchema._meta?.["kit/questions"]) return;
  const fields = formFields(request.requestedSchema).filter(field => !field.customOf);
  if (!fields.length || fields.some(field => !["single", "multi"].includes(field.kind))) return;
  return {
    requestId: request.requestId, message: request.message,
    questions: fields.map(field => ({
      questionId: field.name, title: field.label, prompt: field.description,
      multiple: field.kind === "multi", allowCustom: !!field.custom,
      options: field.options.map(({ value, label, description }) => ({ id: value, label, description })),
    })),
  };
}

export function answer(request: ElicitationRequest, answers: unknown) {
  const pending = question(request);
  if (!pending || !Array.isArray(answers) || answers.length !== pending.questions.length)
    throw new Error("Provide one answer for each pending Kit question.");
  const fields = formFields(request.requestedSchema);
  const values: FormValues = Object.create(null);
  for (const { questionId } of pending.questions) {
    const field = fields.find(f => f.name === questionId)!;
    const entry = answers.find(a => a?.questionId === questionId);
    const ids: unknown = entry?.optionIds;
    if (!Array.isArray(ids) || new Set(ids).size !== ids.length ||
        ids.some(id => !field.options.some(o => o.value === id)) || (field.kind === "single" && ids.length > 1))
      throw new Error(`Invalid option IDs for ${questionId}.`);
    if (entry.custom !== undefined) {
      if (!field.custom || typeof entry.custom !== "string") throw new Error(`Invalid custom answer for ${questionId}.`);
      values[field.custom] = entry.custom;
    }
    if (ids.length) values[questionId] = field.kind === "multi" ? ids : ids[0];
  }
  const errors = Object.values(validateForm(fields, values));
  if (errors.length) throw new Error(errors.join(" "));
  return { action: "accept", content: formContent(fields, values) };
}

function lastTurn(live: Live) {
  const items = live.root.items;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i];
    if (item.kind === "turn") return item.id;
  }
}

export function shouldNotify(source: SessionReference, before: Live, after: Member) {
  const { live, session } = after;
  if (before === live) return false;
  if (session.parentKey && live.error && live.error !== before.error) return true;
  if (session.parentKey === conversationKey(source) && live.elicitations.some(request =>
    !before.elicitations.some(old => old.requestId === request.requestId) && question(request))) return true;

  // A complete assistant message can still be progress. Wait for the turn to
  // end, including turns that started and finished within one refresh batch.
  return live.root.activity === "idle" && (before.root.activity !== "idle" ||
    (before.root.items !== live.root.items && lastTurn(before) !== lastTurn(live)));
}

export function snapshot(source: SessionReference, { live, session, sessionId }: Member) {
  const isParent = session.parentKey === conversationKey(source);
  const state = liveState(live);
  const summary = { sessionId, state, activity: live.root.activity, title: session.title };
  // Children can coordinate with their parent without reading its conversation.
  if (!session.parentKey) return summary;
  const messages = [];
  const tools = [];
  for (let i = live.root.items.length - 1; i >= 0; i--) {
    const item = live.root.items[i];
    // Don't publish conversation history inherited by a fork.
    if (item.kind === "message" && item.role === "user") break;
    if (item.kind === "message" && item.role === "assistant" && messages.length < 8) {
      const text = item.content.filter(c => c.type === "text").map(c => c.text).join("\n");
      messages.push({ id: item.id, text: text.slice(0, 32768), truncated: text.length > 32768 });
    } else if (item.kind === "tool" && tools.length < 12) {
      const { toolCallId, name, status } = item.tool;
      tools.push({ toolCallId, name, status });
    }
    if (messages.length === 8 && tools.length === 12) break;
  }
  return {
    ...summary, error: live.error || undefined, messages: messages.reverse(), tools: tools.reverse(),
    questions: isParent ? live.elicitations.map(question).filter(Boolean) : undefined,
  };
}
