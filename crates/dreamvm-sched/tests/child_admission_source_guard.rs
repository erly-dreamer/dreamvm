//! Source-level guards for the exact child-admission capability boundary.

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
        .expect("dreamvm-sched must remain under <workspace>/crates")
        .to_path_buf()
}

fn collect_rust_sources(path: &Path, sources: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
    {
        let path = entry.expect("workspace directory entry").path();
        if path.is_dir() {
            collect_rust_sources(&path, sources);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            sources.push(path);
        }
    }
}

fn declaration<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let source = source
        .split_once(start)
        .unwrap_or_else(|| panic!("missing declaration start: {start}"))
        .1;
    source
        .split_once(end)
        .unwrap_or_else(|| panic!("missing declaration end after {start}: {end}"))
        .0
}

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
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

fn assert_closed_child_surface(label: &str, source: &str) {
    for forbidden in [
        "spawn_rust_process(",
        "process_table_mut(",
        "&mut Scheduler",
        "HostOpSender",
        "Sender<SubstrateQuery>",
        "raw_host_op_sender(",
        "substrate_query_sender(",
        "ResidentChildSpawner::new(",
        "for_current_scheduler_resident",
    ] {
        assert!(
            !source.contains(forbidden),
            "{label} regained legacy child authority: {forbidden}"
        );
    }
}

#[test]
fn builder_and_pending_receipt_expose_no_runtime_authority() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/spawn_child.rs"));
    let builder = declaration(&source, "pub type ChildBuilder =", ">;");
    for forbidden in [
        "ProcessServices",
        "ProcessTable",
        "Scheduler",
        "HostOpSender",
        "SubstrateQuery",
    ] {
        assert!(
            !builder.contains(forbidden),
            "ChildBuilder must not receive pre-accept authority: {forbidden}"
        );
    }
    assert!(builder.contains("ResidentRuntimeReceiver"));
    assert!(!builder.contains("Arc<ResidentRuntime>"));

    let admission = declaration(
        &source,
        "impl<'a> ChildAdmission<'a> {",
        "impl Drop for ChildAdmission<'_>",
    );
    for forbidden in [
        "pub fn child_sender(",
        "pub fn host_op_sender(",
        "pub fn process_services(",
        "pub fn substrate_query_sender(",
        "pub fn pid_generator(",
        "pub fn runtime(",
        "pub fn install_rust_attachment(",
    ] {
        assert!(
            !admission.contains(forbidden),
            "ChildAdmission must not expose pre-accept authority: {forbidden}"
        );
    }

    let pending = declaration(
        &source,
        "impl ChildReceipt {",
        "impl std::fmt::Debug for ChildReceipt",
    );
    for forbidden in [
        "pub fn runtime(",
        "pub fn resident_effects(",
        "pub fn child_spawner(",
        "pub fn query_handle(",
        "pub fn pid_generator(",
        "pub fn atom_table(",
        "pub fn resource_owner(",
    ] {
        assert!(
            !pending.contains(forbidden),
            "Pending ChildReceipt must remain lifecycle-only: {forbidden}"
        );
    }
}

