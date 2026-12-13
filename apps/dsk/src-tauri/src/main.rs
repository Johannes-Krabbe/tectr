//! The bridge between the engine and the webview. The UI reads state with the
//! commands below, and rereads when `engine-changed` fires. It holds no logic of
//! its own, the same as the CLI.

// Don't open a console window next to the app on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use engine::{ClientStore, Device, Engine, NetView, Nets, Update};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use protocol::{
    Channel, Command, CommandOutput, MachineId, SessionEvent, SessionRef, TerminalColors,
    TerminalId,
};
use settings::{EVENTS, Outcome, Scheme, Settings, Store};
use tauri::ipc::{InvokeBody, InvokeResponseBody};
#[cfg(target_os = "macos")]
use tauri::menu::{
    AboutMetadata, HELP_SUBMENU_ID, Menu, PredefinedMenuItem, Submenu, WINDOW_SUBMENU_ID,
};
use tauri::{AppHandle, Emitter, Manager, State, Theme, Window, WindowEvent, window::Color};
use tokio::sync::broadcast::{self, error::RecvError, error::TryRecvError};

/// Streaming output arrives token by token, so wake the UI at most once per frame.
const FRAME: Duration = Duration::from_millis(16);

/// One save can be several filesystem events, so let them finish before rereading.
const SETTLE: Duration = Duration::from_millis(50);

type SharedSettings = Arc<Mutex<Store>>;

fn lock(store: &SharedSettings) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

#[tauri::command]
fn devices(engine: State<'_, Engine>) -> Vec<Device> {
    engine.devices()
}

/// The nets this app is in, its machine's first.
#[tauri::command]
fn nets(engine: State<'_, Engine>) -> Vec<NetView> {
    engine.nets()
}

