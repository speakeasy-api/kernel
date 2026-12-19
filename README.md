# Kernel

A desktop ACP client with first-class support for Kit.
Kernel provides the window; your harness owns models, credentials, tools, execution, and conversation history. There is no built-in agent runtime.

Kernel speaks **ACP v2 only**, following the unstable schema of our patched fork (`agentkit-acp-schema`, which adds session injection for steering, subagent sessions, and directed messages). An agent that negotiates anything else is rejected.

## Run locally

Requires Bun, Rust, the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/), and an authenticated `kit` binary on `PATH`.

```sh
bun install
bun run tauri dev
```

Choose a workspace, leave **Kit** selected, and start a new session. Kernel launches `kit acp --protocol-version 2 --root <workspace>` in that directory and inherits the application's environment. Configure/sign into Kit using its CLI before connecting. If a packaged desktop app cannot find Kit, launch it from a terminal with the correct PATH, or use **Other ACP harness** with the absolute executable path.

For another harness, choose **Other ACP harness**, enter its executable and arguments as a JSON array (for example `["acp"]`). The command must speak ACP v2 over stdio. Kernel launches the executable directly, not through a shell; shell quoting, pipes, and `~` expansion do not apply.

## Features

- **Turns:** streaming Markdown, foldable reasoning (Ctrl+T), turn duration markers, notices, compaction blocks, cancel (Esc or Ctrl+C), and a storage-degraded warning.
- **Steering:** while a turn runs, Enter sends text or attachments via `session/prompt` with `delivery: "steer"`. Pending steers appear in the dock. For older agents using `session/inject`, F2 focuses the dock, Enter edits supported text steers, and Backspace or Delete removes one.
- **Tool activity:** a tool table per turn with diff, output, source, and input views, nested compose calls as timed lanes, agent-owned terminals, detaching a compose call (⌘B), and background programs in the dock with stop (Ctrl+K on the selected row).
- **Questions and permissions:** form elicitation with Kit's "Other" answers and required-answer rules, plus permission gates answered with the agent's options or Y / A / N.
- **Subagents:** a roster (Ctrl+R; Ctrl+G to focus) built from `subagent_update` and Kit's runtime events, and a read-only transcript per child with text steering when the child allows it. Reconnected children may have partial history.
- **Sessions:** workspace catalog of sessions started in Kernel, resume with replay, fork, archive, and rename through `kit sessions rename`. Archiving hides a session locally without disconnecting it. Open **Archived** to search, unarchive, or permanently delete a session through its harness. Archiving the active session opens a blank session in the same workspace. The workspace **+** reuses that blank and restores its unsent text until you submit a prompt. Blank sessions and subagents stay out of the sidebar. Clicking the session ID copies the `kit tui --resume` command.
- **Composer:** Enter sends and Shift+Enter adds a line. Pickers for `select` config options (Kit: Model, grouped and filterable, and Reasoning effort), with Tab to save the choice to `~/.kit/config.toml`. The model-switch confirmation offers Continue, Compact, or Cancel. Also a context ring, cost, turn timer, `@` file mentions, command completion, and per-workspace prompt history.
- **Local commands:** `/new`, `/resume`, `/sessions`, `/close`, `/model`, `/effort`, `/agents`, `/usage`, and `/login` are handled by the client, using the TUI's exact-token rule. Agent commands such as `/compact` stay prompts.
- **Attachments:** images and audio (PNG, JPEG, GIF, WebP, WAV, MP3; at most 8, 10 MiB each, 20 MiB total) via +, paste, or drag-and-drop, when the agent declares them. Other files go as `resource_link` blocks, unread by the client.
- **Assistant images:** Markdown images preview automatically from local paths and HTTP(S) URLs, without a permission prompt, as they do in the TUI.
- **Concurrent sessions:** every open session is its own agent process and keeps running when another is on screen; switching is instant and nothing is disconnected. The sidebar's **Active** list gathers sessions that are working, waiting on you, or finished unseen, across workspaces, and ⌘J jumps to the next one waiting. Idle sessions beyond the twelve most recent are disconnected and resume when opened. Events from all sessions reach the UI in one batch per 16 ms.
- **Notifications:** when a session finishes, fails, asks a question, or needs approval, Kernel posts a system notification if it is in the background, or a toast if another session is on screen. The dock badge counts sessions waiting on you. Turn them off under Settings.
- **Navigation:** ⌘K opens a palette over every session and action, ⌘\ hides the sidebar, and the + beside a workspace starts a session there without the connect form. Runs of more than four finished tool calls fold to one line, permission gates stay pinned above the composer, unsent drafts are kept per session, and typing anywhere lands in the prompt.
- **Settings** (sidebar footer): theme (System / Dark / Light) and diff placement (Inspector, or Inline under the tool row). Windows narrower than 1024px always show diffs inline.

Only client metadata (workspace, executable, arguments, session ID, title) is saved. Do not put credentials in arguments; use the harness's credential storage.

Not included: voice, in-picker provider sign-in, URL elicitation, remote transports, non-`select` config options, and client-hosted filesystem or terminal execution. Unsupported client methods receive a protocol error.

## Architecture

- `src-tauri/src/acp.rs`: thin ACP v2 JSON-RPC stdio transport and child-process lifecycle, with an allowlist of agent methods and a fixed set of `kit` CLI shapes for features that have no ACP surface. Its tests parse every outgoing request with the patched schema's own types. No model/provider calls. Frames and stderr diagnostics are bounded; setup has a timeout. Disconnect/application exit terminates the child (and its process group on Unix).
- `src/hooks/useAcp.ts`: connection lifecycle and Tauri event bridge; subscribes before session creation/loading so early updates are retained.
- `src/lib/acp.ts`: v2 types, the pure session reducer, and session-reference storage. `src/lib/agents.ts`, `forms.ts`, and `commands.ts` hold the roster, form, and local-command logic.
- `src/components/`: the timeline, composer, dock, roster, forms, and dialogs.

## Checks

```sh
bun test
bun run build
cargo test --manifest-path src-tauri/Cargo.toml --lib
cargo check --manifest-path src-tauri/Cargo.toml
```

Optional live Kit smoke check (temporary workspace; creates, forks, renames, and deletes empty sessions; no model prompt):

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib real_kit_v2_new_resume_list_steer_smoke -- --ignored
```

The protocol tests use scripted ACP peers, without model/API calls. For manual verification: start Kit, send a prompt, inspect streamed tool activity, approve/deny a permission when requested, cancel a turn, disconnect, and resume a recent session. Repeat with another ACP harness to check interoperability.
