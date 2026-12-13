# Plan: tectr nets over Tailscale

A handoff for the session that builds this. The design is the "Remote connections" section of `context/architecture.md`. Read it first: this file doesn't repeat it, and adds only what the switch needs. Work out implementation details yourself, but don't reopen the decisions below without asking.

## Goal

Replace iroh and per-daemon pairing with tectr nets that run only inside Tailscale tailnets. A device joins a net once and reaches every daemon in it. A phone can be in several nets, like a private one and a work one, each in its own tailnet, and reaches whichever net matches the tailnet it's on. Most secure first, then no needless disconnects.

## Decisions already made (with the user, 2026-12-13)

- **No iroh at all.** No relay, no public address lookup, no fallback over the internet. Nothing tectr runs may be reachable from outside a tailnet. The worry is a pre-authentication bug in an internet-facing endpoint of an open-source app.
- **The tailnet isn't trusted.** Every remote connection is authenticated by tectr keys with mutual TLS, and Tailscale only delivers the packets. Never rely on Tailscale identity, like `whois`, for authorization.
- **No forwarding through another member**, such as the MacBook relaying the phone's traffic to the devbox. It was ruled out as less secure.
- **Any member can remove any member**, including itself.
- **Any member client can approve a new device**, from any machine, phone included. Starting and confirming a join is no longer limited to the daemon's own machine.
- **A device with a daemon is in exactly one net.** Only devices without a daemon, like a phone, can be in several, with a separate key per net.
- **A net lives in one tailnet**, and members are dialed by their full MagicDNS name, never by IP.
- **No backwards compatibility.** Drop the paired-client tables, the client store format and the old commands. Users join again once.

## What exists today

The current iroh and pairing code, all of which gets replaced:

- `crates/protocol/src/lib.rs`: `REMOTE_ALPN`, `PAIRING_ALPN`, `CLOSE_ASLEEP`, `PairingCode`, `PairRequest`, `PairResponse`, `PairedClient`, `PairingRequest`, the commands `StartPairing`, `ConfirmPairing`, `CancelPairing`, `RemovePairedClient`, the outputs `Pairing` and `Paired`, `DaemonState::paired_clients` and `pairing_requests`, and the `iroh://` scheme with `remote_daemon_key`.
- `crates/daemon/src/remote.rs`: the iroh endpoint, `Network::{Public, Local}`, the accept loop, refusals by QUIC close code, the pairing wire, and the dark wake check (`in_dark_wake`, `is_dark_wake`). Keep the dark wake check.
- `crates/daemon/src/core/remote.rs`: codes, the waiting list, typed digits, attempt limits, and the allowed list. Most of the join logic can be reshaped from this.
- `crates/daemon/src/core.rs`: `remote_key`, `endpoint`, starting remote access at startup once a client is paired. `crates/daemon/src/store.rs`: the daemon's key and `paired_clients` in SQLite. `crates/daemon/src/server.rs`: `serve_remote`, and refusing pairing commands from remote clients. `crates/daemon/src/lib.rs`: `remote_addr`.
- `crates/engine/src/lib.rs`: `Remote`, `Network`, `RemoteSetup`, `open()` dialing `iroh://`, `PendingPairing`, `pair` and `finish_pairing`, reading close reasons. `crates/engine/src/client_store.rs`: the client's key and its paired URLs.
- `crates/engine/tests/scripted_daemon.rs`, and the remote tests in `crates/fake-agent/tests/e2e.rs` from around line 3500.
- `crates/cli/src/main.rs`: `pair`, `remove-device`, `unpair`, `confirm_pairing`.
- `crates/ffi/src/lib.rs`: `pair`, `finish_pairing`, `Pairing`, removing a device, and the phone's key. `crates/ffi/Cargo.toml`: the libc pin for iroh's `netdev`.
- Desktop: `apps/dsk/src/DevicesSettings.tsx`, `DeviceSettings.tsx`, `Sheets.tsx`, `pairing.test.ts`, `settingsNav.ts`, `menus.ts`, `engine.ts`, `App.tsx`, `ui/QrCode.tsx`, and `apps/dsk/src-tauri/src/main.rs`, which says where the client store lives.
- iOS: `apps/ios/Tectr/Model/Store.swift`, where `iroh://` URLs become device labels, `Model.swift`, `TectrApp.swift`, `Screens/Settings/DeviceSettings.swift`, `CodeScanner.swift` and `Fixtures.swift`.
- `Cargo.toml`: the `iroh` dependency, and the comment on `tokio-tungstenite` that says there's no TLS.

## Suggested order

Each step should leave `mise run test` and `mise run lint` passing. New behavior gets tests, with `fake-agent` for anything agent-related.

