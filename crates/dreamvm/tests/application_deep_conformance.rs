//! Differential conformance for the *deep* OTP `application` lifecycle surface
//! beyond basic start/stop (ADR 0008).
//!
//! ## What this verifies (and why `application_lifecycle_conformance.rs` is not enough)
//!
//! `application_lifecycle_conformance.rs` covers load/start/stop,
//! `ensure_all_started/1` dependency ordering, `get_key/2`, the
//! `{already_started,_}` / `{not_started,Dep}` shapes, and `get_application/1`
//! of a running pid. It does NOT exercise the release-feature surface that
//! production OTP applications lean on:
//!
//!   - **`start_phases`**: an app with `{start_phases, [{Phase, Args}]}` +
//!     `{mod, _}` has `Mod:start_phase(Phase, Type, Args)` called once per phase,
//!     in declared order, after `Mod:start/2`. The phase sequence is the contract.
//!   - **`included_applications`**: `load/1` of an includer auto-loads the
//!     included app, `get_key(Incl, included_applications)` projects the list,
//!     and the included app is NOT independently started by the includer's
//!     `application:start` (no `start/2`, not in `which_applications`).
//!   - **the start-mode crash matrix**: `temporary`/`transient`/`permanent`
//!     decide whether the *node* terminates when an app's top process exits,
//!     keyed on `normal` vs abnormal. This is the load-bearing release semantic.
//!   - **`prep_stop/1`**: invoked before `stop/1` on `application:stop`, its
//!     return value threaded into `stop/1`.
//!   - **env precedence + bulk `set_env/1`**: `.app`-file `env` is the floor;
//!     `set_env/3` and the OTP-21.3+ bulk `set_env/1` override it; `unset_env/2`
//!     removes; `get_all_env/1` reflects the merged view.
//!
//! Every probe runs against DREAM's *real* OTP `application_controller.beam` +
//! `application_master.beam` (booted on a live scheduler, ADR 0012) -- no mocks.
//! Each probe records the observable sequence (callback order, phase args, the
//! node-down decision) and pattern-matches it against a value captured from
//! OTP 29.0.1 (the `mise.toml` pin) by running the identical fixture under
//! `erl -noshell`. A divergence surfaces as a `badmatch` localised to the call.
//!
//! ## OTP transcripts (the captured oracle values, verbatim, for review)
//!
//! ```text
//! %% start_phases (sp2 fixture)
//! start(sp2) callback+phase sequence =>
//!   [{start,normal},{phase,init,normal,[a]},{phase,go,normal,[b]},{phase,fin,normal,[]}]
//!
//! %% included_applications (inc/child fixture)
//! load(inc)                                  => ok  (also auto-loads child)
//! loaded_applications keymember child        => true
//! get_key(inc, included_applications)        => {ok,[child]}
//! get_key(child, included_applications)      => {ok,[]}
//! start(inc) then which_applications has child => false
//! get_application(whereis(child_sup))        => undefined (child_sup never started)
//! start(child) standalone                    => ok (child:start/2 runs)
//!
//! %% prep_stop + env precedence + bulk set_env (env fixture)
//! get_env(env,k1) after load                 => {ok,from_app}
//! set_env(env,k1,from_set); get_env(env,k1)  => {ok,from_set}
//! get_env(env, nope, dflt)                   => dflt
//! get_all_env(env) (sorted)                  => [{k1,from_set},{k2,app_only}]
//! set_env([{env,[{k3,bulk3},{k4,bulk4}]}]); get_env(env,k3) => {ok,bulk3}
//! unset_env(env,k4); get_env(env,k4)         => undefined
//! stop(env) prep_stop/stop callback order    => [{prep_stop,my_state},{stop,prepped}]
//!
//! %% crash matrix (node-down decision by start-type x exit reason)
//! {temporary, normal}   => node survives
//! {temporary, abnormal} => node survives
//! {transient, normal}   => node survives
//! {transient, abnormal} => node DOWN
//! {permanent, normal}   => node DOWN
//! {permanent, abnormal} => node DOWN
//! ```
//!
//! ## OTP source
//!
//! - `kernel/src/application_master.erl`: `start_it`/`start_supervisor`,
//!   `start_type/1`, the `start_phases` walk (`start_the_app` ->
//!   `do_start_phases`), `prep_stop/2` + `terminate/2`.
//! - `kernel/src/application_controller.erl`: `load/2` (the included-app
//!   auto-load), `get_key/2` (`included_applications`), `handle_info({'EXIT',
//!   ...})` (the start-type node-down decision, line ~1246).
//!
//! ## Skipped when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP; a developer without it sees a skip
//! notice and the test exits cleanly.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{
    BootExecutor, EntryPoint, InterpError, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Boot harness (mirrors application_lifecycle_conformance.rs).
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

