//! Per-VM logger backend: level config, handlers, the rendered-event ring, the
//! `allow/2` hot-gate, and the process-global `tracing` broker bridge.
//!
//! ## Handler model (resolves the scope-doc open question)
//!
//! The scope doc left open whether the default handler runs as a DREAM process
//! (OTP's handler-process model) or as a direct callback. B3 lands the **direct
//! callback**: [`Backend::emit`] applies the filter, renders, pushes to the
//! ring buffer, and emits a `tracing` event inline on the emitting scheduler
//! thread. This is the lower-latency path with no extra process scheduling on
//! the hot log line, and it is what OTP's own default handler effectively does
//! for the synchronous case. The `gen_event`-process path for *user-added*
//! handlers is the additive extension; see `crate::handler`.

use std::sync::{Mutex, RwLock};

use crate::event::LogEvent;
use crate::level::{Level, Threshold};
use crate::ring::{DEFAULT_CAPACITY, RingBuffer};

/// Mutable logging state belonging to one VM.
pub struct Backend {
    /// The primary level threshold (the `allow/2` gate consults this when the
    /// emitting module has no per-module override).
    ///
    /// `RwLock` because the gate reads it on every log call but writes only on
    /// reconfiguration / `set_module_level`.
    primary: RwLock<Threshold>,
    /// Per-module level overrides (`logger:set_module_level/2`).
    module_levels: RwLock<Vec<(String, Threshold)>>,
    /// Registered handler config (`logger:add_handler/3`): the handler id and
    /// the level threshold it was registered at. This backs `get_handler_config/1`
    /// and `remove_handler/1` so the boot path's add/get/remove dance is faithful
    /// without storing the full (non-`Send`-friendly) config `Term` globally.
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
            primary: RwLock::new(Threshold::default()),
            module_levels: RwLock::new(Vec::new()),
            handler_configs: RwLock::new(Vec::new()),
            ring: Mutex::new(RingBuffer::with_capacity(capacity)),
            handlers: RwLock::new(Vec::new()),
        }
    }

    /// Configure this backend's ring capacity and primary threshold.
    pub fn configure(&self, capacity: usize, primary: Threshold) {
        *self.primary.write().expect("logger primary lock poisoned") = primary;
        let mut ring = self.ring.lock().expect("logger ring lock poisoned");
        if ring.capacity() != capacity.max(1) {
            *ring = RingBuffer::with_capacity(capacity);
        }
    }

    /// Set this VM's primary threshold.
    pub fn set_primary_level(&self, level: Threshold) {
        *self.primary.write().expect("logger primary lock poisoned") = level;
    }

    /// Return this VM's primary threshold.
    #[must_use]
    pub fn primary_level(&self) -> Threshold {
        *self.primary.read().expect("logger primary lock poisoned")
    }

    /// Set a per-module threshold override.
    pub fn set_module_level(&self, module: &str, level: Threshold) {
        let mut mods = self
            .module_levels
            .write()
            .expect("logger module-levels lock poisoned");
        if let Some(entry) = mods.iter_mut().find(|(name, _)| name == module) {
            entry.1 = level;
        } else {
            mods.push((module.to_string(), level));
        }
    }

    /// Register or replace a BEAM handler configuration.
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
        let threshold = module
            .and_then(|module| {
                self.module_levels
                    .read()
                    .expect("logger module-levels lock poisoned")
                    .iter()
                    .find(|(name, _)| name == module)
                    .map(|(_, threshold)| *threshold)
            })
            .unwrap_or_else(|| self.primary_level());
        threshold.allows(level)
    }

    /// Register or replace an additional Rust-side handler.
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
    #[must_use]
    pub fn handler_count(&self) -> usize {
        self.handlers
            .read()
            .expect("logger handler registry poisoned")
            .len()
    }

    /// Emit an event through this VM's handlers, ring, and host broker.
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
    #[must_use]
    pub fn recent_events(&self) -> Vec<LogEvent> {
        self.ring
            .lock()
            .expect("logger ring lock poisoned")
            .snapshot()
    }

    /// Return the number of buffered events.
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
/// The B2 integration point: `dreamvm-config` will call this at VM start with
/// the `VmConfig`-derived capacity and default level. Calling it after events
/// have been buffered replaces the ring buffer (the prior contents are
/// dropped), so it is intended for startup, not steady-state retuning.
///
/// Reconfiguration replaces this VM's ring when the capacity changes, dropping
/// its previously buffered events.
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
/// OTP source: `logger.erl:1195` `set_module_level/2`. A later set for the same
/// module replaces the earlier one.
pub fn set_module_level(module: &str, level: Threshold) {
    with_backend(|backend| backend.set_module_level(module, level));
}

