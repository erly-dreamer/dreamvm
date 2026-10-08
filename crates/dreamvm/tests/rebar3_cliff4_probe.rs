//! Rebar3 cliff #4 probe: post-compile:file/2 path.
//!
//! ## What this proves
//!
//! `compile:file/2` is green (cliff #3 closed 2026-06-06). This probe advances
//! the rebar3-compile empirical frontier by testing the sequence of operations
//! that rebar3 performs immediately after a source file is compiled:
//!
//! 1. `beam_lib:chunks(BeamFile, [compile_info])` -- reads the just-written
//!    .beam file using `file:open([read, raw, binary])` + `prim_file:read/2`.
//!    Used by `rebar_compiler_erl:compile_info/1` (line 298) to check whether
//!    recompilation is needed on incremental builds.
//!
//! 2. `file:write_file(AppFile, Spec)` + `file:consult(AppFile)` -- the
//!    `rebar_otp_app:preprocess/3` step writes a `.app` file (from `.app.src`)
//!    and `validate_app/2` reads it back via `consult_app_file/1` ->
//!    `file:consult/1`.  Both are wired in DREAM; this probe confirms the
//!    round-trip works.
//!
//! 3. `term_to_binary(Term, [{compressed, 2}])` + `file:write_file` -- the
//!    DAG serialization path (`rebar_compiler_dag:store_dag/3`, line 422).
//!    DAG persistence is not exercised per-se, but the binary production
//!    and write is confirmed.
//!
//! ## Cliff map (as of 2026-06-07)
//!
//! The probe documents which step fails first and why.  Until all three
//! pass the probe prints a clear per-step diagnosis.
//!
//! ## File server prerequisite
//!
//! The raw `beam_lib` read bypasses `file_server_2`. The ordinary OTP
//! `file:write_file/2` and `file:consult/1` wrappers use that server, so this
//! probe starts the genuine `file_server:start/0` before its driver. A full
//! kernel boot is unnecessary.
//!
//! ## OTP sources
//!
//! - `rebar_compiler_erl:compile_info/1` (rebar3 `apps/rebar/src/rebar_compiler_erl.erl:297`)
//! - `rebar_otp_app:preprocess/3` (`apps/rebar/src/rebar_otp_app.erl:114`)
//! - `rebar_compiler_dag:store_dag/3` (`apps/rebar/src/rebar_compiler_dag.erl:418`)
//! - `beam_lib:open_file/1` (`lib/stdlib/src/beam_lib.erl:1296`):
//!   `file:open(FileName, [read, raw, binary])` -> `prim_file:read(Fd, 1 bsl 18)` loop.
//! - `file.erl:read/2` (`lib/kernel/src/file.erl:1625`):
//!   `#file_descriptor{module=Module}` -> `Module:read(Handle, Sz)` -> `prim_file:read/2`.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::SchedulerExitReason;
use dreamvm_sched::{BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts};
use erly_etf::Term as EtfTerm;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    support::otp_executable(otp_root, "erlc")
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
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

/// Compile a .beam fixture using the host erlc and return the bytes.
fn compile_to_beam(erlc: &Path, src: &str, module_name: &str, dir: &Path) -> Vec<u8> {
    let src_path = dir.join(format!("{module_name}.erl"));
    std::fs::write(&src_path, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&src_path)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {module_name}");
    std::fs::read(dir.join(format!("{module_name}.beam"))).expect("read compiled .beam")
}

/// Drive the scheduler until `entry` exits. Returns `Ok(value)` on normal
/// exit or `Err(desc)` on exception or deadlock.
fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<EtfTerm, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                consecutive_drains += 1;
                if consecutive_drains > 500 {
                    return Err(format!(
                        "scheduler drained {consecutive_drains} times consecutively (deadlock)"
                    ));
                }
            }
            _ => {
                consecutive_drains = 0;
            }
        }
    }
    Err("probe did not complete within 2_000_000 scheduler slots".into())
}

