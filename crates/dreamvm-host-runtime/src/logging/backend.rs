#![forbid(unsafe_code)]
//! VM-owned logging state and the bridge to the host's `tracing` subscriber.
//!
//! [`Backend::emit`] runs synchronously on the caller's thread: it stores the
//! event, invokes Rust extension handlers, and emits a `tracing` event. OTP's
//! logger and its handlers remain responsible for BEAM-side filtering and
//! dispatch before an event reaches this backend.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use arc_swap::ArcSwap;

use crate::logging::event::LogEvent;
use crate::logging::level::{Level, Threshold};
use crate::logging::ring::{DEFAULT_CAPACITY, RingBuffer};

#[derive(Clone, Default)]
struct FilterConfig {
    primary: Threshold,
    module_levels: HashMap<String, Threshold>,
}

/// Mutable logging state belonging to one VM.
pub struct Backend {
    /// Atomically published primary and per-module filtering configuration.
    filter: ArcSwap<FilterConfig>,
    /// Serializes rare filter snapshot replacements.
    filter_writer: Mutex<()>,
    /// The bounded ring buffer of recent rendered events.
    ring: Mutex<RingBuffer>,
    /// Rust-side additional handlers attached to this VM.
    /// Each handler's id is read once at registration, and [`Self::emit`]
    /// calls a snapshot of the list, so no embedder code runs while the lock
    /// is held.
    handlers: RwLock<Vec<HandlerEntry>>,
}

/// A registered handler and the id it reported at registration.
type HandlerEntry = (String, Arc<dyn crate::logging::handler::LogHandler>);

