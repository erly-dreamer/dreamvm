//! Pinned-OTP differential for local-fun generation identity, reload, purge
//! and the stale-fun edges.
//!
//! This is the code-lifetime half of the R1 "freeze semantic fixtures" package
//! in `docs/plans/rust-beam-process-convergence.md`. ADR 0045's design
//! requires a local fun to retain EXACT generation identity while dormant and
//! to acquire a callable-generation lease at invocation, while an external
//! `fun M:F/A` resolves the LATEST exported generation. Those rules are only
//! meaningful against real pinned-OTP behaviour, which this test establishes.
//!
//! It runs through the CLI rather than the in-process `Vm` because the probe
//! needs a real `code` server (`code:load_binary/3`, `soft_purge/1`,
//! `purge/1`, `delete/1`), which is OTP bytecode rather than a DREAM BIF.
//!
//! Both generations declare `-module(convergence_fun_gen)` but are committed
//! as `convergence_fun_gen_v1.beam` / `convergence_fun_gen_v2.beam`, so there
//! is no `convergence_fun_gen.beam` for either VM to autoload. Every
//! generation transition in the probe is an explicit `code:load_binary/3`.

use std::path::{Path, PathBuf};
use std::process::Command;

mod support;

use support::{assert_result_lines_match, dream_bin, otp_root, result_lines, tool_bin};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures")
}

fn probe_eval(entry: &str, fixtures: &Path) -> String {
    format!(
        "convergence_fun_lifecycle:{entry}(\"{dir}/convergence_fun_gen_v1.beam\", \
         \"{dir}/convergence_fun_gen_v2.beam\"), halt().",
        dir = fixtures.display()
    )
}

struct Transcript {
    rows: Vec<String>,
    stderr: String,
    status: Option<i32>,
}

fn run_otp(otp_root: &Path, entry: &str) -> Transcript {
    let fixtures = fixtures_dir();
    // Run from a scratch directory: an aborting VM writes its crashdump into
    // the working directory, and the purge probe below deliberately aborts
    // DREAM. Without this the test would drop `erl_crash.dump` files into the
    // crate root on every run, and one of those names is a committed fixture.
    let scratch = tempfile::tempdir().expect("create probe scratch directory");
    let output = Command::new(tool_bin(otp_root, "erl"))
        .current_dir(scratch.path())
        .arg("-noshell")
        .arg("-boot")
        .arg("no_dot_erlang")
        .arg("-pz")
        .arg(&fixtures)
        .arg("-eval")
        .arg(probe_eval(entry, &fixtures))
        .output()
        .expect("run pinned OTP fun-lifecycle probe");
    Transcript {
        rows: result_lines(&String::from_utf8_lossy(&output.stdout)),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        status: output.status.code(),
    }
}

fn run_dream(otp_root: &Path, entry: &str) -> Transcript {
    let fixtures = fixtures_dir();
    let scratch = tempfile::tempdir().expect("create probe scratch directory");
    let output = Command::new(dream_bin())
        .current_dir(scratch.path())
        .arg("erl")
        .arg("-noshell")
        .arg("-pz")
        .arg(&fixtures)
        .arg("-eval")
        .arg(probe_eval(entry, &fixtures))
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run DREAM fun-lifecycle probe");
    Transcript {
        rows: result_lines(&String::from_utf8_lossy(&output.stdout)),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        status: output.status.code(),
    }
}

