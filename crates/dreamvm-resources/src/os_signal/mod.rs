//! Process-wide ownership of operating-system signals.
//!
//! A signal disposition belongs to the whole OS process, not to one VM. This
//! crate is the single place in DREAM that installs signal handlers for the
//! signals a VM manages. One [`OsSignalOwner`] at a time may hold the claim;
//! a second [`claim`] fails with [`ClaimError::AlreadyOwned`] until the first
//! owner is dropped.
//!
//! ```no_run
//! use dreamvm_resources::os_signal::{Disposition, OsSignal, claim};
//!
//! let owner = claim(|signal| println!("deliver {}", signal.name()))?;
//! owner.set_disposition(OsSignal::Usr1, Disposition::Handle)?;
//! let _trap = owner.trap(OsSignal::Term, |_, disposition| {
//!     println!("SIGTERM observed while set to {disposition:?}");
//! })?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Each signal has a [`Disposition`], matching the options of Erlang's
//! `os:set_signal/2`:
//!
//! - [`Disposition::Default`] keeps the operating system's default action.
//! - [`Disposition::Ignore`] catches the signal and drops it.
//! - [`Disposition::Handle`] passes the signal to the owner's delivery
//!   callback. A BEAM VM uses it to send `{notify, Signal}` to the process
//!   registered as `erl_signal_server`.
//!
//! A [trap](OsSignalOwner::trap) lets Rust code observe a signal as well. A
//! trapped signal is always caught, so it never takes its default action
//! while a trap is alive; the trap sees the disposition in force and can act
//! in place of the default action.
//!
//! Callbacks run on one dedicated dispatcher thread, never inside the signal
//! handler. They must return promptly: a callback that blocks delays every
//! later signal.
//!
//! Signals this crate has never been asked to manage keep whatever
//! disposition the process inherited. Once managed, a signal stays caught by
//! the dispatcher's handler, and `Default` runs the default action from that
//! handler: termination and core-dump signals re-raise themselves with the
//! default action restored, stop signals stop the process, and signals whose
//! default is to be ignored are dropped. `Ignore` is likewise a caught
//! signal that is dropped, not `SIG_IGN`, so programs started afterwards do
//! not inherit it.
//!
//! A VM binds its owner to the threads that run its code with
//! [`with_thread_scope`] or [`bind_thread_scope`]; [`set_signal`] then acts
//! for whichever VM owns the calling thread. A thread with no bound owner is
//! running a VM that does not own the process's signals.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, Weak};

#[cfg(unix)]
mod unix;

/// A signal DREAM can manage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OsSignal {
    /// `SIGHUP`, hangup of the controlling terminal.
    Hup,
    /// `SIGINT`, the terminal interrupt key. `os:set_signal/2` does not accept
    /// it; the Erlang break handler owns it.
    Int,
    /// `SIGQUIT`, the terminal quit key.
    Quit,
    /// `SIGABRT`, abort.
    Abrt,
    /// `SIGALRM`, timer expiry.
    Alrm,
    /// `SIGTERM`, termination request.
    Term,
    /// `SIGUSR1`, user-defined signal 1.
    Usr1,
    /// `SIGUSR2`, user-defined signal 2.
    Usr2,
    /// `SIGCHLD`, a child process stopped or exited.
    Chld,
    /// `SIGSTOP`, which no process can catch.
    Stop,
    /// `SIGTSTP`, the terminal stop key.
    Tstp,
    /// `SIGCONT`, continue after a stop.
    Cont,
    /// `SIGWINCH`, terminal window size change.
    Winch,
    /// `SIGINFO`, terminal status request, on systems that define it.
    Info,
}

const SIGNAL_COUNT: usize = 14;

const ALL_SIGNALS: [OsSignal; SIGNAL_COUNT] = [
    OsSignal::Hup,
    OsSignal::Int,
    OsSignal::Quit,
    OsSignal::Abrt,
    OsSignal::Alrm,
    OsSignal::Term,
    OsSignal::Usr1,
    OsSignal::Usr2,
    OsSignal::Chld,
    OsSignal::Stop,
    OsSignal::Tstp,
    OsSignal::Cont,
    OsSignal::Winch,
    OsSignal::Info,
];

