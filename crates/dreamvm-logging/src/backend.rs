//! VM-owned logging state and the bridge to the host's `tracing` subscriber.
//!
//! [`Backend::emit`] runs synchronously on the caller's thread: it stores the
//! event, invokes Rust extension handlers, and emits a `tracing` event. OTP's
//! logger and its handlers remain responsible for BEAM-side filtering and
//! dispatch before an event reaches this backend.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use arc_swap::ArcSwap;

use crate::event::LogEvent;
use crate::level::{Level, Threshold};
use crate::ring::{DEFAULT_CAPACITY, RingBuffer};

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
    /// Compatibility-only handler configuration used by VM isolation tests.
    /// OTP's real handler configuration lives in `logger.beam`.
    handler_configs: RwLock<Vec<(String, Threshold)>>,
    /// The bounded ring buffer of recent rendered events.
    ring: Mutex<RingBuffer>,
    /// Rust-side additional handlers attached to this VM.
    handlers: RwLock<Vec<Box<dyn crate::handler::LogHandler>>>,
}

impl Backend {
    /// Construct a backend with OTP's default threshold and ring capacity.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Backend {
            filter: ArcSwap::from_pointee(FilterConfig::default()),
            filter_writer: Mutex::new(()),
            handler_configs: RwLock::new(Vec::new()),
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

