//! Differential oracle test for `dreamvm-mailbox`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/mailbox_oracle.toml` and asserts DREAM's selective-receive
//! implementation matches each entry.
//!
//! # Design
//!
//! Mailbox selective-receive semantics are pure single-process state: no
//! concurrency is involved. Oracle values are derived from BEAM's documented
//! algorithm (OTP `msg_instrs.tab` and `erl_proc_sig_queue.h`) rather than
//! live `erl -noshell` output, because the state transitions (save-pointer
//! position, ordering after selective removal) are internal and not directly
//! observable from a shell session.
//!
//! Each oracle entry carries a `predicate` field and optional `sequence` field:
//!
//! - Simple entries: `push` + `predicate` + `expected_consumed` +
//!   `expected_remaining_len`. Push the given integers, call `try_receive`
//!   with the named predicate, assert the consumed value or `"Suspend"`,
//!   and assert the remaining queue length.
//! - Sequence entries: `sequence` names a named multi-step scenario whose
//!   steps are hard-coded in this test (see `run_sequence`).
//!
//! See ADR 0008 for the oracle curation policy.

use dreamvm_mailbox::{Mailbox, RecvResult};
use dreamvm_term::{Repr, Term};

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

/// A single oracle entry.
///
/// Simple entries carry `push`, `predicate`, `expected_consumed`, and
/// `expected_remaining_len`. Sequence entries carry a `sequence` name
/// instead of `push`/`predicate`, and use `expected_*` fields appropriate
/// to the sequence.
#[derive(Debug, serde::Deserialize)]
struct MailboxOracleEntry {
    name: String,
    description: String,
    /// Integer messages to push before the receive (simple entries only).
    #[serde(default)]
    push: Vec<i64>,
    /// Predicate name: "any" | "even" (simple entries only).
    #[serde(default)]
    predicate: Option<String>,
    /// How many times to call `try_receive` (default 1). Used by FIFO-drain
    /// entries to assert on the Nth receive.
    #[serde(default = "default_receive_count")]
    receive_count: usize,
    /// Expected consumed value: an integer as string, or "Suspend".
    #[serde(default)]
    expected_consumed: Option<String>,
    /// Expected queue length after the operation.
    #[serde(default)]
    expected_remaining_len: Option<usize>,
    /// Named multi-step scenario for entries that cannot be expressed as a
    /// single push + receive.
    #[serde(default)]
    sequence: Option<String>,
    // Sequence-specific expected fields (optional).
    #[serde(default)]
    expected_first_consumed: Option<String>,
    #[serde(default)]
    expected_second_consumed: Option<String>,
}

fn default_receive_count() -> usize {
    1
}

#[derive(Debug, serde::Deserialize)]
struct MailboxOracleFile {
    provenance: OracleProvenance,
    entries: Vec<MailboxOracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term(Repr::Int(n))
}

/// Named predicate factory.
fn make_matcher(predicate: &str) -> Box<dyn Fn(&Term) -> bool> {
    match predicate {
        "any" => Box::new(|_: &Term| true),
        "even" => Box::new(|t: &Term| matches!(&t.0, Repr::Int(n) if n % 2 == 0)),
        "odd" => Box::new(|t: &Term| matches!(&t.0, Repr::Int(n) if n % 2 != 0)),
        other => panic!("unknown predicate {:?} in oracle entry", other),
    }
}

/// Parse a consumed-value string into a `RecvResult`.
///
/// `"Suspend"` -> `RecvResult::Suspend`.
/// An integer string -> `RecvResult::Consumed(int(n))`.
fn parse_expected_consumed(s: &str) -> RecvResult {
    if s == "Suspend" {
        RecvResult::Suspend
    } else {
        let n: i64 = s
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("expected_consumed {:?} is not an integer or 'Suspend'", s));
        RecvResult::Consumed(int(n))
    }
}

// ---------------------------------------------------------------------------
// Simple entry driver
// ---------------------------------------------------------------------------

fn run_simple_entry(entry: &MailboxOracleEntry) {
    let predicate_name = entry
        .predicate
        .as_deref()
        .unwrap_or_else(|| panic!("entry {:?}: simple entry must have a predicate", entry.name));
    let expected_consumed = entry.expected_consumed.as_deref().unwrap_or_else(|| {
        panic!(
            "entry {:?}: simple entry must have expected_consumed",
            entry.name
        )
    });

    let mut mb = Mailbox::new();
    for &n in &entry.push {
        mb.push(int(n));
    }

    let matcher = make_matcher(predicate_name);

    // Perform receive_count receives, keeping only the last result.
    let mut last_result = RecvResult::Suspend;
    for _ in 0..entry.receive_count {
        last_result = mb.try_receive(|t| matcher(t));
    }

    let expected = parse_expected_consumed(expected_consumed);
    assert_eq!(
        last_result, expected,
        "oracle entry {:?}: expected {:?}, got {:?}; {}",
        entry.name, expected, last_result, entry.description
    );

    if let Some(expected_len) = entry.expected_remaining_len {
        assert_eq!(
            mb.len(),
            expected_len,
            "oracle entry {:?}: remaining_len expected {}, got {}; {}",
            entry.name,
            expected_len,
            mb.len(),
            entry.description
        );
    }
}

// ---------------------------------------------------------------------------
// Sequence drivers
// ---------------------------------------------------------------------------