/// The one join this app has under way on its own, for a machine without a daemon: asked,
/// with digits showing, then waiting for them to be typed in the net.
#[derive(Default)]
struct JoinAttempt {
    asked: Mutex<Option<engine::PendingJoin>>,
    /// Dropping it stops the wait.
    waiting: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[derive(serde::Serialize)]
struct JoinDigits {
    digits: String,
    /// The name of the device that showed the code.
    name: String,
}

/// Asks the device that showed `code` to let this app into its net, and returns the digits
/// to type in the net.
#[tauri::command]
async fn join_net(
    engine: State<'_, Engine>,
    attempt: State<'_, JoinAttempt>,
    code: String,
) -> Result<JoinDigits, String> {
    let pending = engine
        .join(&code, &engine::this_machine_name())
        .await
        .map_err(|error| error.to_string())?;
    let digits = JoinDigits {
        digits: pending.digits.clone(),
        name: pending.name.clone(),
    };
    *attempt.asked.lock().unwrap_or_else(PoisonError::into_inner) = Some(pending);
    Ok(digits)
}

/// Waits for the digits from `join_net` to be typed in the net, then keeps the net.
#[tauri::command]
async fn finish_join(
    engine: State<'_, Engine>,
    attempt: State<'_, JoinAttempt>,
) -> Result<(), String> {
    let pending = attempt
        .asked
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or("nothing is joining")?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    *attempt
        .waiting
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(stop);
    tokio::select! {
        joined = engine.finish_join(pending) => joined.map(|_| ()).map_err(|error| error.to_string()),
        _ = stopped => Err("stopped joining".to_owned()),
    }
}

/// Stops the join under way, and the device takes this app off its waiting list.
#[tauri::command]
fn stop_join(attempt: State<'_, JoinAttempt>) {
    attempt
        .asked
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    attempt
        .waiting
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
}

/// Removes a member from a net this app joined on its own, through one of the net's daemons.
#[tauri::command]
async fn remove_member(engine: State<'_, Engine>, net: String, key: String) -> Result<(), String> {
    engine
        .remove_member(&net, &key)
        .await
        .map_err(|error| error.to_string())
}

/// Leaves a net this app joined on its own.
#[tauri::command]
async fn leave_net(engine: State<'_, Engine>, net: String) -> Result<(), String> {
    engine.leave_net(&net).await;
    Ok(())
}

#[tauri::command]
async fn request(
    engine: State<'_, Engine>,
    machine_id: MachineId,
    command: Command,
) -> Result<CommandOutput, String> {
    engine
        .request(&machine_id, command)
        .await
        .map_err(|error| error.to_string())
}

/// Tries the devices that aren't connected again now, instead of after their wait.
#[tauri::command]
fn reconnect(engine: State<'_, Engine>) {
    engine.reconnect();
}

#[tauri::command]
fn open_session(engine: State<'_, Engine>, session: SessionRef) {
    engine.open_session(&session);
}

#[tauri::command]
fn events_after(
    engine: State<'_, Engine>,
    session: SessionRef,
    after_seq: u64,
) -> Vec<SessionEvent> {
    engine.events_after(&session, after_seq)
}

/// Frames waiting to go to the webview. Frames that arrive while a send is on its way go
/// together, so a flood of output is a few large messages instead of thousands of small ones.
#[derive(Default)]
struct PendingFrames {
    records: Vec<u8>,
    sending: bool,
}

/// Starts showing a terminal. Its frames reach `frames` as one raw message holding records of
/// a kind byte, a `u32` length and the payload, which is what the webview acknowledges.
#[tauri::command]
fn terminal_attach(
    engine: State<'_, Engine>,
    machine_id: MachineId,
    terminal_id: TerminalId,
    cols: u16,
    rows: u16,
    colors: Option<TerminalColors>,
    frames: tauri::ipc::Channel<InvokeResponseBody>,
) {
    let pending = Arc::new(Mutex::new(PendingFrames::default()));
    let sink = Arc::new(move |kind: protocol::frame::Kind, payload: Vec<u8>| {
        let start = {
            let mut pending = pending.lock().unwrap_or_else(PoisonError::into_inner);
            pending.records.push(kind as u8);
            let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
            pending.records.extend_from_slice(&len.to_le_bytes());
            pending.records.extend_from_slice(&payload);
            !std::mem::replace(&mut pending.sending, true)
        };
        if start {
            let pending = pending.clone();
            let frames = frames.clone();
            tauri::async_runtime::spawn(async move {
                let records = {
                    let mut pending = pending.lock().unwrap_or_else(PoisonError::into_inner);
                    pending.sending = false;
                    std::mem::take(&mut pending.records)
                };
                let _ = frames.send(InvokeResponseBody::Raw(records));
            });
        }
    });
    engine.attach_terminal(&machine_id, &terminal_id, (cols, rows), colors, sink);
}

#[tauri::command]
fn terminal_detach(engine: State<'_, Engine>, machine_id: MachineId, terminal_id: TerminalId) {
    engine.detach_terminal(&machine_id, &terminal_id);
}

#[tauri::command]
fn terminal_resize(
    engine: State<'_, Engine>,
    machine_id: MachineId,
    terminal_id: TerminalId,
    cols: u16,
    rows: u16,
) {
    engine.resize_terminal(&machine_id, &terminal_id, (cols, rows));
}

/// What was typed, as the raw body, so pasting a lot isn't turned into JSON on the way. The
/// IDs come in headers.
#[tauri::command]
fn terminal_input(
    engine: State<'_, Engine>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let header = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| format!("missing the {name} header"))
    };
    let InvokeBody::Raw(data) = request.body() else {
        return Err("expected the typed bytes as the body".to_owned());
    };
    let machine_id = MachineId(header("machine-id")?);
    let terminal_id = TerminalId(header("terminal-id")?);
    engine
        .terminal_input(&machine_id, &terminal_id, data)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn terminal_ack(
    engine: State<'_, Engine>,
    machine_id: MachineId,
    terminal_id: TerminalId,
    bytes: u32,
) {
    engine.terminal_ack(&machine_id, &terminal_id, bytes);
}

#[tauri::command]
fn settings(store: State<'_, SharedSettings>) -> Settings {
    lock(&store).settings()
}

/// Toasts the config asked for while it loaded at launch, which come before the webview is
/// listening for them.
#[tauri::command]
fn config_toasts(store: State<'_, SharedSettings>) -> Vec<String> {
    lock(&store).take_toasts()
}

/// Runs what the config does when something happens in the app. Lua runs off the threads
/// that answer the webview, and repaints what the webview can't draw if it changed the look.
/// The webview renders agent output, so it can only name events the config can listen to.
#[tauri::command]
async fn config_event(
    app: AppHandle,
    event: String,
    context: serde_json::Value,
) -> Result<Outcome, String> {
    if !EVENTS.contains(&event.as_str()) {
        return Err(format!("{event} isn't an event"));
    }
    run_config(app, move |store| store.event(&event, &context)).await
}

/// Runs what the config bound to a key with `tectr.bind`.
#[tauri::command]
async fn config_key(
    app: AppHandle,
    index: usize,
    context: serde_json::Value,
) -> Result<Outcome, String> {
    run_config(app, move |store| store.key(index, &context)).await
}

async fn run_config(
    app: AppHandle,
    run: impl FnOnce(&mut Store) -> Outcome + Send + 'static,
) -> Result<Outcome, String> {
    let store = app.state::<SharedSettings>().inner().clone();
    // Let go of the lock before repainting, which needs it.
    let outcome = tauri::async_runtime::spawn_blocking(move || run(&mut lock(&store)))
        .await
        .map_err(|error| error.to_string())?;
    if outcome.settings.is_some() {
        repaint_windows(&app);
    }
    Ok(outcome)
}

/// Opens the config in `general.editor`, run through the login shell so it finds what a
/// terminal would, or else the way the system opens Lua files.
#[tauri::command]
fn open_config(store: State<'_, SharedSettings>) -> Result<(), String> {
    let (path, editor) = {
        let store = lock(&store);
        (store.path().to_owned(), store.editor())
    };
    if editor.is_empty() {
        return open_with_system(&path);
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
    std::process::Command::new(shell)
        .args([
            "-l",
            "-c",
            &format!("{editor} \"$0\""),
            &path.display().to_string(),
        ])
        .spawn()
        .map(drop)
        .map_err(|error| format!("Couldn't run {editor}: {error}"))
}

/// macOS has no app for Lua files until someone chooses one, so then it's the text editor.
fn open_with_system(path: &std::path::Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let path = path.to_owned();
        std::thread::spawn(move || {
            let opened = std::process::Command::new("open")
                .arg(&path)
                .status()
                .is_ok_and(|status| status.success());
            if !opened {
                let _ = std::process::Command::new("open")
                    .arg("-t")
                    .arg(&path)
                    .status();
            }
        });
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    open::that_detached(path).map_err(|error| error.to_string())
}

/// Shows the folder the config is in, with its reference and modules.
#[tauri::command]
fn reveal_config(store: State<'_, SharedSettings>) -> Result<(), String> {
    let folder = lock(&store).folder().to_owned();
    open::that_detached(folder).map_err(|error| error.to_string())
}

/// Long blocks take a while, so this stays off the threads that answer the webview.
#[tauri::command]
async fn highlight_code(code: String, language: String) -> Vec<highlight::Span> {
    tauri::async_runtime::spawn_blocking(move || highlight::highlight(&code, &language))
        .await
        .unwrap_or_default()
}

/// Opens a link from an agent's message in the browser. Agents write those links, so only
/// web addresses get through: other schemes could launch any app that registered one.
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    let parsed = tauri::Url::parse(&url).map_err(|error| error.to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("not a web address: {url}"));
    }
    open::that_detached(parsed.as_str()).map_err(|error| error.to_string())
}

