//! Handler installation and the dispatcher thread, over `signal-hook`.
//!
//! A managed signal carries two `signal-hook` actions: the iterator action
//! that wakes the dispatcher thread, and a conditional default action whose
//! flag says whether the signal should take its default action now. Neither
//! is ever unregistered; changing a disposition only flips the flag.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use signal_hook::consts::signal as raw;
use signal_hook::iterator::{Handle, Signals};

use super::{ALL_SIGNALS, OsSignal, SIGNAL_COUNT, SetError};

/// The system's number for `signal`, if it defines one.
pub(crate) fn number(signal: OsSignal) -> Option<i32> {
    Some(match signal {
        OsSignal::Hup => raw::SIGHUP,
        OsSignal::Int => raw::SIGINT,
        OsSignal::Quit => raw::SIGQUIT,
        OsSignal::Abrt => raw::SIGABRT,
        OsSignal::Alrm => raw::SIGALRM,
        OsSignal::Term => raw::SIGTERM,
        OsSignal::Usr1 => raw::SIGUSR1,
        OsSignal::Usr2 => raw::SIGUSR2,
        OsSignal::Chld => raw::SIGCHLD,
        OsSignal::Stop => raw::SIGSTOP,
        OsSignal::Tstp => raw::SIGTSTP,
        OsSignal::Cont => raw::SIGCONT,
        OsSignal::Winch => raw::SIGWINCH,
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        OsSignal::Info => raw::SIGINFO,
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        )))]
        OsSignal::Info => return None,
    })
}

struct Dispatcher {
    handle: Handle,
    /// For each installed signal, whether it takes its default action now.
    takes_default: Mutex<[Option<Arc<AtomicBool>>; SIGNAL_COUNT]>,
}

static DISPATCHER: OnceLock<Dispatcher> = OnceLock::new();
static START: Mutex<()> = Mutex::new(());

/// Starts the dispatcher thread once per process.
pub(crate) fn start_dispatcher() -> std::io::Result<()> {
    let _start = START.lock().unwrap_or_else(PoisonError::into_inner);
    if DISPATCHER.get().is_some() {
        return Ok(());
    }
    let mut signals = Signals::new(std::iter::empty::<i32>())?;
    let handle = signals.handle();
    std::thread::Builder::new()
        .name("dream-os-signals".to_owned())
        .spawn(move || {
            for number in signals.forever() {
                let signal = ALL_SIGNALS
                    .into_iter()
                    .find(|signal| self::number(*signal) == Some(number));
                if let (Some(signal), Some(owner)) = (signal, super::current_owner()) {
                    // Each delivery and observer callback runs inside its own
                    // panic boundary in `Owner::dispatch`; wrapping the outer
                    // call also contains any panicking destructor if `owner` is
                    // the final `Arc` dropped on the dispatcher thread.
                    crate::native_panic::invoke_isolated(move || owner.dispatch(signal));
                }
            }
        })?;
    let _ = DISPATCHER.set(Dispatcher {
        handle,
        takes_default: Mutex::new(std::array::from_fn(|_| None)),
    });
    Ok(())
}

/// Applies `change`, which returns whether `signal` now takes its default
/// action, and keeps the signal's handler in agreement.
///
/// When `catches` is set and the handler is missing, it is installed before
/// `change` runs, so a refusal leaves the owner's state untouched. A change
/// that cannot catch the signal never needs a new handler: without one, the
/// signal has no trap and its disposition stays the default.
pub(crate) fn update(
    signal: OsSignal,
    catches: bool,
    change: impl FnOnce() -> bool,
) -> Result<(), SetError> {
    let dispatcher = DISPATCHER
        .get()
        .expect("an owner exists only after the dispatcher started");
    let Some(number) = number(signal) else {
        return Err(SetError::Unsupported(signal));
    };
    let mut installed = dispatcher
        .takes_default
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if signal == OsSignal::Stop {
        // `sigaction` refuses SIGSTOP, and OTP's `sys_signal` ignores that.
        change();
        return Ok(());
    }
    if catches && installed[signal.index()].is_none() {
        installed[signal.index()] = Some(install(dispatcher, number)?);
    }
    let takes_default = change();
    if let Some(flag) = &installed[signal.index()] {
        flag.store(takes_default, Ordering::SeqCst);
    }
    Ok(())
}

/// Installs the handler for `number`, starting out taking the default action.
/// A partial installation is undone, so a refused signal stays uncaught.
fn install(dispatcher: &Dispatcher, number: i32) -> Result<Arc<AtomicBool>, SetError> {
    let flag = Arc::new(AtomicBool::new(true));
    let id = signal_hook::flag::register_conditional_default(number, Arc::clone(&flag))
        .map_err(SetError::Install)?;
    if let Err(error) = dispatcher.handle.add_signal(number) {
        signal_hook::low_level::unregister(id);
        return Err(SetError::Install(error));
    }
    Ok(flag)
}

/// Returns every installed signal to its default action.
pub(crate) fn restore_defaults() {
    let Some(dispatcher) = DISPATCHER.get() else {
        return;
    };
    let installed = dispatcher
        .takes_default
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for flag in installed.iter().flatten() {
        flag.store(true, Ordering::SeqCst);
    }
}
