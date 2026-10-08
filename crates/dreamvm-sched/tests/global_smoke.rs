//! `global` module multi-node smoke verification (#93).
//!
//! OTP's `global` module is a pure-Erlang gen_server (kernel application,
//! `global_name_server` registered process). These tests verify:
//!
//! - **Part A** -- Structural: `global.beam` loads and lowers to IR without error.
//! - **Part B** -- Runtime: `global:start_link/0` completes on a single node.
//!   Exercises the `init/1` path: `process_flag/2`, `net_kernel:monitor_nodes`,
//!   `erlang:nodes/2`, seven `ets:new` calls, `application:get_env`,
//!   `init:get_argument`, `rand:seed`, and two `spawn_link/1` helper processes.
//! - **Part C** -- API: `global:register_name(foo, self())` + `global:whereis_name(foo)`
//!   round-trip on a single node.  Verifies the full `trans_all_known` locking
//!   path via `gen_server:multi_call`.
//!
//! ## BIF gaps resolved in this commit
//!
//! ### `erlang:spawn_link/1` (Fun) -- was undef
//!
//! `global:init/1` calls `start_the_locker/1` and `start_the_registrar/0`, both
//! of which do `spawn_link(Fun)`.  The preloaded `erlang.erl` implements this as
//! `spawn_link(erlang, apply, [F, []])`, but DREAM's preloaded `erlang` module is
//! intercepted, not loaded from disk, so the 1-arg form was undef.  Fixed by
//! adding `erlang:spawn_link/1` to `PROCESS_BIF_REGISTRY`.
//! OTP source: `erts/preloaded/src/erlang.erl` `spawn_link/1`.
//!
//! ### `erlang:monitor/2,3` with `{Name, Node}` local form -- was badarg
//!
//! `gen_server:multi_call/3,4` (used by `global`'s `trans_all_known` locking
//! path) calls `erlang:monitor(process, {Name, Node}, [{tag, Alias}])` for each
//! target node.  When `Node` is the local node, DREAM previously raised `badarg`
//! for the `{Name, Node}` monitor form unconditionally.  Fixed: local-node
//! `{Name, Node}` monitors now resolve `Name` in the registry and behave like
//! the bare-atom monitor form (immediate noproc DOWN on miss, normal monitor on
//! hit).
//! OTP source: `erts/emulator/beam/bif.c` `monitor_2` -- `{Name, Node}` with
//! `Node == node()` resolves via `erts_whereis_name_to_id`.
//!
//! ### `application:get_env/2` badarg without `ac_tab` -- required pre-seeding
//!
//! `global:init/1` calls `application:get_env(kernel, connect_all)`.
//! `application_controller:get_env/2` does `ets:lookup_element(ac_tab, ...)`;
//! `ac_tab` did not exist in the isolated test harness.  Fixed by adding
//! `Scheduler::init_otp_ac_tab_ets()`, which pre-seeds `ac_tab` with the two
//! kernel env keys `global:init/1` reads, bypassing the `application:set_env`
//! path that requires a live `application_controller` gen_server.
//! OTP source: `kernel/src/application_controller.erl::get_env/2`,
//! `kernel/src/global.erl::init/1` lines 826-855.
//!
//! ## Out-of-scope for single-node
//!
//! - `erlang:monitor_node/3` with `[allow_passive_connect]` -- multi-node only
//!   (`lock_on_known_node_known/2` path).  Backlog entry exists.
//! - `erlang:system_info(creation)` -- only in `inform_connection_loss/2`,
//!   fires on node disconnect with `prevent_overlapping_partitions=true`.
//!   Not a single-node blocker.
//! - `erlang:send_after` HIGH_LEVEL_TRACE -- only when env var
//!   `GLOBAL_HIGH_LEVEL_TRACE=TRUE` is set.
//!
//! ## Chain A prerequisite
//!
//! `global_name_server` is started by the kernel supervisor's `start_distribution`
//! child set (`kernel.erl:254-259`).  Until Chain A (#36 real OTP
//! `application_controller.beam` gen_server boot) is complete, `global` does NOT
//! start automatically at node boot -- tests start it manually to isolate the
//! BIF surface.
//!
//! ## Global module architecture note
//!
//! `global:register_name/{2,3}`, `whereis_name/1`, etc. are pure Erlang
//! functions in `global.erl` that call `gen_server:call(global_name_server, ...)`.
//! There are NO ERTS-level BIFs for these operations.  They auto-load and run
//! through the interpreter unchanged once `global_name_server` is running.
//! The `erly-global*` erly crates are for *external clients* querying a running
//! global registry over dist -- they do not implement global itself.
//!
//! OTP citation: `~/github/erlang/otp/lib/kernel/src/global.erl`.
//! OTP version: 29.0.5, kernel-11.0.1.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_loader::parse_beam;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term as EtfTerm;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn otp_app_ebin(app: &str) -> PathBuf {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .and_then(|otp| otp.app_ebin(app))
        .expect("required OTP application must be installed")
}

