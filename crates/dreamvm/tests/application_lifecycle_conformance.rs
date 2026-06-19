//! Differential conformance for the OTP `application` controller's full
//! start/stop lifecycle, dependency ordering, and `.app`-key introspection
//! (ADR 0008).
//!
//! ## What this verifies (and why the existing oracle is not enough)
//!
//! `application_oracle_conformance.rs` drives the *deterministic, state-
//! independent* slice of `application:` -- the absent-app env reads and
//! self-contained `set_env` round-trips -- against the real OTP AC. It never
//! loads or starts a real application, so the load-bearing release surface
//! (`start/1`, `stop/1`, `ensure_all_started/1` dependency ordering,
//! `get_key/2` on a *loaded* app, the `{already_started,_}` /
//! `{not_started,Dep}` error shapes, `get_application/1` of a running app's
//! registered pid) is untested.
//!
//! This test closes that gap. It compiles a two-application dependency
//! fixture at test time -- `probe_a` depends on `probe_b`, each with an
//! `application` callback module and a `supervisor` top process -- writes the
//! `.app` resource files, puts them on the code path, and drives the full
//! lifecycle through DREAM's *real* OTP `application_controller.beam` +
//! `application_master.beam` + `supervisor.beam` (no mocks: the start/stop
//! chain runs as real bytecode -- spawn_stopper -> application_master:stop ->
//! exit(Child, shutdown) -> link-death propagation -> gen_server:reply).
//!
//! ## The expected values ARE the OTP oracle
//!
//! Every pattern match in the probe below is a value captured from OTP 29.0.1
//! (the `mise.toml` pin) by running the identical `application:` call sequence
//! under `erl -noshell` against the same fixture. They are reproduced inline
//! as the probe's match patterns so a divergence surfaces as a `badmatch` the
//! scheduler reports as an exception, localised to the failing call. The OTP
//! transcript that authored them (verbatim, for review):
//!
//! ```text
//! get_key(probe_a, vsn)            => {ok,"0.1.0"}
//! get_key(probe_a, applications)   => {ok,[probe_b]}
//! get_key(probe_a, mod)            => {ok,{probe_a_app,[]}}
//! get_key(probe_a, description)    => {ok,"Probe A"}
//! get_key(probe_a, modules)        => {ok,[probe_a_app,probe_a_sup]}
//! get_key(probe_a, registered)     => {ok,[probe_a_sup]}
//! get_key(probe_a, env)            => {ok,[{a_key,a_val}]}
//! start(probe_a)  [dep down]       => {error,{not_started,probe_b}}
//! ensure_all_started(probe_a)      => {ok,[probe_b,probe_a]}   %% DEP ORDER
//! start(probe_a)  [up]             => {error,{already_started,probe_a}}
//! ensure_all_started(probe_a) [up] => {ok,[]}
//! get_application(probe_a_sup pid) => {ok,probe_a}
//! get_application(probe_b_sup pid) => {ok,probe_b}
//! start(probe_b)  [up]             => {error,{already_started,probe_b}}
//! get_env(probe_a, a_key)          => {ok,a_val}
//! get_env(probe_b, b_key)          => {ok,b_val}
//! stop(probe_a)                    => ok
//! stop(probe_a)   [already down]   => {error,{not_started,probe_a}}
//! get_application(probe_a_sup pid) => undefined   %% sup unregistered on stop
//! stop(probe_b)                    => ok
//! ensure_started(probe_b)          => ok
//! ensure_started(probe_b) [up]     => ok
//! stop(probe_b)                    => ok
//! start(probe_b, temporary)        => ok
//! which_applications() keyfind b   => {probe_b,"Probe B","1.2.3"}
//! stop(probe_b)                    => ok
//! unload(probe_b)                  => ok
//! unload(probe_b) [already gone]   => {error,{not_loaded,probe_b}}
//! get_all_key(probe_b) [unloaded]  => undefined
//! ```
//!
//! ## OTP source
//!
//! - `kernel/src/application.erl`: the pure-BEAM stubs (`start/1`, `stop/1`,
//!   `ensure_all_started/1,2`, `ensure_started/1`, `get_key/2`,
//!   `get_application/1`) delegating to `application_controller`.
//! - `kernel/src/application_controller.erl`: `handle_call({start_application,
//!   _})` (the `{not_started,Dep}` / `{already_started,_}` shapes),
//!   `do_start`/`start_appl` (dependency walk), `handle_call({stop_application,
//!   _})` + `spawn_stopper`/`stop_appl` (the master-driven teardown).
//! - `kernel/src/application_master.erl`: `stop/1`, `terminate/2`,
//!   `terminate_child_i/2` (the `exit(Child, shutdown)` + wait-for-EXIT loop).
//!
//! ## Skipped when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP; a developer without it sees a
//! skip notice and the test exits cleanly.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Boot harness (mirrors application_oracle_conformance.rs + phase5_phoenix_boot.rs).
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile_erl(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation failed for {name}");
}

