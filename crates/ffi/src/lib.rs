//! The engine for the iOS app, through Swift bindings that UniFFI generates.
//!
//! Protocol values cross as JSON, the same shapes the desktop app's webview reads, so this
//! facade stays a handful of calls and a protocol change needs no new bindings. Swift
//! decodes them with types written to match `protocol`.
//!
//! The engine runs on a runtime of its own, because Swift's async calls don't run inside
//! Tokio.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use engine::{ClientStore, Engine, Nets, Update};
use protocol::{Command, MachineId, SessionId, SessionRef, TerminalColors, TerminalId};

use tokio::runtime::Runtime;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::task::JoinHandle;

uniffi::setup_scaffolding!();

/// Streaming output arrives token by token, so the app is woken at most once per frame.
const FRAME: Duration = Duration::from_millis(16);

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum CoreError {
    #[error("{0}")]
    Failed(String),
}

fn failed(error: impl ToString) -> CoreError {
    CoreError::Failed(error.to_string())
}

/// Told when something changed, so the app rereads what it shows. `devices` says whether the
/// device tree changed, and otherwise only open sessions have new events.
#[uniffi::export(with_foreign)]
pub trait Listener: Send + Sync {
    fn changed(&self, devices: bool);
}

/// Gets a terminal's frames: kind 1 is output to write after what came before, and kind 2 a
/// reset, whose payload starts with the columns and rows as two little-endian `u16`s. Each
/// payload's length is what to acknowledge once drawn. Called off the main thread.
#[uniffi::export(with_foreign)]
pub trait TerminalSink: Send + Sync {
    fn frame(&self, kind: u8, payload: Vec<u8>);
}

#[derive(uniffi::Object)]
pub struct Core {
    engine: Arc<Engine>,
    listener: Mutex<Option<JoinHandle<()>>>,
    /// Last, so it shuts down after the engine has let go of its connections.
    runtime: Runtime,
}

