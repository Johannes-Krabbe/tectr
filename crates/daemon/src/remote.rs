//! Connections from the net's members on other machines, inside the tailnet. The daemon
//! listens on its Tailscale addresses only while it's in a net, and only takes connections
//! from Tailscale addresses. Each one is mutual TLS, then the entries, then the same
//! websocket protocol as loopback. A key that isn't a member may only ask to join, and
//! only while a code is out.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use net::client::DialError;
use net::tls::{self, Accepted};
use net::wire::{self, Answer, JoinAnswer, JoinRequest, MAX_MESSAGE, Offer, Refusal};
use net::{Address, Net, PublicKey, SecretKey};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::core::{Core, JOIN_WAIT};
use crate::tailscale::is_tailscale_ip;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A join request is a secret, a name and an address, so anything longer isn't one.
const MAX_JOIN_REQUEST: usize = 4096;
/// How often Tailscale is asked where this machine is. Its addresses rarely change, and a
/// change of network keeps them.
const POLL: Duration = Duration::from_secs(15);
/// How long a sync with one member may take.
const SYNC_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a starting daemon waits to hear from other members before it lets clients in.
const STARTUP_SYNC: Duration = Duration::from_secs(5);

/// Listens for members for as long as the daemon runs. In loopback mode, for tests, it takes
/// `loopback`, a listener already bound so the port is known from the start.
pub(crate) async fn run(core: Arc<Core>, loopback: Option<TcpListener>) {
    // Hearing about a removal before letting anyone in narrows the window for a removed
    // member to get in.
    if let Some((net, key)) = core.net_snapshot() {
        let _ = tokio::time::timeout(STARTUP_SYNC, sync_all(&core, &net, &key)).await;
    }
    let _loopback = loopback.map(|listener| {
        let core = core.clone();
        AbortOnDrop(tokio::spawn(accept_loop(core, listener, false)))
    });
    let mut listeners: Option<Listeners> = None;
    loop {
        let changed = core.net_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        update(&core, &mut listeners).await;
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = changed => {}
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The listeners on this machine's Tailscale addresses. Dropping them ends their
/// connections too.
struct Listeners {
    ips: Vec<IpAddr>,
    _tasks: JoinSet<()>,
}

/// Listens where Tailscale says this machine is, and nowhere while it's in no net or
/// Tailscale is off.
async fn update(core: &Arc<Core>, listeners: &mut Option<Listeners>) {
    let Some((net, _)) = core.net_snapshot() else {
        *listeners = None;
        return;
    };
    let status = match core.tailnet.status().await {
        Ok(status) => status,
        Err(problem) => {
            *listeners = None;
            core.set_net_problem(Some(problem));
            return;
        }
    };
    if status.domain != net.domain() {
        *listeners = None;
        core.set_net_problem(Some(format!(
            "this machine is on the tailnet {}, and its net is on {}",
            status.domain,
            net.domain()
        )));
        return;
    }
    let port = core.tailnet_port;
    if !core.tailnet.is_loopback() && listeners.as_ref().map(|l| &l.ips) != Some(&status.ips) {
        *listeners = None;
        let mut tasks = JoinSet::new();
        let mut failure = None;
        for ip in &status.ips {
            match TcpListener::bind((*ip, port)).await {
                Ok(listener) => {
                    tasks.spawn(accept_loop(core.clone(), listener, true));
                }
                Err(error) => failure = Some(format!("couldn't listen on {ip}: {error}")),
            }
        }
        if let (true, Some(failure)) = (tasks.is_empty(), failure) {
            core.set_net_problem(Some(failure));
            return;
        }
        tracing::info!(ips = ?status.ips, port, "listening for the net's members");
        *listeners = Some(Listeners {
            ips: status.ips.clone(),
            _tasks: tasks,
        });
    }
    core.publish_address(Address {
        host: status.host,
        port,
    });
    core.set_net_problem(None);
}

async fn accept_loop(core: Arc<Core>, listener: TcpListener, tailnet_only: bool) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    // Anything else got here some other way than through the tailnet.
                    if tailnet_only && !is_tailscale_ip(peer.ip()) {
                        tracing::warn!(%peer, "refused a connection from outside the tailnet");
                        continue;
                    }
                    let core = core.clone();
                    connections.spawn(async move {
                        if let Err(error) = handle(core, stream).await {
                            tracing::debug!(%peer, "member connection ended: {error:#}");
                        }
                    });
                }
                Err(error) => tracing::warn!("failed to accept a connection: {error}"),
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

async fn handle(core: Arc<Core>, tcp: TcpStream) -> Result<()> {
    // In no net, there's nothing to prove, so nothing is read.
    let Some((_, key)) = core.net_snapshot() else {
        return Ok(());
    };
    let _ = tcp.set_nodelay(true);
    let accepted = tokio::time::timeout(HANDSHAKE_TIMEOUT, tls::accept(&tls::acceptor(&key), tcp))
        .await
        .context("no handshake in time")??;
    if accepted.join {
        join(&core, accepted).await
    } else {
        member(core, accepted).await
    }
}

async fn refuse(stream: &mut (impl tokio::io::AsyncWrite + Unpin), refusal: Refusal) -> Result<()> {
    wire::write(stream, &Answer::Refused { refusal }).await?;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn member(core: Arc<Core>, accepted: Accepted<TcpStream>) -> Result<()> {
    let Accepted {
        mut stream, peer, ..
    } = accepted;
    let offer: Offer =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, wire::read(&mut stream, MAX_MESSAGE))
            .await
            .context("no entries in time")??;
    let Some((net, _)) = core.net_snapshot() else {
        return refuse(&mut stream, Refusal::NotMember).await;
    };
    if offer.net != net.id() {
        return refuse(&mut stream, Refusal::OtherNet).await;
    }
    // A device this daemon missed being added brings the entry that added it. Nobody else
    // gets to add anything.
    let member = core.admit(&peer, offer.entries.clone());
    let Some((net, _)) = core
        .net_snapshot()
        .filter(|(net, _)| member && net.is_member(&peer))
    else {
        tracing::debug!(peer = %peer.short(), "refused a device that isn't a member");
        return refuse(&mut stream, Refusal::NotMember).await;
    };
    if !offer.sync_only && in_dark_wake().await {
        tracing::debug!(peer = %peer.short(), "refused a member while asleep");
        return refuse(&mut stream, Refusal::Asleep).await;
    }
    let entries = net.missing_from(&offer.entries);
    wire::write(&mut stream, &Answer::Welcome { entries }).await?;
    if offer.sync_only {
        let _ = stream.shutdown().await;
        return Ok(());
    }
    tracing::debug!(peer = %peer.short(), "member connected");
    crate::server::serve_remote(core, stream, peer.to_string()).await
}

async fn join(core: &Arc<Core>, accepted: Accepted<TcpStream>) -> Result<()> {
    let Accepted {
        mut stream, peer, ..
    } = accepted;
    // Nothing to check a secret against, so there's no reason to read one.
    if !core.adding_open() {
        let refused = JoinAnswer::Refused {
            refusal: Refusal::NotJoining,
        };
        wire::write(&mut stream, &refused).await?;
        let _ = stream.shutdown().await;
        return Ok(());
    }
    let request: JoinRequest =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, wire::read(&mut stream, MAX_JOIN_REQUEST))
            .await
            .context("no join request in time")??;
    let answer = match core.request_join(peer, &request) {
        Err(refused) => refused,
        Ok(wait) => {
            // However this ends, the device is no longer waiting.
            let _waiting = StopWaiting(core, wait.id);
            let confirm = JoinAnswer::Confirm {
                digits: wait.digits,
                name: wait.name,
            };
            wire::write(&mut stream, &confirm).await?;
            tokio::select! {
                answer = wait.answer => answer.unwrap_or_else(|_| JoinAnswer::Refused {
                    refusal: Refusal::Other { message: "the net stopped adding devices".to_owned() },
                }),
                () = net::client::closed(&mut stream) => return Ok(()),
                () = tokio::time::sleep(JOIN_WAIT) => JoinAnswer::Refused {
                    refusal: Refusal::Other {
                        message: "nobody typed the digits in time".to_owned(),
                    },
                },
            }
        }
    };
    wire::write(&mut stream, &answer).await?;
    let _ = stream.shutdown().await;
    Ok(())
}