impl Backend {
    /// Construct a backend with OTP's default threshold and a ring buffer holding
    /// `capacity` events, at least one. [`Backend::default`] uses the default capacity.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Backend {
            filter: ArcSwap::from_pointee(FilterConfig::default()),
            filter_writer: Mutex::new(()),
            ring: Mutex::new(RingBuffer::with_capacity(capacity)),
            handlers: RwLock::new(Vec::new()),
        }
    }

    /// Configure this backend's ring capacity and primary threshold.
    ///
    /// # Panics
    ///
    /// Panics if the internal filter-writer or ring-buffer mutex is
    /// poisoned, i.e. another thread holding one of them panicked earlier.
    /// This method never panics while holding either lock itself.
    pub fn configure(&self, capacity: usize, primary: Threshold) {
        self.update_filter(|filter| filter.primary = primary);
        let mut ring = self.ring.lock().expect("logger ring lock poisoned");
        if ring.capacity() != capacity.max(1) {
            *ring = RingBuffer::with_capacity(capacity);
        }
    }

    /// Set this VM's primary threshold.
    pub fn set_primary_level(&self, level: Threshold) {
        self.update_filter(|filter| filter.primary = level);
    }

    /// Return this VM's primary threshold.
    #[must_use]
    pub fn primary_level(&self) -> Threshold {
        self.filter.load().primary
    }

    /// Set a per-module threshold override.
    pub fn set_module_level(&self, module: &str, level: Threshold) {
        self.update_filter(|filter| {
            filter.module_levels.insert(module.to_string(), level);
        });
    }

    /// Return whether `level` passes this VM's effective threshold.
    #[must_use]
    pub fn allow(&self, level: Level, module: Option<&str>) -> bool {
        let filter = self.filter.load();
        let threshold = module
            .and_then(|module| filter.module_levels.get(module).copied())
            .unwrap_or(filter.primary);
        threshold.allows(level)
    }

    fn update_filter(&self, update: impl FnOnce(&mut FilterConfig)) {
        let _writer = self
            .filter_writer
            .lock()
            .expect("logger filter writer lock poisoned");
        let mut next = self.filter.load_full().as_ref().clone();
        update(&mut next);
        self.filter.store(Arc::new(next));
    }

    /// Register or replace an additional Rust-side handler.
    ///
    /// A panic in the replaced handler's `Drop` propagates to the caller after
    /// the registry lock is released, so it does not disable logging.
    pub fn add_handler(&self, handler: Box<dyn crate::logging::handler::LogHandler>) {
        let id = handler.id().to_string();
        let handler = Arc::from(handler);
        let replaced = {
            let mut handlers = self.handlers_write();
            match handlers.iter_mut().find(|(candidate, _)| *candidate == id) {
                Some((_, slot)) => Some(std::mem::replace(slot, handler)),
                None => {
                    handlers.push((id, handler));
                    None
                }
            }
        };
        drop(replaced);
    }

    /// Remove an additional handler by id.
    ///
    /// A panic in a removed handler's `Drop` propagates to the caller after
    /// the registry lock is released, so it does not disable logging.
    pub fn remove_handler(&self, id: &str) -> bool {
        let removed: Vec<_> = {
            let mut handlers = self.handlers_write();
            let (removed, kept) = std::mem::take(&mut *handlers)
                .into_iter()
                .partition(|(candidate, _)| candidate == id);
            *handlers = kept;
            removed
        };
        let found = !removed.is_empty();
        drop(removed);
        found
    }

    /// Return the number of additional handlers attached to this VM.
    #[must_use]
    pub fn handler_count(&self) -> usize {
        self.handlers_read().len()
    }

    // The guarded value is a plain `Vec` that every section edits only with
    // container operations, so a poisoned lock still holds a whole registry.
    fn handlers_read(&self) -> std::sync::RwLockReadGuard<'_, Vec<HandlerEntry>> {
        self.handlers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn handlers_write(&self) -> std::sync::RwLockWriteGuard<'_, Vec<HandlerEntry>> {
        self.handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Emit an event through this VM's handlers, ring, and host broker.
    ///
    /// Handlers run on a snapshot of the registry, so a handler may add or
    /// remove handlers, itself included; the change applies from the next
    /// event.
    ///
    /// # Panics
    ///
    /// Panics if the ring-buffer lock is poisoned, i.e. another thread
    /// holding it panicked earlier. This method never panics while holding
    /// the lock itself.
    pub fn emit(&self, event: LogEvent) {
        thread_local! {
            static IN_EMIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        struct EmitGuard;
        impl Drop for EmitGuard {
            fn drop(&mut self) {
                IN_EMIT.with(|flag| flag.set(false));
            }
        }
        if IN_EMIT.with(|flag| flag.replace(true)) {
            return;
        }
        let _guard = EmitGuard;
        bridge_to_tracing(&event);
        let handlers: Vec<_> = self
            .handlers_read()
            .iter()
            .map(|(_, handler)| Arc::clone(handler))
            .collect();
        for handler in handlers {
            handler.handle(&event);
        }
        self.ring
            .lock()
            .expect("logger ring lock poisoned")
            .push(event);
    }

    /// Snapshot recent events oldest-first.
    ///
    /// # Panics
    ///
    /// Panics if the internal ring-buffer mutex is poisoned, i.e. another
    /// thread holding it panicked earlier. This method never panics while
    /// holding the lock itself.
    #[must_use]
    pub fn recent_events(&self) -> Vec<LogEvent> {
        self.ring
            .lock()
            .expect("logger ring lock poisoned")
            .snapshot()
    }

    /// Return the number of buffered events.
    ///
    /// # Panics
    ///
    /// Panics if the internal ring-buffer mutex is poisoned, i.e. another
    /// thread holding it panicked earlier. This method never panics while
    /// holding the lock itself.
    #[must_use]
    pub fn buffered_count(&self) -> usize {
        self.ring.lock().expect("logger ring lock poisoned").len()
    }
}

impl Default for Backend {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }
}

/// Installs a fresh backend as the logging service of `context`, a VM's
/// newly built context.
#[cfg(any(test, feature = "beam-core"))]
pub(crate) fn install_vm_backend(context: &dreamvm_resources::vm_settings::VmContext) {
    let _ = context
        .services()
        .install_logging(Arc::new(Backend::default()));
}

