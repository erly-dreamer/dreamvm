//! ADR 0015 C4 -- the real-`.beam` differential for the Chain-A file foundation.
//!
//! This is the differential anchor (ADR 0008) the `node-substrate-over-process-
//! table` design names as "the C4 guard": a committed `file_diff_oracle.erl`
//! fixture, compiled against the `mise.toml`-pinned OTP 29.0.5, is run on BOTH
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
//!   - `prim_file:read_handle_info/2` -- metadata for an open file after its
//!     directory entry is unlinked, projected to stable size, type, and link
//!     count fields (not host-specific inode numbers or timestamps).
//!   - `file:list_dir/1`        -- the directory entry set (sorted both sides).
//!   - `file:get_cwd/0`         -- the cwd shape (an `ok`-tagged charlist).
//!   - the error path           -- `enoent` (well-typed, absent path) vs
//!     `badarg` (a bad-typed name argument), the ordering the design calls out.
//!   - write-side iodata        -- byte integers are legal only as list heads;
//!     root/improper-tail integers reject while improper binary tails preserve
//!     exact byte order.
//!
//! # Why a live differential and not a hand-written expected term
//!
//! ADR 0008: the oracle is C BEAM, not a value typed from memory. We run the
//! identical `.beam` on OTP 29.0.5, capture `term_to_binary(Result)`, decode it
//! to a DREAM term, and compare it to DREAM's own result term. Comparing decoded
//! DREAM terms (not raw ETF bytes) is encoding-agnostic: OTP's and DREAM's
//! encoders may pick different-but-equal ETF tags (SMALL_INTEGER vs INTEGER,
//! STRING vs LIST), so structural `Term` equality is the right oracle, not byte
//! equality of the wire form.
//!
//! # Why through the full VM and not the BIF shim
//!
//! `crates/dreamvm-bif-file/tests/prim_file_bifs.rs` already covers the BIF
//! shims in isolation. This test exercises the `file:*` and `prim_file:*`
//! surfaces from a real `.beam`, through the booted kernel and interpreter
//! dispatch, so it proves the end-to-end path a loaded module observes -- the
//! C4 contract.
//!
//! # Skips when OTP is unavailable
//!
//! OTP discovery uses `DREAM_OTP_ROOT` or `erl` on `PATH`.
//!
//! OTP references (verified, no fabrication):
//!   - `lib/kernel/src/file.erl`        -- `read_file/1`, `read_file_info/2`
//!     (`{time, local|universal|posix}`), `list_dir/1`, `get_cwd/0`.
//!   - `lib/kernel/include/file.hrl`    -- `#file_info{}` field order.
//!   - `erts/preloaded/src/prim_file.erl` -- `read_info_1` time rendering.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ExitReason, ProcessStatus};
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::Term;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Pinned-toolchain discovery (mirrors file_io_server_probe.rs)
// ---------------------------------------------------------------------------

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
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
// Committed pinned-OTP fixture staging
// ---------------------------------------------------------------------------

/// Stage the committed `file_diff_oracle.beam`, generated by
/// `cargo xtask gen-fixtures` with the `mise.toml`-pinned OTP. Both OTP and
/// DREAM execute this exact blob, so the two halves cannot drift.
fn stage_fixture(out_dir: &Path) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures/file_diff_oracle.beam");
    assert!(
        source.is_file(),
        "committed fixture missing at {}",
        source.display()
    );
    let destination = out_dir.join("file_diff_oracle.beam");
    std::fs::copy(&source, &destination).expect("stage committed file_diff_oracle.beam");
    destination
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
    let erl = support::otp_executable(otp_root, "erl");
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
fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<Term, String> {
    const TRAP_PARK_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

    let mut consecutive_idle_drains = 0;
    let mut trap_park_started = None;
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
                sched.park_for_io_public(10);
                let has_trap_waiting = sched.test_resident_pids().into_iter().any(|pid| {
                    sched
                        .test_with_resident(&pid, |process| {
                            process.status == ProcessStatus::TrapWaiting
                        })
                        .unwrap_or(false)
                });
                if has_trap_waiting {
                    let started = trap_park_started.get_or_insert_with(std::time::Instant::now);
                    if started.elapsed() > TRAP_PARK_BUDGET {
                        return Err(
                            "file operation stayed parked in TrapWaiting for five seconds".into(),
                        );
                    }
                    std::thread::yield_now();
                    consecutive_idle_drains = 0;
                } else {
                    trap_park_started = None;
                    consecutive_idle_drains += 1;
                    if consecutive_idle_drains > 500 {
                        return Err("scheduler drained with no pending file trap: deadlock".into());
                    }
                }
            }
            _ => {
                consecutive_idle_drains = 0;
                trap_park_started = None;
            }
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
    let mut term = Term::nil();
    for &b in s.as_bytes().iter().rev() {
        term = Term::cons(Term::int(i64::from(b)), term);
    }
    term
}

// ---------------------------------------------------------------------------
// The differential
// ---------------------------------------------------------------------------

/// DREAM's `file:*` results must be structurally identical to OTP 29.0.5's on
/// the same on-disk inputs (ADR 0008). Any divergence in the boot-path-critical
/// shapes (read_file bytes, the three read_file_info time modes, list_dir,
/// get_cwd, open-unlinked handle metadata, the enoent-vs-badarg error ordering,
/// write-side iodata grammar) fails loud.
#[test]
fn dream_file_surface_matches_otp_29() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "OTP ebin dirs must be present");

    let sandbox = stage_sandbox();
    let beam_dir = sandbox.join("ebin");
    std::fs::create_dir_all(&beam_dir).expect("mkdir beam_dir");
    stage_fixture(&beam_dir);

    // The OTP oracle, decoded into a DREAM term.
    let otp = otp_oracle(&otp_root, &beam_dir, &sandbox);
    // The DREAM result.
    let dream = dream_result(&otp_root, &beam_dir, &ebins, &sandbox);

    assert_eq!(
        dream, otp,
        "DREAM file:* surface diverged from OTP 29.0.5.\n  DREAM: {dream:?}\n  OTP:   {otp:?}"
    );

    let _ = std::fs::remove_dir_all(&sandbox);
}
