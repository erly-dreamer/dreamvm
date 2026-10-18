//! Native file, io, code, global and net_kernel host installs.

use super::*;

/// Whether the registered name `name` is free for a native host to claim.
///
/// If OTP's own process (e.g. `kernel_sup`'s `file_server_2` or `code_server`
/// child) or a prior install already holds the name, it stays the front door:
/// installing a second owner would double-register and destabilise a working
/// boot. Also `false` when the atom cannot be interned, which only happens on an
/// exhausted atom table where the native host is the least of the node's
/// problems.
pub(super) fn native_host_name_is_free(scheduler: &Scheduler, name: &str) -> bool {
    use dreamvm_term::AtomIndex;
    use erly_symbols::Atom;

    let Ok(atom) = Atom::from_utf8(name.as_bytes()) else {
        return false;
    };
    if scheduler
        .process_services()
        .whereis_name(&AtomIndex::pack(atom, 0, 0))
        .is_some()
    {
        tracing::info!("{name} already registered; native host not installed");
        return false;
    }
    true
}

/// Install a live native `file_server_2` host (ADR 0015 C3) iff OTP's own
/// `file_server` is NOT already serving it.
///
/// # The reconciliation (coexist via no-collide guard)
///
/// `file_server_2` has TWO possible providers in a DREAM daemon:
///
/// 1. **OTP's `file_server`** -- when `kernel` boots (a `--boot` script or the
///    synthetic `application_controller` + `ensure_all_started(kernel)` path),
///    `kernel_sup`'s `{file_server, start_link, []}` child
///    (`lib/kernel/src/kernel.erl`) registers `file_server_2` and serves the
///    full gen_server protocol -- including `{open, Name, Modes}` ->
///    `file_io_server` Pid, which the native host does NOT yet implement. This
///    is the front door on every kernel-booting run (proven by
///    `crates/dreamvm/tests/file_io_server_probe.rs`).
///
/// 2. **The native `SupervisedFileHost`** -- erly's Rust `FileHost` over the
///    scheduler's NodeSubstrate and resident-operation boundary. Serves the whole-file / stat /
///    dir surface; the streaming `{open, ...}` device is a separate erly-side
///    lane.
///
/// Installing the native host under `file_server_2` while OTP's `file_server`
/// already holds the name would `HostOp::Register` a duplicate (the supervisor
/// pid loses to OTP's already-bound name) AND, worse, give callers a server
/// that hangs on `{open, ...}` -- a regression on a working boot. So this
/// helper is a **no-collide guard**: it resolves `file_server_2` first and only
/// installs the native host when the name is unbound (the bare-VM path: a
/// `dreamvm` run with no kernel boot, e.g. a minimal app or a `--start` of an app
/// that uses `file_server_2` without pulling in `kernel`).
///
/// The clean end state -- the native host as the sole front door, retiring both
/// OTP's `file_server` boot child and the interp's `dispatch_file_bif`
/// intercept together -- is a deliberate, sequenced swap tracked in the Chain A
/// backlog, not this chunk (it would regress the working `prim_file` and
/// `file_io_server` paths if done piecemeal). This guard is the smallest safe
/// wiring that gives a real bare-VM `dreamvm` run a live `file_server_2`.
///
/// # Why this point in boot
///
/// Called after `run_start_apps` (kernel/AC boot is complete) and
/// `run_erl_shim_flags`, so any `kernel_sup` `file_server` registration has
/// already drained into the shared name registry and `ProcessServices` sees
/// it. This runs inside the boot-SIGTERM-watchdog window (before the
/// orderly-drain handoff), which is correct: a SIGTERM here exits immediately,
/// the boot-phase semantics.
///
/// # Root + write surface
///
/// The native host is rooted at `/` and write-enabled (`read_only: false`) so
/// it matches OTP's `file_server`, which is NOT sandboxed and serves writes.
/// `FileRoot` strips a leading `/` and resolves relative to root, so root `/`
/// gives the full-filesystem view a BEAM `file_server_2` provides.
pub(super) fn install_native_file_server_2(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_file_server_2;
    use erly_file_host_core::{FileHostConfig, FileRoot};

    if !native_host_name_is_free(scheduler, "file_server_2") {
        return;
    }

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) = install_file_server_2(
        scheduler,
        FileRoot::new(std::path::PathBuf::from("/")),
        FileHostConfig { read_only: false },
        &runtime,
    ) else {
        tracing::warn!("native file_server_2 host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so the name resolves on the very next caller
    // (run_start_apps' BootExecutor has already returned, so nothing else will
    // pump a slot before the serve loop starts).
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed native file_server_2 host (bare-VM path; \
         supervisor {supervisor_pid:?})"
    );
}

