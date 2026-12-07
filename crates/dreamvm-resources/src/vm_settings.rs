//! VM-owned scalar policies read by synchronous BIFs.
//!
//! These settings describe BEAM-visible behavior, not host resources. A VM
//! owns one [`VmSettings`] and installs it on its scheduler threads. The real
//! standard file descriptors and the global tracing subscriber remain
//! process-wide host services.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};

use crate::vm_services::VmServices;

/// Encoding reported by `file:native_name_encoding/0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NativeNameEncoding {
    /// Latin-1 filenames.
    Latin1 = 1,
    /// UTF-8 filenames.
    Utf8 = 2,
}

/// Handling of filenames that cannot be decoded under the active encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FilenameWarningMode {
    /// Skip and optionally warn.
    Warning = 0,
    /// Skip without warning.
    Ignore = 1,
    /// Return a translation error.
    Error = 2,
}

/// Character range used by printable-list rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PrintableRange {
    /// Latin-1 printable range.
    Latin1 = 0,
    /// Unicode printable range.
    Unicode = 1,
}

/// Mapping applied to legacy `error_logger` warning reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WarningMapMode {
    /// Preserve warning severity.
    Warning = 0,
    /// Map warnings to info.
    Info = 1,
    /// Map warnings to error.
    Error = 2,
}

/// Scalar settings belonging to one VM.
pub struct VmSettings {
    native_name_encoding: AtomicU8,
    filename_warning_mode: AtomicU8,
    printable_range: AtomicU8,
    warning_map: AtomicU8,
}

impl Default for VmSettings {
    fn default() -> Self {
        Self::new()
    }
}

impl VmSettings {
    /// Construct settings with OTP defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            // 0 means no filename override; the file BIF performs its locale
            // fallback when it observes `None`.
            native_name_encoding: AtomicU8::new(0),
            filename_warning_mode: AtomicU8::new(FilenameWarningMode::Warning as u8),
            printable_range: AtomicU8::new(PrintableRange::Latin1 as u8),
            warning_map: AtomicU8::new(WarningMapMode::Warning as u8),
        }
    }

    /// Set or clear the filename encoding override.
    pub fn set_native_name_encoding(&self, encoding: Option<NativeNameEncoding>) {
        self.native_name_encoding
            .store(encoding.map_or(0, |value| value as u8), Ordering::Relaxed);
    }

    #[must_use]
    /// Return the filename encoding override, or `None` for locale detection.
    pub fn native_name_encoding(&self) -> Option<NativeNameEncoding> {
        match self.native_name_encoding.load(Ordering::Relaxed) {
            1 => Some(NativeNameEncoding::Latin1),
            2 => Some(NativeNameEncoding::Utf8),
            _ => None,
        }
    }

    /// Set the filename translation warning policy.
    pub fn set_filename_warning_mode(&self, mode: Option<FilenameWarningMode>) {
        self.filename_warning_mode.store(
            mode.unwrap_or(FilenameWarningMode::Warning) as u8,
            Ordering::Relaxed,
        );
    }

    #[must_use]
    /// Return the filename translation warning policy.
    pub fn filename_warning_mode(&self) -> FilenameWarningMode {
        match self.filename_warning_mode.load(Ordering::Relaxed) {
            1 => FilenameWarningMode::Ignore,
            2 => FilenameWarningMode::Error,
            _ => FilenameWarningMode::Warning,
        }
    }

    /// Set the printable character range.
    pub fn set_printable_range(&self, range: PrintableRange) {
        self.printable_range.store(range as u8, Ordering::Relaxed);
    }

    #[must_use]
    /// Return the printable character range.
    pub fn printable_range(&self) -> PrintableRange {
        match self.printable_range.load(Ordering::Relaxed) {
            1 => PrintableRange::Unicode,
            _ => PrintableRange::Latin1,
        }
    }

    /// Set the legacy warning severity mapping.
    pub fn set_warning_map(&self, mode: WarningMapMode) {
        self.warning_map.store(mode as u8, Ordering::Relaxed);
    }

    #[must_use]
    /// Return the legacy warning severity mapping.
    pub fn warning_map(&self) -> WarningMapMode {
        match self.warning_map.load(Ordering::Relaxed) {
            1 => WarningMapMode::Info,
            2 => WarningMapMode::Error,
            _ => WarningMapMode::Warning,
        }
    }
}

