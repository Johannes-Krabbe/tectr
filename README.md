<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="design/logo/lockup-on-dark.svg">
    <img alt="tectr" src="design/logo/lockup-on-light.svg" height="40">
  </picture>
</h1>

> [!CAUTION]
> **I don't recommend using tectr yet.** It is in early development and essential features are still missing. Expect breaking changes, rough edges and lost data.

A fast desktop and mobile app for running, watching, and steering many coding agents in parallel. See [idea.md](idea.md) for the product and [context/architecture.md](context/architecture.md) for the design.

Today this is a daemon, a command-line client, a first version of the desktop app, and an empty iOS app.

## Install

### The app, on a Mac

On an Apple Silicon Mac:

```sh
brew trust johannes-krabbe/tap    # Homebrew only loads casks from taps you trust
brew install --cask johannes-krabbe/tap/tectr
```

This installs the app, the `tectr` CLI and `tectr-daemon`, and runs the daemon as a LaunchAgent, so it starts at login and keeps agents running when the app is closed. While an agent works it also keeps the Mac from idle sleeping, so locking the screen doesn't pause it (closing the lid still does). Turn that off in the device's settings or with `tectr keep-awake off`. `brew upgrade --cask tectr` restarts it on the new version. Its log is `~/Library/Logs/tectr/daemon.log`. It reads your login shell's PATH, so agents installed through nvm or into `~/.local/bin` are found. Claude Code sessions need Node 22 or newer.

### Only the daemon, on Linux or a Mac

For a server or any other machine your devices should reach, on Ubuntu 20.04 or newer, Arch, other Linux with glibc 2.28 or newer (x86_64 or arm64), or an Apple Silicon Mac:

```sh
curl -fsSL https://raw.githubusercontent.com/Johannes-Krabbe/tectr/main/install.sh | sh
```

It downloads the latest release's `tectr` CLI and `tectr-daemon` into `~/.local/bin`, checks them against the release's checksums, and runs the daemon as a service under your user: a systemd user unit, `tectr-daemon.service`, on Linux, and the same LaunchAgent as the cask on a Mac. On Linux it also turns on lingering, asking for sudo if it has to, so the daemon starts at boot and keeps running after you log out. Run it again to update. `TECTR_VERSION=0.9.0` installs a given version, `TECTR_BIN_DIR` puts the binaries elsewhere, and ending the line with `sh -s -- --uninstall` instead of `sh` removes the service and binaries but keeps your data. Logs are in `journalctl --user -u tectr-daemon` on Linux. `tectr restart` works on both. Keeping the machine awake while an agent works is only on macOS.

Then put the machine in your net: run `tectr net add` on a device that's in it, and `tectr net join <code>` on the new machine.

### Dependencies

Every machine that runs a daemon needs Git, Node 22 or newer for Claude Code sessions, and Tailscale, logged in to the same tailnet as your other devices with MagicDNS on (the default). Claude Code also needs a login: install it and run `claude` once. On a server without a browser it prints a link to open on another device.

Ubuntu or Debian (apt). Ubuntu's own Node package can be older than 22, so this takes it from NodeSource:

```sh
sudo apt update && sudo apt install -y git curl
curl -fsSL https://deb.nodesource.com/setup_22.x | sudo -E bash -
sudo apt install -y nodejs
curl -fsSL https://tailscale.com/install.sh | sh
sudo tailscale up
curl -fsSL https://claude.ai/install.sh | bash
```

Arch (pacman):

```sh
sudo pacman -S --needed git nodejs npm tailscale
sudo systemctl enable --now tailscaled
sudo tailscale up
curl -fsSL https://claude.ai/install.sh | bash
```

macOS (Homebrew), then log in to Tailscale from its menu bar icon:

```sh
brew install git node
brew install --cask tailscale-app
curl -fsSL https://claude.ai/install.sh | bash
```

## Requirements

- Rust (the version is pinned in `rust-toolchain.toml`)
- Git
- Node 22 or newer and npm, to run Claude Code sessions
- A working Claude Code login on the machine running the daemon

## Try it

Anything built from source is a dev build: its daemon uses port 7769, `~/Library/Application Support/tectr-dev` and `~/.config/tectr-dev`, so it runs next to the installed app without sharing anything. Only `mise run release` builds use the installed app's port 7767 and `tectr` folders.