/// The backend of the VM this thread is running, if any.
///
/// It is resolved before any logging work runs, so a `tracing` subscriber or
/// handler that enters another VM's context does not meet this thread's
/// context still borrowed.
fn current_backend() -> Option<Arc<Backend>> {
    dreamvm_resources::vm_settings::with_current_services(|services| {
        services.and_then(dreamvm_resources::vm_services::VmServices::logging_arc::<Backend>)
    })
}

/// Runs `f` against the backend of the VM this thread is running, if any.
pub(crate) fn with_backend<R>(f: impl FnOnce(&Backend) -> R) -> Option<R> {
    current_backend().map(|backend| f(&backend))
}

/// (Re)configure the current VM backend's ring-buffer capacity and level.
///
/// Reconfiguration replaces this VM's ring when the capacity changes, dropping
/// its buffered events. Composition roots should therefore call it before the
/// VM starts producing logs. On a thread that runs no VM this does nothing.
pub fn configure(capacity: usize, primary: Threshold) {
    let _ = with_backend(|backend| backend.configure(capacity, primary));
}

/// Set the current VM's primary level threshold (`logger:set_primary_config`'s
/// level knob). On a thread that runs no VM this does nothing.
pub fn set_primary_level(level: Threshold) {
    let _ = with_backend(|backend| backend.set_primary_level(level));
}

/// The current VM's primary level threshold, or the default threshold on a
/// thread that runs no VM.
pub fn primary_level() -> Threshold {
    with_backend(Backend::primary_level).unwrap_or_default()
}

/// Set a per-module level override (`logger:set_module_level/2`) on the
/// current VM. On a thread that runs no VM this does nothing.
///
/// A later set for the same module replaces the earlier one.
pub fn set_module_level(module: &str, level: Threshold) {
    let _ = with_backend(|backend| backend.set_module_level(module, level));
}

/// The `logger:allow/2` hot-gate.
///
/// Returns `true` iff an event at `level` from `module` would pass the current
/// VM's effective threshold. This is consulted *before* the message is
/// rendered: a below-threshold log reads the current VM's filter snapshot and
/// any per-module override, compares levels, and never renders the message,
/// matching OTP's `?DO_LOG` short-circuit (`logger.hrl`), where
/// `allow/2` returning `false` skips the whole `macro_log` call. On a thread
/// that runs no VM it returns `true` and leaves filtering to the `tracing`
/// subscriber.
///
/// Implements OTP's `less_or_equal_level/2` comparison.
pub fn allow(level: Level, module: Option<&str>) -> bool {
    with_backend(|backend| backend.allow(level, module)).unwrap_or(true)
}

/// Emit an already-constructed [`LogEvent`]: push it to the current VM's ring
/// buffer and handlers, and bridge it to `tracing`. On a thread that runs no
/// VM the event goes to `tracing` only.
///
/// The caller is responsible for the [`allow`] gate; `emit` does not re-check
/// it (the gate runs before rendering, `emit` runs after), so the expensive
/// render only happens for events that passed.
pub fn emit(event: LogEvent) {
    match current_backend() {
        Some(backend) => backend.emit(event),
        None => bridge_to_tracing(&event),
    }
}

/// A snapshot of the current VM's recent log events (oldest-first), empty on a
/// thread that runs no VM. From another thread, read the VM's own [`Backend`]
/// through [`Vm::logging_backend`](crate::Vm::logging_backend) or
/// [`VmIsolate::logging_backend`](crate::core_vm::VmIsolate::logging_backend).
///
/// Returns owned clones so the caller does not hold the ring lock.
pub fn recent_events() -> Vec<LogEvent> {
    with_backend(Backend::recent_events).unwrap_or_default()
}

