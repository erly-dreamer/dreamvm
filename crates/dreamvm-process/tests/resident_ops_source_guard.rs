//! Source-level guard for the cross-crate process-BIF authority boundary.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-process must remain under <workspace>/crates")
        .to_path_buf()
}

#[test]
fn process_bif_function_pointer_names_only_resident_ops() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/process_bif.rs"));
    assert!(
        source.contains("residents: &mut ResidentOps<'_>"),
        "ProcessBifFn must carry the call-scoped ResidentOps capability"
    );
    assert!(
        !source.contains("ProcessTable"),
        "the process-BIF registration surface must not name raw process storage"
    );
}

#[test]
fn interpreter_context_exposes_resident_ops_not_a_table() {
    let source = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let start = source
        .find("pub struct ProcessBifCtx<'a> {")
        .expect("ProcessBifCtx declaration must exist");
    let body = source[start..]
        .split_once("\n}")
        .expect("ProcessBifCtx declaration must close")
        .0;
    assert!(body.contains("pub resident_ops: ResidentOps<'a>"));
    assert!(!body.contains("pub table:"));
    assert!(!body.contains(": &'a mut ProcessTable"));
    assert!(!body.contains(": &mut ProcessTable"));
    assert!(!source.contains("ProcessBifCtx::process_table_mut"));
    assert!(!source.contains("ctx.table"));
}

#[test]
fn resident_ops_has_no_raw_storage_escape_surface() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resident_ops.rs"));
    for forbidden in [
        "impl Deref for ResidentOps",
        "impl DerefMut for ResidentOps",
        "pub fn table(",
        "pub fn process_table(",
        "pub fn process_table_mut(",
        "pub fn get(",
        "pub fn get_mut(",
        "pub fn timers_mut(",
        "pub fn pending_spawns_mut(",
        "pub fn iter(",
        "pub fn run_queue(",
        "pub fn home_directory(",
        "pub fn route_directory(",
    ] {
        assert!(
            !source.contains(forbidden),
            "ResidentOps must not expose forbidden raw authority: {forbidden}"
        );
    }
}

#[test]
fn resident_ops_uses_one_private_allocation_free_backend_shape() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resident_ops.rs"));
    for required in [
        "trait ResidentBackend: ResidentSemanticBackend",
        "impl ResidentBackend for ProcessTable",
        "impl<C> ResidentBackend for CallbackBackend<'_, '_, C>",
        "backend: &'a mut dyn ResidentBackend",
        "run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R",
        "fn validate_current(",
        "Self::validate_current(backend, current);",
        "Self::validate_current(table, current);",
    ] {
        assert!(
            source.contains(required),
            "ResidentOps must retain its private scoped backend contract: {required}"
        );
    }
    for forbidden in [
        "self.table",
        "Box<dyn ResidentBackend",
        "Arc<dyn ResidentBackend",
        "enum ResidentBackend",
        "ResidentBackendKind",
        "unsafe {",
    ] {
        assert!(
            !source.contains(forbidden),
            "ResidentOps must not add backend storage, selection, or erasure: {forbidden}"
        );
    }
}