/// The system clipboard's text, for vim's p. WebKit asks before letting a page read it,
/// with a Paste button for every read, so it comes through here instead. Anything that
/// isn't text reads as empty.
#[tauri::command]
fn read_clipboard() -> Result<String, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    match clipboard.get_text() {
        Ok(text) => Ok(text),
        Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
        Err(error) => Err(error.to_string()),
    }
}

/// Puts what vim yanked on the system clipboard, next to reading it, so both go one way.
#[tauri::command]
fn write_clipboard(text: String) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    clipboard.set_text(text).map_err(|error| error.to_string())
}

/// Runs the config again whenever it or a module next to it is saved. Saving usually
/// replaces the file, so this watches the folder, and the folder a symlinked config points
/// into too.
fn watch_settings(app: AppHandle, store: SharedSettings) -> notify::Result<RecommendedWatcher> {
    let (path, folder) = {
        let store = lock(&store);
        (store.path().to_owned(), store.folder().to_owned())
    };
    let real = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    let watched = store.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        let about_config = {
            let store = lock(&watched);
            event.paths.iter().any(|changed| {
                store.is_config_file(changed) || changed.file_name() == real.file_name()
            })
        };
        if !about_config {
            return;
        }
        std::thread::sleep(SETTLE);
        // Let go before emitting: sync commands wait for this lock on the main thread,
        // and emitting can need the main thread.
        // Sent even when nothing shown changed: the handlers may have, and the webview tells
        // the new ones where things stand.
        let (settings, toasts) = {
            let mut store = lock(&watched);
            store.reload();
            (store.settings(), store.take_toasts())
        };
        repaint_windows(&app);
        let _ = app.emit("settings-changed", settings);
        if !toasts.is_empty() {
            let _ = app.emit("config-toasts", toasts);
        }
    })?;
    watcher.watch(&folder, RecursiveMode::Recursive)?;
    if let Some(elsewhere) = fs::canonicalize(&path)
        .ok()
        .and_then(|real| real.parent().map(std::path::Path::to_owned))
        .filter(|parent| !parent.starts_with(&folder))
    {
        watcher.watch(&elsewhere, RecursiveMode::NonRecursive)?;
    }
    Ok(watcher)
}

