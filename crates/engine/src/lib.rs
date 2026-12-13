//! The engine shared by every tectr app. The UI sends it commands and reads
//! state from it, and never touches a socket.
//!
//! The engine is built around a list of daemons. It keeps one connection to each
//! with automatic reconnects, merges what they report, and resumes each open
//! session's events from the last sequence number it saw.
//!
//! A connection is only trusted while its daemon keeps answering. The engine pings on a
//! timer, shows a device that has gone quiet as not responding, and then drops the
//! connection, so a command never sits on a dead one. See [`protocol::liveness`].
//!
//! A daemon's URL says how to reach it: `ws://` for one on this machine, and
//! `net://<key>` for a member of one of this client's nets, which it reaches over the
//! tailnet with mutual TLS. Both carry the same protocol. See [`nets`].
//!
//! Not here yet: the disk cache of last known state, per-frame batching of
//! updates (the desktop app does its own for now), and the `suspend()`/`resume()`
//! calls for iOS.

mod client_store;
pub mod nets;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use client_store::{ClientStore, machine_key_path, this_machine_name};
use futures_util::{SinkExt, StreamExt};
use net::client::DialError;
use net::wire::Refusal;
use net::{JoinCode, Net, PublicKey, SecretKey};
pub use nets::{NetView, Nets};
use protocol::frame::{self, Kind};
pub use protocol::liveness::Liveness;
use protocol::liveness::SleepWatch;
use protocol::{
    Approval, ClientMessage, Command, CommandError, CommandOutput, DaemonState,
    MIN_PROTOCOL_VERSION, Machine, MachineId, PROTOCOL_VERSION, ServerMessage, SessionEvent,
    SessionRef, StateChange, TerminalColors, TerminalId,
};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const MIN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
const UPDATE_BUFFER: usize = 4096;
/// How long one attempt to connect may take. An attempt at a device that's away resends
/// at growing gaps, so a fresh one finds a device that just came back sooner.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Reaching the daemon that showed a join code.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// Past the 5 minutes the daemon waits for the digits, in case its answer is slow.
const JOIN_WAIT_TIMEOUT: Duration = Duration::from_secs(6 * 60);

/// What the engine knows about one daemon. The state stays after a disconnect,
/// so a UI can still show it along with when the machine was last seen.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Device {
    pub url: String,
    /// The ID of the net it's in, if it's in one.
    pub net: Option<String>,
    pub connection: Connection,
    pub state: Option<DaemonState>,
    /// Milliseconds since the Unix epoch.
    pub last_seen_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Connection {
    /// The first attempt hasn't finished yet.
    Connecting,
    Online {
        /// It hasn't answered for a while. Commands still go out, and either it answers
        /// or the connection drops and they fail.
        stalled: bool,
    },
    Offline {
        reason: String,
    },
    /// Its machine is asleep: it refused this client during one of the brief wakes a sleeping
    /// Mac has, and nothing has answered since.
    Asleep,
    /// Its name doesn't resolve, so this device is on another tailnet than the net's, or on
    /// none. It's tried again when the network changes.
    NotOnTailnet {
        /// The net's tailnet, like `tail1234.ts.net`.
        tailnet: String,
    },
    /// The daemon and this client have no protocol version in common.
    Incompatible {
        daemon_min: u32,
        daemon_max: u32,
    },
}

impl Connection {
    /// Whether commands can be sent, which a stalled connection still takes.
    pub fn is_online(&self) -> bool {
        matches!(self, Connection::Online { .. })
    }
}

/// Tells a UI what to redraw. Read the new values with [`Engine::devices`] and
/// [`Engine::events_after`].
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    DeviceChanged {
        url: String,
    },
    SessionEvent {
        session: SessionRef,
        seq: u64,
    },
    /// The session's history has all arrived. See [`Engine::is_replayed`].
    SessionReplayed {
        session: SessionRef,
    },
    /// The nets or their members changed. Read them with [`Engine::nets`].
    NetsChanged,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// With the device's name, or its ID if it has never connected.
    #[error("{0} is offline")]
    Offline(String),
    /// The connection dropped before the answer came. The command may or may
    /// not have run, so the engine doesn't retry it.
    #[error("the connection dropped before the device answered")]
    Disconnected,
    #[error("{}", .0.message)]
    Command(CommandError),
    #[error("{0}")]
    Join(String),
}

/// Gets a terminal's frames: [`Kind::Output`] or [`Kind::Reset`] with its payload, which is
/// also what to acknowledge once drawn. It's called on the connection's task, so it should
/// hand the frame on rather than draw it.
pub type TerminalSink = Arc<dyn Fn(Kind, Vec<u8>) + Send + Sync>;

/// A terminal the UI shows, attached again after every reconnect.
struct AttachedTerminal {
    cols: u16,
    rows: u16,
    colors: Option<TerminalColors>,
    sink: TerminalSink,
}

enum Outgoing {
    Message(ClientMessage),
    Frame(Vec<u8>),
    /// Asks the daemon's websocket for a pong, which shows it's still there.
    Ping,
}

/// A byte stream a websocket can run over: TCP, or TLS over TCP.
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

