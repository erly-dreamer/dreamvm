//! Unit tests for the post-handshake Connection state machine.
//!
//! Some tests feed hand-computed canonical byte vectors derived from the
//! OTP wire-format references; others build frames with the ETF encoders or
//! typed `DistMessage` values and assert the state machine produces the
//! expected event sequence.
//!
//! Wire-format references:
//!   - `erts/doc/guides/erl_dist_protocol.md` -- canonical wire spec
//!   - `erts/emulator/beam/dist.h` -- enum dop opcode values
//!   - `erts/emulator/beam/external.h` -- ETF tag bytes

use erly_dist::{AltactTarget, Connection, DFlag, DFlags, DistEvent, DistMessage, MonitorTarget};
use erly_etf::{NativeRecord, Term, encode_term, encode_with_prefix};
use erly_symbols::{Atom, Pid, Ref};

use MonitorTarget as MT;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Build a 4-byte-prefixed distribution frame from a body.
fn dist_frame(body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(body.len()).expect("fixture body fits in u32");
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(body);
    buf
}

/// Build a `'p'` PASS_THROUGH body matching what real OTP nodes emit when
/// neither atom cache nor fragments are negotiated:
/// ['p', 131, <control ETF bytes>, (optional: 131, <payload ETF bytes>)].
///
/// Reference: `erts/emulator/beam/external.c:407-411` (the OTP
/// emit-side selects PASS_THROUGH when `!acmp && !(dflags &
/// DFLAG_FRAGMENTS)`).
fn dist_body_with_payload(control: &Term, payload: Option<&Term>) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(b'p');
    // encode_with_prefix gives us [131, ...etf...].
    body.extend_from_slice(&encode_with_prefix(control));
    if let Some(p) = payload {
        body.extend_from_slice(&encode_with_prefix(p));
    }
    body
}

/// Legacy `'D' 0x00` no-atom-cache header body. Real OTP nodes do NOT
/// emit this shape on the no-cache path (they use `'p'`), but our
/// decoder accepts it for forward-compat with implementations that do.
/// Used by the `decode_accepts_legacy_d0_header` test below.
///
/// Per `erts/doc/guides/erl_ext_dist.md:108-114`: when a distribution
/// header is used the 131 version byte is OMITTED from the terms that
/// follow the header. So the correct wire shape is `['D', 0, <etf_without_131>]`.
fn dist_body_d0_with_payload(control: &Term, payload: Option<&Term>) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(b'D');
    body.push(0u8);
    // No version prefix: encode_term gives raw ETF without the leading 131.
    let mut ctrl_bytes = Vec::new();
    encode_term(control, &mut ctrl_bytes);
    body.extend_from_slice(&ctrl_bytes);
    if let Some(p) = payload {
        let mut pay_bytes = Vec::new();
        encode_term(p, &mut pay_bytes);
        body.extend_from_slice(&pay_bytes);
    }
    body
}

/// Build a complete frame: 4-byte length + dist header + control + optional payload.
fn make_frame(control: &Term, payload: Option<&Term>) -> Vec<u8> {
    dist_frame(&dist_body_with_payload(control, payload))
}

/// Extract the inner `DistMessage` from a `DistEvent::Message`, panicking otherwise.
///
/// Convenience for tests: avoids nested box-deref in match patterns now that
/// `DistEvent::Message` boxes its payload.
fn msg_of(event: &DistEvent) -> &DistMessage {
    match event {
        DistEvent::Message(m) => m.as_ref(),
        other => panic!("expected DistEvent::Message, got {other:?}"),
    }
}

/// Build a test Pid with the given node name, id, serial, and creation.
fn make_pid(node: &str, id: u32, serial: u32, creation: u32) -> Pid {
    let atom = Atom::from_utf8(node.as_bytes()).expect("valid atom");
    Pid::new(atom, id, serial, creation)
}

/// Build a test Ref with a single id word.
fn make_ref(node: &str, creation: u32, id: u32) -> Ref {
    let atom = Atom::from_utf8(node.as_bytes()).expect("valid atom");
    Ref::new(atom, creation, &[id]).expect("valid ref")
}

// ---------------------------------------------------------------------------
// Connection construction
//
// `Handshake::into_connection` is the public path from a completed
// handshake to a Connection, so the helpers below drive a minimal
// acceptor->initiator handshake pair in-process and convert the initiator.
// ---------------------------------------------------------------------------

use erly_dist::{Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

fn make_test_identity(name: &str, creation: u32, role: HandshakeRole) -> HandshakeIdentity {
    HandshakeIdentity::new(
        NodeName::parse(name).expect("valid node name"),
        creation,
        role,
        DFlags::default(),
    )
}

/// Build a Connection by driving a full acceptor->initiator handshake pair.
///
/// Returns the initiator-side Connection; both sides use the default flags.
fn make_connection_via_handshake() -> Connection {
    make_connection_via_handshake_with(DFlags::default())
}

/// Like [`make_connection_via_handshake`], but the initiator side advertises
/// `init_flags` instead of the default word.
fn make_connection_via_handshake_with(init_flags: DFlags) -> Connection {
    let init_id = HandshakeIdentity::new(
        NodeName::parse("a@localhost").expect("valid"),
        1,
        HandshakeRole::Initiator,
        init_flags,
    );
    let peer_name = NodeName::parse("b@localhost").expect("valid");
    let cookie = "testcookie";

    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, peer_name, cookie, 2, 12345678);

    let acc_id = make_test_identity("b@localhost", 2, HandshakeRole::Acceptor);
    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 87654321);

    // Feed initiator's send_name to acceptor.
    let acc_events = acceptor.feed_bytes(&init_bytes);
    let mut acc_write_bytes: Vec<u8> = Vec::new();
    for evt in &acc_events {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            acc_write_bytes.extend_from_slice(bytes);
        }
    }

    // Feed acceptor's status + challenge to initiator.
    let init_events = initiator.feed_bytes(&acc_write_bytes);
    let mut init_write_bytes: Vec<u8> = Vec::new();
    for evt in &init_events {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            init_write_bytes.extend_from_slice(bytes);
        }
    }

    // Feed initiator's challenge_reply to acceptor.
    let acc_events2 = acceptor.feed_bytes(&init_write_bytes);
    let mut acc_write_bytes2: Vec<u8> = Vec::new();
    for evt in &acc_events2 {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            acc_write_bytes2.extend_from_slice(bytes);
        }
    }

    // Feed acceptor's challenge_ack to initiator.
    let _init_events2 = initiator.feed_bytes(&acc_write_bytes2);

    // Now consume the initiator into a Connection.
    initiator.into_connection().expect("handshake complete")
}

/// Build a Connection with `DFLAG_FRAGMENTS` explicitly cleared.
///
/// Used by the "graceful skip" fragment tests: when `DFLAG_FRAGMENTS` is not
/// negotiated, arriving fragment frames emit `DistEvent::FragmentFrame`
/// (skipped non-fatally) rather than going through the reassembly path.
fn make_connection_without_fragments() -> Connection {
    let flags = DFlags::default().clear(DFlag::Fragments);
    let init_id = HandshakeIdentity::new(
        NodeName::parse("a@localhost").expect("valid"),
        1,
        HandshakeRole::Initiator,
        flags,
    );
    let peer_name = NodeName::parse("b@localhost").expect("valid");
    let cookie = "testcookie";

    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, peer_name, cookie, 2, 12345678);

    let acc_id = HandshakeIdentity::new(
        NodeName::parse("b@localhost").expect("valid"),
        2,
        HandshakeRole::Acceptor,
        flags,
    );
    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 87654321);

    let acc_events = acceptor.feed_bytes(&init_bytes);
    let mut acc_write_bytes: Vec<u8> = Vec::new();
    for evt in &acc_events {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            acc_write_bytes.extend_from_slice(bytes);
        }
    }

    let init_events = initiator.feed_bytes(&acc_write_bytes);
    let mut init_write_bytes: Vec<u8> = Vec::new();
    for evt in &init_events {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            init_write_bytes.extend_from_slice(bytes);
        }
    }

    let acc_events2 = acceptor.feed_bytes(&init_write_bytes);
    let mut acc_write_bytes2: Vec<u8> = Vec::new();
    for evt in &acc_events2 {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            acc_write_bytes2.extend_from_slice(bytes);
        }
    }

    let _init_events2 = initiator.feed_bytes(&acc_write_bytes2);
    initiator
        .into_connection()
        .expect("handshake complete without fragments")
}

// ---------------------------------------------------------------------------
// Wire-shape assertions: encoder must emit OTP-compatible bytes
// ---------------------------------------------------------------------------

/// Pin the encoder's output when `DFLAG_DIST_HDR_ATOM_CACHE` is negotiated:
/// the encoder must emit the OTP-compatible `[131, 'D', N, ...]` distribution
/// header per `erts/emulator/beam/external.c:482-663` (finalize pass).
///
/// The `make_connection_via_handshake` helper negotiates both sides using
/// `DFlags::default()`, which includes `DistHdrAtomCache`.  A regression that
/// emits `'p'` when the cache is active would fail this test.
#[test]
fn send_emits_dist_header_when_cache_negotiated() {
    let mut conn = make_connection_via_handshake();
    assert!(
        conn.atom_cache_stats().is_some(),
        "atom cache should be active after negotiating DFlags::default()"
    );

    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let frame = conn
        .send(DistMessage::Link {
            from: pid_a,
            to: pid_b,
        })
        .expect("encode succeeds");

    // Frame layout: [len:u32][body].
    // With atom-cache active, body = [131, 'D', N, (flags), ..., ctrl_term].
    // Per OTP external.c:500 the ctrl_term is NOT preceded by VERSION_MAGIC (131).
    // Link carries two Pids, so the node atoms are cacheable structured-term
    // atoms and the header is [131, 'D', 2, ...].
    assert!(frame.len() >= 7, "frame too short: {}", frame.len());
    let len = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    assert_eq!(
        4 + len,
        frame.len(),
        "length prefix {len} does not match body size"
    );
    assert_eq!(
        frame[4], 131,
        "first body byte must be VERSION_MAGIC (131), got {:#04x}",
        frame[4]
    );
    assert_eq!(
        frame[5], b'D',
        "second body byte must be DIST_HEADER ('D' = 68), got {:#04x}",
        frame[5]
    );
    assert_eq!(frame[6], 2u8, "N must teach both Link pid node atoms");
}

/// A repeated send must reuse taught cache slots: the teachings staged by
/// the first frame are applied once the frame is admitted, so the second
/// frame's distribution header carries cache references instead of new
/// entries.
#[test]
fn send_applies_staged_cache_teachings_after_admission() {
    let mut conn = make_connection_via_handshake();
    let to = make_pid("b@host", 2, 0, 1);
    let msg = || DistMessage::Send {
        to: to.clone(),
        message: Term::Atom(Atom::from_utf8(b"unique_cache_probe_atom").expect("valid")),
        trace_token: None,
    };

    let first = conn.send(msg()).expect("first encode");
    let second = conn.send(msg()).expect("second encode");
    assert!(
        second.len() < first.len(),
        "second send must reuse taught cache slots: {} < {}",
        second.len(),
        first.len()
    );
}

/// When the connection was created without `DistHdrAtomCache` in the
/// negotiated flags, the encoder emits `'p'` PASS_THROUGH per
/// `erts/emulator/beam/external.c:407-411`.
///
/// Only `DistHdrAtomCache` is cleared here; the rest of `DFlags::default()`
/// (including `DFLAG_FRAGMENTS`) stays set. That is the combination the
/// no-cache encoder path selects for: the header choice depends only on the
/// atom-cache flag, and the small Link frame stays below the fragment
/// threshold.
#[test]
fn send_emits_pass_through_when_cache_not_negotiated() {
    use erly_dist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};

    fn make_no_cache_identity(name: &str, creation: u32, role: HandshakeRole) -> HandshakeIdentity {
        let flags = DFlags::default().clear(DFlag::DistHdrAtomCache);
        HandshakeIdentity::new(
            erly_symbols::NodeName::parse(name).expect("valid"),
            creation,
            role,
            flags,
        )
    }

    let init_id = make_no_cache_identity("a@localhost", 1, HandshakeRole::Initiator);
    let peer_name = erly_symbols::NodeName::parse("b@localhost").expect("valid");
    let cookie = "testcookie";

    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, peer_name, cookie, 2, 12345678);

    let acc_id = make_no_cache_identity("b@localhost", 2, HandshakeRole::Acceptor);
    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 87654321);

    let acc_events = acceptor.feed_bytes(&init_bytes);
    let mut acc_write: Vec<u8> = Vec::new();
    for evt in &acc_events {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            acc_write.extend_from_slice(bytes);
        }
    }
    let init_events = initiator.feed_bytes(&acc_write);
    let mut init_write: Vec<u8> = Vec::new();
    for evt in &init_events {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            init_write.extend_from_slice(bytes);
        }
    }
    let acc_events2 = acceptor.feed_bytes(&init_write);
    let mut acc_write2: Vec<u8> = Vec::new();
    for evt in &acc_events2 {
        if let HandshakeEvent::WriteBytes(bytes) = evt {
            acc_write2.extend_from_slice(bytes);
        }
    }
    let _ = initiator.feed_bytes(&acc_write2);
    let mut conn = initiator.into_connection().expect("handshake complete");

    assert!(
        conn.atom_cache_stats().is_none(),
        "atom cache should be inactive when DistHdrAtomCache is not negotiated"
    );

    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let frame = conn
        .send(DistMessage::Link {
            from: pid_a,
            to: pid_b,
        })
        .expect("encode succeeds");

    assert!(frame.len() >= 6, "frame too short: {}", frame.len());
    let len = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    assert_eq!(4 + len, frame.len(), "length prefix mismatch");
    assert_eq!(
        frame[4], b'p',
        "first body byte must be PASS_THROUGH ('p'), got {:#04x}",
        frame[4]
    );
    assert_eq!(
        frame[5], 131,
        "byte after 'p' must be ETF VERSION_MAGIC (131), got {:#04x}",
        frame[5]
    );
}

/// The decoder must still accept the legacy `'D' 0x00` no-atom-cache
/// header shape for forward-compat with implementations that emit it
/// (some non-OTP dist implementations might).
#[test]
fn decode_accepts_legacy_d0_header() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(1),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
    ]);
    let body = dist_body_d0_with_payload(&control, None);
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1, "expected one event");
    match msg_of(&events[0]) {
        DistMessage::Link {
            from: got_from,
            to: got_to,
        } => {
            assert_eq!(got_from, &from);
            assert_eq!(got_to, &to);
        }
        other => panic!("expected Link decoded from legacy 'D' 0x00 frame; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: tick
// ---------------------------------------------------------------------------

#[test]
fn tick_frame_decoded() {
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&[0, 0, 0, 0]);
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], DistEvent::Tick));
}

#[test]
fn tick_frame_encoded() {
    let mut conn = make_connection_via_handshake();
    let bytes = conn.send_tick();
    assert_eq!(bytes, [0u8, 0, 0, 0]);
}

#[test]
fn multiple_ticks_in_one_call() {
    let mut conn = make_connection_via_handshake();
    let input: Vec<u8> = vec![0, 0, 0, 0, 0, 0, 0, 0];
    let events = conn.feed_bytes(&input);
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], DistEvent::Tick));
    assert!(matches!(events[1], DistEvent::Tick));
}

#[test]
fn nodedown_reason_variants_are_distinct_event_payloads() {
    use erly_dist::NodeDownReason;
    use std::fmt;

    #[derive(Debug)]
    struct StaticMsg(&'static str);
    impl fmt::Display for StaticMsg {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }
    impl std::error::Error for StaticMsg {}

    let closed = DistEvent::Closed {
        reason: NodeDownReason::ConnectionClosed,
    };
    let timeout = DistEvent::Closed {
        reason: NodeDownReason::NetTickTimeout,
    };
    let send_failed = DistEvent::Closed {
        reason: NodeDownReason::SendNetTickFailed {
            source: std::sync::Arc::new(StaticMsg("tick write failed")),
        },
    };

    assert!(matches!(
        closed,
        DistEvent::Closed {
            reason: NodeDownReason::ConnectionClosed
        }
    ));
    assert!(matches!(
        timeout,
        DistEvent::Closed {
            reason: NodeDownReason::NetTickTimeout
        }
    ));
    match send_failed {
        DistEvent::Closed {
            reason: NodeDownReason::SendNetTickFailed { source },
        } => assert_eq!(source.to_string(), "tick write failed"),
        other => panic!("expected SendNetTickFailed, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: partial buffering
// ---------------------------------------------------------------------------

#[test]
fn partial_length_prefix_buffered() {
    let mut conn = make_connection_via_handshake();
    // Feed only 3 bytes of a 4-byte tick frame.
    let events = conn.feed_bytes(&[0, 0, 0]);
    assert!(
        events.is_empty(),
        "incomplete prefix should produce no events"
    );

    // Feed the last byte; now we have a complete tick frame.
    let events = conn.feed_bytes(&[0]);
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], DistEvent::Tick));
}

#[test]
fn partial_body_buffered() {
    // Build a Link frame.
    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(1),
        Term::Pid(pid_a),
        Term::Pid(pid_b),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    // Feed only the first half.
    let mid = frame.len() / 2;
    let events = conn.feed_bytes(&frame[..mid]);
    assert!(events.is_empty(), "partial frame body should buffer");

    // Feed the rest.
    let events = conn.feed_bytes(&frame[mid..]);
    assert_eq!(events.len(), 1);
    assert!(matches!(msg_of(&events[0]), DistMessage::Link { .. }));
}

#[test]
fn complete_frame_before_partial_frame_preserves_only_the_unread_suffix() {
    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(1),
        Term::Pid(pid_a.clone()),
        Term::Pid(pid_b.clone()),
    ]);
    let frame = make_frame(&control, None);
    let split = frame.len() / 2;

    let mut first_read = vec![0, 0, 0, 0];
    first_read.extend_from_slice(&frame[..split]);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&first_read);
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], DistEvent::Tick));

    let events = conn.feed_bytes(&frame[split..]);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Link { from, to } => {
            assert_eq!(from, &pid_a);
            assert_eq!(to, &pid_b);
        }
        other => panic!("expected the buffered suffix to decode as Link; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: LINK (op 1)
// ---------------------------------------------------------------------------

#[test]
fn link_decode() {
    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(1),
        Term::Pid(pid_a.clone()),
        Term::Pid(pid_b.clone()),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Link { from, to } => {
            assert_eq!(from, &pid_a);
            assert_eq!(to, &pid_b);
        }
        other => panic!("expected Link, got {other:?}"),
    }
}

#[test]
fn link_encode() {
    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let msg = DistMessage::Link {
        from: pid_a.clone(),
        to: pid_b.clone(),
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode succeeds");

    // Round-trip: decode what we encoded.
    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Link { from, to } => {
            assert_eq!(from, &pid_a);
            assert_eq!(to, &pid_b);
        }
        other => panic!("expected Link, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: SEND (op 2)
// ---------------------------------------------------------------------------

#[test]
fn send_encode() {
    let pid = make_pid("a@host", 1, 0, 1);
    let message = Term::SmallInteger(42);
    let msg = DistMessage::Send {
        to: pid.clone(),
        message: message.clone(),
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Send {
            to,
            message: m,
            trace_token,
        } => {
            assert_eq!(to, &pid);
            assert_eq!(m, &message);
            assert_eq!(trace_token, &None, "plain SEND (op 2) carries no token");
        }
        other => panic!("expected Send, got {other:?}"),
    }
}

/// SEND (op 2) decodes with `am_Empty` (the empty atom `''`) in the Unused
/// sentinel position, which must be accepted: dist.c:1692 sets
/// `sender_id = am_Empty` for the DOP_SEND path. A non-empty atom in the
/// sentinel is rejected by `send_unused_non_empty_atom_rejected` below.
#[test]
fn send_decode() {
    let pid = make_pid("a@host", 1, 0, 1);
    let message = Term::Atom(Atom::known("hello"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(2),
        Term::Atom(Atom::known("")), // Unused sentinel: am_Empty (empty atom)
        Term::Pid(pid.clone()),
    ]);
    let frame = make_frame(&control, Some(&message));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Send {
            to, message: msg, ..
        } => {
            assert_eq!(to, &pid);
            assert_eq!(msg, &message);
        }
        other => panic!("expected Send, got {other:?}"),
    }
}

/// SEND (op 2) with a non-empty atom in the Unused sentinel position must
/// surface `DistError::SendUnusedNotEmpty`.
///
/// OTP's dist.c:2532-2534 asserts (debug-only) that this position is
/// `am_Empty`; we surface violations as a typed error to catch protocol drift.
#[test]
fn send_unused_non_empty_atom_rejected() {
    let pid = make_pid("a@host", 1, 0, 1);
    let message = Term::Atom(Atom::known("hello"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(2),
        Term::Atom(Atom::known("some_atom")), // non-empty atom: must be rejected
        Term::Pid(pid.clone()),
    ]);
    let frame = make_frame(&control, Some(&message));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: erly_dist::DistError::SendUnusedNotEmpty { op, got },
        } => {
            assert_eq!(*op, 2u8);
            assert_eq!(
                *got,
                erly_etf::describe_term(&Term::Atom(Atom::known("some_atom"))),
                "the diagnostic must describe the offending sentinel term"
            );
        }
        other => panic!("expected BadFrame(SendUnusedNotEmpty), got {other:?}"),
    }
    assert!(conn.is_failed());
}
/// SEND (op 2) with `Term::Nil` (empty list) in the Unused sentinel must be
/// rejected -- `Term::Nil` is not an atom.
///
/// Legacy decoders often put Nil there; the validation catches this.
#[test]
fn send_unused_nil_rejected() {
    let pid = make_pid("a@host", 1, 0, 1);
    let message = Term::Atom(Atom::known("hello"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(2),
        Term::Nil, // empty list, NOT am_Empty: must be rejected
        Term::Pid(pid.clone()),
    ]);
    let frame = make_frame(&control, Some(&message));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: erly_dist::DistError::SendUnusedNotEmpty { op, got },
        } => {
            assert_eq!(*op, 2u8);
            assert_eq!(
                *got,
                erly_etf::describe_term(&Term::Nil),
                "the diagnostic must describe the offending sentinel term"
            );
            assert!(matches!(got, erly_etf::TermDescription::List { length: 0 }));
        }
        other => panic!("expected BadFrame(SendUnusedNotEmpty), got {other:?}"),
    }
    assert!(conn.is_failed());
}

// ---------------------------------------------------------------------------
// Tests: EXIT (op 3)
// ---------------------------------------------------------------------------

#[test]
fn exit_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("killed"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(3),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
        reason.clone(),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Exit {
            from: f,
            to: t,
            reason: r,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
        }
        other => panic!("expected Exit, got {other:?}"),
    }
}

#[test]
fn exit_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("normal"));
    let msg = DistMessage::Exit {
        from: from.clone(),
        to: to.clone(),
        reason: reason.clone(),
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Exit {
            from: f,
            to: t,
            reason: r,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
        }
        other => panic!("expected Exit, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: REG_SEND (op 6)
// ---------------------------------------------------------------------------

#[test]
fn reg_send_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_name = Atom::known("my_server");
    let message = Term::Atom(Atom::known("ping"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(6),
        Term::Pid(from.clone()),
        Term::Nil, // Unused
        Term::Atom(to_name.clone()),
    ]);
    let frame = make_frame(&control, Some(&message));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::RegSend {
            from: f,
            to_name: t,
            message: m,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to_name);
            assert_eq!(m, &message);
        }
        other => panic!("expected RegSend, got {other:?}"),
    }
}

#[test]
fn reg_send_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_name = Atom::known("my_server");
    let message = Term::SmallInteger(99);
    let msg = DistMessage::RegSend {
        from: from.clone(),
        to_name: to_name.clone(),
        message: message.clone(),
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::RegSend {
            from: f,
            to_name: t,
            message: m,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to_name);
            assert_eq!(m, &message);
        }
        other => panic!("expected RegSend, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: GROUP_LEADER (op 7)
// ---------------------------------------------------------------------------

#[test]
fn group_leader_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(7),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::GroupLeader { from: f, to: t } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
        }
        other => panic!("expected GroupLeader, got {other:?}"),
    }
}

