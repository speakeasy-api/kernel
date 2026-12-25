# Kernel

Kernel is a Rust and GPUI client for ACP on desktop and iOS. It supports Kit extensions.
Kernel provides the window; your harness owns models, credentials, tools, execution, and conversation history. There is no built-in agent runtime.

Kernel negotiates **ACP v2 or v1** over stdio. It offers v2 first, including support for optional Kit extensions. Available commands, attachment types, steering, configuration and session actions depend on the connected harness.

On macOS and Linux, quitting Kernel leaves local harnesses running in a detached session host. Reopen Kernel and select the session in the sidebar to pick up the same process, even if the harness has no resume support. The host keeps a bounded replay in memory, so older messages can be missing after reattachment. Archiving a session keeps its process. If the agent is working, Kernel asks first and stops the work. To end the process and all its work, on every device that has the session open, choose **End agent process** in the session actions. If the agent supports resuming, you can continue the conversation later. Hosts with an older version of Kernel end it only when no other device has it open. Kernel saves queued messages and draft attachments. Edit a waiting message where it is shown: it isn’t sent while you edit, and it keeps its place. After a restart queued messages stay paused until you send, edit or remove them. Restarting the computer ends these processes. Windows still ends local harnesses on quit, so Kernel asks first if one is working or cannot resume.

Compatible desktop updates reuse the same session host for your user account. After a host protocol change, older hosts keep active sessions and sessions that cannot resume. Kernel disconnects idle, resumable sessions on those hosts after a one-minute grace period unless you’re viewing them or related work is still running. Reopening a disconnected session resumes it on the current host. Each older host exits when its last session and viewer have disconnected.

## Run locally

