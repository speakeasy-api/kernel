import { readArchive, readSessions, saveSession, setArchived, type Harness, type ManagementCall, type SessionReference } from "./acp";
import { conversationKey } from "./branches";
import { catalogFeatures } from "./kernel";
import { transport } from "./mesh";
import { captureOptions } from "./profiles";
import { isDormant, liveState, sessionKey, type Live, type SessionStore } from "./store";

function required(args: ManagementCall["arguments"], key: string) {
  const value = args[key];
  if (typeof value !== "string" || !value.trim()) throw new Error(`Missing ${key}.`);
  return value;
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
    store.onIdleArchive = id => {
      try {
        const live = store.get(id);
        if (live) this.archive(this.saved(live));
      } catch (error) {
        this.onError?.(String(error));
      }
    };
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
    const ambiguous = new Set(["self"]);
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

  async execute(id: string, { name, arguments: args }: ManagementCall) {
    const caller = this.store.get(id);
    if (!caller?.connection || !caller.management || !this.store.managementEnabled)
      throw new Error("Kernel session management is disabled.");
    const source = this.saved(caller);
    if (name === "_krnl_archive" && args.sessionId === "self") {
      if (!caller.connection.features.resume) throw new Error("This session cannot be resumed.");
      this.store.deferArchive(id);
      return { status: "scheduled", after: "successful turn completion" };
    }
    if (caller.management !== "manager" || source.parentKey)
      throw new Error("Child sessions can only archive themselves.");

    if (name === "_krnl_spawn" || name === "_krnl_fork") {
      const prompt = required(args, "prompt");
      const fork = name === "_krnl_fork";
      if (fork && !caller.connection.features.fork) throw new Error("This harness cannot fork sessions.");
      const { executable, args: launch, cwd, additionalDirectories, harnessId } = source;
      const child: Harness = {
        executable, args: launch, cwd, additionalDirectories, harnessId, parentKey: conversationKey(source),
      };
      const opened = this.store.open(child, fork ? "fork" : "new", fork ? source.sessionId : undefined,
        captureOptions(caller.connection), false, "child");
      const connection = await opened.connection;
      const title = typeof args.name === "string" && args.name.trim() ? args.name.trim() : prompt.trim().split("\n")[0];
      try {
        saveSession({ ...child, sessionId: connection.sessionId, features: connection.features,
          savedAt: new Date().toISOString(), title: title.slice(0, 120) }, "");
      } catch (error) {
        await this.store.disconnect(opened.id);
        throw error;
      }
      this.onChange?.();
      const output = await this.store.managedPrompt(opened.id, prompt);
      return { sessionId: connection.sessionId, output };
    }

    const catalog = this.catalog();
    if (name === "_krnl_list_sessions") {
      return catalog.map(({ session, live, sessionId, archived }) => ({
        sessionId, title: session.title, cwd: session.cwd, harness: session.harnessId ?? session.executable,
        state: live ? liveState(live) : "inactive", archived, self: live?.id === id,
        resumable: catalogFeatures(session).resume,
        parentSessionId: session.parentKey ? catalog.find(row => conversationKey(row.session) === session.parentKey)?.sessionId : undefined,
      }));
    }
    const sessionId = required(args, "sessionId");
    const target = catalog.find(row => row.sessionId === sessionId);
    if (!target) throw new Error("Unknown session. Use _krnl_list_sessions to find its ID.");
    const { session, live, archived } = target;
    if (live?.id === id) throw new Error("Use _krnl_archive with sessionId 'self' to archive this session.");
    if (archived) throw new Error("Restore this archived session in Kernel first.");
    switch (name) {
      case "_krnl_prompt": {
        if (!live?.connection) throw new Error("Activate this session first.");
        const output = await this.store.managedPrompt(live.id, required(args, "prompt"));
        return { sessionId, output };
      }
      case "_krnl_activate": {
        if (!live) {
          if (!catalogFeatures(session).resume) throw new Error("This session cannot be resumed.");
          await this.store.open(session, "resume", session.sessionId).connection;
        } else if (!live.connection) throw new Error("Session is still connecting.");
        return { sessionId, status: "active" };
      }
      case "_krnl_close":
        if (live) {
          if (live.id === this.store.viewed || !isDormant(live)) throw new Error("Cannot close a visible or busy session.");
          await this.store.disconnect(live.id);
        }
        return { sessionId, status: "closed" };
      case "_krnl_archive":
        if (!catalogFeatures(session).resume) throw new Error("This session cannot be resumed.");
        if (live && !isDormant(live)) throw new Error("Wait for the session to finish before archiving it.");
        this.archive(session);
        return { sessionId, status: "archived" };
      default:
        throw new Error("Unknown Kernel management tool.");
    }
  }
}
