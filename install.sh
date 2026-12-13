#!/bin/sh
# Installs tectr's daemon and CLI from the latest release, and runs the daemon as a
# service: a systemd user unit on Linux, a LaunchAgent on macOS. Run it again to update.
#
#   curl -fsSL https://raw.githubusercontent.com/Johannes-Krabbe/tectr/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/Johannes-Krabbe/tectr/main/install.sh | sh -s -- --uninstall
#
# TECTR_VERSION=0.9.0 installs that version, TECTR_BIN_DIR picks where the binaries go
# (~/.local/bin). The desktop app isn't included: on a Mac, Homebrew installs it with both.
set -eu

REPO="Johannes-Krabbe/tectr"
# The names tectr restart and the Homebrew cask use too.
LABEL="dev.tectr.daemon"
UNIT="tectr-daemon.service"
PORT=7767
MIN_GLIBC=2.28
BIN_DIR="${TECTR_BIN_DIR:-$HOME/.local/bin}"

say() { printf 'tectr: %s\n' "$*"; }
fail() {
  printf 'tectr: %s\n' "$*" >&2
  exit 1
}
has() { command -v "$1" >/dev/null 2>&1; }

fetch() {
  if has curl; then
    curl -fsSL --retry 3 -o "$2" "$1"
  elif has wget; then
    wget -q -O "$2" "$1"
  else
    fail "needs curl or wget"
  fi
}

platform() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os/$arch" in
    Linux/x86_64 | Linux/amd64) check_glibc && echo linux_x86_64 ;;
    Linux/aarch64 | Linux/arm64) check_glibc && echo linux_arm64 ;;
    Darwin/arm64) echo darwin_arm64 ;;
    # A shell under Rosetta says x86_64 on an Apple Silicon Mac.
    Darwin/x86_64)
      [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] || fail "Intel Macs aren't supported"
      echo darwin_arm64
      ;;
    *) fail "there's no build for $os on $arch" ;;
  esac
}

# The Linux builds link against glibc, so musl systems like Alpine can't run them.
check_glibc() {
  version="$(getconf GNU_LIBC_VERSION 2>/dev/null | cut -d ' ' -f 2)"
  [ -n "$version" ] || fail "needs glibc $MIN_GLIBC or newer, and this system doesn't have glibc"
  lowest="$(printf '%s\n%s\n' "$MIN_GLIBC" "$version" | sort -t . -k 1,1n -k 2,2n | head -n 1)"
  [ "$lowest" = "$MIN_GLIBC" ] || fail "needs glibc $MIN_GLIBC or newer, and this system has $version"
}

latest_version() {
  fetch "https://api.github.com/repos/$REPO/releases/latest" "$tmp/latest.json"
  sed -n 's/.*"tag_name": *"v\([^"]*\)".*/\1/p' "$tmp/latest.json" | head -n 1
}

sha256() {
  if has sha256sum; then
    sha256sum "$1" | cut -d ' ' -f 1
  else
    shasum -a 256 "$1" | cut -d ' ' -f 1
  fi
}

data_dir() {
  case "$(uname -s)" in
    Darwin) echo "$HOME/Library/Application Support/tectr" ;;
    *) echo "${XDG_DATA_HOME:-$HOME/.local/share}/tectr" ;;
  esac
}

unit_path() { echo "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/$UNIT"; }
plist_path() { echo "$HOME/Library/LaunchAgents/$LABEL.plist"; }

# The cask runs the same LaunchAgent from its own binaries, and two installs would fight
# over it.
refuse_homebrew() {
  if [ "$(uname -s)" = Darwin ] && has brew && brew list --cask tectr >/dev/null 2>&1; then
    fail "tectr is installed with Homebrew, which runs the daemon already. Update it with: brew upgrade --cask tectr"
  fi
}

install_binaries() {
  plat="$(platform)"
  version="${TECTR_VERSION:-$(latest_version)}"
  version="${version#v}"
  [ -n "$version" ] || fail "couldn't find the latest release"
  asset="tectr-daemon_${version}_${plat}.tar.gz"
  base="https://github.com/$REPO/releases/download/v$version"

  say "downloading $asset"
  fetch "$base/$asset" "$tmp/$asset" || fail "release v$version has no $asset"
  fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" || fail "release v$version has no SHA256SUMS"
  expected="$(awk -v name="$asset" '$2 == name { print $1 }' "$tmp/SHA256SUMS")"
  [ -n "$expected" ] || fail "SHA256SUMS doesn't list $asset"
  [ "$(sha256 "$tmp/$asset")" = "$expected" ] || fail "$asset doesn't match its checksum"

  mkdir -p "$tmp/unpacked" "$BIN_DIR"
  tar -xzf "$tmp/$asset" -C "$tmp/unpacked"
  for bin in tectr tectr-daemon; do
    # A rename leaves a running daemon on its old binary until the service restarts it.
    cp "$tmp/unpacked/$bin" "$BIN_DIR/.$bin.new"
    chmod 755 "$BIN_DIR/.$bin.new"
    mv -f "$BIN_DIR/.$bin.new" "$BIN_DIR/$bin"
  done
  say "installed tectr $version in $BIN_DIR"
}

