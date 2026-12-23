import { useEffect, useState } from "react";
import { machine, transport } from "../lib/mesh";
import { checkHarnesses, defaultHarnesses, harnessBinaries } from "../lib/registry";

export const visibilityKey = "kernel.harnesses.v1";

export function readVisibility(): string[] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(visibilityKey) ?? "null");
    if (Array.isArray(saved) && saved.every((id) => typeof id === "string")) return saved;
  } catch {
    // Settings may be unavailable; keep the picker usable in memory.
  }
  return defaultHarnesses;
}

export function useDiscovery(host = machine) {
  const [paths, setPaths] = useState<Record<string, string>>({});
  const [checking, setChecking] = useState(true);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!checking) return;
    let current = true;
    transport(host)<Record<string, string>>("discover_harnesses", { names: harnessBinaries })
      .then((found) => {
        if (!current) return;
        setPaths(found);
        setFailed(false);
      })
      .catch(() => { if (current) setFailed(true); })
      .finally(() => { if (current) setChecking(false); });
    return () => { current = false; };
  }, [checking, host]);
  return { choices: checkHarnesses(paths), checking, failed, refresh: () => setChecking(true) };
}
