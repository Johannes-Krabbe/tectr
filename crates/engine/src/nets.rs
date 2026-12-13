//! The nets this client is in, and the member daemons they give it.
//!
//! A client on a machine with a daemon is in that daemon's net, with the daemon's key. A
//! client without one, like a phone, joins nets itself, with a key of its own in each.
//! Either way it connects to every member daemon, and carries entries between them: each
//! daemon's state lists the entries it holds, so whatever one lacks goes to it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use net::wire::Offer;
use net::{Address, Hash, Net, PublicKey, SecretKey, SignedEntry};
use protocol::{Command, NetMember, NetState};

use crate::client_store::{ClientStore, read_machine_key};
use crate::{Inner, Update};

/// Where a client's nets come from.
#[derive(Default)]
pub struct Nets {
    /// Where the nets this client joins itself are kept. None for a client that only ever
    /// uses its machine's net.
    pub store: Option<ClientStore>,
    /// Where this machine's daemon keeps its key, for a client on a machine with a daemon.
    pub machine_key: Option<PathBuf>,
}

/// A net as a UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NetView {
    pub id: String,
    /// The tailnet's MagicDNS domain.
    pub domain: String,
    /// This client's key in the net.
    pub key: String,
    pub members: Vec<NetMember>,
    /// Whether it's this machine's daemon's net, rather than one this client joined.
    pub machine: bool,
}

pub(crate) struct NetsState {
    store: Option<ClientStore>,
    machine_key: Option<PathBuf>,
    joined: Vec<(Net, SecretKey)>,
    /// This machine's daemon's net, with the entries clients brought from elsewhere too.
    machine: Option<(Net, SecretKey)>,
    /// Entries already sent to each daemon, so one it turned away isn't sent again.
    carried: HashMap<String, HashSet<Hash>>,
}

impl NetsState {
    pub(crate) fn new(nets: Nets) -> Self {
        let joined = nets
            .store
            .as_ref()
            .map(ClientStore::nets)
            .unwrap_or_default();
        Self {
            store: nets.store,
            machine_key: nets.machine_key,
            joined,
            machine: None,
            carried: HashMap::new(),
        }
    }

    fn all(&self) -> impl Iterator<Item = &(Net, SecretKey)> {
        self.machine.iter().chain(&self.joined)
    }

    fn save(&self) {
        if let Some(store) = &self.store
            && let Err(error) = store.save(&self.joined)
        {
            tracing::warn!("couldn't keep this client's nets: {error}");
        }
    }

    pub(crate) fn views(&self) -> Vec<NetView> {
        let machine = self.machine.iter().map(|net| (net, true));
        let joined = self.joined.iter().map(|net| (net, false));
        machine
            .chain(joined)
            .map(|((net, key), machine)| NetView {
                id: net.id().to_string(),
                domain: net.domain().to_owned(),
                key: key.public().to_string(),
                members: members(net),
                machine,
            })
            .collect()
    }

    /// The member daemon `key`, with what reaching it takes.
    pub(crate) fn member(&self, key: &PublicKey) -> Option<MemberDial> {
        self.all().find_map(|(net, own)| {
            let member = net.members().get(key)?;
            Some(MemberDial {
                address: member.address.clone()?,
                key: own.clone(),
                domain: net.domain().to_owned(),
                offer: Offer {
                    net: net.id(),
                    entries: net.entries().cloned().collect(),
                    sync_only: false,
                },
            })
        })
    }

    /// Adds entries a daemon of `net` sent. Returns whether any were new.
    pub(crate) fn merge(&mut self, net: Hash, entries: Vec<SignedEntry>) -> bool {
        let mut joined_changed = false;
        let mut changed = false;
        if let Some((machine, _)) = self.machine.as_mut().filter(|(m, _)| m.id() == net) {
            changed |= !machine.merge(entries.clone()).is_empty();
        }
        for (joined, _) in self.joined.iter_mut().filter(|(j, _)| j.id() == net) {
            joined_changed |= !joined.merge(entries.clone()).is_empty();
        }
        // A net that removed this client is forgotten.
        let before = self.joined.len();
        self.joined
            .retain(|(net, key)| net.is_member(&key.public()));
        joined_changed |= self.joined.len() != before;
        if joined_changed {
            self.save();
        }
        changed || joined_changed
    }

    pub(crate) fn add_joined(&mut self, net: Net, key: SecretKey) {
        self.joined.retain(|(known, _)| known.id() != net.id());
        self.joined.push((net, key));
        self.save();
    }

    pub(crate) fn forget(&mut self, id: &str) -> bool {
        let before = self.joined.len();
        self.joined.retain(|(net, _)| net.id().to_string() != id);
        let forgotten = self.joined.len() != before;
        if forgotten {
            self.save();
        }
        forgotten
    }

