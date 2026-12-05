#![forbid(unsafe_code)]
//! Rust `log` facade adapter for DREAM logging.
//!
//! Records from `log::info!` and dependencies that use the `log` facade can be
//! forwarded into a VM's [`crate::logging::Backend`]. The bridge must be installed
//! explicitly because the Rust process can have only one global `log` logger.
//! An embedding application may prefer to own that global itself.
//!
//! ## Process identity without an upward dependency
//!
//! OTP's logger stamps the emitting process's `pid` and group leader (`gl`) into
//! every event's metadata, and routes the default handler's output per that `gl`
//! (the modern primary logger is otherwise node-global). A global `log::Log`
//! callback has no `Env` and no `&ProcessTable`, so it cannot resolve that
//! itself. Rather than give this crate an upward scheduler dependency, the
//! bridge takes a [`ContextFn`] supplied by the runtime. It returns both the
//! owning VM's explicit backend and process metadata. A thread with no such
//! context produces a host-level `tracing` event and does not touch a VM ring.

use std::sync::Arc;

use log::{Level as LogLevel, Log, Metadata, Record};

use crate::logging::backend;
use crate::logging::event::LogEvent;
use crate::logging::level::Level;

/// Explicit VM routing context for one native log record.
pub struct VmLogContext {
    /// Backend belonging to the VM that owns the native work.
    pub backend: Arc<crate::logging::Backend>,
    /// Process identity metadata appended to the event.
    pub meta: Vec<(String, String)>,
}

/// Resolves the VM backend and process metadata at log time.
///
/// `None` means the record is a host event. It is forwarded to `tracing`, but
/// not inserted into any VM ring or handler registry.
pub type ContextFn = dyn Fn() -> Option<VmLogContext> + Send + Sync;

/// A `log::Log` implementation that routes Rust records into DREAM.
#[derive(Default)]
pub struct DreamLogBridge {
    context: Option<Box<ContextFn>>,
}

impl DreamLogBridge {
    /// A bridge with no process-identity context: events carry `module` +
    /// source-location metadata only. Suitable for logs from threads with no
    /// running BEAM process.
    pub fn new() -> Self {
        Self { context: None }
    }

    /// A bridge that stamps process-identity metadata from `context` onto every
    /// event; the installer supplies the closure that reads the current process
    /// and resolves its group leader.
    pub fn with_context(context: Box<ContextFn>) -> Self {
        Self {
            context: Some(context),
        }
    }

    /// A bridge that discovers the VM and process currently running on the
    /// calling scheduler thread.
    ///
    /// DREAM's command-line and generated-application composition roots use
    /// this bridge. Native code executed during a BEAM process slot is routed
    /// to that VM's backend and tagged with its pid. Calls from an unscoped
    /// host thread remain host diagnostics and go only to `tracing`.
    #[must_use]
    pub fn for_current_vm() -> Self {
        Self::with_context(Box::new(current_vm_context))
    }
}

fn current_vm_context() -> Option<VmLogContext> {
    let services = dreamvm_resources::vm_settings::current_services()?;
    let backend = services.logging_arc::<crate::logging::Backend>()?;
    let mut meta = Vec::new();
    if let Some(pid) = dreamvm_resources::async_bif::current_pid() {
        meta.push((
            "pid".to_owned(),
            format!("<0.{}.{}>", pid.id(), pid.serial()),
        ));
    }
    Some(VmLogContext { backend, meta })
}

/// Map a `log` level to the OTP severity. `log` has no `trace` in OTP's scheme,
/// so it folds to the lowest OTP level, `debug`.
fn map_level(level: LogLevel) -> Level {
    match level {
        LogLevel::Error => Level::Error,
        LogLevel::Warn => Level::Warning,
        LogLevel::Info => Level::Info,
        LogLevel::Debug | LogLevel::Trace => Level::Debug,
    }
}

/// Build a log event, taking ownership of its process metadata.
///
/// Pass an empty vector for an unscoped host record. The event places module,
/// explicit target and source-location fields before the supplied pairs,
/// preserving their order without copying their strings.
pub fn event_for(record: &Record, context: Vec<(String, String)>) -> LogEvent {
    let level = map_level(record.level());
    let module = record.module_path().unwrap_or_else(|| record.target());

    let mut meta: Vec<(String, String)> = vec![("module".to_owned(), module.to_owned())];
    // `target` defaults to the module path; only record it when it diverges
    // (an explicit `target:` on the log macro).
    if record.target() != module {
        meta.push(("target".to_owned(), record.target().to_owned()));
    }
    if let (Some(file), Some(line)) = (record.file(), record.line()) {
        meta.push(("file".to_owned(), format!("{file}:{line}")));
    }
    meta.extend(context);
    LogEvent::new(level, record.args().to_string(), meta)
}

