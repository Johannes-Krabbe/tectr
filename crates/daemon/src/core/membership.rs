//! The net this daemon is in: its entries and key, letting new devices in, joining a net,
//! and removing members. Connections themselves are in `crate::remote`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use net::client::DialError;
use net::wire::{JoinAnswer, JoinRequest, Refusal};
use net::{Address, Hash, JoinCode, Net, PublicKey, SecretKey, SignedEntry};
use protocol::{CommandError, CommandOutput, NetMember, NetState, StateChange};
use tokio::sync::oneshot;

use super::{Core, internal, invalid, now_ms};

/// Long enough to carry a code to another machine, short enough that one left on a screen
/// stops working soon.
const CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// How long a code keeps working past the expiry it reports, even once a new code has
/// replaced it. A device that scanned it as the clock ran out still gets in.
const CODE_GRACE: Duration = Duration::from_secs(10);

/// Wrong secrets a code survives. The secret is far too long to guess, so this only stops
/// someone from trying forever.
const CODE_ATTEMPTS: u32 = 5;

/// How long a device that brought the right secret waits for its digits to be typed.
pub(crate) const JOIN_WAIT: Duration = CODE_LIFETIME;

/// Devices that may wait at once. More than one means someone else has the code, which the
/// net's clients show, and a few keep a stranger from filling the list for long.
const MAX_WAITING: usize = 3;

/// Longer names are cut, because the name comes from the device that wants in.
const MAX_DEVICE_NAME: usize = 100;

/// Reaching the member that showed a code, when this daemon joins a net.
const JOIN_DIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// The net, with this device's key in it.
pub(crate) struct LocalNet {
    pub(crate) net: Net,
    pub(crate) key: SecretKey,
    /// Why members can't reach this daemon right now.
    pub(crate) problem: Option<String>,
}

impl LocalNet {
    pub(crate) fn state(&self) -> NetState {
        NetState {
            id: self.net.id().to_string(),
            domain: self.net.domain().to_owned(),
            key: self.key.public().to_string(),
            members: self
                .net
                .members()
                .members
                .iter()
                .map(|member| NetMember {
                    key: member.key.to_string(),
                    name: member.name.clone(),
                    address: member.address.as_ref().map(Address::to_string),
                    added_at_ms: member.added_at_ms,
                    added_by: member.added_by.map(|key| key.to_string()),
                })
                .collect(),
            entries: self.net.entries().map(SignedEntry::to_string).collect(),
            problem: self.problem.clone(),
        }
    }

    /// Where this daemon said it listens.
    pub(crate) fn address(&self) -> Option<Address> {
        self.net
            .members()
            .get(&self.key.public())
            .and_then(|member| member.address.clone())
    }
}

/// A code shown to the net, waiting for a device to use it.
pub(super) struct Code {
    secret: String,
    pub(super) expires_at_ms: i64,
    wrong_attempts: u32,
}

impl Code {
    fn open(&self, now: i64) -> bool {
        now <= self.expires_at_ms + CODE_GRACE.as_millis() as i64
    }
}

/// A device that brought the right secret, waiting for someone to type its digits.
struct Waiting {
    id: u64,
    key: PublicKey,
    name: String,
    address: Option<Address>,
    digits: String,
    answer: oneshot::Sender<JoinAnswer>,
}

impl Waiting {
    fn refuse(self, reason: &str) {
        let _ = self.answer.send(refused(reason));
    }
}

/// The codes out and the devices waiting. Its lock is taken before the net's and the
/// core's, so the waiting list a change carries is always the latest.
#[derive(Default)]
pub(crate) struct Joins {
    pub(super) codes: Vec<Code>,
    waiting: Vec<Waiting>,
    next_id: u64,
}

/// What a device that brought the right secret shows, and how it hears the outcome.
pub struct JoinWait {
    pub id: u64,
    pub digits: String,
    /// This daemon's machine.
    pub name: String,
    pub answer: oneshot::Receiver<JoinAnswer>,
}

/// This daemon on its way into a net.
pub(crate) struct OutgoingJoin {
    key: SecretKey,
    pending: net::client::PendingJoin,
}

/// The key file sits beside the database, readable only by this user, so the desktop app
/// and the CLI on this machine prove the same key as the daemon.
pub(crate) fn key_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("net.key")
}