/// Per-VM shutdown callback invoked by `'__dreamvm_host':halt_vm/1`.
pub type VmHaltCallback = Arc<dyn Fn(i32) + Send + Sync>;

/// The state one VM instance owns for the BIF and host code running on its
/// behalf: scalar settings, services such as the logging bridge, OS-monitor
/// state, socket-wire accounting, and the `os:*` environment table.
///
/// A composition creates one `VmContext` per VM and [installs](install) it on
/// every thread that runs that VM's code, so several VMs can share a process
/// without seeing each other's settings or environment.
pub struct VmContext {
    settings: Arc<VmSettings>,
    services: Arc<VmServices>,
    os_monitor: Arc<crate::os_monitor::OsMonitorState>,
    io_accounting: Arc<crate::io_accounting::IoAccounting>,
    env: Arc<crate::env_store::EnvStore>,
    owners: Arc<crate::core_resource::CoreResourceOwnerRegistry>,
    halt_callback: OnceLock<VmHaltCallback>,
}

impl std::fmt::Debug for VmContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VmContext").finish_non_exhaustive()
    }
}

impl VmContext {
    /// A fresh context with OTP-default settings and `env` as the VM's
    /// environment table.
    #[must_use]
    pub fn new(env: Arc<crate::env_store::EnvStore>) -> Arc<Self> {
        Self::with_owners(
            env,
            Arc::new(crate::core_resource::CoreResourceOwnerRegistry::new()),
        )
    }

    /// Construct a context sharing an explicit [`crate::core_resource::CoreResourceOwnerRegistry`].
    #[must_use]
    pub fn with_owners(
        env: Arc<crate::env_store::EnvStore>,
        owners: Arc<crate::core_resource::CoreResourceOwnerRegistry>,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings: Arc::new(VmSettings::new()),
            services: Arc::new(VmServices::new()),
            os_monitor: Arc::new(crate::os_monitor::OsMonitorState::default()),
            io_accounting: Arc::new(crate::io_accounting::IoAccounting::default()),
            env,
            owners,
            halt_callback: OnceLock::new(),
        })
    }

    /// Register the host callback invoked when BEAM code halts this VM.
    pub fn set_halt_callback(&self, cb: VmHaltCallback) {
        let _ = self.halt_callback.set(cb);
    }

    /// The VM's resource owner registry.
    #[must_use]
    pub fn owners(&self) -> &Arc<crate::core_resource::CoreResourceOwnerRegistry> {
        &self.owners
    }

    /// The VM's scalar settings.
    #[must_use]
    pub fn settings(&self) -> &Arc<VmSettings> {
        &self.settings
    }

    /// The VM's service set.
    #[must_use]
    pub fn services(&self) -> &Arc<VmServices> {
        &self.services
    }

    /// The VM's environment table, which `os:*` reads and writes and every
    /// child process starts from.
    #[must_use]
    pub fn env(&self) -> &Arc<crate::env_store::EnvStore> {
        &self.env
    }
}

/// One thread's installed context and the [`enter`] scopes open on it.
///
/// Methods return the context they displace: dropping one can run host code
/// that reads this state again, so the caller drops it after the borrow ends.
struct TlsContextState {
    current: Option<Arc<VmContext>>,
    /// Open scopes, outermost first: each guard's token and the context its
    /// drop restores.
    frames: Vec<(u64, Option<Arc<VmContext>>)>,
    next_token: u64,
}

