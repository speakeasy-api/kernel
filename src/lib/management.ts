import { dropSession, readArchive, readSessions, saveSession, sessionGone, setArchived, type ConfigOption, type Connection, type Harness, type ManagementCall, type SessionReference } from "./acp";
import { agentMessage } from "./agentMessage";
import { answer, question, resourceUri, shouldNotify, snapshot, type Member } from "./collaboration";
import { conversationKey } from "./branches";
import { configSections, sessionPickers } from "./config";
import { catalogFeatures } from "./kernel";
import { transport } from "./mesh";
import { captureOptions, isModel, readProfiles, type Profile, type SavedOption } from "./profiles";
import { checkHarnesses, harnessBinaries, harnessId, launchPreset } from "./registry";
import { liveState, sessionKey, type Live, type SessionStore } from "./store";

// A v2 session host keeps its original tool catalog until the session ends.
const legacyTools = new Map([
  ["_krnl_list_sessions", "list_sessions"],
  ["_krnl_spawn", "spawn_session"],
  ["_krnl_fork", "fork_session"],
  ["_krnl_prompt", "prompt_session"],
  ["_krnl_activate", "activate_session"],
  ["_krnl_close", "close_session"],
  ["_krnl_archive", "archive_session"],
]);

function required(args: ManagementCall["arguments"], key: string) {
  const value = args[key];
  if (typeof value !== "string" || !value.trim()) throw new Error(`Missing ${key}.`);
  return value;
}

async function installedHarnesses() {
  const paths = await transport("")<Record<string, string>>("discover_harnesses", { names: harnessBinaries });
  return checkHarnesses(paths).filter(choice => choice.executable);
}

function describeProfile({ id, name, options }: Profile) {
  return { id, name, settings: Object.fromEntries(options.map(option => [option.configId, option.value])) };
}

function optionValues(option: ConfigOption) {
  return configSections(option).flatMap(section => section.options.map(entry => entry.value));
}

function requestedSettings(value: unknown) {
  const settings = new Map<string, string | boolean>();
  if (value === undefined) return settings;
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("Expected settings keyed by config ID.");
  for (const [key, setting] of Object.entries(value)) {
    if (!key.trim() || (typeof setting !== "string" && typeof setting !== "boolean"))
      throw new Error(`Expected a string or boolean for setting ${key}.`);
    settings.set(key, setting);
  }
  return settings;
}

async function listHarnesses(source: Harness, connection: Connection) {
  const options = sessionPickers(connection).map(option => ({
    configId: option.configId, name: option.name, type: option.type, currentValue: option.currentValue,
    ...(option.type === "select" ? { choices: optionValues(option) } : {}),
  }));
  const profiles = readProfiles("");
  const current = harnessId(source);
  const choices = (await installedHarnesses()).map(({ id, name }) => ({
    id, name, current: id === current, ...(id === current ? { options } : {}),
    profiles: profiles.filter(p => p.harness.harnessId === id).map(describeProfile),
  }));
  const custom = profiles.filter(p => !p.harness.harnessId).map(describeProfile);
  if (!choices.some(choice => choice.current))
    return [...choices, { id: null, name: "Current harness", current: true, options, profiles: custom }];
  return custom.length ? [...choices, { id: null, name: "Custom profiles", profiles: custom }] : choices;
}

async function selectedLaunch(args: ManagementCall["arguments"], cwd: string) {
  if (args.profile !== undefined && args.harness !== undefined)
    throw new Error("Choose either harness or profile, not both.");
  let profile: Profile | undefined;
  if (args.profile !== undefined) {
    const id = required(args, "profile");
    profile = readProfiles("").find(p => p.id === id);
    if (!profile) throw new Error("Unknown profile. Use list_harnesses to find its ID.");
    if (!profile.harness.harnessId) {
      const { executable, args } = profile.harness;
      return { launch: { executable, args, cwd }, options: profile.options };
    }
  }
  const id = profile?.harness.harnessId ?? required(args, "harness");
  const choice = (await installedHarnesses()).find(choice => choice.id === id);
  if (!choice) throw new Error("Unknown or unavailable harness. Use list_harnesses to find its ID.");
  return { launch: launchPreset(choice, cwd), options: profile?.options ?? [] };
}