/// Drive `entry` to a terminal state using the scheduler's own timer-aware
/// `run_entry` driver (so `timer:sleep` / `receive ... after` park correctly).
/// Returns `(value, node_terminated)`.
///
/// A start-type node-down verdict is surfaced by `run_entry` as an *exit*-class
/// exception (`RunResult::NodeTerminated` -> `Err(Exception::exit(Reason))`).
/// The reason term differs by path: the native AC shim yields the OTP
/// `{application_terminated, App, Reason}` tuple, while the real OTP
/// `application_controller.beam` stops with a flattened-string reason. Both are
/// exit-class, so the *class* is the robust node-down signal here -- the probes
/// that use this driver contain no pattern matches that could raise an
/// exit-class exception of their own, so any exit-class exception is node-down.
/// A non-exit (error/throw) exception is a genuine probe failure.
fn drive_entry_node_aware(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> (Term, bool) {
    match sched.run_entry(entry) {
        Ok(value) => (value, false),
        Err(InterpError::Exception(exc)) => {
            if exc.class.as_str() == "exit" {
                (Term::nil(), true)
            } else {
                panic!("probe process raised an exception: {exc:?}")
            }
        }
        Err(other) => panic!("scheduler driver error: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Shared boot: stand up the AC + logger preamble on a scheduler with the given
// extra ebin dirs on the code path.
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
        name: "application_deep_conformance_boot".into(),
        version: "1.0".into(),
        instructions,
    };

    BootExecutor::new(&mut sched)
        .run(&boot_script)
        .expect("application_deep_conformance: AC boot failed");
    sched
}

/// Compile a probe module, load it onto the booted scheduler, spawn `run/0`,
/// drive it to a terminal state, and return `(value, node_terminated)`.
fn run_probe_module(
    sched: &mut Scheduler,
    erlc: &Path,
    module_name: &str,
    src: &str,
) -> (Term, bool) {
    let probe_dir = unique_tmpdir("app-deep-probe");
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

    let out = drive_entry_node_aware(sched, &entry);
    let _ = std::fs::remove_dir_all(&probe_dir);
    out
}

/// Assert a probe returned the atom `pass` (the in-probe pattern matches all
/// held), and that the node did NOT terminate.
fn assert_pass(sched: &mut Scheduler, erlc: &Path, module_name: &str, src: &str) {
    let (value, node_down) = run_probe_module(sched, erlc, module_name, src);
    assert!(
        !node_down,
        "{module_name}:run/0 unexpectedly took the node down"
    );
    match value.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!(
            "{module_name}:run/0 expected atom `pass`; got: {other:?}\n\
             A deep application-lifecycle call diverged from OTP 29.0.1 \
             (see the probe's docstring transcript)."
        ),
    }
}

fn skip_unless_otp() -> Option<(PathBuf, PathBuf)> {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "SKIP application_deep_conformance: mise OTP 29.0.1 not installed; \
             run `mise install` to provision the pinned OTP toolchain"
        );
        return None;
    };
    let erlc = otp_root.join("bin/erlc");
    if !erlc.is_file() {
        eprintln!(
            "SKIP application_deep_conformance: erlc not found at {}",
            erlc.display()
        );
        return None;
    }
    Some((otp_root, erlc))
}

// ===========================================================================
// Fixture 1: start_phases.
// ===========================================================================

const SP_APP_ERL: &str = r#"-module(sp_app).
-behaviour(application).
-export([start/2, stop/1, start_phase/3]).
start(Type, _Args) ->
    ets:insert(sp_trace, {erlang:unique_integer([monotonic]), {start, Type}}),
    sp_sup:start_link().
start_phase(Phase, Type, Args) ->
    ets:insert(sp_trace, {erlang:unique_integer([monotonic]), {phase, Phase, Type, Args}}),
    ok.
stop(_) -> ok.
"#;

const SP_SUP_ERL: &str = r#"-module(sp_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).
start_link() -> supervisor:start_link({local, sp_sup}, ?MODULE, []).
init([]) -> {ok, {{one_for_one, 1, 5}, []}}.
"#;

