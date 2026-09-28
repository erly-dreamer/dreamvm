//! Boot-time validation for statically registered Rust/BEAM imports.

use dreamvm_nif::imports::{ImportBootReport, ImportTargetStatus};
use dreamvm_sched::Scheduler;

/// Results from validating native imports linked into the executable.
#[derive(Debug)]
pub struct NativeBootReport {
    /// Typed BEAM imports checked against the scheduler's callable exports.
    pub imports: ImportBootReport,
}

/// Validate native imports after boot loading and before advertising readiness.
///
/// An unloaded module is deferred. A loaded module with a missing imported
/// export is a boot failure according to
/// [`ImportBootReport::should_fail_boot`]. Module-load revalidation remains
/// the code server's responsibility.
pub fn validate_native_registrations(scheduler: &mut Scheduler) -> NativeBootReport {
    let import_state = scheduler.native_import_state();
    let imports =
        import_state.validate_registered_imports(|module, function, arity| {
            match scheduler.export_status(module, function, arity) {
                Some(true) => ImportTargetStatus::Ok,
                Some(false) => ImportTargetStatus::MissingExport,
                None => ImportTargetStatus::ModuleNotLoaded,
            }
        });

    NativeBootReport { imports }
}