#[test]
fn group_leader_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let msg = DistMessage::GroupLeader {
        from: from.clone(),
        to: to.clone(),
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::GroupLeader { from: f, to: t } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
        }
        other => panic!("expected GroupLeader, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: EXIT2 (op 8)
// ---------------------------------------------------------------------------

#[test]
fn exit2_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("shutdown"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(8),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
        reason.clone(),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Exit2 {
            from: f,
            to: t,
            reason: r,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
        }
        other => panic!("expected Exit2, got {other:?}"),
    }
}

#[test]
fn exit2_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("normal"));
    let msg = DistMessage::Exit2 {
        from: from.clone(),
        to: to.clone(),
        reason: reason.clone(),
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Exit2 {
            from: f,
            to: t,
            reason: r,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
        }
        other => panic!("expected Exit2, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: MONITOR_P (op 19)
// ---------------------------------------------------------------------------

#[test]
fn monitor_p_pid_target_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_pid = make_pid("b@host", 2, 0, 1);
    let ref_ = make_ref("a@host", 1, 42);
    let control = Term::Tuple(vec![
        Term::SmallInteger(19),
        Term::Pid(from.clone()),
        Term::Pid(to_pid.clone()),
        Term::Reference(ref_.clone()),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::MonitorP {
            from: f,
            to: MT::Pid(t),
            ref_: r,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to_pid);
            assert_eq!(r, &ref_);
        }
        other => panic!("expected MonitorP(Pid), got {other:?}"),
    }
}

#[test]
fn monitor_p_name_target_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let name = Atom::known("my_gen_server");
    let ref_ = make_ref("a@host", 1, 42);
    let control = Term::Tuple(vec![
        Term::SmallInteger(19),
        Term::Pid(from.clone()),
        Term::Atom(name.clone()),
        Term::Reference(ref_.clone()),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::MonitorP {
            from: f,
            to: MT::Name(n),
            ref_: r,
        } => {
            assert_eq!(f, &from);
            assert_eq!(n, &name);
            assert_eq!(r, &ref_);
        }
        other => panic!("expected MonitorP(Name), got {other:?}"),
    }
}

#[test]
fn monitor_p_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = MT::Name(Atom::known("server"));
    let ref_ = make_ref("a@host", 1, 100);
    let msg = DistMessage::MonitorP {
        from: from.clone(),
        to,
        ref_: ref_.clone(),
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::MonitorP {
            from: f,
            to: MT::Name(n),
            ref_: r,
        } => {
            assert_eq!(f, &from);
            assert_eq!(n.as_str(), "server");
            assert_eq!(r, &ref_);
        }
        other => panic!("expected MonitorP, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: DEMONITOR_P (op 20)
// ---------------------------------------------------------------------------

#[test]
fn demonitor_p_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_pid = make_pid("b@host", 2, 0, 1);
    let ref_ = make_ref("a@host", 1, 55);
    let control = Term::Tuple(vec![
        Term::SmallInteger(20),
        Term::Pid(from.clone()),
        Term::Pid(to_pid.clone()),
        Term::Reference(ref_.clone()),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::DemonitorP {
            from: f,
            to: MT::Pid(t),
            ref_: r,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to_pid);
            assert_eq!(r, &ref_);
        }
        other => panic!("expected DemonitorP, got {other:?}"),
    }
}

#[test]
fn demonitor_p_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = MT::Pid(make_pid("b@host", 2, 0, 1));
    let ref_ = make_ref("a@host", 1, 55);
    let msg = DistMessage::DemonitorP { from, to, ref_ };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg.clone()).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    assert_eq!(msg_of(&events[0]), &msg);
}

// ---------------------------------------------------------------------------
// Tests: MONITOR_P_EXIT (op 21)
// ---------------------------------------------------------------------------

#[test]
fn monitor_p_exit_decode() {
    let from_pid = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let ref_ = make_ref("a@host", 1, 77);
    let reason = Term::Atom(Atom::known("noproc"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(21),
        Term::Pid(from_pid.clone()),
        Term::Pid(to.clone()),
        Term::Reference(ref_.clone()),
        reason.clone(),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::MonitorPExit {
            from: MT::Pid(f),
            to: t,
            ref_: r,
            reason: rs,
        } => {
            assert_eq!(f, &from_pid);
            assert_eq!(t, &to);
            assert_eq!(r, &ref_);
            assert_eq!(rs, &reason);
        }
        other => panic!("expected MonitorPExit, got {other:?}"),
    }
}

#[test]
fn monitor_p_exit_encode_roundtrip() {
    let from = MT::Pid(make_pid("a@host", 1, 0, 1));
    let to = make_pid("b@host", 2, 0, 1);
    let ref_ = make_ref("a@host", 1, 77);
    let reason = Term::Atom(Atom::known("noconnection"));
    let msg = DistMessage::MonitorPExit {
        from,
        to,
        ref_,
        reason,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg.clone()).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    assert_eq!(msg_of(&events[0]), &msg);
}

// ---------------------------------------------------------------------------
// Tests: SEND_SENDER (op 22)
// ---------------------------------------------------------------------------

#[test]
fn send_sender_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let message = Term::SmallInteger(7);
    let control = Term::Tuple(vec![
        Term::SmallInteger(22),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
    ]);
    let frame = make_frame(&control, Some(&message));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SendSender {
            from: f,
            to: t,
            message: m,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(m, &message);
        }
        other => panic!("expected SendSender, got {other:?}"),
    }
}

#[test]
fn send_sender_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let message = Term::Atom(Atom::known("payload"));
    let msg = DistMessage::SendSender {
        from: from.clone(),
        to: to.clone(),
        message: message.clone(),
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SendSender {
            from: f,
            to: t,
            message: m,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(m, &message);
        }
        other => panic!("expected SendSender, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: PAYLOAD_EXIT (op 24)
// ---------------------------------------------------------------------------

#[test]
fn payload_exit_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("killed"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(24),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
    ]);
    let frame = make_frame(&control, Some(&reason));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::PayloadExit {
            from: f,
            to: t,
            reason: r,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
        }
        other => panic!("expected PayloadExit, got {other:?}"),
    }
}

#[test]
fn payload_exit_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("normal"));
    let msg = DistMessage::PayloadExit {
        from: from.clone(),
        to: to.clone(),
        reason: reason.clone(),
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::PayloadExit {
            from: f,
            to: t,
            reason: r,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
        }
        other => panic!("expected PayloadExit, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: PAYLOAD_EXIT2 (op 26)
// ---------------------------------------------------------------------------

#[test]
fn payload_exit2_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("crash"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(26),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
    ]);
    let frame = make_frame(&control, Some(&reason));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::PayloadExit2 {
            from: f,
            to: t,
            reason: r,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
        }
        other => panic!("expected PayloadExit2, got {other:?}"),
    }
}

#[test]
fn payload_exit2_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("shutdown"));
    let msg = DistMessage::PayloadExit2 {
        from,
        to,
        reason,
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg.clone()).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    assert_eq!(msg_of(&events[0]), &msg);
}

// ---------------------------------------------------------------------------
// Tests: PAYLOAD_MONITOR_P_EXIT (op 28)
// ---------------------------------------------------------------------------

#[test]
fn payload_monitor_p_exit_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let ref_ = make_ref("a@host", 1, 88);
    let reason = Term::Atom(Atom::known("noconnection"));
    let control = Term::Tuple(vec![
        Term::SmallInteger(28),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
        Term::Reference(ref_.clone()),
    ]);
    let frame = make_frame(&control, Some(&reason));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::PayloadMonitorPExit {
            from: MT::Pid(f),
            to: t,
            ref_: r,
            reason: rs,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &ref_);
            assert_eq!(rs, &reason);
        }
        other => panic!("expected PayloadMonitorPExit, got {other:?}"),
    }
}

#[test]
fn payload_monitor_p_exit_encode_roundtrip() {
    let from = MT::Pid(make_pid("a@host", 1, 0, 1));
    let to = make_pid("b@host", 2, 0, 1);
    let ref_ = make_ref("a@host", 1, 88);
    let reason = Term::Atom(Atom::known("killed"));
    let msg = DistMessage::PayloadMonitorPExit {
        from,
        to,
        ref_,
        reason,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg.clone()).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    assert_eq!(msg_of(&events[0]), &msg);
}

// ---------------------------------------------------------------------------
// Tests: UNLINK_ID (op 35)
// ---------------------------------------------------------------------------

#[test]
fn unlink_id_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let id: u64 = 12345678;
    let control = Term::Tuple(vec![
        Term::SmallInteger(35),
        Term::Integer(id as i32),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::UnlinkId {
            id: i,
            from: f,
            to: t,
        } => {
            assert_eq!(*i, id);
            assert_eq!(f, &from);
            assert_eq!(t, &to);
        }
        other => panic!("expected UnlinkId, got {other:?}"),
    }
}

#[test]
fn unlink_id_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let id: u64 = 99;
    let msg = DistMessage::UnlinkId {
        id,
        from: from.clone(),
        to: to.clone(),
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::UnlinkId {
            id: i,
            from: f,
            to: t,
        } => {
            assert_eq!(*i, id);
            assert_eq!(f, &from);
            assert_eq!(t, &to);
        }
        other => panic!("expected UnlinkId, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: UNLINK_ID_ACK (op 36)
// ---------------------------------------------------------------------------

#[test]
fn unlink_id_ack_decode() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let id: u64 = 9999;
    let control = Term::Tuple(vec![
        Term::SmallInteger(36),
        Term::Integer(id as i32),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::UnlinkIdAck {
            id: i,
            from: f,
            to: t,
        } => {
            assert_eq!(*i, id);
            assert_eq!(f, &from);
            assert_eq!(t, &to);
        }
        other => panic!("expected UnlinkIdAck, got {other:?}"),
    }
}

#[test]
fn unlink_id_ack_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let id: u64 = 1;
    let msg = DistMessage::UnlinkIdAck { id, from, to };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg.clone()).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    assert_eq!(msg_of(&events[0]), &msg);
}

// ---------------------------------------------------------------------------
// Tests: large u64 for UnlinkId
// ---------------------------------------------------------------------------

#[test]
fn unlink_id_large_u64_encode_roundtrip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    // Value larger than i32::MAX -- requires BigInt encoding.
    let id: u64 = u64::MAX / 2 + 1;
    let msg = DistMessage::UnlinkId { id, from, to };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg.clone()).expect("encode large u64");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    assert_eq!(msg_of(&events[0]), &msg);
}

// ---------------------------------------------------------------------------
// Tests: unsupported / unknown ops
// ---------------------------------------------------------------------------

#[test]
fn dop_unlink_op_4_is_fatal() {
    // Op 4 = DOP_UNLINK. The new link protocol (DOP_UNLINK_ID / _ACK) is
    // mandatory as of OTP 26; OTP routes a received DOP_UNLINK through
    // `goto invalid_message` -> `erts_kill_dist_connection` (dist.c:2276,
    // 3143, 3162). erly mirrors that: op 4 is a fatal `BadFrame { BadOp }`
    // and the connection transitions to failed.
    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(4),
        Term::Pid(pid_a),
        Term::Pid(pid_b),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadOp { op },
        } => {
            assert_eq!(*op, 4u8, "DOP_UNLINK must surface as BadOp(4)");
        }
        other => panic!("expected fatal BadFrame {{ BadOp(4) }}, got {other:?}"),
    }
    // Connection must transition to failed after an obsolete/unknown op,
    // matching OTP's kill-the-connection behaviour.
    assert!(
        conn.is_failed(),
        "connection must be failed after DOP_UNLINK"
    );
}

#[test]
fn bad_op_errors() {
    // Op 255 is not in OTP's enum dop.
    let control = Term::Tuple(vec![
        Term::SmallInteger(255),
        Term::Atom(Atom::known("random")),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: erly_dist::DistError::BadOp { op },
        } => {
            assert_eq!(*op, 255u8);
        }
        other => panic!("expected BadFrame(BadOp), got {other:?}"),
    }
    assert!(conn.is_failed());
}

// ---------------------------------------------------------------------------
// Tests: error cases
// ---------------------------------------------------------------------------

#[test]
fn wrong_arity_errors() {
    // SEND (op 2) expects arity 3; give it arity 2.
    let pid = make_pid("a@host", 1, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(2),
        Term::Pid(pid), // Missing ToPid slot -- only 2 elements total
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: erly_dist::DistError::BadControlTupleArity { op, expected, got },
        } => {
            assert_eq!(*op, 2u8);
            assert_eq!(*expected, 3);
            assert_eq!(*got, 2);
        }
        other => panic!("expected BadFrame(BadControlTupleArity), got {other:?}"),
    }
    assert!(conn.is_failed());
}

#[test]
fn fragment_header_tag_emits_fragment_frame() {
    // A bare 'E' (DIST_FRAG_HEADER) fragment frame (no VERSION_MAGIC prefix).
    // When DFLAG_FRAGMENTS is NOT negotiated the connection skips fragment
    // frames gracefully (emits FragmentFrame, stays alive) rather than failing.
    // body[0] = 'E'; body[1..9] = seq_id (8 BE bytes); body[9..17] = frag_id (8 BE bytes).
    let mut body = vec![b'E'];
    body.extend_from_slice(&42u64.to_be_bytes()); // seq_id
    body.extend_from_slice(&1u64.to_be_bytes()); // frag_id
    let frame = dist_frame(&body);

    let mut conn = make_connection_without_fragments();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    assert!(
        matches!(
            events[0],
            DistEvent::FragmentFrame {
                seq_id: 42,
                frag_id: 1,
                is_header: true,
            }
        ),
        "expected FragmentFrame(seq 42, frag 1, header), got {:?}",
        events[0]
    );
    // Non-fatal: connection must stay alive.
    assert!(
        !conn.is_failed(),
        "connection must not fail on a fragment frame"
    );
}

#[test]
fn fragment_cont_tag_emits_fragment_frame() {
    // A bare 'F' (DIST_FRAG_CONT) fragment frame (no VERSION_MAGIC prefix).
    // When DFLAG_FRAGMENTS is NOT negotiated, skipped gracefully.
    // body[0] = 'F'; body[1..9] = seq_id (8 BE bytes); body[9..17] = frag_id (8 BE bytes).
    let mut body = vec![b'F'];
    body.extend_from_slice(&42u64.to_be_bytes()); // seq_id
    body.extend_from_slice(&2u64.to_be_bytes()); // frag_id
    let frame = dist_frame(&body);

    let mut conn = make_connection_without_fragments();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    assert!(
        matches!(
            events[0],
            DistEvent::FragmentFrame {
                seq_id: 42,
                frag_id: 2,
                is_header: false,
            }
        ),
        "expected FragmentFrame(seq 42, frag 2, continuation), got {:?}",
        events[0]
    );
    assert!(
        !conn.is_failed(),
        "connection must not fail on a fragment frame"
    );
}

#[test]
fn truncated_fragment_frame_surfaces_bad_frame() {
    // A fragment frame with fewer than 16 bytes after the tag byte is
    // malformed: seq_id and frag_id cannot be decoded. Must surface as
    // BadFrame (fatal) rather than silently returning fabricated (0, 0) ids.
    //
    // Test both the bare-tag path (non-OTP) and the VERSION_MAGIC + tag path
    // (OTP canonical). Both must fail because the id bytes are missing.

    // Bare 'E' with only 3 bytes after the tag (< 16 required).
    let mut body_bare = vec![b'E', 0x00, 0x01, 0x02];
    let frame_bare = dist_frame(&body_bare);

    let mut conn = make_connection_without_fragments();
    let events = conn.feed_bytes(&frame_bare);
    assert_eq!(events.len(), 1, "expected one event for truncated bare 'E'");
    assert!(
        matches!(
            events[0],
            DistEvent::BadFrame {
                source: erly_dist::DistError::BadFraming { .. }
            }
        ),
        "truncated bare 'E' must produce BadFrame, got {:?}",
        events[0]
    );
    assert!(
        conn.is_failed(),
        "connection must be failed after truncated fragment frame"
    );

    // VERSION_MAGIC + 'F' with only 3 bytes after the tag (< 16 required).
    // body[0] = 131, body[1] = 'F', body[2..5] = 3 bytes (not 16).
    body_bare = vec![131u8, b'F', 0x00, 0x01, 0x02];
    let frame_canonical = dist_frame(&body_bare);

    let mut conn2 = make_connection_without_fragments();
    let events2 = conn2.feed_bytes(&frame_canonical);
    assert_eq!(
        events2.len(),
        1,
        "expected one event for truncated canonical 'F'"
    );
    assert!(
        matches!(
            events2[0],
            DistEvent::BadFrame {
                source: erly_dist::DistError::BadFraming { .. }
            }
        ),
        "truncated canonical 'F' must produce BadFrame, got {:?}",
        events2[0]
    );
    assert!(
        conn2.is_failed(),
        "connection must be failed after truncated canonical fragment frame"
    );
}

#[test]
fn unknown_tag_rejected() {
    // Build a frame starting with an arbitrary unrecognised byte (e.g. 0x01).
    let body = vec![0x01u8, 0, 0, 0];
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: erly_dist::DistError::UnknownTag { tag },
        } => {
            assert_eq!(*tag, 0x01u8);
        }
        other => panic!("expected UnknownTag, got {other:?}"),
    }
    assert!(conn.is_failed(), "an unknown tag must fail the connection");
}

/// A frame whose first byte is 131 (VERSION_MAGIC) but whose second byte is
/// neither `'D'` (TAG_DIST_HEADER) nor a fragment tag (`'E'`/`'F'`) is not a
/// valid OTP distribution frame.  OTP's canonical shapes are:
///   - `'p'` (112, PASS_THROUGH) at byte 0: legacy pass-through.
///   - `131 'D' ...` (131 followed by 68): native OTP atom-cache path.
///   - `131 'E'/'F' ...`: version-prefixed fragment frames (accepted by the
///     parser and reassembled when `DFLAG_FRAGMENTS` is negotiated).
///
/// Bare ETF (131 followed by any other tag) has no authority in the OTP dist
/// protocol spec; accepting it defensively is the coerce-on-malformed
/// antipattern.
///
/// Reference: `erts/emulator/beam/dist.c`, `erts/doc/guides/erl_dist_protocol.md`.
#[test]
fn bare_etf_frame_rejected_as_unknown_tag() {
    // Build a frame whose first body byte is 131 (ETF version magic) but
    // whose second byte is NOT 'D'.  OTP never emits this shape; a real peer
    // that tried would be violating the dist protocol.
    let body = vec![131u8, 0x42u8, 0, 0]; // 131 followed by non-'D'
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1, "expected exactly one event");
    match &events[0] {
        DistEvent::BadFrame {
            source: erly_dist::DistError::UnknownTag { tag },
        } => {
            assert_eq!(
                *tag, 131u8,
                "tag byte in error should be 131 (VERSION_MAGIC)"
            );
        }
        other => panic!("expected BadFrame(UnknownTag(131)) for bare-ETF frame, got {other:?}"),
    }
    assert!(conn.is_failed(), "connection must fail after a bad frame");
}

/// Corrupt ETF at the *control-term* stage: a `'D'`+0 frame puts the control
/// term immediately after the zero-count header, so the garbage bytes here
/// occupy the control slot and the decode fails before any payload stage.
#[test]
fn bad_etf_control_term() {
    // Build a 'D'+0 frame with corrupt ETF (random bytes after the header).
    let mut body = Vec::new();
    body.push(b'D');
    body.push(0u8);
    body.push(131u8); // version magic
    // Garbage bytes that are not valid ETF.
    body.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: erly_dist::DistError::EtfDecode { .. },
        } => {}
        other => panic!("expected BadFrame(EtfDecode), got {other:?}"),
    }
    assert!(conn.is_failed());
}

/// Corrupt ETF at the *payload* stage: a valid SEND control tuple followed by
/// a version-prefixed garbage payload must fail the payload decode, proving
/// the two decode stages fail independently.
#[test]
fn bad_etf_payload_stage() {
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(2),
        Term::Atom(Atom::known("")),
        Term::Pid(make_pid("a@localhost", 1, 0, 1)),
    ]);
    let mut body = Vec::new();
    body.push(b'p');
    body.extend_from_slice(&encode_with_prefix(&ctrl));
    body.push(131u8); // payload version magic
    body.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // not valid ETF
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: erly_dist::DistError::EtfDecode { .. },
        } => {}
        other => panic!("expected BadFrame(EtfDecode), got {other:?}"),
    }
    assert!(conn.is_failed());
}

#[test]
fn fatal_stops_processing() {
    // Send a bad frame followed by a tick; only the bad frame should emerge.
    let bad_body = vec![0x01u8, 0, 0, 0]; // unknown tag
    let bad_frame = dist_frame(&bad_body);
    let mut input = bad_frame;
    input.extend_from_slice(&[0, 0, 0, 0]); // tick

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&input);
    // Must have exactly one event (the BadFrame); the tick must be suppressed.
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], DistEvent::BadFrame { .. }));
    assert!(conn.is_failed());

    // Subsequent calls return nothing.
    let events2 = conn.feed_bytes(&[0, 0, 0, 0]);
    assert!(events2.is_empty());
}

#[test]
fn passthrough_tag_accepted() {
    // 'p' (112) legacy pass-through: control tuple immediately after the tag.
    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(1),
        Term::Pid(pid_a.clone()),
        Term::Pid(pid_b.clone()),
    ]);
    let mut body = Vec::new();
    body.push(b'p'); // legacy pass-through
    body.extend_from_slice(&encode_with_prefix(&control));
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Link { from, to } => {
            assert_eq!(from, &pid_a);
            assert_eq!(to, &pid_b);
        }
        other => panic!("expected Link via passthrough, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: Connection constructor fields
// ---------------------------------------------------------------------------

#[test]
fn connection_negotiated_flags() {
    // Both sides use DFlags::default(), which already carries the digest
    // shorthand AND every individual mandatory-25 bit, so the negotiated set
    // is exactly the default word (expansion is a no-op on this shape).
    let conn = make_connection_via_handshake();
    assert_eq!(
        conn.negotiated_flags().bits(),
        DFlags::default().bits(),
        "negotiated flags must equal default AND default"
    );

    // Unequal premise for the expansion ordering: the initiator word keeps
    // the digest shorthand but clears DFLAG_EXTENDED_REFERENCES. Only
    // expanding the LOCAL operand before the AND can put that bit back, so
    // its presence pins expansion on both operands, not just the peer's.
    let local_flags = DFlags::default().clear(DFlag::ExtendedReferences);
    assert!(!local_flags.contains(DFlag::ExtendedReferences));
    assert!(local_flags.contains(DFlag::Mandatory25Digest));
    let conn = make_connection_via_handshake_with(local_flags);
    assert!(
        conn.negotiated_flags().contains(DFlag::ExtendedReferences),
        "the digest shorthand must recover the cleared individual bit via \
         local-side expansion; got {:?}",
        conn.negotiated_flags()
    );
}

#[test]
fn connection_creations() {
    let conn = make_connection_via_handshake();
    // Initiator creation = 1, acceptor creation = 2.
    assert_eq!(conn.local_creation(), 1);
    assert_eq!(conn.peer_creation(), 2);
}

#[test]
fn connection_not_failed_initially() {
    let conn = make_connection_via_handshake();
    assert!(!conn.is_failed());
}

// ---------------------------------------------------------------------------
// Tests: ALIAS_SEND (op 33)
// ---------------------------------------------------------------------------

#[test]
fn alias_send_decode() {
    // OTP wire shape: {33, FromPid, AliasRef} + payload.
    // Reference: erts/emulator/beam/dist.c:1675-1681 (emit) and
    // dist.c:2555-2576 (receive).
    let from = make_pid("rex@host", 100, 0, 1);
    let alias = make_ref("rex@host", 1, 99);
    // Mirror the OTP gen:reply shape: message body is {[alias|AliasRef], Reply}.
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    let reply = Term::Atom(Atom::known("ok"));
    let message = Term::Tuple(vec![alias_tag, reply.clone()]);

    let control = Term::Tuple(vec![
        Term::SmallInteger(33),
        Term::Pid(from.clone()),
        Term::Reference(alias.clone()),
    ]);
    let frame = make_frame(&control, Some(&message));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1, "expected one event, got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::AliasSend {
            from: got_from,
            alias: got_alias,
            message: got_message,
            trace_token: got_trace,
        } => {
            assert_eq!(got_from, &from);
            assert_eq!(got_alias, &alias);
            assert_eq!(got_message, &message);
            assert!(
                got_trace.is_none(),
                "plain op 33 carries no trace token, got {got_trace:?}"
            );
        }
        other => panic!("expected AliasSend, got {other:?}"),
    }
}