const SP_DOT_APP: &str = r#"{application, sp,
 [{description, "Start Phases"},
  {vsn, "1.0.0"},
  {modules, [sp_app, sp_sup]},
  {registered, [sp_sup]},
  {applications, []},
  {mod, {sp_app, []}},
  {start_phases, [{init, [a]}, {go, [b]}, {fin, []}]},
  {env, []}]}.
"#;

/// start_phases probe. The recorded callback sequence is the OTP 29.0.1 oracle:
/// `start/2` first (Type=normal), then `start_phase/3` once per declared phase
/// in order, each with Type=normal and the phase's args.
const SP_PROBE_SRC: &str = r#"-module(sp_probe).
-export([run/0]).
run() ->
    ets:new(sp_trace, [named_table, public, ordered_set]),
    ok = application:start(sp),
    Seq = [V || {_, V} <- ets:tab2list(sp_trace)],
    [{start, normal},
     {phase, init, normal, [a]},
     {phase, go, normal, [b]},
     {phase, fin, normal, []}] = Seq,
    ok = application:stop(sp),
    pass.
"#;

#[test]
fn application_start_phases_matches_otp() {
    let Some((otp_root, erlc)) = skip_unless_otp() else {
        return;
    };
    let app_dir = unique_tmpdir("app-sp-ebin");
    compile_erl(&erlc, &app_dir, "sp_app", SP_APP_ERL);
    compile_erl(&erlc, &app_dir, "sp_sup", SP_SUP_ERL);
    std::fs::write(app_dir.join("sp.app"), SP_DOT_APP).expect("write sp.app");

    let mut sched = boot_ac_with(&otp_root, std::slice::from_ref(&app_dir));
    assert_pass(&mut sched, &erlc, "sp_probe", SP_PROBE_SRC);
    let _ = std::fs::remove_dir_all(&app_dir);
}

// ===========================================================================
// Fixture 2: included_applications.
// ===========================================================================

const INC_APP_ERL: &str = r#"-module(inc_app).
-behaviour(application).
-export([start/2, stop/1]).
start(_Type, _Args) -> inc_sup:start_link().
stop(_) -> ok.
"#;

const INC_SUP_ERL: &str = r#"-module(inc_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).
start_link() -> supervisor:start_link({local, inc_sup}, ?MODULE, []).
init([]) -> {ok, {{one_for_one, 1, 5}, []}}.
"#;

const CHILD_APP_ERL: &str = r#"-module(child_app).
-behaviour(application).
-export([start/2, stop/1]).
start(_Type, _Args) ->
    ets:insert(inc_trace, {child_started, true}),
    child_sup:start_link().
stop(_) -> ok.
"#;

const CHILD_SUP_ERL: &str = r#"-module(child_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).
start_link() -> supervisor:start_link({local, child_sup}, ?MODULE, []).
init([]) -> {ok, {{one_for_one, 1, 5}, []}}.
"#;

const INC_DOT_APP: &str = r#"{application, inc,
 [{description, "Includer"},
  {vsn, "1.0.0"},
  {modules, [inc_app, inc_sup]},
  {registered, [inc_sup]},
  {applications, []},
  {included_applications, [child]},
  {mod, {inc_app, []}},
  {env, []}]}.
"#;

const CHILD_DOT_APP: &str = r#"{application, child,
 [{description, "Child"},
  {vsn, "1.0.0"},
  {modules, [child_app, child_sup]},
  {registered, [child_sup]},
  {applications, []},
  {mod, {child_app, []}},
  {env, []}]}.
"#;