#[test]
fn deleted_child_authority_bridges_do_not_return() {
    let root = workspace_root();
    let scheduler = read(root.join("crates/dreamvm-sched/src/spawn_child.rs"));
    let supervisor = read(root.join("crates/dreamvm-host-runtime/src/gen_supervisor_host.rs"));
    let native_trait = read(root.join("crates/dreamvm-bif-traits/src/native_spawn.rs"));

    for forbidden in [
        "deliver_ready_with",
        "for_current_scheduler_resident",
        "ReadyLinkAuthority::bind",
        "linked_on_ready",
        "SpawnChildFactory",
    ] {
        assert!(
            !scheduler.contains(forbidden),
            "deleted child-authority bridge returned: {forbidden}"
        );
    }
    assert!(
        !supervisor.contains("spawn_rust_process("),
        "supervisor construction must use the exact child transaction"
    );
    assert!(
        !native_trait.contains("link_to: Pid"),
        "native spawn links must originate from exact ResidentOps authority"
    );

    for path in [
        "crates/dreamvm-host-runtime/src/service_spec.rs",
        "crates/dreamvm-host-runtime/src/service_start.rs",
        "crates/dreamvm-host-runtime/src/supervisor_spec.rs",
        "crates/dreamvm-host-runtime/src/task.rs",
    ] {
        assert_closed_child_surface(path, &read(root.join(path)));
    }

    let process_tier = read(root.join("crates/dreamvm-host-runtime/src/process_tier.rs"));
    for item in [
        "fn seat_tier_bridge(",
        "pub(crate) fn async_spawn_factory(",
        "pub(crate) fn thread_spawn_factory(",
        "pub(crate) fn sync_spawn_factory(",
    ] {
        assert_closed_child_surface(item, rust_item(&process_tier, item));
    }

    let gen_server = read(root.join("crates/dreamvm-host-runtime/src/gen_server_host.rs"));
    for item in [
        "fn prepare_child_gen_server<G, R>(",
        "pub(crate) fn seat_raw_gen_server<G: RawGenServer>(",
        "pub(crate) fn seat_gen_server_with_init_reason_driver<G, D, F, R>(",
        "pub(crate) fn seat_gen_server_with_async_owned_init_driver<G, D, F, Fut>(",
        "pub(crate) fn seat_raw_hibernating_gen_server<G: raw::Hibernate>(",
        "pub(crate) fn seat_hibernating_gen_server_with_init_reason_driver<G, D, F, R>(",
        "pub(crate) fn seat_hibernating_gen_server_with_async_owned_init_driver<G, D, F, Fut>(",
    ] {
        assert_closed_child_surface(item, rust_item(&gen_server, item));
    }

    let typed = read(root.join("crates/dreamvm-host-runtime/src/typed_gen_server.rs"));
    for item in [
        "pub(crate) fn seat_typed_gen_server_with_init<T, F>(",
        "pub(crate) fn seat_typed_gen_server_with_async_init<T, F, Fut>(",
        "pub(crate) fn seat_hibernating_typed_gen_server_with_init<T, F>(",
        "pub(crate) fn seat_hibernating_typed_gen_server_with_async_init<T, F, Fut>(",
        "pub fn seat_registered_typed_gen_server<T, I, E, F>(",
    ] {
        assert_closed_child_surface(item, rust_item(&typed, item));
    }

    let native_spawn = read(root.join("crates/dreamvm-host-runtime/src/native_spawn_host.rs"));
    let native_child = native_spawn
        .split_once("pub fn install_native_spawner(")
        .expect("native child construction precedes VM-root installation")
        .0;
    assert_closed_child_surface("native child builders", native_child);

    assert!(!supervisor.contains("process_table_mut("));
    assert!(!supervisor.contains("ResidentChildSpawner::new("));
    for item in [
        "pub(crate) fn seat_supervisor_initializing(",
        "async fn spawn_child_via_scheduler(",
        "async fn start_initial_child(",
        "async fn restart_stopped_child(",
    ] {
        assert_closed_child_surface(item, rust_item(&supervisor, item));
    }
}

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn native_spawn_origin_is_minted_only_by_current_resident_ops() {
    let root = workspace_root();
    let mut sources = Vec::new();
    collect_rust_sources(&root.join("crates"), &mut sources);
    let callers: Vec<_> = sources
        .into_iter()
        .filter(|path| path.components().any(|part| part.as_os_str() == "src"))
        .filter(|path| read(path).contains("NativeSpawnOrigin::erase"))
        .collect();
    assert_eq!(
        callers,
        vec![root.join("crates/dreamvm-process/src/resident_ops.rs")],
        "only ResidentOps may erase exact current native-spawn authority"
    );

    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let request = declaration(&interp, "fn request_native_spawn(", "fn nodes(");
    assert!(request.contains("ctx.resident_ops.request_native_spawn"));
    assert!(!request.contains("native_spawner()"));

    let bif = read(root.join("crates/dreamvm-bif-erlang/src/dreamvm_mod.rs"));
    assert!(bif.contains("env.request_native_spawn(&ty, init_args, Some(name))"));
    assert!(!bif.contains("NativeSpawnOrigin::erase"));
}

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn native_spawner_installation_stays_scheduler_owned() {
    let root = workspace_root();
    let host = read(root.join("crates/dreamvm-host-runtime/src/native_spawn_host.rs"));
    let installer = rust_item(&host, "pub fn install_native_spawner(");
    assert!(installer.contains("sched.install_native_spawner("));
    assert!(!installer.contains("process_table"));
    assert!(!installer.contains("set_native_spawner"));

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let kernel_installer = rust_item(&kernel, "pub fn install_native_spawner(");
    // The spawner is a field of the resident-independent state half, so the one
    // sanctioned setter names that half rather than the resident owner it is
    // reached through today. The pin stays exact: one call form, one function.
    assert!(kernel_installer.contains("self.state_mut().set_native_spawner(spawner)"));
    assert!(!kernel_installer.contains("ResidentOps"));

    let mut sources = Vec::new();
    collect_rust_sources(&root.join("crates"), &mut sources);
    let raw_setter_callers: Vec<_> = sources
        .into_iter()
        .filter(|path| path.components().any(|part| part.as_os_str() == "src"))
        .filter(|path| read(path).contains(".set_native_spawner("))
        .collect();
    assert_eq!(
        raw_setter_callers,
        vec![root.join("crates/dreamvm-sched/src/process_kernel.rs")],
        "only the scheduler kernel may populate the current table slot"
    );

    let beam = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let beam_installer = rust_item(&beam, "pub fn install_native_spawner(");
    assert!(beam_installer.contains("self.kernel.install_native_spawner(spawner)"));
    assert!(!beam_installer.contains("process_table"));
}

