//! Tests for `erly_trace::events::probe`.
//!
//! Coverage:
//! - Positive: real generic trace fixtures (the committed corpus under
//!   `fixtures/events/`), an Op==1 drop-notification frame, arity < 4
//!   tuples, and non-tuple bodies.
//! - Within-family negative: fprof fixture bytes (their first record is
//!   fprof's `{trace_ts, Pid, call, MFA, {cp, _}, TS}` call record, whose
//!   `{cp, _}` annotation only fprof installs) must probe `false`.
//! - Outside-family negatives: disk_log segments (whose magic shares the
//!   Op==1 lead byte), raw ETF bytes, text, empty, all-zero.

use erly_etf::{Term, encode_with_prefix};
use erly_symbols::{Atom, Pid};
use erly_trace::events::probe;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a minimal Op==0 frame header (no actual body needed for the probe):
/// [op=0x00] [size_be: 4 bytes] [ETF_VERSION=0x83] [tag] [extra...]
fn op0_frame(tag: u8, extra: &[u8]) -> Vec<u8> {
    // size = 2 + extra.len() (version byte + tag byte + extra)
    let body_len = 2u32 + extra.len() as u32;
    let mut v = vec![0x00];
    v.extend_from_slice(&body_len.to_be_bytes());
    v.push(0x83); // ETF version
    v.push(tag);
    v.extend_from_slice(extra);
    v
}

/// Build a minimal Op==1 drop-notification frame:
/// [op=0x01] [drop_count_be: 4 bytes]
fn op1_frame(drop_count: u32) -> Vec<u8> {
    let mut v = vec![0x01];
    v.extend_from_slice(&drop_count.to_be_bytes());
    v
}

/// Encode a term as a complete Op==0 frame (op byte, size, ETF body).
fn op0_frame_with_term(term: &Term) -> Vec<u8> {
    let body = encode_with_prefix(term);
    let mut v = vec![0x00u8];
    v.extend_from_slice(&(body.len() as u32).to_be_bytes());
    v.extend_from_slice(&body);
    v
}

/// A plain generic trace event, as a `dbg` session writes it.
fn generic_trace_event(tag: &str, arity_elements: Vec<Term>) -> Term {
    Term::Tuple(
        std::iter::once(Term::Atom(Atom::known(tag)))
            .chain(arity_elements)
            .collect(),
    )
}

fn pid() -> Term {
    Term::Pid(Pid::new(Atom::known("nonode@nohost"), 1, 0, 1))
}

// ---------------------------------------------------------------------------
// Positive cases
// ---------------------------------------------------------------------------

#[test]
fn positive_op1_drop_notification() {
    // An Op==1 frame with a non-magic continuation is a trace-events
    // frame within this format family: fprof records are Op==0 ETF
    // frames, so Op==1 is definitively not fprof. (Op==1 is not
    // unambiguous in general: disk_log segments share the lead byte,
    // and the probe excludes them via the magic check below.)
    let bytes = op1_frame(5);
    assert!(
        probe(&bytes),
        "Op==1 drop frame should probe true for trace-events"
    );
}

#[test]
fn positive_op0_small_tuple_arity_3() {
    // Op==0 with SMALL_TUPLE_EXT (104) and arity 3: too short for any
    // fprof call record, so the probe accepts it on the framing prefix
    // alone (probe is a framing-level check; it decodes only when the
    // arity is shared with fprof). trace-events accepts it; fprof
    // rejects it.
    let bytes = op0_frame(104 /* SMALL_TUPLE_EXT */, &[0x03 /* arity=3 */]);
    assert!(
        probe(&bytes),
        "Op==0 / SMALL_TUPLE_EXT / arity=3 should probe true for trace-events"
    );
}

#[test]
fn positive_generic_trace_fixtures() {
    // Every committed generic trace fixture must probe true: stock dbg
    // output routinely opens with {trace, Pid, call, MFA} (arity 4) or
    // {trace_ts, Pid, send, Msg, To, TS} (arity 6), shapes that the old
    // arity-only discriminator misrouted to the fprof parser.
    for (name, bytes) in [
        (
            "basic-procs",
            include_bytes!("../fixtures/events/basic-procs.trc").as_slice(),
        ),
        (
            "call-return",
            include_bytes!("../fixtures/events/call-return.trc").as_slice(),
        ),
        (
            "gc-events",
            include_bytes!("../fixtures/events/gc-events.trc").as_slice(),
        ),
        (
            "port-link",
            include_bytes!("../fixtures/events/port-link.trc").as_slice(),
        ),
        (
            "send-recv",
            include_bytes!("../fixtures/events/send-recv.trc").as_slice(),
        ),
    ] {
        assert!(probe(bytes), "generic fixture {name} should probe true");
    }
}