fn write_key(data_dir: &Path, key: Option<&SecretKey>) -> anyhow::Result<()> {
    let path = key_path(data_dir);
    let Some(key) = key else {
        return match std::fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    };
    let temp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    std::io::Write::write_all(&mut file, key.to_hex().as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temp, &path)?;
    Ok(())
}

/// The net kept from before a restart. One whose key went missing is forgotten, since
/// nothing can be done in it without the key.
pub(super) fn load(
    data_dir: &Path,
    store: &mut crate::store::Store,
) -> anyhow::Result<Option<LocalNet>> {
    let Some((id, entries)) = store.net()? else {
        let _ = write_key(data_dir, None);
        return Ok(None);
    };
    let key = std::fs::read_to_string(key_path(data_dir))
        .ok()
        .and_then(|text| SecretKey::from_hex(&text).ok());
    let id: Option<Hash> = id.parse().ok();
    let entries = entries.iter().filter_map(|entry| entry.parse().ok());
    match (key, id.and_then(|id| Net::from_entries(id, entries).ok())) {
        (Some(key), Some(net)) if net.is_member(&key.public()) => Ok(Some(LocalNet {
            net,
            key,
            problem: None,
        })),
        _ => {
            tracing::warn!("forgot a net whose key or entries were damaged");
            store.save_net(None)?;
            let _ = write_key(data_dir, None);
            Ok(None)
        }
    }
}

