# Kernel

A desktop ACP client with first-class support for Kit.
Kernel provides the window; your harness owns models, credentials, tools, execution, and conversation history. There is no built-in agent runtime.

Kernel negotiates **ACP v2 or v1** over stdio. It offers v2 first, including support for optional Kit extensions. Available commands, attachment types, steering, configuration and session actions depend on the connected harness. Sessions that cannot be resumed stay open until you disconnect or quit.

## Run locally

Requires Bun, Rust, the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/), and at least one configured harness.

```sh
bun install
bun run tauri dev
```

Choose a workspace, select a harness and start a session. Sign in with the harness CLI first. Kernel checks executable availability without starting agents. **Manage harnesses** changes which choices appear; **Refresh** rescans after installation. Available choices come first. The defaults are:

| Harness | Required commands |
| --- | --- |
| Kit | `kit` |
| Claude Code | `claude` and `claude-agent-acp` (`npm install -g @agentclientprotocol/claude-agent-acp`) |
| Codex | `codex` and `codex-acp` (`npm install -g @agentclientprotocol/codex-acp`) |
| Antigravity | `agy` or `antigravity` with the `acp` subcommand |

Kernel looks on `PATH` and in common CLI install directories. For other locations or launch flags, choose **Other ACP harness** and enter the executable and arguments as a JSON array (for example `["acp"]`). Commands run directly in the workspace. Shell quoting, pipes and `~` expansion do not apply.

## Features

- **Turns:** streaming Markdown, foldable reasoning (Ctrl+T), turn duration markers, notices, compaction blocks, cancel (Esc or Ctrl+C), and a storage-degraded warning.
- **Steering:** while a turn runs, Enter sends text or attachments via `session/prompt` with `delivery: "steer"`. Pending steers appear in the dock. For older agents using `session/inject`, F2 focuses the dock, Enter edits supported text steers, and Backspace or Delete removes one.
- **Tool activity:** a tool table per turn with diff, output, source, and input views, nested compose calls as timed lanes, agent-owned terminals, detaching a compose call (⌘B), and background programs in the dock with stop (Ctrl+K on the selected row).
- **Questions and permissions:** form elicitation with Kit's "Other" answers and required-answer rules, plus permission gates answered with the agent's options or Y / A / N.
- **Subagents:** a roster (Ctrl+R; Ctrl+G to focus) built from `subagent_update` and Kit's runtime events, and a read-only transcript per child with text steering when the child allows it. Reconnected children may have partial history.
- **Sessions:** workspace catalog of sessions started in Kernel, resume with replay, fork, archive, and rename through `kit sessions rename`. Archiving hides a session locally without disconnecting it. Open **Archived** to search, unarchive, or permanently delete a session through its harness. Archiving the active session opens a blank session in the same workspace. The workspace **+** reuses that blank and restores its unsent text until you submit a prompt. Blank sessions and subagents stay out of the sidebar. Clicking the session ID copies it, or copies the resume command for Kit. If deletion is unsupported, **Forget in Kernel** only removes the local reference.
- **Composer:** Enter sends and Shift+Enter adds a line. Pickers for `select` config options (Kit: Model, grouped and filterable, and Reasoning effort), with Tab to save the choice to `~/.kit/config.toml`. The model-switch confirmation offers Continue, Compact, or Cancel. Also a context ring, cost, turn timer, `@` file mentions, command completion, and per-workspace prompt history.
- **Local commands:** `/new`, `/resume`, `/sessions`, `/close`, `/model`, `/effort`, `/agents`, `/usage`, and `/login` are handled by the client, using the TUI's exact-token rule. Agent commands such as `/compact` stay prompts.
- **Attachments:** images and audio (PNG, JPEG, GIF, WebP, WAV, MP3; at most 8, 10 MiB each, 20 MiB total) via +, paste, or drag-and-drop, when the agent declares them. Other files go as `resource_link` blocks, unread by the client.
- **Assistant images:** Markdown images preview automatically from local paths and HTTP(S) URLs, without a permission prompt, as they do in the TUI.
- **Concurrent sessions:** every open session is its own agent process and keeps running when another is on screen; switching is instant and nothing is disconnected. The sidebar's **Active** list gathers sessions that are working, waiting on you, or finished unseen, across workspaces, and ⌘J jumps to the next one waiting. Resumable idle sessions beyond the twelve most recent are disconnected and resume when opened. Events from all sessions reach the UI in one batch per 16 ms.
- **Notifications:** when a session finishes, fails, asks a question, or needs approval, Kernel posts a system notification if it is in the background, or a toast if another session is on screen. The dock badge counts sessions waiting on you. Turn them off under Settings.
- **Navigation:** ⌘K opens a palette over every session and action, ⌘\ hides the sidebar, and the + beside a workspace starts a session there without the connect form. Runs of more than four finished tool calls fold to one line, permission gates stay pinned above the composer, unsent drafts are kept per session, and typing anywhere lands in the prompt.
- **Settings** (sidebar footer): theme (System / Dark / Light) and diff placement (Inspector, or Inline under the tool row). Windows narrower than 1024px always show diffs inline.

Only client metadata (including workspace, harness, arguments, session ID, title and supported catalog actions) is saved. Do not put credentials in arguments; use the harness's credential storage.

Not included: voice, in-picker provider sign-in, URL elicitation, remote transports, and client-hosted filesystem or terminal execution. Unsupported client methods receive a protocol error.

## Architecture

- `src-tauri/src/acp.rs`: ACP JSON-RPC stdio transport and child-process lifecycle, with an allowlist of agent methods and a fixed set of `kit` CLI shapes for features that have no ACP surface. The v1 adapter in `acp/v1.rs` translates session, permission, configuration and turn events to the shared model. No model/provider calls. Frames and stderr diagnostics are bounded; setup has a timeout. Disconnect/application exit terminates the child (and its process group on Unix).
- `src/lib/kernel.ts` and `src/hooks/useKernel.ts`: session features and actions for the UI. The store subscribes before session creation/loading so early updates are retained.
- `src/lib/acp.ts`: shared session types, the pure session reducer, and session-reference storage. `src/lib/agents.ts`, `forms.ts`, and `commands.ts` hold the roster, form, and local-command logic.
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
