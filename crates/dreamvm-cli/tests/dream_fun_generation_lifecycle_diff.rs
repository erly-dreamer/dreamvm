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
/// DREAM used to abort the whole VM here: `code:purge/1` with a process parked
/// inside the old generation dropped the generation without moving the process
/// off it, and the next dispatch faulted. That is fixed -- the purge returns
/// `true`, the lingerer is killed, both dormant-fun holders survive, and every
/// structural row of the contract now matches OTP.
///
/// Two FUN-RESOLUTION rows still diverge, and both are the registered
/// dormant-local-fun gap seen from the purge side: DREAM resolves a local fun
/// by module and generated function name at invocation instead of holding an
/// exact generation identity, so a fun whose own generation was purged is
/// silently re-resolved against the surviving one, and a fun whose generation
/// was merely `delete`d can no longer be found at all. A third row diverges for
/// a different, narrower reason -- when NO generation of the module is current,
/// OTP reaches `error_handler:undefined_lambda/3` and raises `undef` where
/// DREAM raises `badfun`. Both are registered in
/// `docs/reference/otp-parity-gaps.md`.
///
/// The divergent rows are asserted to STILL diverge rather than skipped, so
/// closing either gap fails this test and forces its register row to retire
/// with the fix. Everything else is compared row for row.
#[test]
fn hard_purge_contract_matches_pinned_otp_except_the_registered_fun_gaps() {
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
    let expected: Vec<String> = expected.into_iter().map(strip_layout).collect();
    let otp_rows: Vec<String> = otp.rows.iter().map(|row| strip_layout(row)).collect();
    assert_eq!(
        otp_rows, expected,
        "pinned OTP 29.0.5 hard-purge contract changed. This is the reference \
         ADR 0045's R5 package has to satisfy; re-derive it before editing."
    );

    let dream = run_dream(&otp_root, "print_purge");
    // The retired abort. DREAM used to take the VM down before printing a
    // single row, so the terminal is asserted first and on its own: a
    // regression there would otherwise surface as a confusing empty-row diff.
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM must survive `code:purge/1` with a process lingering in the \
         purged generation:\n{}",
        dream.stderr
    );

    // REGISTERED DIVERGENCES, by row tag. Every other row must match OTP.
    const REGISTERED_DIVERGENCES: [&str; 3] =
        ["after_hard_purge", "after_delete", "after_final_purge"];
    let split = |rows: &[String]| -> (Vec<String>, Vec<(String, String)>) {
        let mut kept = Vec::new();
        let mut divergent = Vec::new();
        for row in rows {
            match row.split_once('|') {
                Some((tag, _)) if REGISTERED_DIVERGENCES.contains(&tag) => {
                    divergent.push((tag.to_string(), strip_layout(row)));
                }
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
        "hard-purge contract (excluding the registered fun-resolution rows)",
    );

    // Each registered row must still differ, so closing a gap fails here and
    // retires its register row with the fix.
    assert_eq!(
        dream_divergent.len(),
        REGISTERED_DIVERGENCES.len(),
        "DREAM did not produce every registered row:\n{dream_divergent:#?}"
    );
    for ((otp_tag, otp_row), (dream_tag, dream_row)) in otp_divergent.iter().zip(&dream_divergent) {
        assert_eq!(otp_tag, dream_tag, "row order diverged between the engines");
        assert_ne!(
            dream_row, otp_row,
            "DREAM's `{dream_tag}` row now matches OTP. That is good news: retire \
             the matching row from docs/reference/otp-parity-gaps.md and fold \
             `{dream_tag}` back into the row-for-row comparison above."
        );
    }

    // ... and each must still differ in the SHAPE the register row describes,
    // so a change of shape forces re-characterisation rather than passing.
    let dream_by_tag = |tag: &str| -> String {
        dream_divergent
            .iter()
            .find(|(row_tag, _)| row_tag == tag)
            .map(|(_, row)| row.clone())
            .unwrap_or_else(|| panic!("DREAM transcript must carry a `{tag}` row"))
    };
    // Generation identity, seen twice. A local fun captured from generation 1
    // is re-resolved against generation 2 after generation 1 is purged; a local
    // fun captured from generation 2 cannot be found once generation 2 is
    // `delete`d, where OTP keeps calling the deleted-but-loaded code.
    assert_eq!(
        dream_by_tag("after_hard_purge"),
        strip_layout(
            "after_hard_purge|{{local_fun_holder_alive,true},{external_fun_holder_alive,true},\
             {stale_local_fun_call,{value,{local_from_generation,2}}},\
             {external_fun_call,{value,2}},{direct_call,{value,2}}}"
        ),
        "DREAM's registered local-fun generation divergence changed shape on the \
         purge side. Re-characterise it before updating this expectation."
    );
    assert_eq!(
        dream_by_tag("after_delete"),
        strip_layout(
            "after_delete|{{direct_call,{error,undef}},\
             {local_fun_call,{error,{badfun,fun_term}}},\
             {external_fun_call,{error,undef}},{module_loaded,false}}"
        ),
        "DREAM's registered local-fun generation divergence changed shape on the \
         delete side. Re-characterise it before updating this expectation."
    );
    // The narrower error-taxonomy row: no generation of the module is current,
    // so OTP takes the `undefined_lambda/3` path and raises `undef`.
    assert_eq!(
        dream_by_tag("after_final_purge"),
        strip_layout(
            "after_final_purge|{{local_fun_holder_alive,true},\
             {stale_local_fun_call,{error,{badfun,fun_term}}},\
             {external_fun_call,{error,undef}},{direct_call,{error,undef}},\
             {module_loaded,false}}"
        ),
        "DREAM's registered local-fun `badfun`-for-`undef` divergence changed \
         shape. Re-characterise it before updating this expectation."
    );
}

/// Drop the source-layout whitespace a wrapped string literal carries, so the
/// expectations above can be written across lines and still compare against a
/// single transcript row. `~w` output contains no spaces of its own.
fn strip_layout(row: &str) -> String {
    row.split_whitespace().collect()
}