/// included_applications probe. OTP 29.0.1 contract:
///   - load(inc) auto-loads child (transitive include load).
///   - get_key(inc, included_applications) => {ok,[child]}.
///   - get_key(child, included_applications) => {ok,[]}.
///   - starting inc does NOT call child:start/2 and does NOT register child_sup;
///     child does not appear in which_applications.
///   - child can still be started standalone (its start/2 runs).
const INC_PROBE_SRC: &str = r#"-module(inc_probe).
-export([run/0]).
run() ->
    ets:new(inc_trace, [named_table, public, set]),
    %% load includer -> child auto-loads
    ok = application:load(inc),
    true = lists:keymember(child, 1, application:loaded_applications()),
    {ok, [child]} = application:get_key(inc, included_applications),
    {ok, []} = application:get_key(child, included_applications),
    %% start includer: child:start/2 must NOT fire, child not "running"
    ok = application:start(inc),
    [] = ets:lookup(inc_trace, child_started),
    undefined = whereis(child_sup),
    false = lists:keymember(child, 1, application:which_applications()),
    undefined = application:get_application(whereis(child_sup)),
    %% child can be started standalone -> child:start/2 fires
    ok = application:start(child),
    [{child_started, true}] = ets:lookup(inc_trace, child_started),
    true = is_pid(whereis(child_sup)),
    {ok, child} = application:get_application(whereis(child_sup)),
    %% teardown. unload(inc) CASCADES the unload of the included child
    %% (OTP application_controller:unload/1 unloads inc_apps too), so a
    %% subsequent unload(child) sees an already-unloaded app.
    ok = application:stop(child),
    ok = application:stop(inc),
    true = lists:keymember(child, 1, application:loaded_applications()),
    ok = application:unload(inc),
    false = lists:keymember(child, 1, application:loaded_applications()),
    {error, {not_loaded, child}} = application:unload(child),
    pass.
"#;

#[test]
fn application_included_applications_matches_otp() {
    let Some((otp_root, erlc)) = skip_unless_otp() else {
        return;
    };
    let app_dir = unique_tmpdir("app-inc-ebin");
    compile_erl(&erlc, &app_dir, "inc_app", INC_APP_ERL);
    compile_erl(&erlc, &app_dir, "inc_sup", INC_SUP_ERL);
    compile_erl(&erlc, &app_dir, "child_app", CHILD_APP_ERL);
    compile_erl(&erlc, &app_dir, "child_sup", CHILD_SUP_ERL);
    std::fs::write(app_dir.join("inc.app"), INC_DOT_APP).expect("write inc.app");
    std::fs::write(app_dir.join("child.app"), CHILD_DOT_APP).expect("write child.app");

    let mut sched = boot_ac_with(&otp_root, std::slice::from_ref(&app_dir));
    assert_pass(&mut sched, &erlc, "inc_probe", INC_PROBE_SRC);
    let _ = std::fs::remove_dir_all(&app_dir);
}

// ===========================================================================
// Fixture 3: prep_stop + env precedence + bulk set_env.
// ===========================================================================

const ENV_APP_ERL: &str = r#"-module(env_app).
-behaviour(application).
-export([start/2, stop/1, prep_stop/1]).
start(_Type, _Args) ->
    {ok, P} = env_sup:start_link(),
    {ok, P, my_state}.
prep_stop(State) ->
    ets:insert(env_trace, {erlang:unique_integer([monotonic]), {prep_stop, State}}),
    prepped.
stop(State) ->
    ets:insert(env_trace, {erlang:unique_integer([monotonic]), {stop, State}}),
    ok.
"#;

const ENV_SUP_ERL: &str = r#"-module(env_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).
start_link() -> supervisor:start_link({local, env_sup}, ?MODULE, []).
init([]) -> {ok, {{one_for_one, 1, 5}, []}}.
"#;

const ENV_DOT_APP: &str = r#"{application, env,
 [{description, "Env"},
  {vsn, "1.0.0"},
  {modules, [env_app, env_sup]},
  {registered, [env_sup]},
  {applications, []},
  {mod, {env_app, []}},
  {env, [{k1, from_app}, {k2, app_only}]}]}.
"#;

/// env precedence + bulk set_env + prep_stop probe. OTP 29.0.1 contract:
///   - .app env is the floor; set_env/3 overrides; get_env/3 echoes default;
///     get_all_env reflects merged view.
///   - bulk set_env/1 ([{App,[{K,V}]}]) sets multiple keys.
///   - unset_env removes a key.
///   - on application:stop, prep_stop/1 runs first (with the start state), and
///     its return value is threaded into stop/1.
const ENV_PROBE_SRC: &str = r#"-module(env_probe).
-export([run/0]).
run() ->
    ets:new(env_trace, [named_table, public, ordered_set]),
    ok = application:load(env),
    %% precedence: .app env is the floor
    {ok, from_app} = application:get_env(env, k1),
    {ok, app_only} = application:get_env(env, k2),
    %% set_env/3 overrides the .app value
    ok = application:set_env(env, k1, from_set),
    {ok, from_set} = application:get_env(env, k1),
    %% get_env/3 echoes the default for a missing key
    dflt = application:get_env(env, nope, dflt),
    %% get_all_env merged view (sorted for stability)
    [{k1, from_set}, {k2, app_only}] = lists:sort(application:get_all_env(env)),
    %% bulk set_env/1 (OTP 21.3+)
    ok = application:set_env([{env, [{k3, bulk3}, {k4, bulk4}]}]),
    {ok, bulk3} = application:get_env(env, k3),
    {ok, bulk4} = application:get_env(env, k4),
    %% unset_env removes
    ok = application:unset_env(env, k4),
    undefined = application:get_env(env, k4),
    %% start, then stop -> prep_stop before stop, return threaded
    ok = application:start(env, temporary),
    ok = application:stop(env),
    Seq = [V || {_, V} <- ets:tab2list(env_trace)],
    [{prep_stop, my_state}, {stop, prepped}] = Seq,
    ok = application:unload(env),
    pass.
