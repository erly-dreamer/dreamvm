//! Pinned-OTP differential for the ADR 0045 process-convergence semantics.
//!
//! These are the R1 "freeze semantic fixtures" artifacts of
//! `docs/plans/rust-beam-process-convergence.md`. They pin, against real OTP
//! 29.0.5, what "the applied code runs as the applying process" MEANS:
//! identity, one ordered mailbox, one process-local state authority, one
//! exception edge, fun identity and higher-order provenance, and the
//! application-shaped yielding/receiving targets.
//!
//! They are deliberately pure BEAM. A native process's apply is routed
//! through a transient helper today (`spawn_apply_trampoline`), and the
//! Rust-side record of that CURRENT behaviour lives in
//! `crates/dreamvm-host-runtime/tests/convergence_current_behaviour.rs`. The
//! two halves are the mismatch the plan wants visible: this file is the
//! contract, that file is where DREAM stands against it.
//!
//! Every fixture returns relations, counts and normalised shapes rather than
//! pids, refs or stacktrace locations, so a DREAM/OTP comparison is a
//! comparison of semantics rather than of representation.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm::Vm;
use dreamvm_code_server::CodePath;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

/// Marker prefix for the oracle's payload line.
///
/// An uncaught exception in a fixture's control child makes OTP's default
/// logger write a crash report, and under `-noshell` that report can share
/// the harness's output stream. Tagging the payload line means the oracle
/// reads its own result rather than whatever else the run printed.
const ORACLE_MARKER: &str = "DREAM-ORACLE-ETF:";

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures")
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "ETF hex must have even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("valid ETF hex byte"))
        .collect()
}

/// Run `Module:run/0` (or `run/N` with the given literal argument source) on
/// the pinned OTP release and decode its `term_to_binary/1` result.
fn otp_oracle(call: &str) -> EtfTerm {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    // `require_canonical_beam` is what stops the "oracle" from silently being
    // DREAM's own `erl` shim resolved from PATH.
    otp.require_pinned_version()
        .expect("oracle must be the pinned OTP release");
    otp.require_canonical_beam()
        .expect("oracle must be canonical C BEAM, not a DREAM shim");
    let erl = otp.executable("erl").expect("pinned erl must exist");

    let eval = format!(
        "Bin = term_to_binary({call}), \
         io:format(\"~s~s~n\", [\"{ORACLE_MARKER}\", binary:encode_hex(Bin)]), \
         halt()."
    );
    let output = Command::new(erl)
        .arg("-noshell")
        .arg("-boot")
        .arg("no_dot_erlang")
        // Append, never prepend: a fixture must not shadow an OTP module.
        .arg("-pz")
        .arg(fixtures_dir())
        .arg("-eval")
        .arg(&eval)
        .output()
        .expect("run pinned OTP oracle");
    assert!(
        output.status.success(),
        "OTP oracle failed for {call}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(ORACLE_MARKER))
        .unwrap_or_else(|| panic!("OTP oracle emitted no marked ETF line for {call}:\n{stdout}"));
    let decoded = dreamvm_etf::binary_to_term(&decode_hex(hex)).expect("decode OTP oracle ETF");
    dreamvm_etf::dream_to_etf(&decoded).expect("OTP result projects to ETF")
}

/// Run the same fixture inside DREAM.
///
/// The pinned OTP ebins are on the code path so callees the fixtures reach
/// (`lists`, `code`) lazy-load exactly as they do under `erl -pz`. The entry
/// module itself is still loaded explicitly: lazy load covers callees, not the
/// process's entry point.
fn dream_result(fixture: &str, function: &str) -> EtfTerm {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let otp_ebins = otp.ebin_dirs().expect("pinned OTP code path must exist");

    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(otp_ebins));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(fixture))
        .unwrap_or_else(|error| panic!("{fixture}.beam must load: {error}"));
    selected_value::into_etf(
        vm.run_scheduled(fixture, function, &[])
            .unwrap_or_else(|error| panic!("{fixture}:{function} must complete on DREAM: {error}")),
    )
}

fn assert_matches_otp(fixture: &str, call: &str, note: &str) {
    assert_matches_otp_except(fixture, call, note, &[]);
}