/// OTP kernel ebin directory.
fn kernel_ebin() -> PathBuf {
    otp_app_ebin("kernel")
}

/// OTP stdlib ebin directory.
fn stdlib_ebin() -> PathBuf {
    otp_app_ebin("stdlib")
}

fn fixture_bif_table() -> BifTable {
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table
}

/// `erlc` from the pinned OTP installation.
fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

/// Create a unique tmp dir tagged with `tag`.
fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-global-smoke-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

/// Compile `<name>.erl` from `src` into `dir` via `erlc`.
fn compile_erl(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let out = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .output()
        .expect("spawn erlc");
    assert!(
        out.status.success(),
        "erlc failed for {name}:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Drive a scheduler running `<name>:run/0` up to `max_slots` steps.
/// Returns the owned result projected to ETF, or the exact execution error.
fn drive(
    dir: &Path,
    name: &str,
    extra_paths: &[PathBuf],
    max_slots: usize,
) -> Result<EtfTerm, String> {
    let atom_table = AtomTable::default();
    let bif_table = fixture_bif_table();
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse actual OTP spawn wrapper");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower actual OTP spawn wrapper");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate exact OTP spawn wrapper");
    }

    // Pre-seed the logger ETS table so proc_lib:crash_report ->
    // logger:log_allowed -> logger_config:get(ets:whereis(logger), primary)
    // does not badarg in this isolated harness (no logger_server running).
    // Fix for #111: isolated Scheduler helpers must call this explicitly.
    sched.init_otp_logger_ets();

    // Pre-seed the application_controller ETS table (ac_tab) so that
    // application:get_env/2 returns {ok, Val} / undefined rather than
    // raising badarg (ets:lookup_element on a non-existent named table).
    // Also pre-populates {env, kernel, connect_all} and
    // {env, kernel, prevent_overlapping_partitions} to bypass the
    // application:set_env path in global:init/1 (which requires a live
    // application_controller gen_server process).
    // OTP source: application_controller.erl::get_env/2; global.erl::init/1.
    sched.init_otp_ac_tab_ets();

    // Add extra paths first (kernel, stdlib), then smoke dir.
    for p in extra_paths {
        sched.code_path_mut().add_pathz(p.clone());
    }
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    // Load and register the smoke module.
    let beam_path = dir.join(format!("{name}.beam"));
    let bytes =
        std::fs::read(&beam_path).unwrap_or_else(|e| panic!("read {}: {e}", beam_path.display()));
    let repr = parse_beam(&bytes).expect("parse smoke beam");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower smoke beam");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact smoke owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut idle_parks = 0;
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value)
                    .map_err(|error| format!("owned result projection: {error:?}"));
            }
            RunResult::Exception(pid, err) if pid == entry => {
                return Err(match err {
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                        let (class, _, reason, stack) = exception.into_parts();
                        let stack = format!("{:?}", dreamvm_etf::owned_to_etf(stack));
                        format!(
                            "{class:?}: {:?}; stack={}",
                            dreamvm_etf::owned_to_etf(reason),
                            stack.chars().take(1200).collect::<String>()
                        )
                    }
                    other => format!("{other:?}"),
                });
            }
            RunResult::Exception(pid, error) => {
                let detail = match error {
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                        let (class, _, reason, stack) = exception.into_parts();
                        format!(
                            "{class:?}: {:?}; stack={:?}",
                            dreamvm_etf::owned_to_etf(reason),
                            dreamvm_etf::owned_to_etf(stack)
                        )
                    }
                    other => format!("{other:?}"),
                };
                return Err(format!("peer {pid:?} raised: {detail}"));
            }
            RunResult::NodeTerminated(reason) => {
                return Err(format!(
                    "node terminated: {:?}",
                    dreamvm_etf::owned_to_etf(reason)
                ));
            }
            RunResult::HaltRequested(status) => {
                return Err(format!("node requested halt: {status}"));
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                if idle_parks > 500 {
                    return Err(format!(
                        "scheduler stayed idle for five seconds; {}",
                        sched.render_process_snapshot()
                    ));
                }
            }
            _ => idle_parks = 0,
        }
    }
    Err(format!("did not finish within {max_slots} slots"))
}

// ---------------------------------------------------------------------------
// Part A: structural -- global.beam loads and lowers to IR
// ---------------------------------------------------------------------------