#[test]
fn native_host_driving_uses_only_semantic_resident_operations() {
    let host = read(workspace_root().join("crates/dreamvm-rust-process/src/host.rs"));
    assert!(host.contains("fn drive(&mut self, residents: &mut ResidentOps<'_>)"));
    assert!(!host.contains("fn drive(&mut self, table: &mut ProcessTable) -> DriveOutcome"));

    let take = function_body(&host, "fn take_native_message_with_residents(");
    assert!(take.contains("residents.take_native_mailbox_message(pid)?"));
    assert!(!take.contains("ProcessTable"));
    assert!(!take.contains("ResidentOps::bind"));

    // Resident authority for a host drive belongs to the kernel, which owns the
    // resident storage. The attachment store owns opaque payloads and their
    // order, so it must not name or recover resident storage at all.
    let scheduler = read(workspace_root().join("crates/dreamvm-sched/src/process_kernel.rs"));
    let scheduler_drive = function_body(&scheduler, "pub(crate) fn drive_rust_hosts_with(");
    assert_eq!(
        scheduler_drive.matches("ResidentOps::bind").count(),
        1,
        "the kernel must bind resident authority once per host drive"
    );
    assert!(scheduler_drive.contains("host.drive(&mut residents)"));

    let attachments = read(workspace_root().join("crates/dreamvm-sched/src/host_attachment.rs"));
    let drive = function_body(&attachments, "pub(crate) fn drive_with(");
    assert!(
        !drive.contains("ResidentOps") && !drive.contains("ProcessTable"),
        "the attachment owner must not name or bind resident storage"
    );
    assert!(drive.contains("drive(&host_pid, host.as_mut())"));
    assert!(!drive.contains("host.drive("));
}

fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("expected function signature: {signature}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("function body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1).expect("function braces must balance");
                if depth == 0 {
                    return &source[body_start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("function body must close: {signature}");
}

#[test]
fn scheduler_emulator_logger_uses_semantic_resident_operations() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    for signature in [
        "fn resolve_system_logger(&mut self)",
        "fn emit_uncaught_error_report(",
    ] {
        let body = function_body(&source, signature);
        assert!(
            body.contains("ResidentOps::bind"),
            "{signature} must enter resident storage through ResidentOps"
        );
        let raw_table_access = body.replace(
            "ResidentOps::bind(&mut self.kernel.table, None)",
            "ResidentOps::bind(<resident-store>, None)",
        );
        assert!(
            !raw_table_access.contains("self.kernel.table"),
            "{signature} must not regain raw resident authority"
        );
    }
}

#[test]
fn scheduler_live_crashdump_uses_owned_semantic_snapshots() {
    let crashdump = read(workspace_root().join("crates/dreamvm-sched/src/crashdump.rs"));
    let drain = function_body(&crashdump, "fn drain_crashdump_requests(&mut self)");
    assert!(drain.contains("self.local_crashdump_snapshot()"));
    assert!(!drain.contains("self.kernel.table"));

    let snapshot = function_body(&crashdump, "fn local_crashdump_snapshot(&mut self)");
    assert_eq!(
        snapshot.matches("ResidentOps::bind").count(),
        1,
        "one cooperative contribution must bind resident authority once"
    );
    assert!(snapshot.contains("residents.resident_pids()"));
    assert!(snapshot.contains("residents.process_snapshots()"));
    let raw_snapshot_access = snapshot.replace(
        "ResidentOps::bind(&mut self.kernel.table, None)",
        "ResidentOps::bind(<resident-store>, None)",
    );
    assert!(
        !raw_snapshot_access.contains("self.kernel.table"),
        "the live snapshot must not regain raw resident-table authority"
    );

    let current_functions = function_body(&crashdump, "fn crashdump_current_functions(");
    assert!(crashdump.contains("resident_pids: &[Pid]"));
    assert!(current_functions.contains("resident_pids"));
    assert!(!current_functions.contains("self.kernel.table"));
    assert!(!current_functions.contains("ResidentOps::bind"));
}

