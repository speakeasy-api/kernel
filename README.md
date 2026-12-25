# Kernel

A desktop and mobile ACP client with first-class support for Kit.
Kernel provides the window; your harness owns models, credentials, tools, execution, and conversation history. There is no built-in agent runtime.

Kernel negotiates **ACP v2 or v1** over stdio. It offers v2 first, including support for optional Kit extensions. Available commands, attachment types, steering, configuration and session actions depend on the connected harness.

On macOS and Linux, quitting Kernel leaves local harnesses running in a detached session host. Reopen Kernel and select the session in the sidebar to pick up the same process, even if the harness has no resume support. The host keeps a bounded replay in memory, so older messages can be missing after reattachment. Disconnect a session to end its process when the last viewer leaves. Restarting the computer ends these processes. Windows still ends local harnesses on quit.

Compatible desktop updates reuse the same session host for your user account. After a host protocol change, older hosts keep active sessions and sessions that cannot resume. Kernel disconnects idle, resumable sessions on those hosts after a one-minute grace period unless you’re viewing them or related work is still running. Reopening a disconnected session resumes it on the current host. Each older host exits when its last session and viewer have disconnected.

## Run locally

### Native GPUI preview

Use Bun, Rust and Xcode on macOS. The native client is under development; some features described below are available only in the Tauri client.

```sh
bun run native:build  # Build target/native/Kernel Native.app without installing it
bun run native        # Build and open the app
```

Kernel Native has its own bundle identifier and leaves `/Applications/Kernel.app` in place. Both clients use the same local Kernel data, so quit one before opening the other. The build uses the configured Kernel signing identity when available and ad hoc signing otherwise. Set `APPLE_SIGNING_IDENTITY` to select another identity or `-` for local signing.

For iOS on Apple silicon, boot an iPhone simulator in Xcode, then run:

```sh
rustup target add aarch64-apple-ios-sim
bun run native:ios  # Append the simulator UDID if several are booted
```

For a physical iPhone, install XcodeGen (`brew install xcodegen`), sign in to Xcode and enable Developer Mode on the paired phone. This command allows Xcode to update provisioning profiles and installs and launches the native app on the specified device:

```sh
rustup target add aarch64-apple-ios
APPLE_DEVELOPMENT_TEAM=YOUR_TEAM_ID bun run native:ios:device YOUR_DEVICE_UDID
```

### Tauri client

Requires Bun, Rust, the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/), and at least one configured harness.

```sh
bun install
bun run tauri dev
```

On macOS, use `bun run install:macos` to build and install the signed app in `/Applications`. It moves the build into place without keeping a second app bundle. Restart Kernel when ready to use the new build.

Choose a workspace, select a harness and start a session. Sign in with the harness CLI first. Kernel checks executable availability without starting agents. **Manage harnesses** changes which choices appear; **Refresh** rescans after installation. Available choices come first. The defaults are:

| Harness | Required commands |
| --- | --- |
| Kit | `kit` |
| Claude Code | `claude` and `claude-agent-acp` (`npm install -g @agentclientprotocol/claude-agent-acp`) |
| Codex | `codex` and `codex-acp` (`npm install -g @agentclientprotocol/codex-acp`) |
| Antigravity | `agy` or `antigravity` with the `acp` subcommand |

Kernel looks on `PATH` and in common CLI install directories. For other locations or launch flags, choose **Other ACP harness** and enter the executable and arguments as a JSON array (for example `["acp"]`). Commands run directly in the workspace. Shell quoting, pipes and `~` expansion do not apply.

## Connect machines over Tailscale

Connect both devices to the same tailnet. Allow TCP `47631` to each host over Tailscale. In **All machines**, desktop Kernel uses the local Tailscale CLI to list devices. Online means connected to Tailscale; it doesn't imply Kernel is installed or paired. Select **Connect** next to a machine and choose a method:

- **In Kernel:** Open Kernel on the other computer before it joins a mesh. Allow TCP `47632` to that computer over Tailscale. Send a pairing request, check the requesting machine's name and IP, and approve within 90 seconds. Both computers will host sessions.
- **Over SSH:** Use an existing passwordless SSH login with a verified host key for the Tailscale IP. Enter the remote username and check the connection to see Kernel and harness versions or availability. Install or update from a computer with the same OS and CPU architecture (signed macOS app or Linux binary), then choose **Pair installed host**. Pairing uses the remote user's credential store and enables a login service (LaunchAgent on macOS, systemd user service on Linux). The remote user needs a login session with an accessible keychain or Secret Service. The daemon and desktop app have separate memberships; only one can host on the same address. Use **SSH** beside a paired host to check or update it. Updating restarts its managed daemon.