impl TlsContextState {
    const fn new() -> Self {
        Self {
            current: None,
            frames: Vec::new(),
            next_token: 0,
        }
    }

    fn enter(&mut self, context: Arc<VmContext>) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        let previous = self.current.replace(context);
        self.frames.push((token, previous));
        token
    }

    fn exit(&mut self, token: u64) -> Option<Arc<VmContext>> {
        let index = self.frames.iter().rposition(|(open, _)| *open == token)?;
        let (_, previous) = self.frames.remove(index);
        // With a scope still open inside this one, that scope now restores what
        // this one would have, and the installed context stays.
        let restored_by = match self.frames.get_mut(index) {
            Some((_, inner_previous)) => inner_previous,
            None => &mut self.current,
        };
        core::mem::replace(restored_by, previous)
    }
}

thread_local! {
    static CURRENT: RefCell<TlsContextState> = const { RefCell::new(TlsContextState::new()) };
    static STANDALONE_OS_MONITOR: crate::os_monitor::OsMonitorState =
        crate::os_monitor::OsMonitorState::default();
}

// Compatibility state for direct synchronous-BIF tests that do not construct
// a scheduler. Runtime composition never treats this as a VM ownership root.
static FALLBACK: OnceLock<Arc<VmSettings>> = OnceLock::new();

/// Install `context` as the VM executing on this thread, returning the one it
/// replaces. Scheduler, port, and pool threads install their VM's context
/// when they start work for it and restore the previous value afterwards.
///
/// # Panics
///
/// When called from inside a [`with_current_services`] callback on the same
/// thread, which still borrows the installed context.
pub fn install(context: Option<Arc<VmContext>>) -> Option<Arc<VmContext>> {
    with_state_mut(|state| core::mem::replace(&mut state.current, context))
}

fn with_state_mut<R>(f: impl FnOnce(&mut TlsContextState) -> R) -> R {
    CURRENT.with(|slot| {
        let mut state = slot
            .try_borrow_mut()
            .expect("a VM context cannot be installed while a services callback borrows it");
        f(&mut state)
    })
}

/// Install `context` on this thread until the returned guard drops, which
/// restores the previous context, including during unwinding.
///
/// Guards normally drop innermost first. If an outer guard drops while an inner
/// one is open, the inner context stays installed, and the inner guard then
/// restores what the outer guard would have.
///
/// # Panics
///
/// As [`install`].
#[must_use = "the context is uninstalled when the guard drops"]
pub fn enter(context: Arc<VmContext>) -> ContextGuard {
    ContextGuard {
        token: with_state_mut(|state| state.enter(context)),
        _not_send: PhantomData,
    }
}

/// Restores the previously installed context when dropped; see [`enter`].
///
/// The guard restores the thread that entered, so it cannot move to another
/// thread:
///
/// ```compile_fail
/// use std::sync::Arc;
/// use dreamvm_resources::{env_store::EnvStore, vm_settings};
///
/// let context = vm_settings::VmContext::new(Arc::new(EnvStore::from_pairs::<_, &str, &str>([])));
/// let guard = vm_settings::enter(context);
/// std::thread::spawn(move || drop(guard));
/// ```
pub struct ContextGuard {
    token: u64,
    _not_send: PhantomData<*const ()>,
}

impl Drop for ContextGuard {
    fn drop(&mut self) {
        let displaced = with_state_mut(|state| state.exit(self.token));
        drop(displaced);
    }
}

/// The context installed on this thread, for handing to another thread that
/// works on the same VM's behalf.
#[must_use]
pub fn current_context() -> Option<Arc<VmContext>> {
    CURRENT.with(|slot| slot.borrow().current.clone())
}