struct StopWaiting<'a>(&'a Core, u64);

impl Drop for StopWaiting<'_> {
    fn drop(&mut self) {
        self.0.stop_waiting(self.1);
    }
}

/// Swaps entries with every other member daemon it can reach, all at once.
pub(crate) async fn sync_all(core: &Arc<Core>, net: &Net, key: &SecretKey) {
    sync_with_members(core, net, key, &net.members().members).await;
}

/// Swaps entries with each of `members` that has a daemon, other than this one.
pub(crate) async fn sync_with_members(
    core: &Arc<Core>,
    net: &Net,
    key: &SecretKey,
    members: &[net::Member],
) {
    let offer = Offer {
        net: net.id(),
        entries: net.entries().cloned().collect(),
        sync_only: true,
    };
    let mut syncs = JoinSet::new();
    for member in members {
        let Some(address) = member.address.clone() else {
            continue;
        };
        if member.key == key.public() {
            continue;
        }
        let (key, offer, daemon) = (key.clone(), offer.clone(), member.key);
        syncs.spawn(async move { (daemon, sync_with(&address, &key, daemon, &offer).await) });
    }
    while let Some(Ok((daemon, result))) = syncs.join_next().await {
        match result {
            // A daemon removed meanwhile only hears of it, and has nothing to add.
            Ok(entries) => {
                core.admit(&daemon, entries);
            }
            Err(error) => tracing::debug!(member = %daemon.short(), "couldn't sync: {error}"),
        }
    }
}