/// Fires `engine-changed` after changes, with whether the device tree needs
/// rereading. Session events aren't sent along: the UI asks for everything after
/// the last one it has, so it can't miss any.
async fn forward_updates(app: AppHandle, mut updates: broadcast::Receiver<Update>) {
    loop {
        let mut devices = match updates.recv().await {
            Ok(Update::SessionEvent { .. } | Update::SessionReplayed { .. }) => false,
            Ok(Update::DeviceChanged { .. } | Update::NetsChanged) | Err(RecvError::Lagged(_)) => {
                true
            }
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
        let _ = app.emit("engine-changed", devices);
    }
}

/// The same setting as the CLI: `TECTR_DAEMONS` if it's set, and otherwise this machine's
/// daemon. The members of its nets come on top.
fn daemon_urls() -> Vec<String> {
    let urls: Vec<String> = std::env::var("TECTR_DAEMONS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .collect();
    if !urls.is_empty() {
        return urls;
    }
    vec![protocol::local_daemon_url()]
}

/// In full screen, macOS draws the title bar in its own window, which ignores the
/// color of ours. Coloring `NSTitlebarView` and hiding `NSTitlebarBackgroundView` is
/// what Ghostty does, and Tauri has no API for it. Those are private AppKit classes,
/// so if a macOS update renames them this does nothing and the bar goes back to the
/// system's color.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // The only exception in this crate. See `[lints]` in Cargo.toml.
fn color_title_bar(window: &Window, color: Color) {
    use objc2::{
        MainThreadMarker,
        encode::{Encoding, RefEncode},
        msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject},
    };

    #[repr(C)]
    struct CGColor([u8; 0]);
    // Safety: this is how the Objective-C runtime describes a `CGColorRef`.
    unsafe impl RefEncode for CGColor {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
    }

    const NS_WINDOW_CLOSE_BUTTON: usize = 0;

    let Ok(ns_window) = window.ns_window() else {
        return;
    };
    let (Some(_), Some(bar_class), Some(background_class)) = (
        MainThreadMarker::new(),
        AnyClass::get(c"NSTitlebarView"),
        AnyClass::get(c"NSTitlebarBackgroundView"),
    ) else {
        return;
    };
    let channel = |value: u8| f64::from(value) / 255.0;

    // Safety: `ns_window` is this live window's NSWindow, and we checked above that
    // this is the main thread, where AppKit has to be used. Every selector is public
    // AppKit or Core Animation API with the types given here, which objc2 checks at
    // runtime in debug builds.
    unsafe {
        let ns_window = &*ns_window.cast::<AnyObject>();
        let close: Option<Retained<AnyObject>> =
            msg_send![ns_window, standardWindowButton: NS_WINDOW_CLOSE_BUTTON];
        let Some(close) = close else { return };
        let bar: Option<Retained<AnyObject>> = msg_send![&*close, superview];
        let Some(bar) = bar else { return };
        let is_bar: bool = msg_send![&*bar, isKindOfClass: bar_class];
        if !is_bar {
            return;
        }

        let () = msg_send![&*bar, setWantsLayer: true];
        let layer: Option<Retained<AnyObject>> = msg_send![&*bar, layer];
        if let Some(layer) = layer {
            let ns_color: Retained<AnyObject> = msg_send![
                objc2::class!(NSColor),
                colorWithRed: channel(color.0),
                green: channel(color.1),
                blue: channel(color.2),
                alpha: channel(color.3)
            ];
            let cg_color: *mut CGColor = msg_send![&*ns_color, CGColor];
            let () = msg_send![&*layer, setBackgroundColor: cg_color];
        }

        let container: Option<Retained<AnyObject>> = msg_send![&*bar, superview];
        let Some(container) = container else { return };
        let siblings: Retained<AnyObject> = msg_send![&*container, subviews];
        let count: usize = msg_send![&*siblings, count];
        for index in 0..count {
            let view: Retained<AnyObject> = msg_send![&*siblings, objectAtIndex: index];
            let is_background: bool = msg_send![&*view, isKindOfClass: background_class];
            if is_background {
                let () = msg_send![&*view, setHidden: true];
            }
        }
    }
}

/// The window shows wherever the webview doesn't, as around a resize, so it gets the
/// `surface.base` of the theme in use, and so does the bar macOS shows in full screen. Runs on the main thread, where AppKit has to be used.
fn paint_window(window: &Window) {
    let Some(store) = window.try_state::<SharedSettings>() else {
        return;
    };
    let system = match window.theme() {
        Ok(Theme::Light) => Scheme::Light,
        _ => Scheme::Dark,
    };
    let [red, green, blue] = {
        let store = lock(&store);
        store.window_color(store.forced_scheme().unwrap_or(system))
    };
    let color = Color(red, green, blue, 0xff);
    let _ = window.set_background_color(Some(color));
    // Windowed, the bar's view lies over the top of the content, so it has to stay clear.
    // Only the bar macOS slides down in full screen gets the color.
    #[cfg(target_os = "macos")]
    color_title_bar(
        window,
        if window.is_fullscreen().unwrap_or(false) {
            color
        } else {
            Color(0, 0, 0, 0)
        },
    );
}

/// Applies the appearance to what the webview can't draw: the window behind it, and whether
/// macOS draws the traffic lights for dark or for light.
fn repaint_windows(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(store) = handle.try_state::<SharedSettings>() else {
            return;
        };
        let scheme = lock(&store).forced_scheme();
        let theme = scheme.map(|scheme| match scheme {
            Scheme::Dark => Theme::Dark,
            Scheme::Light => Theme::Light,
        });
        for webview in handle.webview_windows().into_values() {
            let window = webview.as_ref().window();
            let _ = window.set_theme(theme);
            paint_window(&window);
        }
    });
}