    /// Follows the net the machine's daemon reports, keeping what clients brought besides.
    fn follow_machine(&mut self, reported: Option<&NetState>) {
        let Some(reported) = reported else {
            self.machine = None;
            return;
        };
        let entries: Vec<SignedEntry> = reported
            .entries
            .iter()
            .filter_map(|entry| entry.parse().ok())
            .collect();
        let same = self.machine.as_ref().is_some_and(|(net, key)| {
            net.id().to_string() == reported.id && key.public().to_string() == reported.key
        });
        if same {
            if let Some((net, _)) = &mut self.machine {
                net.merge(entries);
            }
            return;
        }
        // The daemon's clients prove its key, which only this machine's user can read.
        let key = self
            .machine_key
            .as_deref()
            .and_then(read_machine_key)
            .filter(|key| key.public().to_string() == reported.key);
        let net = reported
            .id
            .parse()
            .ok()
            .and_then(|id| Net::from_entries(id, entries).ok());
        self.machine = key.zip(net).map(|(key, net)| (net, key));
    }

    /// Every member daemon to connect to, by URL, with its net.
    fn wanted(&self) -> HashMap<String, String> {
        self.all()
            .flat_map(|(net, own)| {
                net.members()
                    .members
                    .iter()
                    .filter(|member| member.address.is_some() && member.key != own.public())
                    .map(|member| {
                        (
                            protocol::member_url(&member.key.to_string()),
                            net.id().to_string(),
                        )
                    })
            })
            .collect()
    }
}

fn members(net: &Net) -> Vec<NetMember> {
    net.members()
        .members
        .iter()
        .map(|member| NetMember {
            key: member.key.to_string(),
            name: member.name.clone(),
            address: member.address.as_ref().map(Address::to_string),
            added_at_ms: member.added_at_ms,
            added_by: member.added_by.map(|key| key.to_string()),
        })
        .collect()
}

/// What connecting to one member daemon takes.
pub(crate) struct MemberDial {
    pub address: Address,
    pub key: SecretKey,
    pub domain: String,
    pub offer: Offer,
}

/// Brings the nets up to date with what every daemon reports, connects to the member
/// daemons they list and lets go of the rest, and carries entries a daemon lacks to it.
pub(crate) fn refresh(inner: &Arc<Inner>) {
    let mut to_send: Vec<(String, Vec<String>)> = vec![];
    let (wanted, changed) = {
        let shared = inner.lock();
        let mut nets = inner.nets_lock();
        let before = nets.views();
        // The machine's daemon is the one reached over loopback.
        let machine_net = shared
            .daemons
            .iter()
            .filter(|(url, _)| protocol::member_key(url).is_none())
            .find_map(|(_, daemon)| daemon.device.state.as_ref()?.net.as_ref());
        nets.follow_machine(machine_net);
        for daemon in shared.daemons.values() {
            let Some(reported) = daemon.device.state.as_ref().and_then(|s| s.net.as_ref()) else {
                continue;
            };
            let Ok(id) = reported.id.parse::<Hash>() else {
                continue;
            };
            let entries = reported
                .entries
                .iter()
                .filter_map(|e| e.parse().ok())
                .collect();
            nets.merge(id, entries);
        }
        // Whatever a daemon of a net lacks goes to it.
        let NetsState {
            machine,
            joined,
            carried,
            ..
        } = &mut *nets;
        for (url, daemon) in &shared.daemons {
            let (Some(reported), true) = (
                daemon.device.state.as_ref().and_then(|s| s.net.as_ref()),
                daemon.outgoing.is_some(),
            ) else {
                continue;
            };
            let Some((net, _)) = machine
                .iter()
                .chain(joined.iter())
                .find(|(net, _)| net.id().to_string() == reported.id)
            else {
                continue;
            };
            let has: HashSet<&str> = reported.entries.iter().map(String::as_str).collect();
            let sent = carried.entry(url.clone()).or_default();
            let missing: Vec<(Hash, String)> = net
                .entries()
                .filter(|entry| !sent.contains(&entry.hash()))
                .map(|entry| (entry.hash(), entry.to_string()))
                .filter(|(_, text)| !has.contains(text.as_str()))
                .collect();
            sent.extend(missing.iter().map(|(hash, _)| *hash));
            let missing: Vec<String> = missing.into_iter().map(|(_, text)| text).collect();
            if !missing.is_empty() {
                to_send.push((url.clone(), missing));
            }
        }
        let changed = nets.views() != before;
        (nets.wanted(), changed)
    };
    for (url, entries) in to_send {
        let machine_id = inner
            .lock()
            .daemons
            .get(&url)
            .and_then(|daemon| daemon.device.state.as_ref())
            .map(|state| state.machine.id.clone());
        if let Some(machine_id) = machine_id {
            let inner = inner.clone();
            tokio::spawn(async move {
                let command = Command::AddNetEntries { entries };
                if let Err(error) = crate::request(&inner, &machine_id, command).await {
                    tracing::debug!("couldn't pass entries on: {error}");
                }
            });
        }
    }
    let present: Vec<String> = inner
        .lock()
        .daemons
        .keys()
        .filter(|url| protocol::member_key(url).is_some())
        .cloned()
        .collect();
    for url in present.iter().filter(|url| !wanted.contains_key(*url)) {
        crate::remove_daemon(inner, url);
    }
    for (url, net) in &wanted {
        crate::add_daemon(inner, url, Some(net.clone()));
    }
    if changed {
        let _ = inner.updates.send(Update::NetsChanged);
    }
}

/// Forgets what was sent to a daemon, for when it connects again.
pub(crate) fn reconnected(inner: &Inner, url: &str) {
    inner.nets_lock().carried.remove(url);
}
