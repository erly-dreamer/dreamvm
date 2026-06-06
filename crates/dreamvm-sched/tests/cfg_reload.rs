//! Task #96: `application:config_change/3` live config reload.
//!
//! Tests the OTP config-reload sequence as called by `release_handler`:
//!   1. `application_controller:prep_config_change/0` -- snapshot env.
//!   2. Mutate env (simulates `change_application_data`).
//!   3. `application_controller:config_change(EnvBefore)` -- diff and return `ok`.
//!
//! Uses the committed `cfg_reload_driver.beam` fixture (a library app with env
//! `[{greeting, hello}, {port, 8080}]`; no `mod` key).
//!
//! The fixture:
//!   1. Loads + starts `cfg_reload_lib` (library app, no callback module).
//!   2. Calls `prep_config_change/0` -- verifies the snapshot includes the app.
//!   3. Sets `greeting := world` via `application:set_env/3`.
//!   4. Calls `config_change(EnvBefore)` -- must return `ok`.
//!   5. Asserts `get_env(greeting)` == `world`.
//!   6. Stops the app.
//!
//! Skipped (not failed) when OTP 29.0.1 is not installed (the `application.beam`
//! auto-load needs the OTP ebin path).
//!
//! OTP source citations:
//!   `application_controller.erl:893` (`prep_config_change`),
//!   `application_controller.erl:898` (`config_change/1`),
//!   `application_controller.erl:1797` (`do_config_change`),
//!   `application_controller.erl:1860` (`do_config_diff`),
//!   `release_handler.erl:1166` (canonical caller sequence).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_loader::parse_beam;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// OTP 29.0.1 `kernel` ebin directory.
fn kernel_ebin() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME must be set");
    PathBuf::from(home).join(".local/share/mise/installs/erlang/29.0.1/lib/kernel-11.0.1/ebin")
}

/// OTP 29.0.1 `stdlib` ebin directory.
fn stdlib_ebin() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME must be set");
    PathBuf::from(home).join(".local/share/mise/installs/erlang/29.0.1/lib/stdlib-8.0/ebin")
}

/// Build and run the `cfg_reload_driver:run/0` fixture against a scheduler
/// that has the OTP ebin dirs on its code path (so `application.beam` and
/// friends auto-load).
///
/// Returns `pass` when every step succeeds or a `{fail, Step, Got}` tuple when
/// any step fails.
fn run_cfg_reload_driver() -> Term {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut sched = Scheduler::new(atom_table, bif_table);

    sched.code_path_mut().add_pathz(kernel_ebin());
    sched.code_path_mut().add_pathz(stdlib_ebin());

    // Load and register both committed fixtures.
    // cfg_reload_cb is the application callback (start/2, stop/1; no config_change/3).
    let cb_bytes = dreamvm_test_fixtures::fixture_bytes("cfg_reload_cb");
    let cb_repr = parse_beam(cb_bytes).expect("cfg_reload_cb.beam must parse");
    let cb_module: DreamModule = lower(
        &cb_repr,
        &TableLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("cfg_reload_cb.beam must lower");
    sched.register_module(Arc::new(cb_module));

    let bytes = dreamvm_test_fixtures::fixture_bytes("cfg_reload_driver");
    let repr = parse_beam(bytes).expect("cfg_reload_driver.beam must parse");
    let module: DreamModule = lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new())
        .expect("cfg_reload_driver.beam must lower");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return value;
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("cfg_reload_driver raised: {err:?}");
            }
            RunResult::Drained => panic!("run queue drained before cfg_reload_driver exited"),
            RunResult::NodeTerminated(reason) => {
                panic!("node terminated: {reason:?}")
            }
            _ => {}
        }
    }
    panic!("cfg_reload_driver did not finish within 200_000 scheduler slots");
}

/// Live config reload sequence through the Rust-AC intercept.
///
/// Exercises `prep_config_change/0`, `config_change/1`, and the env-diff
/// logic without Chain A (real OTP `application_controller.beam` gen_server).
///
/// Skip when OTP 29.0.1 ebin is not installed (the `application.beam`
/// auto-load path is not available).
///
/// Chain A #36 keystone (items 2/3/4) retired the Rust-AC intercept this
/// test was built on; the driver now hits `noproc` on
/// `gen_server:call(application_controller, ...)` because the placeholder
/// pid is no longer registered. Re-enable once the test is rebuilt on top
/// of a real-AC boot (prepend `kernelProcess(application_controller, start,
/// [PackedKernel])` like the phase3/4/5/6.3 probes do).
#[test]
#[ignore = "Chain A #36 keystone: rebuild on top of real-AC boot, see test docstring"]
fn cfg_reload_driver_returns_pass() {
    if !Path::new(&kernel_ebin()).is_dir() {
        eprintln!(
            "SKIP cfg_reload_driver_returns_pass: OTP 29.0.1 kernel ebin not found at {}",
            kernel_ebin().display()
        );
        return;
    }

    let result = run_cfg_reload_driver();

    assert!(
        matches!(&result.0, Repr::Atom(a) if a.atom().as_str() == "pass"),
        "cfg_reload_driver:run/0 must return `pass`, got: {result:?}"
    );
}
