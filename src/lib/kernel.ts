import { steeringMethod, type Connection, type Harness, type SessionReference } from "./acp";
import { sessionPickers } from "./config";
import { localCommands } from "./commands";

/** The UI contract. Protocol methods and extension metadata stay in the adapters. */
export interface KernelSession extends Omit<Connection, "capabilities"> {
  features: SessionFeatures;
}

export interface CatalogFeatures {
  rename: boolean;
  resume: boolean;
  fork: boolean;
  delete: boolean;
  list: boolean;
}

export interface SessionFeatures extends CatalogFeatures {
  image: boolean;
  audio: boolean;
  embeddedContext: boolean;
  steer: boolean;
  editSteer: boolean;
  rewind: boolean;
  fileSearch: boolean;
  backgroundTasks: boolean;
  childSteering: boolean;
  roster: boolean;
  providerCommands: boolean;
  saveDefaults: boolean;
  terminalResume: boolean;
}

export function supportsKitCli(harness: Harness) {
  return /(^|[\\/])kit(?:\.exe)?$/i.test(harness.executable);
}

// Old references have no negotiation snapshot. Refresh it on the next connection.
export function catalogFeatures(reference: SessionReference): CatalogFeatures {
  const kit = supportsKitCli(reference);
  return reference.features ?? { resume: true, list: true, fork: kit, delete: kit, rename: kit };
}

export function negotiateSession(harness: Harness, wire: Connection): KernelSession {
  const { capabilities, ...session } = wire;
  const caps = capabilities?.session;
  const kit = supportsKitCli(harness) && wire.info?.name === "kit";
  const steering = steeringMethod(wire);
  const resume = !!caps?.resume;
  // Kernel currently displays a fork by reopening it with replay.
  const fork = resume && !!caps?.fork;
  return {
    ...session,
    features: {
      resume,
      fork,
      list: !!caps?.list,
      delete: !!caps?.delete,
      rename: kit,
      rewind: fork && !!capabilities?._meta?.["kit/fork/replay"],
      image: !!caps?.prompt?.image,
      audio: !!caps?.prompt?.audio,
      embeddedContext: !!caps?.prompt?.embeddedContext,
      steer: steering !== null,
      editSteer: steering === "session/prompt"
        ? wire.info?.name === "kit"
        : steering === "session/inject" && !!caps?.inject?.pending?.replace,
      fileSearch: kit,
      backgroundTasks: kit,
      childSteering: kit,
      roster: kit || !!caps?.subagents,
      providerCommands: kit,
      saveDefaults: kit,
      terminalResume: kit && resume,
    },
  };
}

export function availableCommands(session: KernelSession, hasAgents: boolean) {
  const features = session.features;
  const categories = sessionPickers(session).map((picker) => picker.category);
  return localCommands.filter(({ name }) => {
    switch (name) {
      case "usage":
      case "login": return features.providerCommands;
      case "resume": return features.resume;
      case "agents": return features.roster || hasAgents;
      case "model": return categories.includes("model");
      case "effort": return categories.includes("thought_level");
      default: return true;
    }
  });
}