#[test]
fn resident_effect_generation_survives_the_owner_queue() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-node-substrate/src/host_op.rs"));
    let host_op = rust_item(&source, "pub enum HostOp");
    let resident = declaration(host_op, "Resident {", "},");
    assert!(resident.contains("subject: Pid"));
    assert!(resident.contains("generation: DirectoryGeneration"));
    assert!(resident.contains("op: ResidentHostOp"));

    let send = declaration(
        &source,
        "pub fn send(&self, op: ResidentHostOp)",
        "pub(crate) fn send_substrate_op",
    );
    assert!(send.contains("HostOp::Resident"));
    assert!(!send.contains("into_host_op"));

    for (path, end) in [
        ("crates/dreamvm-sched/src/process_kernel.rs", "fn send("),
        (
            "crates/dreamvm-sched/src/run_loop/drain.rs",
            "fn apply_host_call(",
        ),
    ] {
        let drain = read(root.join(path));
        let apply = declaration(&drain, "fn apply_host_op(&mut self, op: HostOp)", end);
        assert!(apply.contains("HostOp::Resident"), "{path}");
        assert!(apply.contains("directory_generation(&subject)"), "{path}");
        assert!(apply.contains("op.reject_process_gone()"), "{path}");
    }
}

#[test]
fn fiber_startup_uses_one_exact_cold_park() {
    let root = workspace_root();
    let process_tier = read(root.join("crates/dreamvm-host-runtime/src/process_tier.rs"));
    assert!(process_tier.contains("fiber.park_startup_terminal()"));
    assert!(
        !process_tier.contains("sleep(Duration::ZERO)"),
        "startup completion must not poll through the timer path"
    );

    let channel = read(root.join("crates/dreamvm-fiber/src/channel.rs"));
    assert!(channel.contains("StartupTerminal"));
    assert!(channel.contains("StartupReleased"));

    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    assert!(process.contains("StartupWaiting"));
    assert!(process.contains("StartupReleased"));

    let scheduler = read(root.join("crates/dreamvm-sched/src/spawn_child.rs"));
    assert!(scheduler.contains("ReleaseStartupWait"));
    assert!(scheduler.contains("cleanup.generation"));
}
