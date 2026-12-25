import { invoke } from "@tauri-apps/api/core";
import { createRef } from "react";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import { Composer } from "../../../src/components/Composer";
import { negotiateSession } from "../../../src/lib/kernel";
import { Timeline } from "../../../src/components/Timeline";
import { TimelineViewport } from "../../../src/components/TimelineViewport";
import { emptySession, type Item } from "../../../src/lib/acp";
import "../../../src/index.css";
import recording from "../replay.json?raw";

const viewport = createRef<HTMLDivElement>();
const editor = createRef<HTMLTextAreaElement>();
const root = createRoot(document.querySelector("#root")!);
const arrival = new Date();
const samples = { scroll: [], stream: [], typing: [], idle: [], input: [], replay_ms: 0 } as {
  scroll: number[]; stream: number[]; typing: number[]; idle: number[]; input: number[]; replay_ms: number;
};

function message(role: "user" | "assistant", index: number, text: string): Item {
  return { kind: "message", id: `${role}-${index}`, role, content: [{ type: "text", text }] };
}

// Use the production editor, including draft persistence and toolbar layout.
// The benchmark app has its own origin and no agent or mesh connection.
const harness = {cwd: "/benchmark", executable: "kit", args: []};
const connection = negotiateSession(harness, {
  sessionId: "bench", connectionId: "bench", info: {name: "kit", version: "0.4.0"},
  configOptions: [
    {type: "select", category: "model", configId: "model", name: "Model", currentValue: "gpt-6.3-astra",
     options: [{value: "gpt-6.3-astra", name: "gpt-6.3-astra"}]},
    {type: "select", category: "thought_level", configId: "effort", name: "Effort", currentValue: "Medium",
     options: [{value: "Medium", name: "Medium"}]},
    ...["Ultra", "Persistent"].map(name => ({type: "boolean", configId: name, name, currentValue: false})),
  ],
});
const noop = () => {};
const draftKey = "kernel-gpui-benchmark";
function Draft() {
  return <Composer connection={connection} harness={harness} draftKey={draftKey}
    initialDraft="" sessionKey="bench" onSwitchHarness={noop} status="ready" locked={false}
    localCommands={[]} commands={[]} usage={{used: 34000, size: 272000}} editing={null} inputRef={editor}
    onSend={noop} onSteer={async () => {}} onLocal={() => false} onCancel={noop} onPick={noop}
    onSaveEdit={async () => {}} onEndEdit={noop} searchFiles={async () => []} onError={noop} />;
}

function render(items: Item[]) {
  flushSync(() => root.render(
    <main className="main" style={{height: "100dvh", paddingTop: 52}}>
      <TimelineViewport viewport={viewport} items={items} onLeave={() => {}}>
        <div className="column">
          <Timeline state={{...emptySession(), items}} selectedId={null} inline expandThoughts={false}
            collapseActivity={false} activityLive={false} now={Date.now()} arrival={() => arrival}
            onSelect={() => {}} />
        </div>
      </TimelineViewport>
      <Draft />
    </main>
  ));
}

// A callback interval measures frame cadence, not the time of physical display.
const frame = () => new Promise<number>(resolve => requestAnimationFrame(() => resolve(performance.now())));

async function run() {
  localStorage.removeItem(draftKey);
  const started = performance.now();
  const turns: {prompt: string; reply: string}[] = JSON.parse(recording);
  const reply = turns[turns.length - 1].reply;
  const items = turns.flatMap(({prompt, reply}, i) => [
    message("user", i, prompt), message("assistant", i, i === turns.length - 1 ? "" : reply),
  ]);
  render(items);
  const list = viewport.current!;
  list.scrollTop = list.scrollHeight;
  samples.replay_ms = (await frame()) - started;
  await new Promise(resolve => setTimeout(resolve, 1000));
  const soak = await invoke<boolean>("ready");
  let previous = await frame();
  const initialTop = list.scrollTop;
  const startedScroll = previous;
  while (previous - startedScroll < 3000) {
    const now = await frame();
    samples.scroll.push(now - previous);
    list.scrollTop -= 1.8 * (now - previous);
    previous = now;
  }
  if (initialTop - list.scrollTop < 1000) throw new Error("Timeline did not scroll");
  list.scrollTop = list.scrollHeight;
  const startedStream = previous;
  const total = soak ? 1500 : 100;
  let chunks = 0;
  while (previous - startedStream < total * 40) {
    const now = await frame();
    samples.stream.push(now - previous);
    while (chunks < total && now - startedStream >= 40 * (chunks + 1)) {
      if (chunks && chunks % 100 === 0) {
        const next = items.length / 2;
        items[items.length - 1] = message("assistant", next - 1, reply);
        items.push(message("user", next, turns[turns.length-1].prompt), message("assistant", next, ""));
      }
      const chars = Array.from(reply);
      const text = chars.slice(0, Math.floor(chars.length * (1 + chunks++ % 100) / 100)).join("");
      render([...items.slice(0, -1), message("assistant", items.length / 2 - 1, text)]);
      list.scrollTop = list.scrollHeight;
    }
    previous = now;
  }
  const input = editor.current!;
  input.focus();
  const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
  const startedTyping = previous;
  const alphabet = "abcdefghijklmnopqrst";
  let typed = 0;
  while (previous - startedTyping < 2000 || typed < alphabet.length) {
    const send = typed < alphabet.length && previous - startedTyping >= typed * 100;
    const start = performance.now();
    if (send) {
      setValue.call(input, alphabet.slice(0, ++typed));
      input.dispatchEvent(new InputEvent("input", { bubbles: true, data: alphabet[typed - 1] }));
    }
    const now = await frame();
    samples.typing.push(now - previous);
    if (send) samples.input.push(now - start);
    previous = now;
  }
  const startedIdle = previous;
  await new Promise(resolve => setTimeout(resolve, 3000));
  samples.idle.push(performance.now() - startedIdle);
  if (input.value !== alphabet || !list.querySelector(".timeline-row[data-latest]")) {
    throw new Error("WebKit replay did not finish at the final turn with the expected draft");
  }
  await invoke("finish", {samples});
}

run().catch(error => invoke("finish", {samples: {error: String(error)}}));