#[test]
fn scheduler_live_break_process_lists_use_one_owned_semantic_capture() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/break_info.rs"));
    assert!(source.contains("pub fn render_break_info(&mut self, kind: BreakInfoKind)"));
    assert!(source.contains("fn render_break_proc_info(&mut self)"));

    let renderer = function_body(
        &source,
        "pub(crate) fn render_break_process_entries(&mut self)",
    );
    assert_eq!(
        renderer.matches("ResidentOps::bind").count(),
        1,
        "one live process-list contribution must bind resident authority once"
    );
    for expected in [
        ".resident_pids()",
        ".resident_pid(&pid)",
        "residents.process_snapshots()",
    ] {
        assert!(
            renderer.contains(expected),
            "the live process-list capture must retain {expected}"
        );
    }
    let raw_renderer = renderer.replace(
        "ResidentOps::bind(&mut self.kernel.table, None)",
        "ResidentOps::bind(<resident-store>, None)",
    );
    assert!(
        !raw_renderer.contains("self.kernel.table") && !raw_renderer.contains("process_table"),
        "live process-list rendering must not regain raw resident authority"
    );
    let owned_capture_end = renderer
        .find("process_snapshots\n            .into_iter()")
        .expect("owned resident capture must finish before process rendering");
    let render_start = renderer
        .find("self.render_one_process")
        .expect("process rendering must retain task-pool current functions");
    assert!(owned_capture_end < render_start);

    let one_process = function_body(&source, "fn render_one_process(");
    assert!(one_process.contains("self.pool.get_task(pid)"));
    assert!(!one_process.contains("self.kernel.table"));
    assert!(!one_process.contains("ResidentOps::bind"));

    let drain = read(workspace_root().join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    for (start, end, semantic_call) in [
        (
            "SubstrateQuery::BreakInfo {\n                kind: BreakInfoKind::ProcInfo,",
            "SubstrateQuery::BreakInfo {\n                kind: BreakInfoKind::SystemInfo,",
            "self.render_break_info(kind)",
        ),
        (
            "SubstrateQuery::ProcessKillerList { reply } =>",
            "SubstrateQuery::ProcessListPart { aggregation } =>",
            "self.render_break_process_entries()",
        ),
        (
            "SubstrateQuery::ProcessListPart { aggregation } =>",
            "SubstrateQuery::SystemInfoPart { aggregation } =>",
            "self.render_break_process_entries()",
        ),
    ] {
        let start = drain
            .find(start)
            .unwrap_or_else(|| panic!("live break consumer must remain: {start}"));
        let end = drain[start..]
            .find(end)
            .map(|offset| start + offset)
            .unwrap_or_else(|| panic!("following break arm must remain: {end}"));
        let arm = &drain[start..end];
        assert!(arm.contains(semantic_call));
        assert!(!arm.contains("self.kernel.table"));
        assert!(!arm.contains("process_table"));
    }
}

#[test]
fn scheduler_wedge_diagnostic_uses_one_owned_semantic_capture() {
    let scheduler = read(workspace_root().join("crates/dreamvm-sched/src/beam.rs"));
    let snapshot = function_body(&scheduler, "pub fn render_process_snapshot(&mut self)");
    assert_eq!(
        snapshot.matches("ResidentOps::bind").count(),
        1,
        "one terminal diagnostic must bind resident authority once"
    );
    for expected in [
        ".resident_pids()",
        "residents.resident_pid(&listed_pid)",
        "residents.resident_info(&listed_pid)",
        "residents.name_of_pid(pid)",
    ] {
        assert!(
            snapshot.contains(expected),
            "the terminal diagnostic must retain {expected}"
        );
    }
    assert!(snapshot.contains("(\"<gone>\".to_string(), 0, Vec::new(), None)"));
    let raw_snapshot_access = snapshot.replace(
        "ResidentOps::bind(&mut self.kernel.table, None)",
        "ResidentOps::bind(<resident-store>, None)",
    );
    assert!(
        !raw_snapshot_access.contains("self.kernel.table"),
        "owned wedge rendering must not regain raw resident authority"
    );
    assert!(!snapshot.contains("self.kernel.services"));
    let owned_capture_end = snapshot
        .find("snapshots.sort_by_key")
        .expect("owned resident capture must finish before deterministic sorting");
    let first_pool_read = snapshot
        .find("self.pool")
        .expect("wedge rendering must retain task-pool diagnostics");
    assert!(
        owned_capture_end < first_pool_read,
        "resident authority must end before task-pool rendering begins"
    );
    assert!(!snapshot[..owned_capture_end].contains("self.pool"));

    let boot = read(workspace_root().join("crates/dreamvm-sched/src/controllers/boot_executor.rs"));
    assert!(boot.contains("fn drive_until_exit(\n    scheduler: &mut Scheduler,"));
    assert!(boot.contains("Scheduler::render_process_snapshot(scheduler)"));
    assert!(!boot.contains("scheduler.render_process_snapshot()"));

    let probe = read(workspace_root().join("crates/dreamvm/tests/tcp_client_active_probe.rs"));
    assert!(probe.contains("fn drive_to_exit(\n    sched: &mut Scheduler,"));
    assert!(probe.contains("Scheduler::render_process_snapshot(sched)"));
    assert!(!probe.contains("sched.render_process_snapshot()"));
}

