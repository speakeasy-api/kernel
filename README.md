<p align="center"><img src="logo.svg" width="88" alt=""></p>
<h1 align="center">Kernel</h1>
<p align="center">
  One native app for all your coding agents, on every machine you run them on.
</p>
<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#supported-agents">Supported agents</a> ·
  <a href="docs/guide.md">Guide</a> ·
  <a href="#development">Development</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/working-dark.webp">
  <img alt="A session at work in Kernel. The sidebar lists sessions that need an answer, and two messages wait to join the current turn." src="docs/images/working-light.webp">
</picture>

Kernel is a desktop and iPhone client for coding agents that speak the [Agent Client Protocol](https://agentclientprotocol.com) (ACP). Run Claude Code, Codex, Kit and others side by side, see which one needs you, and review what they changed.

Kernel provides the window. Your agent keeps its own models, credentials, tools and conversation history. There is no built-in agent and no Kernel account or relay service. It is written in Rust with [GPUI](https://www.gpui.rs), without a web view.

## Highlights

### Know which agent needs you

Sessions that wait for an approval or an answer, or that failed, move to **Needs you** at the top of the sidebar. Press <kbd>⌘J</kbd> to go to the next one. While an agent works you can steer it, or hold a message until the turn ends.

### Approve with the facts in front of you

A request shows the full command or diff, the folder and the machine it applies to. If it doesn't fit on the card, the first approval shows more of it and the second one approves. You can also refuse and say what to do instead.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/permission-edit-dark.webp">
  <img alt="A request to change two files, with the diff, the session folder and the machine shown above the Reject and Allow once buttons." src="docs/images/permission-edit-light.webp">
</picture>

### Review the work next to the conversation

**Changes** (<kbd>⇧⌘D</kbd>) compares the folder with its state when the session started, including work the agent committed. Files the agent reported editing are listed apart from other changes. Pick lines and add them to your next message, mark files as viewed, or open them in your editor.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/changes-quote-dark.webp">
  <img alt="The changes panel beside a conversation, with lines 42 to 47 of a file attached to the next message." src="docs/images/changes-quote-light.webp">
</picture>

### Follow subagents

See what each subagent is doing and, where the agent reports it, its context use and cost. Open one to read its conversation. If the agent allows it, message or stop it there.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/agents-dark.webp">
  <img alt="A session with three subagents, each with its status, current step, context use and cost." src="docs/images/agents-light.webp">
</picture>

### Use all your machines

Pair computers over [Tailscale](https://tailscale.com) and their sessions appear in one sidebar. Pick another machine in a blank session's composer, and Kernel copies your checkout there, with its uncommitted changes, when you send the first message. The session runs on that machine, and its harness keeps the history there.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/machines-dark.webp">
  <img alt="The Machines dialog with paired computers and others found on Tailscale." src="docs/images/machines-light.webp">
</picture>

### Carry on from your iPhone

Pair the iPhone app with a QR code to read sessions, answer requests and review changes on your computers. iOS suspends the app soon after you leave it, so alerts arrive only while Kernel is open.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/iphone-dark.webp">
  <img alt="Three iPhone screens: the session list, a request to run a command, and the changes in a session." src="docs/images/iphone-light.webp">
</picture>

### Find any conversation

Search covers titles and what was said, across machines and archived sessions, and tells you which sessions it couldn't read. Kernel searches the history that Kit and Claude Code already save, plus sessions opened since it started.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/search-dark.webp">
  <img alt="Search results for the word ticket, in session titles and in messages." src="docs/images/search-light.webp">
</picture>

### Quit without stopping your agents

On macOS and Linux, local agents run in a separate session host. Quit Kernel and reopen it later to pick up the same processes. On Windows, quitting ends them. [More about quitting and upgrading](docs/guide.md#quitting-and-upgrading)

<sub>All screenshots come from Kernel's demo mode and show invented data.</sub>

## Supported agents

Install the agent and sign in on the computer that will run it. Kernel looks for these commands:

| Agent | Required commands |
| --- | --- |
| [Kit](https://github.com/speakeasy-api/kit#install) | `kit` |
| [Claude Code](https://code.claude.com/docs/en/setup) | `claude` and `claude-agent-acp` |
| [Codex](https://github.com/openai/codex#readme) | `codex` and `codex-acp` |
| [Antigravity](https://github.com/google-antigravity/antigravity-cli#installation) | `agy` or `antigravity` with the `acp` subcommand |
| Any other ACP agent | [Your own command](docs/guide.md#start-a-session) |

Kernel supports ACP v2 and v1. Features such as steering, attachments, resuming and subagents depend on what each agent offers.

## Quick start

There are no prebuilt downloads yet, so build Kernel from source. Install Rust with [rustup](https://rustup.rs/) and at least one [supported agent](#supported-agents). On macOS, also install Xcode. Then run:

```sh
git clone https://github.com/speakeasy-api/kernel.git
cd kernel
cargo run -p kernel
```

Choose a folder and an agent, then **Start session**. The session opens with an empty composer, where you can paste screenshots, attach files and pick the model. If an agent is missing, Kernel shows the commands to install it and sign in.

To look around first, without an agent or any real sessions, open a demo scene:

```sh
cargo run -p kernel -- --demo conversation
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

[Pair the phone with a computer](docs/guide.md#connect-machines-over-tailscale) to use its harnesses.

## Security

- **Pair only mutually trusted devices.** A paired device can run commands as the user that hosts the sessions. A connected machine can also give access to machines that have no direct Tailscale path between them.
- Traffic between machines goes over Tailscale. If a machine is reached through another one, that machine sees the forwarded data.
- Kernel saves session details, including launch arguments. Keep credentials in your agent's own credential store, not in launch arguments.

See [Connect machines over Tailscale](docs/guide.md#connect-machines-over-tailscale) for ports, pairing methods and computers without a screen.

## Development

### Workspace

- `crates/kernel/src/` contains the GPUI app, including the workspace picker, editor, timeline and machine controls. The crate also contains the iOS launcher (`ios/`), packaging files (`packaging/`) and native benchmarks (`bench/`).
- `crates/kernel-core/src/lib.rs` is the shared library entry point. `acp.rs` handles harness processes and ACP over stdio, `acp/v1.rs` adapts v1 to the shared model, `host.rs` manages detached sessions and `mesh/` connects machines.
- `assets/icons/` contains the app icons.

### Checks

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
