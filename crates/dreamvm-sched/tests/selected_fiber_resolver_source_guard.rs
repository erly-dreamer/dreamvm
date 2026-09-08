//! Source and real-fixture laws for selected Fiber global/via resolution.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_desires_retain_only_recipes_atoms_and_deadline() {
    let root = workspace_root();
    let channel = read(root.join("crates/dreamvm-fiber/src/channel.rs"));
    let resolve_send = item(&channel, "    ResolveSend {");
    let resolve_call = item(&channel, "    ResolveGenCall {");
    for required in [
        "module: Atom",
        "name: SelectedEncodeRecipe",
        "msg: SelectedEncodeRecipe",
    ] {
        assert!(
            resolve_send.contains(required),
            "missing send field {required}"
        );
    }
    for required in [
        "module: Atom",
        "name: SelectedEncodeRecipe",
        "req: SelectedEncodeRecipe",
        "deadline_ms: Option<u64>",
    ] {
        assert!(
            resolve_call.contains(required),
            "missing call field {required}"
        );
    }
    for forbidden in ["ExecutionWord", "PreparedTermBuildPlan", "TermRef"] {
        assert!(!resolve_send.contains(forbidden));
        assert!(!resolve_call.contains(forbidden));
    }

    let handle = read(root.join("crates/dreamvm-fiber/src/handle.rs"));
    let selected_send = item(
        &handle,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn send<T: Encode>",
    );
    assert!(selected_send.contains("Dest::Global(name) => Desire::ResolveSend"));
    assert!(selected_send.contains("Dest::Via(module, name) => Desire::ResolveSend"));
    let selected_call = item(
        &handle,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn call<R: Request>",
    );
    assert!(selected_call.contains("self.resolved_gen_call_owned"));
    assert!(!selected_call.contains("resolved_gen_call_raw"));
}

#[test]
fn source_build_is_bounded_and_retry_retains_every_exact_owner() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let holder = item(&task, "pub(crate) struct PendingResidentFiberResolver {");
    for required in [
        "name: Option<PendingNativeResidentSendSource>",
        "built_name: Option<dreamvm_term::OwnedTerm>",
        "operation: Option<PendingResidentFiberResolverOperation>",
    ] {
        assert!(holder.contains(required), "missing holder field {required}");
    }
    let drop_impl = item(&task, "impl Drop for PendingResidentFiberResolver {");
    assert!(drop_impl.contains("catch_unwind"));
    assert!(drop_impl.contains("retire_panic_contained"));

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let prepare = item(
        &kernel,
        "pub(crate) fn prepare_running_selected_fiber_resolver(",
    );
    assert_eq!(
        prepare.matches("build_running_native_send_source").count(),
        3,
        "one name arm plus one send and one call payload arm remain explicit"
    );
    let name = prepare.find("if let Some(name_source)").unwrap();
    let payload = prepare
        .find("match operation")
        .expect("payload build follows name build");
    assert!(name < payload);
    for required in [
        "RunningResidentFiberResolverSettlement::Retry",
        "PendingResidentFiberResolver::from_parts",
        "Some(name)",
        "retire_selected_send_values",
    ] {
        assert!(
            prepare.contains(required),
            "missing recovery step {required}"
        );
    }
}

