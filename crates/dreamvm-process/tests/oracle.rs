//! Differential oracle test for `dreamvm-process`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/process_oracle.toml` and asserts DREAM's process lifecycle
//! behaviour matches each entry.
//!
//! # Design
//!
//! Process lifecycle behaviour (spawn, link, monitor, exit, trap_exit) is
//! DREAM-specific at v0.2 -- the oracle captures BEAM-documented semantics
//! (per `erl_proc_sig_queue.c` citations in the TOML) rather than live OTP
//! output, because the signal-level transitions are internal state not
//! observable from `erl -noshell` one-liners. Each entry carries an
//! `expected_kind` field that routes the assertion:
//!
//! - `"pid_in_table"`: spawned process exists in the `ProcessTable`.
//! - `"status"`: process's `ProcessStatus` matches the named variant.
//! - `"mailbox_len"`: process's mailbox message count matches the value.
//! - `"signal_down_count"`: queued `Signal::Down` count on the observer.
//!
//! # The `oracle_tag` -> `otp_expr` harness
//!
//! The driveable entries (those that project to a BEAM-observable scalar: a
//! mailbox message count, a DOWN-message count, or an aliveness boolean) carry
//! an `otp_expr` -- a complete Erlang expression that spins up an isolated
//! subject process, runs the exact lifecycle this test models in Rust, and
//! projects the same scalar. `cargo xtask gen-process-oracle` drives every
//! `otp_expr` through OTP and authors that entry's `expected_value`, so the Rust
//! projection below and OTP are driven over the same canonical lifecycle (the
//! per-entry comment block in the TOML pairs each driver with its `otp_expr`).
//! The two `status` entries are the `curated` carve-out: their `ProcessStatus`
//! projection (plus the kill case's no-message invariant) has no BEAM-observable
//! one-liner equivalent, so they are hand-verified against OTP source.
//!
//! See ADR 0008 for the oracle curation policy.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{
    ExitReason, PidGenerator, Process, ProcessStatus, ProcessTable, Signal, SignalDispatch,
    SpawnOpts,
};
use dreamvm_term::{Pid, Ref, Term, VmIdentityDomain};

// ---------------------------------------------------------------------------
// Oracle TOML types
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct OracleProvenance {
    otp_version: String,
    #[allow(dead_code)]
    generated_at: String,
    #[allow(dead_code)]
    xtask_command: String,
}