/// Register (or replace) a handler config (`logger:add_handler/3`).
///
/// DREAM's default emit path is the direct `tracing` bridge; a handler
/// registered here is recorded so the `add_handler` / `get_handler_config` /
/// `remove_handler` boot dance round-trips faithfully (the level the handler
/// was configured at is queryable). The handler module's own callback is not
/// invoked -- the default bridge already emits every passing event. A re-add
/// for the same id replaces the level, matching OTP's `add_handler` semantics.
///
/// OTP source: `logger.erl:849` `add_handler/3`.
pub fn register_handler_config(id: &str, level: Threshold) {
    with_backend(|backend| backend.register_handler_config(id, level));
}

/// Look up a registered handler's configured level (`logger:get_handler_config/1`).
pub fn handler_config(id: &str) -> Option<Threshold> {
    with_backend(|backend| backend.handler_config(id))
}

/// Remove a registered handler config (`logger:remove_handler/1`). Returns
/// `true` if a handler with that id was present.
pub fn unregister_handler_config(id: &str) -> bool {
    with_backend(|backend| backend.unregister_handler_config(id))
}

/// Set `error_logger_format_depth` on the VM active on this thread.
///
/// Compatibility setter for callers already executing in a current-VM slot.
/// The CLI boot path writes its explicit target scheduler's settings directly.
/// Pass `Some(d)` when the env key is present and is an integer; pass `None`
/// when it is absent or non-integer (the OTP default `unlimited` case).
///
/// OTP source: `lib/kernel/src/error_logger.erl:get_format_depth/0` -- reads
/// `application:get_env(kernel, error_logger_format_depth, unlimited)`.
pub fn set_format_depth(depth: Option<i64>) {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_format_depth(depth);
    });
}

/// The current `error_logger_format_depth` setting.
///
/// Returns `None` when the kernel env key is absent or non-integer (`unlimited`
/// in OTP terms).  A `Some(d)` value has already been clamped by the boot path
/// to `max(10, d)` per OTP's `error_logger.erl:get_format_depth/0`.
pub(crate) fn format_depth() -> Option<i64> {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| settings.format_depth())
}

/// The `logger:allow/2` hot-gate.
///
/// Returns `true` iff an event at `level` from `module` would pass the
/// effective threshold. This is consulted *before* the message is rendered, so
/// a below-threshold log costs only the lock-read and the integer compare --
/// matching OTP's `?DO_LOG` short-circuit (`logger.hrl`), where `allow/2`
/// returning `false` skips the whole `macro_log` call.
///
/// OTP source: `logger.erl:596` `allow/2` -> `logger_config.erl` `allow/2`
/// (`less_or_equal_level/2`).
pub fn allow(level: Level, module: Option<&str>) -> bool {
    with_backend(|backend| backend.allow(level, module))
}

/// Emit an already-constructed [`LogEvent`]: push to the ring buffer and bridge
/// to `tracing`.
///
/// The caller is responsible for the [`allow`] gate; `emit` does not re-check
/// it (the gate runs before rendering, `emit` runs after). This split keeps the
/// hot path honest: the expensive render only happens for events that passed.
pub fn emit(event: LogEvent) {
    with_backend(|backend| backend.emit(event));
}

/// A snapshot of the recent log events (oldest-first).
///
/// The crashdump path (Z2) and `dreamvm-cli` read this. Returns owned clones so
/// the caller does not hold the ring lock.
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
