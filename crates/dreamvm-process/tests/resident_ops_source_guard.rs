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
        scheduler_drive
            .matches("ResidentOps::with_callbacks")
            .count(),
        1,
        "the kernel must scope resident authority once per host drive"
    );
    assert!(!scheduler_drive.contains("ResidentOps::bind("));
    assert!(scheduler_drive.contains("|residents| host.drive(residents)"));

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
    let resolver = function_body(&source, "fn resolve_system_logger_destination(");
    assert!(
        resolver.contains("with_resident_ops"),
        "the destination resolver must enter resident storage through ResidentOps"
    );
    assert!(
        !resolver.contains("self.kernel.table") && !resolver.contains("ResidentOps::bind"),
        "the destination resolver must not name resident storage or bind it itself"
    );

    for signature in [
        "fn resolve_system_logger(&mut self)",
        "fn emit_uncaught_error_report(",
    ] {
        let body = function_body(&source, signature);
        assert!(
            body.contains("resolve_system_logger_destination"),
            "{signature} must delegate captured destination resolution"
        );
        assert!(
            !body.contains("self.kernel.table") && !body.contains("ResidentOps::bind"),
            "{signature} must not bypass the sole semantic resolver"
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
        snapshot.matches("with_resident_ops").count(),
        1,
        "one cooperative contribution must enter resident authority once"
    );
    assert!(snapshot.contains("residents.resident_pids()"));
    assert!(snapshot.contains("residents.process_snapshots()"));
    assert!(
        !snapshot.contains("self.kernel.table") && !snapshot.contains("ResidentOps::bind"),
        "the live snapshot must not name resident storage or bind it itself"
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
        renderer.matches("with_resident_ops").count(),
        1,
        "one live process-list contribution must enter resident authority once"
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
    assert!(
        !renderer.contains("self.kernel.table")
            && !renderer.contains("process_table")
            && !renderer.contains("ResidentOps::bind"),
        "live process-list rendering must not name resident storage or bind it itself"
    );
    let owned_capture_end = renderer
        .find("process_snapshots\n            .into_iter()")
        .expect("owned resident capture must finish before process rendering");
    let render_start = renderer
        .find("self.render_one_process")
        .expect("process rendering must retain Store task current functions");
    assert!(owned_capture_end < render_start);

    let one_process = function_body(&source, "fn render_one_process(");
    assert_eq!(one_process.matches("with_beam_task").count(), 1);
    assert!(!one_process.contains("self.kernel.table"));
    assert!(!one_process.contains("with_resident_ops"));
    assert!(!one_process.contains("self.pool"));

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
        snapshot.matches("with_resident_ops").count(),
        1,
        "one terminal diagnostic must enter resident authority once"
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
    assert!(
        !snapshot.contains("self.kernel.table") && !snapshot.contains("ResidentOps::bind"),
        "owned wedge rendering must not name resident storage or bind it itself"
    );
    assert!(!snapshot.contains("self.kernel.services"));
    let owned_capture_end = snapshot
        .find("snapshots.sort_by_key")
        .expect("owned resident capture must finish before deterministic sorting");
    let first_task_read = snapshot
        .find("self.kernel.with_beam_task")
        .expect("wedge rendering must retain Store task diagnostics");
    assert!(
        owned_capture_end < first_task_read,
        "resident authority must end before Store task rendering begins"
    );
    assert!(!snapshot[..owned_capture_end].contains("with_beam_task"));
    assert!(!snapshot.contains("self.pool"));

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
        pending.matches("with_resident_ops").count(),
        1,
        "the shutdown poll must enter resident authority once"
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
        .find("with_resident_ops")
        .expect("the semantic resident entry must remain");
    assert!(controller < snapshot && snapshot < bind);

    let raw_pending = pending.to_owned();
    for forbidden in [
        "self.kernel.table",
        "ResidentOps::bind",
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
    // Two owned reads through the owner, taken while the scheduler is stopped
    // on this thread. Naming the owner rather than its storage is what lets the
    // resident-store cutover leave this path alone; the guard is that it stays
    // a snapshot, not that it stays a table.
    assert!(body.contains("self.kernel.resident_pids()"));
    // The receiver is on its own line once rustfmt wraps the chain, so match
    // the method rather than the whole path.
    assert!(body.contains(".resident_snapshot()"));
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
            arm.matches("with_resident_ops").count(),
            1,
            "{relative} must enter resident authority once"
        );
        assert!(arm.contains(".process_summary(&pid)"));
        assert!(!arm.contains("local_pid_key"));
        assert!(!arm.contains(".table.process_summary"));
        assert!(!arm.contains("ResidentOps::bind"));
    }
}