/// The reload half: what a local fun, an external fun and a direct call
/// resolve to after a second generation is loaded, who counts as "running old
/// code", and when a soft purge is refused.
///
/// Exactly one row diverges on DREAM today and it is registered in
/// `docs/reference/otp-parity-gaps.md`: a dormant LOCAL fun created by
/// generation 1 resolves against generation 2 after the reload, where OTP
/// keeps calling the generation that created it. That is the single most
/// load-bearing row for ADR 0045's R5 package, because "acquire an exact
/// callable-generation execution lease at every local-fun invocation" is
/// exactly the mechanism DREAM does not have yet.
///
/// The divergent row is asserted to STILL diverge rather than skipped, so
/// closing the gap fails this test and forces the register row to retire with
/// the fix.
#[test]
fn local_fun_reload_generation_semantics_match_pinned_otp_except_the_registered_gap() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let otp = run_otp(&otp_root, "print_reload");
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP fun-lifecycle probe failed:\n{}",
        otp.stderr
    );

    // Assert the OTP contract directly before comparing implementations, so a
    // silently-changed oracle cannot make this test vacuous.
    assert!(
        otp.rows.contains(
            &"after_reload|{{value,{local_from_generation,1}},{value,2},{value,2}}".to_string()
        ),
        "pinned OTP must keep a dormant local fun on its creating generation \
         while the external fun and a direct call follow the latest:\n{:#?}",
        otp.rows
    );
    assert!(
        otp.rows.contains(
            &"check_process_code_after_reload|{{dormant_local_fun_holder,false},\
              {external_fun_holder,false},{lingering_in_old_code,true},{self,false}}"
                .to_string()
        ),
        "pinned OTP must count only a process EXECUTING old code, never a \
         dormant fun holder:\n{:#?}",
        otp.rows
    );

    let dream = run_dream(&otp_root, "print_reload");
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM fun-lifecycle reload probe failed:\n{}",
        dream.stderr
    );

    // REGISTERED DIVERGENCE: DREAM resolves a dormant local fun against the
    // latest loaded generation. Everything else must match row for row.
    const REGISTERED_DIVERGENCE: &str = "after_reload";
    let split = |rows: &[String]| -> (Vec<String>, Option<String>) {
        let mut kept = Vec::new();
        let mut divergent = None;
        for row in rows {
            match row.split_once('|') {
                Some((tag, _)) if tag == REGISTERED_DIVERGENCE => divergent = Some(row.clone()),
                _ => kept.push(row.clone()),
            }
        }
        (kept, divergent)
    };
    let (otp_kept, otp_divergent) = split(&otp.rows);
    let (dream_kept, dream_divergent) = split(&dream.rows);

    assert_result_lines_match(
        &dream_kept,
        &otp_kept,
        &dream.stderr,
        "local-fun reload semantics (excluding the registered after_reload gap)",
    );

    let otp_divergent = otp_divergent.expect("OTP transcript must carry an after_reload row");
    let dream_divergent = dream_divergent.expect("DREAM transcript must carry an after_reload row");
    assert_ne!(
        dream_divergent, otp_divergent,
        "DREAM now keeps a dormant local fun on its creating generation. That is \
         good news: retire the local-fun generation row from \
         docs/reference/otp-parity-gaps.md and fold `after_reload` back into the \
         row-for-row comparison above."
    );
    assert_eq!(
        dream_divergent, "after_reload|{{value,{local_from_generation,2}},{value,2},{value,2}}",
        "DREAM's registered local-fun generation divergence changed shape. \
         Re-characterise it before updating this expectation; the register row \
         describes the previous shape."
    );
}

/// The purge half: a hard purge must kill the process lingering in the purged
/// generation, leave dormant-fun holders alive, and turn a retained local fun
/// into `badfun` (another generation is current) or `undef` (none is).
///
/// DREAM cannot reach any of it today: `code:purge/1` while a process is
/// parked inside the old generation aborts the whole VM with an interpreter
/// fault, and the faulting process is the boot-eval driver rather than the
/// lingering process. Registered in `docs/reference/otp-parity-gaps.md`.
///
/// The test pins the OTP contract in full, then records DREAM's current
/// terminal. When the crash is fixed this test fails and the DREAM side can be
/// promoted to the same row-for-row comparison as the reload half.
#[test]
fn hard_purge_contract_is_pinned_and_dreams_current_abort_is_recorded() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let otp = run_otp(&otp_root, "print_purge");
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP fun-purge probe failed:\n{}",
        otp.stderr
    );
    let expected: Vec<&str> = vec![
        "hard_purge_result|true",
        "lingerer_terminal|killed",
        "after_hard_purge|{{local_fun_holder_alive,true},{external_fun_holder_alive,true},\
         {stale_local_fun_call,{error,{badfun,fun_term}}},{external_fun_call,{value,2}},\
         {direct_call,{value,2}}}",
        "delete_result|true",
        "after_delete|{{direct_call,{error,undef}},\
         {local_fun_call,{value,{local_from_generation,2}}},\
         {external_fun_call,{error,undef}},{module_loaded,false}}",
        "final_purge_result|false",
        "after_final_purge|{{local_fun_holder_alive,true},{stale_local_fun_call,{error,undef}},\
         {external_fun_call,{error,undef}},{direct_call,{error,undef}},{module_loaded,false}}",
    ];
    let expected: Vec<String> = expected
        .into_iter()
        .map(|row| row.split_whitespace().collect::<String>())
        .collect();
    let otp_rows: Vec<String> = otp
        .rows
        .iter()
        .map(|row| row.split_whitespace().collect::<String>())
        .collect();
    assert_eq!(
        otp_rows, expected,
        "pinned OTP 29.0.5 hard-purge contract changed. This is the reference \
         ADR 0045's R5 package has to satisfy; re-derive it before editing."
    );

    let dream = run_dream(&otp_root, "print_purge");

    // RECORDED CURRENT BEHAVIOUR, not the endpoint. DREAM aborts before it can
    // print any row. The panic text varies between runs (an out-of-range
    // instruction pointer one run, a get_tuple_element type fault the next),
    // which is itself part of the finding, so only the terminal is asserted.
    assert_ne!(
        dream.status,
        Some(0),
        "DREAM now survives `code:purge/1` with a process lingering in the \
         purged generation. That is good news: retire the purge row from \
         docs/reference/otp-parity-gaps.md and compare this probe row for row \
         against the OTP contract above.\n--- DREAM stdout rows ---\n{:#?}",
        dream.rows
    );
    assert!(
        dream.rows.is_empty(),
        "DREAM produced hard-purge rows it was not expected to reach. \
         Re-characterise the gap before updating this expectation.\n{:#?}",
        dream.rows
    );
    assert!(
        dream.stderr.contains("interpreter fault"),
        "DREAM's purge terminal changed shape; the register row describes an \
         interpreter fault. Re-characterise before updating.\n{}",
        dream.stderr
    );
}