impl OsSignal {
    /// The lower-case Erlang atom naming this signal, such as `sigterm`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hup => "sighup",
            Self::Int => "sigint",
            Self::Quit => "sigquit",
            Self::Abrt => "sigabrt",
            Self::Alrm => "sigalrm",
            Self::Term => "sigterm",
            Self::Usr1 => "sigusr1",
            Self::Usr2 => "sigusr2",
            Self::Chld => "sigchld",
            Self::Stop => "sigstop",
            Self::Tstp => "sigtstp",
            Self::Cont => "sigcont",
            Self::Winch => "sigwinch",
            Self::Info => "siginfo",
        }
    }

    /// The signal `os:set_signal/2` accepts under `name` on this system.
    ///
    /// Returns `None` for `sigint`, which Erlang reserves for its break
    /// handler, for `siginfo` where the system has no `SIGINFO`, and for any
    /// other name.
    #[must_use]
    pub fn from_set_signal_name(name: &str) -> Option<Self> {
        let signal = ALL_SIGNALS
            .into_iter()
            .find(|signal| signal.name() == name)?;
        (signal != Self::Int && signal.exists()).then_some(signal)
    }

    /// Whether this system defines the signal.
    #[must_use]
    pub fn exists(self) -> bool {
        #[cfg(unix)]
        {
            unix::number(self).is_some()
        }
        #[cfg(not(unix))]
        {
            self != Self::Info
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// What the process does when a managed signal arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// Run the operating system's default action.
    Default,
    /// Catch the signal and drop it.
    Ignore,
    /// Pass the signal to the owner's delivery callback.
    Handle,
}

/// Why [`claim`] failed.
#[derive(Debug)]
pub enum ClaimError {
    /// Another live [`OsSignalOwner`] already holds the process's signals.
    AlreadyOwned,
    /// The signal dispatcher could not be started.
    Dispatcher(std::io::Error),
}

impl std::fmt::Display for ClaimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyOwned => f.write_str("another VM in this process already owns OS signals"),
            Self::Dispatcher(error) => write!(f, "cannot start the OS signal dispatcher: {error}"),
        }
    }
}

impl std::error::Error for ClaimError {}

/// Why a disposition or trap could not be installed.
#[derive(Debug)]
pub enum SetError {
    /// The calling thread runs no VM that owns the process's signals, or its
    /// owner has been dropped.
    NotOwner,
    /// This system cannot manage the signal.
    Unsupported(OsSignal),
    /// No process can catch the signal (`SIGSTOP`), so it cannot be trapped.
    Uncatchable(OsSignal),
    /// The operating system refused the handler.
    Install(std::io::Error),
}

impl std::fmt::Display for SetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotOwner => f.write_str("this VM does not own OS signals"),
            Self::Unsupported(signal) => write!(f, "{} cannot be managed here", signal.name()),
            Self::Uncatchable(signal) => write!(f, "{} cannot be caught", signal.name()),
            Self::Install(error) => write!(f, "cannot install a signal handler: {error}"),
        }
    }
}

impl std::error::Error for SetError {}

type Deliver = Arc<dyn Fn(OsSignal) + Send + Sync>;
type Observer = Arc<dyn Fn(OsSignal, Disposition) + Send + Sync>;

/// Runs a signal callback inside a contained panic boundary and disposes of
/// any caught panic payload without allowing a panicking payload destructor to
/// escape and terminate the dispatcher.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn invoke_isolated(f: impl FnOnce()) {
    let _caught = crate::CaughtDispatch::new();
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        && let Err(secondary) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(payload)))
        && let Err(tertiary) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(secondary)))
    {
        std::mem::forget(tertiary);
    }
}

struct TrapEntry {
    id: u64,
    signal: OsSignal,
    observer: Observer,
}

struct SignalState {
    dispositions: [Disposition; SIGNAL_COUNT],
    traps: Vec<TrapEntry>,
}

struct Owner {
    deliver: Deliver,
    state: Mutex<SignalState>,
}

impl Owner {
    fn disposition(&self, signal: OsSignal) -> Disposition {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dispositions[signal.index()]
    }

    /// Whether the signal should run its default action right now.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn takes_default(&self, signal: OsSignal) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.dispositions[signal.index()] == Disposition::Default
            && !state.traps.iter().any(|trap| trap.signal == signal)
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn dispatch(&self, signal: OsSignal) {
        // Snapshot disposition and observer membership together under one lock
        // so a trap installed during delivery cannot observe an older
        // disposition, then run each callback outside all locks and inside its
        // own panic boundary.
        let (disposition, observers) = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let disposition = state.dispositions[signal.index()];
            let observers: Vec<Observer> = state
                .traps
                .iter()
                .filter(|trap| trap.signal == signal)
                .map(|trap| Arc::clone(&trap.observer))
                .collect();
            (disposition, observers)
        };
        if disposition == Disposition::Handle {
            invoke_isolated(|| (self.deliver)(signal));
        }
        for observer in observers {
            invoke_isolated(move || observer(signal, disposition));
        }
    }
}