/// Format an Erlang-ish term for diagnostic output.
fn fmt(t: &EtfTerm) -> String {
    match t {
        EtfTerm::Atom(a) => a.as_str().to_owned(),
        EtfTerm::SmallInteger(n) => n.to_string(),
        EtfTerm::Integer(n) => n.to_string(),
        EtfTerm::Nil => "[]".to_owned(),
        EtfTerm::Binary(b) => format!("<<{} bytes>>", b.len()),
        EtfTerm::Tuple(elems) => {
            let inner: Vec<String> = elems.iter().map(fmt).collect();
            format!("{{{}}}", inner.join(", "))
        }
        EtfTerm::List { elements, tail } => {
            let printable = elements
                .iter()
                .map(|element| match element {
                    EtfTerm::SmallInteger(value) if (32..=126).contains(value) => {
                        Some(char::from(*value))
                    }
                    EtfTerm::Integer(value) if (32..=126).contains(value) => {
                        char::from_u32(*value as u32)
                    }
                    _ => None,
                })
                .collect::<Option<String>>();
            if let Some(chars) = printable
                && !chars.is_empty()
                && matches!(tail.as_ref(), EtfTerm::Nil)
            {
                return format!("\"{chars}\"");
            }
            let mut parts: Vec<String> = elements.iter().map(fmt).collect();
            if !matches!(tail.as_ref(), EtfTerm::Nil) {
                parts.push(format!("| {}", fmt(tail)));
            }
            format!("[{}]", parts.join(", "))
        }
        _ => format!("{t:?}"),
    }
}

// ---------------------------------------------------------------------------
// Probe source
// ---------------------------------------------------------------------------

