//! ADR 0015 C4 -- the real-`.beam` differential for the Chain-A file foundation.
//!
//! This is the differential anchor (ADR 0008) the `node-substrate-over-process-
//! table` design names as "the C4 guard": a committed `file_diff_oracle.erl`
//! fixture, compiled against the `mise.toml`-pinned OTP 29.0.1, is run on BOTH
//! real OTP `erl` (the oracle) and the full DREAM VM, against the SAME on-disk
//! sandbox, and the returned term is asserted STRUCTURALLY EQUAL across the two.
//!
//! It pins the boot-path-critical `file:*` shapes -- the surface a real boot
//! (`erl_prim_loader`, `code`, `filename`) and the Chain-A consumers (rebar3 /
//! dialyzer / dets / mnesia / `file:path_consult`) lean on:
//!
//!   - `file:read_file/1`       -- whole-file binary round-trip.
//!   - `file:read_file_info/2`  -- ALL THREE `{time, T}` modes (`local` /
//!     `universal` render a `{{Y,Mo,D},{H,Mi,S}}` calendar tuple; `posix`
//!     renders a bare integer). The `{time, T}` shape is exactly what crosses
//!     the `erly_etf::Term` <-> `dreamvm_term::Term` boundary, the conversion-
//!     fidelity risk the design flags.
//!   - `file:list_dir/1`        -- the directory entry set (sorted both sides).
//!   - `file:get_cwd/0`         -- the cwd shape (an `ok`-tagged charlist).
//!   - the error path           -- `enoent` (well-typed, absent path) vs
//!     `badarg` (a bad-typed name argument), the ordering the design calls out.
//!
//! # Why a live differential and not a hand-written expected term
//!
//! ADR 0008: the oracle is C BEAM, not a value typed from memory. We run the
//! identical `.beam` on OTP 29.0.1, capture `term_to_binary(Result)`, decode it
//! to a DREAM term, and compare it to DREAM's own result term. Comparing decoded
//! DREAM terms (not raw ETF bytes) is encoding-agnostic: OTP's and DREAM's
//! encoders may pick different-but-equal ETF tags (SMALL_INTEGER vs INTEGER,
//! STRING vs LIST), so structural `Term` equality is the right oracle, not byte
//! equality of the wire form.
//!
//! # Why through the full VM and not the BIF shim
//!
//! `crates/dreamvm-bif-file/tests/prim_file_bifs.rs` already covers the BIF
//! shims in isolation. This test exercises the PUBLIC `file:*` API a real
//! `.beam` calls, through the booted kernel + the interp's `file:*` dispatch,
//! so it proves the end-to-end path a loaded module observes -- the C4 contract.
//!
//! # Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. CI provisions mise; a developer
//! without it sees a "SKIP" line and the test exits clean (the same gate the
//! `file_io_server_probe` test uses).
//!
//! OTP references (verified, no fabrication):
//!   - `lib/kernel/src/file.erl`        -- `read_file/1`, `read_file_info/2`
//!     (`{time, local|universal|posix}`), `list_dir/1`, `get_cwd/0`.
//!   - `lib/kernel/include/file.hrl`    -- `#file_info{}` field order.
//!   - `erts/preloaded/src/prim_file.erl` -- `read_info_1` time rendering.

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
use dreamvm_term::{Repr, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Pinned-toolchain discovery (mirrors file_io_server_probe.rs)
// ---------------------------------------------------------------------------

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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

// ---------------------------------------------------------------------------
// Sandbox staging -- identical on-disk inputs for OTP and DREAM
// ---------------------------------------------------------------------------

/// Stage the sandbox the fixture's `run/1` reads:
///   `<sandbox>/hello.txt`  -- the 10 bytes `BEAM lives`
///   `<sandbox>/sub/`       -- an empty subdir (a stable second `list_dir` entry)
fn stage_sandbox() -> PathBuf {
    let mut sandbox = std::env::temp_dir();
    sandbox.push(format!(
        "dreamvm-file-diff-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(sandbox.join("sub")).expect("mkdir sandbox/sub");
    std::fs::write(sandbox.join("hello.txt"), b"BEAM lives").expect("write hello.txt");
    sandbox
}

// ---------------------------------------------------------------------------
// Fixture compilation (live, against the pinned OTP erlc)
// ---------------------------------------------------------------------------

/// Compile `file_diff_oracle.erl` (the committed fixture source) with the pinned
/// erlc into `out_dir`, returning the `.beam` path. The committed `.beam` (under
/// `dreamvm-test-fixtures/fixtures/`, via the gen-fixtures pipeline) is the
/// provenance anchor; compiling live here keeps the oracle's `.beam` identical
/// to the one DREAM loads, so the two halves cannot drift.
fn compile_fixture(erlc: &Path, out_dir: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/sources/file_diff_oracle.erl");
    assert!(src.is_file(), "fixture source missing at {}", src.display());
    let status = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .arg(&src)
        .status()
        .expect("spawn erlc");
    assert!(
        status.success(),
        "erlc compilation of file_diff_oracle failed"
    );
    out_dir.join("file_diff_oracle.beam")
}

// ---------------------------------------------------------------------------
// The OTP oracle: run the fixture on real `erl`, capture term_to_binary(Result)
// ---------------------------------------------------------------------------

/// Run `file_diff_oracle:run(Sandbox)` on real OTP `erl` and return the result
/// term as ETF bytes (`term_to_binary/1`), decoded into a DREAM `Term`.
///
/// The result is emitted on stdout as a hex string so it survives the shell
/// boundary unmangled; we decode the hex, then `binary_to_term` it.
fn otp_oracle(otp_root: &Path, beam_dir: &Path, sandbox: &Path) -> Term {
    let erl = otp_root.join("bin/erl");
    let eval = format!(
        "Bin = term_to_binary(file_diff_oracle:run(\"{sandbox}\")), \
         io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().",
        sandbox = sandbox.display()
    );
    let output = Command::new(&erl)
        .arg("-noshell")
        .arg("-pa")
        .arg(beam_dir)
        .arg("-eval")
        .arg(&eval)
        .output()
        .expect("spawn erl oracle");
    assert!(
        output.status.success(),
        "OTP oracle erl failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("erl stdout utf8");
    let hex = stdout
        .lines()
        .last()
        .expect("erl emitted an oracle line")
        .trim();
    let etf = decode_hex(hex);
    dreamvm_etf::binary_to_term(&etf).expect("decode OTP oracle ETF into a DREAM term")
}

fn decode_hex(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string has even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

// ---------------------------------------------------------------------------
// The DREAM side: boot the kernel, run the fixture, capture the result term
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "file_diff_oracle_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits, returning its exit value (or the
/// failure description). Mirrors `file_io_server_probe`'s drive loop.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..500_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => return Ok(value),
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 10 {
                    return Err("scheduler drained continuously: deadlock".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry did not complete within 500_000 slots".into())
}

/// Boot the kernel (so `file`/`filename`/`prim_file`/`calendar` autoload from
/// the real OTP ebins on the code path), load the fixture, run
/// `file_diff_oracle:run(Sandbox)`, and return the result term.
fn dream_result(otp_root: &Path, beam_dir: &Path, ebins: &[PathBuf], sandbox: &Path) -> Term {
    let _ = otp_root;
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(beam_dir.to_path_buf());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);

    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot before file_diff_oracle");

    let beam_bytes =
        std::fs::read(beam_dir.join("file_diff_oracle.beam")).expect("read file_diff_oracle.beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower file_diff_oracle module");
    sched.register_module(Arc::new(module.clone()));

    // The single argument: the sandbox path as a charlist (a string literal in
    // Erlang is a list of integers).
    let sandbox_arg = charlist(sandbox.to_string_lossy().as_ref());
    let run_atom = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_atom,
            args: vec![sandbox_arg],
        },
        SpawnOpts::default(),
    );

    drive_to_exit(&mut sched, &entry).expect("DREAM file_diff_oracle:run/1 must complete")
}

/// Build a charlist `Term` (cons of small ints, nil tail) for a path string.
fn charlist(s: &str) -> Term {
    let mut term = Term(Repr::Nil);
    for &b in s.as_bytes().iter().rev() {
        term = Term(Repr::Cons(Box::new((Term(Repr::Int(i64::from(b))), term))));
    }
    term
}

// ---------------------------------------------------------------------------
// The differential
// ---------------------------------------------------------------------------

/// DREAM's `file:*` results must be structurally identical to OTP 29.0.1's on
/// the same on-disk inputs (ADR 0008). Any divergence in the boot-path-critical
/// shapes (read_file bytes, the three read_file_info time modes, list_dir,
/// get_cwd, the enoent-vs-badarg error ordering) fails loud.
#[test]
fn dream_file_surface_matches_otp_29() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = otp_root.join("bin/erlc");
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "OTP ebin dirs must be present");

    let sandbox = stage_sandbox();
    let beam_dir = sandbox.join("ebin");
    std::fs::create_dir_all(&beam_dir).expect("mkdir beam_dir");
    compile_fixture(&erlc, &beam_dir);

    // The OTP oracle, decoded into a DREAM term.
    let otp = otp_oracle(&otp_root, &beam_dir, &sandbox);
    // The DREAM result.
    let dream = dream_result(&otp_root, &beam_dir, &ebins, &sandbox);

    assert_eq!(
        dream, otp,
        "DREAM file:* surface diverged from OTP 29.0.1.\n  DREAM: {dream:?}\n  OTP:   {otp:?}"
    );

    let _ = std::fs::remove_dir_all(&sandbox);
}