Install Rust with [rustup](https://rustup.rs/) and configure an ACP harness on the computer that will run your sessions. On macOS, install Xcode. Run the desktop app from the repository root:

```sh
cargo run -p kernel
```

### macOS app bundle

```sh
scripts/native-macos.sh build    # Build target/native/Kernel.app
scripts/native-macos.sh run      # Build and open the app
scripts/native-macos.sh install  # Install in /Applications/Kernel.app
```

Local builds can use `APPLE_SIGNING_IDENTITY=-` for ad hoc signing. Installation requires the Kernel signing identity.

### iOS

For iOS on Apple silicon, boot an iPhone simulator in Xcode, then run:

```sh
rustup target add aarch64-apple-ios-sim
bash crates/kernel/ios/run.sh  # Append the simulator UDID if several are booted
```

For a physical iPhone, install XcodeGen (`brew install xcodegen`), sign in to Xcode and enable Developer Mode on the paired phone. This command allows Xcode to update provisioning profiles and installs and launches the native app on the specified device:

```sh
rustup target add aarch64-apple-ios
APPLE_DEVELOPMENT_TEAM=YOUR_TEAM_ID bash crates/kernel/ios/run.sh --device YOUR_DEVICE_UDID
```

[Pair the phone with a computer](#connect-machines-over-tailscale) to use its harnesses.

## Start a session

Describe the task, check the project folder and harness, and choose **Start session** (Enter in the task field, or ⌘↵; Ctrl+Enter elsewhere). Kernel suggests the folder, harness and profile you used last. **Machine**, **Model** and **Mode** under the task show what the session will use. Kernel lists an agent’s models and modes once that agent has run on the machine; until you choose one, the agent uses its own default. The task becomes the first message. To begin without one, choose **Start without a task** or press ⌘↵; Enter alone waits for a task. A task you have not started yet is kept when Kernel restarts. If a harness is missing, selecting it shows the commands to install it and sign in. Kernel copies these commands but never runs them. Choose **Check again** afterwards, or return to the window. Use **Manage harnesses** to change which choices appear. Examples:

| Harness | Required commands |
| --- | --- |
| Kit | `kit` |
| Claude Code | `claude` and `claude-agent-acp` |
| Codex | `codex` and `codex-acp` |
| Antigravity | `agy` or `antigravity` with the `acp` subcommand |

Kernel looks on `PATH` and in common CLI install directories. For other locations or launch flags, choose **Custom command** and enter the command and its arguments. Separate arguments with spaces and put single or double quotes around any that contain one, for example `acp --root "/my project"`. Backslashes are literal. A JSON array of strings also works. Commands run directly in the workspace, so variables, pipes and `~` do not expand.

## Connect machines over Tailscale

Connect both devices to the same tailnet. Allow TCP `47631` over Tailscale to each machine that hosts sessions. In **All machines**, desktop Kernel uses the local Tailscale CLI to list devices. Online means connected to Tailscale; it doesn't imply Kernel is installed or paired. Select **Connect** next to a machine and choose a method:

- **In Kernel:** Open Kernel on the other computer before it joins a mesh. Allow TCP `47632` to that computer over Tailscale. Send a pairing request, check the requesting machine's name and IP, and approve within 90 seconds. Both computers will host sessions.
- **Over SSH:** Use an existing passwordless SSH login with a verified host key for the Tailscale IP. Enter the remote username and check the connection to see Kernel and harness versions or availability. Install or update from a computer with the same OS and CPU architecture (signed macOS app or Linux binary), then choose **Pair that computer**. Pairing uses the remote user's credential store and enables a login service (LaunchAgent on macOS, systemd user service on Linux). The remote user needs a login session with an accessible keychain or Secret Service. The daemon and desktop app have separate memberships; only one can host on the same address. Use **SSH** beside a paired machine to check or update it. An update leaves the running login service and its agents alone. The service picks up the new version the next time it starts.

### QR code or invitation

1. Install [Tailscale](https://tailscale.com/download) and connect both devices to the same tailnet. Kernel detects the active Tailscale IPv4 address. If it can’t identify one, **Machines** offers a download link and automatically checks again. Local desktop sessions do not require Tailscale.
2. On the first computer choose **All machines → Host this computer → Start hosting and show QR code**. Allow incoming TCP on port `47631` over Tailscale. The QR is a single-use invitation, valid for two minutes. Closing it cancels the invitation. Use **Pair with QR code** to invite another device.
3. On iOS, choose **Scan QR code** and allow camera access, or choose a QR image. On desktop, use **Copy invitation** on the first computer, then **Paste invitation → Review invitation** on the other computer.
4. Check the machine name and choose **Pair device**. To share a second computer, join it first, then choose **Host this computer** there.
5. Open **All machines** to browse sessions across machines. Select a session to attach to its harness and replay recent activity.

Pair once. Kernel saves membership and discovered machines in the system credential store. On launch it restores your mesh and, if enabled, resumes hosting as soon as Tailscale is available. **Disconnect this computer** (or phone) under All machines stops hosting and forgets membership on that device. iOS suspends Kernel soon after you leave it: no alerts arrive until you open Kernel again, and it then reconnects.

If a viewer disconnects, the execution machine keeps working turns and unanswered requests alive. After two minutes without a route, Kernel drops the viewer. It reclaims a remote session only after it has been idle without viewers for another two minutes. When Kit advertises `kit/session/status`, Kernel also checks that background work has settled. Reconnecting restores working and waiting sessions without sending queued prompts. **End agent process** and leaving the mesh can still end remote sessions.

For interrupted sessions, check `session-lifecycle.jsonl` in the execution machine’s Kernel data directory. Match `connection` across viewer, session and agent events to see the process ID, route changes and shutdown reason. Kernel keeps the previous log on rotation and excludes prompts and agent output.

Each peer retries independently, backing off to about 33 seconds. No particular machine or minimum number of machines must stay online. Cached sessions remain listed when a machine goes offline. Kernel retries session metadata updates, never prompts or approval decisions. If a machine is reachable only through another connected device, **Machines** shows the intermediate hop. Keep that device awake and connected. There is no Kernel relay service. Tailscale encrypts each link, but the bridge sees forwarded data. **Pair only mutually trusted devices:** membership allows command execution as the host user, and bridging can reach machines without a direct Tailscale ACL path.

For a headless computer, run the desktop binary from a shell with the harnesses on `PATH`. The following command auto-detects the local address and prints a single-use QR code to the terminal:

```sh
kernel --daemon --pair
```

After the first `--pair`, use `kernel --daemon` to restore the daemon’s enrollment, or `kernel --daemon --pair` to invite another device into it. The daemon waits for Tailscale if it starts offline. It has its own credential, separate from the desktop app. Stop it and run `kernel --daemon --forget` to clear that enrollment.

For unattended hosts without a system credential store you can supply a stable `KERNEL_MESH_KEY` (32 random bytes in hex) in the daemon environment. With that variable set, `kernel --daemon` starts without printing an invitation. Optionally pass the local Tailscale IPv4 address followed by seed host IPs on the same mesh.

Each host persists its name and shared session catalog in its application data directory. Saved references, archives, history and drafts on each client are scoped to the selected mesh and machine. Harnesses retain their own conversation history.

## Workspaces on other machines

Select **+** beside a project, then choose a machine in the blank session’s composer. If you choose a different computer, Kernel prepares a separate checkout there when you send the first prompt. Cancel during preparation to keep your draft and attachments. After the first prompt, the session stays on its machine.

For a project that hasn’t run on the chosen machine, the start form asks for a folder that is already there or a copy from this computer. Nothing is copied unless you choose it, and the original stays as it is. You can also choose **Copy workspace to another machine** from search to start a separate session from an existing conversation. Both machines must be online during the transfer, and the selected harness must be installed and signed in on the destination. Reopening a session from another device attaches to it on its machine.

- **Git checkouts:** Kernel transfers the current commit and its history, the staged index, unstaged edits and non-ignored untracked files. No push, stash or user commit is needed. A private repository cache on the destination reduces repeat transfers. Use a checkout with an initial commit and complete history. Other branches, remotes, submodule contents, LFS storage, ignored dependencies and machine-local settings aren't provisioned. Install dependencies on the destination as needed.
- **Other folders:** Kernel snapshots the whole directory, including hidden files. Repeat transfers reuse matching blocks from the previous snapshot. Links that escape the folder and special files are unsupported. Choose a project directory that contains only material intended for the destination.

Each checkout persists under `~/Kernel Environments/` with room for sibling worktrees. Sessions still appear under the same project in the sidebar. **Changes** in such a session compares it with the starting commit and lets you select another worktree. **Copy to this computer** retrieves an independent copy for review, including the selected checkout’s current working changes. Nothing is merged or written back automatically. Closing a session doesn't delete its checkout.

Upgrading stops Kernel’s old private sync service on each updated host. Existing copies under `~/Kernel Workspaces/` are left in place. Check them for changes before retiring them.

## Working in a session

- Send a prompt to see streamed Markdown, tool calls and their results. Respond to questions and permission requests in the session. Press ⇧⌘J (Ctrl+Shift+J on Windows and Linux) to move from the composer to the request, and again to see the next one. Cancel an active turn to stop it. That stops the main agent only: Kernel says which subagents and background tasks are still working, and ends those too where the harness allows it.
- While an agent that accepts steering works, Enter sends your message at its next step. Press ⌘↵ (Ctrl+Enter), or choose **Send after this turn**, to keep it until the turn ends. Other agents get every message after the turn.
- To refuse a request and say what to do instead, type in the composer and press ⌘↵ (Ctrl+Enter), or choose **Reject and send**. Agents do not accept a reason with a refusal, so Kernel refuses first and then sends your text as the next message.
- Every answered request leaves a line in the conversation that says what was decided and by whom. For a question, the line also has the answer. Select it to read every question and what was answered or skipped, also when another device answered. Answers that the agent marked as secret aren't shown, stored or passed to other devices. If the session runs in an older version of Kernel, only the device that answered can show its answers. These lines last as long as the agent process. Reopening a saved session after that shows only the history that the harness keeps.
- If a command or diff doesn't fit on its card, the first approval shows more of it and the second one approves. This happens once per request, however long it is. Rejecting always works at once.
- A partly answered question keeps your answers while you look at something else, and across a restart of Kernel, until it is answered or withdrawn.
- Press F6 to move between the sidebar, conversation, request, composer and changes, and ⇧F6 to go back. In the sidebar, the arrow keys move between sessions and fold projects, Enter opens a session and Tab goes to its actions.
- **Needs you** lists the sessions that wait for an answer or have failed, and the app badge counts them. Replies you have not read are under **Unread**. Press ⌘J (Ctrl+J on Windows and Linux) for the next session that needs you, and after those the next unread one.
- When a session is disconnected, messages you write are kept in it as paused messages. Kernel never sends them until you choose **Send**.
- Open a subagent from the **Agents** list to read its conversation. If its harness allows it, message or stop it there. **Back to** the main agent is above the conversation.
- Select **Changes** (⇧⌘D, or Ctrl+Shift+D on Windows and Linux) to review what changed in the session’s folder since the session started, on any machine and without hosting or pairing. Work that the agent committed stays in the list. In a wide window the review opens beside the conversation. The line above the changes says what they are compared with. Select it for the details and other worktrees. Reviewing only reads: it doesn't touch the repository or its index, or run programs that the repository configures.
  - Files are grouped by what Kernel knows. **Edited by this session** holds files that the agent reported to have edited. **Other changes** holds files that a command, you or another agent may have changed. **Changed before this session** holds files that are still as they were when it started. Sessions from before this feature, or started in another client, have no recorded start, so they are compared with the last commit.
  - Press E, or select **Open in** your editor, to open the file there at the line you picked. File previews have the same button, and ⌘-click (Ctrl-click) on a file link skips the preview. Kernel uses VS Code, Cursor, Zed, Sublime Text or Xcode on a Mac, and VS Code, Zed or Sublime Text on Linux: one that is running, or the first one it finds. With several, choose one under Settings. A Mac without any of these uses its default text editor, without the line. Kernel opens only the file, never its folder. It copies the path instead for files on another machine, files that stand for a project (such as `.code-workspace` and `Package.swift`), and on Windows.
  - Mark a file as **Viewed** to fold it. The mark goes away when the file changes again. Marks are kept on each device.
  - Click a line number and drag or Shift-click to pick lines, then select **Add to message**. The lines go into your draft with their place, and nothing is sent until you send it. The keys are in the list of keyboard shortcuts.
- Search finds sessions, archived ones included, by title and by what was said. Kernel keeps no copy of your conversations. It reads the history that Kit and Claude Code save on each machine, plus any session you have opened since starting Kernel. Search says how many sessions it could not cover.
- Attach images or audio if the harness supports them. Each prompt accepts up to eight attachments, at most 10 MiB each and 20 MiB total.
- Switch sessions in the sidebar while work continues. Available actions such as resume, fork and rename depend on the harness.

Kernel saves session metadata, including harness arguments. Keep credentials in the harness’s credential store rather than in launch arguments.

## Rust workspace

- `crates/kernel/src/` contains the GPUI app, including the workspace picker, editor, timeline and machine controls. The crate also contains the iOS launcher (`ios/`), packaging files (`packaging/`) and native benchmarks (`bench/`).
- `crates/kernel-core/src/lib.rs` is the shared library entry point. `acp.rs` handles harness processes and ACP over stdio, `acp/v1.rs` adapts v1 to the shared model, `host.rs` manages detached sessions and `mesh/` connects machines.
- `assets/icons/` contains the app icons.

## Checks

```sh
cargo test --workspace --locked
```

Optional live Kit smoke check (temporary workspace; creates, forks, renames, and deletes empty sessions; no model prompt):

```sh
cargo test -p kernel-core --locked --lib real_kit_v2_new_resume_list_steer_smoke -- --ignored
```

To look at a screen without real sessions, run a demo scene. It shows the real interface with invented data and stays interactive, but never starts the service or touches your sessions, keychain, notifications or network:

```sh
cargo run -p kernel -- --demo list
cargo run -p kernel -- --demo permission --theme light --size 900x700
cargo run -p kernel -- --demo launch --keys "tab tab enter"
cargo run -p kernel -- --demo permission --keys "cmd-shift-j wait:700 n"
```

On macOS, save scenes as PNG files in `target/demo`. No window appears, and it works while the screen is locked:

```sh
scripts/demo-shots.sh all
scripts/demo-shots.sh --theme dark --out /tmp/shots palette settings
scripts/demo-shots.sh --size 680x700 --text larger --tag narrow conversation
```

The protocol tests use scripted ACP peers, without model/API calls. For manual verification: start Kit, send a prompt, inspect streamed tool activity, approve/deny a permission when requested, cancel a turn, close the session, and resume a recent session. Repeat with another ACP harness to check interoperability.