#[test]
fn alias_send_encode_round_trip() {
    let from = make_pid("rex@host", 100, 0, 1);
    let alias = make_ref("rex@host", 1, 99);
    let message = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(7)]);

    let msg = DistMessage::AliasSend {
        from: from.clone(),
        alias: alias.clone(),
        message: message.clone(),
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let frame_bytes = conn.send(msg).expect("encode");

    let mut conn2 = make_connection_via_handshake();
    let events = conn2.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::AliasSend {
            from: got_from,
            alias: got_alias,
            message: got_message,
            trace_token: got_trace,
        } => {
            assert_eq!(got_from, &from);
            assert_eq!(got_alias, &alias);
            assert_eq!(got_message, &message);
            assert!(
                got_trace.is_none(),
                "the untraced input must round-trip with no trace token, got {got_trace:?}"
            );
        }
        other => panic!("expected AliasSend, got {other:?}"),
    }
}

#[test]
fn alias_send_rejects_non_ref_target() {
    // {33, FromPid, NotARef} -- arity is fine but element 2 must be a Reference.
    let from = make_pid("rex@host", 100, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(33),
        Term::Pid(from),
        Term::Atom(Atom::known("not_a_ref")),
    ]);
    let frame = make_frame(&control, Some(&Term::Atom(Atom::known("payload"))));

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source:
                erly_dist::DistError::IdentityKindMismatch {
                    expected: erly_dist::IdentityKind::Reference,
                },
        } => {}
        other => panic!("expected BadFrame(IdentityKindMismatch {{ Reference }}), got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "a non-Ref alias target must fail the connection"
    );
}

// ---------------------------------------------------------------------------
// Tests: _TT opcode variants (ops 12, 13, 16, 18, 23, 25, 27, 34)
// ---------------------------------------------------------------------------

/// Decode op 12: SEND_TT -- trace_token is Some.
#[test]
fn send_tt_round_trip() {
    let pid = make_pid("a@host", 1, 0, 1);
    let message = Term::Atom(Atom::known("hello"));
    let token = Term::Atom(Atom::known("trace_token_val"));

    // Decode direction: construct a _TT control tuple and feed it.
    let control = Term::Tuple(vec![
        Term::SmallInteger(12),
        Term::Atom(Atom::known("")), // Unused sentinel: am_Empty (empty atom)
        Term::Pid(pid.clone()),
        token.clone(),
    ]);
    let frame = make_frame(&control, Some(&message));
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::Send {
            to,
            message: m,
            trace_token,
        } => {
            assert_eq!(to, &pid);
            assert_eq!(m, &message);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 12"
            );
            assert_eq!(trace_token.as_ref().unwrap(), &token);
        }
        other => panic!("expected Send, got {other:?}"),
    }

    // Encode direction: round-trip via encoder + decoder.
    let msg = DistMessage::Send {
        to: pid.clone(),
        message: message.clone(),
        trace_token: Some(token.clone()),
    };
    let mut encoder = make_connection_via_handshake();
    let frame_bytes = encoder.send(msg).expect("encode");
    let mut decoder = make_connection_via_handshake();
    let events2 = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events2.len(), 1);
    match msg_of(&events2[0]) {
        DistMessage::Send {
            to,
            message: m,
            trace_token,
        } => {
            assert_eq!(to, &pid);
            assert_eq!(m, &message);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token preserved after round-trip"
            );
        }
        other => panic!("expected Send after round-trip, got {other:?}"),
    }
}

/// Decode op 13: EXIT_TT -- trace_token is Some.
#[test]
fn exit_tt_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("killed"));
    let token = Term::Atom(Atom::known("trace_token_val"));

    // Decode direction. Per erl_dist_protocol.md EXIT_TT, the trace token
    // precedes the reason on the wire (unlike most _TT opcodes).
    let control = Term::Tuple(vec![
        Term::SmallInteger(13),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
        token.clone(),
        reason.clone(),
    ]);
    let frame = make_frame(&control, None);
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Exit {
            from: f,
            to: t,
            reason: r,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 13"
            );
        }
        other => panic!("expected Exit, got {other:?}"),
    }

    // Encode direction.
    let msg = DistMessage::Exit {
        from: from.clone(),
        to: to.clone(),
        reason: reason.clone(),
        trace_token: Some(token.clone()),
    };
    let mut encoder = make_connection_via_handshake();
    let frame_bytes = encoder.send(msg).expect("encode");
    let mut decoder = make_connection_via_handshake();
    let events2 = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events2.len(), 1);
    match msg_of(&events2[0]) {
        DistMessage::Exit {
            from: f,
            to: t,
            reason: r,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token preserved after round-trip"
            );
        }
        other => panic!("expected Exit after round-trip, got {other:?}"),
    }
}

/// Decode op 16: REG_SEND_TT -- trace_token is Some.
#[test]
fn reg_send_tt_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_name = Atom::known("my_server");
    let message = Term::Atom(Atom::known("ping"));
    let token = Term::Atom(Atom::known("trace_token_val"));

    // Decode direction.
    let control = Term::Tuple(vec![
        Term::SmallInteger(16),
        Term::Pid(from.clone()),
        Term::Nil, // Unused
        Term::Atom(to_name.clone()),
        token.clone(),
    ]);
    let frame = make_frame(&control, Some(&message));
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::RegSend {
            from: f,
            to_name: t,
            message: m,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to_name);
            assert_eq!(m, &message);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 16"
            );
        }
        other => panic!("expected RegSend, got {other:?}"),
    }

    // Encode direction.
    let msg = DistMessage::RegSend {
        from: from.clone(),
        to_name: to_name.clone(),
        message: message.clone(),
        trace_token: Some(token.clone()),
    };
    let mut encoder = make_connection_via_handshake();
    let frame_bytes = encoder.send(msg).expect("encode");
    let mut decoder = make_connection_via_handshake();
    let events2 = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events2.len(), 1);
    match msg_of(&events2[0]) {
        DistMessage::RegSend {
            from: f,
            to_name: t,
            message: m,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to_name);
            assert_eq!(m, &message);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token preserved after round-trip"
            );
        }
        other => panic!("expected RegSend after round-trip, got {other:?}"),
    }
}

/// Decode op 18: EXIT2_TT -- trace_token is Some.
#[test]
fn exit2_tt_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("shutdown"));
    let token = Term::Atom(Atom::known("trace_token_val"));

    // Decode direction. Per erl_dist_protocol.md EXIT2_TT, the trace token
    // precedes the reason on the wire (unlike most _TT opcodes).
    let control = Term::Tuple(vec![
        Term::SmallInteger(18),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
        token.clone(),
        reason.clone(),
    ]);
    let frame = make_frame(&control, None);
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::Exit2 {
            from: f,
            to: t,
            reason: r,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 18"
            );
        }
        other => panic!("expected Exit2, got {other:?}"),
    }

    // Encode direction.
    let msg = DistMessage::Exit2 {
        from: from.clone(),
        to: to.clone(),
        reason: reason.clone(),
        trace_token: Some(token.clone()),
    };
    let mut encoder = make_connection_via_handshake();
    let frame_bytes = encoder.send(msg).expect("encode");
    let mut decoder = make_connection_via_handshake();
    let events2 = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events2.len(), 1);
    match msg_of(&events2[0]) {
        DistMessage::Exit2 {
            from: f,
            to: t,
            reason: r,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token preserved after round-trip"
            );
        }
        other => panic!("expected Exit2 after round-trip, got {other:?}"),
    }
}

/// Decode op 23: SEND_SENDER_TT -- trace_token is Some.
#[test]
fn send_sender_tt_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let message = Term::SmallInteger(99);
    let token = Term::Atom(Atom::known("trace_token_val"));

    // Decode direction.
    let control = Term::Tuple(vec![
        Term::SmallInteger(23),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
        token.clone(),
    ]);
    let frame = make_frame(&control, Some(&message));
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SendSender {
            from: f,
            to: t,
            message: m,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(m, &message);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 23"
            );
        }
        other => panic!("expected SendSender, got {other:?}"),
    }

    // Encode direction.
    let msg = DistMessage::SendSender {
        from: from.clone(),
        to: to.clone(),
        message: message.clone(),
        trace_token: Some(token.clone()),
    };
    let mut encoder = make_connection_via_handshake();
    let frame_bytes = encoder.send(msg).expect("encode");
    let mut decoder = make_connection_via_handshake();
    let events2 = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events2.len(), 1);
    match msg_of(&events2[0]) {
        DistMessage::SendSender {
            from: f,
            to: t,
            message: m,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(m, &message);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token preserved after round-trip"
            );
        }
        other => panic!("expected SendSender after round-trip, got {other:?}"),
    }
}

/// Decode op 25: PAYLOAD_EXIT_TT -- trace_token is Some.
#[test]
fn payload_exit_tt_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("killed"));
    let token = Term::Atom(Atom::known("trace_token_val"));

    // Decode direction.
    let control = Term::Tuple(vec![
        Term::SmallInteger(25),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
        token.clone(),
    ]);
    let frame = make_frame(&control, Some(&reason));
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::PayloadExit {
            from: f,
            to: t,
            reason: r,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 25"
            );
        }
        other => panic!("expected PayloadExit, got {other:?}"),
    }

    // Encode direction.
    let msg = DistMessage::PayloadExit {
        from: from.clone(),
        to: to.clone(),
        reason: reason.clone(),
        trace_token: Some(token.clone()),
    };
    let mut encoder = make_connection_via_handshake();
    let frame_bytes = encoder.send(msg).expect("encode");
    let mut decoder = make_connection_via_handshake();
    let events2 = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events2.len(), 1);
    match msg_of(&events2[0]) {
        DistMessage::PayloadExit {
            from: f,
            to: t,
            reason: r,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token preserved after round-trip"
            );
        }
        other => panic!("expected PayloadExit after round-trip, got {other:?}"),
    }
}

/// Decode op 27: PAYLOAD_EXIT2_TT -- trace_token is Some.
#[test]
fn payload_exit2_tt_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("crash"));
    let token = Term::Atom(Atom::known("trace_token_val"));

    // Decode direction.
    let control = Term::Tuple(vec![
        Term::SmallInteger(27),
        Term::Pid(from.clone()),
        Term::Pid(to.clone()),
        token.clone(),
    ]);
    let frame = make_frame(&control, Some(&reason));
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::PayloadExit2 {
            from: f,
            to: t,
            reason: r,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 27"
            );
        }
        other => panic!("expected PayloadExit2, got {other:?}"),
    }

    // Encode direction.
    let msg = DistMessage::PayloadExit2 {
        from: from.clone(),
        to: to.clone(),
        reason: reason.clone(),
        trace_token: Some(token.clone()),
    };
    let mut encoder = make_connection_via_handshake();
    let frame_bytes = encoder.send(msg).expect("encode");
    let mut decoder = make_connection_via_handshake();
    let events2 = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events2.len(), 1);
    match msg_of(&events2[0]) {
        DistMessage::PayloadExit2 {
            from: f,
            to: t,
            reason: r,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(t, &to);
            assert_eq!(r, &reason);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token preserved after round-trip"
            );
        }
        other => panic!("expected PayloadExit2 after round-trip, got {other:?}"),
    }
}

/// Decode op 34: ALIAS_SEND_TT -- trace_token is Some.
#[test]
fn alias_send_tt_round_trip() {
    let from = make_pid("rex@host", 100, 0, 1);
    let alias = make_ref("rex@host", 1, 99);
    let message = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(7)]);
    let token = Term::Atom(Atom::known("trace_token_val"));

    // Decode direction.
    let control = Term::Tuple(vec![
        Term::SmallInteger(34),
        Term::Pid(from.clone()),
        Term::Reference(alias.clone()),
        token.clone(),
    ]);
    let frame = make_frame(&control, Some(&message));
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::AliasSend {
            from: f,
            alias: a,
            message: m,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(a, &alias);
            assert_eq!(m, &message);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 34"
            );
        }
        other => panic!("expected AliasSend, got {other:?}"),
    }

    // Encode direction.
    let msg = DistMessage::AliasSend {
        from: from.clone(),
        alias: alias.clone(),
        message: message.clone(),
        trace_token: Some(token.clone()),
    };
    let mut encoder = make_connection_via_handshake();
    let frame_bytes = encoder.send(msg).expect("encode");
    let mut decoder = make_connection_via_handshake();
    let events2 = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events2.len(), 1);
    match msg_of(&events2[0]) {
        DistMessage::AliasSend {
            from: f,
            alias: a,
            message: m,
            trace_token,
        } => {
            assert_eq!(f, &from);
            assert_eq!(a, &alias);
            assert_eq!(m, &message);
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token preserved after round-trip"
            );
        }
        other => panic!("expected AliasSend after round-trip, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: unknown opcodes are fatal (no keep-open concept; matches OTP)
// ---------------------------------------------------------------------------

/// A control opcode absent from OTP's `enum dop` is fatal: OTP's `default:`
/// switch case is `goto invalid_message` -> `erts_kill_dist_connection`
/// (dist.c:3130). erly surfaces it as `BadFrame { BadOp }` and fails the
/// connection. (DOP_UNLINK, the one obsolete-but-named op, has its own test
/// `dop_unlink_op_4_is_fatal`.)
#[test]
fn unknown_op_is_fatal() {
    // Op 99 is not present in OTP's enum dop.
    let pid = make_pid("a@host", 1, 0, 1);
    let control = Term::Tuple(vec![
        Term::SmallInteger(99),
        Term::Pid(pid),
        Term::Atom(Atom::known("placeholder")),
    ]);
    let frame = make_frame(&control, None);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1, "expected one event, got {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadOp { op },
        } => assert_eq!(*op, 99u8),
        other => panic!("expected fatal BadFrame {{ BadOp(99) }}, got {other:?}"),
    }
    assert!(conn.is_failed(), "connection must fail on unknown op");
}

// ---------------------------------------------------------------------------
// Tests: atom-cache error paths
//
// Each test constructs minimal malformed 'D'-header wire bytes that trigger
// exactly one AtomCacheError variant.  Bytes are hand-computed from the
// decode_dist_header wire format:
//   [131]['D'][N][flags: floor(N/2)+1 bytes][entries...][ctrl_etf_no_version]
//
// Error fires during header decode, so valid ctrl bytes are not required.
// ---------------------------------------------------------------------------

/// A 'D' header with N=1 and a cached-reference entry (is_new=0) to slot 5,
/// which has never been taught, fires AtomCacheError::UnknownCacheSlot { cix: 5 }.
#[test]
fn atom_cache_error_unknown_cache_slot() {
    use erly_dist::{AtomCacheError, DistError};

    // [131, 'D', N=1, flags=0x00, lower_cix=5]
    // flags[0] bits[3:0]=0x0 (is_new=0, upper_cix=0); bits[7:4]=0x0 (LongAtoms=0).
    let body: Vec<u8> = vec![131, 68, 1, 0x00, 5];
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);

    assert_eq!(
        events.len(),
        1,
        "expected one BadFrame event; got {events:?}"
    );
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::AtomCache { source },
        } => {
            assert_eq!(
                *source,
                AtomCacheError::UnknownCacheSlot { cix: 5 },
                "expected UnknownCacheSlot {{cix:5}}; got {source:?}"
            );
        }
        other => panic!("expected BadFrame(AtomCache(UnknownCacheSlot)); got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "connection must be failed after atom-cache error"
    );
}

/// A 'D' header with N=2 and both entries marking slot 0 as new fires
/// AtomCacheError::DuplicateNewEntry { cix: 0 }.
#[test]
fn atom_cache_error_duplicate_new_entry() {
    use erly_dist::{AtomCacheError, DistError};

    // N=2, flag_bytes=2.
    // flags[0]=0x88: nibble for entry0 (bits[3:0])=0x8 (is_new=1, upper=0),
    //                nibble for entry1 (bits[7:4])=0x8 (is_new=1, upper=0).
    // flags[1]=0x00: LongAtoms bit=0.
    // entry0: lower_cix=0, len=4, text=b"test"
    // entry1: lower_cix=0, len=5, text=b"hello"  <- duplicate slot => error
    let mut body: Vec<u8> = vec![131, 68, 2, 0x88, 0x00];
    // entry 0: slot 0, atom "test"
    body.push(0u8); // lower_cix
    body.push(4u8); // len
    body.extend_from_slice(b"test");
    // entry 1: slot 0 again
    body.push(0u8); // lower_cix
    body.push(5u8); // len
    body.extend_from_slice(b"hello");
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);

    assert_eq!(
        events.len(),
        1,
        "expected one BadFrame event; got {events:?}"
    );
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::AtomCache { source },
        } => {
            assert_eq!(
                *source,
                AtomCacheError::DuplicateNewEntry { cix: 0 },
                "expected DuplicateNewEntry {{cix:0}}; got {source:?}"
            );
        }
        other => panic!("expected BadFrame(AtomCache(DuplicateNewEntry)); got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "connection must be failed after atom-cache error"
    );
}

/// A 'D' header with N=1, a new-entry marked is_new=1, and atom bytes that
/// are not valid UTF-8 fires AtomCacheError::InvalidAtomText { cix: 0 }.
#[test]
fn atom_cache_error_invalid_atom_text() {
    use erly_dist::{AtomCacheError, DistError};

    // N=1, flag_bytes=1.
    // flags[0]=0x08: bits[3:0]=0x8 (is_new=1, upper_cix=0); bits[7:4]=0x0 (LongAtoms=0).
    // entry0: lower_cix=0, len=2, text=[0xFF, 0xFE] (not valid UTF-8).
    let body: Vec<u8> = vec![131, 68, 1, 0x08, 0, 2, 0xFF, 0xFE];
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);

    assert_eq!(
        events.len(),
        1,
        "expected one BadFrame event; got {events:?}"
    );
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::AtomCache { source },
        } => {
            assert_eq!(
                *source,
                AtomCacheError::InvalidAtomText { cix: 0 },
                "expected InvalidAtomText {{cix:0}}; got {source:?}"
            );
        }
        other => panic!("expected BadFrame(AtomCache(InvalidAtomText)); got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "connection must be failed after atom-cache error"
    );
}

/// A 'D' header that declares N=2 entries but cuts the wire off after the
/// flag-byte field fires AtomCacheError::Truncated.  Every path that
/// consumes header bytes uses the Cursor helper that maps short reads to
/// Truncated, so this test pins the variant identity.
#[test]
fn atom_cache_error_truncated() {
    use erly_dist::{AtomCacheError, DistError};

    // [131, 'D', N=2, flag_byte=0x88, flag_byte=0x00]
    // -- promises two entries but stops before the InternalSegmentIndex byte.
    let body: Vec<u8> = vec![131, 68, 2, 0x88, 0x00];
    let frame = dist_frame(&body);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&frame);

    assert_eq!(
        events.len(),
        1,
        "expected one BadFrame event; got {events:?}"
    );
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::AtomCache { source },
        } => {
            assert!(
                matches!(source, AtomCacheError::Truncated { .. }),
                "expected Truncated; got {source:?}"
            );
        }
        other => panic!("expected BadFrame(AtomCache(Truncated)); got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "connection must be failed after atom-cache error"
    );
}

// OverflowEntries, InvalidCacheIndex: both variants are defense-in-depth
// guards mirroring OTP's checks (external.c:993-994, 1073, 1084).  Neither
// is reachable from valid wire bytes -- N comes from a u8 byte (max 255 ==
// MAX_ENTRIES_PER_MSG), and cix is assembled from 3 + 8 bits (max 2047 <
// CACHE_SIZE=2048).  No fabricated tests; the inline comments on each
// guard explain the OTP parity rationale.

// ---------------------------------------------------------------------------
// SPAWN family (OTP 23, ops 29-32)
// ---------------------------------------------------------------------------

use erly_dist::{DistError, SpawnOptList, SpawnOption, SpawnReplyFlags, SpawnResult};

/// Build a Connection for the spawn-family tests.
///
/// `DFlag::Spawn` is part of `DFlags::default()`, so the negotiated flag set
/// is the default one; the named alias keeps the spawn tests' intent explicit
/// at their call sites.
fn make_spawn_connection() -> Connection {
    make_connection_via_handshake()
}

/// Decode op 29: SPAWN_REQUEST without trace token.
#[test]
fn spawn_request_decode_op29() {
    let pid_from = make_pid("a@localhost", 1, 0, 1);
    let pid_gl = make_pid("a@localhost", 2, 0, 1);
    let ref_id = make_ref("a@localhost", 1, 42);
    let module = Atom::known("mymod");
    let function = Atom::known("myfun");
    let arity: u32 = 2;
    let arg_list = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    // Options: [link]
    let opts = Term::List {
        elements: vec![Term::Atom(Atom::known("link"))],
        tail: Box::new(Term::Nil),
    };
    let mfa = Term::Tuple(vec![
        Term::Atom(module.clone()),
        Term::Atom(function.clone()),
        Term::SmallInteger(arity as u8),
    ]);
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(29),
        Term::Reference(ref_id.clone()),
        Term::Pid(pid_from.clone()),
        Term::Pid(pid_gl.clone()),
        mfa,
        opts,
    ]);
    let frame = make_frame(&ctrl, Some(&arg_list));
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::SpawnRequest {
            request_id,
            from,
            group_leader,
            module: m,
            function: f,
            arity: a,
            arg_list: args,
            options,
            trace_token,
        } => {
            assert_eq!(request_id, &ref_id);
            assert_eq!(from, &pid_from);
            assert_eq!(group_leader, &pid_gl);
            assert_eq!(m, &module);
            assert_eq!(f, &function);
            assert_eq!(*a, arity);
            assert_eq!(args, &arg_list, "the argument payload must decode intact");
            let options = options.options().expect("proper opts list");
            assert_eq!(options.len(), 1);
            assert!(matches!(options[0], SpawnOption::Link));
            assert!(trace_token.is_none());
        }
        other => panic!("expected SpawnRequest; got {other:?}"),
    }
}

/// Decode op 30: SPAWN_REQUEST_TT (with trace token and arguments).
#[test]
fn spawn_request_tt_decode_op30() {
    let pid_from = make_pid("a@localhost", 1, 0, 1);
    let pid_gl = make_pid("a@localhost", 2, 0, 1);
    let ref_id = make_ref("a@localhost", 1, 99);
    let module = Atom::known("mod");
    let function = Atom::known("fun");
    let token = Term::Atom(Atom::known("trace_token_val"));
    // Non-empty arguments: the arg payload must be compared exactly, not
    // skipped by the match.
    let arg_list = Term::List {
        elements: vec![Term::SmallInteger(7), Term::Atom(Atom::known("arg"))],
        tail: Box::new(Term::Nil),
    };
    let opts = Term::Nil;
    let mfa = Term::Tuple(vec![
        Term::Atom(module.clone()),
        Term::Atom(function.clone()),
        Term::SmallInteger(2),
    ]);
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(30),
        Term::Reference(ref_id.clone()),
        Term::Pid(pid_from.clone()),
        Term::Pid(pid_gl.clone()),
        mfa,
        opts,
        token.clone(),
    ]);
    let frame = make_frame(&ctrl, Some(&arg_list));
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::SpawnRequest {
            arg_list: args,
            trace_token,
            ..
        } => {
            assert_eq!(args, &arg_list, "the argument payload must decode intact");
            assert_eq!(
                trace_token.as_ref(),
                Some(&token),
                "trace_token should be the exact token for op 30"
            );
        }
        other => panic!("expected SpawnRequest; got {other:?}"),
    }
}

/// Decode op 31: SPAWN_REPLY with Spawned(Pid) result.
#[test]
fn spawn_reply_decode_op31_spawned() {
    let ref_id = make_ref("a@localhost", 1, 7);
    let pid_to = make_pid("a@localhost", 3, 0, 1);
    let pid_result = make_pid("b@localhost", 10, 0, 2);
    let flags: u64 = 0b11; // link_setup + monitor_setup
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(31),
        Term::Reference(ref_id.clone()),
        Term::Pid(pid_to.clone()),
        Term::SmallInteger(flags as u8),
        Term::Pid(pid_result.clone()),
    ]);
    let frame = make_frame(&ctrl, None);
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SpawnReply {
            request_id,
            to,
            flags: f,
            result,
            trace_token,
        } => {
            assert_eq!(request_id, &ref_id);
            assert_eq!(to, &pid_to);
            assert!(f.link_setup);
            assert!(f.monitor_setup);
            assert_eq!(result, &SpawnResult::Spawned(pid_result.clone()));
            assert!(trace_token.is_none());
        }
        other => panic!("expected SpawnReply; got {other:?}"),
    }
}

