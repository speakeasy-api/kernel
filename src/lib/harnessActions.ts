import { invoke, machine, transport } from "./mesh";
import { sessionGone, type Harness, type SessionReference } from "./acp";
import { defaultCommand, type Picker } from "./config";
import { supportsKitCli } from "./kernel";

const loginProviders = ["openai", "openrouter", "speakeasy", "typesafe", "anthropic"];

/** Kit's CLI reports errors with Rust's debug formatting around the message. */
function cliError(error: unknown) {
  const text = String(error);
  return /error: "(.*)" \}$/.exec(text)?.[1] ?? text;
}

async function kitCommand(harness: Harness, args: string[], call = invoke) {
  if (!supportsKitCli(harness)) throw new Error("This harness does not support this action.");
  try {
    return await call<string>("kit_cli", { executable: harness.executable, args });
  } catch (error) {
    throw new Error(cliError(error));
  }
}

export async function providerAction(harness: Harness, command: "login" | "usage", provider?: string) {
  if (command === "usage") return kitCommand(harness, provider ? ["usage", provider] : ["usage"]);
  if (provider) return kitCommand(harness, ["auth", "login", provider]);
  const lines = await Promise.all(loginProviders.map(async (name) => {
    const status = await kitCommand(harness, ["auth", "status", name]).catch(String);
    return `${name}: ${status}`;
  }));
  return `${lines.join("\n")}\n\nUse /login <provider> to sign in.`;
}

export async function savePreference(harness: Harness, picker: Picker, value: string) {
  const call = transport(machine);
  for (const args of defaultCommand(picker, value) ?? []) await kitCommand(harness, args, call);
}

export function renameRemote(session: SessionReference, title: string) {
  return kitCommand(session, ["sessions", "rename", session.sessionId, title || "--clear", "--root", session.cwd]);
}

export async function deleteRemote({ executable, args, cwd, sessionId }: SessionReference) {
  try {
    await invoke("acp_delete_session", { executable, args, cwd, sessionId });
  } catch (error) {
    // The harness already cleaned it up, which is what the user asked for.
    if (!sessionGone(error, sessionId)) throw error;
  }
}
