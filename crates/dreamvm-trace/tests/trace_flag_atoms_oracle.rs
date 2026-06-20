//! Differential oracle for the `erlang:trace/3` flag-atom surface vs OTP
//! 29.0.1 (ADR 0008).
//!
//! The flag-name <-> bitmask helpers in `dreamvm_trace::flags` decide three
//! BEAM-observable behaviours:
//!
//!   1. which atoms `erlang:trace/3` accepts in its `FlagList` (anything
//!      `flag_from_atom` rejects becomes a `badarg`);
//!   2. the read-back atom + ORDER `trace_info(P, flags)` emits; and
//!   3. the exact flag set `[all]` turns on.
//!
//! Every expectation below was captured by an escript driving a real tracer
//! against the `mise.toml`-pinned OTP 29.0.1 -- the captures live inline as the
//! committed ground truth (the functions under test are pure, so no VM is
//! needed to exercise them; the OTP half is the authority on the SHAPE).
//!
//! Captured with (abridged):
//! ```erlang
//! W = spawn(fun() -> receive stop -> ok end end),
//! erlang:trace(W, true, [all]),
//! {flags, F} = erlang:trace_info(W, flags).
//! ```
//!
//! OTP source: `erts/emulator/beam/erl_bif_trace.c` --
//! `erts_trace_flag2bit` (the accepted atom set, lines 757-781) and
//! `build_trace_flags_term` (the read-back order, lines 1538-1556); plus
//! `erts/emulator/beam/erl_process.h` (`TRACEE_FLAGS`, lines 1777-1784).

use dreamvm_trace::flags;

/// The complete set of flag atoms OTP's `erts_trace_flag2bit` accepts in an
/// `erlang:trace/3` flag list (captured: each returned `1` / a `{flags,[Atom]}`
/// read-back rather than `{error,badarg}`).
const OTP_ACCEPTED_FLAG_ATOMS: &[&str] = &[
    "send",
    "receive",
    "call",
    "procs",
    "ports",
    "running",
    "running_procs",
    "running_ports",
    "garbage_collection",
    "exiting",
    "set_on_spawn",
    "set_on_first_spawn",
    "set_on_link",
    "set_on_first_link",
    "arity",
    "return_to",
    "silent",
    "scheduler_id",
    "timestamp",
    "monotonic_timestamp",
    "strict_monotonic_timestamp",
    "all",
];

/// Atoms OTP 29.0.1 REJECTS with `badarg` in a trace flag list -- including the
/// loose aliases DREAM previously accepted (`gc`, `scheduler`) and an
/// unsupported-here capability flag (`cpu_timestamp`).
///
/// Captured: `erlang:trace(W, true, [gc])` -> `{error,badarg}` etc.
const OTP_REJECTED_FLAG_ATOMS: &[&str] = &[
    "gc",
    "scheduler",
    "cpu_timestamp",
    "bogus_flag",
    "running_proc",
    "garbage",
    "",
];

#[test]
fn flag_from_atom_accepts_exactly_otps_accepted_set() {
    for atom in OTP_ACCEPTED_FLAG_ATOMS {
        assert!(
            flags::flag_from_atom(atom).is_some(),
            "OTP accepts trace flag `{atom}` but DREAM's flag_from_atom rejected it"
        );
    }
}

#[test]
fn flag_from_atom_rejects_what_otp_rejects() {
    for atom in OTP_REJECTED_FLAG_ATOMS {
        assert!(
            flags::flag_from_atom(atom).is_none(),
            "OTP raises badarg on trace flag `{atom}` but DREAM's flag_from_atom accepted it \
             (a loose alias diverges -- OTP wants `garbage_collection`/`running`, not `gc`/`scheduler`)"
        );
    }
}