fn drive_entry(sched: &mut Scheduler, entry: &erly_symbols::Pid, max_slots: usize) -> Term {
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return value,
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("probe process raised an exception: {exc:?}")
            }
            RunResult::Drained => panic!("scheduler drained without probe process exiting"),
            _ => {}
        }
    }
    panic!("probe process did not reach a terminal state in {max_slots} slots")
}

// ---------------------------------------------------------------------------
// Fixture: a two-application dependency tree (probe_a -> probe_b).
//
// Neither app lists kernel/stdlib in `applications`: the in-process AC harness
// boots the AC + logger preamble but NOT a full kernel/stdlib application, so a
// kernel dep would trip the dependency walk on an unstarted kernel. Dropping
// kernel/stdlib keeps the dependency walk inside the probe's own apps while
// still exercising the identical `application_controller` code path (the walk,
// the master-driven start/stop, the error shapes). The OTP oracle was captured
// against this same kernel/stdlib-free fixture, so the comparison is apples-to-
// apples.
// ---------------------------------------------------------------------------

const PROBE_A_APP_ERL: &str = r#"-module(probe_a_app).
-behaviour(application).
-export([start/2, stop/1]).
start(_Type, _Args) -> probe_a_sup:start_link().
stop(_State) -> ok.
"#;

const PROBE_A_SUP_ERL: &str = r#"-module(probe_a_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).
start_link() -> supervisor:start_link({local, probe_a_sup}, ?MODULE, []).
init([]) -> {ok, {{one_for_one, 1, 5}, []}}.
"#;

const PROBE_B_APP_ERL: &str = r#"-module(probe_b_app).
-behaviour(application).
-export([start/2, stop/1]).
start(_Type, _Args) -> probe_b_sup:start_link().
stop(_State) -> ok.
"#;

const PROBE_B_SUP_ERL: &str = r#"-module(probe_b_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).
start_link() -> supervisor:start_link({local, probe_b_sup}, ?MODULE, []).
init([]) -> {ok, {{one_for_one, 1, 5}, []}}.
"#;

const PROBE_A_DOT_APP: &str = r#"{application, probe_a,
 [{description, "Probe A"},
  {vsn, "0.1.0"},
  {modules, [probe_a_app, probe_a_sup]},
  {registered, [probe_a_sup]},
  {applications, [probe_b]},
  {mod, {probe_a_app, []}},
  {env, [{a_key, a_val}]}]}.
"#;

const PROBE_B_DOT_APP: &str = r#"{application, probe_b,
 [{description, "Probe B"},
  {vsn, "1.2.3"},
  {modules, [probe_b_app, probe_b_sup]},
  {registered, [probe_b_sup]},
  {applications, []},
  {mod, {probe_b_app, []}},
  {env, [{b_key, b_val}]}]}.
"#;