impl Core {
    pub(crate) fn net_lock(&self) -> std::sync::MutexGuard<'_, Option<LocalNet>> {
        self.net.lock().expect("a panic poisoned the net")
    }

    pub(super) fn joins_lock(&self) -> std::sync::MutexGuard<'_, Joins> {
        self.joins.lock().expect("a panic poisoned the joins")
    }

    /// The net and this device's key in it, as they are now.
    pub(crate) fn net_snapshot(&self) -> Option<(Net, SecretKey)> {
        self.net_lock()
            .as_ref()
            .map(|local| (local.net.clone(), local.key.clone()))
    }

    #[cfg(test)]
    pub fn is_member(&self, key: &PublicKey) -> bool {
        self.net_lock()
            .as_ref()
            .is_some_and(|local| local.net.is_member(key))
    }

    /// Replaces the net, keeps it, and tells clients and the listener.
    fn set_net(&self, local: Option<LocalNet>) -> anyhow::Result<()> {
        let mut net = self.net_lock();
        write_key(&self.data_dir, local.as_ref().map(|local| &local.key))?;
        let entries: Vec<String> = local
            .iter()
            .flat_map(|local| local.net.entries().map(SignedEntry::to_string))
            .collect();
        let id = local.as_ref().map(|local| local.net.id().to_string());
        let state = local.as_ref().map(LocalNet::state);
        let mut inner = self.lock();
        inner
            .store
            .save_net(id.as_deref().map(|id| (id, &entries[..])))?;
        *net = local;
        inner.emit(StateChange::NetChanged { net: state });
        drop(inner);
        drop(net);
        self.net_changed.notify_waiters();
        Ok(())
    }

    /// Keeps the net after its entries changed, and tells clients. A device that was removed
    /// forgets the net, once the other members have heard.
    /// `before` is who the members were, so the ones just removed hear of it: no one else
    /// passes entries to them any more.
    fn net_entries_changed(
        self: &Arc<Self>,
        net: std::sync::MutexGuard<'_, Option<LocalNet>>,
        before: Vec<net::Member>,
    ) {
        let Some(local) = net.as_ref() else {
            return;
        };
        let removed: Vec<net::Member> = before
            .into_iter()
            .filter(|member| !local.net.is_member(&member.key))
            .collect();
        if !removed.is_empty() {
            let (net, key, core) = (local.net.clone(), local.key.clone(), self.clone());
            tokio::spawn(async move {
                crate::remote::sync_with_members(&core, &net, &key, &removed).await;
            });
        }
        if !local.net.is_member(&local.key.public()) {
            let parting = (local.net.clone(), local.key.clone());
            drop(net);
            let core = self.clone();
            tokio::spawn(async move {
                crate::remote::sync_all(&core, &parting.0, &parting.1).await;
            });
            tracing::info!("this device was removed from its net");
            if let Err(error) = self.set_net(None) {
                tracing::error!("couldn't forget the net: {error:#}");
            }
            self.stop_adding_device();
            return;
        }
        let entries: Vec<String> = local.net.entries().map(SignedEntry::to_string).collect();
        let id = local.net.id().to_string();
        let state = local.state();
        let mut inner = self.lock();
        if let Err(error) = inner.store.save_net(Some((&id, &entries))) {
            tracing::error!("couldn't keep the net's entries: {error:#}");
        }
        inner.emit(StateChange::NetChanged { net: Some(state) });
        drop(inner);
        drop(net);
        self.spread();
    }

    /// Takes entries another member or a client brought. Returns whether any were new.
    pub(crate) fn merge_net_entries(self: &Arc<Self>, entries: Vec<SignedEntry>) -> bool {
        let mut net = self.net_lock();
        let Some(local) = net.as_mut() else {
            return false;
        };
        let before = local.net.members().members.clone();
        if local.net.merge(entries).is_empty() {
            return false;
        }
        self.net_entries_changed(net, before);
        true
    }

    /// Takes entries a connecting device or a member daemon brought, but only if `peer` is a
    /// member with them. So a stranger or a removed device can't slip anything in, and a
    /// device that missed being added here brings the entry that added it. Returns whether
    /// `peer` is a member.
    pub(crate) fn admit(self: &Arc<Self>, peer: &PublicKey, entries: Vec<SignedEntry>) -> bool {
        let mut net = self.net_lock();
        let Some(local) = net.as_mut() else {
            return false;
        };
        let mut trial = local.net.clone();
        let added = trial.merge(entries);
        if !trial.is_member(peer) {
            return false;
        }
        if !added.is_empty() {
            let before = local.net.members().members.clone();
            local.net = trial;
            self.net_entries_changed(net, before);
        }
        true
    }

    pub(crate) fn set_net_problem(&self, problem: Option<String>) {
        let mut net = self.net_lock();
        let Some(local) = net.as_mut() else { return };
        if local.problem == problem {
            return;
        }
        if let Some(problem) = &problem {
            tracing::warn!("members can't reach this device: {problem}");
        }
        local.problem = problem;
        let state = local.state();
        self.lock()
            .emit(StateChange::NetChanged { net: Some(state) });
    }

    /// Says this daemon listens at `address` now.
    pub(crate) fn publish_address(self: &Arc<Self>, address: Address) {
        let mut net = self.net_lock();
        let Some(local) = net.as_mut() else { return };
        if local.address().as_ref() == Some(&address) {
            return;
        }
        match local.net.moved(&local.key, address, now_ms()) {
            Ok(_) => self.net_entries_changed(net, vec![]),
            Err(error) => tracing::error!("couldn't publish this device's address: {error}"),
        }
    }

    /// Passes this daemon's entries to every member daemon, in the background. Changes that
    /// come in meanwhile go out in one more round.
    pub(crate) fn spread(self: &Arc<Self>) {
        self.spread_again.store(true, Ordering::SeqCst);
        if self.spreading.swap(true, Ordering::SeqCst) {
            return;
        }
        let core = self.clone();
        tokio::spawn(async move {
            while core.spread_again.swap(false, Ordering::SeqCst) {
                if let Some((net, key)) = core.net_snapshot() {
                    crate::remote::sync_all(&core, &net, &key).await;
                }
            }
            core.spreading.store(false, Ordering::SeqCst);
            // Something asked between the last round and letting go.
            if core.spread_again.load(Ordering::SeqCst) {
                core.spread();
            }
        });
    }

    pub(super) async fn create_net(&self) -> Result<CommandOutput, CommandError> {
        if self.net_lock().is_some() {
            return Err(invalid("this device is already in a net"));
        }
        let status = self.tailnet.status().await.map_err(invalid)?;
        let key = SecretKey::generate();
        let address = Address {
            host: status.host,
            port: self.tailnet_port,
        };
        let name = self.machine().name;
        let net = Net::create(&key, &status.domain, &name, address, now_ms())
            .map_err(|error| invalid(error.to_string()))?;
        if self.net_lock().is_some() {
            return Err(invalid("this device is already in a net"));
        }
        self.set_net(Some(LocalNet {
            net,
            key,
            problem: None,
        }))
        .map_err(internal)?;
        tracing::info!("started a net");
        Ok(CommandOutput::Done)
    }

    /// Whether a code is out, so a join is worth reading at all.
    pub fn adding_open(&self) -> bool {
        let now = now_ms();
        self.joins_lock().codes.iter().any(|code| code.open(now))
    }

    pub(super) fn start_adding_device(&self) -> Result<CommandOutput, CommandError> {
        let (key, address) = {
            let net = self.net_lock();
            let local = net
                .as_ref()
                .ok_or_else(|| invalid("this device isn't in a net"))?;
            if let Some(problem) = &local.problem {
                return Err(invalid(format!(
                    "new devices can't reach this one: {problem}"
                )));
            }
            let address = local
                .address()
                .ok_or_else(|| invalid("this device has no address in the net yet"))?;
            (local.key.public(), address)
        };
        let secret = crate::new_id();
        let now = now_ms();
        let expires_at_ms = now + CODE_LIFETIME.as_millis() as i64;
        let mut joins = self.joins_lock();
        // A new code replaces the ones before it, which keep only their grace from now.
        joins.codes.retain(|code| code.open(now));
        for code in joins.codes.iter_mut() {
            code.expires_at_ms = code.expires_at_ms.min(now);
        }
        joins.codes.push(Code {
            secret: secret.clone(),
            expires_at_ms,
            wrong_attempts: 0,
        });
        drop(joins);
        let code = JoinCode {
            address,
            key,
            secret,
        };
        Ok(CommandOutput::JoinCode {
            code: code.to_string(),
            expires_at_ms,
        })
    }

    pub(super) fn stop_adding_device(&self) -> CommandOutput {
        let mut joins = self.joins_lock();
        joins.codes.clear();
        let waiting = std::mem::take(&mut joins.waiting);
        if !waiting.is_empty() {
            self.emit_waiting(&joins);
        }
        for device in waiting {
            device.refuse("the net stopped adding devices");
        }
        CommandOutput::Done
    }

    /// Lets `key` wait for its digits to be typed if it brought the secret of an open code.
    /// Too many wrong secrets use a code up. The same device asking again takes the place
    /// of its last try.
    pub fn request_join(
        &self,
        key: PublicKey,
        request: &JoinRequest,
    ) -> Result<JoinWait, JoinAnswer> {
        let mut joins = self.joins_lock();
        if joins.codes.is_empty() {
            return Err(JoinAnswer::Refused {
                refusal: Refusal::NotJoining,
            });
        }
        let now = now_ms();
        joins.codes.retain(|code| code.open(now));
        if joins.codes.is_empty() {
            return Err(refused("this code has expired"));
        }
        // Comparing with every code, so timing doesn't tell which one was close.
        let matched = joins.codes.iter().fold(false, |found, code| {
            found | same_secret(&code.secret, &request.secret)
        });
        if !matched {
            for code in joins.codes.iter_mut() {
                code.wrong_attempts += 1;
            }
            joins
                .codes
                .retain(|code| code.wrong_attempts < CODE_ATTEMPTS);
            return Err(refused("this code is wrong"));
        }
        {
            let net = self.net_lock();
            let Some(local) = net.as_ref() else {
                return Err(JoinAnswer::Refused {
                    refusal: Refusal::NotJoining,
                });
            };
            if local.net.members().removed.contains(&key) {
                return Err(refused("this device was removed from the net"));
            }
            if local.net.is_member(&key) {
                return Err(refused("this device is already a member"));
            }
        }
        if let Some(address) = &request.address {
            let valid = !address.host.is_empty()
                && address.host.len() <= 253
                && address
                    .host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
            if !valid {
                return Err(refused("that isn't a device's address"));
            }
        }
        if let Some(at) = joins.waiting.iter().position(|w| w.key == key) {
            joins.waiting.remove(at).refuse("this device asked again");
        }
        if joins.waiting.len() >= MAX_WAITING {
            return Err(refused("too many devices are waiting to join"));
        }
        let name: String = request.name.trim().chars().take(MAX_DEVICE_NAME).collect();
        let digits = new_digits(&joins.waiting);
        let (answer, wait) = oneshot::channel();
        joins.next_id += 1;
        let id = joins.next_id;
        joins.waiting.push(Waiting {
            id,
            key,
            name: if name.is_empty() {
                "Unnamed".to_owned()
            } else {
                name
            },
            address: request.address.clone(),
            digits: digits.clone(),
            answer,
        });
        self.emit_waiting(&joins);
        Ok(JoinWait {
            id,
            digits,
            name: self.machine().name,
            answer: wait,
        })
    }

    /// Takes a device off the waiting list once it stops waiting, if it's still there.
    pub fn stop_waiting(&self, id: u64) {
        let mut joins = self.joins_lock();
        let before = joins.waiting.len();
        joins.waiting.retain(|w| w.id != id);
        if joins.waiting.len() != before {
            self.emit_waiting(&joins);
        }
    }

    /// Adds the waiting device that shows `digits` to the net. `approver` is the member whose
    /// client typed them, or this device for one of its own clients. Adding one uses up
    /// every code and refuses the other devices waiting.
    pub(crate) fn confirm_device(
        self: &Arc<Self>,
        digits: &str,
        approver: Option<PublicKey>,
    ) -> Result<CommandOutput, CommandError> {
        let digits: String = digits.chars().filter(char::is_ascii_digit).collect();
        let mut joins = self.joins_lock();
        let Some(at) = joins.waiting.iter().position(|w| w.digits == digits) else {
            return Err(invalid("no device waiting to join shows those digits"));
        };
        let chosen = joins.waiting.remove(at);
        // It went away a moment ago, and `stop_waiting` hasn't caught up yet.
        if chosen.answer.is_closed() {
            self.emit_waiting(&joins);
            return Err(invalid("that device stopped waiting"));
        }
        joins.codes.clear();
        let others = std::mem::take(&mut joins.waiting);
        self.emit_waiting(&joins);
        drop(joins);
        for other in others {
            other.refuse("the net added another device instead");
        }
        let mut net = self.net_lock();
        let Some(local) = net.as_mut() else {
            chosen.refuse("this device left the net");
            return Err(invalid("this device isn't in a net"));
        };
        let approver = approver.unwrap_or_else(|| local.key.public());
        let added = local.net.add(
            &local.key,
            chosen.key,
            &chosen.name,
            chosen.address.clone(),
            approver,
            now_ms(),
        );
        if let Err(error) = added {
            chosen.refuse(&error.to_string());
            return Err(invalid(error.to_string()));
        }
        let id = local.net.id();
        let entries: Vec<SignedEntry> = local.net.entries().cloned().collect();
        let member = local
            .state()
            .members
            .into_iter()
            .find(|member| member.key == chosen.key.to_string())
            .ok_or_else(|| invalid("the device didn't make it into the net"))?;
        self.net_entries_changed(net, vec![]);
        tracing::info!(name = %chosen.name, "added a device to the net");
        let _ = chosen.answer.send(JoinAnswer::Joined { net: id, entries });
        Ok(CommandOutput::DeviceAdded { member })
    }

    pub(super) fn remove_net_member(
        self: &Arc<Self>,
        key: &str,
    ) -> Result<CommandOutput, CommandError> {
        let key: PublicKey = key
            .parse()
            .map_err(|_| invalid("that isn't a member's key"))?;
        let mut net = self.net_lock();
        let local = net
            .as_mut()
            .ok_or_else(|| invalid("this device isn't in a net"))?;
        let before = local.net.members().members.clone();
        local
            .net
            .remove(&local.key, key, now_ms())
            .map_err(|error| invalid(error.to_string()))?;
        self.net_entries_changed(net, before);
        Ok(CommandOutput::Done)
    }

    pub(super) fn add_net_entries(
        self: &Arc<Self>,
        entries: Vec<String>,
    ) -> Result<CommandOutput, CommandError> {
        if self.net_lock().is_none() {
            return Err(invalid("this device isn't in a net"));
        }
        let entries = entries
            .iter()
            .filter_map(|entry| entry.parse().ok())
            .collect();
        self.merge_net_entries(entries);
        Ok(CommandOutput::Done)
    }

    pub(super) async fn join_net(&self, code: &str) -> Result<CommandOutput, CommandError> {
        if self.net_lock().is_some() {
            return Err(invalid(
                "this device is already in a net. Leave it before joining another",
            ));
        }
        let code = JoinCode::parse(code).ok_or_else(|| invalid("that isn't a join code"))?;
        let status = self.tailnet.status().await.map_err(invalid)?;
        let address = Address {
            host: status.host,
            port: self.tailnet_port,
        };
        let key = SecretKey::generate();
        let name = self.machine().name;
        let pending = tokio::time::timeout(
            JOIN_DIAL_TIMEOUT,
            net::client::start_join(&code, &key, &name, Some(address)),
        )
        .await
        .map_err(|_| invalid("the device didn't answer in time"))?
        .map_err(dial_error)?;
        let output = CommandOutput::Joining {
            digits: pending.digits.clone(),
            name: pending.name.clone(),
        };
        // A join started again replaces the last, which stops waiting.
        *self.joining.lock().expect("a panic poisoned the join") =
            Some(OutgoingJoin { key, pending });
        Ok(output)
    }

    pub(super) async fn finish_joining_net(&self) -> Result<CommandOutput, CommandError> {
        let join = self
            .joining
            .lock()
            .expect("a panic poisoned the join")
            .take()
            .ok_or_else(|| invalid("this device isn't joining a net"))?;
        let cancelled = self.join_cancelled.notified();
        let outcome = tokio::select! {
            outcome = tokio::time::timeout(JOIN_WAIT + Duration::from_secs(60), net::client::finish_join(join.pending)) => outcome,
            () = cancelled => return Err(invalid("stopped joining")),
        };
        let (id, entries) = outcome
            .map_err(|_| invalid("the device didn't answer in time"))?
            .map_err(dial_error)?;
        let net = Net::from_entries(id, entries).map_err(|error| invalid(error.to_string()))?;
        if !net.is_member(&join.key.public()) {
            return Err(invalid("the net didn't add this device"));
        }
        if self.net_lock().is_some() {
            return Err(invalid("this device joined another net meanwhile"));
        }
        self.set_net(Some(LocalNet {
            net,
            key: join.key,
            problem: None,
        }))
        .map_err(internal)?;
        tracing::info!("joined a net");
        Ok(CommandOutput::Done)
    }

    pub(super) fn cancel_joining_net(&self) -> CommandOutput {
        self.joining
            .lock()
            .expect("a panic poisoned the join")
            .take();
        self.join_cancelled.notify_waiters();
        CommandOutput::Done
    }

    fn emit_waiting(&self, joins: &Joins) {
        let requests = joins
            .waiting
            .iter()
            .map(|w| protocol::JoinRequest {
                key: w.key.to_string(),
                name: w.name.clone(),
            })
            .collect();
        self.lock()
            .emit(StateChange::JoinRequestsChanged { requests });
    }
}