/// Code-generator crates narrate every function they compile at `info`; the IR
/// of each function is 17 to 28 KiB on stderr per run. Only their warnings and
/// errors are diagnostics. `DREAMVM_JIT_DUMP_DIR` writes the IR to files on
/// request. The crate is the target's first `::` segment and must name one
/// of the code generator crates DREAM links, so an application crate with a
/// similar name is not filtered.
fn is_code_generator_narration(target: &str, level: LogLevel) -> bool {
    let krate = target.split("::").next().unwrap_or(target);
    level > LogLevel::Warn
        && matches!(
            krate,
            "cranelift_assembler_x64"
                | "cranelift_bforest"
                | "cranelift_bitset"
                | "cranelift_codegen"
                | "cranelift_control"
                | "cranelift_entity"
                | "cranelift_frontend"
                | "cranelift_module"
                | "cranelift_native"
                | "cranelift_object"
                | "regalloc2"
        )
}

impl Log for DreamLogBridge {
    fn enabled(&self, metadata: &Metadata) -> bool {
        if is_code_generator_narration(metadata.target(), metadata.level()) {
            return false;
        }
        self.context
            .as_ref()
            .and_then(|context| context())
            .is_none_or(|context| {
                context
                    .backend
                    .allow(map_level(metadata.level()), Some(metadata.target()))
            })
    }

    fn log(&self, record: &Record) {
        if is_code_generator_narration(record.target(), record.level()) {
            return;
        }
        let level = map_level(record.level());
        let context = self.context.as_ref().and_then(|context| context());
        match context {
            Some(context) => {
                // `Metadata::target` is what `enabled` sees, so it must remain
                // the threshold key when the full record arrives too.
                if context.backend.allow(level, Some(record.target())) {
                    context.backend.emit(event_for(record, context.meta));
                }
            }
            None => {
                // Unscoped records are host diagnostics. Do not assign them to
                // whichever VM happened to run most recently on this thread.
                backend::emit_host(&event_for(record, Vec::new()));
            }
        }
    }

    fn flush(&self) {}
}

