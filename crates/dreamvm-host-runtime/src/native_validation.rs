//! Boot-time validation for statically registered Rust/BEAM imports and app env.

use dreamvm_nif::app_env::{AppEnvBootReport, AppEnvKeyStatus, validate_registered_app_env};
use dreamvm_nif::imports::{ImportBootReport, ImportTargetStatus};
use dreamvm_sched::Scheduler;
use dreamvm_term::{ReprView, Term};

/// Results from validating the native registrations linked into the final binary.
#[derive(Debug)]
pub struct NativeBootReport {
    /// Typed BEAM imports checked against the scheduler's callable exports.
    pub imports: ImportBootReport,
    /// Typed application-environment accessors checked against `ac_tab`.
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

    // Keep one consistent ac_tab snapshot for the inventory walk. The scheduler
    // always owns an inert controller placeholder, so a readable caller pid is
    // available even in the minimal embedded profile.
    let caller = scheduler.process_table().iter_pids().next();
    let atoms = scheduler.arc_atom_table();
    let (controllers, ets_lock) = scheduler.application_env_mut();
    let ets = ets_lock.read().unwrap();
    let app_env = validate_registered_app_env(|app, key| {
        app_env_status(
            caller.as_ref(),
            &atoms,
            &ets,
            controllers.ac.is_loaded(app),
            app,
            key,
        )
    });

    NativeBootReport { imports, app_env }
}

fn app_env_status(
    caller: Option<&erly_symbols::Pid>,
    atoms: &dreamvm_atom_table::AtomTable,
    ets: &dreamvm_ets::EtsRegistry,
    rust_controller_loaded: bool,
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
    }) || rust_controller_loaded;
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

fn atom_term(atoms: &dreamvm_atom_table::AtomTable, name: &str) -> Option<Term> {
    atoms.by_name(name).map(Term::atom_indexed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_sched::AppKeys;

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
    fn app_env_status_reads_the_controller_and_ac_tab_together() {
        let scheduler = scheduler();
        let atoms = scheduler.arc_atom_table();
        let configured = Term::atom_indexed(atoms.intern("configured").unwrap());
        let value = Term::int(42);
        let caller = scheduler.process_table().iter_pids().next().unwrap();
        let (mut controllers, ets_lock) = scheduler.application_env_mut();
        controllers.ac.load(
            "sample_app",
            AppKeys {
                env: vec![(configured, value)],
                ..AppKeys::default()
            },
            &mut ets_lock.write().unwrap(),
            &atoms,
        );
        let ets = ets_lock.read().unwrap();

        assert_eq!(
            app_env_status(
                Some(&caller),
                &atoms,
                &ets,
                controllers.ac.is_loaded("sample_app"),
                "sample_app",
                "configured",
            ),
            AppEnvKeyStatus::Set
        );
        assert_eq!(
            app_env_status(
                Some(&caller),
                &atoms,
                &ets,
                controllers.ac.is_loaded("sample_app"),
                "sample_app",
                "absent",
            ),
            AppEnvKeyStatus::Unset
        );
        assert_eq!(
            app_env_status(
                Some(&caller),
                &atoms,
                &ets,
                controllers.ac.is_loaded("other_app"),
                "other_app",
                "configured",
            ),
            AppEnvKeyStatus::AppNotLoaded
        );
    }
}