/// `[all]` reads back, in OTP's emission order, as every tracee-settable flag
/// including the three timestamp atoms (OTP's `TRACEE_FLAGS` carries
/// `F_TIMESTAMP_MASK`). Captured verbatim from OTP 29.0.1:
///
/// ```text
/// ALL: [running_procs,running_ports,ports,scheduler_id,silent,return_to,arity,
///       garbage_collection,exiting,running,set_on_first_link,set_on_link,
///       set_on_first_spawn,procs,call,set_on_spawn,'receive',send,
///       monotonic_timestamp,strict_monotonic_timestamp,timestamp]
/// ```
///
/// `trace_info(P, flags)` builds its list by CONSing the `flags_to_atoms` `Vec`
/// in REVERSE (see `trace_info_pid_item`), so the final list equals the
/// reverse of `flags_to_atoms`. We assert that reversed form against OTP.
#[test]
fn all_mask_reads_back_in_otp_order() {
    const OTP_ALL_READBACK: &[&str] = &[
        "running_procs",
        "running_ports",
        "ports",
        "scheduler_id",
        "silent",
        "return_to",
        "arity",
        "garbage_collection",
        "exiting",
        "running",
        "set_on_first_link",
        "set_on_link",
        "set_on_first_spawn",
        "procs",
        "call",
        "set_on_spawn",
        "receive",
        "send",
        "monotonic_timestamp",
        "strict_monotonic_timestamp",
        "timestamp",
    ];

    let all = flags::flag_from_atom("all").expect("`all` is an accepted flag");
    // The list `trace_info` produces is `flags_to_atoms(all)` reversed.
    let mut readback: Vec<&str> = flags::flags_to_atoms(all);
    readback.reverse();

    assert_eq!(
        readback, OTP_ALL_READBACK,
        "DREAM's `[all]` read-back diverges from OTP's flag order/set"
    );
}

/// A representative multi-flag set reads back in OTP's exact order. Captured:
///
/// ```text
/// erlang:trace(W, true, [send,'receive',call,procs,running,
///                        garbage_collection,arity,return_to,set_on_spawn,
///                        timestamp]),
/// ORDER multi: [return_to,arity,garbage_collection,running,procs,call,
///               set_on_spawn,'receive',send,timestamp]
/// ```
#[test]
fn multi_flag_set_reads_back_in_otp_order() {
    const OTP_MULTI_READBACK: &[&str] = &[
        "return_to",
        "arity",
        "garbage_collection",
        "running",
        "procs",
        "call",
        "set_on_spawn",
        "receive",
        "send",
        "timestamp",
    ];

    let mut mask = 0u32;
    for atom in [
        "send",
        "receive",
        "call",
        "procs",
        "running",
        "garbage_collection",
        "arity",
        "return_to",
        "set_on_spawn",
        "timestamp",
    ] {
        mask |= flags::flag_from_atom(atom).expect("accepted flag");
    }

    let mut readback: Vec<&str> = flags::flags_to_atoms(mask);
    readback.reverse();
    assert_eq!(readback, OTP_MULTI_READBACK);
}

/// Every accepted single flag round-trips: `flag_from_atom(a)` then
/// `flags_to_atoms` yields exactly `[a]` (except `all`, which expands).
/// Captured: `erlang:trace(W,true,[send])` -> `{flags,[send]}` etc.
#[test]
fn single_flag_round_trips_to_itself() {
    for atom in OTP_ACCEPTED_FLAG_ATOMS {
        if *atom == "all" {
            continue; // expands to the full set, covered above.
        }
        let mask = flags::flag_from_atom(atom).expect("accepted flag");
        let names = flags::flags_to_atoms(mask);
        assert_eq!(
            names,
            vec![*atom],
            "flag `{atom}` did not round-trip to itself (got {names:?})"
        );
    }
}

/// The three timestamp atoms are mutually exclusive single bits, and `ts_type`
/// extracts exactly one. `[all]` sets all three, and OTP's least-significant-
/// flag rule (`ts_type & -ts_type`) selects `timestamp` (NOW).
#[test]
fn ts_type_picks_least_significant_when_all_set() {
    let all = flags::flag_from_atom("all").expect("accepted");
    assert_eq!(
        flags::ts_type(all),
        flags::TRACE_TS_NOW,
        "with all three timestamp bits set, OTP's least-significant rule picks NOW"
    );
    // Single timestamp flags resolve to themselves.
    assert_eq!(flags::ts_type(flags::TRACE_TS_NOW), flags::TRACE_TS_NOW);
    assert_eq!(
        flags::ts_type(flags::TRACE_TS_MONOTONIC),
        flags::TRACE_TS_MONOTONIC
    );
    assert_eq!(
        flags::ts_type(flags::TRACE_TS_STRICT_MONOTONIC),
        flags::TRACE_TS_STRICT_MONOTONIC
    );
    // No timestamp flag -> 0.
    assert_eq!(flags::ts_type(flags::TRACE_CALLS), 0);
}