#[uniffi::export]
impl Core {
    /// Keeps the nets this phone joins, with its key in each, in `data_dir`, and starts
    /// connecting to their daemons.
    #[uniffi::constructor]
    pub fn new(data_dir: String, client_name: String) -> Result<Arc<Self>, CoreError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("tectr-engine")
            .enable_all()
            .build()
            .map_err(failed)?;
        let engine = {
            let _inside = runtime.enter();
            Engine::with_nets(
                client_name,
                Nets {
                    store: Some(ClientStore::new(data_dir)),
                    machine_key: None,
                },
            )
        };
        Ok(Arc::new(Self {
            engine: Arc::new(engine),
            listener: Mutex::new(None),
            runtime,
        }))
    }

    /// Calls `listener` after changes, at most once a frame. A new listener replaces the last.
    pub fn listen(&self, listener: Arc<dyn Listener>) {
        let mut updates = self.engine.updates();
        let task = self.runtime.spawn(async move {
            loop {
                let mut devices = match updates.recv().await {
                    Ok(Update::SessionEvent { .. } | Update::SessionReplayed { .. }) => false,
                    Ok(Update::DeviceChanged { .. } | Update::NetsChanged)
                    | Err(RecvError::Lagged(_)) => true,
                    Err(RecvError::Closed) => return,
                };
                tokio::time::sleep(FRAME).await;
                loop {
                    match updates.try_recv() {
                        Ok(Update::SessionEvent { .. } | Update::SessionReplayed { .. }) => {}
                        Ok(Update::DeviceChanged { .. } | Update::NetsChanged)
                        | Err(TryRecvError::Lagged(_)) => {
                            devices = true;
                        }
                        Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                    }
                }
                listener.changed(devices);
            }
        });
        if let Some(previous) = self
            .listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(task)
        {
            previous.abort();
        }
    }

    /// Every device as JSON: `engine::Device`s, each with its part of the tree.
    pub fn devices(&self) -> String {
        json(&self.engine.devices())
    }

    /// The nets this phone is in, as JSON: `engine::NetView`s.
    pub fn nets(&self) -> String {
        json(&self.engine.nets())
    }

    /// A daemon of the net that's online, to show a join code for another device.
    pub fn online_member(&self, net_id: String) -> Option<String> {
        self.engine.online_member(&net_id).map(|machine| machine.0)
    }

    /// Runs a `protocol::Command`, given as JSON, and answers with its `CommandOutput`.
    pub async fn request(&self, machine_id: String, command: String) -> Result<String, CoreError> {
        let command: Command = serde_json::from_str(&command).map_err(failed)?;
        let engine = self.engine.clone();
        let output = self
            .runtime
            .spawn(async move { engine.request(&MachineId(machine_id), command).await })
            .await
            .map_err(failed)?
            .map_err(failed)?;
        Ok(json(&output))
    }

    /// Tries every device that isn't connected again now, for when someone comes back to the
    /// app or asks.
    pub fn reconnect(&self) {
        self.engine.reconnect();
    }

    pub fn open_session(&self, machine_id: String, session_id: String) {
        self.engine.open_session(&session(machine_id, session_id));
    }

    pub fn close_session(&self, machine_id: String, session_id: String) {
        self.engine.close_session(&session(machine_id, session_id));
    }

    /// An open session's `SessionEvent`s after `after_seq`, as JSON.
    pub fn events_after(&self, machine_id: String, session_id: String, after_seq: u64) -> String {
        json(
            &self
                .engine
                .events_after(&session(machine_id, session_id), after_seq),
        )
    }

    /// Whether an open session's history has all arrived.
    pub fn is_replayed(&self, machine_id: String, session_id: String) -> bool {
        self.engine.is_replayed(&session(machine_id, session_id))
    }

    /// Starts showing a terminal. `colors` is a `TerminalColors` as JSON, for programs that
    /// ask the terminal for them.
    pub fn attach_terminal(
        &self,
        machine_id: String,
        terminal_id: String,
        cols: u16,
        rows: u16,
        colors: Option<String>,
        sink: Arc<dyn TerminalSink>,
    ) {
        let colors = colors.and_then(|colors| serde_json::from_str::<TerminalColors>(&colors).ok());
        let sink = Arc::new(move |kind: protocol::frame::Kind, payload: Vec<u8>| {
            sink.frame(kind as u8, payload);
        });
        self.engine.attach_terminal(
            &MachineId(machine_id),
            &TerminalId(terminal_id),
            (cols, rows),
            colors,
            sink,
        );
    }

    pub fn detach_terminal(&self, machine_id: String, terminal_id: String) {
        self.engine
            .detach_terminal(&MachineId(machine_id), &TerminalId(terminal_id));
    }

    pub fn resize_terminal(&self, machine_id: String, terminal_id: String, cols: u16, rows: u16) {
        self.engine.resize_terminal(
            &MachineId(machine_id),
            &TerminalId(terminal_id),
            (cols, rows),
        );
    }

    pub fn terminal_input(
        &self,
        machine_id: String,
        terminal_id: String,
        data: Vec<u8>,
    ) -> Result<(), CoreError> {
        self.engine
            .terminal_input(&MachineId(machine_id), &TerminalId(terminal_id), &data)
            .map_err(failed)
    }

    pub fn terminal_ack(&self, machine_id: String, terminal_id: String, bytes: u32) {
        self.engine
            .terminal_ack(&MachineId(machine_id), &TerminalId(terminal_id), bytes);
    }

    /// Asks the device that showed `code` to let this phone into its net. `name` is what the
    /// net lists this phone as. The answer has the digits to type on a device in the net.
    pub async fn join(&self, code: String, name: String) -> Result<Arc<Joining>, CoreError> {
        let engine = self.engine.clone();
        let pending = self
            .runtime
            .spawn(async move { engine.join(&code, &name).await })
            .await
            .map_err(failed)?
            .map_err(failed)?;
        Ok(Arc::new(Joining {
            digits: pending.digits.clone(),
            machine_name: pending.name.clone(),
            pending: Mutex::new(Some(pending)),
            stop: Mutex::new(None),
        }))
    }

    /// Waits for the digits to be typed in the net, then keeps the net. Returns its ID.
    pub async fn finish_join(&self, joining: Arc<Joining>) -> Result<String, CoreError> {
        let pending = joining
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or_else(|| failed("this join already finished"))?;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        *joining.stop.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop);
        let engine = self.engine.clone();
        self.runtime
            .spawn(async move {
                tokio::select! {
                    id = engine.finish_join(pending) => id.map_err(failed),
                    _ = stopped => Err(failed("stopped joining")),
                }
            })
            .await
            .map_err(failed)?
    }

    /// Removes a member from the net through one of its daemons.
    pub async fn remove_member(&self, net_id: String, key: String) -> Result<(), CoreError> {
        let engine = self.engine.clone();
        self.runtime
            .spawn(async move { engine.remove_member(&net_id, &key).await })
            .await
            .map_err(failed)?
            .map_err(failed)
    }

    /// Takes this phone out of the net, telling the net if a daemon of it is online, and
    /// forgets the net.
    pub async fn leave_net(&self, net_id: String) -> Result<(), CoreError> {
        let engine = self.engine.clone();
        self.runtime
            .spawn(async move { engine.leave_net(&net_id).await })
            .await
            .map_err(failed)
    }
}

