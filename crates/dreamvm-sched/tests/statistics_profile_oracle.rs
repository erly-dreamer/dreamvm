#![cfg(feature = "beam")]

//! Differential oracle: `erlang:statistics(garbage_collection | io)` +
//! `erlang:system_profile/2` message shapes (v0.6 observability).
//!
//! # Purpose
//!
//! Pins the OTP 29.0.5 observable SHAPES the observability surface must
//! reproduce, driven through the full VM stack (`Harness::run_scheduled`):
//!
//! - `statistics(garbage_collection)` -> `{NumGcs, WordsReclaimed, 0}` -- a
//!   3-tuple whose third element is always 0, with node-wide monotone counters.
//! - `statistics(io)` -> `{{input, In}, {output, Out}}` -- the nested-tuple
//!   shape with `input` / `output` tag atoms and non-negative byte counts.
//! - `system_profile(Self, [runnable_procs])` -> `{profile, Pid, Activity,
//!   Where, Ts}` -- a 5-tuple led by `profile` with an `active`/`inactive`
//!   activity atom, delivered to the registered profiler process.
//!
//! # OTP authority
//!
//!   `erts/emulator/beam/erl_bif_info.c::statistics_1`
//!     (`am_garbage_collection`: `{NumGcs, WordsReclaimed, 0}`; `am_io`:
//!     `{{input, BytesIn}, {output, BytesOut}}`).
//!   `erts/emulator/beam/erl_trace.c::profile_runnable_proc`
//!     (`{profile, Pid, Status, Where, Ts}`, TUPLE5).
//!
//! OTP 29.0.5 captured reference (informational, in
//! `oracles/statistics_profile_oracle.toml`):
//!   statistics(garbage_collection) -> {352,430476,0} then {375,830898,0}
//!   statistics(io)                 -> {{input,50},{output,11}}
//!   system_profile sample          -> {profile,<0.84.0>,active,{erlang,apply,2},
//!                                       {1781,312433,643368}}
//!
//! # ADR 0008
//!
//! Real `.beam` fixture (`statistics_profile_probe`) compiled against the
//! mise-pinned OTP; the test asserts DREAM's output matches the OTP shapes
//! entry-by-entry. Exact counter values are NOT asserted (node-wide,
//! timing-dependent; DREAM's port-I/O word/byte scope differs from OTP's
//! allocator walk -- documented in the dreamvm-gc / dreamvm-port accounting
//! modules). Shapes and invariants are exact.

use dreamvm_test_harness::Harness;
use erly_etf::Term;

/// Run a zero-arity function of the `statistics_profile_probe` fixture through
/// the scheduler and return its result term.
fn run_probe(func: &str) -> Term {
    let func = func.to_owned();
    let outcome = std::thread::Builder::new()
        .name("statistics-profile-probe".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let mut harness = Harness::new();
            harness
                .load_fixture("statistics_profile_probe")
                .expect("statistics_profile_probe fixture must load cleanly");
            let value = harness
                .run_scheduled("statistics_profile_probe", &func, &[])
                .expect_ok();
            dreamvm_etf::owned_to_etf(value).expect("project exact selected probe result")
        })
        .expect("spawn BEAM interpreter thread")
        .join();
    match outcome {
        Ok(result) => result,
        Err(incident) => std::panic::resume_unwind(incident),
    }
}

/// Extract a non-negative integer from a portable result boundary.
fn expect_non_neg_int(term: &Term, label: &str) -> i64 {
    let n = match term {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        Term::BigInt(n) => {
            assert_eq!(
                n.sign,
                erly_etf::Sign::Positive,
                "{label} must be non-negative"
            );
            let mut bytes = [0; 8];
            assert!(
                n.digits.len() <= bytes.len(),
                "{label} must fit the original i64 result bound"
            );
            bytes[..n.digits.len()].copy_from_slice(&n.digits);
            i64::try_from(u64::from_le_bytes(bytes)).expect("original i64 result bound")
        }
        other => panic!("{label} must be an integer, got: {other:?}"),
    };
    assert!(n >= 0, "{label} must be non-negative, got {n}");
    n
}