struct DaemonEntry {
    device: Device,
    outgoing: Option<mpsc::UnboundedSender<Outgoing>>,
    waiting: HashMap<u64, oneshot::Sender<Result<CommandOutput, CommandError>>>,
}

struct Shared {
    daemons: BTreeMap<String, DaemonEntry>,
    /// Sessions the UI is following.
    open: HashMap<SessionRef, OpenSession>,
    terminals: HashMap<(MachineId, TerminalId), AttachedTerminal>,
}

#[derive(Default)]
struct OpenSession {
    /// Every event so far, in order.
    events: Vec<SessionEvent>,
    /// Whether the history it had when opened has all arrived. It stays set across
    /// reconnects, which only bring what was missed.
    replayed: bool,
}

impl Shared {
    fn outgoing(&self, machine_id: &MachineId) -> Option<&mpsc::UnboundedSender<Outgoing>> {
        self.daemons
            .values()
            .find(|daemon| {
                daemon.device.state.as_ref().map(|state| &state.machine.id) == Some(machine_id)
            })?
            .outgoing
            .as_ref()
    }

    /// What to call a machine in an error: its device's name, or its ID if it has never
    /// connected.
    fn name_of(&self, machine_id: &MachineId) -> String {
        self.daemons
            .values()
            .filter_map(|daemon| daemon.device.state.as_ref())
            .find(|state| &state.machine.id == machine_id)
            .map_or_else(
                || machine_id.to_string(),
                |state| state.machine.name.clone(),
            )
    }
}

struct Inner {
    shared: Mutex<Shared>,
    updates: broadcast::Sender<Update>,
    next_request: AtomicU64,
    client_name: String,
    /// Taken after `shared`, never before.
    nets: Mutex<nets::NetsState>,
    liveness: Liveness,
    /// Wakes every connection that's waiting to try again.
    retry: Notify,
    /// Each daemon's connection task, by URL.
    tasks: Mutex<HashMap<String, JoinHandle<()>>>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared
            .lock()
            .expect("a panic poisoned the engine state")
    }

    fn nets_lock(&self) -> MutexGuard<'_, nets::NetsState> {
        self.nets.lock().expect("a panic poisoned the nets")
    }

    fn tasks_lock(&self) -> MutexGuard<'_, HashMap<String, JoinHandle<()>>> {
        self.tasks.lock().expect("a panic poisoned the task list")
    }

    fn device_changed(&self, url: &str) {
        let _ = self.updates.send(Update::DeviceChanged {
            url: url.to_owned(),
        });
    }
}

/// Must be created inside a Tokio runtime. Dropping it closes all connections.
pub struct Engine {
    inner: Arc<Inner>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        for (_, task) in self.inner.tasks_lock().drain() {
            task.abort();
        }
    }
}

impl Engine {
    /// An engine for daemons on this machine only.
    pub fn new(client_name: impl Into<String>) -> Self {
        Self::with_nets(client_name, Nets::default())
    }

    /// An engine that also reaches the members of its nets on other machines.
    pub fn with_nets(client_name: impl Into<String>, nets: Nets) -> Self {
        let engine = Self::build(client_name.into(), nets::NetsState::new(nets));
        // The nets this client joined itself are known now. Its machine's net comes once its
        // daemon connects.
        if !engine.inner.nets_lock().views().is_empty() {
            nets::refresh(&engine.inner);
        }
        engine
    }

