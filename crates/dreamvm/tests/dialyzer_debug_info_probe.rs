//! Probe (DT-2 / GAP-1): `beam_lib:chunks(File, [debug_info])` ->
//! `erl_abstract_code:debug_info(core_v1, ...)` -> Core Erlang, on DREAM.
//!
//! ## What this proves (the dialyzer/typer BEAM-file headline prereq)
//!
//! Every BEAM-file dialyzer analysis enters through
//! `dialyzer_utils:get_core_from_beam/2` (`lib/dialyzer/src/dialyzer_utils.erl:141-152`):
//!
//! ```erlang
//! case beam_lib:chunks(File, [debug_info]) of
//!   {ok, {Module, [{debug_info, {debug_info_v1, Backend, Metadata}}]}} ->
//!     case Backend:debug_info(core_v1, Module, Metadata, Opts ++ ...) of
//!       {ok, Core} -> {ok, dialyzer_clean_core:clean(Core)};
//!       ...
//! ```
//!
//! `Backend` is `erl_abstract_code` (stdlib), whose `core_v1` branch
//! recompiles the stored abstract code through the **compiler**
//! (`compile:noenv_forms(AbstrCode, [to_core, return_errors, return_warnings | ...])`,
//! `lib/stdlib/src/erl_abstract_code.erl:31-38`). So even a "BEAM-only"
//! dialyzer run transitively needs the compiler's forms -> Core lowering.
//!
//! The existing `beam_lib_chunks_probe.rs` proves the *structural*
//! (`[exports]`) chunk path. This probe proves the *debug_info* path: it
//! reads the `Dbgi` chunk from a real `+debug_info`-compiled `.beam`, asserts
//! the `{debug_info_v1, erl_abstract_code, {Forms, Opts}}` term comes back,
//! then drives it through `erl_abstract_code:debug_info(core_v1, ...)` and
//! asserts a `#c_module{}` Core result whose module name matches. It also
//! exercises the `[abstract_code]` chunk shape, which beam_lib resolves
//! internally via `Backend:debug_info(erlang_v1, ...)`
//! (`lib/stdlib/src/beam_lib.erl:1037-1054`).
//!
//! ## Differential discipline (ADR 0008)
//!
//! The same probe-Erlang is run on C BEAM (`erl -noshell ... -eval`) against
//! the identical `.beam`, and DREAM's compact result term is asserted equal to
//! C BEAM's. The compact term is deterministic across the two
//! implementations: the module atom, the `{debug_info_v1, erl_abstract_code}`
//! backend tag, the number of stored forms, and the Core module name +
//! exported-function arities. (The full Core tree and the form annotations
//! carry line numbers / opts ordering that are stable for one pinned OTP but
//! noisy to assert verbatim; the compact projection is the deterministic
//! surface dialyzer actually keys off.)
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/dialyzer/src/dialyzer_utils.erl:141-152` -- `get_core_from_beam/2`.
//! - `lib/stdlib/src/erl_abstract_code.erl:27-40` -- `debug_info/4`
//!   (`erlang_v1` returns the forms; `core_v1` -> `compile:noenv_forms`).
//! - `lib/stdlib/src/beam_lib.erl:1037-1054` -- `[abstract_code]` resolves the
//!   `Dbgi` chunk via `Backend:debug_info(erlang_v1, ...)`.
//! - `lib/stdlib/src/beam_lib.erl:1081-1096`, `:1424-1432` -- the `debug_info`
//!   chunk decode + `anno_from_term` ->
//!   `{debug_info_v1, erl_abstract_code, {Forms, Opts}}`.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1; without it the test prints a skip
//! line and exits clean (same convention as `beam_lib_chunks_probe.rs`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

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

// ---------------------------------------------------------------------------
// Helpers (same shape as beam_lib_chunks_probe.rs)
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

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn erl_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erl")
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

/// Compile `name.erl` with the given extra erlc flags (e.g. `+debug_info`).
fn compile_with(erlc: &Path, dir: &Path, name: &str, src: &str, extra: &[&str]) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(dir);
    for f in extra {
        cmd.arg(f);
    }
    cmd.arg(&erl);
    let status = cmd.status().expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn charlist(s: &str) -> Term {
    let mut acc = Term::nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "dialyzer_debug_info_probe_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits. The budget covers the streaming
/// `beam_lib` read, the `binary_to_term` of the Dbgi chunk, and the
/// `compile:noenv_forms` forms -> Core lowering (the compiler is a large
/// pure-Erlang surface, so the slot budget is generous).
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..50_000_000 {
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
                    return Err("scheduler drained repeatedly: the debug_info -> Core \
                                chain did not complete (likely a blocked file:read or a \
                                stuck compiler trap)"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 50000000 slots".into())
}

/// Spawn `module:run/1` with `arg`, drive to exit, return the result Term.
fn run_probe(sched: &mut Scheduler, module: &DreamModule, arg: Term) -> Result<Term, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![arg],
        },
        SpawnOpts::default(),
    );
    drive_to_exit(sched, &entry)
}

// ---------------------------------------------------------------------------
// Compact-result projection
//
// The probe-Erlang (`PROBE_SRC`) returns a flat tuple keyed off the deterministic
// surface dialyzer keys off:
//
//   {ok, DbgiModule, BackendTag, NumForms, CoreModule, CoreArities}
//
// where:
//   DbgiModule  = the module atom from beam_lib's {ok, {Module, _}}
//   BackendTag  = the erl_abstract_code backend atom from {debug_info_v1, Backend, _}
//   NumForms    = length(Forms) in the stored {Forms, Opts} metadata
//   CoreModule  = cerl:concrete(cerl:module_name(Core)) after core_v1 lowering
//   CoreArities = sorted [Arity] of the Core module's exported FAs
//
// On any failure the Erlang returns {error, Stage, Detail}; we render the whole
// term to a string and assert. The string form is identical across DREAM and C
// BEAM for the deterministic surface above.
// ---------------------------------------------------------------------------

fn term_to_string(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        ReprView::Int(i) => i.to_string(),
        ReprView::Nil => "[]".to_owned(),
        ReprView::Tuple(elems) => {
            let inner: Vec<String> = elems.iter().map(term_to_string).collect();
            format!("{{{}}}", inner.join(","))
        }
        ReprView::Cons(_, _) => {
            // Render as a list of its elements.
            let mut parts = Vec::new();
            let mut cur = t.clone();
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(h, tl) => {
                        parts.push(term_to_string(h));
                        cur = tl.clone();
                    }
                    other => {
                        parts.push(format!("|{other:?}"));
                        break;
                    }
                }
            }
            format!("[{}]", parts.join(","))
        }
        other => format!("{other:?}"),
    }
}

// The probe-Erlang module source, shared by DREAM and the C-BEAM oracle.
const PROBE_SRC: &str = "\
-module(dialyzer_debug_info_probe).\n\
-export([run/1]).\n\
%% run({Tag, File}) where File is the .beam path charlist. Returns a compact,\n\
%% cross-implementation-deterministic projection, or {error, Stage, Detail}.\n\
%%   Tag = core      -> beam_lib [debug_info] -> erl_abstract_code core_v1 -> Core\n\
%%   Tag = abstract  -> beam_lib [abstract_code] (internal erlang_v1 backend)\n\
run({core, File}) ->\n\
    case beam_lib:chunks(File, [debug_info]) of\n\
        {ok, {Module, [{debug_info, {debug_info_v1, Backend, {Forms, Opts}}}]}} ->\n\
            NumForms = length(Forms),\n\
            case Backend:debug_info(core_v1, Module, {Forms, Opts}, []) of\n\
                {ok, Core} ->\n\
                    CoreMod = cerl:concrete(cerl:module_name(Core)),\n\
                    Exports = [cerl:var_name(E) || E <- cerl:module_exports(Core)],\n\
                    Arities = lists:sort([A || {_F, A} <- Exports]),\n\
                    {ok, Module, Backend, NumForms, CoreMod, Arities};\n\
                {error, Reason} ->\n\
                    {error, core_v1, Reason}\n\
            end;\n\
        {ok, {_Module, [{debug_info, Other}]}} ->\n\
            {error, dbgi_shape, Other};\n\
        {error, beam_lib, Why} ->\n\
            {error, beam_lib, Why};\n\
        OtherChunks ->\n\
            {error, chunks, OtherChunks}\n\
    end;\n\
run({abstract, File}) ->\n\
    case beam_lib:chunks(File, [abstract_code]) of\n\
        {ok, {Module, [{abstract_code, {raw_abstract_v1, Forms}}]}} ->\n\
            {ok, Module, raw_abstract_v1, length(Forms)};\n\
        Other ->\n\
            {error, abstract_code, Other}\n\
    end.\n";

/// Run the probe-Erlang on C BEAM via `erl -noshell -eval`, returning the
/// printed compact term as a normalized string. This is the ADR-0008 oracle.
/// `tag` is `core` or `abstract` (which extraction path to exercise).
fn c_beam_oracle(
    otp_root: &Path,
    ebins: &[PathBuf],
    dir: &Path,
    beam_path: &Path,
    tag: &str,
) -> String {
    let erl = erl_path(otp_root);
    let mut cmd = Command::new(&erl);
    cmd.arg("-noshell");
    // Put the probe + subject dir and all OTP ebins on the path so beam_lib,
    // erl_abstract_code, compile, cerl are all loadable.
    for ebin in ebins {
        cmd.arg("-pa").arg(ebin);
    }
    cmd.arg("-pa").arg(dir);
    // io:format with ~w gives a canonical, ordering-stable term print.
    let eval = format!(
        "R = dialyzer_debug_info_probe:run({{{}, \"{}\"}}), io:format(\"~w~n\", [R]), halt(0).",
        tag,
        beam_path.to_string_lossy()
    );
    cmd.arg("-eval").arg(&eval);
    let out = cmd.output().expect("spawn erl oracle");
    assert!(
        out.status.success(),
        "C BEAM oracle erl exited nonzero: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `beam_lib:chunks(File, [debug_info])` -> `erl_abstract_code:debug_info(
/// core_v1, ...)` yields Core Erlang on DREAM for a real `+debug_info` `.beam`,
/// and the compact projection matches C BEAM's (ADR 0008 differential).
#[test]
fn debug_info_chunk_lowers_to_core_matching_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

    let dir = unique_tmpdir("dialyzer-debug-info");

    // Subject module compiled WITH +debug_info so the Dbgi chunk is populated.
    // Two functions with distinct arities + a -spec so the abstract code and
    // Core both carry non-trivial structure.
    compile_with(
        &erlc,
        &dir,
        "dbgi_subject",
        "-module(dbgi_subject).\n\
         -export([identity/1, pair/2]).\n\
         -spec identity(T) -> T.\n\
         identity(X) -> X.\n\
         pair(A, B) -> {A, B}.\n",
        &["+debug_info"],
    );

    let subject_path = dir.join("dbgi_subject.beam");

    // The probe module (the debug_info -> Core chain). Compiled plainly; it
    // does not itself need debug_info.
    compile_with(&erlc, &dir, "dialyzer_debug_info_probe", PROBE_SRC, &[]);

    // --- C BEAM oracle (ADR 0008): the deterministic compact result. ---
    let oracle = c_beam_oracle(&otp_root, &ebins, &dir, &subject_path, "core");
    assert!(
        oracle.starts_with("{ok,dbgi_subject,erl_abstract_code,"),
        "C BEAM oracle did not produce the expected debug_info -> Core shape: {oracle:?}"
    );

    // --- DREAM run ---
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
        .expect("kernel boot must succeed before debug_info probe");

    let probe_bytes =
        std::fs::read(dir.join("dialyzer_debug_info_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower probe module");
    sched.register_module(Arc::new(module.clone()));

    // Helper: build the {Tag, FileCharlist} arg tuple.
    let tagged_arg = |sched: &Scheduler, tag: &str| -> Term {
        let tag_idx = sched.atom_table().intern(tag).expect("intern tag");
        Term::tuple(vec![
            Term::atom_indexed(tag_idx),
            charlist(&subject_path.to_string_lossy()),
        ])
    };

    // 1. debug_info -> core_v1 -> Core (the dialyzer headline path).
    let core_arg = tagged_arg(&sched, "core");
    let dream_core = term_to_string(&run_probe(&mut sched, &module, core_arg).expect(
        "beam_lib:chunks(F, [debug_info]) -> erl_abstract_code:debug_info(core_v1, ...) \
             must complete on DREAM",
    ));
    assert_eq!(
        dream_core, oracle,
        "DREAM's debug_info -> Core projection must match C BEAM's (ADR 0008). \
         DREAM={dream_core:?} C-BEAM={oracle:?}"
    );
    // Lock the concrete shape too, so a future regression that makes both sides
    // wrong the same way is still caught against the OTP-29.0.1 ground truth.
    // dbgi_subject exports identity/1 and pair/2 plus the auto module_info/0,1.
    assert_eq!(
        dream_core, "{ok,dbgi_subject,erl_abstract_code,7,dbgi_subject,[0,1,1,2]}",
        "the compact debug_info -> Core projection must match the OTP-29.0.1 ground truth"
    );

    // 2. abstract_code chunk shape (beam_lib resolves it internally via
    //    erl_abstract_code:debug_info(erlang_v1, ...) -- a distinct branch).
    let abstract_oracle = c_beam_oracle(&otp_root, &ebins, &dir, &subject_path, "abstract");
    let abstract_arg = tagged_arg(&sched, "abstract");
    let dream_abstract = term_to_string(
        &run_probe(&mut sched, &module, abstract_arg)
            .expect("beam_lib:chunks(F, [abstract_code]) must complete on DREAM"),
    );
    assert_eq!(
        dream_abstract, abstract_oracle,
        "DREAM's abstract_code projection must match C BEAM's (ADR 0008). \
         DREAM={dream_abstract:?} C-BEAM={abstract_oracle:?}"
    );
    assert_eq!(
        dream_abstract, "{ok,dbgi_subject,raw_abstract_v1,7}",
        "the abstract_code projection must match the OTP-29.0.1 ground truth"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