/// `global.beam` from OTP 29.0.5 kernel ebin must parse and lower to IR
/// without error.  If this fails, there is a loader or IR-lowering bug,
/// not just a missing BIF.
///
/// OTP source: `lib/kernel/src/global.erl` (kernel-11.0.1).
#[test]
fn global_beam_loads_and_lowers_to_ir() {
    let global_beam = kernel_ebin().join("global.beam");
    if !global_beam.is_file() {
        eprintln!(
            "SKIP: OTP 29.0.5 kernel ebin not found at {}",
            global_beam.display()
        );
        return;
    }

    let bytes = std::fs::read(&global_beam).unwrap_or_else(|e| panic!("read global.beam: {e}"));
    let repr = parse_beam(&bytes).expect("global.beam must parse");

    let bif_table = fixture_bif_table();

    let result = lower(&repr, &bif_table);
    assert!(
        result.is_ok(),
        "global.beam must lower to IR without error; got: {:?}",
        result.err()
    );
}

// ---------------------------------------------------------------------------
// Part B: runtime -- global:start_link/0 succeeds on a single node
// ---------------------------------------------------------------------------

/// `global:start_link/0` on a single node.
///
/// Tests that `global.beam` starts as a gen_server without the kernel
/// supervisor (manually started).  The `init/1` path exercises:
///   - `process_flag/2` (async_dist, trap_exit)
///   - `net_kernel:monitor_nodes/2` -> `process_flag({monitor_nodes, MapOpts}, Flag)`
///   - `erlang:nodes/2` with map opts
///   - seven `ets:new/2` calls (global_locks, global_names, global_names_ext,
///     global_pid_names, global_pid_ids, global_lost_connections,
///     global_node_resources)
///   - `application:get_env/2` (satisfied by `ac_tab` pre-seed)
///   - `rand:seed/2` (stdlib ebin on code path)
///   - `rand:uniform/1`
///   - `erlang:put/2` (process dictionary)
///   - two `erlang:spawn_link/1` calls (the_locker, the_registrar helpers)
///
/// When start_link returns `{ok, Pid}`, the result is verified.
///
/// OTP source: `global.erl::init/1` (lines 773-870).
#[test]
fn global_start_link_single_node() {
    let erlc = match erlc_path() {
        Some(e) => e,
        None => {
            eprintln!("SKIP: erlc not found at OTP 29.0.5 path");
            return;
        }
    };
    let dir = unique_tmpdir("start_link");

    // Fixture: start global and verify it returns {ok, Pid}.
    compile_erl(
        &erlc,
        &dir,
        "global_start_link_probe",
        "-module(global_start_link_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             case global:start_link() of\n\
                 {ok, _Pid} -> ok;\n\
                 {error, {already_started, _}} -> ok;\n\
                 Other -> error({unexpected, Other})\n\
             end.\n",
    );

    let paths = vec![kernel_ebin(), stdlib_ebin()];
    match drive(&dir, "global_start_link_probe", &paths, 50_000) {
        Ok(v) => match &v {
            EtfTerm::Atom(a) if a.as_str() == "ok" => {}
            other => panic!("global:start_link expected `ok`, got {other:?}"),
        },
        Err(e) => panic!("global:start_link raised: {e}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part C: API round-trip -- register_name + whereis_name
// ---------------------------------------------------------------------------

/// `global:register_name(myproc, self())` followed by `global:whereis_name(myproc)`
/// on a single node.
///
/// Verifies the full `trans_all_known` locking path:
/// - `gen_server:multi_call([node()], global_name_server, {set_lock, Id})` acquires
///   a global lock via `erlang:monitor(process, {global_name_server, node()}, [{tag, Alias}])`.
/// - The `{Name, Node}` monitor form now resolves locally (fixed in this commit).
/// - `gen_server:multi_call` delivers the reply via the alias-based protocol.
/// - The second node sees the first's PID via `global:whereis_name/1`.
///
/// OTP source: `global.erl::register_name/2,3`, `trans_all_known/1`,
/// `set_lock_on_nodes/2` (lines 452-466, 1728-1760, 1765-1780).
#[test]
fn global_register_and_whereis_single_node() {
    let erlc = match erlc_path() {
        Some(e) => e,
        None => {
            eprintln!("SKIP: erlc not found at OTP 29.0.5 path");
            return;
        }
    };
    let dir = unique_tmpdir("register");

    // Start global, register self(), look it up, verify.
    compile_erl(
        &erlc,
        &dir,
        "global_register_probe",
        "-module(global_register_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             {ok, _} = global:start_link(),\n\
             yes = global:register_name(test_name, self()),\n\
             Pid = global:whereis_name(test_name),\n\
             true = is_pid(Pid),\n\
             ok = global:unregister_name(test_name),\n\
             undefined = global:whereis_name(test_name),\n\
             ok.\n",
    );

    let paths = vec![kernel_ebin(), stdlib_ebin()];
    match drive(&dir, "global_register_probe", &paths, 100_000) {
        Ok(v) => match &v {
            EtfTerm::Atom(a) if a.as_str() == "ok" => {}
            other => panic!("global register probe expected `ok`, got {other:?}"),
        },
        Err(e) => panic!("global register probe raised: {e}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
