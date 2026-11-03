# Kernel

A desktop ACP client with first-class support for Kit.
Kernel provides the window; your harness owns models, credentials, tools, execution, and conversation history. There is no built-in agent runtime.

## Run locally

Requires Bun, Rust, the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/), and an authenticated `kit` binary on `PATH`.

```sh
bun install
bun run tauri dev
```

Choose a workspace, leave **Kit** selected, and start a new session. Kernel launches `kit acp --root <workspace>` in that directory and inherits the application's environment. Configure/sign into Kit using its CLI before connecting. If a packaged desktop app cannot find Kit, launch it from a terminal with the correct PATH, or use **Other ACP harness** with the absolute executable path.

For another harness, choose **Other ACP harness**, enter its executable and arguments as a JSON array (for example `["acp"]`). The command must speak ACP v1 over stdio. Kernel launches the executable directly, not through a shell; shell quoting, pipes, and `~` expansion do not apply.

## PoC scope

- One active harness/session at a time, with streaming Markdown, thoughts, tool activity, diffs, and plans.
- Explicit agent-provided permission choices, turn cancellation, disconnect, and exit/error reporting.
- Mode/model selectors only when advertised by the harness; harness slash commands when available.
- Recent session references in browser local storage. Selecting one uses `session/load` only if supported. Transcripts stay with the harness; no local conversation database or legacy-history migration.
- Only client metadata (workspace, executable, arguments, session ID) is saved. Do not put credentials in arguments; use the harness's credential storage.
- No client-hosted filesystem or terminal execution; Kernel advertises neither capability. Harnesses must provide their own execution tools. Unsupported client methods receive a protocol error.
- No ACP v2, remote transports, in-app authentication, arbitrary configuration-option controls, attachments, or custom orchestration. Unsupported rich content gets a textual placeholder rather than being executed or fetched.

The old runtime, routing, compaction, task scheduler, custom modes, providers, tools, and database migrations have been removed. Existing root `.kernel` data is not used.

## Architecture

- `src-tauri/src/acp.rs`: thin ACP v1 JSON-RPC stdio transport and child-process lifecycle. No model/provider calls. Frames and stderr diagnostics are bounded; setup has a timeout. Disconnect/application exit terminates the child (and its process group on Unix).
- `src/hooks/useAcp.ts`: connection lifecycle and Tauri event bridge; subscribes before session creation/loading so early updates are retained.
- `src/lib/acp.ts`: presentation types, streaming reducer, and session-reference storage.
- `src/components/prompt/`: Markdown, tool, and diff rendering.

## Checks

```sh
bun test
bun run build
cargo test --manifest-path src-tauri/Cargo.toml --lib
cargo check --manifest-path src-tauri/Cargo.toml
```

Optional live Kit smoke check (creates an empty durable session; no model prompt):

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib real_kit_initialize_new_load_smoke -- --ignored
```

The protocol tests use scripted ACP peers, without model/API calls. For manual verification: start Kit, send a prompt, inspect streamed tool activity, approve/deny a permission when requested, cancel a turn, disconnect, and resume a recent session. Repeat with another ACP harness to check interoperability.