/// Install the group-leader io device (K-C C-2) as an ADDITIVE, non-rerouting
/// presence.
///
/// # Why additive -- the no-reroute contract
///
/// [`install_io_host`] registers `group_leader` discovery-only (the erly `IoHost`
/// doc: it does NOT route any process's I/O; OTP resolves I/O through the
/// per-process `group_leader()` BIF, not this registered name) and renders to a
/// `DiscardSink`, so no process's GL field changes and the device produces no
/// host-fd output. The daemon's existing output paths -- the `io_format` fast
/// path and the `user`/`standard_error` kernel IO tree the logger writes through
/// -- are untouched, so the logger formatter/runtime diffs stay green.
///
/// # Why this point in boot
///
/// Same window as the file/erpc installs: after `run_start_apps`, inside the
/// boot-SIGTERM-watchdog window. Running one scheduler slot drains the
/// `HostOp::Register` so `whereis(group_leader)` resolves the supervisor pid.
pub(super) fn install_native_io_host(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_io_host;

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) = install_io_host(scheduler, &runtime) else {
        tracing::warn!("native io host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so `group_leader` resolves to the supervisor.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed additive io device (group_leader discovery-only, \
         discard sink; supervisor {supervisor_pid:?})"
    );
}

/// Install the `code_server` query host (K-C C-4a) as an ADDITIVE, registered
/// presence.
///
/// # Why ADDITIVE
///
/// The host answers the `get_object_code` / `all_loaded` gen_server protocol
/// from a point-in-time snapshot of DREAM's loaded modules. Dynamic loading
/// and purge operations remain on the existing BIF-side `CodeServer` (ADR 0010)
/// front door -- this host is the gen_server *query* facade.
///
/// No-collide guard: if `code_server` is already registered (e.g. OTP's own
/// `kernel_sup` `code_server` child on a real `.boot` run), the host is skipped
/// silently -- installing under the same name would double-register.
///
/// # Why this point in boot
///
/// Same window as the file/erpc/io installs: after `run_start_apps`, inside the
/// boot-SIGTERM-watchdog window. Running one scheduler slot drains the
/// `HostOp::Register` so `whereis(code_server)` resolves immediately.
pub(super) fn install_native_code_host(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_code_host;

    if !native_host_name_is_free(scheduler, "code_server") {
        return;
    }

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) = install_code_host(scheduler, &runtime) else {
        tracing::warn!("native code host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so `code_server` resolves to the supervisor.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed additive code_server query host (get_object_code / \
         all_loaded; supervisor {supervisor_pid:?})"
    );
}

/// Install the `global_name_server` local-registry host (K-C C-4b) as an
/// ADDITIVE, registered presence.
///
/// # Why ADDITIVE
///
/// The host registers `global_name_server` and answers the local-node OTP
/// registry protocol (`register` / `unregister` / `whereis_name` / `send`).
/// The cluster-wide distributed-lock protocol is not served (the erly core
/// defers it; see `global_host.rs` module doc). Wiring the query hatch gives
/// the host's `where/1` liveness gate an authoritative registered-name read.
///
/// No-collide guard: if `global_name_server` is already registered (e.g. by a
/// real OTP `global` application), skip because installing twice is
/// destabilising.
///
/// # Why this point in boot
///
/// Same window as the other C-4 installs: after `run_start_apps`, before the
/// boot-SIGTERM-watchdog abort. One scheduler slot settles the registration.
pub(super) fn install_native_global_host(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_global_host;

    if !native_host_name_is_free(scheduler, "global_name_server") {
        return;
    }

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) = install_global_host(scheduler, &runtime) else {
        tracing::warn!("native global host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so `global_name_server` resolves to the supervisor.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed additive global_name_server registry host \
         (local-node registry; supervisor {supervisor_pid:?})"
    );
}

/// Install the native `net_kernel` query host before distribution admission.
///
/// Static and dynamic configured distribution call this before boot scripts
/// and applications run. Existing registered services retain ownership;
/// application boot reuses this host rather than starting a second process.
/// One scheduler slot settles the name registration before the listener opens.
pub(super) fn install_native_net_kernel_host(
    scheduler: &mut Scheduler,
    node_name_str: &str,
    longnames: bool,
) {
    use dreamvm_host_runtime::install_net_kernel_host;
    use erly_symbols::Atom;

    // An existing registered service retains the canonical name.
    // Composition does not replace it or install a second query owner.
    if !native_host_name_is_free(scheduler, "net_kernel") {
        return;
    }

    let node_name_atom = match Atom::from_utf8(node_name_str.as_bytes()) {
        Ok(a) => a,
        Err(_) => {
            tracing::warn!(
                "net_kernel host install: node name '{node_name_str}' is not a valid atom; skipped"
            );
            return;
        }
    };

    // OTP default net_ticktime is 60 seconds (net_kernel.erl TICK_TIME constant).
    // DREAM does not (yet) parse the `[kernel, {net_ticktime, T}]` sys.config
    // tuple here; 60 is the correct default for the vast majority of deployments.
    let net_ticktime: u32 = 60;

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) =
        install_net_kernel_host(scheduler, node_name_atom, net_ticktime, longnames, &runtime)
    else {
        tracing::warn!("native net_kernel host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so `net_kernel` resolves to the supervisor.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed net_kernel query host \
         (nodename={node_name_str}, longnames={longnames}; supervisor {supervisor_pid:?})"
    );
}