Start the daemon. Its websocket listens on loopback only, and the other devices in its net reach it over Tailscale (see below):

```sh
cargo run -p daemon
```

In another terminal, add a repo and start a session. Commands that return an ID accept any unique prefix of it:

```sh
alias tectr="cargo run -q -p cli --"

tectr add-workspace /path/to/repo      # prints the workspace ID
tectr add-workspace --new ~/new-thing  # makes the folder and runs git init
tectr new-topic <workspace> "Fix login" # creates a branch and worktree
tectr new-session <topic> --mode manual --model haiku
tectr chat <session>
```

In `chat`, type a prompt to send it, or an option's number when the agent asks for permission.

Other commands:

```sh
tectr status                           # devices, workspaces, topics, sessions, approvals
tectr prompt <session> "..."           # send a prompt and return
tectr watch <session> [--until-done]   # print the history and follow it
tectr answer <approval> <option>       # answer from anywhere, by number or ID
tectr cancel <session>                 # interrupt the current turn
tectr rename-topic <topic> "..."       # choose a topic's name
tectr move-topic <topic> new|root|<worktree> [--force]  # move its tabs to another folder
tectr archive-topic <topic> [--force]  # stop its agents, remove its worktrees, keep its tabs
tectr archived                         # list archived topics
tectr restore-topic <topic>            # bring one back with its folder
tectr close-workspace <workspace> [--force]  # stop its agents and hide it, keeping everything
tectr closed                           # list closed workspaces
tectr open-workspace <workspace>       # bring one back with its topics and tabs
tectr remove-workspace <workspace> [--force]  # forget a closed one and remove its worktrees
tectr rename-device "..." [--on <device>]  # name a device, "" goes back to its hostname
tectr restart                          # restart this machine's installed daemon, stopping its agents
tectr mcp ls                           # the MCP library, profiles, and what each workspace uses
tectr mcp add github --env 'TOKEN=${TOKEN}' -- npx -y some-server  # a stdio server
tectr mcp add notion --url https://mcp.notion.com/mcp  # an HTTP server
tectr mcp login notion work            # log in a profile, adding it if it's new
tectr mcp use notion --workspace <workspace> --profile work  # give a workspace's agents a server
tectr mcp copy --from <workspace> --to <workspace>  # also: drop, profile, rm-profile, logout, rm, import
```

Topics and workspaces can be named by their exact name or an ID prefix. Single-quote `${VAR}` values so the daemon, not your shell, fills them in.

