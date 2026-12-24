import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { RetryNotice } from "../src/components/RetryNotice";
import { applyChildUpdate, applyUpdate, emptySession, type SessionUpdate } from "../src/lib/acp";
import { groupItems, type RetryGroup } from "../src/lib/timeline";

function notice(attempts: number, status = "scheduled", route = "open_ai_chat_gpt_responses") {
  return {
    sessionUpdate: "notice",
    title: `${status} at ${attempts}`,
    description: "Request details",
    _meta: { "kit/providerRetry": {
      status, route, attempts, category: "idle_timeout",
      next_delay_ms: status === "scheduled" ? 1800 : 0,
      completed_backoff_ms: 2349,
    } },
  };
}

function transcript(...updates: SessionUpdate[]) {
  return updates.reduce((state, update) => applyUpdate(state, update, 1000), emptySession()).items;
}

function render(group: RetryGroup, live = true) {
  return renderToStaticMarkup(createElement(RetryNotice, { group, live, when: "12:00" }));
}

test("sampled retries retain the first row key and all notices on recovery", () => {
  const items = transcript(notice(1), notice(3), notice(4, "succeeded"));
  const first = groupItems(items.slice(0, 1)).groups[0];
  const { groups } = groupItems(items, true);
  expect(groups).toHaveLength(1);
  const row = groups[0];
  if (row.kind !== "retry") throw Error("Expected a retry row");
  expect(row.key).toBe(first.key);
  expect(row.notices).toEqual(items);
  expect(items).toHaveLength(3);
  const html = render(row);
  expect(html).toContain("ChatGPT responded · 4 attempts · 2.3s delay");
  expect(html).toContain("scheduled at 3");
  expect(html).not.toContain("spin");
});

test("a stop during backoff stays visible and closes the sequence", () => {
  const { groups } = groupItems(transcript(notice(1), notice(1, "stopped"), notice(2)));
  expect(groups).toHaveLength(2);
  const row = groups[0];
  if (row.kind !== "retry") throw Error("Expected a retry row");
  const summary = render(row).split("</summary>")[0];
  expect(summary).toContain("stopped at 1");
  expect(summary).toContain("Request details");
});

test("provider changes, reset attempts and unrelated notices break groups", () => {
  const items = transcript(notice(1), notice(1), notice(2, "scheduled", "gemini"),
    { sessionUpdate: "notice", title: "Retrying ChatGPT" }, notice(3, "succeeded", "gemini"),
    notice(0), notice(1, "unknown"));
  expect(groupItems(items).groups.map((g) => g.kind)).toEqual([
    "retry", "retry", "retry", "item", "retry", "item", "item",
  ]);
});

test("only live notices count down, including after remount", () => {
  const update = notice(1);
  const now = Date.now();
  const states = [
    applyUpdate(emptySession(), update, now),
    applyUpdate(emptySession(), update, now - 2000),
    applyUpdate(emptySession(), update, now, true),
    applyChildUpdate(emptySession(), update, true),
  ];
  const [live, expired, replay, child] = states.map(({ items }) => {
    const row = groupItems(items).groups[0];
    if (row.kind !== "retry") throw Error("Expected a retry row");
    return row;
  });
  expect(live.latest.deadline).toBe(now + 1800);
  expect(render(live)).toContain("Retrying ChatGPT in ");
  expect(render(live)).toContain("Stream timed out · Attempt 1");
  expect(render(expired)).toContain("Reconnecting to ChatGPT");
  for (const html of [render(live, false), render(replay), render(child)]) {
    expect(html).toContain("Retry scheduled for ChatGPT");
    expect(html).not.toContain("spin");
  }
});