    /// Register or replace a BEAM handler configuration.
    ///
    /// # Panics
    ///
    /// Panics if the internal `handler_configs` lock is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    pub fn register_handler_config(&self, id: &str, level: Threshold) {
        let mut handlers = self
            .handler_configs
            .write()
            .expect("logger handler-configs lock poisoned");
        if let Some(entry) = handlers.iter_mut().find(|(name, _)| name == id) {
            entry.1 = level;
        } else {
            handlers.push((id.to_string(), level));
        }
    }

    /// Return a BEAM handler's configured threshold.
    ///
    /// # Panics
    ///
    /// Panics if the internal `handler_configs` lock is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    #[must_use]
    pub fn handler_config(&self, id: &str) -> Option<Threshold> {
        self.handler_configs
            .read()
            .expect("logger handler-configs lock poisoned")
            .iter()
            .find(|(name, _)| name == id)
            .map(|(_, threshold)| *threshold)
    }

    /// Remove a BEAM handler configuration.
    ///
    /// # Panics
    ///
    /// Panics if the internal `handler_configs` lock is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    pub fn unregister_handler_config(&self, id: &str) -> bool {
        let mut handlers = self
            .handler_configs
            .write()
            .expect("logger handler-configs lock poisoned");
        let before = handlers.len();
        handlers.retain(|(name, _)| name != id);
        handlers.len() != before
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
    /// # Panics
    ///
    /// Panics if the internal `handlers` lock is poisoned, i.e. another
    /// thread holding it panicked earlier. This method never panics while
    /// holding the lock itself.
    pub fn add_handler(&self, handler: Box<dyn crate::handler::LogHandler>) {
        let mut handlers = self
            .handlers
            .write()
            .expect("logger handler registry poisoned");
        let id = handler.id().to_string();
        if let Some(slot) = handlers.iter_mut().find(|candidate| candidate.id() == id) {
            *slot = handler;
        } else {
            handlers.push(handler);
        }
    }

    /// Remove an additional handler by id.
    ///
    /// # Panics
    ///
    /// Panics if the internal `handlers` lock is poisoned, i.e. another
    /// thread holding it panicked earlier. This method never panics while
    /// holding the lock itself.
    pub fn remove_handler(&self, id: &str) -> bool {
        let mut handlers = self
            .handlers
            .write()
            .expect("logger handler registry poisoned");
        let before = handlers.len();
        handlers.retain(|handler| handler.id() != id);
        handlers.len() != before
    }

    /// Return the number of additional handlers attached to this VM.
    ///
    /// # Panics
    ///
    /// Panics if the internal `handlers` lock is poisoned, i.e. another
    /// thread holding it panicked earlier. This method never panics while
    /// holding the lock itself.
    #[must_use]
    pub fn handler_count(&self) -> usize {
        self.handlers
            .read()
            .expect("logger handler registry poisoned")
            .len()
    }

    /// Emit an event through this VM's handlers, ring, and host broker.
    ///
    /// # Panics
    ///
    /// Panics if the internal `handlers` or ring-buffer lock is poisoned,
    /// i.e. another thread holding one of them panicked earlier. This
    /// method never panics while holding either lock itself.
    pub fn emit(&self, event: LogEvent) {
        bridge_to_tracing(&event);
        {
            let handlers = self
                .handlers
                .read()
                .expect("logger handler registry poisoned");
            for handler in handlers.iter() {
                handler.handle(&event);
            }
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

thread_local! {
    static FALLBACK_BACKEND: Backend = Backend::default();
}

/// Run against the active VM backend, or the standalone-test fallback.
pub(crate) fn with_backend<R>(f: impl FnOnce(&Backend) -> R) -> R {
    let mut f = Some(f);
    let current_result = dreamvm_resources::vm_settings::with_current_services(|services| {
        services
            .and_then(|services| services.logging::<Backend>())
            .map(|backend| f.take().expect("backend callback consumed once")(backend))
    });
    match current_result {
        Some(result) => result,
        None => FALLBACK_BACKEND
            .with(|backend| f.take().expect("backend callback available for fallback")(backend)),
    }
}

/// (Re)configure the active VM backend's ring-buffer capacity and level.
///
/// Reconfiguration replaces this VM's ring when the capacity changes, dropping
/// its buffered events. Composition roots should therefore call it before the
/// VM starts producing logs.
pub fn configure(capacity: usize, primary: Threshold) {
    with_backend(|backend| backend.configure(capacity, primary));
}

/// Set the primary level threshold (`logger:set_primary_config`'s level knob).
pub fn set_primary_level(level: Threshold) {
    with_backend(|backend| backend.set_primary_level(level));
}

/// The current primary level threshold.
pub fn primary_level() -> Threshold {
    with_backend(Backend::primary_level)
}

/// Set a per-module level override (`logger:set_module_level/2`).
///
/// A later set for the same module replaces the earlier one.
pub fn set_module_level(module: &str, level: Threshold) {
    with_backend(|backend| backend.set_module_level(module, level));
}

/// Register or replace compatibility-only handler state.
///
/// This is not `logger:add_handler/3`; BEAM handler registration is owned by
/// OTP. New code should not build a second handler model on this API.
pub fn register_handler_config(id: &str, level: Threshold) {
    with_backend(|backend| backend.register_handler_config(id, level));
}

/// Look up compatibility-only handler state.
pub fn handler_config(id: &str) -> Option<Threshold> {
    with_backend(|backend| backend.handler_config(id))
}

/// Remove compatibility-only handler state.
pub fn unregister_handler_config(id: &str) -> bool {
    with_backend(|backend| backend.unregister_handler_config(id))
}

/// Set `error_logger_format_depth` on the VM active on this thread.
///
/// Compatibility setter for callers already executing in a current-VM slot.
/// The CLI boot path writes its explicit target scheduler's settings directly.
/// Pass `Some(d)` for an integer setting and `None` when the key is absent.
///
/// Mirrors `error_logger:get_format_depth/0`, which reads
/// `application:get_env(kernel, error_logger_format_depth, unlimited)`.
pub fn set_format_depth(depth: Option<i64>) {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_format_depth(depth);
    });
}

/// Set the exact `error_logger_format_depth` term on the active VM.
pub fn set_format_depth_term(value: Option<&dreamvm_term::Term>) {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_format_depth_term(value);
    });
}

/// The current `error_logger_format_depth` setting.
pub(crate) fn format_depth() -> dreamvm_resources::vm_settings::ErrorLoggerFormatDepth {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| settings.format_depth())
}

/// The `logger:allow/2` hot-gate.
///
/// Returns `true` iff an event at `level` from `module` would pass the
/// effective threshold. This is consulted *before* the message is rendered, so
/// a below-threshold log costs only the lock-read and the integer compare,
/// matching OTP's `?DO_LOG` short-circuit (`logger.hrl`), where `allow/2`
/// returning `false` skips the whole `macro_log` call.
///
/// Implements OTP's `less_or_equal_level/2` comparison.
pub fn allow(level: Level, module: Option<&str>) -> bool {
    with_backend(|backend| backend.allow(level, module))
}

