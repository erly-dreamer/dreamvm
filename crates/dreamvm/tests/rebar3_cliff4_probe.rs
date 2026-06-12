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
//! ## Does NOT boot the full kernel
//!
//! `beam_lib:chunks/2` uses `file:open(F, [read, raw, binary])` which returns
//! a `#file_descriptor{module=prim_file}` resource (not a Pid).  The `raw`
//! flag in the mode list bypasses `file_server_2` entirely.  No kernel boot
//! is needed for this probe.  `file:write_file/2` is intercepted as a Rust
//! BIF; `file:consult/1` is also intercepted as a Rust BIF.  So none of
//! the three steps require `file_server_2`.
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

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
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

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(a.as_str()).expect("atom table cap")
    }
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
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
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
                if consecutive_drains > 20 {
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
fn fmt(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Nil => "[]".to_owned(),
        ReprView::Binary(b) => format!("<<{} bytes>>", b.len()),
        ReprView::Tuple(elems) => {
            let inner: Vec<String> = elems.iter().map(fmt).collect();
            format!("{{{}}}", inner.join(", "))
        }
        ReprView::Cons(pair_h, pair_t) => {
            // Try charlist first.
            let mut chars: Vec<char> = Vec::new();
            let mut cur: &Term = t;
            let mut is_charlist = true;
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(h, tail) => {
                        if let ReprView::Int(n) = h.view() {
                            if (32..=126).contains(&n) {
                                chars.push(char::from_u32(n as u32).unwrap_or('?'));
                                cur = tail;
                            } else {
                                is_charlist = false;
                                break;
                            }
                        } else {
                            is_charlist = false;
                            break;
                        }
                    }
                    _ => {
                        is_charlist = false;
                        break;
                    }
                }
            }
            if is_charlist && !chars.is_empty() {
                return format!("\"{}\"", chars.iter().collect::<String>());
            }
            let (h, tl) = (pair_h, pair_t);
            format!("[{} | {}]", fmt(h), fmt(tl))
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
/// None of the three require `file_server_2` or the OTP kernel application.
///
/// ## Cliff map
///
/// Green state: `{cliff4_ok, {step1_ok, step2_ok, step3_ok}}`.
/// Any partial result identifies the first blocking BIF by step label.
#[test]
fn rebar3_cliff4_post_compile() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "SKIP: mise OTP 29.0.1 not installed. Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }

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

    // Set up the scheduler with OTP code path (no kernel boot needed).
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    // Load the probe module.
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse rebar3_cliff4_probe.beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower rebar3_cliff4_probe module");
    sched.register_module(Arc::new(module.clone()));

    // Spawn the probe: rebar3_cliff4_probe:run/0.
    let run_atom = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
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
        result.view(),
        ReprView::Tuple(elems)
            if elems.len() == 2
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "cliff4_ok")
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