/// Run the `save_ptr_advance` scenario:
///
/// Push [1, 3]. Scan even -> Suspend (save_ptr=2).
/// Push 2. Scan even -> 2 (scan starts at save_ptr=2, sees only index 2).
/// Remaining: [1, 3] (save_ptr resets to 0).
fn run_save_ptr_advance(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    mb.push(int(1));
    mb.push(int(3));

    let is_even = |t: &Term| matches!(&t.0, Repr::Int(n) if n % 2 == 0);

    // First receive: no even numbers -> Suspend. save_ptr advances to 2.
    let r1 = mb.try_receive(is_even);
    assert_eq!(
        r1,
        RecvResult::Suspend,
        "save_ptr_advance pre-step: first scan must Suspend"
    );
    assert_eq!(
        mb.save_ptr(),
        2,
        "save_ptr_advance: save_ptr must be 2 after failed scan"
    );

    // Push a new even number. It lands at index 2 (beyond save_ptr).
    mb.push(int(2));

    // Second receive: scan from save_ptr=2; only int(2) is new; it matches.
    let r2 = mb.try_receive(is_even);

    let expected_consumed = entry.expected_consumed.as_deref().unwrap_or("2");
    let expected = parse_expected_consumed(expected_consumed);
    assert_eq!(
        r2, expected,
        "oracle entry {:?}: expected {:?}, got {:?}; {}",
        entry.name, expected, r2, entry.description
    );

    let expected_remaining = entry.expected_remaining_len.unwrap_or(2);
    assert_eq!(
        mb.len(),
        expected_remaining,
        "oracle entry {:?}: remaining_len expected {}, got {}; {}",
        entry.name,
        expected_remaining,
        mb.len(),
        entry.description
    );

    // Verify the remaining messages are [1, 3] in order.
    let remaining: Vec<i64> = mb
        .drain()
        .map(|t| match t.0 {
            Repr::Int(n) => n,
            _ => panic!("unexpected term variant"),
        })
        .collect();
    assert_eq!(
        remaining,
        vec![1, 3],
        "oracle entry {:?}: remaining messages must be [1, 3] in arrival order",
        entry.name
    );
}

/// Run the `save_ptr_reset` scenario:
///
/// Push [1, 2, 3, 4]. Receive even -> 2 (save_ptr resets to 0).
/// Now receive odd from remaining [1, 3, 4] starting at head -> 1.
/// Remaining: [3, 4].
fn run_save_ptr_reset(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    mb.push(int(1));
    mb.push(int(2));
    mb.push(int(3));
    mb.push(int(4));

    let is_even = |t: &Term| matches!(&t.0, Repr::Int(n) if n % 2 == 0);
    let is_odd = |t: &Term| matches!(&t.0, Repr::Int(n) if n % 2 != 0);

    // First receive: even -> 2.
    let r1 = mb.try_receive(is_even);

    let expected_first = entry.expected_first_consumed.as_deref().unwrap_or("2");
    let exp1 = parse_expected_consumed(expected_first);
    assert_eq!(
        r1, exp1,
        "oracle entry {:?}: first receive expected {:?}, got {:?}; {}",
        entry.name, exp1, r1, entry.description
    );
    // save_ptr must be 0 after successful consume.
    assert_eq!(
        mb.save_ptr(),
        0,
        "oracle entry {:?}: save_ptr must reset to 0 after consume",
        entry.name
    );

    // Second receive: odd from remaining [1, 3, 4] -> 1.
    let r2 = mb.try_receive(is_odd);

    let expected_second = entry.expected_second_consumed.as_deref().unwrap_or("1");
    let exp2 = parse_expected_consumed(expected_second);
    assert_eq!(
        r2, exp2,
        "oracle entry {:?}: second receive expected {:?}, got {:?}; {}",
        entry.name, exp2, r2, entry.description
    );

    let expected_remaining = entry.expected_remaining_len.unwrap_or(2);
    assert_eq!(
        mb.len(),
        expected_remaining,
        "oracle entry {:?}: remaining_len expected {}, got {}; {}",
        entry.name,
        expected_remaining,
        mb.len(),
        entry.description
    );
}

// ---------------------------------------------------------------------------
// Entry dispatcher
// ---------------------------------------------------------------------------

fn run_entry(entry: &MailboxOracleEntry) {
    if let Some(seq) = &entry.sequence {
        match seq.as_str() {
            "save_ptr_advance" => run_save_ptr_advance(entry),
            "save_ptr_reset" => run_save_ptr_reset(entry),
            other => panic!(
                "oracle entry {:?}: unknown sequence {:?}",
                entry.name, other
            ),
        }
    } else {
        run_simple_entry(entry);
    }
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Assert every entry in `mailbox_oracle.toml` holds against DREAM's mailbox.
#[test]
fn mailbox_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/mailbox_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    let oracle: MailboxOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "28.3",
        "oracle provenance otp_version mismatch"
    );

    for entry in &oracle.entries {
        run_entry(entry);
    }

    eprintln!(
        "mailbox_oracle_passes: {} entries verified against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

/// Smoke test: oracle file loads and parses cleanly.
#[test]
fn mailbox_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/mailbox_oracle.toml"
    );
    let toml_text =
        std::fs::read_to_string(oracle_path).unwrap_or_else(|e| panic!("read failed: {e}"));
    let oracle: MailboxOracleFile =
        toml::from_str(&toml_text).unwrap_or_else(|e| panic!("parse failed: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "28.3");
}