start_systemd() {
  has systemctl || fail "needs systemd to run the daemon. Run $BIN_DIR/tectr-daemon --shell-env yourself instead"
  unit="$(unit_path)"
  mkdir -p "$(dirname "$unit")"
  cat >"$unit" <<EOF
[Unit]
Description=tectr daemon

[Service]
# --shell-env gives it the login shell's PATH, so it finds agents and Node from nvm or mise.
ExecStart="$BIN_DIR/tectr-daemon" --shell-env
Restart=on-failure
# Stopping waits for the daemon to stop its agents.
TimeoutStopSec=60

[Install]
WantedBy=default.target
EOF
  systemctl --user show-environment >/dev/null 2>&1 ||
    fail "couldn't reach your systemd user manager. Log in as this user directly (ssh, not su), then run this again"
  systemctl --user daemon-reload
  systemctl --user enable --quiet "$UNIT"
  # Starts it, or moves a running daemon onto the new binary, and waits until it listens.
  "$BIN_DIR/tectr" restart

  # Without lingering, systemd stops the daemon at logout and starts it only at login.
  user="$(id -un)"
  if [ "$(loginctl show-user "$user" --property=Linger --value 2>/dev/null)" != yes ]; then
    if ! loginctl enable-linger "$user" 2>/dev/null; then
      say "keeping the daemon running after you log out needs sudo"
      sudo loginctl enable-linger "$user" ||
        say "it didn't work, so the daemon stops when you log out. Run: sudo loginctl enable-linger $user"
    fi
  fi
  say "the daemon runs as $UNIT. Logs: journalctl --user -u $UNIT"
}

start_launchd() {
  plist="$(plist_path)"
  logs="$HOME/Library/Logs/tectr"
  domain="gui/$(id -u)"
  mkdir -p "$(dirname "$plist")" "$logs"
  cat >"$plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>$LABEL</string>
  <key>ProgramArguments</key>
  <array>
    <string>$BIN_DIR/tectr-daemon</string>
    <string>--shell-env</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardOutPath</key>
  <string>$logs/daemon.log</string>
  <key>StandardErrorPath</key>
  <string>$logs/daemon.log</string>
</dict>
</plist>
EOF
  # Loading it again picks up a changed plist. Stopping waits for the daemon to stop its
  # agents, and on a first install there's nothing to stop.
  launchctl bootout "$domain/$LABEL" 2>/dev/null || true
  tries=0
  while launchctl print "$domain/$LABEL" >/dev/null 2>&1 && [ "$tries" -lt 40 ]; do
    sleep 0.5
    tries=$((tries + 1))
  done
  launchctl bootstrap "$domain" "$plist" ||
    fail "couldn't start the LaunchAgent. It needs a user logged in to the Mac, not only over ssh"
  tries=0
  until nc -z 127.0.0.1 "$PORT" 2>/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 100 ] || fail "the daemon started but isn't listening. See $logs/daemon.log"
    sleep 0.2
  done
  say "the daemon runs as the LaunchAgent $LABEL. Logs: $logs/daemon.log"
}

# Missing tools don't stop the install, since the daemon starts without them.
check_dependencies() {
  missing=""
  has git || missing="$missing git"
  node_major="$(node -p 'process.versions.node.split(".")[0]' 2>/dev/null || true)"
  [ "${node_major:-0}" -ge 22 ] 2>/dev/null || missing="$missing node-22-or-newer"
  has tailscale || [ -d /Applications/Tailscale.app ] || missing="$missing tailscale"
  if [ -n "$missing" ]; then
    say "still needed:$missing. See https://github.com/$REPO#dependencies"
  fi
}

install() {
  refuse_homebrew
  install_binaries
  case "$(uname -s)" in
    Darwin) start_launchd ;;
    *) start_systemd ;;
  esac
  check_dependencies
  case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) say "add $BIN_DIR to your PATH to use the tectr command" ;;
  esac
  say "to join a net, run tectr net add on one of its devices, then here: tectr net join <code>"
}

uninstall() {
  refuse_homebrew
  case "$(uname -s)" in
    Darwin)
      launchctl bootout "gui/$(id -u)/$LABEL" 2>/dev/null || true
      rm -f "$(plist_path)"
      ;;
    *)
      systemctl --user disable --now --quiet "$UNIT" 2>/dev/null || true
      rm -f "$(unit_path)"
      systemctl --user daemon-reload 2>/dev/null || true
      ;;
  esac
  rm -f "$BIN_DIR/tectr" "$BIN_DIR/tectr-daemon"
  say "removed the daemon and CLI. Workspaces, history and the net key stay in $(data_dir)"
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

case "${1:-}" in
  "") install ;;
  --uninstall) uninstall ;;
  *) fail "usage: install.sh [--uninstall]" ;;
esac