/// Emit an already-constructed [`LogEvent`]: push to the ring buffer and bridge
/// to `tracing`.
///
/// The caller is responsible for the [`allow`] gate; `emit` does not re-check
/// it (the gate runs before rendering, `emit` runs after), so the expensive
/// render only happens for events that passed.
pub fn emit(event: LogEvent) {
    with_backend(|backend| backend.emit(event));
}

/// A snapshot of the recent log events (oldest-first).
///
/// Returns owned clones so the caller does not hold the ring lock.
pub fn recent_events() -> Vec<LogEvent> {
    with_backend(Backend::recent_events)
}

/// The number of events currently buffered.
pub fn buffered_count() -> usize {
    with_backend(Backend::buffered_count)
}

/// Emit a `tracing` event for a log event, applying the 8 -> 5 level map and
/// preserving the original OTP level as the `otp.level` field.
///
/// `tracing`'s `event!` macro requires a compile-time-constant level, so the
/// five target levels are dispatched explicitly. The original OTP severity, the
/// message, and the flattened metadata travel as structured fields.
fn bridge_to_tracing(event: &LogEvent) {
    let otp_level = event.level.atom_name();
    let msg = event.message.as_str();
    // Render the metadata once as a compact string field. (Per-key dynamic
    // `tracing` fields are not expressible through the static `event!` macro;
    // a single `otp.meta` field keeps the bridge faithful and greppable.)
    let meta = format_meta(&event.meta);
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

/// Render flattened metadata pairs to a compact `k=v, k=v` string for the
/// `otp.meta` tracing field.
fn format_meta(meta: &[(String, String)]) -> String {
    meta.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Direct unit tests run without a scheduler and use a thread-local
    // standalone compatibility backend.

    #[test]
    fn allow_uses_primary_threshold() {
        set_primary_level(Threshold::Level(Level::Notice));
        assert!(allow(Level::Error, None));
        assert!(allow(Level::Notice, None));
        assert!(!allow(Level::Info, None));
        assert!(!allow(Level::Debug, None));
    }

    #[test]
    fn module_override_takes_precedence() {
        set_primary_level(Threshold::Level(Level::Error));
        // Module set to debug: now info/debug from that module pass even though
        // primary is error.
        set_module_level("chatty_mod", Threshold::Level(Level::Debug));
        assert!(allow(Level::Debug, Some("chatty_mod")));
        // A different module still follows primary (error).
        assert!(!allow(Level::Info, Some("quiet_mod")));
        assert!(!allow(Level::Info, None));
        // Restore the default for any test that does not take the lock.
        set_primary_level(Threshold::default());
        // There is no public `unset_module_level` API (correct: OTP has none),
        // so "chatty_mod" remains in the module_levels table with Level::Debug.
        // This is safe: the name is unique to this test and no other test calls
        // `allow(_, Some("chatty_mod"))`, so the residue is inert.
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
    fn handler_config_register_query_unregister() {
        // Unique id so this does not collide with fallback-backend tests.
        let id = "backend-unit-handler-cfg";
        assert!(handler_config(id).is_none(), "absent handler has no config");
        register_handler_config(id, Threshold::Level(Level::Warning));
        assert_eq!(handler_config(id), Some(Threshold::Level(Level::Warning)));
        // Re-register replaces the level (add_handler re-add semantics).
        register_handler_config(id, Threshold::All);
        assert_eq!(handler_config(id), Some(Threshold::All));
        assert!(unregister_handler_config(id), "present handler is removed");
        assert!(
            !unregister_handler_config(id),
            "second removal reports absent"
        );
        assert!(handler_config(id).is_none());
    }

    #[test]
    fn emit_appends_to_ring() {
        // Use a unique marker because standalone tests share the compatibility
        // ring when no current VM is installed.
        const MARKER: &str = "ring-test-marker-b9e2";
        emit(LogEvent::new(Level::Error, MARKER, Vec::new()));
        let found = recent_events().iter().any(|e| e.message == MARKER);
        assert!(found, "emitted event should be readable from the ring");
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