/// The number of events the current VM's ring holds, `0` on a thread that runs
/// no VM.
pub fn buffered_count() -> usize {
    with_backend(Backend::buffered_count).unwrap_or(0)
}

/// Emit a `tracing` event for a log event, applying the 8 -> 5 level map and
/// preserving the original OTP level as the `otp.level` field.
///
/// `tracing`'s `event!` macro requires a compile-time-constant level, so the
/// five target levels are dispatched explicitly. The original OTP severity, the
/// message, and the flattened metadata travel as structured fields.
struct FormatMeta<'a>(&'a [(String, String)]);

impl std::fmt::Display for FormatMeta<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, (k, v)) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{k}={v}")?;
        }
        Ok(())
    }
}

fn bridge_to_tracing(event: &LogEvent) {
    let otp_level = event.level.atom_name();
    let msg = event.message.as_str();
    // Render the metadata on demand as a compact string field via Display.
    let meta = FormatMeta(&event.meta);
    match event.level.to_tracing() {
        tracing::Level::ERROR => {
            tracing::error!(otp.level = otp_level, otp.meta = %meta, "{msg}")
        }
        tracing::Level::WARN => {
            tracing::warn!(otp.level = otp_level, otp.meta = %meta, "{msg}")
        }
        tracing::Level::INFO => {
            tracing::info!(otp.level = otp_level, otp.meta = %meta, "{msg}")
        }
        tracing::Level::DEBUG => {
            tracing::debug!(otp.level = otp_level, otp.meta = %meta, "{msg}")
        }
        // TRACE is unused by the OTP mapping; route any future use there
        // defensively rather than dropping the event.
        tracing::Level::TRACE => {
            tracing::trace!(otp.level = otp_level, otp.meta = %meta, "{msg}")
        }
    }
}

/// Forward an unscoped host event only to the process-global tracing broker.
///
/// Host events without an explicit VM backend never enter a VM ring or handler
/// registry.
pub(crate) fn emit_host(event: &LogEvent) {
    bridge_to_tracing(event);
}

