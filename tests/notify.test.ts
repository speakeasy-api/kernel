import { expect, test } from "bun:test";
import { listenForThreadClicks, notify, type ThreadTarget } from "../src/lib/notify";

test("desktop taps identify the original thread even with identical notification titles", async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const sent: unknown[] = [];
  const commands: string[] = [];
  const opened: ThreadTarget[] = [];
  let receive!: (event: unknown) => void;
  Object.defineProperty(globalThis, "window", { configurable: true, value: {
    Notification: class {
      static permission = "granted";
      constructor(_title: string, options: unknown) { sent.push(options); }
    },
    __TAURI_INTERNALS__: {
      metadata: { currentWindow: { label: "main" } },
      transformCallback: () => 1,
      async invoke(command: string, args: { handler: { onmessage: typeof receive } }) {
        if (command === "plugin:notification|register_listener") receive = args.handler.onmessage;
        else commands.push(command);
      },
    },
  } });
  try {
    const stop = listenForThreadClicks(target => opened.push(target));
    const first = { host: "", liveId: "one", key: "kit\n/a\n1" };
    const second = { host: "remote", liveId: "two", key: "kit\n/a\n1" };
    await notify("Finished", "Done", first);
    await notify("Finished", "Done", second);
    receive({ actionId: "dismiss", notification: sent[1] });
    receive({ actionId: "tap", notification: sent[0] });
    stop();
    receive({ actionId: "tap", notification: sent[1] });
    await Bun.sleep(0);
    expect(opened).toEqual([first]);
    expect(commands.filter(c => c.startsWith("plugin:window"))).toEqual([
      "plugin:window|show", "plugin:window|unminimize", "plugin:window|set_focus",
    ]);
    expect(commands).toContain("plugin:notification|remove_listener");
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