/// Compare DREAM against the pinned-OTP oracle row by row.
///
/// Each fixture returns a tuple of `{Label, Value}` pairs, so a divergence
/// names itself. `recorded_divergences` lists the labels where DREAM is KNOWN
/// to differ today; each is registered in
/// `docs/reference/otp-parity-gaps.md`. Those rows are asserted to still
/// differ rather than skipped, so closing the gap fails this test and forces
/// the register row to be retired with the fix. Every other row must match
/// exactly.
fn assert_matches_otp_except(
    fixture: &str,
    call: &str,
    note: &str,
    recorded_divergences: &[(&str, &str)],
) {
    let expected = otp_oracle(call);
    let actual = dream_result(fixture, "run");
    if recorded_divergences.is_empty() {
        assert_eq!(
            actual, expected,
            "{fixture} diverged from pinned OTP 29.0.5.\n{note}\n--- OTP ---\n{expected:?}\n\
             --- DREAM ---\n{actual:?}"
        );
        return;
    }

    let expected_rows = labelled_rows(&expected, fixture, "OTP");
    let actual_rows = labelled_rows(&actual, fixture, "DREAM");
    assert_eq!(
        actual_rows.len(),
        expected_rows.len(),
        "{fixture} returned a different number of rows on DREAM ({}) than on \
         pinned OTP ({})",
        actual_rows.len(),
        expected_rows.len()
    );

    for ((actual_label, actual_value), (expected_label, expected_value)) in
        actual_rows.iter().zip(expected_rows.iter())
    {
        assert_eq!(
            actual_label, expected_label,
            "{fixture} row order diverged: DREAM {actual_label:?} vs OTP {expected_label:?}"
        );
        match recorded_divergences
            .iter()
            .find(|(label, _)| label == actual_label)
        {
            Some((_, register_note)) => assert_ne!(
                actual_value, expected_value,
                "{fixture} row {actual_label:?} now MATCHES pinned OTP. That is good \
                 news: retire its row from docs/reference/otp-parity-gaps.md and drop \
                 it from this test's recorded divergences.\nRegistered as: {register_note}"
            ),
            None => assert_eq!(
                actual_value, expected_value,
                "{fixture} row {actual_label:?} diverged from pinned OTP 29.0.5.\n{note}\n\
                 --- OTP ---\n{expected_value:?}\n--- DREAM ---\n{actual_value:?}"
            ),
        }
    }
}

/// Split a `{{Label, Value}, ...}` fixture result into its labelled rows.
fn labelled_rows(term: &EtfTerm, fixture: &str, side: &str) -> Vec<(String, EtfTerm)> {
    let EtfTerm::Tuple(rows) = term else {
        panic!("{fixture} ({side}) must return a tuple of labelled rows, got {term:?}")
    };
    rows.iter()
        .map(|row| {
            let EtfTerm::Tuple(pair) = row else {
                panic!("{fixture} ({side}) row must be a 2-tuple, got {row:?}")
            };
            assert_eq!(pair.len(), 2, "{fixture} ({side}) row must be a 2-tuple");
            let EtfTerm::Atom(label) = &pair[0] else {
                panic!("{fixture} ({side}) row label must be an atom, got {row:?}")
            };
            (label.as_str().to_owned(), pair[1].clone())
        })
        .collect()
}

/// Semantic evidence row: "Applying identity".
///
/// An apply, a local fun, an external fun, a nested higher-order call and a
/// fun RECEIVED from another process all execute as the calling process; a
/// spawn does not. The last two rows are what stop this from being satisfied
/// vacuously: `received_fun_runs_as_receiver` is the higher-order provenance
/// rule, and `separate_process_differs` is the control that a conforming
/// implementation cannot pass by collapsing every process into one.
#[test]
fn apply_identity_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_apply_identity",
        "convergence_apply_identity:run()",
        "Every relation must be `true`: an apply is a call in the current \
         process, and only spawn creates a new identity.",
    );
}

/// Semantic evidence rows: "Mailbox Rust to BEAM", "Mailbox BEAM to Rust" and
/// the receive half of "Selective receive and priority".
///
/// One ordered queue and one receive cursor across the apply boundary:
/// messages queued before the apply are consumed by the applied code, a
/// self-send inside the apply is the caller's next eligible message,
/// `message_queue_len` read inside reports the caller's queue, and a
/// selective receive's save position survives an apply issued between the
/// selective receive and the receive of the skipped messages.
#[test]
fn apply_mailbox_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_apply_mailbox",
        "convergence_apply_mailbox:run()",
        "A split mailbox shows up here as a 0 queue length inside the apply, \
         a lost self-send, or a reordered FIFO list.",
    );
}

/// Semantic evidence row: "Dictionary and flags".
///
/// The applied code reads the caller's dictionary, its writes are retained by
/// the caller, `erase/1` and `get_keys/0` agree across the boundary, and a
/// process flag set inside the apply is the caller's flag with no stale
/// native cache in between.
#[test]
fn apply_process_local_state_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_apply_pdict",
        "convergence_apply_pdict:run()",
        "A transient-helper apply reads `undefined` for every key and loses \
         every write when the helper exits.",
    );
}