/// The trace flag bit constants must be distinct (no two flags collide on the
/// same bit). A collision would make `trace_info(P, flags)` report a flag the
/// caller never set. Mirrors OTP's `F_TRACE_FLAG(N)` non-overlap.
#[test]
fn all_flag_bits_are_distinct() {
    let bits = [
        ("TRACE_TS_NOW", flags::TRACE_TS_NOW),
        (
            "TRACE_TS_STRICT_MONOTONIC",
            flags::TRACE_TS_STRICT_MONOTONIC,
        ),
        ("TRACE_TS_MONOTONIC", flags::TRACE_TS_MONOTONIC),
        ("TRACE_SEND", flags::TRACE_SEND),
        ("TRACE_RECEIVE", flags::TRACE_RECEIVE),
        ("TRACE_SOS", flags::TRACE_SOS),
        ("TRACE_SOS1", flags::TRACE_SOS1),
        ("TRACE_SOL", flags::TRACE_SOL),
        ("TRACE_SOL1", flags::TRACE_SOL1),
        ("TRACE_CALLS", flags::TRACE_CALLS),
        ("TRACE_PROCS", flags::TRACE_PROCS),
        ("TRACE_SCHED", flags::TRACE_SCHED),
        ("TRACE_GC", flags::TRACE_GC),
        ("TRACE_ARITY_ONLY", flags::TRACE_ARITY_ONLY),
        ("TRACE_RETURN_TO", flags::TRACE_RETURN_TO),
        ("TRACE_SILENT", flags::TRACE_SILENT),
        ("TRACE_SCHED_PORTS", flags::TRACE_SCHED_PORTS),
        ("TRACE_SCHED_PROCS", flags::TRACE_SCHED_PROCS),
        ("TRACE_PORTS", flags::TRACE_PORTS),
        ("TRACE_SCHED_NO", flags::TRACE_SCHED_NO),
        ("TRACE_SCHED_EXIT", flags::TRACE_SCHED_EXIT),
    ];
    for (i, (name_a, bit_a)) in bits.iter().enumerate() {
        assert_eq!(
            bit_a.count_ones(),
            1,
            "{name_a} must be a single-bit flag (got {bit_a:#x})"
        );
        for (name_b, bit_b) in bits.iter().skip(i + 1) {
            assert_ne!(
                bit_a, bit_b,
                "trace flags {name_a} and {name_b} collide on bit {bit_a:#x}"
            );
        }
    }
}

/// The DREAM bit VALUES match OTP 29's `F_TRACE_*` layout exactly
/// (`F_TRACE_FLAG(N) = 1 << (3 + N)`), so anyone cross-referencing a DREAM
/// trace-flag word against OTP source reads the same bits.
#[test]
fn flag_bit_values_match_otp_layout() {
    let f = |n: u32| 1u32 << (3 + n);
    assert_eq!(flags::TRACE_SEND, f(1));
    assert_eq!(flags::TRACE_RECEIVE, f(2));
    assert_eq!(flags::TRACE_SOS, f(3));
    assert_eq!(flags::TRACE_SOS1, f(4));
    assert_eq!(flags::TRACE_SOL, f(5));
    assert_eq!(flags::TRACE_SOL1, f(6));
    assert_eq!(flags::TRACE_CALLS, f(7));
    assert_eq!(flags::TRACE_PROCS, f(8));
    assert_eq!(flags::TRACE_SCHED, f(10));
    assert_eq!(flags::TRACE_GC, f(11));
    assert_eq!(flags::TRACE_ARITY_ONLY, f(12));
    assert_eq!(flags::TRACE_RETURN_TO, f(13));
    assert_eq!(flags::TRACE_SILENT, f(14));
    assert_eq!(flags::TRACE_SCHED_PORTS, f(17));
    assert_eq!(flags::TRACE_SCHED_PROCS, f(18));
    assert_eq!(flags::TRACE_PORTS, f(19));
    assert_eq!(flags::TRACE_SCHED_NO, f(20));
    assert_eq!(flags::TRACE_SCHED_EXIT, f(21));
}