#[derive(Debug, serde::Deserialize)]
struct ProcessOracleEntry {
    name: String,
    description: String,
    expected_kind: String,
    expected_value: String,
    /// The `oracle_tag` routing key: `curated` marks the non-deterministic
    /// carve-out (a `ProcessStatus` projection no BEAM one-liner can capture);
    /// any other tag marks a driveable entry whose `expected_value` OTP authors.
    oracle_tag: String,
    /// The canonical OTP expression: spins up the subject, runs the lifecycle,
    /// and projects the comparable scalar this test mirrors in Rust. `None` for
    /// curated entries. Read for documentation only -- the test dispatches by
    /// `name` and constructs the lifecycle in Rust, not by re-parsing this -- but
    /// `gen-process-oracle` drives it to author `expected_value`, so the Rust
    /// driver and `otp_expr` must stay in lock-step.
    #[allow(dead_code)]
    otp_expr: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct ProcessOracleFile {
    provenance: OracleProvenance,
    entries: Vec<ProcessOracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_table() -> Arc<AtomTable> {
    Arc::new(AtomTable::default())
}

fn make_pid(domain: &VmIdentityDomain, pid_gen: &PidGenerator) -> Pid {
    let number = pid_gen.next();
    domain
        .mint_pid(number.id, number.serial)
        .expect("generated local pid is valid")
}

fn make_process(domain: &VmIdentityDomain, pid_gen: &PidGenerator) -> Process {
    Process::new(
        domain.clone(),
        make_pid(domain, pid_gen),
        SpawnOpts::default(),
    )
}

/// Count the `Signal::Down` entries queued on `observer_pid` that match the
/// given monitor `ref` + exited `target`, without consuming the queue.
///
/// Drains the observer's signal queue, tallies matching `Signal::Down`
/// signals, and re-pushes every signal so FIFO order is preserved for any
/// later inspection. The live `ProcessTable::exit_process` enqueues
/// `Signal::Down` here; the queue-to-mailbox conversion is `dreamvm-interp`'s
/// job (layer 7), so the queued signal is the boundary this crate owns.
fn count_down_signals(
    table: &mut ProcessTable,
    observer_pid: &Pid,
    monitor_ref: &Ref,
    target: &Pid,
) -> usize {
    let observer = table
        .get_mut(observer_pid)
        .expect("observer must still be in the table");
    let mut drained = Vec::new();
    let mut count = 0;
    while let Some(sig) = observer.next_signal() {
        if let Signal::Down {
            ref_id,
            object: dreamvm_process::MonitorObject::Pid(pid),
            ..
        } = &sig
            && ref_id == monitor_ref
            && pid == target
        {
            count += 1;
        }
        drained.push(sig);
    }
    for sig in drained {
        observer.push_signal(sig);
    }
    count
}

// ---------------------------------------------------------------------------
// Per-entry behavioural drivers
// ---------------------------------------------------------------------------

/// Run the named oracle entry against DREAM's process implementation.
fn run_entry(entry: &ProcessOracleEntry, at: &Arc<AtomTable>) {
    let identity_domain = VmIdentityDomain::new();
    let pid_gen = PidGenerator::new();

    match entry.name.as_str() {
        "spawn_registers_pid_in_table" => {
            let mut table = ProcessTable::new(Arc::clone(at));
            let erl_pid = table.spawn(SpawnOpts::default());
            let exists = table.contains(&erl_pid);
            assert!(
                matches!(entry.expected_kind.as_str(), "pid_in_table"),
                "entry {:?}: expected_kind must be pid_in_table",
                entry.name
            );
            let expected_bool = entry.expected_value == "true";
            assert_eq!(
                exists, expected_bool,
                "oracle entry {:?}: expected pid_in_table={}, got {}; {}",
                entry.name, expected_bool, exists, entry.description
            );
        }

        "linked_abnormal_exit_kills_non_trapping" => {
            let mut a = make_process(&identity_domain, &pid_gen);
            let mut b = make_process(&identity_domain, &pid_gen);
            let a_pid = a.pid.clone();
            SignalDispatch::link(&mut a, &mut b);
            let died = SignalDispatch::deliver_exit_signal(
                &mut b,
                &a_pid,
                ExitReason::Abnormal(Term::from(99i64)),
                true,  // link_exit
                false, // normal_kills
                at,
            );
            assert!(
                died,
                "oracle entry {:?}: abnormal exit must kill non-trapping process; {}",
                entry.name, entry.description
            );
            // Verify the status matches the expected variant name.
            assert!(
                matches!(b.status, ProcessStatus::Exiting(_)),
                "oracle entry {:?}: expected status Exiting, got {:?}; {}",
                entry.name,
                b.status,
                entry.description
            );
            assert_eq!(
                entry.expected_value, "Exiting",
                "oracle entry {:?}: expected_value must be 'Exiting'",
                entry.name
            );
        }

        "trap_exit_converts_abnormal_exit_to_message" => {
            let mut a = make_process(&identity_domain, &pid_gen);
            let mut b = make_process(&identity_domain, &pid_gen);
            b.flags.trap_exit = true;
            let a_pid = a.pid.clone();
            SignalDispatch::link(&mut a, &mut b);
            let died = SignalDispatch::deliver_exit_signal(
                &mut b,
                &a_pid,
                ExitReason::Abnormal(Term::from(42i64)),
                true,  // link_exit
                false, // normal_kills
                at,
            );
            assert!(
                !died,
                "oracle entry {:?}: trap_exit=true must absorb exit as message; {}",
                entry.name, entry.description
            );
            let expected_len: usize = entry.expected_value.parse().unwrap_or_else(|_| {
                panic!(
                    "oracle entry {:?}: expected_value is not a usize: {:?}",
                    entry.name, entry.expected_value
                )
            });
            assert_eq!(
                b.inbox.message_len(),
                expected_len,
                "oracle entry {:?}: mailbox_len expected {}, got {}; {}",
                entry.name,
                expected_len,
                b.inbox.message_len(),
                entry.description
            );
        }

        "normal_exit_silently_consumed_when_trap_exit_false" => {
            let mut a = make_process(&identity_domain, &pid_gen);
            let mut b = make_process(&identity_domain, &pid_gen);
            let a_pid = a.pid.clone();
            SignalDispatch::link(&mut a, &mut b);
            let died = SignalDispatch::deliver_exit_signal(
                &mut b,
                &a_pid,
                ExitReason::Normal,
                true,  // link_exit
                false, // normal_kills
                at,
            );
            assert!(
                !died,
                "oracle entry {:?}: normal exit must not kill non-trapping process; {}",
                entry.name, entry.description
            );
            let expected_len: usize = entry.expected_value.parse().unwrap_or_else(|_| {
                panic!(
                    "oracle entry {:?}: expected_value is not a usize: {:?}",
                    entry.name, entry.expected_value
                )
            });
            assert_eq!(
                b.inbox.message_len(),
                expected_len,
                "oracle entry {:?}: mailbox_len expected {}, got {}; {}",
                entry.name,
                expected_len,
                b.inbox.message_len(),
                entry.description
            );
        }

        "monitor_receives_down_on_target_exit" => {
            // Drive the LIVE path: ProcessTable::exit_process walks the
            // target's monitors_in and enqueues a Signal::Down into each
            // observer's signal queue. We assert on that queued signal --
            // the shape this crate actually owns -- rather than hand-building
            // a mailbox tuple. The Signal::Down -> {'DOWN', Ref, process, Pid,
            // Reason} mailbox conversion happens in `dreamvm-interp`'s
            // drain_signals at the observer's next LoopRec (layer 7); it is
            // pinned by the interp/sched signal-drain suites, not here.
            //
            // OTP: ERTS_SIG_Q_OP_MONITOR_DOWN routed through the signal queue
            // (erl_proc_sig_queue.c:1720-1770).
            let mut table = ProcessTable::new(Arc::clone(at));
            let observer_pid = table.spawn(SpawnOpts::default());
            let target_pid = table.spawn(SpawnOpts::default());
            let r = table
                .identity_domain()
                .mint_ref([1, 0, 0])
                .expect("valid local monitor ref");
            table
                .monitor(&observer_pid, &target_pid, r.clone())
                .expect("monitor must register");

            table.exit_process(&target_pid, ExitReason::Normal);

            let down = count_down_signals(&mut table, &observer_pid, &r, &target_pid);
            let expected: usize = entry.expected_value.parse().unwrap_or_else(|_| {
                panic!(
                    "oracle entry {:?}: expected_value is not a usize: {:?}",
                    entry.name, entry.expected_value
                )
            });
            assert_eq!(
                down, expected,
                "oracle entry {:?}: queued Signal::Down count expected {}, got {}; {}",
                entry.name, expected, down, entry.description
            );
        }

        "demonitor_flush_removes_pending_down" => {
            // Drive the LIVE path: monitor, exit the target so a Signal::Down
            // is queued, then demonitor(Ref, [flush]). The flush must scrub
            // the in-flight Signal::Down from the observer's signal queue
            // (SignalQueue::flush_down_signal), so the queued-DOWN count drops
            // back to zero -- matching OTP's demonitor(Ref, [flush]) contract.
            let mut table = ProcessTable::new(Arc::clone(at));
            let observer_pid = table.spawn(SpawnOpts::default());
            let target_pid = table.spawn(SpawnOpts::default());
            let r = table
                .identity_domain()
                .mint_ref([2, 0, 0])
                .expect("valid local monitor ref");
            let mref = table
                .monitor(&observer_pid, &target_pid, r.clone())
                .expect("monitor must register");

            table.exit_process(&target_pid, ExitReason::Normal);
            assert_eq!(
                count_down_signals(&mut table, &observer_pid, &r, &target_pid),
                1,
                "pre-condition: a Signal::Down must be queued before demonitor"
            );

            table.demonitor(&observer_pid, &target_pid, &mref, true);

            let down = count_down_signals(&mut table, &observer_pid, &r, &target_pid);
            let expected: usize = entry.expected_value.parse().unwrap_or_else(|_| {
                panic!(
                    "oracle entry {:?}: expected_value is not a usize: {:?}",
                    entry.name, entry.expected_value
                )
            });
            assert_eq!(
                down, expected,
                "oracle entry {:?}: queued Signal::Down after demonitor(flush) \
                 expected {}, got {}; {}",
                entry.name, expected, down, entry.description
            );
        }

        "kill_signal_bypasses_trap_exit" => {
            let a = make_process(&identity_domain, &pid_gen);
            let mut b = make_process(&identity_domain, &pid_gen);
            b.flags.trap_exit = true; // even trapping, a direct kill is lethal
            let a_pid = a.pid.clone();
            let died = SignalDispatch::deliver_exit_signal(
                &mut b,
                &a_pid,
                ExitReason::Kill,
                false, // direct exit/2 kill (op == EXIT)
                false, // normal_kills
                at,
            );
            assert!(
                died,
                "oracle entry {:?}: a direct kill must terminate even a trapping process; {}",
                entry.name, entry.description
            );
            assert!(
                matches!(b.status, ProcessStatus::Exiting(_)),
                "oracle entry {:?}: expected status Exiting, got {:?}; {}",
                entry.name,
                b.status,
                entry.description
            );
            assert!(
                b.inbox.message_is_empty(),
                "oracle entry {:?}: a kill must NOT deliver an EXIT message; {}",
                entry.name,
                entry.description
            );
            assert_eq!(
                entry.expected_value, "Exiting",
                "oracle entry {:?}: expected_value must be 'Exiting'",
                entry.name
            );
        }

        "normal_exit_with_trap_exit_delivers_message" => {
            let mut a = make_process(&identity_domain, &pid_gen);
            let mut b = make_process(&identity_domain, &pid_gen);
            b.flags.trap_exit = true;
            let a_pid = a.pid.clone();
            SignalDispatch::link(&mut a, &mut b);
            let died = SignalDispatch::deliver_exit_signal(
                &mut b,
                &a_pid,
                ExitReason::Normal,
                true,  // link-propagated
                false, // normal_kills
                at,
            );
            assert!(
                !died,
                "oracle entry {:?}: trap_exit=true must convert a normal exit to a message; {}",
                entry.name, entry.description
            );
            let expected_len: usize = entry.expected_value.parse().unwrap_or_else(|_| {
                panic!(
                    "oracle entry {:?}: expected_value is not a usize: {:?}",
                    entry.name, entry.expected_value
                )
            });
            assert_eq!(
                b.inbox.message_len(),
                expected_len,
                "oracle entry {:?}: mailbox_len expected {}, got {}; {}",
                entry.name,
                expected_len,
                b.inbox.message_len(),
                entry.description
            );
        }

        other => {
            panic!(
                "oracle entry {:?}: unknown entry name {:?} -- add a driver in oracle.rs",
                entry.name, other
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Assert every entry in `process_oracle.toml` holds against DREAM's
/// process lifecycle implementation.
#[test]
fn process_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/process_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    let oracle: ProcessOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "29.0.5",
        "oracle provenance otp_version mismatch"
    );

    let at = atom_table();

    for entry in &oracle.entries {
        // Harness invariant: a curated entry has no otp_expr (its projection is
        // not BEAM-observable); a driveable entry must carry one (gen-process-
        // oracle authors its expected_value from it). Keeps the Rust driver and
        // the generator from silently drifting apart (ADR 0008).
        if entry.oracle_tag == "curated" {
            assert!(
                entry.otp_expr.is_none(),
                "curated entry {:?} must not carry an otp_expr",
                entry.name
            );
        } else {
            assert!(
                entry.otp_expr.is_some(),
                "driveable entry {:?} (tag {:?}) must carry an otp_expr",
                entry.name,
                entry.oracle_tag
            );
        }
        run_entry(entry, &at);
    }

    eprintln!(
        "process_oracle_passes: {} entries verified against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

/// Smoke test: oracle file loads and parses cleanly.
#[test]
fn process_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/process_oracle.toml"
    );
    let toml_text =
        std::fs::read_to_string(oracle_path).unwrap_or_else(|e| panic!("read failed: {e}"));
    let oracle: ProcessOracleFile =
        toml::from_str(&toml_text).unwrap_or_else(|e| panic!("parse failed: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "29.0.5");
}
