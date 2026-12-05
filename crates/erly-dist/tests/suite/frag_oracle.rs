//! Differential oracle: DREAM's fragment reassembler against REAL OTP-29
//! `DIST_FRAG_HEADER` / `DIST_FRAG_CONT` bytes.
//!
//! The other fragmentation tests (`connection_unit.rs`) feed the connection
//! *its own* encoder's output, which proves internal round-trip consistency
//! but not OTP byte-layout fidelity. This test feeds the exact bytes an
//! OTP-29 node emitted over a single dist connection when sending a
//! `>ERTS_DIST_FRAGMENT_SIZE` (64 KiB) message to a registered name, captured
//! at the codec level (no cluster):
//!
//!   1. acceptor advertises `DFLAG_FRAGMENTS | DFLAG_DIST_HDR_ATOM_CACHE`
//!      in `send_challenge`;
//!   2. the OTP initiator sends `{erly_frag_name, FakeNode} ! {frag_payload, Bin}`
//!      where `Bin = <<0,1,2,...,255,0,1,...>>` (70000 bytes);
//!   3. OTP splits it into a `DIST_FRAG_HEADER` (`'E'`, frag_id=2) carrying the
//!      `'D'` atom-cache header + REG_SEND control + start of payload, and a
//!      `DIST_FRAG_CONT` (`'F'`, frag_id=1) carrying the payload tail.
//!
//! The capture also includes the two OTP startup `REG_SEND`s
//! (`features_request`, `init_connect`) that precede the fragmented message;
//! feeding them in order populates DREAM's inbound atom cache exactly as
//! OTP's sender-side cache was populated, so the atom-cache header inside the
//! `DIST_FRAG_HEADER` resolves against the same table state.
//!
//! Capture provenance: captured from OTP 29.0.1, the toolchain pin at
//! capture time (the current pin is in `mise.toml`), over a single TCP
//! connection with an acceptor-side handshake. The capture probe is not
//! committed. The capture is byte-stable (fixed acceptor challenge +
//! creation; the payload is a deterministic `N rem 256` ramp). Fixture:
//! `tests/fixtures/erldist/otp29_fragmented_reg_send.hex`.

use erly_dist::{
    Connection, DFlags, DistEvent, DistMessage, Handshake, HandshakeEvent, HandshakeIdentity,
    HandshakeRole,
};
use erly_etf::Term;
use erly_symbols::NodeName;

const FRAG_HEX: &str = include_str!("../fixtures/erldist/otp29_fragmented_reg_send.hex");

fn hex_decode(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(s.len().is_multiple_of(2), "hex length must be even");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

/// Build an atom-cache + fragments enabled Connection by driving a full
/// acceptor->initiator handshake pair (both sides use `DFlags::default()`,
/// which carries `DIST_HDR_ATOM_CACHE` and `FRAGMENTS`).
fn make_connection() -> Connection {
    let flags = DFlags::default();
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

    let drain = |events: &[HandshakeEvent]| -> Vec<u8> {
        let mut out = Vec::new();
        for e in events {
            if let HandshakeEvent::WriteBytes(b) = e {
                out.extend_from_slice(b);
            }
        }
        out
    };

    let a = drain(&acceptor.feed_bytes(&init_bytes));
    let i = drain(&initiator.feed_bytes(&a));
    let a2 = drain(&acceptor.feed_bytes(&i));
    let _ = initiator.feed_bytes(&a2);
    initiator.into_connection().expect("handshake complete")
}

/// Feed the captured OTP fragment stream to DREAM's reassembler and assert it
/// reconstructs the original `{frag_payload, <<0,1,2,...>>}` REG_SEND exactly.
#[test]
fn otp29_fragmented_reg_send_reassembles() {
    let stream = hex_decode(FRAG_HEX);
    let mut conn = make_connection();

    let events = conn.feed_bytes(&stream);

    // Find the fragmented application message: a REG_SEND to `erly_frag_name`
    // whose payload is `{frag_payload, <<ramp>>}`.
    let mut found = None;
    for e in &events {
        if let DistEvent::Message(m) = e
            && let DistMessage::RegSend {
                to_name, message, ..
            } = m.as_ref()
            && to_name.as_bytes() == b"erly_frag_name"
        {
            found = Some(message.clone());
        }
    }

    let msg = found.unwrap_or_else(|| {
        panic!(
            "DREAM did not reassemble the fragmented REG_SEND to erly_frag_name; \
             events: {events:?}"
        )
    });

    // Expected payload: {frag_payload, Bin} where Bin = <<(N rem 256)>> for N in 0..70000.
    let expected_bin: Vec<u8> = (0u32..70000).map(|n| (n % 256) as u8).collect();
    match &msg {
        Term::Tuple(elems) => {
            assert_eq!(elems.len(), 2, "expected a 2-tuple {{frag_payload, Bin}}");
            match &elems[0] {
                Term::Atom(a) => assert_eq!(
                    a.as_bytes(),
                    b"frag_payload",
                    "tuple tag must be frag_payload"
                ),
                other => panic!("expected atom tag, got {other:?}"),
            }
            match &elems[1] {
                Term::Binary(b) => {
                    assert_eq!(
                        b.len(),
                        expected_bin.len(),
                        "reassembled binary length mismatch"
                    );
                    assert_eq!(
                        b, &expected_bin,
                        "reassembled binary bytes diverge from the OTP-sent ramp"
                    );
                }
                other => panic!("expected binary payload, got {other:?}"),
            }
        }
        other => panic!("expected {{frag_payload, Bin}} tuple, got {other:?}"),
    }

    // The connection must remain healthy after reassembly (no BadFrame/Closed).
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DistEvent::BadFrame { .. } | DistEvent::Closed { .. })),
        "connection must stay healthy across the fragment stream; events: {events:?}"
    );
}
