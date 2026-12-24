import type { Harness, PromptBlock } from "./acp";
import { transport } from "./mesh";
import { checkHarnesses, harnessBinaries, harnessId, launchPreset, type HarnessChoice } from "./registry";

export interface Environment {
  cwd: string;
  workspaceId: string;
  workspaceName: string;
  environmentId: string;
  provider: "git" | "folder";
}

// Content travels directly between hosts. Only status and the new checkout
// location cross the controller, which may be an unrelated third machine.
export async function prepareEnvironment(
  source: { host: string; path: string }, destination: string,
  signal: AbortSignal, progress: (text: string) => void,
): Promise<Environment> {
  if (!source.host || !destination || destination === source.host) throw new Error("Select two different connected hosts.");
  signal.throwIfAborted();
  const id = crypto.randomUUID();
  const call = transport(destination);
  progress("Checking workspace…");
  let stopped = false;
  let timer: ReturnType<typeof setTimeout>;
  async function poll() {
    try {
      const state = await call<string | null>("workspace_progress", { id });
      if (state && !stopped) progress(state);
    } catch { /* The preparation request carries terminal errors. */ }
    if (!stopped) timer = setTimeout(poll, 500);
  }
  timer = setTimeout(poll, 350);
  let cancel: () => void;
  const cancelled = new Promise<never>((_, reject) => {
    cancel = () => {
      void call("workspace_cancel", { id }).catch(() => {});
      reject(signal.reason);
    };
    signal.addEventListener("abort", cancel, { once: true });
  });
  try {
    return await Promise.race([call<Environment>("workspace_prepare", { ...source, id }), cancelled]);
  } finally {
    stopped = true;
    clearTimeout(timer);
    signal.removeEventListener("abort", cancel!);
  }
}

export async function destinationHarness(host: string, source: Harness): Promise<HarnessChoice> {
  const id = harnessId(source);
  if (!id) throw new Error("Choose a registered harness before changing machines.");
  if (source.additionalDirectories?.length) throw new Error("Additional directories are local to the source machine. Start with just the project folder.");
  const paths = await transport(host)<Record<string, string>>("discover_harnesses", { names: harnessBinaries });
  const choice = checkHarnesses(paths).find(item => item.id === id);
  if (!choice?.executable) throw new Error(`${choice?.name ?? id} is not installed on the selected machine.`);
  return choice;
}

export function environmentHarness(choice: HarnessChoice, environment: Environment): Harness {
  const { cwd, workspaceId, workspaceName, environmentId } = environment;
  return { ...launchPreset(choice, cwd), workspaceId, workspaceName, environmentId };
}

export function environmentPrompt(blocks: PromptBlock[], source: string, dest: string): PromptBlock[] {
  return blocks.map(block => {
    if (block.type !== "resource_link" || !block.uri.startsWith("file:")) return block;
    const url = new URL(block.uri);
    const path = decodeURIComponent(url.pathname);
    if (!path.startsWith(source + "/")) throw new Error("Only attach files inside this workspace when starting on another machine.");
    url.pathname = (dest + path.slice(source.length)).split("/").map(encodeURIComponent).join("/");
    return { ...block, uri: url.href };
  });
}