#[test]
fn graceful_shutdown_uses_one_owned_exit_watch() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/beam.rs"));
    let pending = function_body(&source, "pub fn graceful_shutdown_pending(&mut self)");
    assert_eq!(
        pending.matches("ResidentOps::bind").count(),
        1,
        "the shutdown poll must bind resident authority once"
    );
    assert!(pending.contains("residents.resident_exit_watch()"));
    assert!(pending.contains("exit_watch.all_absent(&application_masters)"));

    let controller = pending
        .find("self.has_application_controller_shutdown_path()")
        .expect("application-controller precedence must remain explicit");
    let snapshot = pending
        .find("self.running_application_masters()")
        .expect("the ac_tab snapshot must remain");
    let bind = pending
        .find("ResidentOps::bind")
        .expect("the semantic resident bind must remain");
    assert!(controller < snapshot && snapshot < bind);

    let raw_pending = pending.replace(
        "ResidentOps::bind(&mut self.kernel.table, None)",
        "ResidentOps::bind(<resident-store>, None)",
    );
    for forbidden in [
        "self.kernel.table",
        ".contains(",
        ".is_alive(",
        ".is_alive_observed(",
        ".resident_pid(",
        "process_table",
    ] {
        assert!(
            !raw_pending.contains(forbidden),
            "shutdown liveness must not regain raw authority: {forbidden}"
        );
    }
}

#[test]
fn scheduler_quiescent_crashdump_keeps_the_stopped_snapshot_explicit() {
    let source = read(workspace_root().join("crates/dreamvm-sched/src/beam.rs"));
    assert!(source.contains("quiescent on the calling thread"));
    assert!(!source.contains("pub fn fill_crashdump(&self"));

    let body = function_body(&source, "pub fn fill_quiescent_crashdump(&self");
    assert!(body.contains("self.kernel.table.iter_pids()"));
    assert!(body.contains(".process_snapshot()"));
    assert!(body.contains("self.crashdump_current_functions(&resident_pids)"));
    assert!(!body.contains("ResidentOps::bind"));
}

#[test]
fn substrate_process_summary_uses_one_owned_semantic_snapshot() {
    for relative in [
        "crates/dreamvm-sched/src/run_loop/drain.rs",
        "crates/dreamvm-sched/src/process_kernel.rs",
    ] {
        let source = read(workspace_root().join(relative));
        let start = source
            .find("SubstrateQuery::ProcessSummary { pid, reply } =>")
            .unwrap_or_else(|| panic!("{relative} must handle ProcessSummary"));
        let end = source[start..]
            .find("SubstrateQuery::Memory")
            .map(|offset| start + offset)
            .unwrap_or_else(|| panic!("{relative} must keep the following Memory arm"));
        let arm = &source[start..end];
        assert_eq!(
            arm.matches("ResidentOps::bind").count(),
            1,
            "{relative} must bind resident authority once"
        );
        assert!(arm.contains(".process_summary(&pid)"));
        assert!(!arm.contains("local_pid_key"));
        assert!(!arm.contains(".table.process_summary"));
    }
}