/// The current owner, if any. Dispatcher and claim both go through it.
static OWNER: Mutex<Weak<Owner>> = Mutex::new(Weak::new());

#[cfg_attr(not(unix), allow(dead_code))]
fn current_owner() -> Option<Arc<Owner>> {
    OWNER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .upgrade()
}

/// Claims the process's OS signals.
///
/// `deliver` receives every signal whose disposition is
/// [`Disposition::Handle`]. Every disposition starts as
/// [`Disposition::Default`].
///
/// # Errors
///
/// [`ClaimError::AlreadyOwned`] while another owner is alive, and
/// [`ClaimError::Dispatcher`] when the dispatcher thread cannot start.
pub fn claim(
    deliver: impl Fn(OsSignal) + Send + Sync + 'static,
) -> Result<OsSignalOwner, ClaimError> {
    #[cfg(unix)]
    unix::start_dispatcher().map_err(ClaimError::Dispatcher)?;
    let mut slot = OWNER.lock().unwrap_or_else(PoisonError::into_inner);
    if slot.upgrade().is_some() {
        return Err(ClaimError::AlreadyOwned);
    }
    let owner = Arc::new(Owner {
        deliver: Arc::new(deliver),
        state: Mutex::new(SignalState {
            dispositions: [Disposition::Default; SIGNAL_COUNT],
            traps: Vec::new(),
        }),
    });
    *slot = Arc::downgrade(&owner);
    Ok(OsSignalOwner { owner })
}

/// The claim on the process's OS signals.
///
/// Dropping it restores the default action of every signal it changed and
/// releases the claim for the next owner.
pub struct OsSignalOwner {
    owner: Arc<Owner>,
}

impl std::fmt::Debug for OsSignalOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OsSignalOwner").finish_non_exhaustive()
    }
}

impl OsSignalOwner {
    /// Sets what the process does when `signal` arrives.
    ///
    /// `SIGSTOP` cannot be caught; setting it records the disposition and
    /// changes nothing, as `sigaction` refuses it.
    ///
    /// # Errors
    ///
    /// [`SetError::Unsupported`] when this system cannot manage `signal`, and
    /// [`SetError::Install`] when the handler cannot be installed.
    pub fn set_disposition(
        &self,
        signal: OsSignal,
        disposition: Disposition,
    ) -> Result<(), SetError> {
        set_disposition_of(&self.owner, signal, disposition)
    }

    /// The disposition last set for `signal`.
    #[must_use]
    pub fn disposition(&self, signal: OsSignal) -> Disposition {
        self.owner.disposition(signal)
    }

    /// Calls `observer` on the dispatcher thread each time `signal` arrives,
    /// with the disposition in force, until the returned [`SignalTrap`] is
    /// dropped.
    ///
    /// A trapped signal never takes its default action, so an observer that
    /// sees [`Disposition::Default`] acts in its place. The disposition still
    /// decides whether the owner's delivery callback also runs.
    ///
    /// # Errors
    ///
    /// [`SetError::Uncatchable`] for `SIGSTOP`, [`SetError::Unsupported`] when
    /// this system cannot manage `signal`, and [`SetError::Install`] when the
    /// handler cannot be installed.
    pub fn trap(
        &self,
        signal: OsSignal,
        observer: impl Fn(OsSignal, Disposition) + Send + Sync + 'static,
    ) -> Result<SignalTrap, SetError> {
        if signal == OsSignal::Stop {
            return Err(SetError::Uncatchable(signal));
        }
        static NEXT_TRAP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_TRAP.fetch_add(1, Ordering::Relaxed);
        let observer: Observer = Arc::new(observer);
        apply(&self.owner, signal, |owner| {
            owner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .traps
                .push(TrapEntry {
                    id,
                    signal,
                    observer,
                });
        })?;
        Ok(SignalTrap {
            owner: Arc::downgrade(&self.owner),
            id,
            signal,
        })
    }

    /// A handle that binds this owner to the threads running its VM.
    #[must_use]
    pub fn scope(&self) -> OsSignalScope {
        OsSignalScope {
            owner: Arc::downgrade(&self.owner),
        }
    }
}