To reach daemons on other machines, put your devices in a net. A net is a set of devices that trust each other completely, inside one [Tailscale](https://tailscale.com) tailnet with MagicDNS on: every member reaches every member's daemon. Nothing tectr runs is reachable from outside the tailnet, and inside it every connection is mutual TLS with keys only the net's members hold. A phone can be in several nets, like a private one and a work one, and reaches whichever matches the tailnet it's on.

```sh
tectr net create                       # on the first machine: starts a net
tectr net add                          # on any member: prints a code that works for 5 minutes,
                                       # then asks for the digits the new device shows
tectr net join <code>                  # on the device that wants in: shows the digits to type
tectr net members                      # list the nets and their members
tectr net remove <member>              # remove a member, or this machine, which leaves
```

A machine with a daemon is in one net at most, and its CLI and desktop app use the daemon's key. In the desktop app, nets are in Settings under Nets. On the phone, they're in Settings, where a code can also be scanned.

Without `--daemon`, the CLI and the app use this machine's daemon and every daemon in its nets. To choose loopback daemons yourself, repeat `--daemon` or set `TECTR_DAEMONS` to a comma-separated list of URLs.

Permission modes are `manual`, `auto` (the default), and `yolo`. `yolo` never asks before running anything.

## Develop

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all
```

The tests need no Claude login. They use `fake-agent`, a scripted ACP agent. `mise.toml` has the same commands as tasks. These commands skip the desktop app. Avoid `--workspace`, which includes it and needs its frontend built first.

## Desktop app

The desktop app (Tauri, needs pnpm) does everything the CLI does. Start a daemon as above, then:

```sh
pnpm install
cd apps/dsk && pnpm tauri dev
```

It connects to the daemon on this machine, or to the ones in `TECTR_DAEMONS`. Everything is a button, a menu or a row, and Tab reaches all of it. Only what you do all the time has a shortcut, named in its tooltip or menu item: moving between topics and tabs, new and closed tabs, sending, interrupting, answering requests, and the sidebar's and diff's single keys.

The app's own settings live in `~/.config/tectr/dsk.toml` (`~/.config/tectr-dev/dsk.toml` when built from source), which holds only what differs from the defaults and applies as soon as it's saved. `dsk.defaults.toml` next to it lists every setting. The file starts with `version`, which says which layout it's in: the app writes it, and brings a file from an older tectr up to date when it reads it, keeping what it was as `dsk.v1.toml`. Settings (⌘,) edits the same file, so people and agents can both change it. Every shortcut there is can be changed, in the first section:

```toml
[keybinds.nav]                # the shared default for moving around
down = ["n", "down"]          # everything that follows nav.down moves with it
input_down = ["ctrl+j", "down"]   # the same, for lists you search by typing

[keybinds.sidebar]
down = "s"                    # only the sidebar

[keybinds.global]
new_tab = "mod+g"             # mod is cmd on macOS, ctrl elsewhere
interrupt = []                # no key

[keybinds.permission]
option_1 = { key = "1", hold_ms = 500 }     # has to be held for half a second
option_2 = { key = "2", repeat = true }     # keeps firing while held

[keybinds.pane]
first = "g g"                 # a sequence, which works the way it does in Vim
```

Appearance is in the same file, and Settings shows each change as it happens. Moving through a list of themes or fonts tries each one out before you choose:

```toml
[appearance]
mode = "system"               # or light, or dark
dark_theme = "tokyo-night"    # one theme for each mode
light_theme = "github-light"

[appearance.text]
family = "IBM Plex Sans"      # any installed font
size = 14

[appearance.code]
family = "JetBrains Mono"
size = 13
ligatures = false

[appearance.layout]
density = 90                  # also corners, sidebar_width and content_width

[appearance.themes.midnight]  # your own theme, which then shows up in the lists
extends = "tokyo-night"
"surface.base" = "#000000"
```

Every other page of Settings has a section of its own:

```toml
[general]
toast_duration = 5            # how long a result stays at the bottom of the window

[conversation]
steps = "shown"               # tool calls and thinking, instead of folded into one line

[terminal]
size = 12
cursor = "bar"

[vim]
enabled = true                # vim keys in the message box and the new topic box
escape = "jk"                 # leave insert mode with jk as well as Esc
system_clipboard = false      # keep yanks out of the system clipboard
```

The app comes with its own two themes plus Catppuccin, Tokyo Night, Dracula, One, GitHub, Nord, Gruvbox, Solarized, Rosé Pine, Monokai and Vague, in dark and light where they have both.

To start topics from the app, add a provider first: hover a device in the sidebar and click the settings icon, or press Enter on it. Adding one starts that agent once on that device to ask which models and modes it offers.

## Release

Releases are built and published from this Mac, not CI. `mise run release:build` builds and packages into `target/release-dist` without publishing: the app for the cask, the CLI and daemon alone for macOS and for Linux on x86_64 and arm64, which `cargo zigbuild` cross-builds against glibc 2.28, and `SHA256SUMS`, which `install.sh` checks downloads against. `mise run release 0.2.0` bumps the version, builds, tags, pushes, creates the GitHub release and updates the cask in `johannes-krabbe/homebrew-tap`. Edit the cask in `packaging/homebrew/tectr.rb`, not in the tap. `install.sh` installs from the latest GitHub release, so it reaches people as soon as it's on main.

## iOS app

It's SwiftUI, and needs Xcode and [XcodeGen](https://github.com/yonaskolb/XcodeGen). The Xcode project is generated and isn't in git:

```sh
cd apps/ios && xcodegen generate
open Tectr.xcodeproj
```

Debug builds install as a separate app, tectr dev, with a green icon. `mise run ios:testflight` archives a Release build on this Mac and uploads it to TestFlight, where it shows up after Apple processes it, 10 to 30 minutes.