    fn build(client_name: String, nets: nets::NetsState) -> Self {
        let (updates, _) = broadcast::channel(UPDATE_BUFFER);
        Self {
            inner: Arc::new(Inner {
                shared: Mutex::new(Shared {
                    daemons: BTreeMap::new(),
                    open: HashMap::new(),
                    terminals: HashMap::new(),
                }),
                updates,
                next_request: AtomicU64::new(1),
                client_name,
                nets: Mutex::new(nets),
                liveness: Liveness::default(),
                retry: Notify::new(),
                tasks: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Changes how soon a quiet connection is given up on, which tests shorten. It only
    /// works before the first daemon is added.
    pub fn with_liveness(mut self, liveness: Liveness) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("liveness is set before any daemon is added")
            .liveness = liveness;
        self
    }

    /// Tries every device that isn't connected again now, instead of after its wait. An
    /// attempt already under way starts over, because one at a device that was away
    /// resends at growing gaps and a fresh one gets through sooner. So this is for when
    /// someone asks or comes back, not for calling in a loop.
    pub fn reconnect(&self) {
        self.inner.retry.notify_waiters();
    }

    /// Adds a daemon and starts connecting to it. Adding one twice does nothing.
    pub fn add_daemon(&self, url: &str) {
        add_daemon(&self.inner, url, None);
    }

    /// Disconnects from a daemon and forgets everything it reported.
    pub fn remove_daemon(&self, url: &str) {
        remove_daemon(&self.inner, url);
    }

    /// The nets this client is in, its machine's first.
    pub fn nets(&self) -> Vec<NetView> {
        self.inner.nets_lock().views()
    }

    /// Asks the member daemon that showed `code` to let this client into its net, with a
    /// key of its own. `name` is what the net lists it as. The answer is digits to show,
    /// which someone in the net types before [`Engine::finish_join`] returns. A client on a
    /// machine with a daemon joins through the daemon instead, with [`Command::JoinNet`].
    pub async fn join(&self, code: &str, name: &str) -> Result<PendingJoin, EngineError> {
        let code = JoinCode::parse(code)
            .ok_or_else(|| EngineError::Join("that isn't a join code".to_owned()))?;
        let key = SecretKey::generate();
        let pending = tokio::time::timeout(
            JOIN_TIMEOUT,
            net::client::start_join(&code, &key, name, None),
        )
        .await
        .map_err(|_| EngineError::Join("the device didn't answer in time".to_owned()))?
        .map_err(|error| EngineError::Join(error.to_string()))?;
        Ok(PendingJoin {
            digits: pending.digits.clone(),
            name: pending.name.clone(),
            key,
            pending,
        })
    }

    /// Waits for someone in the net to type the join's digits, then keeps the net and
    /// connects to its daemons. Returns the net's ID.
    pub async fn finish_join(&self, join: PendingJoin) -> Result<String, EngineError> {
        let failed = |message: String| EngineError::Join(message);
        let (id, entries) =
            tokio::time::timeout(JOIN_WAIT_TIMEOUT, net::client::finish_join(join.pending))
                .await
                .map_err(|_| failed("the device didn't answer in time".to_owned()))?
                .map_err(|error| failed(error.to_string()))?;
        let net = Net::from_entries(id, entries).map_err(|error| failed(error.to_string()))?;
        if !net.is_member(&join.key.public()) {
            return Err(failed("the net didn't add this device".to_owned()));
        }
        self.inner.nets_lock().add_joined(net, join.key);
        nets::refresh(&self.inner);
        let _ = self.inner.updates.send(Update::NetsChanged);
        Ok(id.to_string())
    }

    /// A daemon of the net that's online, to ask for a join code or remove a member.
    pub fn online_member(&self, net: &str) -> Option<MachineId> {
        self.online_members(net)
            .into_iter()
            .next()
            .map(|(id, _)| id)
    }

    /// The net's daemons that are online, with each one's key.
    fn online_members(&self, net: &str) -> Vec<(MachineId, String)> {
        self.inner
            .lock()
            .daemons
            .values()
            .filter(|daemon| daemon.outgoing.is_some())
            .filter_map(|daemon| daemon.device.state.as_ref())
            .filter_map(|state| {
                let reported = state.net.as_ref().filter(|n| n.id == net)?;
                Some((state.machine.id.clone(), reported.key.clone()))
            })
            .collect()
    }

    /// Removes a member from the net, through any of its daemons that's online, the member
    /// itself last.
    pub async fn remove_member(&self, net: &str, key: &str) -> Result<(), EngineError> {
        let mut daemons = self.online_members(net);
        daemons.sort_by_key(|(_, daemon)| daemon == key);
        let (machine, daemon) = daemons
            .into_iter()
            .next()
            .ok_or_else(|| EngineError::Offline("every device in the net".to_owned()))?;
        let command = Command::RemoveNetMember {
            key: key.to_owned(),
        };
        match self.request(&machine, command).await {
            // A daemon that removed itself has nothing left to answer this client with.
            Err(EngineError::Disconnected) if daemon == key => Ok(()),
            result => result.map(|_| ()),
        }
    }

    /// Leaves a net this client joined itself: removes it from the net if any daemon of it
    /// is online, and forgets it either way.
    pub async fn leave_net(&self, net: &str) {
        let key = self
            .nets()
            .into_iter()
            .find(|view| view.id == net && !view.machine)
            .map(|view| view.key);
        if let Some(key) = key
            && let Err(error) = self.remove_member(net, &key).await
        {
            tracing::debug!("left the net without telling it: {error}");
        }
        self.inner.nets_lock().forget(net);
        nets::refresh(&self.inner);
        let _ = self.inner.updates.send(Update::NetsChanged);
    }

    /// All daemons, each with its part of the device and workspace tree.
    pub fn devices(&self) -> Vec<Device> {
        self.inner
            .lock()
            .daemons
            .values()
            .map(|d| d.device.clone())
            .collect()
    }

    /// Every pending request across all daemons.
    pub fn approvals(&self) -> Vec<(MachineId, Approval)> {
        self.inner
            .lock()
            .daemons
            .values()
            .filter_map(|daemon| daemon.device.state.as_ref())
            .flat_map(|state| {
                state
                    .approvals
                    .iter()
                    .map(|approval| (state.machine.id.clone(), approval.clone()))
            })
            .collect()
    }

    /// Subscribe before reading state, so that no change falls between the two.
    /// A receiver that lags has only missed wake-ups: the state is still here.
    pub fn updates(&self) -> broadcast::Receiver<Update> {
        self.inner.updates.subscribe()
    }

    /// Waits until every daemon has either connected or failed its first attempt.
    pub async fn wait_until_settled(&self) {
        let mut updates = self.updates();
        loop {
            let settled = self
                .inner
                .lock()
                .daemons
                .values()
                .all(|daemon| daemon.device.connection != Connection::Connecting);
            if settled {
                return;
            }
            if let Err(broadcast::error::RecvError::Closed) = updates.recv().await {
                return;
            }
        }
    }

    /// Runs a command on a machine. It fails right away if the machine is offline, and
    /// with [`EngineError::Disconnected`] if the connection drops before the answer.
    pub async fn request(
        &self,
        machine_id: &MachineId,
        command: Command,
    ) -> Result<CommandOutput, EngineError> {
        request(&self.inner, machine_id, command).await
    }

    /// Starts following a session. Its events stay available, and survive
    /// reconnects, until [`Engine::close_session`].
    pub fn open_session(&self, session: &SessionRef) {
        let mut shared = self.inner.lock();
        if shared.open.contains_key(session) {
            return;
        }
        shared.open.insert(session.clone(), OpenSession::default());
        for daemon in shared.daemons.values() {
            let on_this_daemon = daemon.device.state.as_ref().map(|state| &state.machine.id)
                == Some(&session.machine_id);
            if let (true, Some(outgoing)) = (on_this_daemon, &daemon.outgoing) {
                let _ = outgoing.send(Outgoing::Message(ClientMessage::Subscribe {
                    session_id: session.session_id.clone(),
                    after_seq: 0,
                }));
            }
        }
    }

    pub fn close_session(&self, session: &SessionRef) {
        let mut shared = self.inner.lock();
        shared.open.remove(session);
        for daemon in shared.daemons.values() {
            let on_this_daemon = daemon.device.state.as_ref().map(|state| &state.machine.id)
                == Some(&session.machine_id);
            if let (true, Some(outgoing)) = (on_this_daemon, &daemon.outgoing) {
                let _ = outgoing.send(Outgoing::Message(ClientMessage::Unsubscribe {
                    session_id: session.session_id.clone(),
                }));
            }
        }
    }

    /// Starts showing a terminal at this size. Its frames go to `sink` until it's detached,
    /// across reconnects, each of which starts with a reset.
    pub fn attach_terminal(
        &self,
        machine_id: &MachineId,
        terminal_id: &TerminalId,
        (cols, rows): (u16, u16),
        colors: Option<TerminalColors>,
        sink: TerminalSink,
    ) {
        let mut shared = self.inner.lock();
        if let Some(outgoing) = shared.outgoing(machine_id) {
            let _ = outgoing.send(Outgoing::Message(ClientMessage::AttachTerminal {
                terminal_id: terminal_id.clone(),
                cols,
                rows,
                colors: colors.clone(),
            }));
        }
        shared.terminals.insert(
            (machine_id.clone(), terminal_id.clone()),
            AttachedTerminal {
                cols,
                rows,
                colors,
                sink,
            },
        );
    }

    pub fn detach_terminal(&self, machine_id: &MachineId, terminal_id: &TerminalId) {
        let mut shared = self.inner.lock();
        let key = (machine_id.clone(), terminal_id.clone());
        if shared.terminals.remove(&key).is_some()
            && let Some(outgoing) = shared.outgoing(machine_id)
        {
            let _ = outgoing.send(Outgoing::Message(ClientMessage::DetachTerminal {
                terminal_id: terminal_id.clone(),
            }));
        }
    }

    /// The terminal is shown at a new size. The daemon resets every client showing it.
    pub fn resize_terminal(
        &self,
        machine_id: &MachineId,
        terminal_id: &TerminalId,
        (cols, rows): (u16, u16),
    ) {
        let mut shared = self.inner.lock();
        let key = (machine_id.clone(), terminal_id.clone());
        let Some(attached) = shared.terminals.get_mut(&key) else {
            return;
        };
        attached.cols = cols;
        attached.rows = rows;
        if let Some(outgoing) = shared.outgoing(machine_id) {
            let _ = outgoing.send(Outgoing::Message(ClientMessage::ResizeTerminal {
                terminal_id: terminal_id.clone(),
                cols,
                rows,
            }));
        }
    }

    /// What was typed or pasted. It fails right away if the machine is offline, because
    /// keys typed into a terminal that isn't there shouldn't arrive later.
    pub fn terminal_input(
        &self,
        machine_id: &MachineId,
        terminal_id: &TerminalId,
        data: &[u8],
    ) -> Result<(), EngineError> {
        let shared = self.inner.lock();
        let outgoing = shared
            .outgoing(machine_id)
            .ok_or_else(|| EngineError::Offline(shared.name_of(machine_id)))?;
        let frame = frame::encode(Kind::Input, terminal_id, data);
        outgoing
            .send(Outgoing::Frame(frame))
            .map_err(|_| EngineError::Disconnected)
    }

    /// How many payload bytes of a terminal's frames have been drawn.
    pub fn terminal_ack(&self, machine_id: &MachineId, terminal_id: &TerminalId, bytes: u32) {
        let shared = self.inner.lock();
        if let Some(outgoing) = shared.outgoing(machine_id) {
            let frame = frame::encode(Kind::Ack, terminal_id, &frame::ack_payload(bytes));
            let _ = outgoing.send(Outgoing::Frame(frame));
        }
    }

    /// The open session's events after `after_seq`, in order.
    pub fn events_after(&self, session: &SessionRef, after_seq: u64) -> Vec<SessionEvent> {
        let shared = self.inner.lock();
        let Some(open) = shared.open.get(session) else {
            return vec![];
        };
        let start = open.events.partition_point(|event| event.seq <= after_seq);
        open.events[start..].to_vec()
    }

    /// Whether the open session's history has all arrived, so a UI can show it in one
    /// piece instead of growing as it's replayed.
    pub fn is_replayed(&self, session: &SessionRef) -> bool {
        self.inner
            .lock()
            .open
            .get(session)
            .is_some_and(|open| open.replayed)
    }
}

/// See [`Engine::request`].
async fn request(
    inner: &Inner,
    machine_id: &MachineId,
    command: Command,
) -> Result<CommandOutput, EngineError> {
    let id = inner.next_request.fetch_add(1, Ordering::Relaxed);
    let answer = {
        let mut shared = inner.lock();
        let reachable = shared.daemons.values_mut().find(|daemon| {
            daemon.outgoing.is_some()
                && daemon.device.state.as_ref().map(|state| &state.machine.id) == Some(machine_id)
        });
        let Some(daemon) = reachable else {
            return Err(EngineError::Offline(shared.name_of(machine_id)));
        };
        let (answer_tx, answer_rx) = oneshot::channel();
        daemon.waiting.insert(id, answer_tx);
        if let Some(outgoing) = &daemon.outgoing {
            let _ = outgoing.send(Outgoing::Message(ClientMessage::Request { id, command }));
        }
        answer_rx
    };
    answer
        .await
        .map_err(|_| EngineError::Disconnected)?
        .map_err(EngineError::Command)
}

/// Why a connection ended, or never started.
enum Lost {
    /// What to show until the next attempt.
    Because(String),
    /// Nothing answered, which says nothing new about a device known to be asleep.
    Unreachable(String),
    /// The daemon refused because its machine is asleep.
    Asleep,
    /// The daemon's name doesn't resolve on the network this device is on.
    NotOnTailnet(String),
    /// Asked to try again in the middle of an attempt. What's shown stays as it is, and
    /// the next attempt starts straight away.
    Retry,
}

impl From<String> for Lost {
    fn from(reason: String) -> Self {
        Lost::Because(reason)
    }
}

impl From<&str> for Lost {
    fn from(reason: &str) -> Self {
        Lost::Because(reason.to_owned())
    }
}

/// What a refusal or a failed dial means for what's shown.
fn lost(error: DialError, tailnet: &str) -> Lost {
    match error {
        DialError::NoSuchHost(_) => Lost::NotOnTailnet(tailnet.to_owned()),
        DialError::Unreachable(reason) => Lost::Unreachable(reason),
        DialError::Refused(Refusal::Asleep) => Lost::Asleep,
        DialError::Refused(refusal) => Lost::Because(refusal.to_string()),
        DialError::Failed(reason) => Lost::Because(reason),
    }
}

/// Adds a daemon, with the net it's in if it's a member of one, and starts connecting.
fn add_daemon(inner: &Arc<Inner>, url: &str, net: Option<String>) {
    let mut shared = inner.lock();
    if shared.daemons.contains_key(url) {
        return;
    }
    shared.daemons.insert(
        url.to_owned(),
        DaemonEntry {
            device: Device {
                url: url.to_owned(),
                net,
                connection: Connection::Connecting,
                state: None,
                last_seen_ms: None,
            },
            outgoing: None,
            waiting: HashMap::new(),
        },
    );
    drop(shared);
    let task = tokio::spawn(maintain_connection(inner.clone(), url.to_owned()));
    inner.tasks_lock().insert(url.to_owned(), task);
    inner.device_changed(url);
}

fn remove_daemon(inner: &Inner, url: &str) {
    if let Some(task) = inner.tasks_lock().remove(url) {
        task.abort();
    }
    // Dropping its waiting requests fails them with `Disconnected`.
    inner.lock().daemons.remove(url);
    inner.device_changed(url);
}

/// Keeps one daemon connected for as long as the engine lives.
async fn maintain_connection(inner: Arc<Inner>, url: String) {
    let inner = &inner;
    let mut backoff = MIN_BACKOFF;
    loop {
        let mut was_online = false;
        let outcome = connect_and_run(inner, &url, &mut was_online).await;
        if was_online {
            backoff = MIN_BACKOFF;
        }
        let retry_now = matches!(outcome, Err(Lost::Retry));
        {
            let mut shared = inner.lock();
            let Some(daemon) = shared.daemons.get_mut(&url) else {
                return;
            };
            daemon.outgoing = None;
            // Dropping these fails each waiting request with `Disconnected`.
            daemon.waiting.clear();
            if was_online {
                daemon.device.last_seen_ms = Some(now_ms());
            }
            if let Some(shown) = shown_after(&daemon.device.connection, outcome) {
                daemon.device.connection = shown;
            }
        }
        inner.device_changed(&url);
        if retry_now {
            backoff = MIN_BACKOFF;
            continue;
        }
        tokio::select! {
            () = tokio::time::sleep(backoff) => backoff = (backoff * 2).min(MAX_BACKOFF),
            () = inner.retry.notified() => backoff = MIN_BACKOFF,
        }
    }
}

/// What to show once a connection or an attempt has ended, or `None` to keep what's shown.
fn shown_after(shown: &Connection, outcome: Result<Connection, Lost>) -> Option<Connection> {
    match outcome {
        Ok(state) => Some(state),
        // Between its brief wakes, a sleeping machine doesn't answer at all, and showing that
        // as offline would flicker between the two.
        Err(Lost::Unreachable(_)) if *shown == Connection::Asleep => None,
        Err(Lost::Because(reason) | Lost::Unreachable(reason)) => {
            Some(Connection::Offline { reason })
        }
        Err(Lost::Asleep) => Some(Connection::Asleep),
        Err(Lost::NotOnTailnet(tailnet)) => Some(Connection::NotOnTailnet { tailnet }),
        Err(Lost::Retry) => None,
    }
}

type Socket = WebSocketStream<Box<dyn Io>>;

/// Opens the websocket the URL describes. For a member daemon that's after the TLS
/// handshake and the swap of entries.
async fn open(inner: &Arc<Inner>, url: &str) -> Result<Socket, Lost> {
    if let Some(key) = protocol::member_key(url) {
        let daemon: PublicKey = key
            .parse()
            .map_err(|_| format!("{url} has a damaged key"))?;
        let dial = inner
            .nets_lock()
            .member(&daemon)
            .ok_or("this device isn't in that daemon's net")?;
        let (stream, entries) =
            net::client::open_member(&dial.address, &dial.key, daemon, &dial.offer)
                .await
                .map_err(|error| lost(error, &dial.domain))?;
        if inner.nets_lock().merge(dial.offer.net, entries) {
            nets::refresh(inner);
        }
        let stream: Box<dyn Io> = Box::new(stream);
        // The stream is already the daemon's, so the address only fills in the handshake.
        let (socket, _) = tokio_tungstenite::client_async("ws://tectr", stream)
            .await
            .map_err(|error| error.to_string())?;
        return Ok(socket);
    }
    let request = url
        .into_client_request()
        .map_err(|error| error.to_string())?;
    let host = request
        .uri()
        .host()
        .ok_or_else(|| format!("{url} has no host"))?
        .to_owned();
    let port = request.uri().port_u16().unwrap_or(80);
    let tcp = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|error| error.to_string())?;
    // Streaming text goes out a token at a time, which shouldn't wait to fill a packet.
    let _ = tcp.set_nodelay(true);
    let stream: Box<dyn Io> = Box::new(tcp);
    let (socket, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .map_err(|error| error.to_string())?;
    Ok(socket)
}

/// A join that waits for someone in the net to type `digits`. Dropping it stops waiting, and
/// the daemon takes the device off its list.
#[derive(Debug)]
pub struct PendingJoin {
    pub digits: String,
    /// The machine of the daemon it asked.
    pub name: String,
    key: SecretKey,
    pending: net::client::PendingJoin,
}

enum Handshake {
    Ready(Box<Socket>),
    /// The daemon answered, and this client can't talk to it.
    Refused(Connection),
}

/// Connects and agrees on a protocol version.
async fn handshake(inner: &Arc<Inner>, url: &str) -> Result<Handshake, Lost> {
    let mut socket = open(inner, url).await?;
    send(
        &mut socket,
        Outgoing::Message(ClientMessage::Hello {
            min_version: MIN_PROTOCOL_VERSION,
            max_version: PROTOCOL_VERSION,
            client: inner.client_name.clone(),
        }),
    )
    .await?;

    let welcome = loop {
        match next_message(&mut socket).await? {
            Incoming::Message(message) => break *message,
            Incoming::Frame(_) | Incoming::Alive => {}
        }
    };
    let refused = |daemon_min, daemon_max| {
        Handshake::Refused(Connection::Incompatible {
            daemon_min,
            daemon_max,
        })
    };
    match welcome {
        ServerMessage::Welcome { version, .. }
            if (MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&version) =>
        {
            Ok(Handshake::Ready(Box::new(socket)))
        }
        ServerMessage::Welcome { version, .. } => Ok(refused(version, version)),
        ServerMessage::VersionRejected {
            min_version,
            max_version,
        } => Ok(refused(min_version, max_version)),
        other => Err(format!("expected a welcome, got {other:?}").into()),
    }
}

/// Runs one connection until it ends. Returns what to show from then on, and sets
/// `online` once the daemon's state has arrived.
async fn connect_and_run(
    inner: &Arc<Inner>,
    url: &str,
    online: &mut bool,
) -> Result<Connection, Lost> {
    let remote = protocol::member_key(url).is_some();
    let attempt = tokio::time::timeout(CONNECT_TIMEOUT, handshake(inner, url));
    let mut socket = tokio::select! {
        result = attempt => {
            match result.map_err(|_| Lost::Unreachable("the device didn't answer in time".to_owned()))?? {
                Handshake::Ready(socket) => *socket,
                Handshake::Refused(state) => return Ok(state),
            }
        }
        () = inner.retry.notified() => return Err(Lost::Retry),
    };

    let liveness = inner.liveness;
    let quiet = || "the device stopped answering".to_owned();
    let mut ping =
        tokio::time::interval_at(Instant::now() + liveness.ping_every, liveness.ping_every);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut heard = Instant::now();
    let mut stalled = false;
    let mut sleep = SleepWatch::start();
    let (outgoing, mut to_send) = mpsc::unbounded_channel();
    loop {
        let deadline = heard + liveness.silence_limit;
        tokio::select! {
            message = next_message(&mut socket) => {
                let message = message?;
                heard = Instant::now();
                if stalled {
                    stalled = false;
                    set_stalled(inner, url, false);
                }
                match message {
                    Incoming::Message(message) => handle_message(inner, url, *message, &outgoing, online),
                    Incoming::Frame(data) => handle_frame(inner, url, data),
                    Incoming::Alive => {}
                }
            }
            // A daemon that stopped reading would hold a send up for good, and the limit
            // with it, so the limit covers sends too.
            Some(message) = to_send.recv() => {
                tokio::time::timeout_at(deadline, send(&mut socket, message))
                    .await
                    .map_err(|_| quiet())??;
            }
            _ = ping.tick() => {
                // Timers stood still while this machine slept, but a daemon on another
                // machine counted the silence and has let go of this connection. One on
                // this machine slept too, and its connection is as it was.
                if remote && sleep.slept() >= liveness.daemon_limit() {
                    return Err("this machine was asleep".to_owned().into());
                }
                if !stalled && heard.elapsed() >= liveness.stalled_after {
                    stalled = true;
                    set_stalled(inner, url, true);
                }
                tokio::time::timeout_at(deadline, send(&mut socket, Outgoing::Ping))
                    .await
                    .map_err(|_| quiet())??;
            }
            () = tokio::time::sleep_until(deadline) => return Err(quiet().into()),
        }
    }
}

/// Shows an online device as not responding, or as responding again.
fn set_stalled(inner: &Inner, url: &str, stalled: bool) {
    {
        let mut shared = inner.lock();
        let Some(daemon) = shared.daemons.get_mut(url) else {
            return;
        };
        let Connection::Online { stalled: shown } = &mut daemon.device.connection else {
            return;
        };
        if *shown == stalled {
            return;
        }
        *shown = stalled;
    }
    inner.device_changed(url);
}

/// Hands a terminal's frame to whoever shows it, outside the lock.
fn handle_frame(inner: &Inner, url: &str, data: Vec<u8>) {
    let Some(frame) = frame::decode(&data) else {
        return;
    };
    if !matches!(frame.kind, Kind::Output | Kind::Reset) {
        return;
    }
    let sink = {
        let shared = inner.lock();
        let Some(machine_id) = shared
            .daemons
            .get(url)
            .and_then(|daemon| daemon.device.state.as_ref())
            .map(|state| state.machine.id.clone())
        else {
            return;
        };
        let key = (machine_id, TerminalId::from(frame.terminal_id));
        let Some(attached) = shared.terminals.get(&key) else {
            return; // Detached while this was on its way.
        };
        attached.sink.clone()
    };
    sink(frame.kind, frame.payload.to_vec());
}

fn handle_message(
    inner: &Arc<Inner>,
    url: &str,
    message: ServerMessage,
    outgoing: &mpsc::UnboundedSender<Outgoing>,
    online: &mut bool,
) {
    match message {
        ServerMessage::Snapshot { state } => {
            {
                let mut shared = inner.lock();
                let Shared {
                    daemons,
                    open,
                    terminals,
                } = &mut *shared;
                let Some(daemon) = daemons.get_mut(url) else {
                    return;
                };
                // The daemon also sends a snapshot when this client falls
                // behind. Only the first one on a connection means "online".
                if !*online {
                    resubscribe(open, terminals, &state.machine, outgoing);
                    daemon.outgoing = Some(outgoing.clone());
                    daemon.device.connection = Connection::Online { stalled: false };
                    *online = true;
                }
                daemon.device.net = state.net.as_ref().map(|net| net.id.clone());
                daemon.device.state = Some(state);
            }
            nets::reconnected(inner, url);
            nets::refresh(inner);
            inner.device_changed(url);
        }
        ServerMessage::StateChanged { change } => {
            {
                let mut shared = inner.lock();
                let Some(daemon) = shared.daemons.get_mut(url) else {
                    return;
                };
                if let Some(state) = &mut daemon.device.state {
                    state.apply(&change);
                    daemon.device.net = state.net.as_ref().map(|net| net.id.clone());
                }
            }
            if let StateChange::NetChanged { .. } = change {
                nets::refresh(inner);
            }
            inner.device_changed(url);
        }
        ServerMessage::SessionEvent { event } => {
            let mut shared = inner.lock();
            let Some(OpenSession { events, .. }) = shared.open.get_mut(&event.session) else {
                return; // Closed while this event was on its way.
            };
            // Only the next event in order counts. Anything else is a stale
            // copy, such as one still on its way when a session was closed and
            // quickly reopened. Keeping it would make the replay look old.
            let next_seq = events.last().map_or(1, |last| last.seq + 1);
            if event.seq != next_seq {
                tracing::debug!(seq = event.seq, next_seq, "ignoring an out-of-order event");
                return;
            }
            let update = Update::SessionEvent {
                session: event.session.clone(),
                seq: event.seq,
            };
            events.push(event);
            drop(shared);
            let _ = inner.updates.send(update);
        }
        ServerMessage::SessionReplayed { session_id, seq } => {
            let mut shared = inner.lock();
            let Some(machine_id) = shared
                .daemons
                .get(url)
                .and_then(|daemon| daemon.device.state.as_ref())
                .map(|state| state.machine.id.clone())
            else {
                return;
            };
            let session = SessionRef {
                machine_id,
                session_id,
            };
            let Some(open) = shared.open.get_mut(&session) else {
                return;
            };
            let last_seq = open.events.last().map_or(0, |event| event.seq);
            if open.replayed || last_seq < seq {
                return;
            }
            open.replayed = true;
            drop(shared);
            let _ = inner.updates.send(Update::SessionReplayed { session });
        }
        ServerMessage::Response { id, result } => {
            let mut shared = inner.lock();
            let Some(daemon) = shared.daemons.get_mut(url) else {
                return;
            };
            if let Some(waiter) = daemon.waiting.remove(&id) {
                let _ = waiter.send(result);
            }
        }
        ServerMessage::Welcome { .. }
        | ServerMessage::VersionRejected { .. }
        | ServerMessage::Unknown => {}
    }
}

/// After connecting, picks up every open session on this machine where it left off, and shows
/// its terminals again.
fn resubscribe(
    open: &HashMap<SessionRef, OpenSession>,
    terminals: &HashMap<(MachineId, TerminalId), AttachedTerminal>,
    machine: &Machine,
    outgoing: &mpsc::UnboundedSender<Outgoing>,
) {
    for (session, open) in open {
        if session.machine_id == machine.id {
            let _ = outgoing.send(Outgoing::Message(ClientMessage::Subscribe {
                session_id: session.session_id.clone(),
                after_seq: open.events.last().map_or(0, |event| event.seq),
            }));
        }
    }
    for ((machine_id, terminal_id), attached) in terminals {
        if machine_id == &machine.id {
            let _ = outgoing.send(Outgoing::Message(ClientMessage::AttachTerminal {
                terminal_id: terminal_id.clone(),
                cols: attached.cols,
                rows: attached.rows,
                colors: attached.colors.clone(),
            }));
        }
    }
}

enum Incoming {
    Message(Box<ServerMessage>),
    Frame(Vec<u8>),
    /// A pong, or a ping: nothing but a sign that the daemon is there.
    Alive,
}

async fn next_message(socket: &mut Socket) -> Result<Incoming, String> {
    let closed = || "the device closed the connection".to_owned();
    let frame = socket.next().await.ok_or_else(closed)?;
    match frame.map_err(|error| error.to_string())? {
        Message::Text(text) => serde_json::from_str(&text)
            .map(|message| Incoming::Message(Box::new(message)))
            .map_err(|error| format!("invalid daemon message: {error}")),
        Message::Binary(data) => Ok(Incoming::Frame(data.to_vec())),
        Message::Close(_) => Err(closed()),
        _ => Ok(Incoming::Alive),
    }
}

async fn send(socket: &mut Socket, message: Outgoing) -> Result<(), String> {
    let message = match message {
        Outgoing::Message(message) => {
            Message::text(serde_json::to_string(&message).map_err(|error| error.to_string())?)
        }
        Outgoing::Frame(frame) => Message::binary(frame),
        Outgoing::Ping => Message::Ping(Default::default()),
    };
    socket
        .send(message)
        .await
        .map_err(|error| error.to_string())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_member_whose_name_does_not_resolve_is_on_another_tailnet() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = SecretKey::generate();
        let address = net::Address {
            host: "devbox.tail1234.invalid".to_owned(),
            port: 7768,
        };
        let mut net = Net::create(&daemon, "tail1234.invalid", "devbox", address, 1).unwrap();
        let phone = SecretKey::generate();
        net.add(&daemon, phone.public(), "phone", None, daemon.public(), 2)
            .unwrap();
        ClientStore::new(dir.path()).save(&[(net, phone)]).unwrap();

        let engine = Engine::with_nets(
            "test",
            Nets {
                store: Some(ClientStore::new(dir.path())),
                machine_key: None,
            },
        );
        engine.wait_until_settled().await;
        let devices = engine.devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(
            devices[0].connection,
            Connection::NotOnTailnet {
                tailnet: "tail1234.invalid".to_owned()
            }
        );
    }

    #[test]
    fn a_sleeping_device_stays_asleep_until_it_answers_otherwise() {
        let offline = |reason: &str| Connection::Offline {
            reason: reason.to_owned(),
        };
        let unreachable = || Err(Lost::Unreachable("nothing answered".to_owned()));

        assert_eq!(
            shown_after(&offline("quiet"), Err(Lost::Asleep)),
            Some(Connection::Asleep)
        );
        assert_eq!(
            shown_after(&Connection::Asleep, unreachable()),
            None,
            "the gaps between its brief wakes don't flicker to offline"
        );
        assert_eq!(
            shown_after(&offline("quiet"), unreachable()),
            Some(offline("nothing answered"))
        );
        assert_eq!(
            shown_after(&Connection::Asleep, Err("not paired".into())),
            Some(offline("not paired")),
            "a daemon that answers with something else is awake"
        );
        assert_eq!(
            shown_after(
                &Connection::Asleep,
                Ok(Connection::Online { stalled: false })
            ),
            Some(Connection::Online { stalled: false })
        );
    }
}