#[test]
fn substrate_liveness_uses_one_lazy_semantic_observation() {
    for (relative, branch) in [
        (
            "crates/dreamvm-sched/src/run_loop/drain.rs",
            ".is_none_or(|_| ResidentOps::bind",
        ),
        (
            "crates/dreamvm-sched/src/process_kernel.rs",
            ".is_some_and(|_| ResidentOps::bind",
        ),
    ] {
        let source = read(workspace_root().join(relative));
        let start = source
            .find("SubstrateQuery::IsProcessAlive { pid, reply } =>")
            .unwrap_or_else(|| panic!("{relative} must handle IsProcessAlive"));
        let end = source[start..]
            .find("SubstrateQuery::CanonicalLocalPid")
            .map(|offset| start + offset)
            .unwrap_or_else(|| panic!("{relative} must keep the following identity arm"));
        let arm = &source[start..end];
        assert_eq!(
            arm.matches("ResidentOps::bind").count(),
            1,
            "{relative} must bind lifecycle observation once for a local pid"
        );
        assert!(arm.contains(branch));
        assert!(arm.contains(".is_alive(&pid)"));
        assert!(
            arm.find("ResidentOps::bind")
                .expect("semantic bind remains")
                > arm.find(branch).expect("local-only lazy branch remains"),
            "{relative} must not construct ResidentOps for its nonlocal branch"
        );
        let raw_access = arm
            .replace(
                "ResidentOps::bind(&mut self.kernel.table, None)",
                "ResidentOps::bind(<resident-store>, None)",
            )
            .replace(
                "ResidentOps::bind(&mut self.table, None)",
                "ResidentOps::bind(<resident-store>, None)",
            );
        assert!(
            !raw_access.contains(".table.") && !raw_access.contains("process_table"),
            "{relative} must not reacquire raw table liveness authority"
        );
    }
}

#[test]
fn raw_process_table_summary_is_not_cross_crate_authority() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/table.rs"));
    assert!(source.contains("pub(crate) fn process_summary("));
    assert!(!source.contains("pub fn process_summary("));
}

#[test]
fn native_boot_validation_uses_one_owned_resident_snapshot() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-host-runtime/src/native_validation.rs"));
    let capture = function_body(&source, "fn validation_caller(scheduler: &mut Scheduler)");
    assert_eq!(
        capture
            .matches("scheduler.native_registration_validation_caller()")
            .count(),
        1,
        "boot validation must use the scheduler-owned resident snapshot once"
    );
    assert!(
        !capture.contains("ResidentOps") && !capture.contains("process_table"),
        "host runtime must not bind or recover raw resident storage"
    );

    let scheduler = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let scheduler_capture = function_body(
        &scheduler,
        "pub fn native_registration_validation_caller(&mut self)",
    );
    assert_eq!(scheduler_capture.matches("ResidentOps::bind").count(), 1);
    assert!(scheduler_capture.contains("residents.resident_pids().into_iter().next()"));
    let raw_capture = scheduler_capture.replace(
        "ResidentOps::bind(&mut self.kernel.table, None)",
        "ResidentOps::bind(<resident-store>, None)",
    );
    assert!(
        !raw_capture.contains("process_table"),
        "the scheduler capability must not expose raw process-table authority"
    );

    let validation = function_body(&source, "pub fn validate_native_registrations(");
    assert!(validation.contains("let caller = validation_caller(scheduler);"));
    assert!(!validation.contains("process_table"));
    let capture_end = validation
        .find("let caller = validation_caller(scheduler);")
        .expect("validation must capture one owned caller");
    let atoms_start = validation
        .find("let atoms = scheduler.arc_atom_table();")
        .expect("atom state must follow resident capture");
    let ets_start = validation
        .find("let ets = scheduler.ets_registry()")
        .expect("ETS state must follow resident capture");
    assert!(capture_end < atoms_start && atoms_start < ets_start);
    assert!(!source.contains("process_table().iter_pids().next()"));
    assert!(!source.contains("ResidentOps::bind"));
}