/// Decode op 31: SPAWN_REPLY with Error(Atom) result.
#[test]
fn spawn_reply_decode_op31_error() {
    let ref_id = make_ref("a@localhost", 1, 8);
    let pid_to = make_pid("a@localhost", 3, 0, 1);
    let err_atom = Atom::known("system_limit");
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(31),
        Term::Reference(ref_id.clone()),
        Term::Pid(pid_to.clone()),
        Term::SmallInteger(0),
        Term::Atom(err_atom.clone()),
    ]);
    let frame = make_frame(&ctrl, None);
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SpawnReply { result, .. } => {
            assert_eq!(result, &SpawnResult::Error(err_atom.clone()));
        }
        other => panic!("expected SpawnReply; got {other:?}"),
    }
}

/// Decode op 32: SPAWN_REPLY_TT (with trace token).
#[test]
fn spawn_reply_tt_decode_op32() {
    let ref_id = make_ref("a@localhost", 1, 9);
    let pid_to = make_pid("a@localhost", 3, 0, 1);
    let pid_result = make_pid("b@localhost", 11, 0, 2);
    let token = Term::Atom(Atom::known("tok"));
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(32),
        Term::Reference(ref_id.clone()),
        Term::Pid(pid_to.clone()),
        Term::SmallInteger(0),
        Term::Pid(pid_result.clone()),
        token.clone(),
    ]);
    let frame = make_frame(&ctrl, None);
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SpawnReply { trace_token, .. } => {
            assert_eq!(
                trace_token.as_ref().unwrap(),
                &token,
                "trace_token should be Some for op 32"
            );
        }
        other => panic!("expected SpawnReply; got {other:?}"),
    }
}

/// Round-trip: encode a SpawnRequest then decode it on a second connection.
#[test]
fn spawn_request_round_trip() {
    let pid_from = make_pid("a@localhost", 1, 0, 1);
    let pid_gl = make_pid("a@localhost", 2, 0, 1);
    let ref_id = make_ref("a@localhost", 1, 55);
    let module = Atom::known("testmod");
    let function = Atom::known("testfun");
    let arity: u32 = 1;
    let arg_list = Term::List {
        elements: vec![Term::Atom(Atom::known("hello"))],
        tail: Box::new(Term::Nil),
    };
    let msg = DistMessage::SpawnRequest {
        request_id: ref_id.clone(),
        from: pid_from.clone(),
        group_leader: pid_gl.clone(),
        module: module.clone(),
        function: function.clone(),
        arity,
        arg_list: arg_list.clone(),
        options: vec![SpawnOption::Link, SpawnOption::Monitor].into(),
        trace_token: None,
    };
    let mut encoder = make_spawn_connection();
    let frame = encoder.send(msg).expect("encode should succeed");

    let mut decoder = make_spawn_connection();
    let events = decoder.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SpawnRequest {
            request_id,
            from,
            group_leader,
            module: m,
            function: f,
            arity: a,
            arg_list: args,
            options,
            trace_token,
        } => {
            assert_eq!(request_id, &ref_id);
            assert_eq!(from, &pid_from);
            assert_eq!(group_leader, &pid_gl);
            assert_eq!(m, &module);
            assert_eq!(f, &function);
            assert_eq!(*a, arity);
            assert_eq!(args, &arg_list, "the argument payload must round-trip");
            let options = options.options().expect("proper opts list");
            assert_eq!(options.len(), 2);
            assert!(matches!(options[0], SpawnOption::Link));
            assert!(matches!(options[1], SpawnOption::Monitor));
            assert!(trace_token.is_none());
        }
        other => panic!("expected SpawnRequest; got {other:?}"),
    }
}

/// Round-trip: encode a SpawnReply then decode it.
#[test]
fn spawn_reply_round_trip() {
    let ref_id = make_ref("a@localhost", 1, 66);
    let pid_to = make_pid("a@localhost", 3, 0, 1);
    let pid_result = make_pid("b@localhost", 20, 0, 2);
    let flags = SpawnReplyFlags::from_raw(0b01); // link_setup only
    let msg = DistMessage::SpawnReply {
        request_id: ref_id.clone(),
        to: pid_to.clone(),
        flags,
        result: SpawnResult::Spawned(pid_result.clone()),
        trace_token: None,
    };
    let mut encoder = make_spawn_connection();
    let frame = encoder.send(msg).expect("encode should succeed");

    let mut decoder = make_spawn_connection();
    let events = decoder.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SpawnReply {
            request_id,
            to,
            flags: f,
            result,
            trace_token,
        } => {
            assert_eq!(request_id, &ref_id);
            assert_eq!(to, &pid_to);
            assert!(f.link_setup);
            assert!(!f.monitor_setup);
            assert_eq!(result, &SpawnResult::Spawned(pid_result));
            assert!(trace_token.is_none());
        }
        other => panic!("expected SpawnReply; got {other:?}"),
    }
}

/// Build a Connection with DFlag::Spawn explicitly absent from both sides.
///
/// Used to test the FeatureNotNegotiated(Spawn) rejection path.
fn make_connection_without_spawn() -> Connection {
    use erly_dist::{DFlag, Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole};
    use erly_symbols::NodeName;

    // Start from the default set and clear Spawn so both sides agree it is absent.
    let no_spawn_flags = DFlags::from_bits(DFlags::default().bits() & !DFlag::Spawn.bits());

    let init_id = HandshakeIdentity::new(
        NodeName::parse("a@localhost").expect("valid"),
        1,
        HandshakeRole::Initiator,
        no_spawn_flags,
    );
    let acc_id = HandshakeIdentity::new(
        NodeName::parse("b@localhost").expect("valid"),
        2,
        HandshakeRole::Acceptor,
        no_spawn_flags,
    );
    let peer_name = NodeName::parse("b@localhost").expect("valid");
    let cookie = "testcookie";

    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, peer_name, cookie, 2, 11111111);

    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 22222222);

    let acc_events = acceptor.feed_bytes(&init_bytes);
    let mut acc_write: Vec<u8> = Vec::new();
    for evt in &acc_events {
        if let HandshakeEvent::WriteBytes(b) = evt {
            acc_write.extend_from_slice(b);
        }
    }

    let init_events = initiator.feed_bytes(&acc_write);
    let mut init_write: Vec<u8> = Vec::new();
    for evt in &init_events {
        if let HandshakeEvent::WriteBytes(b) = evt {
            init_write.extend_from_slice(b);
        }
    }

    let acc_events2 = acceptor.feed_bytes(&init_write);
    let mut ack_write: Vec<u8> = Vec::new();
    for evt in &acc_events2 {
        if let HandshakeEvent::WriteBytes(b) = evt {
            ack_write.extend_from_slice(b);
        }
    }

    let _ = initiator.feed_bytes(&ack_write);

    initiator.into_connection().expect("handshake complete")
}

/// Encode rejection: DFLAG_SPAWN not negotiated -> FeatureNotNegotiated.
#[test]
fn spawn_request_encode_rejected_without_dflag_spawn() {
    use erly_dist::DFlag;
    let mut conn = make_connection_without_spawn();
    assert!(!conn.negotiated_flags().contains(DFlag::Spawn));

    let pid = make_pid("a@localhost", 1, 0, 1);
    let ref_id = make_ref("a@localhost", 1, 1);
    let msg = DistMessage::SpawnRequest {
        request_id: ref_id,
        from: pid.clone(),
        group_leader: pid.clone(),
        module: Atom::known("m"),
        function: Atom::known("f"),
        arity: 0,
        arg_list: Term::Nil,
        options: vec![].into(),
        trace_token: None,
    };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated { flag: DFlag::Spawn }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(Spawn); got {other:?}"),
    }
}

/// Encode rejection: DFLAG_SPAWN not negotiated -> FeatureNotNegotiated (SpawnReply).
#[test]
fn spawn_reply_encode_rejected_without_dflag_spawn() {
    use erly_dist::DFlag;
    let mut conn = make_connection_without_spawn();
    assert!(!conn.negotiated_flags().contains(DFlag::Spawn));

    let ref_id = make_ref("a@localhost", 1, 2);
    let pid = make_pid("a@localhost", 10, 0, 1);
    let msg = DistMessage::SpawnReply {
        request_id: ref_id,
        to: pid,
        flags: SpawnReplyFlags::from_raw(0),
        result: SpawnResult::Error(Atom::known("badarg")),
        trace_token: None,
    };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated { flag: DFlag::Spawn }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(Spawn); got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// required_dflag() guard completeness
// ---------------------------------------------------------------------------

/// Build a Connection with the given flag cleared from both sides.
fn make_connection_without_flag(flag: erly_dist::DFlag) -> Connection {
    use erly_dist::{Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole};
    use erly_symbols::NodeName;

    let no_flag_bits = DFlags::default().bits() & !flag.bits();
    let no_flag = DFlags::from_bits(no_flag_bits);

    let init_id = HandshakeIdentity::new(
        NodeName::parse("a@localhost").expect("valid"),
        1,
        HandshakeRole::Initiator,
        no_flag,
    );
    let acc_id = HandshakeIdentity::new(
        NodeName::parse("b@localhost").expect("valid"),
        2,
        HandshakeRole::Acceptor,
        no_flag,
    );
    let peer_name = NodeName::parse("b@localhost").expect("valid");
    let cookie = "testcookie";

    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, peer_name, cookie, 2, 33333333);
    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 44444444);

    let acc_events = acceptor.feed_bytes(&init_bytes);
    let mut acc_write = Vec::new();
    for evt in &acc_events {
        if let HandshakeEvent::WriteBytes(b) = evt {
            acc_write.extend_from_slice(b);
        }
    }
    let init_events = initiator.feed_bytes(&acc_write);
    let mut init_write = Vec::new();
    for evt in &init_events {
        if let HandshakeEvent::WriteBytes(b) = evt {
            init_write.extend_from_slice(b);
        }
    }
    let acc_events2 = acceptor.feed_bytes(&init_write);
    let mut ack_write = Vec::new();
    for evt in &acc_events2 {
        if let HandshakeEvent::WriteBytes(b) = evt {
            ack_write.extend_from_slice(b);
        }
    }
    let _ = initiator.feed_bytes(&ack_write);
    initiator.into_connection().expect("handshake complete")
}

/// SendSender encode is rejected when DFLAG_SEND_SENDER is not negotiated.
///
/// Fail-when-reverted: if required_dflag() returns None for SendSender,
/// send() does not return Err here and the guard is absent.
#[test]
fn send_sender_encode_rejected_without_dflag_send_sender() {
    use erly_dist::DFlag;
    let mut conn = make_connection_without_flag(DFlag::SendSender);
    assert!(!conn.negotiated_flags().contains(DFlag::SendSender));

    let from = make_pid("a@localhost", 1, 0, 1);
    let to = make_pid("b@localhost", 2, 0, 1);
    let msg = DistMessage::SendSender {
        from,
        to,
        message: Term::Atom(Atom::known("hello")),
        trace_token: None,
    };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated {
            flag: DFlag::SendSender,
        }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(SendSender); got {other:?}"),
    }
}

/// AliasSend encode is rejected when DFLAG_ALIAS is not negotiated.
///
/// Fail-when-reverted: if required_dflag() returns None for AliasSend,
/// send() does not return Err here.
#[test]
fn alias_send_encode_rejected_without_dflag_alias() {
    use erly_dist::DFlag;
    let mut conn = make_connection_without_flag(DFlag::Alias);
    assert!(!conn.negotiated_flags().contains(DFlag::Alias));

    let from = make_pid("a@localhost", 1, 0, 1);
    let alias = make_ref("b@localhost", 2, 42);
    let msg = DistMessage::AliasSend {
        from,
        alias,
        message: Term::Atom(Atom::known("reply")),
        trace_token: None,
    };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated { flag: DFlag::Alias }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(Alias); got {other:?}"),
    }
}

/// UnlinkId encode is rejected when DFLAG_UNLINK_ID is not negotiated.
///
/// The handshake lists DFLAG_UNLINK_ID among its mandatory peer flags, but
/// a connection established from externally negotiated flags can lack it;
/// op 35 to such a peer is an unrecognized opcode and would tear the
/// connection down.
///
/// Fail-when-reverted: if required_dflag() returns None for UnlinkId,
/// send() does not return Err here.
#[test]
fn unlink_id_encode_rejected_without_dflag_unlink_id() {
    use erly_dist::DFlag;
    // DFLAG_UNLINK_ID is handshake-mandatory, so the externally negotiated
    // constructor is the realistic way a connection can lack it.
    let mut conn = Connection::establish(DFlags::default().clear(DFlag::UnlinkId), 1, 2);
    assert!(!conn.negotiated_flags().contains(DFlag::UnlinkId));

    let from = make_pid("a@localhost", 1, 0, 1);
    let to = make_pid("b@localhost", 2, 0, 1);
    let msg = DistMessage::UnlinkId { id: 1, from, to };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated {
            flag: DFlag::UnlinkId,
        }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(UnlinkId); got {other:?}"),
    }
}

/// UnlinkIdAck carries the same capability requirement as UnlinkId.
#[test]
fn unlink_id_ack_encode_rejected_without_dflag_unlink_id() {
    use erly_dist::DFlag;
    let mut conn = Connection::establish(DFlags::default().clear(DFlag::UnlinkId), 1, 2);
    assert!(!conn.negotiated_flags().contains(DFlag::UnlinkId));

    let from = make_pid("a@localhost", 1, 0, 1);
    let to = make_pid("b@localhost", 2, 0, 1);
    let msg = DistMessage::UnlinkIdAck { id: 1, from, to };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated {
            flag: DFlag::UnlinkId,
        }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(UnlinkId); got {other:?}"),
    }
}

/// With DFLAG_UNLINK_ID negotiated, both unlink operations encode normally.
#[test]
fn unlink_messages_encode_when_dflag_unlink_id_negotiated() {
    use erly_dist::DFlag;

    let flags = DFlags::default().set(DFlag::UnlinkId);
    let mut conn = Connection::establish(flags, 1, 2);
    assert!(conn.negotiated_flags().contains(DFlag::UnlinkId));

    let from = make_pid("a@localhost", 1, 0, 1);
    let to = make_pid("b@localhost", 2, 0, 1);
    conn.send(DistMessage::UnlinkId {
        id: 1,
        from: from.clone(),
        to: to.clone(),
    })
    .expect("UnlinkId encodes with the flag negotiated");
    conn.send(DistMessage::UnlinkIdAck { id: 1, from, to })
        .expect("UnlinkIdAck encodes with the flag negotiated");
}

/// Native-record payloads are rejected when DFLAG_NATIVE_RECORDS is absent.
///
/// OTP has no downgrade shape for `RECORD_EXT`; sending one without the
/// negotiated capability would hand the peer an unknown ETF tag.
#[test]
fn native_record_payload_rejected_without_dflag_native_records() {
    use erly_dist::DFlag;
    let mut conn = make_connection_without_flag(DFlag::NativeRecords);
    assert!(!conn.negotiated_flags().contains(DFlag::NativeRecords));

    let from = make_pid("a@localhost", 1, 0, 1);
    let to = make_pid("b@localhost", 2, 0, 1);
    let msg = DistMessage::SendSender {
        from,
        to,
        message: Term::native_record(NativeRecord {
            module: Atom::known("foo"),
            name: Atom::known("point"),
            is_exported: false,
            fields: vec![(Atom::known("x"), Term::SmallInteger(10))],
        }),
        trace_token: None,
    };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated {
            flag: DFlag::NativeRecords,
        }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(NativeRecords); got {other:?}"),
    }
}

/// A native record found anywhere after leading leaves (in a tuple, list
/// element, improper tail, map key or value, or one level deeper) still
/// gates the send on the negotiated capability.
#[test]
fn native_record_after_leaf_prefix_rejected_without_dflag_native_records() {
    use erly_dist::DFlag;
    let record = || {
        Term::native_record(NativeRecord {
            module: Atom::known("foo"),
            name: Atom::known("point"),
            is_exported: false,
            fields: vec![(Atom::known("x"), Term::SmallInteger(10))],
        })
    };
    let leaf = || Term::Atom(Atom::known("leaf"));
    let list = |elements: Vec<Term>, tail: Term| Term::List {
        elements,
        tail: Box::new(tail),
    };
    let cases = [
        ("tuple", Term::Tuple(vec![leaf(), leaf(), record()])),
        ("list element", list(vec![leaf(), record()], Term::Nil)),
        ("list tail", list(vec![leaf(), leaf()], record())),
        (
            "map key",
            Term::Map(vec![(leaf(), leaf()), (record(), leaf())]),
        ),
        (
            "map value",
            Term::Map(vec![(leaf(), leaf()), (leaf(), record())]),
        ),
        (
            "nested",
            Term::Tuple(vec![
                leaf(),
                Term::Tuple(vec![leaf()]),
                Term::Tuple(vec![leaf(), list(vec![leaf(), record()], Term::Nil)]),
            ]),
        ),
    ];
    for (shape, message) in cases {
        let mut conn = make_connection_without_flag(DFlag::NativeRecords);
        let msg = DistMessage::SendSender {
            from: make_pid("a@localhost", 1, 0, 1),
            to: make_pid("b@localhost", 2, 0, 1),
            message,
            trace_token: None,
        };
        match conn.send(msg) {
            Err(DistError::FeatureNotNegotiated {
                flag: DFlag::NativeRecords,
            }) => {}
            other => panic!("{shape}: expected FeatureNotNegotiated(NativeRecords); got {other:?}"),
        }
    }
}

#[test]
fn deep_outbound_walkers_and_observer_fit_on_a_small_native_stack() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use erly_dist::TrafficObserver;

    struct CountingObserver(AtomicUsize);

    impl TrafficObserver for CountingObserver {
        fn on_inbound(&self, _bytes: &[u8], _event: &DistEvent) {}

        fn on_outbound(&self, _bytes: &[u8], _message: &DistMessage) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn wrap_in_tuples(mut term: Term, depth: usize) -> Term {
        for _ in 0..depth {
            term = Term::Tuple(vec![term]);
        }
        term
    }

    fn send_message(term: Term) -> DistMessage {
        DistMessage::Send {
            to: make_pid("target@host", 1, 2, 3),
            message: term,
            trace_token: None,
        }
    }

    std::thread::Builder::new()
        .name("deep-erldist-output".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let depth = 20_000;

            let mut cached = Connection::establish(DFlags::default(), 1, 2);
            let cached_frame = cached
                .send(send_message(wrap_in_tuples(
                    Term::Atom(Atom::known("cached_leaf")),
                    depth,
                )))
                .expect("cache-aware deep send");
            assert_eq!(&cached_frame[4..6], &[131, b'D']);

            let no_cache_flags = DFlags::default()
                .clear(DFlag::DistHdrAtomCache)
                .clear(DFlag::Fragments);
            let mut no_cache = Connection::establish(no_cache_flags, 1, 2);
            let no_cache_frame = no_cache
                .send(send_message(wrap_in_tuples(
                    Term::Atom(Atom::known("uncached_leaf")),
                    depth,
                )))
                .expect("pass-through deep send");
            assert_eq!(no_cache_frame[4], b'p');

            let observer = Arc::new(CountingObserver(AtomicUsize::new(0)));
            let mut observed = Connection::establish(DFlags::default(), 1, 2);
            observed.set_traffic_observer(observer.clone());
            observed
                .send(send_message(wrap_in_tuples(Term::Nil, depth)))
                .expect("observed deep send");
            assert_eq!(observer.0.load(Ordering::Relaxed), 1);

            let record = Term::native_record(NativeRecord {
                module: Atom::known("deep_module"),
                name: Atom::known("deep_record"),
                is_exported: false,
                fields: vec![(Atom::known("value"), Term::Nil)],
            });
            let mut no_records =
                Connection::establish(DFlags::default().clear(DFlag::NativeRecords), 1, 2);
            assert!(matches!(
                no_records.send(send_message(wrap_in_tuples(record, depth))),
                Err(DistError::FeatureNotNegotiated {
                    flag: DFlag::NativeRecords
                })
            ));
        })
        .expect("spawn deep erldist output test")
        .join()
        .expect("outbound distribution traversal must not overflow the stack");
}

/// PayloadExit encode is rejected when DFLAG_EXIT_PAYLOAD is not negotiated.
///
/// Sending op 24-28 without DFLAG_EXIT_PAYLOAD negotiated causes the peer
/// to see unrecognized opcodes, triggering a disconnect.
///
/// Fail-when-reverted: if required_dflag() returns None for PayloadExit,
/// send() does not return Err here.
#[test]
fn payload_exit_encode_rejected_without_dflag_exit_payload() {
    use erly_dist::DFlag;
    let mut conn = make_connection_without_flag(DFlag::ExitPayload);
    assert!(!conn.negotiated_flags().contains(DFlag::ExitPayload));

    let from = make_pid("a@localhost", 1, 0, 1);
    let to = make_pid("b@localhost", 2, 0, 1);
    let msg = DistMessage::PayloadExit {
        from,
        to,
        reason: Term::Atom(Atom::known("killed")),
        trace_token: None,
    };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated {
            flag: DFlag::ExitPayload,
        }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(ExitPayload); got {other:?}"),
    }
}

/// PayloadExit2 encode is rejected when DFLAG_EXIT_PAYLOAD is not negotiated.
#[test]
fn payload_exit2_encode_rejected_without_dflag_exit_payload() {
    use erly_dist::DFlag;
    let mut conn = make_connection_without_flag(DFlag::ExitPayload);
    assert!(!conn.negotiated_flags().contains(DFlag::ExitPayload));

    let from = make_pid("a@localhost", 1, 0, 1);
    let to = make_pid("b@localhost", 2, 0, 1);
    let msg = DistMessage::PayloadExit2 {
        from,
        to,
        reason: Term::Atom(Atom::known("normal")),
        trace_token: None,
    };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated {
            flag: DFlag::ExitPayload,
        }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(ExitPayload); got {other:?}"),
    }
}

/// PayloadMonitorPExit encode is rejected when DFLAG_EXIT_PAYLOAD is not negotiated.
#[test]
fn payload_monitor_p_exit_encode_rejected_without_dflag_exit_payload() {
    use erly_dist::{DFlag, MonitorTarget};
    let mut conn = make_connection_without_flag(DFlag::ExitPayload);
    assert!(!conn.negotiated_flags().contains(DFlag::ExitPayload));

    let from = MonitorTarget::Pid(make_pid("a@localhost", 1, 0, 1));
    let to = make_pid("b@localhost", 2, 0, 1);
    let ref_ = make_ref("a@localhost", 1, 7);
    let msg = DistMessage::PayloadMonitorPExit {
        from,
        to,
        ref_,
        reason: Term::Atom(Atom::known("noconnection")),
    };
    let result = conn.send(msg);
    match result {
        Err(DistError::FeatureNotNegotiated {
            flag: DFlag::ExitPayload,
        }) => { /* expected */ }
        other => panic!("expected FeatureNotNegotiated(ExitPayload); got {other:?}"),
    }
}

