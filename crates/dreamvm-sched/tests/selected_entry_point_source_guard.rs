//! Source guards for selected direct-entry ownership and publication.

fn section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    source
        .split_once(start)
        .unwrap_or_else(|| panic!("missing source boundary: {start}"))
        .1
        .split_once(end)
        .unwrap_or_else(|| panic!("missing source boundary: {end}"))
        .0
}

#[test]
fn selected_entry_point_owns_arguments_and_default_raw_path_is_isolated() {
    let beam = include_str!("../src/beam.rs");
    let entry = section(beam, "pub struct EntryPoint {", "pub enum DirectSpawnError");
    assert!(entry.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub args: Vec<OwnedTerm>"
    ));
    assert!(entry.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub args: Vec<Term>"
    ));

    let run_loop = include_str!("../src/run_loop/mod.rs");
    let default_reserve = section(
        run_loop,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn reserve_direct_beam_process",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn reserve_direct_beam_process",
    );
    assert!(default_reserve.contains("ProcessImpl::<LatencyPolicy>::new(pid.clone())"));
    assert!(default_reserve.contains("interp.set_args(&args)"));

    let selected_reserve = section(
        run_loop,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn reserve_direct_beam_process",
        "Admit one private selected Fiber Eval child",
    );
    for forbidden in [
        "ProcessImpl::<LatencyPolicy>::new(",
        "interp.set_args(",
        "Vec<Term>",
        "OffHeapTerm",
    ] {
        assert!(
            !selected_reserve.contains(forbidden),
            "selected direct entry recovered raw path: {forbidden}"
        );
    }

    let legacy_fiber = run_loop
        .find("pub(crate) fn spawn_beam_fiber_entry(")
        .expect("the default fiber bridge remains present");
    assert!(
        run_loop[..legacy_fiber]
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    ")
    );
    assert!(run_loop.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub(crate) fn spawn_selected_beam_fiber_entry("
    ));
}

#[test]
fn selected_direct_admission_imports_before_task_or_pid_publication() {
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let selected = section(
        run_loop,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn reserve_direct_beam_process",
        "Admit one private selected Fiber Eval child",
    );
    let validate = selected
        .find("resolve_function(function.atom(), arity)")
        .expect("selected entry validates its exact function");
    let reserve = selected
        .find(".reserve_direct_process(opts)")
        .expect("selected entry reserves one private process");
    let prepare = selected
        .find("prepare_selected_spawn_in_term_scope")
        .expect("selected entry prepares exact interpreter slots");
    let scope = selected
        .find("with_selected_direct_entry_term_scope")
        .expect("selected entry opens its purpose-named root scope");
    let batch = selected
        .find("prepare_guarded_owned_term_import_batch_install")
        .expect("selected entry prepares the complete owned batch");
    let install = selected
        .find("install_import_batch()")
        .expect("selected entry commits the complete owned batch");
    let task = selected
        .find("Task::new(pid.clone(), interp, module)")
        .expect("selected entry constructs its task after import");
    assert!(validate < reserve);
    assert!(reserve < prepare && prepare < scope && scope < batch);
    assert!(batch < install && install < task);
    assert!(!selected.contains(".publish("));

    let process = include_str!("../../dreamvm-process/src/table.rs");
    let fresh_scope = section(
        process,
        "pub fn with_selected_direct_entry_term_scope",
        "Run one selected Fiber resolver import",
    );
    assert!(fresh_scope.contains("process.status != ProcessStatus::Created"));
    assert!(fresh_scope.contains("process.execution_root_counts().total() != 0"));
    assert!(fresh_scope.contains("SelectedDirectEntryFreshRootAuthority"));

    for method in [
        "pub(crate) fn spawn_activated_boot_driver(",
        "pub fn try_spawn_activated_module(",
        "pub(crate) fn try_spawn_activated_on_load_coordinator(",
        "pub fn try_spawn_module_arc(",
    ] {
        let body = run_loop
            .split_once(method)
            .unwrap_or_else(|| panic!("missing direct admission method: {method}"))
            .1
            .split_once("\n    }")
            .expect("direct admission method remains bounded")
            .0;
        let reserve = body
            .find("Self::reserve_direct_beam_process(")
            .unwrap_or_else(|| panic!("{method} bypasses common reservation"));
        let publish = body
            .find(".publish(&mut self.kernel)")
            .unwrap_or_else(|| panic!("{method} omits publication"));
        assert!(reserve < publish, "{method} publishes before reservation");
    }

    let spawn = section(run_loop, "pub fn spawn(", "Publish the boot driver");
    assert!(spawn.contains("self.try_spawn(module, entry, opts)"));
    let try_spawn = section(
        run_loop,
        "pub fn try_spawn(",
        "Bind one explicit direct-spawn module",
    );
    assert!(try_spawn.contains("self.try_spawn_module_arc(Arc::new(module), entry, opts)"));
    let module_arc = section(
        run_loop,
        "pub fn spawn_module_arc(",
        "Spawn from an exact code-server activation owner",
    );
    assert!(module_arc.contains("self.try_spawn_module_arc(module, entry, opts)"));
    let activated = section(
        run_loop,
        "pub fn spawn_activated_module(",
        "Fallible shared-module form",
    );
    assert!(activated.contains("self.try_spawn_activated_module(module, entry, opts)"));
}