fn dial_error(error: DialError) -> CommandError {
    invalid(error.to_string())
}

fn refused(reason: &str) -> JoinAnswer {
    JoinAnswer::Refused {
        refusal: Refusal::Other {
            message: reason.to_owned(),
        },
    }
}

/// Six random digits that no other waiting device shows, so typing them picks one device.
fn new_digits(waiting: &[Waiting]) -> String {
    loop {
        // The last six bytes of a v4 UUID are all random, and come from the OS's generator.
        let bytes = uuid::Uuid::new_v4().into_bytes();
        let random = bytes[10..]
            .iter()
            .fold(0u64, |n, byte| n << 8 | u64::from(*byte));
        let digits = format!("{:06}", random % 1_000_000);
        if !waiting.iter().any(|w| w.digits == digits) {
            return digits;
        }
    }
}

/// Takes as long whichever character differs, so timing doesn't give the secret away.
fn same_secret(expected: &str, given: &str) -> bool {
    expected.len() == given.len()
        && expected
            .bytes()
            .zip(given.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

impl Core {
    /// Starts listening for the net's members, which happens only while in a net.
    pub(crate) fn start_remote(self: &Arc<Self>, loopback: Option<tokio::net::TcpListener>) {
        let task = tokio::spawn(crate::remote::run(self.clone(), loopback));
        *self
            .remote_task
            .lock()
            .expect("a panic poisoned the listener") = Some(task);
    }

    pub(crate) fn data_dir(&self) -> &Path {
        &self.data_dir
    }
}
