//! End-to-end differential probe: the `{verify_fun, {Fun, State}}` callback
//! contract of `public_key:pkix_path_validation/3` on DREAM vs C BEAM
//! (OTP 29.0.1).
//!
//! ## What this proves
//!
//! `pkix_path_validation` invokes the caller's `verify_fun` from inside the
//! pure-BEAM `pubkey_cert` path with `valid`, `valid_peer`, `{bad_cert, _}`, and
//! `{extension, Ext}` events; the fun's `{valid, S}` / `{unknown, S}` /
//! `{fail, Reason}` reply steers the outcome. This is intricate higher-order
//! bytecode control flow (a closure built in the caller, applied deep in OTP's
//! validation loop). DREAM runs all of it. This probe asserts the steering
//! verdict matches C BEAM:
//!
//! - an unknown **critical** extension reported `{unknown, S}` ->
//!   `{bad_cert, unknown_critical_extension}`;
//! - the same extension accepted `{valid, S}` -> `ok`;
//! - a `verify_fun` that `{fail, Reason}`s a `valid` event ->
//!   `{bad_cert, Reason}` with the *caller's* reason atom propagated.
//!
//! The fixtures are the committed `baseline_*` (a clean chain) and
//! `unknown_critical_ext_*` (a leaf with an unknown critical extension) DERs
//! from `tests/fixtures/pkix_constraints` (see PROVENANCE.md). The verify_fun is
//! built in the driver `.erl`; the expected verdict is the literal OTP result.
//!
//! ## Skips when the pinned toolchain is not installed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Ok,
    BadCert(String),
    Other(String),
}

/// (selector, expected verdict). The selector names the {fixture-case, fun}
/// pair the driver builds.
fn expected() -> Vec<(&'static str, Verdict)> {
    vec![
        ("unknown_ext_accept", Verdict::Ok),
        (
            "unknown_ext_report_unknown",
            Verdict::BadCert("unknown_critical_extension".into()),
        ),
        (
            "valid_chain_custom_fail",
            Verdict::BadCert("my_custom_reason".into()),
        ),
        ("valid_chain_accept_all", Verdict::Ok),
    ]
}

const DRIVER_SRC: &str = r#"-module(pkix_verify_fun_probe).
-export([run/2]).

%% run(Dir, Selector) -> ok | {bad_cert, Reason} | {other, Bin}
run(Dir, Selector) ->
    {Case, ChainLen, Fun} = spec(binary_to_atom(Selector, utf8)),
    Root = read(Dir, Case, root),
    Chain = [read(Dir, Case, {chain, I}) || I <- lists:seq(0, ChainLen - 1)],
    R = try
            public_key:pkix_path_validation(Root, Chain, [{verify_fun, {Fun, init_state}}])
        catch
            Class:Err -> {caught, Class, Err}
        end,
    normalize(R).

%% Accept any extension event (treat unknown criticals as fine).
accept_fun() ->
    fun(_, {bad_cert, _} = R, _S) -> {fail, R};
       (_, {extension, _}, S)     -> {valid, S};
       (_, valid, S)              -> {valid, S};
       (_, valid_peer, S)         -> {valid, S}
    end.

%% Report unknown for extension events -> triggers unknown_critical_extension.
report_unknown_fun() ->
    fun(_, {bad_cert, _} = R, _S) -> {fail, R};
       (_, {extension, _}, S)     -> {unknown, S};
       (_, valid, S)              -> {valid, S};
       (_, valid_peer, S)         -> {valid, S}
    end.

%% Fail every valid event with a caller-chosen reason atom.
custom_fail_fun() ->
    fun(_, valid, _S)            -> {fail, my_custom_reason};
       (_, valid_peer, _S)       -> {fail, my_custom_reason};
       (_, {extension, _}, S)    -> {unknown, S};
       (_, {bad_cert, _} = R, _S)-> {fail, R}
    end.

spec(unknown_ext_accept)         -> {"unknown_critical_ext", 2, accept_fun()};
spec(unknown_ext_report_unknown) -> {"unknown_critical_ext", 2, report_unknown_fun()};
spec(valid_chain_custom_fail)    -> {"baseline", 2, custom_fail_fun()};
spec(valid_chain_accept_all)     -> {"baseline", 2, accept_fun()}.