/// Semantic evidence row: "Exception and panic".
///
/// Class, reason and `catch` shape cross the apply boundary, and -- the
/// decisive observation -- the CALLER's own frame is present in the
/// stacktrace, which is only true when the raise unwound the caller's stack.
/// The `separate_process_exit` row is the control: a failure in another
/// process reports that process's stack, not this one's.
#[test]
fn apply_exception_identity_matches_pinned_otp() {
    assert_matches_otp_except(
        "convergence_apply_exception",
        "convergence_apply_exception:run()",
        "`caller_frame_present` is the row that distinguishes \"unwound my \
         stack\" from \"forwarded someone else's death\".",
        // A malformed MFA is the one row that differs: OTP's apply/3 pushes an
        // {erlang, apply, [M, F, A]} frame before raising badarg, DREAM raises
        // from the caller's frame. Class and reason already match; only the
        // top stacktrace frame differs. Registered in
        // docs/reference/otp-parity-gaps.md.
        &[(
            "badarg_bad_mfa",
            "erlang:apply/3's badarg omits OTP's {erlang, apply, [M, F, A]} \
             stacktrace frame",
        )],
    );
}

/// Semantic evidence rows: the identity halves of "Local fun" and
/// "External fun", plus the design's higher-order provenance rule.
///
/// Includes OTP 27+'s creator normalisation: `erlang:fun_info(Fun, pid)`
/// reports the local `init` process for every local fun, so a captured
/// creator grants no execution identity and cannot be used as one.
/// `uniq`/`new_uniq`/`index`/`new_index` are compared directly because both
/// VMs read the same committed FunT chunk.
#[test]
fn fun_identity_matches_pinned_otp() {
    assert_matches_otp_except(
        "convergence_fun_identity",
        "convergence_fun_identity:run()",
        "A fun_info key set that differs from OTP's is a fun-representation \
         divergence. `uniq`, `new_uniq`, `index` and `new_index` come from the \
         same committed FunT chunk on both VMs, so they must be identical.",
        // DREAM returns OTP's `erts_init_process_id` CONSTANT (<0.0.0>) for a
        // local fun's creator, which is the right value on OTP because init is
        // the first process spawned there. DREAM's boot does not place `init`
        // at <0.0.0>, so the reported creator is a dead pid instead of the live
        // init process. Registered in docs/reference/otp-parity-gaps.md.
        &[
            (
                "local_creator",
                "erlang:fun_info(Fun, pid) reports a dead <0.0.0> rather than \
                 DREAM's live init process",
            ),
            (
                "received_creator",
                "erlang:fun_info(Fun, pid) reports a dead <0.0.0> rather than \
                 DREAM's live init process",
            ),
        ],
    );
}

/// Semantic evidence row: the PRIORITY half of "Selective receive and
/// priority".
///
/// OTP 28 gives a process a second arrival class that jumps ahead of
/// everything already queued. DREAM's ordering is already exact, including the
/// two-sided opt-in rule (a plain send to a priority alias is ordinary; only
/// `erlang:send(Alias, Msg, [priority])` is not), selective-receive
/// preference, and the drop of a priority send to a deactivated alias.
///
/// One row is registered as divergent: `process_info(P, priority_messages)`
/// reports `false` on DREAM after a priority alias is created, so the
/// introspection that describes the second arrival class is missing even
/// though the class itself works. That matters for convergence because ADR
/// 0045 requires standard introspection to observe ONE logical queue; an
/// arrival class invisible to `process_info` cannot be reconciled with a Rust
/// receiver's view of the same queue.
#[test]
fn priority_message_semantics_match_pinned_otp_except_the_registered_flag() {
    assert_matches_otp_except(
        "convergence_priority_messages",
        "convergence_priority_messages:run()",
        "Ordering rows are the load-bearing ones: both sides must opt in, and \
         a priority message jumps messages ALREADY queued, not just later ones.",
        &[(
            "flag_after_alias",
            "process_info(P, priority_messages) stays false after alias([priority])",
        )],
    );
}

/// R1 item 3: the application-shaped mixed target.
///
/// Identity, retained dictionary state and mailbox survive a voluntary yield,
/// a forced collection and a receive; and the served-process control answers
/// from a DIFFERENT process, which is the semantic label R1 item 5 requires
/// to stay distinct from the same-pid rows.
#[test]
fn mixed_target_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_mixed_target",
        "convergence_mixed_target:run()",
        "These are the same exports the Rust-side native loop calls, so a \
         divergence here invalidates that evidence too.",
    );
}