async fn sync_with(
    address: &Address,
    key: &SecretKey,
    daemon: PublicKey,
    offer: &Offer,
) -> Result<Vec<net::SignedEntry>, DialError> {
    let open = net::client::open_member(address, key, daemon, offer);
    let (mut stream, entries) = tokio::time::timeout(SYNC_TIMEOUT, open)
        .await
        .map_err(|_| DialError::Unreachable("the device didn't answer in time".to_owned()))??;
    let _ = stream.shutdown().await;
    Ok(entries)
}

/// Whether this machine is only briefly awake. A sleeping Mac wakes every few minutes for
/// seconds at a time, with no display, to fetch mail and keep its network up. A client let in
/// then would show it online until it falls asleep again moments later. Anything unclear
/// counts as awake, because refusing an awake machine is worse than a flicker.
async fn in_dark_wake() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let output = tokio::process::Command::new("/usr/bin/pmset")
        .args(["-g", "systemstate"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(2), output).await {
        Ok(Ok(output)) if output.status.success() => {
            is_dark_wake(&String::from_utf8_lossy(&output.stdout))
        }
        _ => false,
    }
}

/// A fully awake Mac lists Graphics among its capabilities, display off or not. A dark wake
/// leaves it out.
fn is_dark_wake(systemstate: &str) -> bool {
    systemstate
        .lines()
        .find_map(|line| line.trim().strip_prefix("Current System Capabilities are:"))
        .is_some_and(|capabilities| {
            let mut capabilities = capabilities.split_whitespace();
            capabilities.clone().any(|capability| capability == "CPU")
                && !capabilities.any(|capability| capability == "Graphics")
        })
}

#[cfg(test)]
mod tests {
    use super::is_dark_wake;

    #[test]
    fn a_dark_wake_is_a_running_machine_without_graphics() {
        let state = |capabilities: &str| {
            format!("Current System Capabilities are: {capabilities}\nCurrent Power State: 4\n")
        };
        assert!(!is_dark_wake(&state("CPU Graphics Audio Network ")));
        assert!(is_dark_wake(&state("CPU Network ")));
        assert!(is_dark_wake(&state("CPU Audio Network")));
    }

    #[test]
    fn output_it_does_not_understand_counts_as_awake() {
        assert!(!is_dark_wake(""));
        assert!(!is_dark_wake("pmset: unknown option"));
        assert!(!is_dark_wake("Current System Capabilities are: \n"));
    }
}