#[test]
fn substrate_liveness_uses_one_lazy_semantic_observation() {
    for (relative, branch) in [
        (
            "crates/dreamvm-sched/src/run_loop/drain.rs",
            ".is_none()\n                    || self",
        ),
        (
            "crates/dreamvm-sched/src/process_kernel.rs",
            ".is_some()\n                        && self",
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
            arm.matches("with_resident_ops").count(),
            1,
            "{relative} must enter lifecycle observation once for a local pid"
        );
        assert!(arm.contains(branch));
        assert!(arm.contains(".is_alive(&pid)"));
        assert!(
            arm.find("with_resident_ops")
                .expect("semantic entry remains")
                > arm.find(branch).expect("local-only lazy branch remains"),
            "{relative} must not enter ResidentOps for its nonlocal branch"
        );
        assert!(
            !arm.contains(".table.")
                && !arm.contains("process_table")
                && !arm.contains("ResidentOps::bind"),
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
    assert_eq!(scheduler_capture.matches("with_resident_ops").count(), 1);
    assert!(scheduler_capture.contains("residents.resident_pids().into_iter().next()"));
    assert!(
        !scheduler_capture.contains("process_table")
            && !scheduler_capture.contains("ResidentOps::bind"),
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

/// Strip every `#[cfg(test)]` block from `source`.
///
/// Test modules are interleaved with production code in the scheduler's larger
/// files, so a guard that counts an occurrence has to know which side of the
/// line it is on. The scan is deliberately literal: it finds a `#[cfg(test)]`
/// attribute, then removes from there to the end of the item that follows,
/// tracked by brace depth.
fn production_only(source: &str) -> String {
    let mut kept = String::with_capacity(source.len());
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        if line.trim_start() != "#[cfg(test)]" {
            kept.push_str(line);
            kept.push('\n');
            continue;
        }
        // Skip the attributed item. A brace-less item (a field, a `use`) ends
        // at its first line.
        let mut depth = 0isize;
        let mut opened = false;
        for skipped in lines.by_ref() {
            let opens = isize::try_from(skipped.matches('{').count()).expect("line fits");
            let closes = isize::try_from(skipped.matches('}').count()).expect("line fits");
            if !opened && opens == 0 && !skipped.trim().is_empty() {
                // A brace-less attributed item: a field, a `use`, a constant.
                break;
            }
            opened |= opens > 0;
            depth += opens - closes;
            if opened && depth <= 0 {
                break;
            }
        }
    }
    kept
}

/// The scheduler enters `ResidentOps` at exactly the sanctioned scoped owners.
///
/// Every boundary consumer -- drain, cross-scheduler routing, introspection
/// replies, diagnostic rendering, shutdown liveness -- goes through the
/// owner's own scoped accessor, so the storage is named once per owner rather
/// than at each of the forty-odd consumers. That is what makes the resident
/// store's cutover one body per owner instead of a rewrite of every consumer,
/// and it is why the count is asserted rather than merely bounded.
#[test]
fn the_scheduler_scopes_resident_authority_only_at_its_owners() {
    let root = workspace_root();
    for (relative, expected_with, expected_backend) in [
        // Kernel boundaries scope their concrete callback contexts through
        // with_callbacks. The run slice builds one callback backend beside
        // its disjoint interpreter and IO borrows, and the parked-signal fold
        // uses one exact-current scope before its outer terminal policy runs.
        ("crates/dreamvm-sched/src/process_kernel.rs", 7, 0),
        ("crates/dreamvm-sched/src/run_loop/mod.rs", 0, 1),
        ("crates/dreamvm-sched/src/run_loop/drain.rs", 0, 0),
        ("crates/dreamvm-sched/src/run_loop/helpers.rs", 0, 0),
        ("crates/dreamvm-sched/src/beam.rs", 0, 0),
        ("crates/dreamvm-sched/src/break_info.rs", 0, 0),
        ("crates/dreamvm-sched/src/crashdump.rs", 0, 0),
        ("crates/dreamvm-sched/src/host_attachment.rs", 0, 0),
    ] {
        let production = production_only(&read(root.join(relative)));
        assert_eq!(
            production.matches("ResidentOps::with_callbacks").count(),
            expected_with,
            "{relative} has an unexpected callback scope count"
        );
        assert_eq!(
            production.matches("ResidentOps::bind_callbacks").count(),
            expected_backend,
            "{relative} has an unexpected callback backend count"
        );
        assert!(!production.contains("ResidentOps::bind("));
    }
}