/// The lifecycle probe. Every pattern match is an OTP 29.0.1-captured value
/// (see the module docstring's transcript); a divergence is a `badmatch`. The
/// bindings are disjoint per line so a single failure localises the call.
const PROBE_SRC: &str = r#"-module(app_lifecycle_probe).
-export([run/0]).
run() ->
    %% load (no start yet)
    ok = application:load(probe_b),
    ok = application:load(probe_a),
    %% get_key/2 on a LOADED app -- every .app key
    {ok, "0.1.0"} = application:get_key(probe_a, vsn),
    {ok, [probe_b]} = application:get_key(probe_a, applications),
    {ok, {probe_a_app, []}} = application:get_key(probe_a, mod),
    {ok, "Probe A"} = application:get_key(probe_a, description),
    {ok, [probe_a_app, probe_a_sup]} = application:get_key(probe_a, modules),
    {ok, [probe_a_sup]} = application:get_key(probe_a, registered),
    {ok, [{a_key, a_val}]} = application:get_key(probe_a, env),
    %% start/1 with the dependency down -> {not_started, Dep}
    {error, {not_started, probe_b}} = application:start(probe_a),
    %% ensure_all_started/1 -> {ok, Started} IN DEPENDENCY ORDER (b before a)
    {ok, [probe_b, probe_a]} = application:ensure_all_started(probe_a),
    %% start/1 of a running app -> {already_started, App}
    {error, {already_started, probe_a}} = application:start(probe_a),
    %% ensure_all_started/1 of an already-up tree -> {ok, []}
    {ok, []} = application:ensure_all_started(probe_a),
    %% get_application/1 of a running app's registered top supervisor pid
    {ok, probe_a} = application:get_application(whereis(probe_a_sup)),
    {ok, probe_b} = application:get_application(whereis(probe_b_sup)),
    %% start/1 of the running dependency -> {already_started, App}
    {error, {already_started, probe_b}} = application:start(probe_b),
    %% env reads on running apps
    {ok, a_val} = application:get_env(probe_a, a_key),
    {ok, b_val} = application:get_env(probe_b, b_key),
    %% stop/1 -> ok, and the top supervisor is unregistered
    ok = application:stop(probe_a),
    {error, {not_started, probe_a}} = application:stop(probe_a),
    undefined = application:get_application(whereis(probe_a_sup)),
    ok = application:stop(probe_b),
    %% ensure_started/1 (start-or-already-running, both -> ok)
    ok = application:ensure_started(probe_b),
    ok = application:ensure_started(probe_b),
    ok = application:stop(probe_b),
    %% start/2 with an explicit restart type
    ok = application:start(probe_b, temporary),
    true = lists:keymember(probe_b, 1, application:loaded_applications()),
    true = lists:keymember(probe_b, 1, application:which_applications()),
    {probe_b, "Probe B", "1.2.3"} = lists:keyfind(probe_b, 1, application:which_applications()),
    ok = application:stop(probe_b),
    %% unload/1 -> ok, then the app is no longer loaded; a second unload errors
    ok = application:unload(probe_b),
    false = lists:keymember(probe_b, 1, application:loaded_applications()),
    {error, {not_loaded, probe_b}} = application:unload(probe_b),
    undefined = application:get_all_key(probe_b),
    %% probe_a is still loaded (never unloaded) -- leave the AC tidy
    ok = application:unload(probe_a),
    pass.
"#;

// ---------------------------------------------------------------------------
// Fixture 2: an application whose `mod` start callback returns {error, _}.
// Exercises the error-propagation shapes through start/1 and
// ensure_all_started/1 (the nested {Error, {M,F,A}} tuple OTP wraps).
// ---------------------------------------------------------------------------

const BAD_APP_ERL: &str = r#"-module(bad_app).
-behaviour(application).
-export([start/2, stop/1]).
start(_Type, _Args) -> {error, deliberate_failure}.
stop(_State) -> ok.
"#;

const BAD_DOT_APP: &str = r#"{application, bad,
 [{description, "Bad"},
  {vsn, "0.1.0"},
  {modules, [bad_app]},
  {registered, []},
  {applications, []},
  {mod, {bad_app, []}},
  {env, []}]}.
"#;

/// Error-propagation probe. OTP 29.0.1 transcript (the match patterns):
///
/// ```text
/// load(bad)                 => ok
/// start(bad)                => {error,{deliberate_failure,{bad_app,start,[normal,[]]}}}
/// ensure_all_started(bad)   => {error,{bad,{deliberate_failure,{bad_app,start,[normal,[]]}}}}
/// which_applications keymem => false   %% never marked running
/// ```
const BAD_PROBE_SRC: &str = r#"-module(bad_lifecycle_probe).
-export([run/0]).
run() ->
    ok = application:load(bad),
    {error, {deliberate_failure, {bad_app, start, [normal, []]}}} =
        application:start(bad),
    {error, {bad, {deliberate_failure, {bad_app, start, [normal, []]}}}} =
        application:ensure_all_started(bad),
    false = lists:keymember(bad, 1, application:which_applications()),
    ok = application:unload(bad),
    pass.
"#;

// ---------------------------------------------------------------------------
// Shared boot: stand up the AC + logger preamble on a scheduler with the
// given extra ebin dirs on the code path.
// ---------------------------------------------------------------------------

fn boot_ac_with(otp_root: &Path, extra_ebins: &[PathBuf]) -> Scheduler {
    let ebins = collect_otp_ebin_dirs(otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    for ebin in extra_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
        name: atom("application_controller"),
        module: atom("application_controller"),
        function: atom("start"),
        args: vec![packed_kernel],
    })];
    instructions.extend(dreamvm_logging::make_logger_preamble(true));
    let boot_script = BootScript {
        name: "application_lifecycle_conformance_boot".into(),
        version: "1.0".into(),
        instructions,
    };

    BootExecutor::new(&mut sched)
        .run(&boot_script)
        .expect("application_lifecycle_conformance: AC boot failed");
    sched
}