/// Install `bridge` as the process-global `log` logger and open the static
/// `log` max level all the way (the DREAM `allow` gate is the single source of
/// truth).
///
/// # Errors
///
/// Returns `log::SetLoggerError` if a global logger is already installed; `log`
/// allows exactly one per process.
pub fn install(bridge: DreamLogBridge) -> Result<(), log::SetLoggerError> {
    log::set_boxed_logger(Box::new(bridge))?;
    log::set_max_level(log::LevelFilter::Trace);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::backend;
    use crate::logging::level::{Level, Threshold};

    // Build a `log::Record` the way the `log` macros do, so the mapping is
    // exercised on a real record without installing the process-global logger.
    fn record<'a>(
        level: LogLevel,
        module: &'a str,
        args: &'a std::fmt::Arguments<'a>,
    ) -> Record<'a> {
        Record::builder()
            .level(level)
            .target(module)
            .module_path(Some(module))
            .file(Some("planner.rs"))
            .line(Some(12))
            .args(*args)
            .build()
    }

    fn record_with_target<'a>(
        level: LogLevel,
        module: &'a str,
        target: &'a str,
        args: &'a std::fmt::Arguments<'a>,
    ) -> Record<'a> {
        Record::builder()
            .level(level)
            .target(target)
            .module_path(Some(module))
            .args(*args)
            .build()
    }

    #[test]
    fn code_generator_narration_is_not_a_diagnostic() {
        assert!(is_code_generator_narration(
            "cranelift_codegen::context",
            LogLevel::Info
        ));
        assert!(is_code_generator_narration(
            "regalloc2::ion",
            LogLevel::Debug
        ));
        assert!(!is_code_generator_narration(
            "cranelift_codegen::context",
            LogLevel::Warn
        ));
        assert!(!is_code_generator_narration(
            "skutter::planner",
            LogLevel::Info
        ));
        // Application targets that share a prefix with a compiler crate name
        // are not compiler narration.
        for target in [
            "craneliftish::loader",
            "cranelift_tools::loader",
            "regalloc_service",
            "cranelift",
        ] {
            assert!(
                !is_code_generator_narration(target, LogLevel::Info),
                "{target}"
            );
        }
    }

    #[test]
    fn maps_log_levels_to_otp_severities() {
        assert_eq!(map_level(LogLevel::Error), Level::Error);
        assert_eq!(map_level(LogLevel::Warn), Level::Warning);
        assert_eq!(map_level(LogLevel::Info), Level::Info);
        assert_eq!(map_level(LogLevel::Debug), Level::Debug);
        // OTP has no `trace`; it folds to the lowest level.
        assert_eq!(map_level(LogLevel::Trace), Level::Debug);
    }

    #[test]
    fn event_carries_module_and_source_metadata() {
        let args = format_args!("planning route {}", 7);
        let ev = event_for(
            &record(LogLevel::Info, "skutter::planner", &args),
            Vec::new(),
        );
        assert_eq!(ev.level, Level::Info);
        assert_eq!(ev.message, "planning route 7");
        assert!(
            ev.meta
                .iter()
                .any(|(k, v)| k == "module" && v == "skutter::planner")
        );
        assert!(
            ev.meta
                .iter()
                .any(|(k, v)| k == "file" && v == "planner.rs:12")
        );
    }

    #[test]
    fn event_for_stamps_supplied_process_metadata() {
        // The bridge's context closure resolves `pid` metadata and passes it
        // to `event_for`; this pins the stamping half of that hand-off with
        // explicitly supplied metadata. The closure resolution half is
        // exercised by `logging_forwards_into_the_backend_ring` and
        // `current_vm_bridge_discovers_the_slot_backend`.
        let meta = vec![("pid".to_owned(), "<0.42.0>".to_owned())];
        let args = format_args!("hi");
        let ev = event_for(&record(LogLevel::Error, "m", &args), meta);
        assert!(ev.meta.iter().any(|(k, v)| k == "pid" && v == "<0.42.0>"));
    }

    #[test]
    fn logging_forwards_into_the_backend_ring() {
        // Drive `Log::log` directly with an explicit VM backend and observe the
        // event in that backend's ring.
        let vm_backend = Arc::new(backend::Backend::default());
        vm_backend.set_primary_level(Threshold::Level(Level::Debug));
        let bridge_backend = Arc::clone(&vm_backend);
        let bridge = DreamLogBridge::with_context(Box::new(move || {
            Some(VmLogContext {
                backend: Arc::clone(&bridge_backend),
                meta: vec![("pid".to_owned(), "<0.7.0>".to_owned())],
            })
        }));
        let args = format_args!("native hop {}", 3);
        bridge.log(&record(LogLevel::Error, "skutter::worker", &args));

        let recent = vm_backend.recent_events();
        let found = recent
            .iter()
            .rev()
            .find(|e| e.message == "native hop 3")
            .expect("the native log record reached the backend ring");
        assert_eq!(found.level, Level::Error);
        assert!(
            found
                .meta
                .iter()
                .any(|(k, v)| k == "module" && v == "skutter::worker")
        );
        assert!(found.meta.iter().any(|(k, v)| k == "pid" && v == "<0.7.0>"));
    }

    #[test]
    fn explicit_log_target_selects_the_module_threshold() {
        let vm_backend = Arc::new(backend::Backend::default());
        vm_backend.set_primary_level(Threshold::Level(Level::Error));
        vm_backend.set_module_level("native::verbose", Threshold::Level(Level::Debug));
        let bridge_backend = Arc::clone(&vm_backend);
        let bridge = DreamLogBridge::with_context(Box::new(move || {
            Some(VmLogContext {
                backend: Arc::clone(&bridge_backend),
                meta: Vec::new(),
            })
        }));
        let args = format_args!("targeted record");
        let record = record_with_target(
            LogLevel::Info,
            "application::worker",
            "native::verbose",
            &args,
        );

        assert!(bridge.enabled(record.metadata()));
        bridge.log(&record);

        assert!(
            vm_backend
                .recent_events()
                .iter()
                .any(|event| event.message == "targeted record"),
            "the same explicit target must control both enabled() and log()"
        );
    }

    #[test]
    fn unscoped_record_stays_out_of_vm_backends() {
        let bridge = DreamLogBridge::new();
        let args = format_args!("host-only-marker-48c2");

        bridge.log(&record(LogLevel::Error, "dreamvm::host", &args));

        assert!(
            !backend::recent_events()
                .iter()
                .any(|event| event.message == "host-only-marker-48c2")
        );
    }

    #[test]
    fn current_vm_bridge_discovers_the_slot_backend() {
        use std::sync::Arc;

        let vm_backend = Arc::new(backend::Backend::default());
        vm_backend.set_primary_level(Threshold::Level(Level::Debug));
        let context = dreamvm_resources::vm_settings::VmContext::new(Arc::new(
            dreamvm_resources::env_store::EnvStore::from_pairs::<_, &str, &str>([]),
        ));
        assert!(
            context
                .services()
                .install_logging(Arc::clone(&vm_backend))
                .is_ok(),
            "logging backend installs once"
        );
        let previous = dreamvm_resources::vm_settings::install(Some(context));

        let bridge = DreamLogBridge::for_current_vm();
        let args = format_args!("slot-owned record");
        bridge.log(&record(LogLevel::Info, "application::worker", &args));

        dreamvm_resources::vm_settings::install(previous);

        assert!(
            vm_backend
                .recent_events()
                .into_iter()
                .any(|event| event.message == "slot-owned record"),
            "the current VM backend receives the record"
        );
    }
}