#[test]
fn private_child_import_has_one_empty_inventory_and_one_result_route() {
    let root = workspace_root();
    let table = read(root.join("crates/dreamvm-process/src/table.rs"));
    let scope = item(&table, "pub fn with_selected_fiber_resolver_term_scope<R>(");
    assert!(scope.contains("ProcessStatus::Created"));
    assert!(scope.contains("execution_root_counts().total() != 0"));
    assert!(scope.contains("SelectedFiberResolverFreshRootAuthority"));

    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let lender = item(
        &interp,
        "pub fn with_selected_fiber_resolver_argument_slot<R>(",
    );
    assert!(lender.contains("self.ensure_x(0)"));
    assert!(lender.contains("install(&mut self.x_regs[..1])"));

    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let child = item(&run_loop, "fn spawn_selected_fiber_resolver_runner(");
    for required in [
        "resolve_function(function_idx.atom(), 1)",
        "arguments.try_reserve_exact(1)",
        "with_selected_fiber_resolver_term_scope",
        "with_selected_fiber_resolver_argument_slot",
        "prepare_guarded_owned_term_import_batch_install",
        "ReservedBeamProcess",
    ] {
        assert!(child.contains(required), "missing child step {required}");
    }
    let scope = child
        .find("let import = process.with_selected_fiber_resolver_term_scope")
        .expect("the private resolver owns one lexical import scope");
    let install = child
        .find("installer.install_import_batch()")
        .expect("the import commits before its heap scope ends");
    let finish = child
        .find("match import")
        .expect("the scope returns only a typed terminal");
    assert!(scope < install && install < finish);
    assert!(child.contains("|atom: erly_symbols::Atom|"));
    assert!(child.contains("SelectedFreshChildImport::Retry"));

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let start = item(&drain, "pub(super) fn start_selected_fiber_resolver(");
    let reserve = start.find("apply_result_routes.try_reserve(1)").unwrap();
    let spawn = start.find("spawn_selected_fiber_resolver_runner").unwrap();
    let route = start
        .find("apply_result_routes.insert(key, route)")
        .unwrap();
    assert!(reserve < spawn && spawn < route);
    assert!(start.contains("restore_selected_fiber_resolver_request"));
}

#[test]
fn callback_decodes_one_pid_then_reuses_common_send_and_gen_call() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let terminal = item(&drain, "fn continue_selected_fiber_after_resolver(");
    for required in [
        "OwnedDecodeSession::<DreamPid>::new(result).resume(1)",
        "Err(session.into_source())",
        "PendingResidentSend::native_owned",
        "PendingResidentMaterialization::FiberGenCall",
        "PendingNativeResidentSendSource::Owned(req)",
        "FiberDeliver::EffectUnroutable",
        "FiberDeliver::CallNoProc",
    ] {
        assert!(
            terminal.contains(required),
            "missing callback step {required}"
        );
    }
    for forbidden in ["OffHeapTerm", "Term::", "TermRef", "from_raw", "loop {"] {
        assert!(
            !terminal.contains(forbidden),
            "selected callback regained forbidden surface {forbidden}"
        );
    }

    let route = item(
        &drain,
        "pub(super) fn route_transient_apply_result(&mut self, pid: &DreamPid, result: OwnedTerm)",
    );
    assert!(route.contains("self.continue_selected_fiber_after_resolver"));
    assert!(route.contains("self.fail_selected_apply_result_route(route)"));
}

#[test]
fn real_fixtures_pin_send_call_failure_and_owner_cancellation() {
    let root = workspace_root();
    for fixture in ["global", "fiber_via_registry"] {
        let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
        assert_eq!(bytes.get(..4), Some(b"FOR1".as_slice()));
        assert_eq!(bytes.get(8..12), Some(b"BEAM".as_slice()));
        dreamvm_loader::parse_beam(bytes).expect("resolver fixture remains real BEAM bytecode");
    }
    let via = read(root.join("crates/dreamvm-test-fixtures/sources/fiber_via_registry.erl"));
    assert!(via.contains("whereis_name({Pid, resolver_probe}) when is_pid(Pid)"));
    assert!(via.contains("whereis_name(block_forever)"));
    let provenance = read(root.join("crates/dreamvm-test-fixtures/fixtures/.provenance.toml"));
    assert!(provenance.contains("fiber_via_registry = \""));

    let oracle = read(root.join("crates/dreamvm-sched/tests/fiber_effects.rs"));
    for test in [
        "fn fiber_via_send_runs_the_real_resolver_before_common_delivery()",
        "fn fiber_global_call_runs_the_real_resolver_then_monitored_gen_call()",
        "fn fiber_resolver_failure_returns_the_purpose_error_once()",
        "fn exiting_a_fiber_cancels_its_real_resolver_runner()",
        "fn fiber_via_resolver_contract_matches_pinned_otp()",
    ] {
        assert!(oracle.contains(test), "missing resolver oracle {test}");
    }
}