/// SpawnOption decoding: every named variant plus Other pass-through,
/// including `{group_leader, Pid}` -- which OTP has no spawn option for
/// (`erts_parse_spawn_opts` falls it through to `result = -1`,
/// `erts/emulator/beam/erl_process.c:12418-12420`), so it decodes to
/// `Other` rather than a typed variant.
#[test]
fn spawn_opts_decode_all_variants() {
    let pid_from = make_pid("a@localhost", 1, 0, 1);
    let pid_gl = make_pid("a@localhost", 2, 0, 1);
    let pid_leader = make_pid("a@localhost", 5, 0, 1);
    let ref_id = make_ref("a@localhost", 1, 77);

    let opts = Term::List {
        elements: vec![
            Term::Atom(Atom::known("link")),
            Term::Atom(Atom::known("monitor")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("priority")),
                Term::Atom(Atom::known("high")),
            ]),
            Term::Tuple(vec![
                Term::Atom(Atom::known("group_leader")),
                Term::Pid(pid_leader.clone()),
            ]),
            Term::Tuple(vec![
                Term::Atom(Atom::known("max_heap_size")),
                Term::SmallInteger(100),
            ]),
            Term::Atom(Atom::known("unknown_opt")), // -> Other
        ],
        tail: Box::new(Term::Nil),
    };
    let mfa = Term::Tuple(vec![
        Term::Atom(Atom::known("m")),
        Term::Atom(Atom::known("f")),
        Term::SmallInteger(0),
    ]);
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(29),
        Term::Reference(ref_id.clone()),
        Term::Pid(pid_from),
        Term::Pid(pid_gl),
        mfa,
        opts,
    ]);
    let frame = make_frame(&ctrl, Some(&Term::Nil));
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    match msg_of(&events[0]) {
        DistMessage::SpawnRequest { options, .. } => {
            let options = options.options().expect("proper opts list");
            assert_eq!(options.len(), 6);
            assert!(matches!(options[0], SpawnOption::Link));
            assert!(matches!(options[1], SpawnOption::Monitor));
            assert!(matches!(&options[2], SpawnOption::Priority(a) if a.as_bytes() == b"high"));
            assert!(matches!(&options[3], SpawnOption::Other(Term::Tuple(elems))
                    if elems.len() == 2
                        && matches!(&elems[0], Term::Atom(a) if a.as_bytes() == b"group_leader")
                        && matches!(&elems[1], Term::Pid(p) if p == &pid_leader)));
            assert!(matches!(options[4], SpawnOption::MaxHeapSize(100)));
            assert!(
                matches!(&options[5], SpawnOption::Other(t)
                    if t == &Term::Atom(Atom::known("unknown_opt"))),
                "the unknown option must pass through with its term intact, got {:?}",
                options[5]
            );
        }
        other => panic!("expected SpawnRequest; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Spawn Opts: shapes a real OTP peer can send that must not kill the
// connection.
//
// OTP's receiver treats an unaccepted option and an improper opts list
// alike: `erts_parse_spawn_opts`
// (`erts/emulator/beam/erl_process.c:12222`) returns `-1` for the former
// and `1` for the latter (`erl_process.c:12425-12427`), and `1` is the only
// positive value it can produce. `dist.c:2931-2935` folds every non-zero
// return into a `spawn_reply` carrying `badopt` and *keeps* the connection;
// `invalid_message` -- which does drop it -- is reached only for structural
// faults (control-tuple arity, non-external ref/pid, malformed MFA).
// ---------------------------------------------------------------------------

/// Build a SPAWN_REQUEST frame whose Opts field is the given term.
fn spawn_request_frame_with_opts(opts: Term) -> Vec<u8> {
    let mfa = Term::Tuple(vec![
        Term::Atom(Atom::known("m")),
        Term::Atom(Atom::known("f")),
        Term::SmallInteger(0),
    ]);
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(29),
        Term::Reference(make_ref("a@localhost", 1, 91)),
        Term::Pid(make_pid("a@localhost", 1, 0, 1)),
        Term::Pid(make_pid("a@localhost", 2, 0, 1)),
        mfa,
        opts,
    ]);
    make_frame(&ctrl, Some(&Term::Nil))
}

/// Decode a SPAWN_REQUEST with the given Opts term, returning the decoded
/// option list. Asserts the frame decoded to exactly one message event with
/// no BadFrame, i.e. that this Opts shape did not fail the decode.
fn decode_spawn_opts_field(opts: Term) -> SpawnOptList {
    let frame = spawn_request_frame_with_opts(opts);
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);
    assert_eq!(
        events.len(),
        1,
        "expected exactly one event; got {events:?}"
    );
    match msg_of(&events[0]) {
        DistMessage::SpawnRequest { options, .. } => options.clone(),
        other => panic!("expected SpawnRequest; got {other:?}"),
    }
}

/// Consecutive ETF list segments are one proper option list. The final
/// non-list tail alone remains improper, matching OTP's cons-tail walk.
#[test]
fn spawn_opts_nested_list_segments_follow_final_tail() {
    let proper = Term::List {
        elements: vec![Term::Atom(Atom::known("link"))],
        tail: Box::new(Term::List {
            elements: vec![Term::Atom(Atom::known("monitor"))],
            tail: Box::new(Term::Nil),
        }),
    };
    let decoded = decode_spawn_opts_field(proper);
    assert_eq!(
        decoded.options(),
        Ok(&[SpawnOption::Link, SpawnOption::Monitor][..])
    );

    let improper = Term::List {
        elements: vec![Term::Atom(Atom::known("link"))],
        tail: Box::new(Term::List {
            elements: vec![Term::Atom(Atom::known("monitor"))],
            tail: Box::new(Term::SmallInteger(42)),
        }),
    };
    let decoded = decode_spawn_opts_field(improper);
    assert_eq!(decoded.improper_tail(), Some(&Term::SmallInteger(42)));
    assert_eq!(decoded.options(), Err(&Term::SmallInteger(42)));
}

/// An improper Opts list decodes; the tail is carried, not dropped, and the
/// control message does not fail to decode.
#[test]
fn spawn_opts_improper_tail_is_carried_not_rejected() {
    let opts = Term::List {
        elements: vec![Term::Atom(Atom::known("link"))],
        tail: Box::new(Term::SmallInteger(42)),
    };
    let decoded = decode_spawn_opts_field(opts);

    assert!(!decoded.is_proper());
    assert_eq!(decoded.improper_tail(), Some(&Term::SmallInteger(42)));
    assert_eq!(
        decoded.options(),
        Err(&Term::SmallInteger(42)),
        "reaching the options must surface the improper tail, not the elements"
    );
}

/// An Opts field that is not a list at all lands in the same place: OTP's
/// `while (is_list(ap))` walk never starts and its `is_not_nil(ap)` check
/// returns 1, i.e. badopt rather than a structural fault.
#[test]
fn spawn_opts_non_list_field_is_carried_not_rejected() {
    let decoded = decode_spawn_opts_field(Term::Atom(Atom::known("not_a_list")));

    assert!(!decoded.is_proper());
    assert_eq!(
        decoded.improper_tail(),
        Some(&Term::Atom(Atom::known("not_a_list")))
    );
}

/// `{max_heap_size, #{size => N}}` is a valid OTP option (`erts_max_heap_size`,
/// `erts/emulator/beam/erl_gc.c:3794`, accepts a map). This crate does not
/// model the map form, so it must survive as `Other` -- not fail the decode.
#[test]
fn spawn_opts_max_heap_size_map_form_decodes_to_other() {
    let map_value = Term::Map(vec![
        (Term::Atom(Atom::known("size")), Term::SmallInteger(233)),
        (
            Term::Atom(Atom::known("kill")),
            Term::Atom(Atom::known("true")),
        ),
    ]);
    let opt = Term::Tuple(vec![
        Term::Atom(Atom::known("max_heap_size")),
        map_value.clone(),
    ]);
    let decoded = decode_spawn_opts_field(Term::List {
        elements: vec![opt.clone()],
        tail: Box::new(Term::Nil),
    });
    let options = decoded.options().expect("proper opts list");

    assert_eq!(options.len(), 1);
    assert_eq!(
        options[0],
        SpawnOption::Other(opt),
        "the map form must be preserved verbatim, not summarised or coerced"
    );
}

/// A `{priority, V}` whose `V` is not an atom is a modelled key with an
/// unmodelled value shape: `Other`, carrying the whole tuple.
#[test]
fn spawn_opts_non_atom_priority_decodes_to_other() {
    let opt = Term::Tuple(vec![
        Term::Atom(Atom::known("priority")),
        Term::SmallInteger(7),
    ]);
    let decoded = decode_spawn_opts_field(Term::List {
        elements: vec![opt.clone()],
        tail: Box::new(Term::Nil),
    });
    let options = decoded.options().expect("proper opts list");

    assert_eq!(options, &[SpawnOption::Other(opt)]);
}

/// A truncated / structurally malformed control message still fails loud.
/// The Opts relaxation above is about well-formed terms carrying options we
/// do not model; it must not soften genuine framing faults.
#[test]
fn spawn_request_malformed_mfa_still_bad_frame() {
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(29),
        Term::Reference(make_ref("a@localhost", 1, 92)),
        Term::Pid(make_pid("a@localhost", 1, 0, 1)),
        Term::Pid(make_pid("a@localhost", 2, 0, 1)),
        Term::Atom(Atom::known("not_an_mfa_tuple")),
        Term::Nil,
    ]);
    let frame = make_frame(&ctrl, Some(&Term::Nil));
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    assert!(
        matches!(
            &events[0],
            DistEvent::BadFrame {
                source: DistError::BadFraming { .. },
                ..
            }
        ),
        "a malformed MFA is a structural fault and must still fail loud; got {:?}",
        events[0]
    );
    assert!(
        conn.is_failed(),
        "a structural fault must fail the connection"
    );
}

/// An improper Opts list round-trips: encode reproduces the tail the
/// decoder saw.
#[test]
fn spawn_opts_improper_tail_round_trips() {
    let opts = SpawnOptList::improper(
        vec![SpawnOption::Link, SpawnOption::Monitor],
        Term::Atom(Atom::known("garbage_tail")),
    );
    let msg = DistMessage::SpawnRequest {
        request_id: make_ref("a@localhost", 1, 93),
        from: make_pid("a@localhost", 1, 0, 1),
        group_leader: make_pid("a@localhost", 2, 0, 1),
        module: Atom::known("m"),
        function: Atom::known("f"),
        arity: 0,
        arg_list: Term::Nil,
        options: opts.clone(),
        trace_token: None,
    };

    let mut encoder = make_spawn_connection();
    let frame = encoder.send(msg).expect("encode");
    let mut decoder = make_spawn_connection();
    let events = decoder.feed_bytes(&frame);

    assert_eq!(events.len(), 1, "got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::SpawnRequest { options, .. } => assert_eq!(options, &opts),
        other => panic!("expected SpawnRequest; got {other:?}"),
    }
}

/// A zero-element improper list *is* its tail. The encoder emits the bare
/// tail term (not a zero-length `LIST_EXT`); on decode even a zero-length
/// `LIST_EXT` normalises to its tail term (the erly-etf visitor passes it
/// straight through), so the decoder recovers the same value either way.
#[test]
fn spawn_opts_bare_improper_tail_round_trips() {
    let opts = SpawnOptList::improper(Vec::new(), Term::SmallInteger(9));
    let msg = DistMessage::SpawnRequest {
        request_id: make_ref("a@localhost", 1, 94),
        from: make_pid("a@localhost", 1, 0, 1),
        group_leader: make_pid("a@localhost", 2, 0, 1),
        module: Atom::known("m"),
        function: Atom::known("f"),
        arity: 0,
        arg_list: Term::Nil,
        options: opts.clone(),
        trace_token: None,
    };

    let mut encoder = make_spawn_connection();
    let frame = encoder.send(msg).expect("encode");
    let mut decoder = make_spawn_connection();
    let events = decoder.feed_bytes(&frame);

    assert_eq!(events.len(), 1, "got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::SpawnRequest { options, .. } => assert_eq!(options, &opts),
        other => panic!("expected SpawnRequest; got {other:?}"),
    }
}

/// `SpawnOptList::improper` with a `Nil` tail is a proper list: `[X | []]`
/// is `[X]`, and a caller cannot manufacture a phantom badopt from one.
#[test]
fn spawn_opts_nil_tail_normalises_to_proper() {
    let opts = SpawnOptList::improper(vec![SpawnOption::Link], Term::Nil);
    assert!(opts.is_proper());
    assert_eq!(opts.options(), Ok(&[SpawnOption::Link][..]));
}

/// The constructor and the wire decoder classify a list-valued tail the
/// same way: `[link | [monitor]]` is the proper list `[link, monitor]`,
/// not a list improper at a nested list term.
#[test]
fn spawn_opt_list_constructor_agrees_with_the_wire_decoder_on_list_tails() {
    let tail = Term::List {
        elements: vec![Term::Atom(Atom::known("monitor"))],
        tail: Box::new(Term::Nil),
    };
    let opts = SpawnOptList::improper(vec![SpawnOption::Link], tail);
    assert!(opts.is_proper());
    assert_eq!(
        opts.options(),
        Ok(&[SpawnOption::Link, SpawnOption::Monitor][..])
    );
}

/// A tail that ends in a non-list value after nested list cells is one
/// improper list whose tail is that terminal value, matching the decoder's
/// cons walk.
#[test]
fn spawn_opt_list_constructor_walks_to_the_terminal_tail() {
    let tail = Term::List {
        elements: vec![Term::Atom(Atom::known("monitor"))],
        tail: Box::new(Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(Atom::known("priority")),
                Term::Atom(Atom::known("max")),
            ])],
            tail: Box::new(Term::SmallInteger(7)),
        }),
    };
    let opts = SpawnOptList::improper(vec![SpawnOption::Link], tail);
    assert!(!opts.is_proper());
    assert_eq!(opts.options(), Err(&Term::SmallInteger(7)));
    assert_eq!(opts.improper_tail(), Some(&Term::SmallInteger(7)));
}

/// SpawnReply with malformed Result (neither Pid nor Atom) -> BadFrame.
#[test]
fn spawn_reply_malformed_result_bad_frame() {
    let ref_id = make_ref("a@localhost", 1, 88);
    let pid_to = make_pid("a@localhost", 3, 0, 1);
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(31),
        Term::Reference(ref_id),
        Term::Pid(pid_to),
        Term::SmallInteger(0),
        Term::SmallInteger(42), // neither Pid nor Atom
    ]);
    let frame = make_frame(&ctrl, None);
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadFraming { reason },
        } => {
            assert!(
                reason.contains("SpawnReply result"),
                "reason should mention SpawnReply result; got: {reason}"
            );
        }
        other => panic!("expected BadFrame(BadFraming); got {other:?}"),
    }
    assert!(conn.is_failed());
}

/// SpawnRequest with MFA arity > i32::MAX (BigInt wire encoding) must round-trip.
///
/// `encode_u64_as_term(arity as u64)` produces `Term::BigInt` for arity values
/// in the range `i32::MAX+1..=u32::MAX`. The previous `extract_mfa` only
/// handled `SmallInteger` and `Integer`, so a decode following an encode of
/// such an arity would fail with `BadFraming`.
#[test]
fn spawn_request_mfa_bigint_arity_round_trips() {
    let pid_from = make_pid("a@localhost", 1, 0, 1);
    let pid_gl = make_pid("a@localhost", 2, 0, 1);
    let ref_id = make_ref("a@localhost", 1, 99);
    let module = Atom::known("mymod");
    let function = Atom::known("myfun");
    // An arity in the BigInt-encoded range (> i32::MAX).
    let arity: u32 = 2_147_483_648; // i32::MAX + 1

    let arg_list = Term::Nil;
    let msg = DistMessage::SpawnRequest {
        request_id: ref_id.clone(),
        from: pid_from.clone(),
        group_leader: pid_gl.clone(),
        module: module.clone(),
        function: function.clone(),
        arity,
        arg_list,
        options: vec![].into(),
        trace_token: None,
    };
    let mut encoder = make_spawn_connection();
    let frame = encoder.send(msg).expect("encode should succeed");

    let mut decoder = make_spawn_connection();
    let events = decoder.feed_bytes(&frame);

    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::SpawnRequest { arity: a, .. } => {
            assert_eq!(*a, arity, "arity must survive BigInt round-trip");
        }
        other => panic!("expected SpawnRequest; got {other:?}"),
    }
}

/// extract_atom returns IdentityKindMismatch (not BadFraming) when a control-tuple
/// atom field holds a non-atom term, consistent with extract_pid and extract_ref.
///
/// SpawnRequest op 29 uses extract_atom for the module and function fields;
/// passing a Pid in the module slot should produce IdentityKindMismatch { Atom }.
#[test]
fn spawn_request_non_atom_module_yields_identity_kind_mismatch() {
    use erly_dist::IdentityKind;

    let pid_from = make_pid("a@localhost", 1, 0, 1);
    let pid_gl = make_pid("a@localhost", 2, 0, 1);
    let ref_id = make_ref("a@localhost", 1, 77);
    // Put a Pid where the module Atom should be.
    let bad_module = Term::Pid(make_pid("a@localhost", 9, 0, 1));
    let function = Term::Atom(Atom::known("myfun"));
    let mfa = Term::Tuple(vec![bad_module, function, Term::SmallInteger(0)]);
    let opts = Term::Nil;
    let arg_list = Term::Nil;
    let ctrl = Term::Tuple(vec![
        Term::SmallInteger(29),
        Term::Reference(ref_id),
        Term::Pid(pid_from),
        Term::Pid(pid_gl),
        mfa,
        opts,
    ]);
    let frame = make_frame(&ctrl, Some(&arg_list));
    let mut conn = make_spawn_connection();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source:
                DistError::IdentityKindMismatch {
                    expected: IdentityKind::Atom,
                },
        } => {}
        other => panic!("expected BadFrame(IdentityKindMismatch {{ Atom }}); got {other:?}"),
    }
    assert!(conn.is_failed());
}

// ---------------------------------------------------------------------------
// Concurrent in-flight RPC interleaving
// ---------------------------------------------------------------------------

/// Two outbound calls land their replies in *reverse* order on the wire.
/// The decoder must surface each reply as a distinct `DistMessage::SendSender`
/// carrying the alias `Reference` that pairs it with its originator;
/// the `Rpc` state machine's correlation table relies on this -- a regression in the
/// decoder that swapped, collapsed, or cross-talked the two refs would
/// route reply B to caller A.
///
/// This is the wire-level half of the test described in the
/// the codec's "Concurrent in-flight RPC verification" documentation
/// bullet. The higher-level `Rpc::on_event` correlation is covered by
/// `rpc_unit::tests::two_concurrent_calls_match_independently_in_either_order`.
#[test]
fn two_in_flight_calls_replies_arrive_reversed_no_cross_talk() {
    use erly_dist::{DFlag, DFlags};

    // Build a connection with both DistHdrAtomCache (default) AND ALIAS
    // negotiated -- the modern reply path uses DOP_ALIAS_SEND (op 33).
    let mut conn = make_connection_via_handshake();

    let self_pid_for_caller = make_pid("a@localhost", 10, 0, 1);
    let mref_a = make_ref("a@localhost", 1, 0xAAAA_0001);
    let mref_b = make_ref("a@localhost", 1, 0xBBBB_0002);

    // The reply envelope shape that the OTP gen_server reply path emits
    // on an alias-tagged From: a 2-tuple `{[alias|Mref], Reply}` delivered
    // as a SEND (op 22 SEND_SENDER without a payload-only flag) to the
    // caller's pid. See `gen.erl:549-550` and `rpc.erl:191`.
    let alias_atom = Atom::known("alias");
    let reply_payload_a = Term::Atom(Atom::known("reply_for_a"));
    let reply_payload_b = Term::Atom(Atom::known("reply_for_b"));

    let envelope_for = |mref: Ref, reply: Term| -> Term {
        Term::Tuple(vec![
            Term::List {
                elements: vec![Term::Atom(alias_atom.clone())],
                tail: Box::new(Term::Reference(mref)),
            },
            reply,
        ])
    };

    let envelope_b = envelope_for(mref_b.clone(), reply_payload_b.clone());
    let envelope_a = envelope_for(mref_a.clone(), reply_payload_a.clone());

    // Build SEND control messages: {22, _Cookie='', To}
    // (op 22 SEND_SENDER carrying the sender pid; op 2 SEND would also work
    // for older peers but we exercise the modern path used by OTP 25+).
    let send_ctrl = |from: Pid, to: Pid| -> Term {
        Term::Tuple(vec![Term::SmallInteger(22), Term::Pid(from), Term::Pid(to)])
    };

    let from_peer = make_pid("b@localhost", 7, 0, 2);
    let ctrl_b = send_ctrl(from_peer.clone(), self_pid_for_caller.clone());
    let ctrl_a = send_ctrl(from_peer.clone(), self_pid_for_caller.clone());

    // Encode the two reply frames separately, concatenate them, feed in one
    // shot. This exercises the decoder's ability to consume two whole frames
    // from one feed_bytes call, which is the realistic case under a real
    // socket where TCP coalescing can deliver both frames in one read.
    let frame_b = make_frame(&ctrl_b, Some(&envelope_b));
    let frame_a = make_frame(&ctrl_a, Some(&envelope_a));
    let mut combined = Vec::with_capacity(frame_b.len() + frame_a.len());
    combined.extend_from_slice(&frame_b); // B first on the wire
    combined.extend_from_slice(&frame_a); // A second

    let events = conn.feed_bytes(&combined);
    assert_eq!(
        events.len(),
        2,
        "expected exactly two events for two frames; got {}",
        events.len()
    );

    // First event must be the B reply (B was first on the wire), second
    // the A reply. Correlation key is the `Reference` in the alias tail.
    let extract_mref = |evt: &DistEvent| -> Ref {
        let DistMessage::SendSender {
            from,
            to,
            message,
            trace_token,
        } = msg_of(evt)
        else {
            panic!("expected SendSender, got {evt:?}");
        };
        // The envelope identity must survive alongside the payload: each
        // reply is addressed to the caller's pid from the peer's sender pid,
        // with no trace token.
        assert_eq!(from, &from_peer, "reply must carry the peer's sender pid");
        assert_eq!(
            to, &self_pid_for_caller,
            "reply must be addressed to the caller pid"
        );
        assert!(trace_token.is_none(), "reply carries no trace token");
        let Term::Tuple(elems) = message else {
            panic!("expected 2-tuple message body");
        };
        assert_eq!(elems.len(), 2);
        let Term::List { tail, .. } = &elems[0] else {
            panic!("expected improper list head");
        };
        let Term::Reference(mref) = tail.as_ref() else {
            panic!("expected Reference in improper-list tail");
        };
        mref.clone()
    };
    let extract_reply = |evt: &DistEvent| -> Term {
        let DistMessage::SendSender { message, .. } = msg_of(evt) else {
            panic!("expected SendSender");
        };
        let Term::Tuple(elems) = message else {
            panic!();
        };
        elems[1].clone()
    };

    assert_eq!(
        extract_mref(&events[0]),
        mref_b,
        "first event must carry mref_b (B was first on the wire)"
    );
    assert_eq!(
        extract_reply(&events[0]),
        reply_payload_b,
        "first event must carry the B reply payload"
    );
    assert_eq!(
        extract_mref(&events[1]),
        mref_a,
        "second event must carry mref_a (A was second on the wire)"
    );
    assert_eq!(
        extract_reply(&events[1]),
        reply_payload_a,
        "second event must carry the A reply payload"
    );

    // Cross-talk negative: the refs must be distinct (the encoder did not
    // collapse two replies into one).
    assert_ne!(mref_a, mref_b, "test inputs must be distinct refs");

    // Connection must not be in a failed state.
    assert!(
        !conn.is_failed(),
        "connection must survive interleaved reply frames"
    );

    // Suppress unused warning if DFlags / DFlag drift removes the import.
    let _ = DFlags::default().contains(DFlag::Alias);
}

// ---------------------------------------------------------------------------
// Wire-fidelity: SEND / REG_SEND unused field must encode as am_Empty
// ---------------------------------------------------------------------------