function sessionError(message: string) {
  const status = /\b(?:HTTP(?: error)?|status(?: code)?|request rejected)[: (]+([45]\d{2})\b/i.exec(message);
  return status ? { message, code: Number(status[1]) } : { message };
}

function reference(live: Live): SessionReference {
  if (!live.connection) throw new Error("Session is not connected.");
  const { executable, args, cwd, additionalDirectories, harnessId, parentKey } = live.harness;
  const { sessionId, features } = live.connection;
  return { executable, args, cwd, additionalDirectories, harnessId, parentKey, sessionId, features,
    title: live.root.title ?? undefined, savedAt: new Date(live.touchedAt).toISOString() };
}

// Keep this bound to the local store even while the user views another machine.
export class SessionManagement {
  onChange?: (archived?: SessionReference) => void;
  onError?: (message: string) => void;

  constructor(private readonly store: SessionStore) {
    const local = transport("");
    store.onManagement = (connectionId, call) => {
      const reply = (payload: Record<string, unknown>) => local("local_session", {
        command: "acp_management_reply",
        args: { connectionId, requestId: call.requestId, ...payload },
      });
      void this.execute(connectionId, call).then(
        result => reply({ result }),
        error => reply({ error: error instanceof Error ? error.message : String(error) }),
      ).catch(error => this.onError?.(String(error)));
    };
    let refresh: ReturnType<typeof setTimeout> | undefined;
    store.subscribe(() => {
      if (!this.observers.size || refresh) return;
      refresh = setTimeout(() => {
        refresh = undefined;
        this.refreshResources();
      }, 200);
    });
    store.onChildQuestion = (id, request) => {
      const child = store.get(id);
      if (!store.managementEnabled || child?.management !== "child" || !child.connection) return false;
      const pending = question(request);
      if (!pending) return false;
      const source = this.saved(child);
      if (!source.parentKey) return false;
      const catalog = this.catalog();
      const parent = this.family(source, catalog).find(m => m.live.management === "manager");
      const sessionId = catalog.find(m => m.live?.id === id)?.sessionId;
      if (!parent || !sessionId) return false;
      const result = { sessionId, resourceUri: resourceUri(source), status: "question", question: pending };
      const interrupt = this.interrupts.get(id);
      if (interrupt?.parent === parent.live.id) {
        this.interrupts.delete(id);
        interrupt.resolve(result);
      } else {
        void this.deliver(parent.live, `[Kernel child question; use answer_question] ${JSON.stringify(result)}`)
          .catch(() => store.questionAttention(id, request));
      }
      return true;
    };
    store.onIdleArchive = id => {
      try {
        const live = store.get(id);
        if (live) this.archive(this.saved(live));
      } catch (error) {
        this.onError?.(String(error));
      }
    };
  }

  private async configure(id: string, defaults: SavedOption[], settings: Map<string, string | boolean>, model?: string) {
    const pickers = () => sessionPickers({ configOptions: this.store.get(id)?.connection?.configOptions });
    const modelPicker = pickers().find(isModel);
    const modelId = modelPicker?.configId ?? "model";
    const requested = settings.get(modelId);
    if (model && requested !== undefined && model !== requested)
      throw new Error(`Conflicting model and settings.${modelId}.`);
    const target = model ?? requested;
    if (target !== undefined) {
      if (!modelPicker || modelPicker.type !== "select" || typeof target !== "string")
        throw new Error("Expected a model ID supported by this harness's model selector.");
      const values = optionValues(modelPicker);
      // Some harnesses expose the short model ID only with a context suffix.
      const value = values.includes(target) || modelPicker.currentValue === target ? target : `${target}[1m]`;
      if (modelPicker.currentValue !== value) {
        if (!values.includes(value)) throw new Error(`Unknown model ${target}. Available models: ${values.join(", ")}.`);
        await this.store.setConfigOption(id, modelId, value);
      }
      settings.set(modelId, value);
    }

    // Model switches can rebuild every other picker. Restore only untouched defaults.
    const retained = defaults.filter(option => !settings.has(option.configId) && !(target !== undefined && isModel(option)));
    if (retained.length) await this.store.restoreOptions(id, retained, true);
    if (this.store.get(id)?.pendingModel) throw new Error("Could not restore the selected model.");
    for (const [key, value] of settings) {
      if (key === modelId) continue;
      const available = pickers();
      const picker = available.find(option => option.configId === key);
      if (!picker) throw new Error(`Unknown setting ${key}. Available settings: ${available.map(o => o.configId).join(", ")}.`);
      if (picker.currentValue === value) continue;
      if (picker.type === "boolean" && typeof value !== "boolean") throw new Error(`Expected a boolean for ${key}.`);
      if (picker.type === "select" && (typeof value !== "string" || !optionValues(picker).includes(value)))
        throw new Error(`Invalid value for ${key}. Available values: ${optionValues(picker).join(", ")}.`);
      await this.store.setConfigOption(id, key, value);
    }
    // A later change can reset an earlier one. Check the final state as a whole.
    const applied = pickers();
    for (const [key, value] of settings) {
      if (applied.find(option => option.configId === key)?.currentValue !== value)
        throw new Error(`Harness did not confirm the requested ${key} ${value}.`);
    }
  }

  private saved(live: Live) {
    const current = reference(live);
    return readSessions("").find(s => sessionKey(s) === sessionKey(current)) ?? current;
  }

  private archive(session: SessionReference) {
    setArchived(session, true, "");
    this.onChange?.(session);
  }

  private catalog() {
    const sessions = new Map(readSessions("").map(s => [sessionKey(s), s]));
    for (const live of this.store.all()) {
      if (!live.connection) continue;
      const current = reference(live);
      if (!sessions.has(sessionKey(current))) sessions.set(sessionKey(current), current);
    }
    const archived = new Set(readArchive("").map(conversationKey));
    const ids = new Set<string>();
    const ambiguous = new Set(["self", "parent"]);
    for (const session of sessions.values()) {
      if (ids.has(session.sessionId)) ambiguous.add(session.sessionId);
      ids.add(session.sessionId);
    }
    return [...sessions.values()].map(session => {
      const live = this.store.find(session);
      const sessionId = ambiguous.has(session.sessionId) ? sessionKey(session) : session.sessionId;
      return { session, live, sessionId, archived: archived.has(conversationKey(session)) };
    });
  }

  // The host owns socket subscriptions. Keep the previous state for each observer.
  private readonly observers = new Map<string, Map<string, Member>>();
  private readonly interrupts = new Map<string, { parent: string; resolve: (result: object) => void }>();

  private family(source: SessionReference, catalog = this.catalog()): Member[] {
    const key = source.parentKey ?? conversationKey(source);
    return catalog.flatMap(({ live, session, sessionId, archived }) => {
      if (archived || !live?.management || live.lifecycle !== "connected" || !live.connection ||
          sessionKey(session) === sessionKey(source)) return [];
      if (session.parentKey !== key && conversationKey(session) !== key) return [];
      return [{ live, session, sessionId }];
    });
  }

  private resources(id: string, source: SessionReference, method: string, uri: unknown) {
    const members = this.family(source);
    const current = new Map(members.map(m => [resourceUri(m.session), m]));
    if (!this.observers.has(id)) this.observers.set(id, current);
    if (method === "resources/list") {
      return { resources: members.map(({ session, sessionId }) => ({
        uri: resourceUri(session), name: sessionId, title: session.title, mimeType: "application/json",
      })) };
    }
    const target = typeof uri === "string" ? current.get(uri) : undefined;
    if (!target) throw new Error("Unknown or unavailable session resource.");
    if (method === "resources/subscribe") return {};
    return { contents: [{ uri, mimeType: "application/json", text: JSON.stringify(snapshot(source, target)) }] };
  }

  private refreshResources() {
    const catalog = this.catalog();
    for (const [connectionId, previous] of this.observers) {
      const caller = this.store.get(connectionId);
      if (!caller?.connection || !caller.management || !this.store.managementEnabled) {
        this.observers.delete(connectionId);
        continue;
      }
      const notify = (uri: string | null) => {
        void transport("")("local_session", { command: "acp_management_notify", args: { connectionId, uri } })
          .catch(error => this.onError?.(String(error)));
      };
      const source = catalog.find(row => row.live?.id === connectionId)?.session;
      if (!source) continue;
      const current = new Map(this.family(source, catalog).map(m => [resourceUri(m.session), m]));
      this.observers.set(connectionId, current);
      let listChanged = previous.size !== current.size;
      for (const [uri, after] of current) {
        const before = previous.get(uri);
        const replaced = !before || before.sessionId !== after.sessionId;
        if (replaced || before.session.title !== after.session.title) listChanged = true;
        if (replaced || shouldNotify(source, before.live, after)) notify(uri);
      }
      for (const uri of previous.keys()) if (!current.has(uri)) notify(uri);
      if (listChanged) notify(null);
    }
  }

  private async deliver(target: Live, text: string) {
    const blocks = [{ type: "text" as const, text }];
    if (target.root.activity !== "idle") {
      return this.store.steer(target.id, blocks);
    }
    const result = await this.store.prompt(target.id, blocks);
    const current = this.store.get(target.id);
    if (result === "session-lost" || !current?.connection || current.error)
      throw new Error(current?.error || "Session disconnected.");
  }

  private async turn(parent: string, live: Live, sessionId: string, prompt: string, wait = true) {
    const blocker = live.error || this.store.cleanupBlocker(live);
    if (blocker) throw new Error(blocker);
    const task = this.store.managedPrompt(live.id, prompt);
    if (!wait) {
      void task.catch(error => this.onError?.(String(error)));
      return { sessionId, resourceUri: resourceUri(this.saved(live)) };
    }
    // Release the MCP call on ask_user without cancelling the child's ACP turn.
    const interrupted = new Promise<object>(resolve => this.interrupts.set(live.id, { parent, resolve }));
    try {
      return await Promise.race([task.then(output => ({ sessionId, output })), interrupted]);
    } finally {
      this.interrupts.delete(live.id);
    }
  }

  async execute(id: string, { name: tool, arguments: args }: ManagementCall) {
    const name = legacyTools.get(tool) ?? tool;
    const caller = this.store.get(id);
    if (!caller?.connection || !caller.management || !this.store.managementEnabled)
      throw new Error("Kernel session management is disabled.");
    const source = this.saved(caller);
    if (name === "archive_session" && args.sessionId === "self") {
      if (!caller.connection.features.resume) throw new Error("This session cannot be resumed.");
      this.store.deferArchive(id);
      return { status: "scheduled", after: "successful turn completion" };
    }
    if (name === "resources/list" || name === "resources/read" || name === "resources/subscribe")
      return this.resources(id, source, name, args.uri);
    if (name === "send_message" || name === "answer_question") {
      const targetId = required(args, "sessionId");
      const catalog = this.catalog();
      const target = this.family(source, catalog).find(m => targetId === "parent" && source.parentKey
        ? m.live.management === "manager" : m.sessionId === targetId);
      if (!target) throw new Error("Target must be another connected session in this family.");
      if (name === "send_message") {
        const sender = catalog.find(m => m.live?.id === id)?.sessionId ?? source.sessionId;
        const message = required(args, "message");
        if (target.live.restoring || target.live.pendingModel) throw new Error("Resolve target settings before messaging.");
        // ACP v1 acknowledges prompts only at turn end. Never hold the sender until then.
        void this.deliver(target.live, agentMessage(sender, message))
          .catch(error => this.onError?.(String(error)));
        return { sessionId: target.sessionId, status: "queued" };
      }
      if (caller.management !== "manager" || source.parentKey || target.session.parentKey !== conversationKey(source))
        throw new Error("Only the direct parent can answer child questions.");
      const requestId = required(args, "requestId");
      const request = target.live.elicitations.find(e => e.requestId === requestId);
      if (!request) throw new Error("Question expired or already answered.");
      await this.store.answerElicitation(target.live.id, requestId, answer(request, args.answers));
      return { sessionId: target.sessionId, status: "answered", resourceUri: resourceUri(target.session) };
    }
    if (caller.management !== "manager" || source.parentKey)
      throw new Error("Child sessions can observe and message their family or archive themselves.");

    if (name === "list_harnesses") return listHarnesses(source, caller.connection);
    if (name === "spawn_session" || name === "fork_session") {
      const prompt = required(args, "prompt");
      if (args.wait !== undefined && typeof args.wait !== "boolean") throw new Error("Expected boolean wait.");
      const fork = name === "fork_session";
      const selecting = args.harness !== undefined || args.profile !== undefined;
      const model = args.model === undefined ? undefined : required(args, "model").trim();
      const settings = requestedSettings(args.settings);
      const configure = model !== undefined || settings.size > 0;
      if (fork && (selecting || model)) throw new Error("Forks inherit the current harness and settings.");
      if (fork && !caller.connection.features.fork) throw new Error("This harness cannot fork sessions.");
      const { executable, args: launchArgs, cwd, additionalDirectories, harnessId } = source;
      const { launch, options } = selecting ? await selectedLaunch(args, cwd) : {
        launch: { executable, args: launchArgs, cwd, harnessId },
        options: captureOptions(caller.connection),
      };
      const child: Harness = { ...launch, additionalDirectories, parentKey: conversationKey(source) };
      const opened = this.store.open(child, fork ? "fork" : "new", fork ? source.sessionId : undefined,
        configure ? [] : options, false, "child");
      const connection = await opened.connection;
      const title = typeof args.name === "string" && args.name.trim() ? args.name.trim() : prompt.trim().split("\n")[0];
      try {
        if (configure) await this.configure(opened.id, options, settings, model);
        saveSession({ ...child, sessionId: connection.sessionId, features: connection.features,
          savedAt: new Date().toISOString(), title: title.slice(0, 120) }, "");
      } catch (error) {
        await this.store.disconnect(opened.id);
        throw error;
      }
      this.onChange?.();
      try {
        const member = this.catalog().find(m => m.live?.id === opened.id);
        if (!member?.live) throw new Error("Session disconnected.");
        return await this.turn(id, member.live, member.sessionId, prompt, args.wait !== false);
      } catch (error) {
        throw new Error(`Session ${connection.sessionId}: ${error instanceof Error ? error.message : String(error)}`);
      }
    }

    const catalog = this.catalog();
    if (name === "list_sessions") {
      return catalog.map(({ session, live, sessionId, archived }) => ({
        sessionId, title: session.title, cwd: session.cwd, harness: session.harnessId ?? session.executable,
        state: !live ? "inactive" : live.error && liveState(live) === "ready" ? "error" : liveState(live),
        error: live?.error ? sessionError(live.error) : undefined,
        blockedReason: live ? this.store.cleanupBlocker(live) : undefined,
        archived, self: live?.id === id,
        resumable: catalogFeatures(session).resume,
        resourceUri: !archived && session.parentKey === conversationKey(source) && live?.management ? resourceUri(session) : undefined,
        parentSessionId: session.parentKey ? catalog.find(row => conversationKey(row.session) === session.parentKey)?.sessionId : undefined,
      }));
    }
    const sessionId = required(args, "sessionId");
    const target = catalog.find(row => row.sessionId === sessionId);
    if (!target) throw new Error("Unknown session. Use list_sessions to find its ID.");
    const { session, live, archived } = target;
    if (live?.id === id) throw new Error("Use archive_session with sessionId 'self' to archive this session.");
    if (archived) throw new Error("Restore this archived session in Kernel first.");
    if (live && (name === "close_session" || name === "archive_session")) {
      const blocker = this.store.cleanupBlocker(live);
      if (blocker) throw new Error(blocker);
    }
    switch (name) {
      case "prompt_session": {
        if (!live?.connection) throw new Error("Activate this session first.");
        return this.turn(id, live, sessionId, required(args, "prompt"));
      }
      case "activate_session": {
        if (!live) {
          if (!catalogFeatures(session).resume) throw new Error("This session cannot be resumed.");
          try {
            await this.store.open(session, "resume", session.sessionId).connection;
          } catch (error) {
            if (!sessionGone(error, session.sessionId)) throw error;
            dropSession(session, "");
            this.onChange?.();
            throw new Error("This session no longer exists. Its harness deleted it.");
          }
        } else if (!live.connection) throw new Error("Session is still connecting.");
        return { sessionId, status: "active" };
      }
      case "close_session":
        if (live) {
          if (live.id === this.store.viewed) throw new Error("Cannot close a visible session.");
          await this.store.disconnect(live.id);
        }
        return { sessionId, status: "closed" };
      case "archive_session":
        if (!catalogFeatures(session).resume) throw new Error("This session cannot be resumed.");
        this.archive(session);
        return { sessionId, status: "archived" };
      default:
        throw new Error("Unknown Kernel management tool.");
    }
  }
}
