import { useEffect, useLayoutEffect, useState } from "react";

export type Theme = "system" | "dark" | "light";
export type DiffPlacement = "inspector" | "inline";
export interface Settings {
  theme: Theme;
  diffPlacement: DiffPlacement;
  sidebarHidden: boolean;
  collapseActivity: boolean;
  /** System notifications when a session finishes or needs the user. */
  notifications: boolean;
  management: boolean;
}

const storageKey = "kernel.settings.v1";
const defaults: Settings = {
  theme: "system",
  diffPlacement: "inspector",
  sidebarHidden: false,
  collapseActivity: false,
  notifications: true,
  management: false,
};

function readSettings(): Settings {
  try {
    const value = JSON.parse(localStorage.getItem(storageKey) ?? "{}");
    return {
      theme: ["system", "dark", "light"].includes(value?.theme)
        ? value.theme
        : defaults.theme,
      diffPlacement: ["inspector", "inline"].includes(value?.diffPlacement)
        ? value.diffPlacement
        : defaults.diffPlacement,
      collapseActivity: value?.collapseActivity === true,
      sidebarHidden: value?.sidebarHidden === true,
      notifications: value?.notifications !== false,
      management: value?.management === true,
    };
  } catch {
    return defaults;
  }
}

function useMedia(query: string) {
  const [matches, setMatches] = useState(() => matchMedia(query).matches);
  useEffect(() => {
    const media = matchMedia(query);
    const update = () => setMatches(media.matches);
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [query]);
  return matches;
}

export function useSettings() {
  const [settings, setSettings] = useState(readSettings);
  const prefersLight = useMedia("(prefers-color-scheme: light)");
  // The inspector needs ~380px beside the timeline; below this, diffs go inline.
  const narrow = useMedia("(max-width: 1023px)");
  const theme =
    settings.theme === "system"
      ? prefersLight
        ? "light"
        : "dark"
      : settings.theme;

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  function update(next: Partial<Settings>) {
    setSettings((previous) => {
      const merged = { ...previous, ...next };
      try {
        localStorage.setItem(storageKey, JSON.stringify(merged));
      } catch {
        // Settings still apply for this window if storage is unavailable.
      }
      return merged;
    });
  }

  return {
    settings,
    update,
    diffPlacement: narrow ? "inline" : settings.diffPlacement,
    narrow,
  } as const;
}
