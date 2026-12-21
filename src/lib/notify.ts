import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  isPermissionGranted,
  onAction,
  requestPermission,
  sendNotification,
} from "@tauri-apps/plugin-notification";

let granted: boolean | null = null;

/** Asks once for leave to post system notifications; false when refused or outside Tauri. */
export async function ensureNotifications() {
  if (granted !== null) return granted;
  try {
    granted = (await isPermissionGranted()) || (await requestPermission()) === "granted";
  } catch {
    granted = false;
  }
  return granted;
}

export type ThreadTarget = { host: string; liveId: string; key?: string };

export async function notify(title: string, body: string, target: ThreadTarget) {
  if (await ensureNotifications()) sendNotification({ title, body, extra: target });
}

export function listenForThreadClicks(open: (target: ThreadTarget) => void) {
  let disposed = false;
  const listener = onAction(({ actionId, notification }) => {
    const extra = notification?.extra;
    if (disposed || actionId !== "tap" || !extra) return;
    const { host, liveId, key } = extra;
    if (typeof host !== "string" || typeof liveId !== "string") return;
    open({ host, liveId, key: typeof key === "string" ? key : undefined });
    const win = getCurrentWindow();
    void win.show().then(() => win.unminimize()).then(() => win.setFocus())
      .catch(error => console.error("Could not focus Kernel", error));
  }).catch(error => console.error("Could not listen for notification clicks", error));
  return () => {
    disposed = true;
    void listener.then(handle => handle?.unregister());
  };
}

/** The dock or taskbar count of sessions waiting on the user. */
export function setBadge(count: number) {
  try {
    void getCurrentWindow()
      .setBadgeCount(count || undefined)
      .catch(() => {});
  } catch {
    // Not running inside Tauri.
  }
}