/// Tauri's default macOS menu without Close Window, whose ⌘W would otherwise close the app
/// before the webview hears about it. That key closes a tab instead. The window's own close
/// button still works. Everything here keeps its usual system shortcut.
#[cfg(target_os = "macos")]
fn app_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let info = app.package_info();
    let config = app.config();
    let about = AboutMetadata {
        name: Some(info.name.clone()),
        version: Some(info.version.to_string()),
        copyright: config.bundle.copyright.clone(),
        authors: config.bundle.publisher.clone().map(|name| vec![name]),
        ..Default::default()
    };
    Menu::with_items(
        app,
        &[
            &Submenu::with_items(
                app,
                info.name.clone(),
                true,
                &[
                    &PredefinedMenuItem::about(app, None, Some(about))?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::services(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::hide(app, None)?,
                    &PredefinedMenuItem::hide_others(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::quit(app, None)?,
                ],
            )?,
            &Submenu::with_items(
                app,
                "Edit",
                true,
                &[
                    &PredefinedMenuItem::undo(app, None)?,
                    &PredefinedMenuItem::redo(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::cut(app, None)?,
                    &PredefinedMenuItem::copy(app, None)?,
                    &PredefinedMenuItem::paste(app, None)?,
                    &PredefinedMenuItem::select_all(app, None)?,
                ],
            )?,
            &Submenu::with_items(
                app,
                "View",
                true,
                &[&PredefinedMenuItem::fullscreen(app, None)?],
            )?,
            &Submenu::with_id_and_items(
                app,
                WINDOW_SUBMENU_ID,
                "Window",
                true,
                &[
                    &PredefinedMenuItem::minimize(app, None)?,
                    &PredefinedMenuItem::maximize(app, None)?,
                ],
            )?,
            &Submenu::with_id_and_items(app, HELP_SUBMENU_ID, "Help", true, &[])?,
        ],
    )
}

fn main() {
    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.menu(app_menu);
    builder
        .on_window_event(|window, event| {
            // Whoever comes back to the window is about to use it, so a device that's away
            // is tried now rather than whenever its next attempt is due.
            if let WindowEvent::Focused(true) = event
                && let Some(engine) = window.try_state::<Engine>()
            {
                engine.reconnect();
            }
            match event {
                // AppKit can reset the title bar's views around a full screen transition,
                // which fires a resize, and when the window comes back to the front.
                WindowEvent::ThemeChanged(_)
                | WindowEvent::Focused(true)
                | WindowEvent::Resized(_) => paint_window(window),
                _ => {}
            }
        })
        .setup(|app| {
            // The engine's connections run on Tauri's Tokio runtime.
            let engine = tauri::async_runtime::block_on(async {
                let engine = Engine::with_nets(
                    "tectr-dsk",
                    Nets {
                        store: ClientStore::default_dir().map(ClientStore::new),
                        machine_key: engine::machine_key_path(),
                    },
                );
                for url in daemon_urls() {
                    engine.add_daemon(&url);
                }
                engine
            });
            app.manage(JoinAttempt::default());
            tauri::async_runtime::spawn(forward_updates(app.handle().clone(), engine.updates()));
            app.manage(engine);

            let home = dirs::home_dir().ok_or("couldn't find your home folder")?;
            // Dev builds keep their own config, so settings only dev knows don't show up as
            // problems in the installed app.
            let path = home
                .join(".config")
                .join(Channel::current().dir_name())
                .join("client.lua");
            let store = Arc::new(Mutex::new(Store::open(path)));
            match watch_settings(app.handle().clone(), store.clone()) {
                // Dropping the watcher would stop it, so it lives as long as the app.
                Ok(watcher) => {
                    app.manage(watcher);
                }
                Err(error) => lock(&store).add_notice(format!(
                    "Changes to the config need a restart to apply: {error}"
                )),
            }
            app.manage(store);
            // Running from source next to the installed app, the title says which is which.
            if Channel::current() == Channel::Dev {
                for window in app.webview_windows().into_values() {
                    let _ = window.set_title("tectr dev");
                }
            }
            repaint_windows(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            devices,
            request,
            reconnect,
            open_session,
            events_after,
            terminal_attach,
            terminal_detach,
            terminal_resize,
            terminal_input,
            terminal_ack,
            settings,
            config_toasts,
            config_event,
            config_key,
            open_config,
            reveal_config,
            highlight_code,
            open_url,
            read_clipboard,
            write_clipboard,
            nets,
            join_net,
            finish_join,
            stop_join,
            remove_member,
            leave_net
        ])
        .run(tauri::generate_context!())
        .expect("failed to run the tectr desktop app");
}
