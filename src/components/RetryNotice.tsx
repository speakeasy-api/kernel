import { useEffect, useState } from "react";
import type { RetryGroup } from "../lib/timeline";
import { Icon } from "./Icon";
import "./RetryNotice.css";

const providers = new Map([
  ["open_ai_chat_gpt_responses", "ChatGPT"],
  ["open_ai_responses", "OpenAI"],
  ["gemini", "Gemini"],
]);
const reasons = new Map([
  ["idle_timeout", "Stream timed out"],
  ["attempt_timeout", "Request timed out"],
  ["transport", "Connection failed"],
  ["http_status", "Provider rejected the request"],
  ["authentication", "Authentication failed"],
  ["invalid_request", "Invalid request"],
  ["protocol", "Invalid provider response"],
  ["retry_exhausted", "Retry limit reached"],
  ["retry_budget", "Request budget exhausted"],
  ["retry_disabled", "Retries disabled"],
  ["replay_unsafe", "Request cannot be replayed safely"],
  ["cancelled", "Request cancelled"],
]);

function Countdown({ provider, deadline }: { provider: string; deadline: number }) {
  const [now, setNow] = useState(Date.now);
  const remaining = deadline - now;
  useEffect(() => {
    if (remaining <= 0) return;
    const timer = window.setTimeout(() => setNow(Date.now()), Math.min(100, remaining));
    return () => window.clearTimeout(timer);
  }, [remaining]);
  return remaining > 0
    ? <>Retrying {provider} in {(Math.ceil(remaining / 100) / 10).toFixed(1)}s</>
    : <>Reconnecting to {provider}…</>;
}

export function RetryNotice({ group, live, when }: { group: RetryGroup; live: boolean; when: string }) {
  const { latest, notices } = group;
  const { status, route, attempts, deadline, category, completed_backoff_ms: ms } = latest;
  const provider = providers.get(route) ?? "the model provider";
  const delay = ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)}s`;
  const count = `${attempts} ${attempts === 1 ? "attempt" : "attempts"}`;
  const active = live && deadline !== undefined;
  const reason = reasons.get(category ?? "");
  const last = notices[notices.length - 1];
  return (
    <details className={`event retry ${status}`} title={when}>
      <summary>
        {active && <span className="spin" aria-hidden="true" />}
        {status === "succeeded" && <Icon name="check" size={14} />}
        {status === "stopped" && <Icon name="warning" size={15} />}
        <span>
          {active ? (
            <>
              <Countdown key={last.id} deadline={deadline} provider={provider} />
              <small>{reason && `${reason} · `}Attempt {attempts}</small>
            </>
          ) : status === "scheduled" ? (
            <>Retry scheduled for {provider} · Attempt {attempts}</>
          ) : status === "succeeded" ? (
            <>{provider} responded · {count} · {delay} delay</>
          ) : (
            <>{last.title}<small>{last.description}</small></>
          )}
        </span>
        <Icon name="chevron" size={12} />
      </summary>
      <ol>
        {notices.map((notice) => (
          <li key={notice.id}>{notice.title}<small>{notice.description}</small></li>
        ))}
      </ol>
    </details>
  );
}