"#;

#[test]
fn application_env_precedence_and_prep_stop_matches_otp() {
    let Some((otp_root, erlc)) = skip_unless_otp() else {
        return;
    };
    let app_dir = unique_tmpdir("app-env-ebin");
    compile_erl(&erlc, &app_dir, "env_app", ENV_APP_ERL);
    compile_erl(&erlc, &app_dir, "env_sup", ENV_SUP_ERL);
    std::fs::write(app_dir.join("env.app"), ENV_DOT_APP).expect("write env.app");

    let mut sched = boot_ac_with(&otp_root, std::slice::from_ref(&app_dir));
    assert_pass(&mut sched, &erlc, "env_probe", ENV_PROBE_SRC);
    let _ = std::fs::remove_dir_all(&app_dir);
}

// ===========================================================================
// Fixture 3b: the config_change/3 callback (env reload).
//
// The canonical OTP flow: `prep_config_change/0` snapshots the running apps'
// env; the env is mutated via `set_env`/`unset_env`; `config_change(EnvBefore)`
// then invokes each running app's `Mod:config_change(Changed, New, Removed)`
// with the computed delta. `Changed` is keys present before+after whose value
// changed (carrying the NEW value), `New` is added keys, `Removed` is dropped
// keys. The cc app starts with env [{a,1},{b,2}]; we change a->10, remove b,
// add c=3.
// ===========================================================================

const CC_APP_ERL: &str = r#"-module(cc_app).
-behaviour(application).
-export([start/2, stop/1, config_change/3]).
start(_Type, _Args) -> cc_sup:start_link().
config_change(Changed, New, Removed) ->
    ets:insert(cc_trace, {cc, Changed, New, Removed}),
    ok.
stop(_) -> ok.
"#;

const CC_SUP_ERL: &str = r#"-module(cc_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).
start_link() -> supervisor:start_link({local, cc_sup}, ?MODULE, []).
init([]) -> {ok, {{one_for_one, 1, 5}, []}}.
"#;

const CC_DOT_APP: &str = r#"{application, cc,
 [{description, "Config Change"},
  {vsn, "1.0.0"},
  {modules, [cc_app, cc_sup]},
  {registered, [cc_sup]},
  {applications, []},
  {mod, {cc_app, []}},
  {env, [{a, 1}, {b, 2}]}]}.
"#;

/// config_change/3 probe. OTP 29.0.1 oracle (captured against the same flow):
/// after changing a->10, removing b, adding c=3, the callback receives
/// `Changed=[{a,10}]`, `New=[{c,3}]`, `Removed=[b]`.
const CC_PROBE_SRC: &str = r#"-module(cc_probe).
-export([run/0]).
run() ->
    ets:new(cc_trace, [named_table, public, set]),
    ok = application:start(cc, temporary),
    EnvBefore = application_controller:prep_config_change(),
    ok = application:set_env(cc, a, 10),
    ok = application:unset_env(cc, b),
    ok = application:set_env(cc, c, 3),
    ok = application_controller:config_change(EnvBefore),
    [{cc, [{a, 10}], [{c, 3}], [b]}] = ets:lookup(cc_trace, cc),
    ok = application:stop(cc),
    ok = application:unload(cc),
    pass.
"#;

#[test]
fn application_config_change_matches_otp() {
    let Some((otp_root, erlc)) = skip_unless_otp() else {
        return;
    };
    let app_dir = unique_tmpdir("app-cc-ebin");
    compile_erl(&erlc, &app_dir, "cc_app", CC_APP_ERL);
    compile_erl(&erlc, &app_dir, "cc_sup", CC_SUP_ERL);
    std::fs::write(app_dir.join("cc.app"), CC_DOT_APP).expect("write cc.app");

    let mut sched = boot_ac_with(&otp_root, std::slice::from_ref(&app_dir));
    assert_pass(&mut sched, &erlc, "cc_probe", CC_PROBE_SRC);
    let _ = std::fs::remove_dir_all(&app_dir);
}

