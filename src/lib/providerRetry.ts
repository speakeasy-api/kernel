export interface ProviderRetry {
  status: "scheduled" | "succeeded" | "stopped";
  route: string;
  category?: string | null;
  attempts: number;
  next_delay_ms: number;
  completed_backoff_ms: number;
  deadline?: number;
}

/** Only live observations have a meaningful local deadline. */
export function providerRetry(meta: unknown, receivedAt?: number): ProviderRetry | undefined {
  const value = (meta as Record<string, unknown> | null)?.["kit/providerRetry"];
  if (!value || typeof value !== "object") return;
  const { status, route, category, attempts, next_delay_ms, completed_backoff_ms } = value as ProviderRetry;
  if (
    !["scheduled", "succeeded", "stopped"].includes(status) ||
    typeof route !== "string" || !route || (category != null && typeof category !== "string") ||
    !Number.isSafeInteger(attempts) || attempts < 1 ||
    !Number.isSafeInteger(next_delay_ms) || next_delay_ms < 0 ||
    !Number.isSafeInteger(completed_backoff_ms) || completed_backoff_ms < 0
  ) return;
  return {
    status, route, category, attempts, next_delay_ms, completed_backoff_ms,
    deadline: status === "scheduled" && receivedAt !== undefined ? receivedAt + next_delay_ms : undefined,
  };
}
