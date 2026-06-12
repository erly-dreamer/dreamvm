//! Differential oracle test for `dreamvm-mailbox`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/mailbox_oracle.toml` and asserts DREAM's selective-receive
//! implementation matches each entry.
//!
//! # Design
//!
//! Mailbox selective-receive semantics are pure single-process state, and the
//! save-pointer behaviour is fully observable from a plain headless node: it
//! manifests in the order messages emerge from a sequence of `receive`
//! expressions and in the rescan-from-head behaviour after a `receive ...
//! after` timeout. `cargo xtask gen-mailbox-oracle` drives `erl -noshell` per
//! scenario and asserts the captured output; the entries below replay the same
//! scenarios against DREAM's `Mailbox`. OTP authority: `msg_instrs.tab` and
//! `erl_proc_sig_queue.h`.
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
use dreamvm_term::{ReprView, Term};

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
    Term::int(n)
}

/// Named predicate factory.
fn make_matcher(predicate: &str) -> Box<dyn Fn(&Term) -> bool> {
    match predicate {
        "any" => Box::new(|_: &Term| true),
        "even" => Box::new(|t: &Term| matches!(t.view(), ReprView::Int(n) if n % 2 == 0)),
        "odd" => Box::new(|t: &Term| matches!(t.view(), ReprView::Int(n) if n % 2 != 0)),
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

    let is_even = |t: &Term| matches!(t.view(), ReprView::Int(n) if n % 2 == 0);

    // First receive: no even numbers -> Suspend.
    let r1 = mb.try_receive(is_even);
    assert_eq!(
        r1,
        RecvResult::Suspend,
        "save_ptr_advance pre-step: first scan must Suspend"
    );

    // Push a new even number. After the failed scan it is the only message
    // the next scan sees (the save-pointer optimisation skips the rejected
    // prefix); the BEAM-observable outcome is asserted below.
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
        .map(|t| match t.view() {
            ReprView::Int(n) => n,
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

    let is_even = |t: &Term| matches!(t.view(), ReprView::Int(n) if n % 2 == 0);
    let is_odd = |t: &Term| matches!(t.view(), ReprView::Int(n) if n % 2 != 0);

    // First receive: even -> 2.
    let r1 = mb.try_receive(is_even);

    let expected_first = entry.expected_first_consumed.as_deref().unwrap_or("2");
    let exp1 = parse_expected_consumed(expected_first);
    assert_eq!(
        r1, exp1,
        "oracle entry {:?}: first receive expected {:?}, got {:?}; {}",
        entry.name, exp1, r1, entry.description
    );

    // Second receive: odd from remaining [1, 3, 4] -> 1. After a successful
    // consume BEAM restarts the scan from the head, so the odd match below
    // finds 1 -- the BEAM-observable proof the save pointer reset.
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

/// Run the `timeout_reset` scenario:
///
/// Push [1, 2]. A selective receive that finds no match (the timed-out scan)
/// advances the save pointer to the tail. `reset_save` -- BEAM's
/// `erts_msgq_set_save_first` on timeout -- returns it to the head, so the
/// next receive reconsiders the pre-timeout messages and matches 1.
///
/// erl -noshell proof: `Self ! 1, Self ! 2, receive 99 -> .. after 50 ->
/// timed_out end, receive A -> .. end, receive B -> .. end` yields
/// `timed_out 1 2`.
fn run_timeout_reset(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    mb.push(int(1));
    mb.push(int(2));

    // Timed-out scan: nothing matched (selective receive for an absent term).
    let timed_out = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == 99));
    assert_eq!(
        timed_out,
        RecvResult::Suspend,
        "oracle entry {:?}: the timed-out scan must Suspend",
        entry.name
    );

    // Timeout fires: rescan from the head on the next receive.
    mb.reset_save();

    // The next receive sees the pre-timeout messages from the head and
    // matches 1.
    let r = mb.try_receive(|_| true);
    let expected_consumed = entry.expected_consumed.as_deref().unwrap_or("1");
    let expected = parse_expected_consumed(expected_consumed);
    assert_eq!(
        r, expected,
        "oracle entry {:?}: expected {:?}, got {:?}; {}",
        entry.name, expected, r, entry.description
    );

    let expected_remaining = entry.expected_remaining_len.unwrap_or(1);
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

/// Run the `two_sender_a_order` scenario:
///
/// Interleaved sends from A=[10,11] and B=[20,21] arrive at receiver C in
/// order [10, 20, 11, 21].  Selective receive for "A-tagged" messages
/// (Int in [10..19]) must yield 10 then 11 -- within-sender FIFO preserved.
///
/// OTP authority: `erl_proc_sig_queue.c`
/// `erts_proc_sig_handle_incoming_signals` -- signals processed in arrival
/// order; no reorder. Sender-to-receiver FIFO is the BEAM contract.
fn run_two_sender_a_order(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    // Interleaved arrival: A sends 10, B sends 20, A sends 11, B sends 21.
    mb.push(int(10));
    mb.push(int(20));
    mb.push(int(11));
    mb.push(int(21));

    // A-tagged: integers in [10,19].
    let is_a = |t: &Term| matches!(t.view(), ReprView::Int(n) if (10..20).contains(&n));

    let r1 = mb.try_receive(is_a);
    let exp1 = parse_expected_consumed(entry.expected_first_consumed.as_deref().unwrap_or("10"));
    assert_eq!(
        r1, exp1,
        "oracle entry {:?}: first A-receive expected {:?}, got {:?}; {}",
        entry.name, exp1, r1, entry.description
    );

    let r2 = mb.try_receive(is_a);
    let exp2 = parse_expected_consumed(entry.expected_second_consumed.as_deref().unwrap_or("11"));
    assert_eq!(
        r2, exp2,
        "oracle entry {:?}: second A-receive expected {:?}, got {:?}; {}",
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

    // The two B-tagged messages must survive in arrival order: [20, 21].
    let remaining: Vec<i64> = mb
        .drain()
        .map(|t| match t.view() {
            ReprView::Int(n) => n,
            _ => panic!("unexpected term variant in two_sender_a_order"),
        })
        .collect();
    assert_eq!(
        remaining,
        vec![20, 21],
        "oracle entry {:?}: B-tagged survivors must be [20, 21] in arrival order",
        entry.name
    );
}

/// Run the `two_sender_b_order` scenario:
///
/// Same interleaved queue [10, 20, 11, 21]. After draining A-tagged messages
/// (two receives of is_a) the remaining queue is [20, 21]. Selective receive
/// for B-tagged (Int >= 20) must yield 20 then 21.
fn run_two_sender_b_order(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    mb.push(int(10));
    mb.push(int(20));
    mb.push(int(11));
    mb.push(int(21));

    // Drain A-tagged first (to set up a state where only B-tagged remain).
    let is_a = |t: &Term| matches!(t.view(), ReprView::Int(n) if (10..20).contains(&n));
    mb.try_receive(is_a); // consumes 10
    mb.try_receive(is_a); // consumes 11

    // Now receive B-tagged in order.
    let is_b = |t: &Term| matches!(t.view(), ReprView::Int(n) if n >= 20);

    let r1 = mb.try_receive(is_b);
    let exp1 = parse_expected_consumed(entry.expected_first_consumed.as_deref().unwrap_or("20"));
    assert_eq!(
        r1, exp1,
        "oracle entry {:?}: first B-receive expected {:?}, got {:?}; {}",
        entry.name, exp1, r1, entry.description
    );

    let r2 = mb.try_receive(is_b);
    let exp2 = parse_expected_consumed(entry.expected_second_consumed.as_deref().unwrap_or("21"));
    assert_eq!(
        r2, exp2,
        "oracle entry {:?}: second B-receive expected {:?}, got {:?}; {}",
        entry.name, exp2, r2, entry.description
    );

    let expected_remaining = entry.expected_remaining_len.unwrap_or(0);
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

/// Encode a tagged tuple as a single integer sentinel: tag * 10 + payload.
///
/// Avoids AtomIndex construction in oracle tests.  Tag 1 = "tag1"; tag 2 =
/// "tag2".  A tagged message `{tag1, 1}` is encoded as `Int(11)`, `{tag2, 2}`
/// as `Int(22)`, `{tag1, 3}` as `Int(13)`.  The predicate extracts the tag
/// digit from the tens position.
fn tagged(tag: i64, payload: i64) -> Term {
    int(tag * 10 + payload)
}

fn tag_of(t: &Term) -> Option<i64> {
    match t.view() {
        ReprView::Int(n) => Some(n / 10),
        _ => None,
    }
}

/// Run the `multi_guard_tag2_first` scenario:
///
/// Queue: [{tag1,1}, {tag2,2}, {tag1,3}] (encoded as [11, 22, 13]).
/// Selective receive matching tag2 must skip 11, consume 22.
/// Remaining: [11, 13].
fn run_multi_guard_tag2_first(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    mb.push(tagged(1, 1)); // 11
    mb.push(tagged(2, 2)); // 22
    mb.push(tagged(1, 3)); // 13

    let is_tag2 = |t: &Term| tag_of(t) == Some(2);

    let r = mb.try_receive(is_tag2);
    let expected = parse_expected_consumed(entry.expected_consumed.as_deref().unwrap_or("22"));
    assert_eq!(
        r, expected,
        "oracle entry {:?}: expected {:?}, got {:?}; {}",
        entry.name, expected, r, entry.description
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

    // Remaining must be [tag1:1, tag1:3] == [11, 13] in arrival order.
    let remaining: Vec<i64> = mb
        .drain()
        .map(|t| match t.view() {
            ReprView::Int(n) => n,
            _ => panic!("unexpected term variant in multi_guard_tag2_first"),
        })
        .collect();
    assert_eq!(
        remaining,
        vec![11, 13],
        "oracle entry {:?}: non-matching messages must survive in arrival order",
        entry.name
    );
}

/// Run the `multi_guard_tag1_after_tag2` scenario:
///
/// Queue: [11, 22, 13].  First receive tag2 -> 22.  Then receive tag1 from
/// remaining [11, 13] (save_ptr reset to 0 after consume) -> 11.
/// Remaining: [13].
fn run_multi_guard_tag1_after_tag2(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    mb.push(tagged(1, 1)); // 11
    mb.push(tagged(2, 2)); // 22
    mb.push(tagged(1, 3)); // 13

    let is_tag2 = |t: &Term| tag_of(t) == Some(2);
    let is_tag1 = |t: &Term| tag_of(t) == Some(1);

    let r1 = mb.try_receive(is_tag2);
    let exp1 = parse_expected_consumed(entry.expected_first_consumed.as_deref().unwrap_or("22"));
    assert_eq!(
        r1, exp1,
        "oracle entry {:?}: first receive (tag2) expected {:?}, got {:?}; {}",
        entry.name, exp1, r1, entry.description
    );

    // After consuming 22, save_ptr resets to 0. Remaining: [11, 13].
    // Next receive (tag1) must scan from head and return 11.
    let r2 = mb.try_receive(is_tag1);
    let exp2 = parse_expected_consumed(entry.expected_second_consumed.as_deref().unwrap_or("11"));
    assert_eq!(
        r2, exp2,
        "oracle entry {:?}: second receive (tag1) expected {:?}, got {:?}; {}",
        entry.name, exp2, r2, entry.description
    );

    let expected_remaining = entry.expected_remaining_len.unwrap_or(1);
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

/// Run the `exit_signal_queued` scenario:
///
/// BEAM (erl_proc_sig_queue.c): when trap_exit=true, an EXIT signal is
/// converted to a message `{'EXIT', From, Reason}` and pushed into the
/// mailbox at arrival position.  Ordinary messages before and after the EXIT
/// message stay in their positions; a selective receive that does not match
/// the EXIT tuple leaves it in place.
///
/// Simulated: push [Int(1), Int(999), Int(2)] where 999 is the EXIT sentinel.
/// Receive matching ordinary (non-999) -> 1; [999, 2] remain.
fn run_exit_signal_queued(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    mb.push(int(1)); // ordinary message before EXIT
    mb.push(int(999)); // EXIT signal sentinel
    mb.push(int(2)); // ordinary message after EXIT

    // Ordinary receive: match anything that is NOT the EXIT sentinel.
    let is_ordinary = |t: &Term| matches!(t.view(), ReprView::Int(n) if n != 999);

    let r = mb.try_receive(is_ordinary);
    let expected = parse_expected_consumed(entry.expected_consumed.as_deref().unwrap_or("1"));
    assert_eq!(
        r, expected,
        "oracle entry {:?}: expected {:?}, got {:?}; {}",
        entry.name, expected, r, entry.description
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

    // EXIT sentinel and ordinary_2 must survive in arrival order.
    let remaining: Vec<i64> = mb
        .drain()
        .map(|t| match t.view() {
            ReprView::Int(n) => n,
            _ => panic!("unexpected term variant in exit_signal_queued"),
        })
        .collect();
    assert_eq!(
        remaining,
        vec![999, 2],
        "oracle entry {:?}: EXIT sentinel and trailing ordinary must survive in order",
        entry.name
    );
}

/// Run the `exit_signal_consumed` scenario:
///
/// Same queue [1, 999, 2].  First receive ordinary -> 1 (as in previous
/// scenario).  Then receive matching the EXIT sentinel -> 999; [2] remains.
/// This verifies the EXIT message is dequeued when a matching receive runs.
fn run_exit_signal_consumed(entry: &MailboxOracleEntry) {
    let mut mb = Mailbox::new();
    mb.push(int(1));
    mb.push(int(999));
    mb.push(int(2));

    let is_ordinary = |t: &Term| matches!(t.view(), ReprView::Int(n) if n != 999);
    let is_exit = |t: &Term| matches!(t.view(), ReprView::Int(n) if n == 999);

    let r1 = mb.try_receive(is_ordinary);
    let exp1 = parse_expected_consumed(entry.expected_first_consumed.as_deref().unwrap_or("1"));
    assert_eq!(
        r1, exp1,
        "oracle entry {:?}: first receive (ordinary) expected {:?}, got {:?}; {}",
        entry.name, exp1, r1, entry.description
    );

    let r2 = mb.try_receive(is_exit);
    let exp2 = parse_expected_consumed(entry.expected_second_consumed.as_deref().unwrap_or("999"));
    assert_eq!(
        r2, exp2,
        "oracle entry {:?}: second receive (EXIT) expected {:?}, got {:?}; {}",
        entry.name, exp2, r2, entry.description
    );

    let expected_remaining = entry.expected_remaining_len.unwrap_or(1);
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
            "timeout_reset" => run_timeout_reset(entry),
            "two_sender_a_order" => run_two_sender_a_order(entry),
            "two_sender_b_order" => run_two_sender_b_order(entry),
            "multi_guard_tag2_first" => run_multi_guard_tag2_first(entry),
            "multi_guard_tag1_after_tag2" => run_multi_guard_tag1_after_tag2(entry),
            "exit_signal_queued" => run_exit_signal_queued(entry),
            "exit_signal_consumed" => run_exit_signal_consumed(entry),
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
        oracle.provenance.otp_version, "29.0.1",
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
    assert_eq!(oracle.provenance.otp_version, "29.0.1");
}
