We don't care about backwards compatibility, this app is only used by me and i am fine with always updating to the latest version. So feel free to remove any unused code even if it breaks older versions.

**Hard rules:**

- **Writing:** no em dashes, ellipsis characters, middots, arrows or decorative unicode anywhere (chat, code, docs, commits, UI copy). Use plain ASCII, `...` and `->`. Exception: platform key glyphs like the Cmd symbol in the UI.
- **Commits:** only commit when I specifically ask. Then commit to the current branch, usually main, and stage only the requested change. Never open a PR unless asked.
- **No services unless asked:** don't start the daemon, the app or simulators. Stop anything you started.
- **Never validate visually on your own.** Only do it if I ask, or ask me to do it.

# tectr

A fast desktop and mobile app for running, watching and steering many coding agents in parallel, across your own machines, with no central server. It is a **mouse-first, fully keyboard-usable, highly customizable power user tool**.

Today: daemon, CLI, a first desktop app and a first iOS app, with nets of devices that reach each other over Tailscale. The push relay and diffing aren't built.

## Interaction rules

Mouse first, keyboard complete. The UI has to explain itself: if an action needs a shortcut to be found, the UI is missing something, and a key won't fix that.

- **Everything has a place to press.** Every action is a button, a menu item, a row or a settings row, where you'd look for it. Prefer a menu or a control that shows on hover over permanent chrome.
- **Everything works by keyboard through focus.** Tab and Shift+Tab reach every control in a sensible order, Enter and Space press it, arrows move inside lists, menus and pickers, Esc backs out, and focus is always visible. That's how rare things are reached, like Tab to the effort picker. A list is one Tab stop with arrows inside it, so Tab never walks a hundred rows.
- **Shortcuts are earned.** Only what's done many times a session in the main loop gets a key: moving between topics and tabs, opening and closing tabs, writing and sending, interrupting, answering an agent, and moving through lists, text and diffs. Choosing a model or effort, joining a net, renaming a device or marking everything read gets none.
- **One key per action.** No aliases and no second key that does what another already does, globally or locally. Moving is the one exception: it takes the arrow and Vim's letter for it.
- **No command palette, and no floating search lists.** Finding things is the UI's job: the sidebar lists topics, menus list actions. Choosing from a few is a submenu or a dropdown. A longer list lives where it belongs, inline: archived topics expand under a workspace's topics, closed workspaces under a device's workspaces, the MCP library under its servers, a diff's files filter in the file list, and importing is a page of its own in the new tab.
- **Keys are taught where they apply.** Tooltips and menu items name an action's key when it has one. No key chips on rows or buttons, and no line of hints.
- Keys that exist stay rebindable, and new behavior and appearance choices are settings in the Lua configs: `~/.config/tectr/client.lua` for the desktop app and `daemon.lua` next to it for the daemon, described by the generated `client.d.lua` and `daemon.d.lua`. There's no settings screen: nothing tectr runs writes them, changes apply on save, and their problems show in the app. A device's own settings, agents and MCP servers are on its page, where what `daemon.lua` sets shows read-only.
- Favor speed and density over hand-holding: no onboarding or explanatory filler. Intuitive means obvious, not chatty.

## Product model

Device -> workspace -> topic -> tabs. A workspace lives on one device. The daemon owns all state, each client keeps its own view, and closing a tab kills its agent.

## Structure

| Path | What |
| --- | --- |
| `crates/protocol` | Types shared by the daemon and `engine` |
| `crates/daemon` | Runs on each machine, owns its state, spawns agents over ACP |
| `crates/engine` | Client logic shared by the apps |
| `crates/net` | Nets: signed member lists, join codes, mutual TLS between members |
| `crates/cli` | Command-line client |
| `crates/lua` | Runs the Lua configs in a sandbox with limits |
| `crates/settings` | Desktop config: `client.lua`, defaults, themes |
| `crates/highlight` | Syntax highlighting |
| `crates/fake-agent` | Scripted ACP agent for tests |
| `crates/ffi` | The engine for the iOS app, through UniFFI |
| `apps/dsk` | Tauri + React desktop app |
| `apps/ios` | SwiftUI app |
| `design/` | Tokens, icons, component specs |

## Invariants

- **Thin clients:** apps render state and send actions. They never touch a socket or talk to an agent. Shared logic goes in `engine`.
- **Loopback or a member key over the tailnet:** the daemon's websocket stays on a hardcoded loopback address, and no setting may change it. Remote clients connect only on the daemon's Tailscale addresses, through mutual TLS with a key that's a member of its net. Nothing tectr runs may be reachable from outside a tailnet. Anything else would effectively be remote code execution.
- **Speed is a feature:** instant startup, batched per-frame updates, deltas rather than whole transcripts, virtualized transcripts, heavy work off the UI thread.
- **Tokens:** app code uses tokens, with no raw colors. Edit `design/tokens/*.tokens.json`, never `generated/`, then run `mise run tokens`.
- **`unsafe`:** forbidden except `color_title_bar`. Ask before adding another.
- **Device settings** live in the daemon. Adapters start only after the user adds them. Never hardcode model lists.

## Design

Calm and Linear-adjacent. No title bar: content reaches the top of the window, with only the native traffic lights over the sidebar, and no HTML bar in its place. Don't assume a palette: users choose their own color theme.

## Commands

```sh
mise run test         # cargo test
mise run lint         # fmt check + clippy
mise run dsk:test     # desktop app tests
mise run tokens:test  # tokens, contrast, no raw colors
mise run tokens       # regenerate tokens and icons
mise run ios:core     # build the engine for the iOS app, after any Rust change
mise run logo         # regenerate logo files and app icons
mise run clean        # cap target/ at 30 GB; every building task runs it first
mise run release:build  # build the release app, CLI and daemon locally, publishing nothing
mise run ios:testflight  # archive the iOS app and upload it to TestFlight; publishes, only when asked
```

Builds from source are the dev channel (port 7769, `tectr-dev` folders) and never touch the installed release. Run `mise run release <version>` only when asked: it publishes.

iOS has two apps on one phone. Debug builds are `dev.tectr.ios.debug`, named tectr dev, with the green `AppIconDev` icon: build and install them with `xcodebuild -configuration Debug -allowProvisioningUpdates` for the device, then `xcrun devicectl device install app`. Release builds are `dev.tectr.ios`, named tectr, with the black icon, and only reach the phone through TestFlight. `mise run ios:testflight` runs on this Mac instead of CI: it rebuilds the engine, archives unsigned, then exports with automatic signing (team `V23RY29ZXJ`, the Apple account in Xcode) straight to App Store Connect. It ships the working tree as it is. The version comes from `Cargo.toml` and the build number is the UTC time. Signing settings live in `apps/ios/project.yml`, since `xcodegen generate` overwrites anything set in Xcode.

Avoid `cargo --workspace`: it includes the desktop app, which needs its frontend built first.

Verify changes with the relevant suites and lint. New behavior gets tests, using `fake-agent` for anything agent-related (no Claude login needed).

## Docs

Read these when a task is in their area:

- `idea.md`: product
- `context/architecture.md`: how it's built and why
- `context/design-system.md`, `design/README.md`: design system

If a change alters a documented decision, rewrite that text in the same change and keep its status label (Settled, Proposed, Built).

## Taste

- Comments explain why, not what.
- TypeScript: no `as` casts, no `any`.