#[test]
fn positive_generic_call_event_with_arity_4() {
    // A real {trace, Pid, call, {M, F, A}} record: arity-4 tuple with no
    // {cp, _} annotation, so it is generic trace content.
    let term = generic_trace_event(
        "trace",
        vec![
            pid(),
            Term::Atom(Atom::known("call")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("lists")),
                Term::Atom(Atom::known("reverse")),
                Term::SmallInteger(1),
            ]),
        ],
    );
    let bytes = op0_frame_with_term(&term);
    assert!(probe(&bytes), "generic call event should probe true");
}

#[test]
fn positive_trace_ts_send_event_with_arity_6() {
    let term = generic_trace_event(
        "trace_ts",
        vec![
            pid(),
            Term::Atom(Atom::known("send")),
            Term::Atom(Atom::known("hello")),
            pid(),
            Term::Tuple(vec![
                Term::SmallInteger(0),
                Term::SmallInteger(1),
                Term::SmallInteger(2),
            ]),
        ],
    );
    let bytes = op0_frame_with_term(&term);
    assert!(probe(&bytes), "generic trace_ts send should probe true");
}

#[test]
fn positive_op0_non_tuple_tag() {
    // Op==0 with LIST_EXT (108): not a tuple at all, so not fprof-shaped.
    let bytes = op0_frame(108 /* LIST_EXT */, &[]);
    assert!(
        probe(&bytes),
        "Op==0 / LIST_EXT should probe true for trace-events"
    );
}

// ---------------------------------------------------------------------------
// Within-family negative: fprof fixture bytes must probe false
// ---------------------------------------------------------------------------

#[test]
fn negative_within_family_fprof_fixture() {
    // The fprof prime-fold fixture opens with fprof's call record
    // {trace_ts, Pid, call, MFA, {cp, Caller}, TS}; the {cp, _} annotation
    // is installed only by fprof's match spec, so trace-events must reject
    // it to maintain mutual exclusion.
    let fixture = include_bytes!("../fixtures/fprof/prime-fold-typical/fprof.trace");
    assert!(
        !probe(fixture),
        "fprof fixture (call record with {{cp, _}}) should probe FALSE for trace-events"
    );
}

#[test]
fn negative_within_family_synthetic_cp_call_record() {
    // Synthetic fprof call record: {trace_ts, Pid, call, MFA, {cp, MFA}, TS}.
    let cp_record = Term::Tuple(vec![
        Term::Atom(Atom::known("trace_ts")),
        pid(),
        Term::Atom(Atom::known("call")),
        Term::Tuple(vec![
            Term::Atom(Atom::known("lists")),
            Term::Atom(Atom::known("foreach_1")),
            Term::SmallInteger(2),
        ]),
        Term::Tuple(vec![
            Term::Atom(Atom::known("cp")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("fprof")),
                Term::Atom(Atom::known("trace_on")),
                Term::SmallInteger(3),
            ]),
        ]),
        Term::Tuple(vec![
            Term::Integer(1779),
            Term::Integer(663676),
            Term::Integer(898453),
        ]),
    ]);
    let bytes = op0_frame_with_term(&cp_record);
    assert!(!probe(&bytes), "fprof call record should probe false");
    #[cfg(feature = "profilers")]
    assert!(
        erly_trace::fprof::probe(&bytes),
        "the same bytes are fprof's claim (profilers feature)"
    );
}

#[test]
fn negative_truncated_arity_4_body() {
    // An arity >= 4 tuple whose body is truncated cannot run the content
    // check; by contract that is an acceptable false negative.
    let bytes = op0_frame(104 /* SMALL_TUPLE_EXT */, &[0x04 /* arity=4 */]);
    assert!(
        !probe(&bytes),
        "truncated arity-4 body should probe false for trace-events"
    );
}

// ---------------------------------------------------------------------------
// Outside-family negatives
// ---------------------------------------------------------------------------

// Outside-family negatives. The committed bytes live under this
// package's own fixtures (copies of the erly-storage / erly-syntax
// corpus files) so the published crate's tests compile standalone.
const DETS_BYTES: &[u8] = include_bytes!("../fixtures/probe/set-typical.dets");
const GLEAM_BYTES: &[u8] = include_bytes!("../fixtures/probe/gleam_external.cache");

// disk_log halt and wrap segments share the Op==1 lead byte via the
// ?LOGMAGIC = <<1,2,3,4>> header (kernel/src/disk_log.hrl); the probe
// excludes the magic so a detection ladder routes them to the disk-log
// reader instead of misclassifying them as drop-opener trace files.
const DISK_LOG_HALT_BYTES: &[u8] = include_bytes!("../fixtures/probe/halt-typical.log");
const DISK_LOG_WRAP_BYTES: &[u8] = include_bytes!("../fixtures/probe/wrap-typical.1");

#[test]
fn probe_false_for_dets() {
    assert!(!probe(DETS_BYTES));
}

#[test]
fn probe_false_for_disk_log_segments() {
    assert!(!probe(DISK_LOG_HALT_BYTES), "disk_log halt segment");
    assert!(!probe(DISK_LOG_WRAP_BYTES), "disk_log wrap segment");
}

