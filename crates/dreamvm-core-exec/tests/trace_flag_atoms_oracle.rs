//! Differential oracle for the `erlang:trace/3` flag-atom surface against
//! The pinned OTP (ADR 0008).
//!
//! Exercises `dreamvm_core_exec::trace_ops::flags`, which defines:
//!   1. which atoms `erlang:trace/3` accepts in its `FlagList` (anything
//!      `flag_from_atom` rejects raises `badarg`);
//!   2. the read-back atom set `trace_info(P, flags)` emits (compared as a
//!      sorted set, since internal bit layout and emission order are
//!      implementation-owned); and
//!   3. the flag set `[all]` turns on.

use std::process::Command;

use dreamvm_core_exec::trace_ops::flags;
use dreamvm_test::toolchain::OtpInstallation;

/// Complete set of flag atoms OTP accepts in an `erlang:trace/3` flag list.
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

/// Atoms OTP 29.0.5 rejects with `badarg` in a trace flag list, including loose
/// aliases (`gc`, `scheduler`) and unsupported capability flags (`cpu_timestamp`).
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
            "OTP raises badarg on trace flag `{atom}` but DREAM's flag_from_atom accepted it"
        );
    }
}

/// `[all]` reads back as the exact set of every tracee-settable flag,
/// including the three timestamp atoms.
#[test]
fn all_mask_reads_back_as_expected_flag_set() {
    let mut expected: Vec<&str> = OTP_ACCEPTED_FLAG_ATOMS
        .iter()
        .copied()
        .filter(|&a| a != "all")
        .collect();
    expected.sort_unstable();

    let all = flags::flag_from_atom("all").expect("`all` is an accepted flag");
    let mut readback: Vec<&str> = flags::flags_to_atoms(all);
    readback.sort_unstable();

    assert_eq!(
        readback, expected,
        "DREAM's `[all]` read-back set diverges from OTP's accepted flag set"
    );
}

#[test]
fn multi_flag_set_reads_back_as_expected_set() {
    let mut expected = vec![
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
    ];
    let mut mask = 0u32;
    for &atom in &expected {
        mask |= flags::flag_from_atom(atom).expect("accepted flag");
    }
    expected.sort_unstable();

    let mut readback: Vec<&str> = flags::flags_to_atoms(mask);
    readback.sort_unstable();
    assert_eq!(readback, expected);
}

#[test]
fn single_flag_round_trips_to_itself() {
    for atom in OTP_ACCEPTED_FLAG_ATOMS {
        if *atom == "all" {
            continue;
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

#[test]
fn ts_type_picks_least_significant_when_all_set() {
    let all = flags::flag_from_atom("all").expect("accepted");
    assert_eq!(
        flags::ts_type(all),
        flags::TRACE_TS_NOW,
        "with all three timestamp bits set, least-significant rule picks NOW"
    );
    assert_eq!(flags::ts_type(flags::TRACE_TS_NOW), flags::TRACE_TS_NOW);
    assert_eq!(
        flags::ts_type(flags::TRACE_TS_MONOTONIC),
        flags::TRACE_TS_MONOTONIC
    );
    assert_eq!(
        flags::ts_type(flags::TRACE_TS_STRICT_MONOTONIC),
        flags::TRACE_TS_STRICT_MONOTONIC
    );
    assert_eq!(flags::ts_type(flags::TRACE_CALLS), 0);
}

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

#[test]
fn live_otp_erl_agrees_with_accepted_rejected_and_all_readback_set() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => {
            otp.require_canonical_beam()
                .expect("discovered erl must be canonical BEAM");
            otp
        }
        Err(err) if err.is_absent() => {
            eprintln!("SKIP: {err}");
            return;
        }
        Err(err) => panic!("invalid OTP installation: {err}"),
    };
    let erl = otp.executable("erl").expect("erl executable");
    let expr = r#"
        Accepted = [send,'receive',call,procs,ports,running,running_procs,
                    running_ports,garbage_collection,exiting,set_on_spawn,
                    set_on_first_spawn,set_on_link,set_on_first_link,arity,
                    return_to,silent,scheduler_id,timestamp,monotonic_timestamp,
                    strict_monotonic_timestamp,all],
        lists:foreach(fun(A) ->
            W = spawn(fun() -> receive stop -> ok end end),
            1 = erlang:trace(W, true, [A]),
            W ! stop
        end, Accepted),
        Rejected = [gc,scheduler,cpu_timestamp,bogus_flag,running_proc,garbage,''],
        lists:foreach(fun(A) ->
            W = spawn(fun() -> receive stop -> ok end end),
            {'EXIT', {badarg, _}} = (catch erlang:trace(W, true, [A])),
            W ! stop
        end, Rejected),
        WAll = spawn(fun() -> receive stop -> ok end end),
        1 = erlang:trace(WAll, true, [all]),
        {flags, AllFlags} = erlang:trace_info(WAll, flags),
        WAll ! stop,
        Sorted = lists:sort([atom_to_list(X) || X <- AllFlags]),
        io:format("~s~n", [lists:join(",", Sorted)]),
        halt(0).
    "#;
    let out = Command::new(erl)
        .args(["-noshell", "-eval", expr])
        .output()
        .expect("spawn erl");
    assert!(
        out.status.success(),
        "live OTP trace-flag probe failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let otp_csv = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let all = flags::flag_from_atom("all").expect("accepted");
    let mut dream_all = flags::flags_to_atoms(all);
    dream_all.sort_unstable();
    assert_eq!(dream_all.join(","), otp_csv);
}