1. **The net model.** Entry types for `created`, `added`, `removed` and address changes, Ed25519 signing, folding entries into a member list, and the merge rules: a set by hash, removal wins, a removed key never returns, and every signer traces back to `created`. It's pure code with no I/O, so it can be tested on its own. Put it in `protocol` or in a new small crate that `daemon` and `engine` both use.
2. **The secure stream.** TCP plus mutual TLS 1.3 through rustls, pinning Ed25519 keys on both sides with no certificate authority. Raw public keys (RFC 7250) or self-signed certificates checked against the pinned key are both fine. Pick the one rustls supports more cleanly. Use ALPN to tell a member's connection from a join, and a short in-band refusal message carrying the reason (not a member, asleep, not joining right now). Test it over loopback, including wrong keys, an unknown client and the join path.
3. **Finding Tailscale.** Read `tailscale status --json` for the tailnet's MagicDNS domain, this machine's DNS name and its Tailscale IPs. Find the CLI on Linux and on macOS, where the app bundle puts it at `/Applications/Tailscale.app/Contents/MacOS/Tailscale`. Return clear errors when Tailscale isn't installed, isn't running or has MagicDNS off. Keep it behind a small interface so tests don't need Tailscale.
4. **Daemon.**
   - Store the net (its entries and this device's key for it) in SQLite, in place of `paired_clients` and the iroh key.
   - Listen on the Tailscale addresses only while in a net, binding again when they change. Refuse sources outside 100.64.0.0/10 and fd7a:115c:a1e0::/48.
   - Run the handshake, then the entry sync, then the existing `serve_remote` path. Close a removed member's connections at once. Sync with reachable member daemons at startup before accepting clients.
   - Add commands for creating a net, starting, confirming and cancelling a join (allowed from any member client now), and removing a member. Put the net's members and waiting joins in `DaemonState`.
   - Keep every pairing limit listed in the architecture doc.
   - Add a test-only setting that listens on loopback without the tailnet checks.
5. **Engine.**
   - `ClientStore` holds one key and the entries for each net the client is in. On a machine with a daemon, the client uses that daemon's net key, so work out where the daemon and the clients on one machine share it, for example a `0600` file in the channel's data directory.
   - The daemon list comes from the nets. Handle the client side of joins, and carry entries between daemons.
   - Add a connection state for "not on this tailnet" when a member's name doesn't resolve, and try again on network changes.
   - Remove `iroh://` and `Network`.
6. **CLI.** Replace `pair`, `unpair` and `remove-device` with net commands: create, join with a code, add a device (show a code, then type digits), list members, and remove a member. Keep `TECTR_DAEMONS` and `--daemon` for loopback use.
7. **Desktop app.** Devices settings become the nets: members grouped by net, create or join, add a device, remove, and leave. Follow the interaction rules in `AGENTS.md`: everything reachable by mouse and by keyboard, no new shortcuts for these, and no explanatory filler.
8. **iOS app and `ffi`.** Join several nets, show each net's state (connected, or not on this tailnet), and add a device from the phone. Then run `mise run ios:core`.
9. **Liveness.** Check whether the 10 second silence limit in `crates/protocol/src/liveness.rs` drops connections while Tailscale is still recovering from a network switch, and raise it if so.
10. **Remove iroh everywhere.**
    - Drop the dependency from `Cargo.toml`, `daemon`, `engine` and `fake-agent`, and the libc pin and its comment in `crates/ffi/Cargo.toml`.
    - Update the iroh pitfall under Known pitfalls in the architecture doc, and the `tokio-tungstenite` comment.
    - The export compliance comment in `apps/ios/project.yml` names iroh's TLS. The new TLS is still standard encryption, so the setting stays and only the comment changes.
11. **Docs.**
    - `AGENTS.md`: the "Loopback or a paired key" invariant becomes loopback or a member key over the tailnet, and the "Today" line no longer mentions iroh.
    - `README.md`: the pairing section becomes nets.
    - `idea.md`: the remote access, pairing, other ways to connect and self-hosted relay bullets, and the diagram.
    - `context/architecture.md`: move the statuses of the Remote connections section and the lines that point to it from Proposed to Built as each part lands.
    - Delete this file once everything is built.

## Open details for you to settle

- The exact entry format and its encoding for signing (canonical bytes, not re-serialized JSON), and how two sides find the entries the other is missing.
- The text format of a join code. It carries the daemon's key, its full Tailscale name and the secret. Hostnames contain dashes, so pick a separator that can't collide.
- The port for each channel. Dev and release must not clash, like the loopback ports 7769 and the release one today.
- How often to check whether Tailscale's addresses changed, and whether network change notifications are available on macOS and Linux.
- What a daemon does when its machine leaves the tailnet, or its DNS name changes: it publishes an entry with its new name.
- Whether a daemon that's in no net should offer anything remote at all. The design says no: it listens only on loopback.

## Rules to keep in mind

From `AGENTS.md`: no `unsafe`, no starting the daemon, the app or simulators, no visual checks unless asked, commit only when asked, plain ASCII in everything you write, and no `as` or `any` in TypeScript. Never bind anything but loopback and the Tailscale addresses, and keep the loopback address hardcoded.