/// Installs a VM context with a fresh backend on this test thread until the
/// guard drops, as a VM's scheduler thread runs with its VM's context.
#[cfg(test)]
pub(crate) fn enter_test_vm() -> dreamvm_resources::vm_settings::ContextGuard {
    let context = dreamvm_resources::vm_settings::VmContext::new(Arc::new(
        dreamvm_resources::env_store::EnvStore::from_pairs::<_, &str, &str>([]),
    ));
    install_vm_backend(&context);
    dreamvm_resources::vm_settings::enter(context)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Direct unit tests stand in for a VM's scheduler thread with
    // `enter_test_vm`.

    #[test]
    fn allow_uses_primary_threshold() {
        let _vm = enter_test_vm();
        set_primary_level(Threshold::Level(Level::Notice));
        assert!(allow(Level::Error, None));
        assert!(allow(Level::Notice, None));
        assert!(!allow(Level::Info, None));
        assert!(!allow(Level::Debug, None));
    }

    #[test]
    fn module_override_takes_precedence() {
        let _vm = enter_test_vm();
        set_primary_level(Threshold::Level(Level::Error));
        // Module set to debug: now info/debug from that module pass even though
        // primary is error.
        set_module_level("chatty_mod", Threshold::Level(Level::Debug));
        assert!(allow(Level::Debug, Some("chatty_mod")));
        // A different module still follows primary (error).
        assert!(!allow(Level::Info, Some("quiet_mod")));
        assert!(!allow(Level::Info, None));
    }

    #[test]
    fn concurrent_filter_updates_publish_one_complete_snapshot() {
        const MODULES: usize = 32;

        let backend = Arc::new(Backend::new(1));
        backend.set_primary_level(Threshold::None);
        let writers: Vec<_> = (0..MODULES)
            .map(|index| {
                let backend = Arc::clone(&backend);
                std::thread::spawn(move || {
                    backend.set_module_level(&format!("module_{index}"), Threshold::All);
                })
            })
            .collect();
        for writer in writers {
            writer.join().expect("filter writer");
        }

        assert!(!backend.allow(Level::Emergency, Some("missing")));
        for index in 0..MODULES {
            assert!(backend.allow(Level::Debug, Some(&format!("module_{index}"))));
        }
    }

    #[test]
    fn a_handler_may_remove_itself_while_it_handles_an_event() {
        use crate::logging::handler::LogHandler;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct SelfRemoving {
            backend: Arc<Backend>,
            calls: Arc<AtomicUsize>,
        }
        impl LogHandler for SelfRemoving {
            fn id(&self) -> &str {
                "self-removing"
            }
            fn handle(&self, _event: &LogEvent) {
                self.calls.fetch_add(1, Ordering::SeqCst);
                assert!(self.backend.remove_handler("self-removing"));
            }
        }

        let backend = Arc::new(Backend::new(8));
        let calls = Arc::new(AtomicUsize::new(0));
        backend.add_handler(Box::new(SelfRemoving {
            backend: Arc::clone(&backend),
            calls: Arc::clone(&calls),
        }));
        // Dispatch runs on a registry snapshot, so the removal does not wait for
        // the lock that dispatch would otherwise hold. A deadlock shows up as
        // the timeout, not as a hung suite.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let emitting = Arc::clone(&backend);
        std::thread::spawn(move || {
            emitting.emit(LogEvent::new(Level::Error, "once", Vec::new()));
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("emit completed while a handler removed itself");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.handler_count(), 0);
    }

    #[test]
    fn emit_appends_to_ring() {
        const MARKER: &str = "ring-test-marker-b9e2";
        let _vm = enter_test_vm();
        emit(LogEvent::new(Level::Error, MARKER, Vec::new()));
        let found = recent_events().iter().any(|e| e.message == MARKER);
        assert!(found, "emitted event should be readable from the ring");
    }

    #[test]
    fn a_thread_without_a_vm_keeps_no_log_state() {
        emit(LogEvent::new(
            Level::Error,
            "off-vm-marker-41d7",
            Vec::new(),
        ));
        set_primary_level(Threshold::None);
        assert!(recent_events().is_empty());
        assert_eq!(buffered_count(), 0);
        assert_eq!(primary_level(), Threshold::default());
        assert!(allow(Level::Debug, None), "tracing filters off-VM events");
    }

    // --- tracing bridge capture ---------------------------------------------
    //
    // A scoped test subscriber (installed via `with_default`, so it does not
    // touch the process-global subscriber the CLI installs) captures the events
    // `emit` bridges to `tracing`, proving the 8 -> 5 level map and the
    // `otp.level` field preservation.

    use std::sync::{Arc, Mutex as StdMutex};
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    #[derive(Default, Debug)]
    struct Captured {
        tracing_level: Option<tracing::Level>,
        otp_level: Option<String>,
        message: Option<String>,
    }

    struct CapturingSubscriber {
        out: Arc<StdMutex<Vec<Captured>>>,
    }

    struct FieldVisitor {
        cap: Captured,
    }

    impl Visit for FieldVisitor {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let rendered = format!("{value:?}");
            match field.name() {
                "message" => self.cap.message = Some(rendered.trim_matches('"').to_string()),
                "otp.level" => self.cap.otp_level = Some(rendered.trim_matches('"').to_string()),
                _ => {}
            }
        }
    }

    impl Subscriber for CapturingSubscriber {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        // Report TRACE so the GLOBAL max-level gate (the fast-path `event!`
        // macro checks before consulting any dispatcher) admits ERROR/WARN/INFO
        // events. Without this the process-wide MAX_LEVEL stays OFF (no global
        // subscriber installed in the lib-test process) and `event!`
        // short-circuits, so the scoped `with_default` subscriber never sees the
        // events -- the real cause of the former ~1/30 `left: 2` flake.
        fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
            Some(tracing::level_filters::LevelFilter::TRACE)
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut visitor = FieldVisitor {
                cap: Captured {
                    tracing_level: Some(*event.metadata().level()),
                    ..Captured::default()
                },
            };
            event.record(&mut visitor);
            self.out.lock().expect("capture lock").push(visitor.cap);
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    #[test]
    fn bridge_maps_levels_and_preserves_otp_level_field() {
        // Why a PROCESS-GLOBAL subscriber (not `with_default`):
        //
        // The `event!` macro has a fast-path that checks the process-wide
        // MAX_LEVEL gate BEFORE consulting any dispatcher. MAX_LEVEL is only
        // raised by a GLOBAL subscriber's `max_level_hint` (a thread-local
        // `with_default` does NOT update it -- `rebuild_interest_cache` walks
        // the global dispatcher, not the thread-local one). With no global
        // subscriber, MAX_LEVEL stays OFF and the macro silently drops events
        // before the scoped subscriber is ever asked -- the real cause of the
        // former ~1/30 `left: 2` flake (a mutex could never fix it).
        //
        // So we install the capturing subscriber as the global default, which
        // sets MAX_LEVEL to its TRACE `max_level_hint`. This is sound because
        // this is the ONLY test in the process that touches the tracing global:
        // `subscriber::second_init_is_a_no_op` (the only other global-subscriber
        // installer) is `#[ignore]`d out of the default run. `set_global_default`
        // is process-permanent and single-shot; the capturing subscriber is
        // inert for every other test (it only records the events it is handed).
        let out = Arc::new(StdMutex::new(Vec::new()));
        let subscriber = CapturingSubscriber { out: out.clone() };
        tracing::subscriber::set_global_default(subscriber)
            .expect("bridge test owns the process tracing global; no other test sets it");
        // Recompute MAX_LEVEL + callsite interests against the just-installed
        // global subscriber so the macro fast-path admits the events.
        tracing::callsite::rebuild_interest_cache();

        // Unique message markers so we can pick OUR events out of the global
        // subscriber's stream without assuming we are the only emitter or any
        // particular ordering (the global subscriber may also see events from
        // other tests running concurrently in this process).
        const CRIT: &str = "bridge-test-crit-7f3a";
        const NOTICE: &str = "bridge-test-notice-7f3a";
        const WARN: &str = "bridge-test-warn-7f3a";

        // critical -> tracing ERROR, otp.level = "critical"
        bridge_to_tracing(&LogEvent::new(Level::Critical, CRIT, Vec::new()));
        // notice -> tracing INFO, otp.level = "notice"
        bridge_to_tracing(&LogEvent::new(Level::Notice, NOTICE, Vec::new()));
        // warning -> tracing WARN
        bridge_to_tracing(&LogEvent::new(Level::Warning, WARN, Vec::new()));

        let captured = out.lock().expect("capture lock");
        let find = |msg: &str| {
            captured
                .iter()
                .find(|c| c.message.as_deref() == Some(msg))
                .unwrap_or_else(|| panic!("bridged event {msg:?} not captured; got {captured:?}"))
        };

        // critical (OTP) -> tracing ERROR, otp.level preserved.
        let crit = find(CRIT);
        assert_eq!(crit.tracing_level, Some(tracing::Level::ERROR));
        assert_eq!(crit.otp_level.as_deref(), Some("critical"));

        // notice (OTP) -> tracing INFO.
        let notice = find(NOTICE);
        assert_eq!(notice.tracing_level, Some(tracing::Level::INFO));
        assert_eq!(notice.otp_level.as_deref(), Some("notice"));

        // warning (OTP) -> tracing WARN.
        let warn = find(WARN);
        assert_eq!(warn.tracing_level, Some(tracing::Level::WARN));
        assert_eq!(warn.otp_level.as_deref(), Some("warning"));
    }
}
