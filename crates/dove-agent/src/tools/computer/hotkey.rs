//! Esc as a global hotkey while the IDE shows that an agent drives input
//! ([`super::driving::esc_stops`]): pressed anywhere, it reaches
//! [`presses`] instead of the window in front.
//!
//! A hotkey belongs to the thread that registers it, so one thread of its
//! own registers and unregisters it and receives `WM_HOTKEY`. The `key` op
//! sending Esc itself lifts the hotkey for that moment ([`suspended`]), so
//! the agent's Esc reaches its window and doesn't stop it.

use std::{
    sync::{LazyLock, Mutex, OnceLock, PoisonError, mpsc},
    thread,
    time::Duration,
};

use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_ESCAPE},
        WindowsAndMessaging::{GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY},
    },
};

const HOTKEY_ID: i32 = 0x0D0E;
/// To the hotkey thread: register (`wparam` 1) or unregister (0); `lparam`
/// is a boxed `mpsc::Sender<()>` to answer on once done.
const WM_SET: u32 = WM_APP + 1;
/// How long a change waits for the hotkey thread.
const ACK_WAIT: Duration = Duration::from_secs(1);

/// What the hotkey should be: on, unless a `key` op is sending Esc.
struct Want {
    on: bool,
    suspended: u32,
}

static WANT: Mutex<Want> = Mutex::new(Want { on: false, suspended: 0 });
/// The hotkey thread's id; a `OnceLock` so that turning the hotkey off
/// before it was ever on doesn't start the thread.
static THREAD: OnceLock<Option<u32>> = OnceLock::new();
static PRESSES: LazyLock<(smol::channel::Sender<()>, smol::channel::Receiver<()>)> =
    LazyLock::new(|| smol::channel::bounded(1));

/// A signal for every Esc pressed while the hotkey is on (coalesced).
pub(super) fn presses() -> smol::channel::Receiver<()> {
    PRESSES.1.clone()
}

/// Turn the hotkey on or off.
pub(super) fn set(on: bool) {
    let mut want = WANT.lock().unwrap_or_else(PoisonError::into_inner);
    want.on = on;
    apply(&want);
}

/// Run `send` with the hotkey lifted: the agent's own Esc goes through.
pub(super) fn suspended<R>(send: impl FnOnce() -> R) -> R {
    {
        let mut want = WANT.lock().unwrap_or_else(PoisonError::into_inner);
        want.suspended += 1;
        apply(&want);
    }
    let result = send();
    let mut want = WANT.lock().unwrap_or_else(PoisonError::into_inner);
    want.suspended -= 1;
    apply(&want);
    result
}

/// Tell the hotkey thread what `want` says and wait until it is done.
fn apply(want: &Want) {
    let register = want.on && want.suspended == 0;
    // Nothing to unregister before the thread ever ran.
    if !register && THREAD.get().is_none() {
        return;
    }
    let Some(thread) = *THREAD.get_or_init(start) else {
        return;
    };
    let (ack, done) = mpsc::channel::<()>();
    let ack = Box::into_raw(Box::new(ack));
    let posted = unsafe { PostThreadMessageW(thread, WM_SET, WPARAM(usize::from(register)), LPARAM(ack as isize)) };
    if posted.is_err() {
        // Not delivered: the box is still ours.
        drop(unsafe { Box::from_raw(ack) });
        log::warn!("the Esc hotkey thread didn't take a message");
        return;
    }
    let _ = done.recv_timeout(ACK_WAIT);
}

/// The hotkey thread's id, once its message queue exists.
fn start() -> Option<u32> {
    let (ready, id) = mpsc::channel();
    let spawned = thread::Builder::new().name("dove-esc-hotkey".into()).spawn(move || {
        let mut msg = MSG::default();
        // Makes the thread's message queue, so messages can be posted to it.
        let _ = unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_NOREMOVE) };
        let _ = ready.send(unsafe { GetCurrentThreadId() });
        let mut registered = false;
        while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 > 0 {
            match msg.message {
                WM_HOTKEY if msg.wParam.0 == HOTKEY_ID as usize => {
                    let _ = PRESSES.0.try_send(());
                },
                WM_SET => {
                    let register = msg.wParam.0 != 0;
                    if register != registered {
                        if register {
                            registered =
                                unsafe { RegisterHotKey(None, HOTKEY_ID, MOD_NOREPEAT, u32::from(VK_ESCAPE.0)) }.is_ok();
                            if !registered {
                                log::warn!("Esc can't stop input driving: another app holds Esc as a hotkey");
                            }
                        } else {
                            let _ = unsafe { UnregisterHotKey(None, HOTKEY_ID) };
                            registered = false;
                        }
                    }
                    if msg.lParam.0 != 0 {
                        let ack = unsafe { Box::from_raw(msg.lParam.0 as *mut mpsc::Sender<()>) };
                        let _ = ack.send(());
                    }
                },
                _ => {},
            }
        }
    });
    if let Err(error) = spawned {
        log::warn!("can't start the Esc hotkey thread: {error}");
        return None;
    }
    id.recv().ok()
}