/// Compile a probe module, load it onto the booted scheduler, spawn `run/0`,
/// drive it to a terminal state, and assert it returned the atom `pass`.
fn run_probe(sched: &mut Scheduler, erlc: &Path, module_name: &str, src: &str) {
    let probe_dir = unique_tmpdir("app-lifecycle-probe");
    compile_erl(erlc, &probe_dir, module_name, src);

    sched.code_path_mut().add_pathz(probe_dir.clone());
    let beam_bytes =
        std::fs::read(probe_dir.join(format!("{module_name}.beam"))).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower probe .beam");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern atom `run`");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_entry(sched, &entry, 2_000_000);
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!(
            "{module_name}:run/0 expected atom `pass`; got: {other:?}\n\
             A custom-application lifecycle call diverged from OTP 29.0.1 \
             (see the probe's docstring transcript)."
        ),
    }
    let _ = std::fs::remove_dir_all(&probe_dir);
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// Drive the full custom-application lifecycle against DREAM's real OTP
/// application controller and assert every result matches the OTP 29.0.1
/// oracle baked into the probe's pattern matches.
#[test]
fn application_lifecycle_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "SKIP application_lifecycle_conformance: mise OTP 29.0.1 not installed; \
             run `mise install` to provision the pinned OTP toolchain"
        );
        return;
    };
    let erlc = otp_root.join("bin/erlc");
    if !erlc.is_file() {
        eprintln!(
            "SKIP application_lifecycle_conformance: erlc not found at {}",
            erlc.display()
        );
        return;
    }

    // Compile the fixture (callback + supervisor modules) and write the .app
    // resource files into a fresh app ebin dir.
    let app_dir = unique_tmpdir("app-lifecycle-ebin");
    compile_erl(&erlc, &app_dir, "probe_a_app", PROBE_A_APP_ERL);
    compile_erl(&erlc, &app_dir, "probe_a_sup", PROBE_A_SUP_ERL);
    compile_erl(&erlc, &app_dir, "probe_b_app", PROBE_B_APP_ERL);
    compile_erl(&erlc, &app_dir, "probe_b_sup", PROBE_B_SUP_ERL);
    std::fs::write(app_dir.join("probe_a.app"), PROBE_A_DOT_APP).expect("write probe_a.app");
    std::fs::write(app_dir.join("probe_b.app"), PROBE_B_DOT_APP).expect("write probe_b.app");

    // Boot the AC + logger preamble. The preamble initialises logger's
    // `$primary_config$` table so the AC's `info_exited` log call on stop does
    // not crash the spawned stopper process (without it the stop teardown chain
    // wedges -- the stopper dies before casting {application_stopped} back to
    // the AC).
    let mut sched = boot_ac_with(&otp_root, std::slice::from_ref(&app_dir));
    run_probe(&mut sched, &erlc, "app_lifecycle_probe", PROBE_SRC);

    let _ = std::fs::remove_dir_all(&app_dir);
}

/// Drive the `mod`-start-returns-`{error,_}` propagation path and assert the
/// nested error-tuple shapes from `start/1` + `ensure_all_started/1` match OTP
/// 29.0.1 (the load-bearing release error surface).
#[test]
fn application_start_error_propagation_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "SKIP application_lifecycle_conformance: mise OTP 29.0.1 not installed; \
             run `mise install` to provision the pinned OTP toolchain"
        );
        return;
    };
    let erlc = otp_root.join("bin/erlc");
    if !erlc.is_file() {
        eprintln!(
            "SKIP application_lifecycle_conformance: erlc not found at {}",
            erlc.display()
        );
        return;
    }

    let app_dir = unique_tmpdir("app-bad-ebin");
    compile_erl(&erlc, &app_dir, "bad_app", BAD_APP_ERL);
    std::fs::write(app_dir.join("bad.app"), BAD_DOT_APP).expect("write bad.app");

    let mut sched = boot_ac_with(&otp_root, std::slice::from_ref(&app_dir));
    run_probe(&mut sched, &erlc, "bad_lifecycle_probe", BAD_PROBE_SRC);

    let _ = std::fs::remove_dir_all(&app_dir);
}
