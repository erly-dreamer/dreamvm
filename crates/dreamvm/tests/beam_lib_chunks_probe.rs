//! Probe: `beam_lib:chunks/2` reads chunk data from a real `.beam` *file* on
//! DREAM's code path (the streaming-file read path).
//!
//! ## What this proves (the release_handler R-series P2 gate, beam_lib half)
//!
//! The release machinery and `code:load_binary/3` lean on `beam_lib:chunks/2`
//! to extract chunk data (exports, attributes, abstract code) from `.beam`
//! files. When the argument is a *filename* (not an in-memory binary),
//! `beam_lib` streams the whole file in before parsing:
//!
//! ```erlang
//! open_file(FileName) ->
//!     {ok, Fd} = file:open(FileName, [read, raw, binary]),
//!     read_all(Fd, FileName, []).            %% loops file:read(Fd, 1 bsl 18)
//! read_all(Fd, FileName, Bins) ->
//!     case file:read(Fd, 1 bsl 18) of
//!         {ok, Bin} -> read_all(Fd, FileName, [Bin | Bins]);
//!         eof       -> ok = file:close(Fd), ...
//!     end.
//! ```
//! (`lib/stdlib/src/beam_lib.erl:1293-1313`).
//!
//! `[read, raw, binary]` routes `file:open` to `raw_file_io:open/2`
//! (`lib/kernel/src/file.erl` open/2 raw branch -> `raw_file_io.erl:36`
//! `prim_file:open/2`), bypassing `file_server_2`; the streaming
//! `file:read/2` and `file:close/1` then bottom out in DREAM's
//! `prim_file:read/2` + `prim_file:close/1` BIFs. This probe proves that whole
//! chain works for a real `.beam` file by asserting `beam_lib:chunks/2`
//! returns the module name plus its export list -- exactly what a `read_all`
//! over `prim_file:open`/`read`/`close` plus `ets`-backed chunk parsing must
//! produce.
//!
//! Both `beam_lib:chunks/2` entry shapes are exercised:
//! - filename input  -> the streaming `read_all` path (the P2 gate);
//! - binary input    -> the in-memory `open_file(Binary)` path (no file I/O),
//!   as a cross-check that the streamed bytes equal the in-memory bytes.
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/stdlib/src/beam_lib.erl:338-339` -- `chunks(File, Chunks)` ->
//!   `read_chunk_data/2`.
//! - `lib/stdlib/src/beam_lib.erl:1293-1313` -- `open_file/1` + `read_all/2`
//!   (the streaming-file read: `file:open([read,raw,binary])` + looped
//!   `file:read(Fd, 1 bsl 18)` + `file:close`).
//! - `lib/kernel/src/raw_file_io.erl:27-36` -- raw open -> `prim_file:open/2`.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. CI provisions mise; locally a
//! developer without `mise` sees a "skip" line and the test exits clean.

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
// Helpers (same shape as get_supervised_procs_probe.rs)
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

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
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
        name: "beam_lib_chunks_probe_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits. Budget covers the streaming
/// `file:open`/`read`/`close` loop, the ets-backed chunk parse, and the
/// gen_server round-trips a kernel-booted file path entails.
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
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly: beam_lib:chunks/2 did not \
                                complete (likely a streaming file:read deadlock)"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 2000000 slots".into())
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

/// Project the `{ok, {Module, [{exports, ExportList}]}}` reply to
/// `(module_name, sorted [(fun_atom, arity)])`. Panics on any other shape so
/// the failure mode is loud.
fn extract_module_and_exports(result: &Term) -> (String, Vec<(String, i64)>) {
    let ReprView::Tuple(outer) = result.view() else {
        panic!("beam_lib:chunks/2 must return an ok-tuple; got {result:?}");
    };
    assert_eq!(
        outer.len(),
        2,
        "expected {{ok, {{Module, Chunks}}}}: {result:?}"
    );
    match outer[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("beam_lib:chunks/2 returned a non-ok tag {other:?}: {result:?}"),
    }
    let ReprView::Tuple(inner) = outer[1].view() else {
        panic!("expected {{Module, Chunks}} inner tuple: {result:?}");
    };
    assert_eq!(inner.len(), 2, "expected {{Module, Chunks}}: {result:?}");
    let module = match inner[0].view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("module name must be an atom; got {other:?}"),
    };

    // inner[1] = [{exports, [{F, A}, ...]}]
    let mut chunks = inner[1].clone();
    let mut exports: Vec<(String, i64)> = Vec::new();
    loop {
        match chunks.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                if let ReprView::Tuple(pair) = head.view()
                    && pair.len() == 2
                    && matches!(pair[0].view(), ReprView::Atom(a) if a.atom().as_str() == "exports")
                {
                    let mut ex_list = pair[1].clone();
                    loop {
                        match ex_list.view() {
                            ReprView::Nil => break,
                            ReprView::Cons(eh, et) => {
                                if let ReprView::Tuple(fa) = eh.view()
                                    && fa.len() == 2
                                    && let ReprView::Atom(f) = fa[0].view()
                                    && let ReprView::Int(arity) = fa[1].view()
                                {
                                    exports.push((f.atom().as_str().to_owned(), arity));
                                }
                                ex_list = et.clone();
                            }
                            other => panic!("exports must be a proper list; got {other:?}"),
                        }
                    }
                }
                chunks = tail.clone();
            }
            other => panic!("chunks must be a proper list; got {other:?}"),
        }
    }
    exports.sort();
    (module, exports)
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `beam_lib:chunks/2` reads the exports chunk from a real `.beam` file (the
/// streaming-file path) and from the same bytes in memory, and both agree.
#[test]
fn beam_lib_chunks_reads_exports_from_real_beam_file() {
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

    let dir = unique_tmpdir("beam-lib-chunks");

    // The subject module whose .beam we read with beam_lib. Two exports with
    // distinct arities so the export list is non-trivial.
    compile(
        &erlc,
        &dir,
        "beam_lib_subject",
        "-module(beam_lib_subject).\n\
         -export([alpha/0, beta/2]).\n\
         alpha() -> ok.\n\
         beta(A, B) -> {A, B}.\n",
    );

    // Two probe entrypoints: one reads from a filename (streaming path), one
    // from an in-memory binary. Both call OTP's beam_lib:chunks/2 on DREAM.
    compile(
        &erlc,
        &dir,
        "beam_lib_chunks_probe",
        "-module(beam_lib_chunks_probe).\n\
         -export([run/1]).\n\
         %% run(File) for a filename charlist, or run(Bin) for raw .beam bytes.\n\
         run(FileOrBin) ->\n\
             beam_lib:chunks(FileOrBin, [exports]).\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    // Boot the kernel so file_server_2 + the file path are live (beam_lib's
    // raw-mode open bypasses file_server_2, but the kernel boot gives the most
    // faithful environment and matches the proven P0 probe shape).
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before beam_lib probe");

    let probe_bytes =
        std::fs::read(dir.join("beam_lib_chunks_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower probe module");
    sched.register_module(Arc::new(module.clone()));

    let subject_path = dir.join("beam_lib_subject.beam");
    let subject_bytes = std::fs::read(&subject_path).expect("read subject .beam");

    // 1. Streaming-file path: filename charlist input.
    let file_arg = charlist(&subject_path.to_string_lossy());
    let file_result = run_probe(&mut sched, &module, file_arg)
        .expect("beam_lib:chunks/2 on a filename must complete (streaming-file read path)");
    let (file_mod, file_exports) = extract_module_and_exports(&file_result);

    assert_eq!(
        file_mod, "beam_lib_subject",
        "beam_lib:chunks/2 must report the subject module name"
    );
    assert_eq!(
        file_exports,
        vec![
            ("alpha".to_owned(), 0),
            ("beta".to_owned(), 2),
            ("module_info".to_owned(), 0),
            ("module_info".to_owned(), 1),
        ],
        "beam_lib:chunks/2 must list the subject's exports (incl. auto module_info/{{0,1}})"
    );

    // 2. In-memory binary path (no file I/O): cross-check the streamed result
    //    equals reading the same bytes directly.
    let bin_arg = Term::binary(subject_bytes);
    let bin_result = run_probe(&mut sched, &module, bin_arg)
        .expect("beam_lib:chunks/2 on a binary must complete");
    let (bin_mod, bin_exports) = extract_module_and_exports(&bin_result);

    assert_eq!(
        (file_mod, file_exports),
        (bin_mod, bin_exports),
        "the streaming-file result must equal the in-memory-binary result"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