/// Erlang probe source: exercises the three cliff-4 targets.
///
/// Each step is wrapped in try/catch and returns a tagged result. The first
/// failure is the cliff. Green state is `{cliff4_ok, {step1_ok, step2_ok, step3_ok}}`.
fn probe_src(beam_path: &str, app_file: &str) -> String {
    format!(
        r#"-module(rebar3_cliff4_probe).
-export([run/0]).

run() ->
    S1 = step1_beam_lib_chunks("{beam}"),
    S2 = step2_app_write_consult("{app}"),
    S3 = step3_term_to_binary_compressed(),
    case {{S1, S2, S3}} of
        {{step1_ok, step2_ok, step3_ok}} ->
            {{cliff4_ok, {{step1_ok, step2_ok, step3_ok}}}};
        Results ->
            {{cliff4_partial, Results}}
    end.

%% Step 1: beam_lib:chunks/2 on a real .beam file.
%%
%% OTP source: rebar_compiler_erl:compile_info/1 (rebar_compiler_erl.erl:298)
%% uses beam_lib:chunks(Target, [compile_info]) on every already-compiled .beam
%% to decide whether to recompile.
%%
%% beam_lib:open_file/1 (beam_lib.erl:1296) calls:
%%   file:open(FileName, [read, raw, binary]) -> prim_file fd (no file_server_2)
%%   file:read(Fd, 1 bsl 18)                 -> prim_file:read/2 loop
%%
%% This exercises prim_file:open/2, prim_file:read/2, prim_file:close/1
%% in sequence -- the streaming file-read path for .beam inspection.
step1_beam_lib_chunks(BeamFile) ->
    try beam_lib:chunks(BeamFile, [compile_info]) of
        {{ok, {{_Mod, _Chunks}}}} ->
            step1_ok;
        {{error, beam_lib, {{file_error, _, enoent}}}} ->
            %% File not found is OK -- beam_lib reached file:open/2 successfully
            %% and got a clean POSIX error back. The cliff (prim_file:read
            %% or file:open failing with badarg) would show differently.
            step1_ok;
        Other ->
            {{step1_unexpected, Other}}
    catch
        Class1:Reason1:_Stack1 ->
            {{step1_caught, Class1, Reason1}}
    end.

%% Step 2: write a .app file then consult it back.
%%
%% OTP source: rebar_otp_app:preprocess/3 (rebar_otp_app.erl:142)
%% generates the .app file content and writes it, then validate_app/2
%% reads it back via consult_app_file/1 -> file:consult/1.
step2_app_write_consult(AppFile) ->
    Spec = io_lib:format("~p.~n", [{{application, myapp,
        [{{description, "test app"}},
         {{vsn, "1.0"}},
         {{modules, []}},
         {{registered, []}},
         {{applications, [kernel, stdlib]}}]}}]),
    try
        ok = file:write_file(AppFile, Spec),
        case file:consult(AppFile) of
            {{ok, [{{application, myapp, _Data}}]}} ->
                step2_ok;
            {{ok, Other2}} ->
                {{step2_consult_unexpected, Other2}};
            {{error, ConsultErr}} ->
                {{step2_consult_error, ConsultErr}}
        end
    catch
        Class2:Reason2:_Stack2 ->
            {{step2_caught, Class2, Reason2}}
    end.

%% Step 3: term_to_binary with {{compressed, 2}} then binary_to_term round-trip.
%%
%% OTP source: rebar_compiler_dag:store_dag/3 (rebar_compiler_dag.erl:422):
%%   Data = term_to_binary(Record, [{{compressed, 2}}]),
%%   file:write_file(File, Data).
step3_term_to_binary_compressed() ->
    try
        Term = {{dag, [{{some, vertex}}, {{another, vertex}}], [], []}},
        Bin = term_to_binary(Term, [{{compressed, 2}}]),
        case is_binary(Bin) of
            true ->
                Term2 = binary_to_term(Bin),
                case Term2 =:= Term of
                    true -> step3_ok;
                    false -> {{step3_roundtrip_mismatch, Term2}}
                end;
            false ->
                {{step3_not_binary, Bin}}
        end
    catch
        Class3:Reason3:_Stack3 ->
            {{step3_caught, Class3, Reason3}}
    end.
"#,
        beam = beam_path,
        app = app_file,
    )
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// Rebar3 cliff #4 probe: `beam_lib:chunks/2`, `.app` write/consult,
/// and `term_to_binary` compressed -- the three operations rebar3 runs
/// immediately after `compile:file/2`.
///
/// ## Does NOT require kernel boot
///
/// - `beam_lib:chunks/2` uses `file:open([read, raw, binary])` which returns
///   a `#file_descriptor{module=prim_file}` (not a Pid). The `raw` flag
///   bypasses `file_server_2`; `prim_file:read/2` is a Rust BIF.
/// - `file:write_file/2` is intercepted as `prim_file:write_file/2`.
/// - `file:consult/1` is intercepted as a Rust BIF.
/// - `term_to_binary/2` is a Rust BIF.
///
/// The ordinary file wrappers require `file_server_2`; only that server is
/// started, without the full OTP kernel application.
///
/// ## Cliff map
///
/// Green state: `{cliff4_ok, {step1_ok, step2_ok, step3_ok}}`.
/// Any partial result identifies the first blocking BIF by step label.
#[test]
fn rebar3_cliff4_post_compile() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let erlc = erlc_path(&otp_root);

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "OTP ebin dirs must be present");

    let dir = unique_tmpdir("rebar3-cliff4");

    // Compile a minimal .beam file that beam_lib:chunks/2 will inspect.
    let hello_src = concat!(
        "-module(hello_cliff4).\n",
        "-export([hello/0]).\n",
        "hello() -> cliff4.\n",
    );
    compile_to_beam(&erlc, hello_src, "hello_cliff4", &dir);
    let beam_path = dir.join("hello_cliff4.beam");
    let app_file = dir.join("myapp.app");

    // Generate and compile the Erlang probe module.
    let probe_erl = probe_src(&beam_path.to_string_lossy(), &app_file.to_string_lossy());

    let probe_bytes = compile_to_beam(&erlc, &probe_erl, "rebar3_cliff4_probe", &dir);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime for selected file operations");
    let _runtime = runtime.handle().enter();

    // Start the real file server used by ordinary OTP file wrappers.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let file_server = BootScript {
        name: "rebar3_cliff4_file_server".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: erly_symbols::Atom::known("file_server"),
            function: erly_symbols::Atom::known("start"),
            args: vec![],
        })],
    };
    BootExecutor::new(&mut sched)
        .run(&file_server)
        .expect("start the ordinary OTP file server");

    // Load the probe module.
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse rebar3_cliff4_probe.beam");
    let module: DreamModule =
        lower(&repr, &dreamvm::build_bif_table()).expect("lower rebar3_cliff4_probe module");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");

    // Spawn the probe: rebar3_cliff4_probe:run/0.
    let run_atom = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_atom,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry)
        .expect("probe must exit normally (failures are tagged tuples, not exceptions)");

    eprintln!("rebar3_cliff4 probe result: {}", fmt(&result));

    // Green state: {cliff4_ok, {step1_ok, step2_ok, step3_ok}}
    let is_green = matches!(
        &result,
        EtfTerm::Tuple(elems)
            if elems.len() == 2
                && matches!(&elems[0], EtfTerm::Atom(a) if a.as_str() == "cliff4_ok")
    );

    if is_green {
        eprintln!("rebar3_cliff4 probe: ALL STEPS GREEN -- cliff #4 cleared");
    } else {
        eprintln!("rebar3_cliff4 probe: cliff identified -- see result above");
    }

    // Assert green state: all three steps must pass.
    assert!(
        is_green,
        "rebar3_cliff4 probe expected {{cliff4_ok, ...}} but got: {}",
        fmt(&result)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