/// Run `f` against the current VM's scalar settings.
///
/// This is the synchronous BIF read path; [`install`] sets the context. Only
/// scalar settings use the process-wide fallback; it exists for direct
/// standalone tests. `f` runs after the installed context is released, so it
/// may enter another VM or drop a context guard.
pub fn with_current_or_fallback<R>(f: impl FnOnce(&VmSettings) -> R) -> R {
    match current() {
        Some(settings) => f(&settings),
        None => f(fallback_ref()),
    }
}

/// Borrow the service set installed for the current VM.
///
/// Unlike scalar BIF compatibility reads, services have no process-global
/// fallback: an unscoped host thread does not belong to an arbitrary VM.
///
/// The context stays borrowed while `f` runs, so `f` must not call
/// [`install`] or [`enter`]; that call panics. Clone what `f` needs with
/// [`current_services`] instead when it may enter another VM.
pub fn with_current_services<R>(f: impl FnOnce(Option<&VmServices>) -> R) -> R {
    CURRENT.with(|slot| {
        let state = slot.borrow();
        f(state
            .current
            .as_ref()
            .map(|current| current.services.as_ref()))
    })
}

/// Borrow the OS-monitor state installed for the current VM.
///
/// Direct unit tests without a scheduler use a typed per-thread fallback.
/// `f` runs after the installed context is released, so it may enter
/// another VM.
pub fn with_current_os_monitor<R>(f: impl FnOnce(&crate::os_monitor::OsMonitorState) -> R) -> R {
    let installed = CURRENT.with(|slot| {
        slot.borrow()
            .current
            .as_ref()
            .map(|current| Arc::clone(&current.os_monitor))
    });
    match installed {
        Some(state) => f(&state),
        None => STANDALONE_OS_MONITOR.with(f),
    }
}

/// Clone the socket-I/O accounting handle installed for the current VM.
#[doc(hidden)]
#[must_use]
pub fn current_io_accounting() -> Option<Arc<crate::io_accounting::IoAccounting>> {
    CURRENT.with(|slot| {
        slot.borrow()
            .current
            .as_ref()
            .map(|current| Arc::clone(&current.io_accounting))
    })
}

/// Return the installed settings handle, if any.
#[doc(hidden)]
#[must_use]
pub fn current() -> Option<Arc<VmSettings>> {
    CURRENT.with(|slot| {
        slot.borrow()
            .current
            .as_ref()
            .map(|current| Arc::clone(&current.settings))
    })
}

/// Return the installed service set, if any.
#[doc(hidden)]
#[must_use]
pub fn current_services() -> Option<Arc<VmServices>> {
    CURRENT.with(|slot| {
        slot.borrow()
            .current
            .as_ref()
            .map(|current| Arc::clone(&current.services))
    })
}

/// Return the halt callback installed for the current VM, if any.
#[doc(hidden)]
#[must_use]
pub fn current_halt_callback() -> Option<VmHaltCallback> {
    CURRENT.with(|slot| {
        slot.borrow()
            .current
            .as_ref()
            .and_then(|current| current.halt_callback.get().cloned())
    })
}