normalize({ok, _}) -> ok;
normalize({error, {bad_cert, Reason}}) when is_atom(Reason) -> {bad_cert, Reason};
normalize(Other) -> {other, list_to_binary(lists:flatten(io_lib:format("~p", [Other])))}.

read(Dir, Case, root) ->
    file(Dir, Case ++ "_root.der");
read(Dir, Case, {chain, I}) ->
    file(Dir, Case ++ "_chain" ++ integer_to_list(I) ++ ".der").

file(Dir, Name) ->
    {ok, Bin} = file:read_file(filename:join(Dir, Name)),
    Bin.
"#;

// ---------------------------------------------------------------------------
// Harness.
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

fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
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

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "pkix_verify_fun_probe_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    }
}

fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..4_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly; validation did not complete".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 4000000 slots".into())
}

fn decode_verdict(term: &Term) -> Verdict {
    match term.view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => Verdict::Ok,
        ReprView::Tuple(elems) => match elems {
            [tag, reason] => match (tag.view(), reason.view()) {
                (ReprView::Atom(tg), ReprView::Atom(r)) if tg.atom().as_str() == "bad_cert" => {
                    Verdict::BadCert(r.atom().as_str().to_string())
                }
                (ReprView::Atom(tg), ReprView::Binary(b)) if tg.atom().as_str() == "other" => {
                    Verdict::Other(String::from_utf8_lossy(b).into_owned())
                }
                _ => Verdict::Other(format!("{:?}", term.view())),
            },
            _ => Verdict::Other(format!("{:?}", term.view())),
        },
        other => Verdict::Other(format!("{other:?}")),
    }
}

fn run_case(
    sched: &mut Scheduler,
    module: &DreamModule,
    dir: &str,
    selector: &str,
) -> Result<Verdict, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let dir_bin = Term::binary(dir.as_bytes().to_vec());
    let sel_bin = Term::binary(selector.as_bytes().to_vec());
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![dir_bin, sel_bin],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(sched, &entry)?;
    Ok(decode_verdict(&result))
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// The `verify_fun` callback steering of `pkix_path_validation/3` matches OTP
/// 29.0.1: accept/unknown/fail replies drive the same verdict, with the caller's
/// custom fail reason propagated.
#[test]
fn pkix_verify_fun_callback_matches_otp() {
    let _guard = test_guard();

    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = otp_root.join("bin/erlc");
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-bif-crypto/tests/fixtures/pkix_constraints");
    if !fixtures.is_dir() {
        panic!("missing pkix fixtures dir: {}", fixtures.display());
    }

    let dir = unique_tmpdir("pkix-verify-fun");
    let driver_path = dir.join("pkix_verify_fun_probe.erl");
    std::fs::write(&driver_path, DRIVER_SRC).expect("write driver .erl");
    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&driver_path)
        .status()
        .expect("spawn erlc for driver");
    assert!(status.success(), "driver compilation failed");

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before pkix verify_fun probe");

    let driver_beam =
        std::fs::read(dir.join("pkix_verify_fun_probe.beam")).expect("read driver beam");
    let driver_repr = dreamvm_loader::parse_beam(&driver_beam).expect("parse driver beam");
    let driver: DreamModule = lower(
        &driver_repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower driver");
    sched.register_module(Arc::new(driver.clone()));

    let fixtures_str = fixtures.to_str().expect("utf8 fixtures path");

    let mut failures = Vec::new();
    for (selector, want) in expected() {
        match run_case(&mut sched, &driver, fixtures_str, selector) {
            Ok(got) => {
                if got != want {
                    failures.push(format!(
                        "  {selector}:\n    DREAM: {got:?}\n    OTP:   {want:?}"
                    ));
                }
            }
            Err(e) => failures.push(format!("  {selector}: failed to run: {e}")),
        }
    }

    assert!(
        failures.is_empty(),
        "pkix verify_fun callback verdict diverged from OTP 29.0.1:\n{}",
        failures.join("\n")
    );
}