impl Drop for OsSignalOwner {
    fn drop(&mut self) {
        // Restore while still holding the slot, so a new owner cannot claim
        // and set a disposition that this restore would then overwrite.
        let mut slot = OWNER.lock().unwrap_or_else(PoisonError::into_inner);
        if std::ptr::eq(slot.as_ptr(), Arc::as_ptr(&self.owner)) {
            *slot = Weak::new();
            #[cfg(unix)]
            unix::restore_defaults();
        }
    }
}

/// Changes the owner's state for `signal` and makes the OS handler agree.
///
/// The `OWNER` slot stays locked from the claim check through the OS update,
/// so an owner whose claim was released concurrently cannot publish a
/// disposition or install a handler past its own teardown.
fn apply(
    owner: &Arc<Owner>,
    signal: OsSignal,
    change: impl FnOnce(&Owner),
) -> Result<(), SetError> {
    if !signal.exists() {
        return Err(SetError::Unsupported(signal));
    }
    #[cfg(unix)]
    {
        let slot = OWNER.lock().unwrap_or_else(PoisonError::into_inner);
        let result = if !slot
            .upgrade()
            .is_some_and(|current| Arc::ptr_eq(&current, owner))
        {
            Err(SetError::NotOwner)
        } else {
            unix::update(signal, || {
                change(owner);
                owner.takes_default(signal)
            })
        };
        // Release `OWNER` before returning so `change` (and any captured
        // observer state on a failed `trap`) drops outside the lock.
        drop(slot);
        result
    }
    #[cfg(not(unix))]
    {
        let _ = (owner, change);
        Err(SetError::Unsupported(signal))
    }
}

/// Observation of one signal by Rust code; dropping it ends the observation.
#[derive(Debug)]
pub struct SignalTrap {
    owner: Weak<Owner>,
    id: u64,
    signal: OsSignal,
}

impl Drop for SignalTrap {
    fn drop(&mut self) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let id = self.id;
        // Extract the removed trap entry under `OWNER`/`state` and drop its
        // observer closure only after `apply` releases every lock, so a trap
        // destructor calling `claim` or mutating signals cannot deadlock.
        let mut removed = None;
        let _ = apply(&owner, self.signal, |owner| {
            let mut state = owner.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pos) = state.traps.iter().position(|trap| trap.id == id) {
                removed = Some(state.traps.remove(pos));
            }
        });
        drop(removed);
    }
}

/// A weak reference to an [`OsSignalOwner`], bound to the threads of the VM
/// that owns the process's signals.
#[derive(Clone, Debug)]
pub struct OsSignalScope {
    owner: Weak<Owner>,
}

thread_local! {
    static THREAD_SCOPE: RefCell<Option<OsSignalScope>> = const { RefCell::new(None) };
}

/// Binds `scope` to the calling thread and returns the previous binding.
///
/// Scheduler threads bind their VM's scope when they start and clear it with
/// `None` when they stop.
pub fn bind_thread_scope(scope: Option<OsSignalScope>) -> Option<OsSignalScope> {
    THREAD_SCOPE.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), scope))
}

/// Runs `f` with `scope` bound to the calling thread, then restores the
/// previous binding, also on unwind.
pub fn with_thread_scope<R>(scope: Option<OsSignalScope>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<OsSignalScope>);
    impl Drop for Restore {
        fn drop(&mut self) {
            bind_thread_scope(self.0.take());
        }
    }
    let _restore = Restore(bind_thread_scope(scope));
    f()
}

/// Sets `signal`'s disposition for the VM bound to the calling thread.
///
/// This is `os:set_signal/2`'s effect.
///
/// # Errors
///
/// [`SetError::NotOwner`] when the calling thread's VM does not own the
/// process's signals, and otherwise as [`OsSignalOwner::set_disposition`].
pub fn set_signal(signal: OsSignal, disposition: Disposition) -> Result<(), SetError> {
    let owner = THREAD_SCOPE
        .with(|cell| {
            cell.borrow()
                .as_ref()
                .and_then(|scope| scope.owner.upgrade())
        })
        .ok_or(SetError::NotOwner)?;
    set_disposition_of(&owner, signal, disposition)
}

fn set_disposition_of(
    owner: &Arc<Owner>,
    signal: OsSignal,
    disposition: Disposition,
) -> Result<(), SetError> {
    apply(owner, signal, |owner| {
        owner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dispositions[signal.index()] = disposition;
    })
}

#[cfg(test)]
mod tests;