fn fallback_ref() -> &'static VmSettings {
    FALLBACK
        .get_or_init(|| Arc::new(VmSettings::new()))
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env_store::EnvStore;

    fn context() -> Arc<VmContext> {
        VmContext::new(Arc::new(EnvStore::from_pairs::<_, &str, &str>([])))
    }

    #[test]
    fn installed_contexts_keep_settings_and_environment_apart() {
        let first = context();
        let second = context();
        {
            let _entered = enter(Arc::clone(&first));
            with_current_or_fallback(|settings| {
                settings.set_native_name_encoding(Some(NativeNameEncoding::Latin1));
            });
            crate::env_store::with_current(|env| env.put("KEY", "first"));
        }
        let worker = std::thread::spawn({
            let second = Arc::clone(&second);
            move || {
                let _entered = enter(second);
                (
                    with_current_or_fallback(VmSettings::native_name_encoding),
                    crate::env_store::with_current(|env| env.get("KEY")),
                )
            }
        });
        assert_eq!(worker.join().unwrap(), (None, None));
        assert_eq!(
            first.settings().native_name_encoding(),
            Some(NativeNameEncoding::Latin1)
        );
        assert_eq!(first.env().get("KEY").as_deref(), Some("first".as_ref()));
        assert!(
            current_context().is_none(),
            "the guard restored the empty slot"
        );
    }

    #[test]
    fn an_os_monitor_callback_can_enter_another_vm() {
        let first = context();
        let second = context();
        let _entered = enter(Arc::clone(&first));
        with_current_os_monitor(|_| {
            let _nested = enter(Arc::clone(&second));
            assert!(current_context().is_some_and(|current| Arc::ptr_eq(&current, &second)));
        });
        assert!(current_context().is_some_and(|current| Arc::ptr_eq(&current, &first)));
    }

    /// A settings callback that retires the caller's guard restores the
    /// context the guard replaced.
    #[test]
    fn a_settings_callback_can_drop_a_context_guard() {
        let guard = enter(context());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_current_or_fallback(move |_| drop(guard));
        }));
        assert!(outcome.is_ok(), "dropping the guard must not panic");
        assert!(
            current_context().is_none(),
            "the guard restored the empty slot"
        );
    }

    /// A settings callback that enters another VM and then panics leaves the
    /// original context installed once the panic is caught.
    #[test]
    fn a_panicking_settings_callback_restores_the_entered_context() {
        let first = context();
        let _entered = enter(Arc::clone(&first));
        let caught = std::panic::catch_unwind(|| {
            with_current_or_fallback(|_| {
                let _nested = enter(context());
                panic!("callback failed");
            })
        });
        assert!(caught.is_err());
        assert!(current_context().is_some_and(|current| Arc::ptr_eq(&current, &first)));
    }

    fn is_current(context: &Arc<VmContext>) -> bool {
        current_context().is_some_and(|current| Arc::ptr_eq(&current, context))
    }

    #[test]
    fn guards_dropped_out_of_order_keep_the_innermost_open_context() {
        let contexts = [context(), context(), context()];
        let [outer, middle, inner] = contexts
            .each_ref()
            .map(|context| enter(Arc::clone(context)));

        drop(outer);
        assert!(is_current(&contexts[2]), "two inner guards are still open");
        drop(inner);
        assert!(is_current(&contexts[1]));
        drop(middle);
        assert!(current_context().is_none());
        for context in &contexts {
            assert_eq!(Arc::strong_count(context), 1, "no scope kept its context");
        }
    }

    #[test]
    fn a_guard_restores_past_a_context_installed_inside_it() {
        let outer = context();
        let _outer = enter(Arc::clone(&outer));
        let entered = enter(context());
        let replaced = install(Some(context()));
        assert!(replaced.is_some());
        drop(entered);
        assert!(is_current(&outer));
    }

    /// Dropping a context's last handle runs host code, which may use the
    /// thread's context again.
    #[test]
    fn a_context_dropped_by_a_guard_can_use_the_thread_context() {
        struct EntersOnDrop(Arc<AtomicU8>);

        impl Drop for EntersOnDrop {
            fn drop(&mut self) {
                let other = context();
                let _entered = enter(Arc::clone(&other));
                assert!(is_current(&other));
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        fn watched(dropped: &Arc<AtomicU8>) -> Arc<VmContext> {
            let context = context();
            let on_drop = EntersOnDrop(Arc::clone(dropped));
            context.set_halt_callback(Arc::new(move |_| {
                let _ = &on_drop;
            }));
            context
        }

        let dropped = Arc::new(AtomicU8::new(0));
        let outer = enter(watched(&dropped));
        let inner = enter(watched(&dropped));
        // Out of order: the inner scope held the outer context's last handle.
        drop(outer);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        drop(inner);
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
        assert!(current_context().is_none());
    }
}