/// OTP encodes the Unused sentinel field in SEND (op 2 here; the traced op 12
/// shares the same sentinel position) as `am_Empty`, the empty atom `''`
/// (SMALL_ATOM_UTF8_EXT tag 119, length 0). This test pins the encoder
/// output for plain op 2: the second element of the control tuple must be
/// the empty atom, not NIL_EXT (tag 106, the empty list).
///
/// Reference: dist.c:1692 `sender_id = am_Empty` for the DOP_SEND path.
///
/// Fails before the fix because the encoder uses `Term::Nil` there.
#[test]
fn send_unused_field_is_empty_atom_not_nil() {
    use erly_dist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};

    // Build a no-cache connection so the encoded control tuple is a plain
    // ETF term without atom-cache substitution -- easier to inspect raw bytes.
    fn make_no_cache_identity(name: &str, creation: u32, role: HandshakeRole) -> HandshakeIdentity {
        let flags = DFlags::default().clear(DFlag::DistHdrAtomCache);
        HandshakeIdentity::new(
            erly_symbols::NodeName::parse(name).expect("valid"),
            creation,
            role,
            flags,
        )
    }

    let init_id = make_no_cache_identity("a@localhost", 1, HandshakeRole::Initiator);
    let peer_name = erly_symbols::NodeName::parse("b@localhost").expect("valid");
    let cookie = "testcookie";
    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, peer_name, cookie, 2, 12345678);
    let acc_id = make_no_cache_identity("b@localhost", 2, HandshakeRole::Acceptor);
    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 87654321);
    let acc_evts = acceptor.feed_bytes(&init_bytes);
    let mut acc_write: Vec<u8> = Vec::new();
    for e in &acc_evts {
        if let HandshakeEvent::WriteBytes(b) = e {
            acc_write.extend_from_slice(b);
        }
    }
    let init_evts = initiator.feed_bytes(&acc_write);
    let mut init_write: Vec<u8> = Vec::new();
    for e in &init_evts {
        if let HandshakeEvent::WriteBytes(b) = e {
            init_write.extend_from_slice(b);
        }
    }
    let acc_evts2 = acceptor.feed_bytes(&init_write);
    let mut acc_write2: Vec<u8> = Vec::new();
    for e in &acc_evts2 {
        if let HandshakeEvent::WriteBytes(b) = e {
            acc_write2.extend_from_slice(b);
        }
    }
    let _ = initiator.feed_bytes(&acc_write2);
    let mut conn = initiator.into_connection().expect("handshake complete");

    let pid = make_pid("a@host", 1, 0, 1);
    let msg = DistMessage::Send {
        to: pid,
        message: Term::SmallInteger(42),
        trace_token: None,
    };
    let frame = conn.send(msg).expect("encode");

    // Frame layout: [len:u32]['p'][131][ETF control tuple bytes...]
    // Control tuple is SMALL_TUPLE_EXT {104, 3} followed by 3 elements.
    // Element 0: op 2 as SMALL_INTEGER_EXT {97, 2}
    // Element 1: Unused -- must be SMALL_ATOM_UTF8_EXT {119, 0}, NOT NIL_EXT {106}
    let body = &frame[4..]; // strip length prefix
    assert_eq!(body[0], b'p', "expect PASS_THROUGH tag");
    assert_eq!(body[1], 131, "expect VERSION_MAGIC after 'p'");
    // ETF bytes start at body[2]: SMALL_TUPLE_EXT 104, arity 3
    assert_eq!(body[2], 104, "control must be SMALL_TUPLE_EXT (104)");
    assert_eq!(body[3], 3, "control arity must be 3 for SEND");
    // Element 0: SMALL_INTEGER_EXT (97) value 2
    assert_eq!(body[4], 97, "op must be SMALL_INTEGER_EXT (97)");
    assert_eq!(body[5], 2, "op value must be 2 (DOP_SEND)");
    // Element 1: the Unused sentinel -- must be SMALL_ATOM_UTF8_EXT (119), not NIL_EXT (106)
    assert_ne!(
        body[6], 106,
        "Unused sentinel must NOT be NIL_EXT (106) -- OTP uses am_Empty (empty atom)"
    );
    assert_eq!(
        body[6], 119,
        "Unused sentinel must be SMALL_ATOM_UTF8_EXT (119)"
    );
    assert_eq!(body[7], 0, "empty atom must have length 0");
}

/// OTP encodes the Cookie sentinel in REG_SEND (op 6 / 16) as `am_Empty`.
/// This test pins the encoder output: the third element of the control tuple
/// must be the empty atom, not NIL_EXT.
///
/// Reference: dist.c:1672-1673 `TUPLE4(..., am_Empty, remote)`.
///
/// Fails before the fix because the encoder uses `Term::Nil` there.
#[test]
fn reg_send_cookie_field_is_empty_atom_not_nil() {
    use erly_dist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};

    fn make_no_cache_identity(name: &str, creation: u32, role: HandshakeRole) -> HandshakeIdentity {
        let flags = DFlags::default().clear(DFlag::DistHdrAtomCache);
        HandshakeIdentity::new(
            erly_symbols::NodeName::parse(name).expect("valid"),
            creation,
            role,
            flags,
        )
    }

    let init_id = make_no_cache_identity("a@localhost", 1, HandshakeRole::Initiator);
    let peer_name = erly_symbols::NodeName::parse("b@localhost").expect("valid");
    let cookie = "testcookie";
    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, peer_name, cookie, 2, 12345678);
    let acc_id = make_no_cache_identity("b@localhost", 2, HandshakeRole::Acceptor);
    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 87654321);
    let acc_evts = acceptor.feed_bytes(&init_bytes);
    let mut acc_write: Vec<u8> = Vec::new();
    for e in &acc_evts {
        if let HandshakeEvent::WriteBytes(b) = e {
            acc_write.extend_from_slice(b);
        }
    }
    let init_evts = initiator.feed_bytes(&acc_write);
    let mut init_write: Vec<u8> = Vec::new();
    for e in &init_evts {
        if let HandshakeEvent::WriteBytes(b) = e {
            init_write.extend_from_slice(b);
        }
    }
    let acc_evts2 = acceptor.feed_bytes(&init_write);
    let mut acc_write2: Vec<u8> = Vec::new();
    for e in &acc_evts2 {
        if let HandshakeEvent::WriteBytes(b) = e {
            acc_write2.extend_from_slice(b);
        }
    }
    let _ = initiator.feed_bytes(&acc_write2);
    let mut conn = initiator.into_connection().expect("handshake complete");

    let from = make_pid("a@host", 1, 0, 1);
    let to_name = Atom::known("my_server");
    let msg = DistMessage::RegSend {
        from,
        to_name,
        message: Term::SmallInteger(1),
        trace_token: None,
    };
    let frame = conn.send(msg).expect("encode");

    // Frame: [len:u32]['p'][131][SMALL_TUPLE_EXT 104, 4, <elems>...]
    // Element 0: op 6 (SMALL_INTEGER_EXT 97, 6)
    // Element 1: FromPid (NEW_PID_EXT 88, ...)
    // Element 2: Cookie -- must be SMALL_ATOM_UTF8_EXT (119), not NIL_EXT (106)
    let body = &frame[4..];
    assert_eq!(body[0], b'p', "expect PASS_THROUGH tag");
    assert_eq!(body[1], 131, "expect VERSION_MAGIC");
    assert_eq!(body[2], 104, "control must be SMALL_TUPLE_EXT (104)");
    assert_eq!(body[3], 4, "control arity must be 4 for REG_SEND");
    // Op is SMALL_INTEGER_EXT (97), value 6
    assert_eq!(body[4], 97, "op tag");
    assert_eq!(body[5], 6, "op value must be 6 (DOP_REG_SEND)");
    // Element 1 is a NewPID (tag 88). Skip past it to find element 2.
    // NEW_PID_EXT layout: tag(1) + node_atom(var) + id(4) + serial(4) + creation(4)
    // node_atom: SMALL_ATOM_UTF8_EXT(119) + len(1) + bytes
    assert_eq!(body[6], 88, "FromPid must be NEW_PID_EXT (88)");
    assert_eq!(
        body[7], 119,
        "FromPid node atom must be SMALL_ATOM_UTF8_EXT (119)"
    );
    let pid_atom_len = body[8] as usize; // body[7] is tag 119, body[8] is len
    let pid_end = 6 + 1 + 1 + 1 + pid_atom_len + 4 + 4 + 4;
    let cookie_tag_pos = pid_end;
    assert_ne!(
        body[cookie_tag_pos], 106,
        "Cookie sentinel must NOT be NIL_EXT (106) -- OTP uses am_Empty (empty atom)"
    );
    assert_eq!(
        body[cookie_tag_pos], 119,
        "Cookie sentinel must be SMALL_ATOM_UTF8_EXT (119)"
    );
    assert_eq!(body[cookie_tag_pos + 1], 0, "empty atom must have length 0");
}

// ---------------------------------------------------------------------------
// Tests: ALTACT_SIG_SEND (op 37, OTP 28+)
//
// Wire shape: {37, Flags, From, To} (4-tuple) or
//             {37, Flags, From, To, Token} (5-tuple when TOKEN set),
// followed by a payload term.
//
// Flag bits (low byte of Flags integer):
//   0x01 PRIO  -- priority message
//   0x02 TOKEN -- trace token present (5-tuple)
//   0x04 ALIAS -- To is a reference (process alias)
//   0x08 NAME  -- To is an atom (registered name)
//   0x10 EXIT  -- exit signal (payload is the exit reason)
//
// Reference: erts/emulator/beam/dist.c:2579 (decode), dist.c:1646 (encode),
// dist.h:182 (op), dist.h:188-192 (flag bits).
// ---------------------------------------------------------------------------

/// Build a Connection with AltactSig negotiated for encode/round-trip tests.
///
/// `DFlags::default()` already includes AltactSig, so this uses the default
/// flag set; the named helper keeps the altact tests' intent explicit.
fn make_altact_connection() -> Connection {
    Connection::establish(DFlags::default(), 1, 2)
}

/// Test (a): message to a Pid target, no token.
///
/// Wire shape: {37, 0, From, ToPid} + payload. Flags=0 means no PRIO, no
/// TOKEN, no ALIAS, no NAME, no EXIT -- a plain message to a pid.
#[test]
fn altact_sig_send_pid_target_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_pid = make_pid("b@host", 2, 0, 1);
    let message = Term::Atom(Atom::known("hello"));

    let msg = DistMessage::AltactSigSend {
        from: from.clone(),
        to: AltactTarget::Pid(to_pid.clone()),
        is_exit: false,
        prio: false,
        payload: message.clone(),
        trace_token: None,
    };

    let mut encoder = make_altact_connection();
    let frame_bytes = encoder.send(msg).expect("encode AltactSigSend/Pid");

    // Decode side: a plain Connection::establish (no AltactSig needed to receive).
    let mut decoder = Connection::establish(DFlags::default(), 1, 2);
    let events = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::AltactSigSend {
            from: got_from,
            to: AltactTarget::Pid(got_pid),
            is_exit: false,
            prio: false,
            payload: got_payload,
            trace_token: None,
        } => {
            assert_eq!(got_from, &from);
            assert_eq!(got_pid, &to_pid);
            assert_eq!(got_payload, &message);
        }
        other => panic!("expected AltactSigSend/Pid, got {other:?}"),
    }
}

/// Test (b): alias target (Ref) with a trace token (ALIAS | TOKEN flags).
///
/// Wire shape: {37, 0x06, From, AliasRef, Token} + payload.
/// flags = 0x04 (ALIAS) | 0x02 (TOKEN) = 0x06.
#[test]
fn altact_sig_send_alias_target_with_token_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let alias = make_ref("a@host", 1, 77);
    let message = Term::Tuple(vec![
        Term::Atom(Atom::known("reply")),
        Term::SmallInteger(42),
    ]);
    let token = Term::Atom(Atom::known("trace_token"));

    let msg = DistMessage::AltactSigSend {
        from: from.clone(),
        to: AltactTarget::Alias(alias.clone()),
        is_exit: false,
        prio: false,
        payload: message.clone(),
        trace_token: Some(token.clone()),
    };

    let mut encoder = make_altact_connection();
    let frame_bytes = encoder.send(msg).expect("encode AltactSigSend/Alias+Token");

    let mut decoder = Connection::establish(DFlags::default(), 1, 2);
    let events = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::AltactSigSend {
            from: got_from,
            to: AltactTarget::Alias(got_alias),
            is_exit: false,
            prio: false,
            payload: got_payload,
            trace_token: Some(got_token),
        } => {
            assert_eq!(got_from, &from);
            assert_eq!(got_alias, &alias);
            assert_eq!(got_payload, &message);
            assert_eq!(got_token, &token);
        }
        other => panic!("expected AltactSigSend/Alias+Token, got {other:?}"),
    }
}

/// Test (c): name target (Atom) -- NAME flag set.
///
/// Wire shape: {37, 0x08, From, ToName} + payload.
/// flags = 0x08 (NAME).
#[test]
fn altact_sig_send_name_target_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let name = Atom::known("my_server");
    let message = Term::Atom(Atom::known("ping"));

    let msg = DistMessage::AltactSigSend {
        from: from.clone(),
        to: AltactTarget::Name(name.clone()),
        is_exit: false,
        prio: false,
        payload: message.clone(),
        trace_token: None,
    };

    let mut encoder = make_altact_connection();
    let frame_bytes = encoder.send(msg).expect("encode AltactSigSend/Name");

    let mut decoder = Connection::establish(DFlags::default(), 1, 2);
    let events = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::AltactSigSend {
            from: got_from,
            to: AltactTarget::Name(got_name),
            is_exit: false,
            prio: false,
            payload: got_payload,
            trace_token: None,
        } => {
            assert_eq!(got_from, &from);
            assert_eq!(got_name, &name);
            assert_eq!(got_payload, &message);
        }
        other => panic!("expected AltactSigSend/Name, got {other:?}"),
    }
}

/// Test (d): exit signal (is_exit=true) to a Pid target -- EXIT flag set.
///
/// Wire shape: {37, 0x10, From, ToPid} + exit_reason payload.
/// flags = 0x10 (EXIT).
#[test]
fn altact_sig_send_exit_signal_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_pid = make_pid("b@host", 2, 0, 1);
    let reason = Term::Atom(Atom::known("killed"));

    let msg = DistMessage::AltactSigSend {
        from: from.clone(),
        to: AltactTarget::Pid(to_pid.clone()),
        is_exit: true,
        prio: false,
        payload: reason.clone(),
        trace_token: None,
    };

    let mut encoder = make_altact_connection();
    let frame_bytes = encoder.send(msg).expect("encode AltactSigSend/Exit");

    let mut decoder = Connection::establish(DFlags::default(), 1, 2);
    let events = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::AltactSigSend {
            from: got_from,
            to: AltactTarget::Pid(got_pid),
            is_exit: true,
            prio: false,
            payload: got_payload,
            trace_token: None,
        } => {
            assert_eq!(got_from, &from);
            assert_eq!(got_pid, &to_pid);
            assert_eq!(got_payload, &reason);
        }
        other => panic!("expected AltactSigSend/Exit, got {other:?}"),
    }
}

/// Test (e): priority message (prio=true) to a Pid target -- PRIO flag set.
///
/// Wire shape: {37, 0x01, From, ToPid} + payload.
/// flags = 0x01 (PRIO).
#[test]
fn altact_sig_send_prio_flag_round_trip() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_pid = make_pid("b@host", 2, 0, 1);
    let message = Term::Atom(Atom::known("urgent"));

    let msg = DistMessage::AltactSigSend {
        from: from.clone(),
        to: AltactTarget::Pid(to_pid.clone()),
        is_exit: false,
        prio: true,
        payload: message.clone(),
        trace_token: None,
    };

    let mut encoder = make_altact_connection();
    let frame_bytes = encoder.send(msg).expect("encode AltactSigSend/Prio");

    let mut decoder = Connection::establish(DFlags::default(), 1, 2);
    let events = decoder.feed_bytes(&frame_bytes);
    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match msg_of(&events[0]) {
        DistMessage::AltactSigSend {
            from: got_from,
            to: AltactTarget::Pid(got_pid),
            is_exit: false,
            prio: true,
            payload: got_payload,
            trace_token: None,
        } => {
            assert_eq!(got_from, &from);
            assert_eq!(got_pid, &to_pid);
            assert_eq!(got_payload, &message);
        }
        other => panic!("expected AltactSigSend/Prio, got {other:?}"),
    }
}

/// Test: both ALIAS (0x04) and NAME (0x08) flags set is an invalid wire shape.
///
/// OTP does `goto invalid_message` when both are set (dist.c:2649-2651).
/// We must surface a typed error (BadFrame), not coerce or fabricate a value.
#[test]
fn altact_sig_send_both_alias_and_name_flags_is_bad_frame() {
    let from = make_pid("a@host", 1, 0, 1);
    let to_pid = make_pid("b@host", 2, 0, 1);
    let payload = Term::Atom(Atom::known("should_not_decode"));

    // flags = 0x04 (ALIAS) | 0x08 (NAME) = 0x0c -- both set, invalid per OTP.
    let control = Term::Tuple(vec![
        Term::SmallInteger(37),
        Term::SmallInteger(0x0c),
        Term::Pid(from),
        Term::Pid(to_pid),
    ]);
    let frame = make_frame(&control, Some(&payload));

    let mut conn = Connection::establish(DFlags::default(), 1, 2);
    let events = conn.feed_bytes(&frame);
    assert_eq!(events.len(), 1, "expected one event; got {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadFraming { reason },
        } => {
            assert!(
                reason.contains("both ALIAS and NAME"),
                "expected the ALIAS+NAME mutual-exclusion cause; got {reason}"
            );
        }
        other => panic!("expected BadFrame(BadFraming), got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "the invalid ALIAS+NAME shape must fail the connection"
    );
}

// ---------------------------------------------------------------------------
// Inflight traffic observer (TrafficObserver hook)
// ---------------------------------------------------------------------------

mod traffic_observer {
    use super::*;
    use std::sync::{Arc, Mutex};

    use erly_dist::TrafficObserver;

    /// A recording observer: captures the wire bytes plus a debug rendering
    /// of each observed inbound event, and the wire bytes plus the typed
    /// message for each outbound send.
    #[derive(Default)]
    struct Recorder {
        inbound: Mutex<Vec<(Vec<u8>, String)>>,
        outbound: Mutex<Vec<(Vec<u8>, DistMessage)>>,
        outbound_ticks: Mutex<Vec<Vec<u8>>>,
    }

    impl TrafficObserver for Recorder {
        fn on_inbound(&self, bytes: &[u8], event: &DistEvent) {
            self.inbound
                .lock()
                .unwrap()
                .push((bytes.to_vec(), format!("{event:?}")));
        }
        fn on_outbound(&self, bytes: &[u8], message: &DistMessage) {
            self.outbound
                .lock()
                .unwrap()
                .push((bytes.to_vec(), message.clone()));
        }
        fn on_outbound_tick(&self, bytes: &[u8]) {
            self.outbound_ticks.lock().unwrap().push(bytes.to_vec());
        }
    }

    fn no_cache_connection() -> Connection {
        // Empty flag set => no DFLAG_DIST_HDR_ATOM_CACHE => pass-through path.
        Connection::establish(DFlags::from_bits(0), 1, 2)
    }

    fn link_msg() -> DistMessage {
        DistMessage::Link {
            from: make_pid("a@h", 1, 0, 1),
            to: make_pid("b@h", 2, 0, 1),
        }
    }

    #[test]
    fn observes_outbound_frame_bytes_and_message() {
        let rec = Arc::new(Recorder::default());
        let mut conn = no_cache_connection();
        conn.set_traffic_observer(rec.clone());

        let frame = conn.send(link_msg()).expect("encode Link");

        let out = rec.outbound.lock().unwrap();
        assert_eq!(out.len(), 1, "exactly one outbound observation");
        assert_eq!(
            out[0].0, frame,
            "observed bytes equal the returned wire frame"
        );
        assert_eq!(
            out[0].1,
            link_msg(),
            "observed message equals what was sent"
        );
    }

    #[test]
    fn observes_inbound_frame_bytes_and_event() {
        // Encode a Link frame from a producer connection, then feed it to an
        // observed consumer connection and confirm the observation.
        let frame = no_cache_connection().send(link_msg()).expect("encode");

        let rec = Arc::new(Recorder::default());
        let mut conn = no_cache_connection();
        conn.set_traffic_observer(rec.clone());
        let events = conn.feed_bytes(&frame);

        assert!(matches!(msg_of(&events[0]), DistMessage::Link { .. }));
        let inbound = rec.inbound.lock().unwrap();
        assert_eq!(inbound.len(), 1, "exactly one inbound observation");
        assert_eq!(
            inbound[0].0, frame,
            "observed bytes equal the full wire frame"
        );
        assert!(
            inbound[0].1.contains("Link"),
            "observed event is the decoded Link, got {}",
            inbound[0].1
        );
    }

    #[test]
    fn observes_inbound_tick() {
        let rec = Arc::new(Recorder::default());
        let mut conn = no_cache_connection();
        conn.set_traffic_observer(rec.clone());
        // A tick frame is 4 zero bytes.
        conn.feed_bytes(&[0, 0, 0, 0]);
        let inbound = rec.inbound.lock().unwrap();
        assert_eq!(inbound.len(), 1);
        assert_eq!(inbound[0].0, vec![0, 0, 0, 0], "tick frame bytes observed");
        assert!(inbound[0].1.contains("Tick"));
    }

    #[test]
    fn no_observation_without_an_observer() {
        // The default connection has no observer (observation is opt-in),
        // and an unobserved round trip still works. This is a functional
        // witness only; it does not measure cost.
        let mut conn = no_cache_connection();
        let frame = conn.send(link_msg()).expect("encode");
        let mut consumer = no_cache_connection();
        let events = consumer.feed_bytes(&frame);
        assert!(matches!(msg_of(&events[0]), DistMessage::Link { .. }));
    }

    #[test]
    fn observes_inbound_bad_frame() {
        // A control tuple with an unknown op decodes to a BadFrame event; the
        // observer must see it (with the frame bytes) even though the same
        // frame also fails the connection. Op 5 ("was here, can be reused")
        // is a BadOp.
        let bad = make_frame(&Term::Tuple(vec![Term::SmallInteger(5)]), None);
        let rec = Arc::new(Recorder::default());
        let mut conn = no_cache_connection();
        conn.set_traffic_observer(rec.clone());
        let events = conn.feed_bytes(&bad);
        assert!(matches!(events[0], DistEvent::BadFrame { .. }));
        assert!(conn.is_failed(), "the BadOp frame must fail the connection");
        let inbound = rec.inbound.lock().unwrap();
        assert_eq!(inbound.len(), 1, "the bad frame must be observed");
        assert_eq!(inbound[0].0, bad, "observed bytes equal the full frame");
        assert!(
            inbound[0].1.contains("BadFrame"),
            "observed event is the BadFrame, got {}",
            inbound[0].1
        );
    }

    #[test]
    fn observes_outbound_tick() {
        let rec = Arc::new(Recorder::default());
        let mut conn = no_cache_connection();
        conn.set_traffic_observer(rec.clone());
        let tick = conn.send_tick();
        assert_eq!(tick, [0, 0, 0, 0]);
        let ticks = rec.outbound_ticks.lock().unwrap();
        assert_eq!(ticks.len(), 1, "the outbound tick must be observed");
        assert_eq!(ticks[0], vec![0, 0, 0, 0]);
    }

    #[test]
    fn clearing_the_observer_stops_observation() {
        let rec = Arc::new(Recorder::default());
        let mut conn = no_cache_connection();
        conn.set_traffic_observer(rec.clone());
        conn.send(link_msg()).expect("encode");
        assert_eq!(
            rec.outbound.lock().unwrap().len(),
            1,
            "the send before clearing is observed"
        );
        conn.clear_traffic_observer();
        conn.send(link_msg()).expect("encode");
        assert_eq!(
            rec.outbound.lock().unwrap().len(),
            1,
            "the send after clearing is not observed"
        );
    }

    /// A panicking observer leaves the codec state settled: the unwind
    /// propagates to the caller (the documented panic policy), but the
    /// connection it tears through is already in its terminal failed state.
    ///
    /// Fail-when-reverted: the observer ran before `enter_failed_state`, so a
    /// panic mid-callback left the connection reporting healthy.
    #[test]
    fn a_panicking_observer_leaves_the_failed_state_settled() {
        struct PanicsOnBadFrame;
        impl TrafficObserver for PanicsOnBadFrame {
            fn on_inbound(&self, _bytes: &[u8], event: &DistEvent) {
                if matches!(event, DistEvent::BadFrame { .. }) {
                    panic!("observer panic on bad frame");
                }
            }

            fn on_outbound(&self, _bytes: &[u8], _message: &DistMessage) {}
        }

        let bad = make_frame(&Term::Tuple(vec![Term::SmallInteger(5)]), None);
        let mut conn = no_cache_connection();
        conn.set_traffic_observer(Arc::new(PanicsOnBadFrame));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            conn.feed_bytes(&bad);
        }));
        assert!(
            result.is_err(),
            "the observer panic propagates to the caller"
        );
        assert!(
            conn.is_failed(),
            "the connection must already be failed when the unwind reaches the caller"
        );
        // Feed is inert on a failed connection.
        assert!(conn.feed_bytes(&bad).is_empty());
    }
}