#[test]
fn op1_with_non_disk_log_count_still_probes_true() {
    // A genuine drop count is excluded only when bytes[1..4] are exactly
    // the magic continuation 02 03 04; any other count probes true.
    let bytes = op1_frame(0x0403_0201);
    assert!(probe(&bytes), "drop count 0x04030201 is not the magic");
}

#[test]
fn probe_false_for_gleam_cache() {
    assert!(!probe(GLEAM_BYTES));
}

#[test]
fn negative_empty() {
    assert!(!probe(&[]), "empty should probe false");
}

#[test]
fn negative_all_zero() {
    // All-zero bytes fail several structural conditions at once (size 0
    // in the header, and no valid ETF version or tuple shape behind it),
    // so this is a junk-input control, not a single-guard isolation.
    // negative_size_zero below isolates the size rule with a valid
    // version byte.
    assert!(!probe(&[0u8; 16]), "all-zero should probe false");
}

#[test]
fn negative_raw_etf_bytes() {
    // Raw ETF file: starts with 0x83 (ETF version), not an Op byte.
    let etf_prefix = [0x83u8, 0x68, 0x04]; // version + SMALL_TUPLE_EXT + arity=4
    assert!(!probe(&etf_prefix), "raw ETF bytes should probe false");
}

#[test]
fn negative_text_bytes() {
    let text = b"=erl_crash_dump:1.4\n";
    assert!(!probe(text), "crash dump text should probe false");
}

#[test]
fn negative_size_zero() {
    // Rejection control for a zero declared size. The `size < 2` prefix
    // rule (an Op==0 body must cover the inspected version and tag
    // bytes) also rejects this input, so it pins the rejection rather
    // than a single guard; the cap test isolates the upper bound.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x00, 0x83, 0x70];
    assert!(!probe(&bytes), "Op==0 with size=0 should probe false");
}

#[test]
fn negative_size_exceeds_cap() {
    // An arity-3 tuple prefix is accepted on framing alone (no body
    // decode), so patching only its declared size past the 16 MiB cap
    // isolates the size guard: with the cap removed the same bytes
    // would still probe true.
    let mut bytes = op0_frame(104 /* SMALL_TUPLE_EXT */, &[0x03 /* arity=3 */]);
    assert!(
        probe(&bytes),
        "arity-3 prefix should probe true before patching"
    );
    let over: u32 = 16 * 1024 * 1024 + 1;
    bytes[1..5].copy_from_slice(&over.to_be_bytes());
    assert!(!probe(&bytes), "size over 16 MiB should probe false");
}

#[test]
fn negative_declared_size_smaller_than_inspected_prefix() {
    // The header declares a 1-byte body, but the probe inspects the
    // version byte at offset 5 (inside the body) and the tag byte at
    // offset 6 (outside it). A declared body that cannot cover the
    // inspected metadata is not structurally consistent and must
    // probe false, even though the bytes themselves are present in
    // the slice. ATOM_EXT (100) as the tag keeps the tuple-content
    // decode out of the picture so this pins the extent rule itself.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x01, 0x83, 0x64];
    assert!(
        !probe(&bytes),
        "declared 1-byte body cannot cover the inspected tag byte"
    );
    // Two-byte body: version + tag fit, but the tuple arity byte at
    // offset 7 would fall outside the declared body.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x02, 0x83, 0x68, 0x04];
    assert!(
        !probe(&bytes),
        "declared 2-byte body cannot cover the inspected tuple arity"
    );
    // The same layout with a body that covers the full inspected
    // prefix is the well-formed control.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x03, 0x83, 0x64];
    assert!(
        probe(&bytes),
        "3-byte body over version/tag is the well-formed shape"
    );
}

#[test]
fn negative_truncated_to_4_bytes() {
    // Op==0 needs at least 7 bytes for the probe; 4 bytes is insufficient.
    let bytes = [0x00u8, 0x00, 0x00, 0x00];
    assert!(!probe(&bytes), "4-byte input should probe false");
}

#[test]
fn negative_wrong_etf_version() {
    // Op==0 with a non-0x83 byte at offset 5. The frame is otherwise
    // complete (SMALL_TUPLE_EXT arity 3 behind the version byte probes
    // true), so the version check alone decides the result.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x10, 0x84, 0x68, 0x03];
    assert!(!probe(&bytes), "wrong ETF version byte should probe false");
    // The identical frame with the correct version byte is the control.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x10, 0x83, 0x68, 0x03];
    assert!(probe(&bytes), "same frame with 0x83 should probe true");
}

#[test]
fn negative_unknown_op_byte() {
    // Op==2 is not a valid trace-file op.
    let bytes = [0x02u8, 0x00, 0x00, 0x00, 0x05];
    assert!(!probe(&bytes), "op=2 should probe false");
}
