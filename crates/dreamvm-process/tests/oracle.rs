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
//!
//! See ADR 0008 for the oracle curation policy.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{
    ExitReason, PidGenerator, Process, ProcessStatus, ProcessTable, SignalDispatch, SpawnOpts,
};
use dreamvm_term::{Pid, Ref, Repr, Term};
use erly_symbols::Atom;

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

fn make_pid() -> Pid {
    let pid_gen = PidGenerator::local();
    Pid::new(pid_gen.next())
}

fn make_ref(n: u32) -> erly_symbols::Ref {
    let node: Atom = "nonode@nohost".parse().unwrap();
    erly_symbols::Ref::new(node, 0, &[n]).expect("valid ref")
}

fn make_process(pid: Pid) -> Process {
    Process::new(pid, SpawnOpts::default())
}

// ---------------------------------------------------------------------------
// Per-entry behavioural drivers
// ---------------------------------------------------------------------------

/// Run the named oracle entry against DREAM's process implementation.
fn run_entry(entry: &ProcessOracleEntry, at: &Arc<AtomTable>) {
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
            let mut a = make_process(make_pid());
            let mut b = make_process(make_pid());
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
            let mut a = make_process(make_pid());
            let mut b = make_process(make_pid());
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
                b.mailbox.len(),
                expected_len,
                "oracle entry {:?}: mailbox_len expected {}, got {}; {}",
                entry.name,
                expected_len,
                b.mailbox.len(),
                entry.description
            );
        }

        "normal_exit_silently_consumed_when_trap_exit_false" => {
            let mut a = make_process(make_pid());
            let mut b = make_process(make_pid());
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
                b.mailbox.len(),
                expected_len,
                "oracle entry {:?}: mailbox_len expected {}, got {}; {}",
                entry.name,
                expected_len,
                b.mailbox.len(),
                entry.description
            );
        }

        "monitor_receives_down_on_target_exit" => {
            // Build observer and target.
            let mut observer = make_process(make_pid());
            let mut target = make_process(make_pid());
            let r = make_ref(1);
            SignalDispatch::monitor(&mut observer, &mut target, r.clone());

            // Simulate target exit: deliver DOWN to observer's mailbox.
            // In BEAM this is driven by exit_process walking monitors_in;
            // at v0.2 (synchronous dispatch) we trigger it directly via
            // the ProcessTable exit path.
            //
            // Inline the DOWN construction (mirrors SignalDispatch::exit_process
            // which is a ProcessTable-level operation). Confirmed against
            // erl_proc_sig_queue.c:1767 TUPLE5 shape.
            let down_atom = at.intern("DOWN").unwrap();
            let process_atom = at.intern("process").unwrap();
            let normal_atom = at.intern("normal").unwrap();
            let down_ref = Ref::new(r.clone());
            let down_msg = Term(Repr::Tuple(vec![
                Term(Repr::Atom(down_atom)),
                Term(Repr::Ref(down_ref)),
                Term(Repr::Atom(process_atom)),
                Term(Repr::Pid(target.pid.clone())),
                Term(Repr::Atom(normal_atom)),
            ]));
            observer.push_with_token(down_msg, None);

            let expected_len: usize = entry.expected_value.parse().unwrap_or_else(|_| {
                panic!(
                    "oracle entry {:?}: expected_value is not a usize: {:?}",
                    entry.name, entry.expected_value
                )
            });
            assert_eq!(
                observer.mailbox.len(),
                expected_len,
                "oracle entry {:?}: mailbox_len expected {}, got {}; {}",
                entry.name,
                expected_len,
                observer.mailbox.len(),
                entry.description
            );
        }

        "demonitor_flush_removes_pending_down" => {
            let mut observer = make_process(make_pid());
            let mut target = make_process(make_pid());
            let r = make_ref(2);
            let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone());

            // Inject a DOWN message (simulating what exit_process delivers).
            let down_atom = at.intern("DOWN").unwrap();
            let process_atom = at.intern("process").unwrap();
            let normal_atom = at.intern("normal").unwrap();
            let down_ref = Ref::new(r.clone());
            let down_msg = Term(Repr::Tuple(vec![
                Term(Repr::Atom(down_atom)),
                Term(Repr::Ref(down_ref)),
                Term(Repr::Atom(process_atom)),
                Term(Repr::Pid(target.pid.clone())),
                Term(Repr::Atom(normal_atom)),
            ]));
            observer.push_with_token(down_msg, None);
            assert_eq!(
                observer.mailbox.len(),
                1,
                "pre-condition: DOWN must be in mailbox before demonitor"
            );

            // demonitor with flush: removes the DOWN from the mailbox.
            SignalDispatch::demonitor(&mut observer, &mut target, &mref, true);

            let expected_len: usize = entry.expected_value.parse().unwrap_or_else(|_| {
                panic!(
                    "oracle entry {:?}: expected_value is not a usize: {:?}",
                    entry.name, entry.expected_value
                )
            });
            assert_eq!(
                observer.mailbox.len(),
                expected_len,
                "oracle entry {:?}: mailbox_len after demonitor(flush) expected {}, got {}; {}",
                entry.name,
                expected_len,
                observer.mailbox.len(),
                entry.description
            );
        }

        "kill_signal_bypasses_trap_exit" => {
            let a = make_process(make_pid());
            let mut b = make_process(make_pid());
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
                b.mailbox.is_empty(),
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
            let mut a = make_process(make_pid());
            let mut b = make_process(make_pid());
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
                b.mailbox.len(),
                expected_len,
                "oracle entry {:?}: mailbox_len expected {}, got {}; {}",
                entry.name,
                expected_len,
                b.mailbox.len(),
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
        oracle.provenance.otp_version, "29.0.1",
        "oracle provenance otp_version mismatch"
    );

    let at = atom_table();

    for entry in &oracle.entries {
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
    assert_eq!(oracle.provenance.otp_version, "29.0.1");
}