### QR code or invitation

1. Install [Tailscale](https://tailscale.com/download) and connect both devices to the same tailnet. Kernel detects the active Tailscale IPv4 address. If it can’t identify one, **Machines** offers a download link and automatically checks again. Local desktop sessions do not require Tailscale.
2. On the first computer choose **All machines → Host this computer → Start hosting and show QR code**. Allow incoming TCP on port `47631` over Tailscale. The QR is a single-use invitation, valid for two minutes. Closing it cancels the invitation. Use **Show pairing QR code** to invite another device.
3. In Kernel on the other device, choose **Scan QR code** and allow camera access. You can also choose an image of the code, or use **Copy invitation** on the host and paste it into Machines on the other computer. The QR contains a temporary pairing token, not the mesh key. To share a second computer, join it first, then choose **Host this computer** on that computer.
4. After scanning, enter an optional machine name (up to 64 characters) or leave it blank to use its Tailscale IP. Choose **Rename** under **All machines** to change it for everyone.
5. **All machines** combines the existing Kernel session history of every hosting computer. Only remote rows show the machine name. Filter by computer, or choose **Run on** when starting a session. Host names, activity and session listings refresh every three seconds. Opening a shared resumable session attaches to the existing harness and replays up to the latest 16 MiB or 30,000 events. The last viewer disconnecting closes that process. A lost connection has a two-minute grace period.

Pair once. Kernel saves membership and discovered hosts in the system credential store. On launch it restores your mesh and, if enabled, resumes hosting as soon as Tailscale is available. **Leave mesh** stops hosting and forgets membership on that device. A suspended phone reconnects when iOS lets Kernel run again.

Each peer retries independently, backing off to about 33 seconds. No particular host or minimum number of machines must stay online. Cached sessions remain listed when a machine goes offline. Kernel retries session metadata updates, never prompts or approval decisions. If a host is reachable only through another connected device, **Machines** shows the intermediate hop. Keep that device awake and connected. There is no Kernel relay service. Tailscale encrypts each link, but the bridge sees forwarded data. **Pair only mutually trusted devices:** membership allows command execution as the host user, and bridging can reach hosts without a direct Tailscale ACL path.

For a headless computer, run the desktop binary from a shell with the harnesses on `PATH`. The following command auto-detects the local address and prints a single-use QR code to the terminal:

```sh
kernel --daemon --pair
```

After the first `--pair`, use `kernel --daemon` to restore the daemon’s enrollment, or `kernel --daemon --pair` to invite another device into it. The daemon waits for Tailscale if it starts offline. It has its own credential, separate from the desktop app. Stop it and run `kernel --daemon --forget` to clear that enrollment.

For unattended hosts without a system credential store you can supply a stable `KERNEL_MESH_KEY` (32 random bytes in hex) in the daemon environment. With that variable set, `kernel --daemon` starts without printing an invitation. Optionally pass the local Tailscale IPv4 address followed by seed host IPs on the same mesh.

Each host persists its name and shared session catalog in its application data directory. Saved references, archives, history and drafts on each client are scoped to the selected mesh and host. Harnesses retain their own conversation history.

## Workspace environments

Use **+** beside a project to open a blank session. Choose **Run on** in the composer before the first prompt. Staying on the original machine uses the existing folder. Choosing another host prepares an independent working directory there when you send. Both hosts must be online for preparation and the selected harness must be installed and signed in on the destination. The session stays on that machine. Reopening the session from another device attaches to it; if the host is offline, reconnect it to continue.

- **Git checkouts:** Kernel transfers the current commit and its history, the staged index, unstaged edits and non-ignored untracked files. No push, stash or user commit is needed. A private repository cache on the destination reduces repeat transfers. Use a checkout with an initial commit and complete history. Other branches, remotes, submodule contents, LFS storage, ignored dependencies and machine-local settings aren't provisioned. Install dependencies on the destination as needed.
- **Other folders:** Kernel snapshots the whole directory, including hidden files. Repeat transfers reuse matching blocks from the previous snapshot. Links that escape the folder and special files are unsupported. Choose a project directory that contains only material intended for the destination.

Each checkout persists under `~/Kernel Environments/` with room for sibling worktrees. Sessions still appear under the same project in the sidebar. **Changes** in a remote session shows a Git preview against the starting commit and lets you select a worktree. **Copy to this computer** retrieves an independent copy for review, including the selected checkout’s current working changes. Nothing is merged or written back automatically. Closing a session doesn't delete its checkout.

Upgrading stops Kernel’s old private sync service on each updated host. Existing copies under `~/Kernel Workspaces/` are left in place. Check them for changes before retiring them.

### Mobile development

Install the [Tauri mobile prerequisites](https://v2.tauri.app/start/prerequisites/) and run `bun install`. For iOS, use Xcode, CocoaPods and the Rust target for your device or simulator, then `bun tauri ios dev`. Set `APPLE_DEVELOPMENT_TEAM` for physical devices. For Android, configure the SDK and NDK, run `bun tauri android init` once, then `bun tauri android dev`. Mobile builds are clients only: they never launch local agent processes. Use **Browse** for folders on the selected machine and **+** for supported media on the phone.

## Features

- **Turns:** streaming Markdown, foldable reasoning (Ctrl+T), turn duration markers, notices, compaction blocks, cancel (Esc or Ctrl+C), and a storage-degraded warning.
- **Steering:** while a turn runs, Enter sends text or attachments via `session/prompt` with `delivery: "steer"`. Pending steers appear in the dock. For older agents using `session/inject`, F2 focuses the dock, Enter edits supported text steers, and Backspace or Delete removes one.
- **Tool activity:** a tool table per turn with diff, output, source, and input views, nested compose calls as timed lanes, agent-owned terminals, detaching a compose call (⌘B), and background programs in the dock with stop (Ctrl+K on the selected row).
- **Questions and permissions:** form elicitation with Kit's "Other" answers and required-answer rules, plus permission gates answered with the agent's options or Y / A / N.
- **Subagents:** a roster (Ctrl+R; Ctrl+G to focus) built from `subagent_update` and Kit's runtime events, and a read-only transcript per child with text steering when the child allows it. Reconnected children may have partial history.
- **Sessions:** workspace catalog of sessions started in Kernel, resume with replay, fork, archive, and rename through `kit sessions rename`. Archiving hides a conversation across devices connected to the same host without disconnecting it. Archive and restore changes sync when devices reconnect. Open **Archived** to search, unarchive, or permanently delete a session through its harness. Archiving the active session opens a blank session in the same workspace. The workspace **+** reuses that blank and restores its unsent text until you submit a prompt. Blank sessions and subagents stay out of the sidebar. Clicking the session ID copies it, or copies the resume command for Kit. If deletion is unsupported, **Forget in Kernel** only removes the local reference.
- **Composer:** Enter sends and Shift+Enter adds a line. Pickers for `select` config options (Kit: Model, grouped and filterable, and Reasoning effort), with Tab to save the choice to `~/.kit/config.toml`. The model-switch confirmation offers Continue, Compact, or Cancel. Also a context ring, cost, turn timer, `@` file mentions, command completion, and per-workspace prompt history.
- **Local commands:** `/new`, `/resume`, `/sessions`, `/close`, `/model`, `/effort`, `/agents`, `/usage`, and `/login` are handled by the client, using the TUI's exact-token rule. Agent commands such as `/compact` stay prompts.
- **Attachments:** images and audio (PNG, JPEG, GIF, WebP, WAV, MP3; at most 8, 10 MiB each, 20 MiB total) via +, paste, or drag-and-drop, when the agent declares them. Other files go as `resource_link` blocks, unread by the client.
- **Assistant images:** Markdown images preview automatically from local paths and HTTP(S) URLs, without a permission prompt, as they do in the TUI.
- **Concurrent sessions:** every open session is its own agent process and keeps running when another is on screen; switching is instant and nothing is disconnected. The sidebar's **Active** list gathers sessions that are working, waiting on you, or finished unseen, across workspaces, and ⌘J jumps to the next one waiting. Resumable idle sessions beyond the twelve most recent are disconnected and resume when opened. Events from all sessions reach the UI in one batch per 16 ms.
- **Notifications:** when a session finishes, fails, asks a question, or needs approval, Kernel posts a system notification if it is in the background, or a toast if another session is on screen. The dock badge counts sessions waiting on you. Turn them off under Settings.
- **Navigation:** ⌘K opens a palette over every session and action, ⌘\ hides the sidebar, and the + beside a workspace starts a session there without the connect form. Runs of more than four finished tool calls fold to one line, permission gates stay pinned above the composer, unsent drafts are kept per session, and typing anywhere lands in the prompt.
- **Settings** (sidebar footer): theme (System / Dark / Light) and diff placement (Inspector, or Inline under the tool row). Windows narrower than 1024px always show diffs inline. Enable **Collapse activity** (off by default) to show the latest tool or thought between agent messages in one row. Expand it to see the original groups.

Session references save client metadata (including workspace, harness, arguments, session ID, title and supported catalog actions). Do not put credentials in arguments; use the harness's credential storage.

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