// ---------------------------------------------------------------------------
// Fragment frame tests (DFLAG_FRAGMENTS)
// ---------------------------------------------------------------------------
//
// OTP wire format (erts/emulator/beam/external.h):
//   DIST_FRAG_HEADER ('E', 69): VERSION_MAGIC + 'E' + seq_id(8BE) + frag_id(8BE) + ...
//   DIST_FRAG_CONT   ('F', 70): VERSION_MAGIC + 'F' + seq_id(8BE) + frag_id(8BE) + ...
//
// When DFLAG_FRAGMENTS is NOT negotiated (make_connection_without_fragments),
// arriving fragment frames emit DistEvent::FragmentFrame (non-fatal skip).
// When DFLAG_FRAGMENTS IS negotiated (make_connection_via_handshake), fragment
// frames go through the reassembly path.

#[test]
fn frag_header_with_version_magic_emits_fragment_frame() {
    // OTP's canonical DIST_FRAG_HEADER frame shape, received on a connection
    // that did NOT negotiate DFLAG_FRAGMENTS. Must emit FragmentFrame
    // (skip gracefully) rather than failing.
    //
    // body = [VERSION_MAGIC(131), 'E'(69), seq_id(8 bytes BE), frag_id(8 bytes BE), ...]
    // erts/emulator/beam/external.c:465-479 (erts_encode_ext_dist_header_fragment)
    let mut body = Vec::new();
    body.push(131u8); // VERSION_MAGIC
    body.push(b'E'); // DIST_FRAG_HEADER tag
    body.extend_from_slice(&42u64.to_be_bytes()); // seq_id = 42
    body.extend_from_slice(&3u64.to_be_bytes()); // frag_id = 3 (3 fragments total)
    // Stub payload bytes (not parsed -- we just skip the frame).
    body.extend_from_slice(&[0u8; 4]);
    let frame = dist_frame(&body);

    let mut conn = make_connection_without_fragments();
    let events = conn.feed_bytes(&frame);

    // Must emit exactly one FragmentFrame event and NOT fail the connection.
    assert_eq!(events.len(), 1, "expected exactly one event");
    match &events[0] {
        DistEvent::FragmentFrame {
            seq_id,
            frag_id,
            is_header,
        } => {
            assert_eq!(*seq_id, 42, "seq_id");
            assert_eq!(*frag_id, 3, "frag_id");
            assert!(*is_header, "DIST_FRAG_HEADER should set is_header=true");
        }
        other => panic!("expected FragmentFrame, got {other:?}"),
    }
    assert!(
        !conn.is_failed(),
        "connection must stay alive after a fragment frame"
    );
}

#[test]
fn frag_cont_with_version_magic_emits_fragment_frame() {
    // OTP's canonical DIST_FRAG_CONT frame shape, received on a connection
    // that did NOT negotiate DFLAG_FRAGMENTS. Must emit FragmentFrame
    // (skip gracefully) rather than failing.
    //
    // body = [VERSION_MAGIC(131), 'F'(70), seq_id(8 bytes BE), frag_id(8 bytes BE), ...]
    let mut body = Vec::new();
    body.push(131u8); // VERSION_MAGIC
    body.push(b'F'); // DIST_FRAG_CONT tag
    body.extend_from_slice(&42u64.to_be_bytes()); // seq_id = 42
    body.extend_from_slice(&2u64.to_be_bytes()); // frag_id = 2 (middle fragment)
    body.extend_from_slice(&[0u8; 4]); // stub remainder
    let frame = dist_frame(&body);

    let mut conn = make_connection_without_fragments();
    let events = conn.feed_bytes(&frame);

    assert_eq!(events.len(), 1);
    match &events[0] {
        DistEvent::FragmentFrame {
            seq_id,
            frag_id,
            is_header,
        } => {
            assert_eq!(*seq_id, 42);
            assert_eq!(*frag_id, 2);
            assert!(!is_header, "DIST_FRAG_CONT should set is_header=false");
        }
        other => panic!("expected FragmentFrame, got {other:?}"),
    }
    assert!(!conn.is_failed(), "connection must stay alive");
}

#[test]
fn frag_frame_followed_by_normal_frame_both_decoded() {
    // A FRAG_HEADER frame (not the last fragment) followed by a LINK message.
    // The connection did not negotiate fragments, so the FRAG_HEADER is not
    // buffered for reassembly: it surfaces as a `FragmentFrame` (skip)
    // event, and the LINK after it is decoded normally.
    //
    // OTP canonical shape: [VERSION_MAGIC(131), 'E', seq_id(8), frag_id(8), ...]
    let mut frag_body = Vec::new();
    frag_body.push(131u8); // VERSION_MAGIC
    frag_body.push(b'E'); // DIST_FRAG_HEADER
    frag_body.extend_from_slice(&99u64.to_be_bytes()); // seq_id
    frag_body.extend_from_slice(&2u64.to_be_bytes()); // frag_id = 2 (NOT last)
    frag_body.extend_from_slice(&[0u8; 4]); // stub remainder
    let frag_frame = dist_frame(&frag_body);

    // A valid LINK message as a pass-through frame.
    let pid_a = make_pid("a@host", 1, 0, 1);
    let pid_b = make_pid("b@host", 2, 0, 1);
    let link_ctrl = Term::Tuple(vec![
        Term::SmallInteger(1), // DOP_LINK = 1
        Term::Pid(pid_a),
        Term::Pid(pid_b),
    ]);
    let mut link_body = Vec::new();
    link_body.push(b'p');
    link_body.extend_from_slice(&encode_with_prefix(&link_ctrl));
    let link_frame = dist_frame(&link_body);

    let mut combined = frag_frame;
    combined.extend_from_slice(&link_frame);

    // Use a non-fragments connection so FRAG_HEADER emits FragmentFrame (skip).
    let mut conn = make_connection_without_fragments();
    let events = conn.feed_bytes(&combined);

    // Expect [FragmentFrame, Message(Link)].
    assert_eq!(events.len(), 2, "expected two events");
    assert!(
        matches!(events[0], DistEvent::FragmentFrame { .. }),
        "first event should be FragmentFrame"
    );
    assert!(
        matches!(events[1], DistEvent::Message(_)),
        "second event should be Message"
    );
    assert!(!conn.is_failed(), "connection must stay alive");
}

// ---------------------------------------------------------------------------
// Send-side fragmentation and receive-side reassembly (DFLAG_FRAGMENTS, v0.2)
// ---------------------------------------------------------------------------

#[test]
fn small_message_not_fragmented() {
    // A message below FRAGMENT_SIZE must NOT be split into fragments.
    // The output must be a single frame whose body starts with 131 + 'D'
    // (the atom-cache header tag), not 131 + 'E' (FRAG_HEADER).
    let mut conn = make_connection_via_handshake();
    let frame = conn
        .send(DistMessage::Link {
            from: make_pid("sender@host", 1, 0, 1),
            to: make_pid("receiver@host", 2, 0, 1),
        })
        .expect("send succeeds for small message");

    // A single frame: 4-byte length prefix + body.
    assert!(frame.len() > 4, "frame must contain a body");
    // The body starts with VERSION_MAGIC (131) + 'D' (68) on the atom-cache path.
    assert_eq!(frame[4], 131u8, "body[0] must be VERSION_MAGIC");
    assert_eq!(
        frame[5], b'D',
        "body[1] must be DIST_HEADER 'D' not FRAG_HEADER 'E'"
    );
}

#[test]
fn large_message_fragmented_into_correct_frame_count() {
    // A SEND_SENDER message with a payload large enough to exceed FRAGMENT_SIZE
    // must be split into multiple fragment frames.
    use erly_dist::FRAGMENT_SIZE;

    let from = make_pid("sender@host", 1, 0, 1);
    let to = make_pid("receiver@host", 2, 0, 1);
    let big_bin = Term::Binary(vec![0u8; 3 * FRAGMENT_SIZE]);
    let msg = DistMessage::SendSender {
        from,
        to,
        message: big_bin,
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let bytes = conn.send(msg).expect("send succeeds");

    // Parse the output as a sequence of length-prefixed frames and verify each
    // against the producer contract: one FRAG_HEADER ('E') then FRAG_CONT ('F')
    // frames sharing one sequence id, fragment ids counting down N..=1, and
    // every fragment but the last carrying exactly FRAGMENT_SIZE payload bytes.
    const FRAG_HDR_OVERHEAD: usize = 18; // magic + tag + seq_id(8) + frag_id(8)
    let frames = split_frames(&bytes);
    // The binary alone is 3 * FRAGMENT_SIZE bytes; the atom-cache header,
    // control tuple, and term tags push the payload into a fourth chunk.
    assert_eq!(frames.len(), 4, "expected exactly four fragments");
    let n = frames.len() as u64;
    let mut seq_ids = Vec::new();
    for (idx, frame) in frames.iter().enumerate() {
        let body = &frame[4..];
        assert!(
            body.len() > FRAG_HDR_OVERHEAD,
            "fragment {idx} must carry payload after its header"
        );
        assert_eq!(
            body[0], 131u8,
            "fragment {idx} body[0] must be VERSION_MAGIC"
        );
        let expected_tag = if idx == 0 { b'E' } else { b'F' };
        assert_eq!(body[1], expected_tag, "fragment {idx} tag");
        seq_ids.push(u64::from_be_bytes(body[2..10].try_into().unwrap()));
        let frag_id = u64::from_be_bytes(body[10..18].try_into().unwrap());
        assert_eq!(frag_id, n - idx as u64, "fragment {idx} frag_id");
        let chunk = body.len() - FRAG_HDR_OVERHEAD;
        if idx + 1 < frames.len() {
            assert_eq!(chunk, FRAGMENT_SIZE, "fragment {idx} payload size");
        } else {
            assert!(
                (1..=FRAGMENT_SIZE).contains(&chunk),
                "last fragment payload size {chunk}"
            );
        }
    }
    assert!(
        seq_ids.iter().all(|&id| id == seq_ids[0]),
        "all fragments share one sequence id: {seq_ids:?}"
    );
}

#[test]
fn fragment_send_and_receive_round_trip() {
    // Encode a large SEND_SENDER message on one connection (initiator side),
    // then feed the resulting bytes through a second connection (acceptor side).
    // The reassembled message must match the original.
    use erly_dist::FRAGMENT_SIZE;

    let from = make_pid("sender@host", 1, 0, 1);
    let to = make_pid("receiver@host", 2, 0, 1);
    let payload_size = FRAGMENT_SIZE + 1000;
    let big_bin = Term::Binary(vec![0xABu8; payload_size]);
    let msg = DistMessage::SendSender {
        from: from.clone(),
        to: to.clone(),
        message: big_bin.clone(),
        trace_token: None,
    };

    let mut send_conn = make_connection_via_handshake();
    let fragmented_bytes = send_conn.send(msg).expect("send large message succeeds");

    let mut recv_conn = make_connection_via_handshake();
    let events = recv_conn.feed_bytes(&fragmented_bytes);

    assert_eq!(
        events.len(),
        1,
        "expected exactly one reassembled message event, got: {events:?}"
    );
    match &events[0] {
        DistEvent::Message(m) => match m.as_ref() {
            DistMessage::SendSender {
                from: msg_from,
                to: msg_to,
                message: msg_payload,
                trace_token: None,
            } => {
                assert_eq!(msg_from, &from, "from pid must match");
                assert_eq!(msg_to, &to, "to pid must match");
                assert_eq!(msg_payload, &big_bin, "payload must match");
            }
            other => panic!("expected SendSender, got {other:?}"),
        },
        other => panic!("expected Message event, got {other:?}"),
    }
    assert!(
        !recv_conn.is_failed(),
        "receiver must not fail after fragment reassembly"
    );
}

#[test]
fn multiple_fragmented_messages_in_sequence() {
    // Encode two large messages in sequence; verify both are reassembled
    // correctly and delivered in order.
    use erly_dist::FRAGMENT_SIZE;

    let from = make_pid("sender@host", 1, 0, 1);
    let to = make_pid("receiver@host", 2, 0, 1);
    let payload_a = Term::Binary(vec![0xAAu8; FRAGMENT_SIZE + 500]);
    let payload_b = Term::Binary(vec![0xBBu8; FRAGMENT_SIZE + 800]);

    let msg_a = DistMessage::SendSender {
        from: from.clone(),
        to: to.clone(),
        message: payload_a,
        trace_token: None,
    };
    let msg_b = DistMessage::SendSender {
        from: from.clone(),
        to: to.clone(),
        message: payload_b,
        trace_token: None,
    };

    let mut send_conn = make_connection_via_handshake();
    let mut all_bytes = send_conn.send(msg_a.clone()).expect("send msg_a");
    all_bytes.extend_from_slice(&send_conn.send(msg_b.clone()).expect("send msg_b"));

    let mut recv_conn = make_connection_via_handshake();
    let events = recv_conn.feed_bytes(&all_bytes);

    assert_eq!(
        events.len(),
        2,
        "expected 2 message events, got: {events:?}"
    );
    for (i, (evt, expected)) in events.iter().zip([&msg_a, &msg_b]).enumerate() {
        match evt {
            // Every field (sender, receiver, payload, absent token) must
            // survive reassembly, in send order.
            DistEvent::Message(m) => assert_eq!(m.as_ref(), expected, "message {i}"),
            other => panic!("event {i} expected Message, got {other:?}"),
        }
    }
    assert!(!recv_conn.is_failed());
}

#[test]
fn fragment_reassembly_with_interleaved_small_message() {
    // Send first fragment of a large message, then a small message, then the
    // continuation. The small message is delivered immediately; the large
    // message completes on the final fragment.
    use erly_dist::FRAGMENT_SIZE;

    let from = make_pid("sender@host", 1, 0, 1);
    let to = make_pid("receiver@host", 2, 0, 1);
    let payload_large = Term::Binary(vec![0xCCu8; FRAGMENT_SIZE + 500]);
    let msg_large = DistMessage::SendSender {
        from: from.clone(),
        to: to.clone(),
        message: payload_large.clone(),
        trace_token: None,
    };

    let mut send_conn = make_connection_via_handshake();
    let large_bytes = send_conn.send(msg_large).expect("send large");

    // Split large_bytes into FRAG_HEADER frame and FRAG_CONT frame(s).
    let len_0 = u32::from_be_bytes([
        large_bytes[0],
        large_bytes[1],
        large_bytes[2],
        large_bytes[3],
    ]) as usize;
    let frag_header_frame = large_bytes[..4 + len_0].to_vec();
    let frag_cont_frame = large_bytes[4 + len_0..].to_vec();

    // Encode a small LINK message.
    let small_link = DistMessage::Link {
        from: from.clone(),
        to: to.clone(),
    };
    let small_bytes = send_conn.send(small_link).expect("send small");

    // Feed: FRAG_HEADER (incomplete sequence), small LINK, then FRAG_CONT.
    let mut recv_conn = make_connection_via_handshake();

    let events_1 = recv_conn.feed_bytes(&frag_header_frame);
    // FRAG_HEADER is not the last fragment: buffered, no event emitted.
    assert!(
        events_1.is_empty(),
        "FRAG_HEADER alone must not produce an event, got: {events_1:?}"
    );

    let events_2 = recv_conn.feed_bytes(&small_bytes);
    // Small message is independent and must be delivered immediately.
    assert_eq!(
        events_2.len(),
        1,
        "small message must be delivered, got: {events_2:?}"
    );
    assert!(matches!(events_2[0], DistEvent::Message(_)));

    let events_3 = recv_conn.feed_bytes(&frag_cont_frame);
    // Final fragment: reassembly completes, large message delivered.
    assert_eq!(
        events_3.len(),
        1,
        "FRAG_CONT must deliver the large message, got: {events_3:?}"
    );
    match &events_3[0] {
        DistEvent::Message(m) => match m.as_ref() {
            DistMessage::SendSender { message, .. } => {
                assert_eq!(message, &payload_large, "large message payload must match");
            }
            other => panic!("expected SendSender, got {other:?}"),
        },
        other => panic!("expected Message, got {other:?}"),
    }
    assert!(!recv_conn.is_failed());
}

// ---------------------------------------------------------------------------
// Fragment ordering enforcement (DFLAG_FRAGMENTS)
//
// OTP delivers fragments in strict descending `frag_id` order: the
// DIST_FRAG_HEADER carries `frag_id == N` (total fragment count) and each
// DIST_FRAG_CONT must carry exactly the next value down (N-1, N-2, ... 1).
// `erts/emulator/beam/dist.c:2118` sets `seq->cnt = frag_id`; line 2156's
// `seq->cnt != ede.data->frag_id` check routes any mismatch to `data_error`
// -> `erts_kill_dist_connection` (dist.c:3160-3162). An orphan continuation
// (no prior header, dist.c:2148) and a duplicate header for an in-flight
// sequence (`dist_seq_rbt_lookup_insert` non-NULL, dist.c:2122) are fatal the
// same way. erly mirrors this: each violation is a fatal `BadFraming` event
// plus a failed connection.
// ---------------------------------------------------------------------------

/// Build a raw fragment frame body for the negotiated reassembly path.
///
/// Layout (after the 4-byte length prefix the caller adds via `dist_frame`):
///   VERSION_MAGIC(131) + tag('E'|'F') + seq_id(8 BE) + frag_id(8 BE) + payload
fn frag_frame(tag: u8, seq_id: u64, frag_id: u64, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(131u8); // VERSION_MAGIC
    body.push(tag);
    body.extend_from_slice(&seq_id.to_be_bytes());
    body.extend_from_slice(&frag_id.to_be_bytes());
    body.extend_from_slice(payload);
    dist_frame(&body)
}

/// Split a `send()`-produced fragmented byte stream into its individual
/// length-prefixed frames, so a test can feed them out of order.
fn split_frames(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut pos = 0;
    while pos + 4 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let end = pos + 4 + len;
        assert!(
            end <= bytes.len(),
            "frame at offset {pos} declares {len} body bytes but only {} remain",
            bytes.len() - pos - 4
        );
        frames.push(bytes[pos..end].to_vec());
        pos = end;
    }
    assert_eq!(
        pos,
        bytes.len(),
        "frames must exactly consume the byte stream"
    );
    frames
}

#[test]
fn fragment_out_of_order_continuation_is_fatal() {
    use erly_dist::DistError;

    // FRAG_HEADER announces N == 3 (so the next expected frag_id is 2), then a
    // FRAG_CONT arrives with frag_id == 1, skipping fragment 2. OTP's
    // `seq->cnt != frag_id` check (dist.c:2156) fails -> fatal data error.
    let header = frag_frame(b'E', 7, 3, &[0u8; 4]);
    let out_of_order_cont = frag_frame(b'F', 7, 1, &[0u8; 4]);

    let mut conn = make_connection_via_handshake();
    let events_h = conn.feed_bytes(&header);
    assert!(
        events_h.is_empty(),
        "FRAG_HEADER(N=3) alone buffers silently, got: {events_h:?}"
    );

    let events_c = conn.feed_bytes(&out_of_order_cont);
    assert_eq!(
        events_c.len(),
        1,
        "expected one BadFrame, got: {events_c:?}"
    );
    match &events_c[0] {
        DistEvent::BadFrame {
            source: DistError::BadFraming { reason },
        } => {
            assert!(
                reason.contains("out of order"),
                "reason should name the ordering violation, got: {reason:?}"
            );
        }
        other => panic!("expected BadFrame(BadFraming), got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "out-of-order fragment must fail the connection"
    );
}

#[test]
fn fragment_duplicate_continuation_is_fatal() {
    use erly_dist::DistError;

    // FRAG_HEADER N == 3 (expect 2 next), FRAG_CONT 2 accepted (expect 1 next),
    // then FRAG_CONT 2 again. The duplicate's frag_id (2) no longer matches the
    // expected counter (1) -> fatal, same `seq->cnt != frag_id` path.
    let header = frag_frame(b'E', 9, 3, &[0u8; 4]);
    let cont_2 = frag_frame(b'F', 9, 2, &[0u8; 4]);
    let dup_cont_2 = frag_frame(b'F', 9, 2, &[0u8; 4]);

    let mut conn = make_connection_via_handshake();
    assert!(conn.feed_bytes(&header).is_empty(), "header buffers");
    assert!(
        conn.feed_bytes(&cont_2).is_empty(),
        "first cont(2) buffers, sequence still incomplete"
    );

    let events = conn.feed_bytes(&dup_cont_2);
    assert_eq!(events.len(), 1, "expected one BadFrame, got: {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadFraming { reason },
        } => assert!(
            reason.contains("out of order"),
            "a duplicate is just a mismatched counter, got: {reason:?}"
        ),
        other => panic!("expected BadFrame(BadFraming), got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "duplicate fragment must fail the connection"
    );
}

#[test]
fn orphan_fragment_continuation_is_fatal() {
    use erly_dist::DistError;

    // A FRAG_CONT arrives with no prior FRAG_HEADER for its seq_id. OTP's
    // `dist_seq_rbt_lookup` returns NULL -> data_error (dist.c:2148-2149).
    // erly must not silently drop it as "incomplete message"; it is fatal.
    let orphan = frag_frame(b'F', 1234, 2, &[0u8; 4]);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&orphan);

    assert_eq!(events.len(), 1, "expected one BadFrame, got: {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadFraming { reason },
        } => assert!(
            reason.contains("no prior DIST_FRAG_HEADER"),
            "reason should name the orphan continuation, got: {reason:?}"
        ),
        other => panic!("expected BadFrame(BadFraming), got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "orphan continuation must fail the connection"
    );
}

#[test]
fn duplicate_fragment_header_for_inflight_sequence_is_fatal() {
    use erly_dist::DistError;

    // FRAG_HEADER N == 3 starts a sequence; a second FRAG_HEADER for the same
    // seq_id arrives while the first is still reassembling. OTP's
    // `dist_seq_rbt_lookup_insert` returns the existing node (non-NULL) ->
    // data_error (dist.c:2122). erly surfaces a fatal BadFraming.
    let header_1 = frag_frame(b'E', 55, 3, &[0u8; 4]);
    let header_2 = frag_frame(b'E', 55, 3, &[0u8; 4]);

    let mut conn = make_connection_via_handshake();
    assert!(
        conn.feed_bytes(&header_1).is_empty(),
        "first header buffers"
    );

    let events = conn.feed_bytes(&header_2);
    assert_eq!(events.len(), 1, "expected one BadFrame, got: {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadFraming { reason },
        } => assert!(
            reason.contains("duplicate DIST_FRAG_HEADER"),
            "reason should name the duplicate header, got: {reason:?}"
        ),
        other => panic!("expected BadFrame(BadFraming), got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "duplicate in-flight header must fail the connection"
    );
}

#[test]
fn fragments_in_correct_descending_order_reassemble() {
    // Positive control for the ordering enforcement: a real multi-fragment
    // message split into its individual frames and fed strictly in the wire's
    // descending `frag_id` order (header N, then CONT N-1, ... CONT 1) must
    // reassemble cleanly with no failure.
    use erly_dist::FRAGMENT_SIZE;

    let from = make_pid("sender@host", 1, 0, 1);
    let to = make_pid("receiver@host", 2, 0, 1);
    let payload = Term::Binary(vec![0x5Au8; 2 * FRAGMENT_SIZE + 100]);
    let msg = DistMessage::SendSender {
        from: from.clone(),
        to: to.clone(),
        message: payload.clone(),
        trace_token: None,
    };

    let mut send_conn = make_connection_via_handshake();
    let bytes = send_conn.send(msg).expect("send large message");
    let frames = split_frames(&bytes);
    assert!(
        frames.len() >= 3,
        "2*FRAGMENT_SIZE+ payload must produce >= 3 fragments, got {}",
        frames.len()
    );
    // The wire order under test: frag_id (body bytes 10..18) counts down
    // N, N-1, ..., 1 across the frames as produced.
    let frag_ids: Vec<u64> = frames
        .iter()
        .map(|frame| u64::from_be_bytes(frame[4 + 10..4 + 18].try_into().unwrap()))
        .collect();
    let expected_ids: Vec<u64> = (1..=frames.len() as u64).rev().collect();
    assert_eq!(frag_ids, expected_ids, "fragment ids in wire order");

    let mut recv_conn = make_connection_via_handshake();
    // Feed every fragment but the last: each is buffered, no event, no failure.
    for frame in &frames[..frames.len() - 1] {
        let evts = recv_conn.feed_bytes(frame);
        assert!(
            evts.is_empty(),
            "non-final fragment must buffer silently, got: {evts:?}"
        );
        assert!(!recv_conn.is_failed(), "no failure mid-sequence");
    }
    // The final fragment (frag_id == 1) completes the message.
    let final_events = recv_conn.feed_bytes(&frames[frames.len() - 1]);
    assert_eq!(
        final_events.len(),
        1,
        "final fragment must deliver the message, got: {final_events:?}"
    );
    match &final_events[0] {
        DistEvent::Message(m) => match m.as_ref() {
            DistMessage::SendSender { message, .. } => {
                assert_eq!(message, &payload, "reassembled payload must match");
            }
            other => panic!("expected SendSender, got {other:?}"),
        },
        other => panic!("expected Message, got {other:?}"),
    }
    assert!(!recv_conn.is_failed(), "in-order reassembly must not fail");
}