// ===========================================================================
// Fixture 4: the start-mode crash matrix (node-down decision).
//
// An app whose top process (the one the application master links to via
// `start/2`'s `{ok, Pid}` return) exits with a configurable reason. The
// node-down decision is keyed on the start-type x reason matrix (OTP
// application_controller.erl handle_info({'EXIT',...})). Each scenario boots a
// fresh AC (a node-down decision is terminal), starts the app with one
// start-type, lets the top process exit, and asserts whether the node went
// down.
//
// The top process is a bare `spawn_link`ed process that `exit/1`s with the
// scenario's reason -- the same shape the OTP oracle was captured against
// (NOT a supervisor: `exit(Sup, normal)` from an unlinked peer is a no-op for
// a trapping supervisor, so it would never exercise the master's EXIT path).
// ===========================================================================

/// Build the crash app's `.erl`: `start/2` returns `{ok, Pid}` for a bare
/// process that exits with `Reason` after a short delay. `normal` is the clean
/// reason; any other term is abnormal.
fn crash_app_erl(reason_term: &str) -> String {
    format!(
        r#"-module(crash_app).
-behaviour(application).
-export([start/2, stop/1]).
start(_Type, _Args) ->
    Pid = spawn_link(fun() -> timer:sleep(20), exit({reason}) end),
    {{ok, Pid}}.
stop(_) -> ok.
"#,
        reason = reason_term
    )
}

const CRASH_DOT_APP: &str = r#"{application, crash,
 [{description, "Crash"},
  {vsn, "1.0.0"},
  {modules, [crash_app]},
  {registered, []},
  {applications, []},
  {mod, {crash_app, []}},
  {env, []}]}.
"#;

/// The crash probe starts `crash` with the given start-type, then loops
/// receiving so the scheduler keeps running long enough for the top process to
/// exit and the AC to make (or not make) its node-down decision. It never
/// returns `pass` on its own; the test reads the node-down flag from the
/// scheduler driver instead.
fn crash_probe_src(start_type: &str) -> String {
    format!(
        r#"-module(crash_probe).
-export([run/0]).
run() ->
    ok = application:start(crash, {start_type}),
    timer:sleep(200),
    survived.
"#,
        start_type = start_type
    )
}

/// Run one crash scenario on a fresh AC and return whether the node terminated.
fn run_crash_scenario(otp_root: &Path, erlc: &Path, start_type: &str, reason_term: &str) -> bool {
    let app_dir = unique_tmpdir("app-crash-ebin");
    compile_erl(erlc, &app_dir, "crash_app", &crash_app_erl(reason_term));
    std::fs::write(app_dir.join("crash.app"), CRASH_DOT_APP).expect("write crash.app");

    let mut sched = boot_ac_with(otp_root, std::slice::from_ref(&app_dir));
    let (_value, node_down) = run_probe_module(
        &mut sched,
        erlc,
        "crash_probe",
        &crash_probe_src(start_type),
    );
    let _ = std::fs::remove_dir_all(&app_dir);
    node_down
}

/// The full start-type x exit-reason crash matrix. OTP 29.0.1:
///   temporary: never down. transient: down only on abnormal. permanent: always down.
#[test]
fn application_crash_matrix_matches_otp() {
    let Some((otp_root, erlc)) = skip_unless_otp() else {
        return;
    };

    // (start_type, reason_term, expected_node_down)
    let cases: &[(&str, &str, bool)] = &[
        ("temporary", "normal", false),
        ("temporary", "{boom, abnormal}", false),
        ("transient", "normal", false),
        ("transient", "{boom, abnormal}", true),
        ("permanent", "normal", true),
        ("permanent", "{boom, abnormal}", true),
    ];

    for (start_type, reason, expected_down) in cases {
        let got = run_crash_scenario(&otp_root, &erlc, start_type, reason);
        assert_eq!(
            got, *expected_down,
            "crash matrix divergence: start_type={start_type} reason={reason} \
             expected node_down={expected_down}, got {got} (OTP 29.0.1 oracle)"
        );
    }
}