fn atom_str(term: &Term) -> Option<String> {
    match term {
        Term::Atom(a) => Some(a.as_str().to_string()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// statistics(garbage_collection) -> {NumGcs, WordsReclaimed, 0}
// ---------------------------------------------------------------------------

/// The shape is a 3-tuple and the third element is always 0 (OTP hard-codes
/// it). Asserted for both the before and after snapshots.
#[test]
fn statistics_garbage_collection_is_3_tuple_with_zero_third() {
    let result = run_probe("gc_shape");
    let (before, after) = match &result {
        Term::Tuple(elems) if elems.len() == 2 => (elems[0].clone(), elems[1].clone()),
        other => panic!("gc_shape/0 must return {{Before, After}}, got: {other:?}"),
    };

    for (label, snap) in [("before", &before), ("after", &after)] {
        match snap {
            Term::Tuple(e) if e.len() == 3 => {
                expect_non_neg_int(&e[0], &format!("gc {label} NumGcs"));
                expect_non_neg_int(&e[1], &format!("gc {label} WordsReclaimed"));
                let third = expect_non_neg_int(&e[2], &format!("gc {label} third element"));
                assert_eq!(
                    third, 0,
                    "statistics(garbage_collection) third element must be 0 \
                     (OTP erl_bif_info.c hard-codes it); {label} snapshot"
                );
            }
            other => panic!(
                "statistics(garbage_collection) must be a 3-tuple \
                 {{NumGcs, WordsReclaimed, 0}}; {label} snapshot got: {other:?}"
            ),
        }
    }
}

/// The node-wide counters are monotone: after heap pressure + an explicit
/// `garbage_collect/0`, both NumGcs and WordsReclaimed are >= the before snap.
#[test]
fn statistics_garbage_collection_counters_are_monotone() {
    let result = run_probe("gc_shape");
    let (before, after) = match &result {
        Term::Tuple(elems) if elems.len() == 2 => (elems[0].clone(), elems[1].clone()),
        other => panic!("gc_shape/0 must return {{Before, After}}, got: {other:?}"),
    };
    let triple = |t: &Term| -> (i64, i64) {
        match t {
            Term::Tuple(e) if e.len() == 3 => (
                expect_non_neg_int(&e[0], "NumGcs"),
                expect_non_neg_int(&e[1], "WordsReclaimed"),
            ),
            other => panic!("expected gc 3-tuple, got {other:?}"),
        }
    };
    let (gcs_before, words_before) = triple(&before);
    let (gcs_after, words_after) = triple(&after);
    assert!(
        gcs_after >= gcs_before,
        "NumGcs must be monotone: after ({gcs_after}) >= before ({gcs_before})"
    );
    assert!(
        words_after >= words_before,
        "WordsReclaimed must be monotone: after ({words_after}) >= before ({words_before})"
    );
    // The probe forces an explicit garbage_collect/0 between the two reads, so
    // at least one collection must have happened node-wide.
    assert!(
        gcs_after > gcs_before,
        "an explicit garbage_collect/0 + heap pressure must advance NumGcs: \
         after ({gcs_after}) > before ({gcs_before})"
    );
}

// ---------------------------------------------------------------------------
// statistics(io) -> {{input, In}, {output, Out}}
// ---------------------------------------------------------------------------

/// The shape is `{{input, In}, {output, Out}}` with the tag atoms and
/// non-negative integer byte counts.
#[test]
fn statistics_io_has_input_output_nested_tuple_shape() {
    let result = run_probe("io_shape");
    match &result {
        Term::Tuple(outer) if outer.len() == 2 => {
            // {input, In}
            match &outer[0] {
                Term::Tuple(inp) if inp.len() == 2 => {
                    assert_eq!(
                        atom_str(&inp[0]).as_deref(),
                        Some("input"),
                        "first nested tuple must be tagged `input`"
                    );
                    expect_non_neg_int(&inp[1], "io input bytes");
                }
                other => panic!("statistics(io) first element must be {{input, N}}, got {other:?}"),
            }
            // {output, Out}
            match &outer[1] {
                Term::Tuple(out) if out.len() == 2 => {
                    assert_eq!(
                        atom_str(&out[0]).as_deref(),
                        Some("output"),
                        "second nested tuple must be tagged `output`"
                    );
                    expect_non_neg_int(&out[1], "io output bytes");
                }
                other => {
                    panic!("statistics(io) second element must be {{output, N}}, got {other:?}")
                }
            }
        }
        other => {
            panic!("statistics(io) must be {{{{input, In}}, {{output, Out}}}}, got: {other:?}")
        }
    }
}

// ---------------------------------------------------------------------------
// system_profile(Self, [runnable_procs]) -> {profile, Pid, Activity, Where, Ts}
// ---------------------------------------------------------------------------

/// The profiler receives at least one `{profile, Pid, Activity, Where, Ts}`
/// 5-tuple, led by the `profile` atom, with an `active`/`inactive` activity.
#[test]
fn system_profile_runnable_procs_emits_profile_5_tuple() {
    let result = run_probe("profile_shape");
    let (count, sample) = match &result {
        Term::Tuple(elems) if elems.len() == 2 => (
            expect_non_neg_int(&elems[0], "profile count"),
            elems[1].clone(),
        ),
        other => panic!("profile_shape/0 must return {{Count, Sample}}, got: {other:?}"),
    };

    assert!(
        count >= 1,
        "system_profile([runnable_procs]) must emit at least one profile message \
         for a worker that runs >= 1 scheduler slot; got count={count}"
    );

    match &sample {
        Term::Tuple(e) if e.len() == 5 => {
            assert_eq!(
                atom_str(&e[0]).as_deref(),
                Some("profile"),
                "profile message must be led by the `profile` atom"
            );
            // e[1] is the Pid of the profiled process.
            assert!(
                matches!(&e[1], Term::Pid(_)),
                "profile message element 2 must be a Pid, got: {:?}",
                e[1]
            );
            // e[2] is the activity atom.
            let activity = atom_str(&e[2]);
            assert!(
                matches!(activity.as_deref(), Some("active") | Some("inactive")),
                "profile activity must be `active` or `inactive`, got: {activity:?}"
            );
            // e[3] is {M,F,A} or 0.
            match &e[3] {
                Term::Tuple(mfa) if mfa.len() == 3 => {
                    assert!(
                        matches!(&mfa[0], Term::Atom(_)),
                        "MFA module must be an atom"
                    );
                    assert!(
                        matches!(&mfa[1], Term::Atom(_)),
                        "MFA function must be an atom"
                    );
                    expect_non_neg_int(&mfa[2], "MFA arity");
                }
                Term::SmallInteger(0) | Term::Integer(0) => { /* OTP's no-current-MFA fallback */ }
                other => panic!(
                    "profile `where` must be {{M,F,A}} or 0 (OTP am_undefined -> 0), got: {other:?}"
                ),
            }
            // e[4] is the timestamp; default NOW form is a {Mega, Sec, Micro} triple.
            match &e[4] {
                Term::Tuple(ts) if ts.len() == 3 => {
                    for (i, c) in ts.iter().enumerate() {
                        expect_non_neg_int(c, &format!("profile NOW timestamp element {i}"));
                    }
                }
                other => panic!(
                    "profile timestamp (default NOW form) must be a {{Mega, Sec, Micro}} triple, \
                     got: {other:?}"
                ),
            }
        }
        other => panic!(
            "profile sample must be a 5-tuple {{profile, Pid, Activity, Where, Ts}}, got: {other:?}"
        ),
    }
}

// ---------------------------------------------------------------------------
// system_profile([runnable_procs]) activity transitions -- transition-faithful
//
// OTP emits a runnable_procs profile message only at a true runnable<->non-
// runnable state transition (`profile_runnable_proc(p, am_active|am_inactive)`
// at `erl_process.c`: active fires when a previously-inactive process becomes
// runnable; inactive when a runnable process leaves the run queue). It does
// NOT fire on every scheduler context switch: a CPU-bound process that spans
// many slots stays runnable, so it goes `active` exactly once (at spawn), not
// once per slot.
//
// The discriminator is the ACTIVE count, which is decided by the worker's true
// runnable transitions and is race-free (unlike the exit `inactive`, which is
// emitted as the process dies and races with teardown collection). Captured
// against OTP 29.0.5:
//   cpu_runnable_counts/0   -> {Active=1, Inactive=0|1}
//   block_runnable_counts/0 -> {Active=2, Inactive>=1}
// ---------------------------------------------------------------------------

/// Decode a `{Active, Inactive}` integer 2-tuple into a pair of counts.
fn count_pair(term: &Term) -> (i64, i64) {
    match term {
        Term::Tuple(e) if e.len() == 2 => (
            expect_non_neg_int(&e[0], "active count"),
            expect_non_neg_int(&e[1], "inactive count"),
        ),
        other => panic!("expected {{Active, Inactive}} 2-tuple, got: {other:?}"),
    }
}

/// A CPU-bound worker that spans many scheduler slots but never blocks goes
/// `active` exactly ONCE (the spawn transition into the run queue). DREAM
/// emitting an `active` per slot boundary is the divergence this pins. The
/// active count is exact and race-free; the lone `inactive` (process exit) may
/// or may not be collected before the worker's `DOWN`, so it is bounded, not
/// fixed.
#[test]
fn system_profile_runnable_procs_cpu_worker_one_active() {
    let (active, inactive) = count_pair(&run_probe("cpu_runnable_counts"));
    assert_eq!(
        active, 1,
        "a CPU-bound worker spanning many slots must go `active` exactly once \
         (OTP fires runnable_procs at true runnable<->non-runnable transitions, \
         not per scheduler slot); got active={active}"
    );
    assert!(
        inactive <= 1,
        "the only `inactive` is the worker's exit; got inactive={inactive}"
    );
}

/// A worker that blocks on `receive`, is woken, runs across many slots, and
/// exits crosses INTO the run queue exactly twice: spawn and wake. So it goes
/// `active` exactly twice and `inactive` at least once (the block). A per-slot
/// emitter would inflate the active count past 2 (the post-wake burn would add
/// one active per slot).
#[test]
fn system_profile_runnable_procs_blocking_worker_two_actives() {
    let (active, inactive) = count_pair(&run_probe("block_runnable_counts"));
    assert_eq!(
        active, 2,
        "a worker that blocks then is woken must go `active` exactly twice \
         (spawn + wake), regardless of how many slots its post-wake burn spans; \
         got active={active}"
    );
    assert!(
        inactive >= 1,
        "the worker blocks on receive at least once, so it must go `inactive` \
         at least once; got inactive={inactive}"
    );
}
