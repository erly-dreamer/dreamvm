//! Boot-time validation for statically registered Rust/BEAM imports and,
//! in the default composition, application-environment accessors.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::app_env::{AppEnvBootReport, AppEnvKeyStatus, validate_registered_app_env};
use dreamvm_nif::imports::{ImportBootReport, ImportTargetStatus};
use dreamvm_sched::Scheduler;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Pid as DreamPid, ReprView, Term};

/// Results from validating the native registrations linked into the final binary.
///
/// The selected term-kernel report contains only imports. Its public app-env
/// accessor surface remains closed until the resident ETS lookup and decode can
/// advance as a bounded continuation.
#[derive(Debug)]
pub struct NativeBootReport {
    /// Typed BEAM imports checked against the scheduler's callable exports.
    pub imports: ImportBootReport,
    /// Typed application-environment accessors checked against `ac_tab`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub app_env: AppEnvBootReport,
}

/// Validate the native registrations linked into the final binary.
///
/// Call this after the boot script and configured applications have loaded, but
/// before the node advertises readiness. Modules and applications which have not
/// loaded yet are deferred; a loaded module missing an imported export is a boot
/// failure according to [`ImportBootReport::should_fail_boot`].
///
/// This function only observes boot state. Module-load revalidation remains the
/// code server's responsibility.
///
/// # Panics
///
/// Panics if `scheduler`'s `ets_registry` `RwLock` is poisoned, i.e. some
/// other thread holding the lock panicked. This is the shared-registry
/// poison pattern common to the host modules in this crate: it surfaces a
/// prior real bug elsewhere in the VM rather than one caused by this read.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

    // Keep one consistent ac_tab snapshot for the inventory walk. Resident
    // authority ends before the atom and ETS state are borrowed.
    let caller = validation_caller(scheduler);
    let atoms = scheduler.arc_atom_table();
    let ets = scheduler.ets_registry().read().unwrap();
    let app_env = validate_registered_app_env(|app, key| {
        app_env_status(caller.as_ref(), &atoms, &ets, app, key)
    });

    NativeBootReport { imports, app_env }
}

/// Validate the native import registrations linked into the final binary.
///
/// Selected execution reports imports only. Application-environment accessors
/// remain absent until a bounded resident ETS lookup and typed decode
/// continuation can implement their live-read contract.
#[cfg(feature = "term-heap-kernel-migration")]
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

/// Capture one owned resident identity for boot-time protected ETS reads.
///
/// The existing semantic resident snapshot preserves the resident store's
/// iteration order. It transiently clones every resident pid even though ETS
/// needs only the first identity. Validation runs once before readiness, so
/// this bounded cold cost avoids adding a parallel first-resident operation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn validation_caller(scheduler: &mut Scheduler) -> Option<DreamPid> {
    scheduler.native_registration_validation_caller()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn app_env_status(
    caller: Option<&DreamPid>,
    atoms: &dreamvm_atom_table::AtomTable,
    ets: &dreamvm_ets::EtsRegistry,
    app: &str,
    key: &str,
) -> AppEnvKeyStatus {
    let Some(caller) = caller else {
        return AppEnvKeyStatus::AppNotLoaded;
    };
    let Some(ac_tab) = atom_term(atoms, "ac_tab") else {
        return AppEnvKeyStatus::AppNotLoaded;
    };
    let Some(app_atom) = atom_term(atoms, app) else {
        return AppEnvKeyStatus::AppNotLoaded;
    };
    let is_loaded = atom_term(atoms, "loaded").is_some_and(|loaded| {
        let loaded_key = Term::tuple2(loaded, app_atom.clone());
        ets.lookup(&ac_tab, caller, loaded_key)
            .is_ok_and(|objects| !matches!(objects.view(), ReprView::Nil))
    });
    if !is_loaded {
        return AppEnvKeyStatus::AppNotLoaded;
    }

    let Some(env) = atom_term(atoms, "env") else {
        return AppEnvKeyStatus::Unset;
    };
    let Some(key_atom) = atom_term(atoms, key) else {
        return AppEnvKeyStatus::Unset;
    };
    let env_key = Term::tuple3(env, app_atom, key_atom);
    if ets
        .lookup(&ac_tab, caller, env_key)
        .is_ok_and(|objects| !matches!(objects.view(), ReprView::Nil))
    {
        AppEnvKeyStatus::Set
    } else {
        AppEnvKeyStatus::Unset
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_term(atoms: &dreamvm_atom_table::AtomTable, name: &str) -> Option<Term> {
    atoms.by_name(name).map(Term::atom_indexed)
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    fn scheduler() -> Scheduler {
        Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm::build_bif_table(),
        )
    }

    #[test]
    fn export_status_covers_native_loaded_and_deferred_targets() {
        let scheduler = scheduler();

        assert_eq!(
            scheduler.export_status("erlang", "self", 0),
            Some(true),
            "process-aware BIFs are callable without a bytecode module"
        );
        assert_eq!(
            scheduler.export_status("dreamvm_boot_driver", "run", 1),
            Some(true),
            "a loaded bytecode export is present"
        );
        assert_eq!(
            scheduler.export_status("dreamvm_boot_driver", "missing", 0),
            Some(false),
            "a loaded module with no matching export is a boot failure"
        );
        assert_eq!(
            scheduler.export_status("not_loaded_for_validation", "run", 0),
            None,
            "an unloaded module is deferred"
        );
    }

    #[test]
    fn app_env_status_reads_the_live_ac_tab() {
        let mut scheduler = scheduler();
        scheduler.init_otp_ac_tab_ets();
        let caller = validation_caller(&mut scheduler).unwrap();
        let atoms = scheduler.arc_atom_table();
        let configured = Term::atom_indexed(atoms.intern("configured").unwrap());
        let value = Term::int(42);
        let table = Term::atom_indexed(atoms.intern("ac_tab").unwrap());
        let sample_app = Term::atom_indexed(atoms.intern("sample_app").unwrap());
        let ets = scheduler.ets_registry().read().unwrap();
        ets.insert(
            &table,
            &caller,
            Term::tuple2(
                Term::tuple2(
                    Term::atom_indexed(atoms.intern("loaded").unwrap()),
                    sample_app.clone(),
                ),
                Term::atom_indexed(atoms.intern("loaded").unwrap()),
            ),
        )
        .unwrap();
        ets.insert(
            &table,
            &caller,
            Term::tuple2(
                Term::tuple3(
                    Term::atom_indexed(atoms.intern("env").unwrap()),
                    sample_app,
                    configured,
                ),
                value,
            ),
        )
        .unwrap();

        assert_eq!(
            app_env_status(Some(&caller), &atoms, &ets, "sample_app", "configured"),
            AppEnvKeyStatus::Set
        );
        assert_eq!(
            app_env_status(Some(&caller), &atoms, &ets, "sample_app", "absent"),
            AppEnvKeyStatus::Unset
        );
        assert_eq!(
            app_env_status(Some(&caller), &atoms, &ets, "other_app", "configured"),
            AppEnvKeyStatus::AppNotLoaded
        );
        assert_eq!(
            app_env_status(None, &atoms, &ets, "sample_app", "configured"),
            AppEnvKeyStatus::AppNotLoaded,
            "validation with no resident identity cannot read protected ac_tab state"
        );
    }
}
