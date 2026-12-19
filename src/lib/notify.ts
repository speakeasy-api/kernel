import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  isPermissionGranted,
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

export async function notify(title: string, body: string) {
  if (await ensureNotifications()) sendNotification({ title, body });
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