/// A join whose digits someone types in the net. Stopping it, or letting it go, takes this
/// phone off the daemon's waiting list.
#[derive(uniffi::Object)]
pub struct Joining {
    digits: String,
    machine_name: String,
    pending: Mutex<Option<engine::PendingJoin>>,
    /// Dropping it stops `finish_join`.
    stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[uniffi::export]
impl Joining {
    pub fn digits(&self) -> String {
        self.digits.clone()
    }

    /// The name of the device that showed the code.
    pub fn machine_name(&self) -> String {
        self.machine_name.clone()
    }

    pub fn stop(&self) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}

fn session(machine_id: String, session_id: String) -> SessionRef {
    SessionRef {
        machine_id: MachineId(machine_id),
        session_id: SessionId(session_id),
    }
}

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).expect("protocol values always serialize")
}

/// Why a prompt can't run, when it's an agent command for something tectr sets itself.
#[uniffi::export]
pub fn refused_prompt(prompt: String) -> Option<String> {
    protocol::refused_prompt(&prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(dir: &tempfile::TempDir) -> Arc<Core> {
        Core::new(dir.path().to_string_lossy().into_owned(), "test".into())
            .expect("the core starts")
    }

    #[test]
    fn a_new_phone_is_in_no_net() {
        let dir = tempfile::tempdir().unwrap();
        let core = core(&dir);
        assert_eq!(core.devices(), "[]");
        assert_eq!(core.nets(), "[]");
        assert!(block_on(core.join("not a code".into(), "Phone".into())).is_err());
    }

    #[test]
    fn a_command_that_isnt_one_fails_before_reaching_a_device() {
        let dir = tempfile::tempdir().unwrap();
        let core = core(&dir);
        let answer = block_on(core.request("m".into(), r#"{"command":"#.into()));
        assert!(answer.is_err());
        let offline =
            block_on(core.request("m".into(), r#"{"command":"list_conversations"}"#.into()));
        assert!(matches!(offline, Err(CoreError::Failed(message)) if message.contains("offline")));
    }

    #[test]
    fn prompts_for_what_tectr_sets_are_refused() {
        assert!(refused_prompt("/model opus".into()).is_some());
        assert!(refused_prompt("/usage".into()).is_none());
    }

    /// Runs a future the way Swift does, outside any Tokio runtime.
    fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }
}
