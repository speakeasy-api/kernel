import { expect, test } from "bun:test";
import { harnessIconIds } from "../src/components/HarnessIcon";
import {
  checkHarnesses,
  defaultHarnesses,
  harnessBinaries,
  harnessId,
  harnessName,
  launchPreset,
} from "../src/lib/registry";

test("only default presets are shown initially, available commands first", () => {
  const choices = checkHarnesses({ agy: "/bin/agy", kit: "/local/kit", gemini: "/bin/gemini" });
  expect(choices.filter((c) => defaultHarnesses.includes(c.id)).map((c) => c.id))
    .toEqual(["kit", "antigravity", "claude", "codex"]);
  expect(choices.slice(0, 3).map((c) => c.id)).toEqual(["kit", "antigravity", "gemini"]);
  expect(launchPreset(choices[0], "/my project")).toEqual({
    harnessId: "kit", cwd: "/my project", executable: "/local/kit",
    args: ["acp", "--protocol-version", "2", "--root", "/my project"],
  });
  expect(launchPreset(choices[1], "/dir").args).toEqual(["acp", "--process-per-session"]);
  expect(checkHarnesses({ antigravity: "/bin/antigravity" })[0].id).toBe("antigravity");
});

test("adapters require both executables and explain the missing command", () => {
  const choices = checkHarnesses({ claude: "/bin/claude", "codex-acp": "/bin/codex-acp" });
  const claude = choices.find((c) => c.id === "claude")!;
  const codex = choices.find((c) => c.id === "codex")!;
  expect(claude.requirement).toBe("Requires claude-agent-acp on PATH");
  expect(claude.install).toContain("@agentclientprotocol/claude-agent-acp");
  expect(codex.requirement).toBe("Requires codex on PATH");
  expect(codex.install).toBeNull();
  expect(() => launchPreset(codex, "/")).toThrow("Requires codex");
  const [available] = checkHarnesses({ codex: "/bin/codex", "codex-acp": "/bin/codex-acp" });
  expect(launchPreset(available, "/").executable).toBe("/bin/codex-acp");
});

test("all registered names resolve through the discovery list and retain a stable display name", () => {
  const choices = checkHarnesses(Object.fromEntries(harnessBinaries.map((bin) => [bin, `/bin/${bin}`])));
  expect(new Set(choices.map((c) => c.id)).size).toBe(choices.length);
  for (const choice of choices) {
    const harness = launchPreset(choice, "/");
    expect(harnessName(harness)).toBe(choice.name);
    expect(harnessName({ ...harness, harnessId: undefined })).toBe(choice.name);
    expect(harnessId(harness)).toBe(choice.id);
    expect(harnessId({ ...harness, harnessId: undefined })).toBe(choice.id);
    expect(harnessIconIds).toContain(choice.id);
  }
  expect(harnessName({ executable: "C:\\bin\\custom.exe", args: [], cwd: "/" })).toBe("custom.exe");
  expect(harnessId({ executable: "C:\\bin\\custom.exe", args: [], cwd: "/" })).toBeNull();
  expect(harnessId("kit")).toBe("kit");
  expect(harnessId("claude")).toBe("claude");
  expect(harnessId("agy")).toBe("antigravity");
  expect(harnessId("unknown-harness")).toBeNull();
});