// ---------------------------------------------------------------------------
// OTP fragmented-message wire-format conformance (BEAM-compat, ADR 0008)
//
// These pin the exact START / continuation frame layout against C BEAM's
// fragmented distribution header (erl_ext_dist.md §"Distribution Header for
// fragmented messages"; external.c:448-461 erts_encode_ext_dist_header_setup).
//
// The defect these guard against: encode_fragmented used to prepend
// [131, 'E', seq(8), frag(8)] to a body that encode_dist_header had ALREADY
// prefixed with [131, 'D', N, ...], producing `131 'E' seq frag | 131 'D' N`
// on the wire -- a spurious nested 131 'D'. C BEAM reads the 18-byte frag
// header, expects NumberOfAtomCacheRefs, hits the stray 131, and kills the
// channel ("got a corrupted distribution header"). erly's own decoder was
// symmetrically wrong (it required/skipped the 131 'D'), so erly<->erly frag
// round-trips passed while erly<->C-BEAM was broken both directions -- a
// silent BEAM divergence. The round-trip tests above could not catch it;
// only an absolute wire-byte assertion does.
//
// Mirrors the dreamvm-side regression test
// dreamvm-cluster/tests/dist_fragmentation_wire_format.rs
// (first_fragment_matches_otp_wire_format / continuation_fragments_are_bare_frag_cont).
// ---------------------------------------------------------------------------

/// The START fragment frame must be exactly
/// `[131, 'E'(69), SequenceId(8), FragmentId(8), NumberOfAtomCacheRefs, ...]`
/// with NO `131, 'D'` after the 18-byte frag header.
///
/// OTP: erl_ext_dist.md §Fragments START table
/// `| 131 | 69 | SequenceId(8) | FragmentId(8) | NumberOfAtomCacheRefs | ...`;
/// external.c:448-456 puts NumberOfAtomCacheRefs directly after the FragmentId,
/// with DIST_FRAG_HEADER('E') *replacing* DIST_HEADER('D') (external.c:456 vs
/// :458, mutually exclusive).
#[test]
fn first_fragment_matches_otp_wire_format() {
    use erly_dist::FRAGMENT_SIZE;

    const VERSION_MAGIC: u8 = 131;
    const DIST_HEADER: u8 = b'D'; // 68
    const DIST_FRAG_HEADER: u8 = b'E'; // 69
    // dist.h:211 ERTS_DIST_FRAGMENT_HEADER_SIZE (1 + 1 + 8 + 8).
    const FRAG_HDR_OVERHEAD: usize = 18;

    let from = make_pid("sender@host", 1, 0, 1);
    let to = make_pid("receiver@host", 2, 0, 1);
    let payload = Term::Binary(vec![0x5au8; FRAGMENT_SIZE + 4096]);
    let msg = DistMessage::SendSender {
        from,
        to,
        message: payload,
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    assert!(
        conn.negotiated_flags().contains(DFlag::Fragments),
        "precondition: Fragments must be negotiated"
    );
    let wire = conn.send(msg).expect("encode large message");

    // First length-prefixed frame.
    assert!(wire.len() > 4, "wire output too short");
    let len = u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize;
    assert!(wire.len() >= 4 + len, "first frame truncated");
    let body = &wire[4..4 + len];

    assert_eq!(
        body[0], VERSION_MAGIC,
        "frame[0] must be VERSION_MAGIC(131)"
    );
    assert_eq!(
        body[1], DIST_FRAG_HEADER,
        "frame[1] must be DIST_FRAG_HEADER('E'=69)"
    );

    // The byte immediately after the 18-byte frag header is
    // NumberOfAtomCacheRefs (external.c:448-449), NOT a second VERSION_MAGIC.
    let after_hdr = &body[FRAG_HDR_OVERHEAD..];
    assert_ne!(
        after_hdr[0], VERSION_MAGIC,
        "spurious VERSION_MAGIC(131) after FRAG_HEADER -- the [131,'D'] dist-header \
         prefix was nested inside the fragment instead of being replaced by the \
         FRAG_HEADER tag. C BEAM rejects this as a corrupted distribution header."
    );
    assert_ne!(
        after_hdr[1], DIST_HEADER,
        "DIST_HEADER('D') nested inside the FRAG_HEADER fragment body"
    );

    // Parse the atom-cache header that follows (erl_ext_dist.md "Normal
    // Distribution Header": NumberOfAtomCacheRefs, N/2+1 flag bytes with one
    // half byte per reference plus the LongAtoms half byte, then the
    // references). On a fresh connection the SendSender control tuple's only
    // atoms are the two pid node names, each taught as a new cache entry.
    let n = usize::from(after_hdr[0]);
    assert_eq!(n, 2, "NumberOfAtomCacheRefs: the two pid node names");
    let flags = &after_hdr[1..1 + n / 2 + 1];
    let half = |i: usize| {
        if i.is_multiple_of(2) {
            flags[i / 2] & 0x0F
        } else {
            flags[i / 2] >> 4
        }
    };
    let long_atoms = half(n) & 0x1 != 0;
    let mut pos = 1 + flags.len();
    let mut taught = Vec::new();
    for i in 0..n {
        assert_ne!(half(i) & 0x8, 0, "reference {i} must be a new cache entry");
        pos += 1; // InternalSegmentIndex
        let len = if long_atoms {
            let len = u16::from_be_bytes([after_hdr[pos], after_hdr[pos + 1]]);
            pos += 2;
            usize::from(len)
        } else {
            pos += 1;
            usize::from(after_hdr[pos - 1])
        };
        taught.push(String::from_utf8(after_hdr[pos..pos + len].to_vec()).expect("UTF-8 atom"));
        pos += len;
    }
    taught.sort();
    assert_eq!(taught, ["receiver@host", "sender@host"], "taught atoms");
}

/// The first fragment must be a FRAG_HEADER('E'); every subsequent fragment
/// must be a bare FRAG_CONT('F') (`[131, 'F', seq(8), frag(8)]` + raw payload,
/// no atom-cache section).
///
/// OTP: erl_ext_dist.md §Fragments continuation table `| 131 | 70 |
/// SequenceId(8) | FragmentId(8) |`; external.c:465-479
/// erts_encode_ext_dist_header_fragment.
#[test]
fn continuation_fragments_are_bare_frag_cont() {
    use erly_dist::FRAGMENT_SIZE;

    const VERSION_MAGIC: u8 = 131;
    const DIST_FRAG_HEADER: u8 = b'E'; // 69
    const DIST_FRAG_CONT: u8 = b'F'; // 70

    let from = make_pid("sender@host", 1, 0, 1);
    let to = make_pid("receiver@host", 2, 0, 1);
    // 2*FRAGMENT_SIZE+ payload guarantees >= 3 fragments (1 header, >= 2 cont).
    let payload = Term::Binary(vec![0x5au8; 2 * FRAGMENT_SIZE + 100]);
    let msg = DistMessage::SendSender {
        from,
        to,
        message: payload,
        trace_token: None,
    };

    let mut conn = make_connection_via_handshake();
    let wire = conn.send(msg).expect("encode large message");

    let frames = split_frames(&wire);
    assert!(
        frames.len() >= 3,
        "2*FRAGMENT_SIZE+ payload must split into >= 3 fragments, got {}",
        frames.len()
    );
    let n = frames.len() as u64;
    let header_seq = u64::from_be_bytes(frames[0][4 + 2..4 + 10].try_into().unwrap());
    for (i, frame) in frames.iter().enumerate() {
        let body = &frame[4..];
        assert_eq!(body[0], VERSION_MAGIC, "fragment {i} starts with 131");
        let expected_tag = if i == 0 {
            DIST_FRAG_HEADER
        } else {
            DIST_FRAG_CONT
        };
        assert_eq!(body[1], expected_tag, "fragment {i} tag");
        let seq = u64::from_be_bytes(body[2..10].try_into().unwrap());
        let frag_id = u64::from_be_bytes(body[10..18].try_into().unwrap());
        assert_eq!(seq, header_seq, "fragment {i} SequenceId");
        assert_eq!(frag_id, n - i as u64, "fragment {i} FragmentId");
        if i > 0 {
            // A bare continuation: raw payload bytes follow the 18-byte
            // header directly. This message's tail is all 0x5a binary bytes,
            // so any atom-cache section or nested header would show here.
            let payload = &body[18..];
            assert!(!payload.is_empty(), "fragment {i} carries payload");
            if i + 1 < frames.len() {
                assert_eq!(payload.len(), FRAGMENT_SIZE, "fragment {i} payload size");
            }
            assert!(
                payload.iter().all(|&b| b == 0x5a),
                "fragment {i} payload must be raw binary bytes"
            );
        }
    }
}

/// Full encode -> decode identity for a >64 KiB term over the corrected
/// fragmented wire format: the fixed encoder's output reassembles back to the
/// original message (now that both sides agree on the OTP layout with no nested
/// `131 'D'`). Complements the absolute wire-byte assertions above with the
/// behavioural round-trip on a payload comfortably past the 64 KiB threshold.
#[test]
fn fragment_round_trip_identity_over_64kib() {
    use erly_dist::FRAGMENT_SIZE;

    let from = make_pid("sender@host", 1, 0, 1);
    let to = make_pid("receiver@host", 2, 0, 1);
    // Past 64 KiB, the exact regime that drops a real C BEAM connection
    // (perf-dist-throughput.sh bisected the boundary at >= 65536).
    let big_bin = Term::Binary(vec![0xC7u8; 4 * FRAGMENT_SIZE + 123]);
    let msg = DistMessage::SendSender {
        from: from.clone(),
        to: to.clone(),
        message: big_bin.clone(),
        trace_token: None,
    };

    let mut send_conn = make_connection_via_handshake();
    let wire = send_conn.send(msg).expect("encode >64KiB message");

    let mut recv_conn = make_connection_via_handshake();
    let events = recv_conn.feed_bytes(&wire);

    assert_eq!(
        events.len(),
        1,
        "expected one reassembled event: {events:?}"
    );
    match &events[0] {
        DistEvent::Message(m) => match m.as_ref() {
            DistMessage::SendSender {
                from: mf,
                to: mt,
                message: mp,
                trace_token: None,
            } => {
                assert_eq!(mf, &from);
                assert_eq!(mt, &to);
                assert_eq!(mp, &big_bin, "payload must round-trip byte-for-byte");
            }
            other => panic!("expected SendSender, got {other:?}"),
        },
        other => panic!("expected Message, got {other:?}"),
    }
    assert!(
        !recv_conn.is_failed(),
        "round-trip must not fail the channel"
    );
}

// ---------------------------------------------------------------------------
// Tests: fragment admission bounds and custody retirement
//
// The reassembler owns retained memory for every in-flight fragment
// sequence. These tests pin the admission bounds (fragment-counter domain,
// open-sequence count, aggregate retained bytes), the per-shape payload
// extents, and the retirement of all retained storage at a fatal error.
// ---------------------------------------------------------------------------

/// Build a bare-tag fragment frame body (no VERSION_MAGIC prefix):
/// tag(1) + seq_id(8 BE) + frag_id(8 BE) + payload.
fn bare_frag_frame(tag: u8, seq_id: u64, frag_id: u64, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(tag);
    body.extend_from_slice(&seq_id.to_be_bytes());
    body.extend_from_slice(&frag_id.to_be_bytes());
    body.extend_from_slice(payload);
    dist_frame(&body)
}

/// A DIST_FRAG_HEADER whose fragment counter is zero has no successor
/// state (OTP's counter counts down N..=1) and must surface as a fatal
/// framing error, not as counter arithmetic on an out-of-domain value.
#[test]
fn fragment_header_zero_counter_is_fatal() {
    let header = frag_frame(b'E', 9, 0, &[0u8; 4]);
    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&header);

    assert_eq!(events.len(), 1, "expected one BadFrame, got: {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadFraming { reason },
        } => {
            assert!(
                reason.contains("zero"),
                "reason should name the zero counter, got: {reason:?}"
            );
        }
        other => panic!("expected BadFrame(BadFraming), got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "a zero fragment counter must fail the connection"
    );
}

/// Open fragment sequences are bounded: admitting one header past the cap
/// is a fatal framing error, not unbounded retained state.
#[test]
fn fragment_open_sequence_count_is_capped() {
    // Each minimal header buffers a single payload byte (the zero-atom
    // distribution-header count byte).
    let minimal_header = |seq: u64| frag_frame(b'E', seq, 2, &[0u8; 1]);

    let mut conn = make_connection_via_handshake();
    for seq in 0..1024u64 {
        let events = conn.feed_bytes(&minimal_header(seq));
        assert!(
            events.is_empty() && !conn.is_failed(),
            "header {seq} below the cap must buffer silently, got: {events:?}"
        );
    }

    let events = conn.feed_bytes(&minimal_header(1024));
    assert_eq!(events.len(), 1, "expected one BadFrame, got: {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::BadFraming { reason },
        } => {
            assert!(
                reason.contains("too many in-flight fragment sequences"),
                "reason should name the sequence cap, got: {reason:?}"
            );
        }
        other => panic!("expected BadFrame(BadFraming), got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "the sequence cap must fail the connection"
    );
}

/// Retained fragment bytes are bounded in aggregate across sequences:
/// admitting storage past the budget is a fatal
/// `FrameLengthExceedsCap`, independent of the per-frame cap.
#[test]
fn fragment_aggregate_bytes_are_capped() {
    // 65 headers x 1 MiB payload exceeds the 64 MiB aggregate budget while
    // every individual frame stays far below the per-frame cap.
    const PAYLOAD: usize = 1024 * 1024;
    let mut chunk = vec![0u8; PAYLOAD];
    chunk[0] = 0x00; // NumberOfAtomCacheRefs = 0
    let header = |seq: u64| frag_frame(b'E', seq, 2, &chunk);

    let mut conn = make_connection_via_handshake();
    for seq in 0..64u64 {
        let events = conn.feed_bytes(&header(seq));
        assert!(
            events.is_empty() && !conn.is_failed(),
            "header {seq} below the budget must buffer silently, got: {events:?}"
        );
    }

    let events = conn.feed_bytes(&header(64));
    assert_eq!(events.len(), 1, "expected one BadFrame, got: {events:?}");
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::FrameLengthExceedsCap { .. },
        } => {}
        other => panic!("expected FrameLengthExceedsCap, got {other:?}"),
    }
    assert!(conn.is_failed(), "the byte budget must fail the connection");
}

/// The bare-tag fragment shape (no VERSION_MAGIC) has a payload extent one
/// byte shorter than the canonical shape. A negotiated connection must
/// reassemble it using its own extent, not the canonical offset.
#[test]
fn bare_tag_fragment_frames_reassemble_with_own_extent() {
    let to = make_pid("receiver@host", 2, 0, 1);

    // Reassembled body layout on the 'D' path: control tuple bytes (no
    // version byte) followed by the payload term bytes (no version byte).
    let control = Term::Tuple(vec![
        Term::SmallInteger(2),
        Term::Atom(Atom::from_utf8(b"").expect("empty atom is valid")),
        Term::Pid(to.clone()),
    ]);
    let mut header_payload = vec![0u8]; // NumberOfAtomCacheRefs = 0
    encode_term(&control, &mut header_payload);
    let message = Term::SmallInteger(42);
    let mut cont_payload = Vec::new();
    encode_term(&message, &mut cont_payload);

    let header = bare_frag_frame(b'E', 11, 2, &header_payload);
    let cont = bare_frag_frame(b'F', 11, 1, &cont_payload);

    let mut conn = make_connection_via_handshake();
    let events = conn.feed_bytes(&[header, cont].concat());

    assert_eq!(
        events.len(),
        1,
        "expected one reassembled event: {events:?}"
    );
    match &events[0] {
        DistEvent::Message(m) => match m.as_ref() {
            DistMessage::Send {
                to: msg_to,
                message: msg,
                ..
            } => {
                assert_eq!(msg_to, &to);
                assert_eq!(msg, &message);
            }
            other => panic!("expected Send, got {other:?}"),
        },
        other => panic!("expected Message, got {other:?}"),
    }
    assert!(!conn.is_failed(), "bare-tag reassembly must not fail");
}

/// A fatal error anywhere in the stream retires every in-flight fragment
/// buffer, not just the offending sequence: nothing survives the terminal
/// transition.
#[test]
fn fatal_error_retires_all_fragment_storage() {
    // Open one sequence (header alone, frag_id 2 > 1), then feed an
    // unrelated malformed ordinary frame.
    let header = frag_frame(b'E', 21, 2, &[0u8; 8]);
    let garbage = dist_frame(&[0xFF]);

    let mut conn = make_connection_via_handshake();
    let events_h = conn.feed_bytes(&header);
    assert!(events_h.is_empty(), "header must buffer silently");

    let events_g = conn.feed_bytes(&garbage);
    assert_eq!(events_g.len(), 1, "expected one BadFrame: {events_g:?}");
    assert!(conn.is_failed());

    let debug = format!("{conn:?}");
    assert!(
        debug.contains("fragment_bufs_len: 0"),
        "all fragment storage must be retired on failure, got: {debug}"
    );
}

// ---------------------------------------------------------------------------
// Tests: under-tested DistError variants
//
// These exercise the connection-level error variants that the rest of the
// suite reaches only incidentally. Each test pins the variant identity and
// the failure side-effects (BadFrame event + Connection marked failed).
// ---------------------------------------------------------------------------

/// `UnsupportedDistributionHeader` fires when a `'D'`-tagged header advertises
/// atom-cache entries (`N > 0`) but `DFLAG_DIST_HDR_ATOM_CACHE` was not
/// negotiated, so no per-connection cache exists to interpret them
/// (`parse_dist_header_body` in `connection.rs` rejects before any header
/// content is decoded).
#[test]
fn unsupported_distribution_header_when_cache_not_negotiated() {
    use erly_dist::{DFlag, DFlags, DistError, HandshakeIdentity, HandshakeRole};

    // Build a connection without DFLAG_DIST_HDR_ATOM_CACHE on either side.
    fn make_no_cache_identity(name: &str, creation: u32, role: HandshakeRole) -> HandshakeIdentity {
        let flags = DFlags::default().clear(DFlag::DistHdrAtomCache);
        HandshakeIdentity::new(
            erly_symbols::NodeName::parse(name).expect("valid"),
            creation,
            role,
            flags,
        )
    }
    let init_id = make_no_cache_identity("a@localhost", 1, HandshakeRole::Initiator);
    let peer_name = erly_symbols::NodeName::parse("b@localhost").expect("valid");
    let cookie = "testcookie";
    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, peer_name, cookie, 2, 12345678);
    let acc_id = make_no_cache_identity("b@localhost", 2, HandshakeRole::Acceptor);
    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 87654321);
    let acc_events = acceptor.feed_bytes(&init_bytes);
    let acc_write: Vec<u8> = acc_events
        .iter()
        .filter_map(|e| {
            if let HandshakeEvent::WriteBytes(b) = e {
                Some(b.clone())
            } else {
                None
            }
        })
        .flatten()
        .collect();
    let init_events = initiator.feed_bytes(&acc_write);
    let init_write: Vec<u8> = init_events
        .iter()
        .filter_map(|e| {
            if let HandshakeEvent::WriteBytes(b) = e {
                Some(b.clone())
            } else {
                None
            }
        })
        .flatten()
        .collect();
    let acc_events2 = acceptor.feed_bytes(&init_write);
    let acc_write2: Vec<u8> = acc_events2
        .iter()
        .filter_map(|e| {
            if let HandshakeEvent::WriteBytes(b) = e {
                Some(b.clone())
            } else {
                None
            }
        })
        .flatten()
        .collect();
    let _ = initiator.feed_bytes(&acc_write2);
    let mut conn = initiator.into_connection().expect("handshake complete");

    assert!(
        conn.atom_cache_stats().is_none(),
        "test precondition: cache must be inactive"
    );

    // Feed a frame whose body is [131, 'D', N=1, ...]: a canonical
    // atom-cache header advertising one entry, on a connection that has no
    // cache. Body byte after N is filler; the decoder rejects before
    // touching the body content.
    let body: Vec<u8> = vec![131, b'D', 1, 0x88, 0x00, 0x00];
    let frame = dist_frame(&body);
    let events = conn.feed_bytes(&frame);

    assert_eq!(
        events.len(),
        1,
        "expected one BadFrame event; got {events:?}"
    );
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::UnsupportedDistributionHeader { reason },
        } => {
            assert!(
                reason.contains("DFLAG_DIST_HDR_ATOM_CACHE"),
                "reason must mention the missing flag; got {reason:?}"
            );
        }
        other => panic!("expected BadFrame(UnsupportedDistributionHeader); got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "connection must be failed after UnsupportedDistributionHeader"
    );
}

/// `FrameLengthExceedsCap` fires when an inbound frame's 4-byte length prefix
/// declares more than `MAX_FRAME_LEN` (64 MiB) bytes -- a guard against
/// runaway allocation on malformed input, enforced in `Connection::feed_bytes`
/// once the prefix is buffered: the decoder rejects the declaration without
/// waiting for the complete body. This fixture supplies only the length
/// prefix, so the body bytes are never read.
#[test]
fn frame_length_exceeds_cap_rejects_oversize_declaration() {
    use erly_dist::DistError;

    let mut conn = make_connection_via_handshake();

    // Declared length = 64 MiB + 1; one byte past the cap.
    let declared: u32 = (64 * 1024 * 1024) + 1;
    let frame = declared.to_be_bytes();

    let events = conn.feed_bytes(&frame);
    assert_eq!(
        events.len(),
        1,
        "expected one BadFrame event; got {events:?}"
    );
    match &events[0] {
        DistEvent::BadFrame {
            source: DistError::FrameLengthExceedsCap { declared: got, cap },
        } => {
            assert_eq!(*got, declared as usize, "declared length round-trips");
            assert_eq!(*cap, 64 * 1024 * 1024, "cap is MAX_FRAME_LEN");
        }
        other => panic!("expected BadFrame(FrameLengthExceedsCap); got {other:?}"),
    }
    assert!(
        conn.is_failed(),
        "connection must be failed after FrameLengthExceedsCap"
    );
}

/// `FrameTooLarge` is a correctness bound on the encoder: a body whose length
/// exceeds `u32::MAX` cannot be expressed in the 4-byte length prefix
/// (`Connection::send` raises it on both the atom-cache and pass-through
/// paths, and the fragment builder raises it on fragment counts and body
/// extents). It is unreachable from well-formed
/// Erlang terms in practice; this test only pins the variant identity and
/// `Display` text so a renaming or field-shape change is caught.
///
/// The over-cap value only exists on targets whose `usize` is wider than the
/// 4-byte prefix (64-bit); on a 32-bit `usize` every frame length is already
/// representable, so the narrower target pins the Display text with an
/// in-range value.
#[test]
fn frame_too_large_variant_shape() {
    use erly_dist::DistError;

    #[cfg(target_pointer_width = "64")]
    {
        let err = DistError::FrameTooLarge {
            len: (u32::MAX as usize) + 1,
        };
        assert!(
            err.to_string().contains("u32::MAX length-prefix capacity"),
            "Display must explain the length-prefix bound; got {err}"
        );
        match err {
            DistError::FrameTooLarge { len } => {
                assert_eq!(len, (u32::MAX as usize) + 1);
            }
            other => panic!("expected FrameTooLarge; got {other:?}"),
        }
    }

    #[cfg(not(target_pointer_width = "64"))]
    {
        let err = DistError::FrameTooLarge {
            len: u32::MAX as usize,
        };
        assert!(
            err.to_string().contains("u32::MAX length-prefix capacity"),
            "Display must explain the length-prefix bound; got {err}"
        );
    }
}