#[test]
fn selected_portable_sources_are_complete_before_direct_admission() {
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let prepare = section(
        run_loop,
        "pub fn prepare_selected_direct_entry(",
        "Spawn a new process that will execute",
    );
    let recipe = prepare
        .find("SelectedEtfTermBuildRecipe::from_structurally_validated(")
        .expect("portable source becomes a bounded build recipe");
    let owner = prepare
        .find("build_off_vm_owned_plan_recoverable(")
        .expect("the recipe becomes an independent owner");
    let entry = prepare
        .find("Ok(EntryPoint {")
        .expect("the complete owner vector becomes the entry");
    assert!(recipe < owner && owner < entry);
    assert!(!prepare.contains("reserve_direct_process"));
    assert!(!prepare.contains("Term::"));

    let facade = include_str!("../../dreamvm/src/lib.rs");
    let execute = section(facade, "fn execute_entry(", "Build a scheduler seeded");
    let project = execute
        .find(".map(dreamvm_etf::dream_to_etf)")
        .expect("the facade projects public arguments to ETF");
    let prepare = execute
        .find("scheduler.prepare_selected_direct_entry")
        .expect("the facade prepares canonical owners");
    let spawn = execute
        .find("scheduler.try_spawn_activated_module")
        .expect("the facade admits only the prepared entry");
    assert!(project < prepare && prepare < spawn);
    assert!(execute.contains("VmError::SchedulerError(error.to_string())"));
    assert!(execute.contains("InterpError::OwnedUncaughtException(_) => VmError::CallError(e)"));

    let boot = include_str!("../src/controllers/boot_executor.rs");
    let start = section(boot, "fn start_boot_driver(", "Seed `erl_prim_loader`");
    let seed = start
        .find("ensure_prim_loader_config(scheduler)?")
        .expect("selected boot ensures its persistent loader config first");
    let source = start
        .find("build_script_etf(scheduler, script)")
        .expect("selected boot builds portable source");
    let prepare = start
        .find("prepare_selected_direct_entry(function_idx, &[script_term])")
        .expect("selected boot prepares the owned entry");
    let spawn = start
        .find("spawn_activated_boot_driver(driver_module, entry)")
        .expect("selected boot admits the prepared entry");
    assert!(seed < source && source < prepare && prepare < spawn);

    let on_load = include_str!("../src/code_service.rs");
    let coordinator = section(
        on_load,
        "fn try_spawn_on_load_coordinator_entry(",
        "fn advance_awaiting_on_load_coordinator(",
    );
    assert!(coordinator.contains("args: vec![OwnedTerm::portable_atom(module.clone())]"));

    let shutdown = section(
        include_str!("../src/beam.rs"),
        "fn apply_kernel_shutdown_hooks_inner(",
        "Enqueue `exit(Master, shutdown)`",
    );
    assert!(shutdown.contains(
        "let shutdown_arg = OwnedTerm::portable_atom(erly_symbols::Atom::known(\"shutdown\"))"
    ));
}
