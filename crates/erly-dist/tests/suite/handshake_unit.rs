//! Unit tests for the sans-io dist handshake state machine.
//!
//! Each test constructs hand-computed canonical byte vectors derived directly
//! from the OTP wire-format references and asserts the state machine produces
//! the expected event sequence and state transitions.
//!
//! Wire-format references:
//!   - `erts/doc/guides/erl_dist_protocol.md` -- canonical wire spec
//!   - `lib/kernel/src/dist_util.erl` -- OTP handshake driver
//!   - `erts/emulator/beam/dist.h` -- DFLAG_* values

use erly_dist::{
    AuthStage, CloseReason, DFlag, DFlags, DistError, Framing, Handshake, HandshakeEvent,
    HandshakeIdentity, HandshakeRole, HandshakeState, PeerInfo, send_name_peer,
};
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Default test flags: DistMonitor | DistMonitorName | NewFunTags | BigCreation |
/// Handshake23 | UnlinkId | Mandatory25Digest | ExitPayload | SendSender |
/// V4Nc | Alias | AltactSig | DistHdrAtomCache | Spawn.
/// These are the flags in `DFlags::default()`.  Note: Published is NOT included;
/// OTP's DFLAG_DIST_DEFAULT omits it (set conditionally by adjust_flags).
fn default_flags() -> DFlags {
    DFlags::default()
}

/// A local identity with the given name, creation, and role.
fn local_identity(name: &str, creation: u32, role: HandshakeRole) -> HandshakeIdentity {
    HandshakeIdentity::new(
        NodeName::parse(name).expect("valid node name"),
        creation,
        role,
        default_flags(),
    )
}

fn node(name: &str) -> NodeName {
    NodeName::parse(name).expect("valid node name")
}

/// Build a 2-byte-prefixed handshake frame from a body.
fn frame(body: &[u8]) -> Vec<u8> {
    let len = body.len() as u16;
    let mut buf = Vec::with_capacity(2 + body.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(body);
    buf
}

/// Build a `send_challenge` frame (acceptor -> initiator).
/// Wire: [len:u16][N][Flags:u64][Challenge:u32][Creation:u32][NameLen:u16][Name]
fn build_send_challenge(flags: u64, challenge: u32, creation: u32, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut body = Vec::new();
    body.push(b'N');
    body.extend_from_slice(&flags.to_be_bytes());
    body.extend_from_slice(&challenge.to_be_bytes());
    body.extend_from_slice(&creation.to_be_bytes());
    body.extend_from_slice(&name_len.to_be_bytes());
    body.extend_from_slice(name_bytes);
    frame(&body)
}

/// Build a `send_challenge_ack` frame (acceptor -> initiator).
/// Wire: [len:u16][a][Digest:16]
fn build_challenge_ack(digest: &[u8; 16]) -> Vec<u8> {
    let mut body = vec![b'a'];
    body.extend_from_slice(digest);
    frame(&body)
}

/// Build a `send_name` frame (initiator -> acceptor).
/// Wire: [len:u16][N][Flags:u64][Creation:u32][NameLen:u16][Name]
fn build_send_name(flags: u64, creation: u32, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut body = Vec::new();
    body.push(b'N');
    body.extend_from_slice(&flags.to_be_bytes());
    body.extend_from_slice(&creation.to_be_bytes());
    body.extend_from_slice(&name_len.to_be_bytes());
    body.extend_from_slice(name_bytes);
    frame(&body)
}

/// Build a `send_challenge_reply` frame (initiator -> acceptor).
/// Wire: [len:u16][r][Challenge:u32][Digest:16]
fn build_challenge_reply(challenge: u32, digest: &[u8; 16]) -> Vec<u8> {
    let mut body = vec![b'r'];
    body.extend_from_slice(&challenge.to_be_bytes());
    body.extend_from_slice(digest);
    frame(&body)
}

/// Build a status frame (acceptor -> initiator).
/// Wire: [len:u16][s][StatusBytes]
fn build_status(status: &[u8]) -> Vec<u8> {
    let mut body = vec![b's'];
    body.extend_from_slice(status);
    frame(&body)
}

/// Replicate the OTP `gen_digest` formula for test vectors.
///
/// OTP formula: `erlang:md5([atom_to_list(Cookie)|integer_to_list(Challenge)])`
/// `atom_to_list/1` yields Unicode codepoints; `erlang:md5/1` treats each
/// as a single byte (Latin-1). The challenge is formatted as its decimal
/// ASCII representation.  Codepoints outside 0x00-0xFF are not valid in
/// this context; this helper panics on them (tests should not use such
/// cookies).
fn test_digest(cookie: &str, challenge: u32) -> [u8; 16] {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    for ch in cookie.chars() {
        let cp = ch as u32;
        assert!(
            cp <= 0xFF,
            "test cookie contains non-Latin-1 char U+{cp:04X}"
        );
        h.update([cp as u8]);
    }
    h.update(challenge.to_string().as_bytes());
    h.finalize().into()
}

// ---------------------------------------------------------------------------
// test_digest helper: known MD5 vectors
//
// These calibrate the local `test_digest` helper that later fixtures use to
// build expected digests. The production digest is checked through the
// handshake in the next section.
// ---------------------------------------------------------------------------

#[test]
fn test_digest_md5_known_vector_cookie12345() {
    // MD5(Latin-1("cookie") ++ "12345") = 5563360ee47f359fc1cb107e01052d08
    // Verified: printf 'cookie12345' | md5sum
    // ASCII-only cookie: Latin-1 and UTF-8 encodings are identical.
    let got = test_digest("cookie", 12345);
    let expected: [u8; 16] = [
        0x55, 0x63, 0x36, 0x0e, 0xe4, 0x7f, 0x35, 0x9f, 0xc1, 0xcb, 0x10, 0x7e, 0x01, 0x05, 0x2d,
        0x08,
    ];
    assert_eq!(got, expected, "MD5(\"cookie12345\") mismatch");
}

#[test]
fn test_digest_md5_known_vector_secret99999() {
    // MD5(Latin-1("secret") ++ "99999") = 966d591d9b2289eb4f2bd3a4ef94bc96
    // Verified: printf 'secret99999' | md5sum
    // ASCII-only cookie: Latin-1 and UTF-8 encodings are identical.
    let got = test_digest("secret", 99999);
    let expected: [u8; 16] = [
        0x96, 0x6d, 0x59, 0x1d, 0x9b, 0x22, 0x89, 0xeb, 0x4f, 0x2b, 0xd3, 0xa4, 0xef, 0x94, 0xbc,
        0x96,
    ];
    assert_eq!(got, expected, "MD5(\"secret99999\") mismatch");
}

#[test]
fn test_digest_latin1_non_ascii_cookie() {
    // Cookie containing U+00E9 (e-acute). OTP hashes the byte 0xE9 (Latin-1),
    // NOT the UTF-8 encoding [0xC3, 0xA9].
    //
    // Expected: MD5([99,97,102,0xE9,52,50]) = 19b5019e41098ab374e38ae276cbb33d
    // Verified: printf 'caf\xe942' | md5sum
    let got = test_digest("caf\u{00E9}", 42);
    let expected: [u8; 16] = [
        0x19, 0xb5, 0x01, 0x9e, 0x41, 0x09, 0x8a, 0xb3, 0x74, 0xe3, 0x8a, 0xe2, 0x76, 0xcb, 0xb3,
        0x3d,
    ];
    assert_eq!(
        got, expected,
        "test_digest must hash non-ASCII cookie chars as Latin-1 bytes, not UTF-8"
    );
}

#[test]
fn test_digest_ascii_regression_latin1_unchanged() {
    // ASCII-only cookies: Latin-1 and UTF-8 encodings are identical.
    // This test ensures the Latin-1 fix does not regress ASCII cookies.
    let got = test_digest("mysecret", 999);
    // Verified: printf 'mysecret999' | md5sum
    let expected: [u8; 16] = [
        0xb4, 0x37, 0x1f, 0xa1, 0xb7, 0x2d, 0x2e, 0x25, 0x2b, 0xec, 0x0a, 0x24, 0x76, 0x6f, 0x5d,
        0x33,
    ];
    assert_eq!(
        got, expected,
        "ASCII cookie digest must be unchanged by Latin-1 fix"
    );
}

// ---------------------------------------------------------------------------
// gen_digest Latin-1 encoding: handshake path
// ---------------------------------------------------------------------------

#[test]
fn initiator_challenge_reply_uses_latin1_digest_for_non_ascii_cookie() {
    // Regression test: gen_digest must encode cookie chars as Latin-1 bytes
    // (one byte per codepoint), matching OTP's atom_to_list/1 -> erlang:md5/1.
    //
    // For cookie "caf\u{E9}" (e-acute, U+00E9) and acceptor_challenge=42 OTP
    // computes MD5([99,97,102,0xE9,52,50]) = 19b5019e41098ab374e38ae276cbb33d.
    // A UTF-8 implementation would hash [99,97,102,0xC3,0xA9,52,50] ->
    // 315387407e48846b176d5608e8a53939 (different value).
    //
    // This test drives the initiator through recv_challenge and extracts the
    // raw digest bytes from the emitted challenge-reply frame.  It fails when
    // gen_digest uses UTF-8 and passes only after the Latin-1 fix.
    let local = local_identity("local@host", 1, HandshakeRole::Initiator);
    let peer_name = node("peer@host");
    let cookie = "caf\u{00E9}"; // e-acute
    let acceptor_challenge: u32 = 42;
    let initiator_challenge: u32 = 7;

    let (mut hs, _) =
        Handshake::with_initiate_challenge(local, peer_name, cookie, 1, initiator_challenge);

    hs.feed_bytes(&build_status(b"ok"));

    let challenge_frame =
        build_send_challenge(DFlags::default().bits(), acceptor_challenge, 3, "peer@host");
    let events = hs.feed_bytes(&challenge_frame);
    let reply_bytes = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("should emit WriteBytes(challenge_reply)");

    // reply_bytes: [len:u16][r][challenge:u32][digest:16]
    let reply_digest: [u8; 16] = reply_bytes[7..23].try_into().expect("16 bytes");

    // Latin-1 expected: MD5([99,97,102,0xE9,52,50]) = 19b5019e41098ab374e38ae276cbb33d
    // Verified: printf 'caf\xe942' | md5sum
    let expected_latin1: [u8; 16] = [
        0x19, 0xb5, 0x01, 0x9e, 0x41, 0x09, 0x8a, 0xb3, 0x74, 0xe3, 0x8a, 0xe2, 0x76, 0xcb, 0xb3,
        0x3d,
    ];
    assert_eq!(
        reply_digest, expected_latin1,
        "challenge reply digest must use Latin-1 cookie encoding, not UTF-8"
    );
}

// encode_send_name: canonical layout checks
// ---------------------------------------------------------------------------

#[test]
fn encode_send_name_default_flags() {
    // Verify the send_name bytes produced by initiate() match the expected
    // wire layout.
    //
    // Wire shape: [len:u16][N][Flags:u64][Creation:u32][NameLen:u16][Name]
    // For name="foo@bar" (7 bytes), creation=42, flags=default:
    //   body = 1 + 8 + 4 + 2 + 7 = 22 bytes
    //   flags = 0x00000004074c0081 (DFlags::default())
    let flags = DFlags::default().bits();
    let creation: u32 = 42;
    let name = "foo@bar";
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16; // 7

    let (_, send_bytes) = Handshake::with_initiate_challenge(
        local_identity("foo@bar", creation, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        99, // deterministic challenge
    );

    // Frame prefix
    let body_len = 1u16 + 8 + 4 + 2 + name_len;
    assert_eq!(&send_bytes[0..2], &body_len.to_be_bytes(), "length prefix");
    // Tag byte
    assert_eq!(send_bytes[2], b'N', "tag byte must be 'N'");
    // Flags (8 bytes big-endian)
    assert_eq!(&send_bytes[3..11], &flags.to_be_bytes(), "flags");
    // Creation (4 bytes big-endian)
    assert_eq!(&send_bytes[11..15], &creation.to_be_bytes(), "creation");
    // NameLen (2 bytes big-endian)
    assert_eq!(&send_bytes[15..17], &name_len.to_be_bytes(), "name_len");
    // Name
    assert_eq!(&send_bytes[17..], name_bytes, "name bytes");
}

#[test]
fn send_name_peer_reads_static_names_only() {
    let flags = DFlags::default().bits();
    let send_name = build_send_name(flags, 7, "peer@host");
    assert_eq!(send_name_peer(&send_name[2..]), Some(node("peer@host")));

    // Truncated name, a non-`send_name` tag, and an empty body announce nothing.
    assert_eq!(send_name_peer(&send_name[2..send_name.len() - 1]), None);
    let mut status = send_name[2..].to_vec();
    status[0] = b's';
    assert_eq!(send_name_peer(&status), None);
    assert_eq!(send_name_peer(&[]), None);

    // A frame the handshake would refuse for missing mandatory flags is not
    // arbitrated on.
    let unflagged = build_send_name(0, 7, "peer@host");
    assert_eq!(send_name_peer(&unflagged[2..]), None);

    // A dynamic-name request carries only a host.
    let name_me = DFlags::default().set(DFlag::NameMe).bits();
    let dynamic = build_send_name(name_me, 0, "host");
    assert_eq!(send_name_peer(&dynamic[2..]), None);
}

#[test]
fn encode_send_name_with_published_handshake23_unlink_id_flags() {
    // A custom flag set: Published (0x01), Handshake23 and UnlinkId, and
    // nothing else. The encoder writes the mask as given; it is not a
    // complete mandatory set.
    let flags = DFlags::from_bits(
        DFlag::Published.bits() | DFlag::Handshake23.bits() | DFlag::UnlinkId.bits(),
    );
    let creation: u32 = 7;
    let name = "node@example.com";

    let (_, send_bytes) = Handshake::with_initiate_challenge(
        HandshakeIdentity::new(
            node("node@example.com"),
            creation,
            HandshakeRole::Initiator,
            flags,
        ),
        node("peer@host"),
        "secret",
        1,
        5,
    );

    let name_len = name.len() as u16;
    let expected_body_len = 1u16 + 8 + 4 + 2 + name_len;
    assert_eq!(&send_bytes[0..2], &expected_body_len.to_be_bytes());
    assert_eq!(send_bytes[2], b'N');
    assert_eq!(&send_bytes[3..11], &flags.bits().to_be_bytes());
    assert_eq!(&send_bytes[11..15], &creation.to_be_bytes());
    assert_eq!(&send_bytes[15..17], &name_len.to_be_bytes());
    assert_eq!(&send_bytes[17..], name.as_bytes());
}

// ---------------------------------------------------------------------------
// Dynamic node names (DFLAG_NAME_ME / `named:` status)
// ---------------------------------------------------------------------------

/// Build a `named:` status frame assigning `name` and `creation`.
///
/// Body shape (after the `s` tag): `named:` + NameLen:u16 + Name + Creation:u32.
/// Reference: `dist_util.erl` `send_status(_, named)` line 1121.
fn build_named_status(name: &str, creation: u32) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let mut status = b"named:".to_vec();
    status.extend_from_slice(&(name_bytes.len() as u16).to_be_bytes());
    status.extend_from_slice(name_bytes);
    status.extend_from_slice(&creation.to_be_bytes());
    build_status(&status)
}

#[test]
fn initiate_dynamic_sends_host_only_and_name_me_without_published() {
    // When DFLAG_NAME_ME is requested, OTP advertises NAME_ME instead of
    // PUBLISHED and the send_name carries only the host (dist_util.erl:148,443).
    // Start with PUBLISHED set so its absence on the wire proves the clear.
    let flags = default_flags().set(DFlag::Published).set(DFlag::NameMe);
    let local =
        HandshakeIdentity::new(node("undefined@myhost"), 0, HandshakeRole::Initiator, flags);
    let (_, send_bytes) =
        Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 0, 99);

    let sent_flags = u64::from_be_bytes(send_bytes[3..11].try_into().unwrap());
    assert!(
        sent_flags & DFlag::NameMe.bits() != 0,
        "NAME_ME must be advertised"
    );
    assert!(
        sent_flags & DFlag::Published.bits() == 0,
        "PUBLISHED must be cleared for a dynamic node"
    );
    let name_len = u16::from_be_bytes(send_bytes[15..17].try_into().unwrap()) as usize;
    assert_eq!(
        &send_bytes[17..17 + name_len],
        b"myhost",
        "send_name carries only the host, not name@host"
    );
}

#[test]
fn named_status_pauses_before_pipelined_challenge_until_accepted() {
    // Plaintext and TLS acceptors send `named:` and the challenge together.
    // Admission must happen before a challenge reply can leave this process.
    let cookie = "testcookie";
    let init_chal = 42u32;
    let flags = default_flags().set(DFlag::NameMe);
    let local =
        HandshakeIdentity::new(node("undefined@myhost"), 0, HandshakeRole::Initiator, flags);
    let (mut hs, _) =
        Handshake::with_initiate_challenge(local, node("peer@host"), cookie, 0, init_chal);

    let mut assignment_and_challenge = build_named_status("dyn-abc123@myhost", 4242);
    assignment_and_challenge.extend(build_send_challenge(
        default_flags().bits(),
        99,
        7,
        "peer@host",
    ));
    let events = hs.feed_bytes(&assignment_and_challenge);
    assert!(
        matches!(
            events.as_slice(),
            [HandshakeEvent::DynamicNameProposed { name, creation: 4242 }]
                if *name == node("dyn-abc123@myhost")
        ),
        "expected only DynamicNameProposed, got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, HandshakeEvent::WriteBytes(_))),
        "challenge reply must not precede admission"
    );
    assert!(matches!(
        hs.state(),
        HandshakeState::AwaitingDynamicNameDecision
    ));

    let events = hs.resolve_dynamic_name(true);
    assert!(
        matches!(events.as_slice(), [HandshakeEvent::WriteBytes(_)]),
        "acceptance must drain the buffered challenge, got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeAck));

    hs.feed_bytes(&build_challenge_ack(&test_digest(cookie, init_chal)));
    let conn = hs.into_connection().expect("handshake completes");
    assert_eq!(
        conn.local_creation(),
        4242,
        "the acceptor-assigned creation must flow to the Connection"
    );
}

#[test]
fn named_status_rejection_is_typed_and_sends_nothing() {
    let flags = default_flags().set(DFlag::NameMe);
    let local =
        HandshakeIdentity::new(node("undefined@myhost"), 0, HandshakeRole::Initiator, flags);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 0, 42);

    let events = hs.feed_bytes(&build_named_status("dyn@myhost", 5));
    assert!(matches!(
        events.as_slice(),
        [HandshakeEvent::DynamicNameProposed { creation: 5, .. }]
    ));
    assert!(hs.resolve_dynamic_name(false).is_empty());
    assert!(matches!(
        hs.state(),
        HandshakeState::Failed(DistError::DynamicNameRejected {
            name,
            creation: 5,
        }) if name == &node("dyn@myhost")
    ));
    assert!(
        hs.resolve_dynamic_name(true).is_empty(),
        "wrong-state resolution must remain a no-op"
    );
}

#[test]
fn resolve_dynamic_name_is_noop_without_a_proposal() {
    let local = local_identity("local@host", 1, HandshakeRole::Initiator);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 1, 42);

    assert!(hs.resolve_dynamic_name(true).is_empty());
    assert!(matches!(hs.state(), HandshakeState::AwaitingStatus));
}

#[test]
fn named_status_without_name_me_request_is_rejected() {
    // A `named:` status when we did not request DFLAG_NAME_ME is a protocol
    // violation (dist_util.erl:1046 asserts `dynamic = name_type(MyFlgs)`).
    let local = local_identity("local@host", 1, HandshakeRole::Initiator);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 1, 42);
    let events = hs.feed_bytes(&build_named_status("dyn@host", 5));
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. }))
    );
}

#[test]
fn named_status_with_mismatched_host_is_rejected() {
    // OTP asserts the assigned name's host matches the host we sent
    // (dist_util.erl:1048). A rewritten host is a protocol violation.
    let flags = default_flags().set(DFlag::NameMe);
    let local =
        HandshakeIdentity::new(node("undefined@myhost"), 0, HandshakeRole::Initiator, flags);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 0, 42);
    let events = hs.feed_bytes(&build_named_status("dyn@otherhost", 5));
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. }))
    );
}

// ---------------------------------------------------------------------------
// Initiator happy path
// ---------------------------------------------------------------------------

#[test]
fn initiator_full_handshake_happy_path() {
    // Full initiator-side handshake:
    //   initiate() -> (hs, send_name_bytes)
    //   feed_bytes(status_ok) -> []
    //   feed_bytes(send_challenge) -> [WriteBytes(challenge_reply)]
    //   feed_bytes(challenge_ack) -> [HandshakeComplete]

    let local = local_identity("local@host", 1, HandshakeRole::Initiator);
    let peer_name = node("peer@host");
    let cookie = "testcookie";
    let initiator_challenge: u32 = 42;
    let acceptor_challenge: u32 = 99;
    let acceptor_creation: u32 = 7;

    let (mut hs, _) = Handshake::with_initiate_challenge(
        local,
        peer_name.clone(),
        cookie,
        1,
        initiator_challenge,
    );

    // Step 1: feed status "ok"
    let status_bytes = build_status(b"ok");
    let events = hs.feed_bytes(&status_bytes);
    assert!(events.is_empty(), "status ok should produce no events");
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallenge),
        "should be AwaitingChallenge after ok status"
    );

    // Step 2: feed send_challenge from acceptor.
    //
    // The peer omits DFLAG_SPAWN (in DFlags::default() via DFLAG_DIST_HOPEFULLY,
    // but not mandatory).  After the AND negotiation the negotiated set must NOT
    // include Spawn -- the assertion genuinely depends on the AND logic.  Using
    // DFlags::default() for both sides would make the assertion tautological
    // (expand(default) & expand(default) == expand(default) regardless of
    // whether the AND is correct).
    let peer_flags = DFlags::default().clear(DFlag::Spawn);
    let challenge_frame = build_send_challenge(
        peer_flags.bits(),
        acceptor_challenge,
        acceptor_creation,
        "peer@host",
    );
    let events = hs.feed_bytes(&challenge_frame);
    assert_eq!(events.len(), 1, "should emit exactly one WriteBytes event");
    let reply_bytes = match &events[0] {
        HandshakeEvent::WriteBytes(b) => b.clone(),
        other => panic!("expected WriteBytes, got {other:?}"),
    };
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallengeAck),
        "should be AwaitingChallengeAck"
    );

    // Verify the reply bytes have the correct structure.
    // [len:u16][r][challenge:u32][digest:16]
    assert_eq!(reply_bytes[2], b'r', "reply tag must be 'r'");
    let reply_challenge = u32::from_be_bytes(reply_bytes[3..7].try_into().expect("4 bytes"));
    assert_eq!(
        reply_challenge, initiator_challenge,
        "initiator challenge in reply"
    );
    let reply_digest: [u8; 16] = reply_bytes[7..23].try_into().expect("16 bytes");
    // Digest = MD5(cookie ++ acceptor_challenge)
    let expected_reply_digest = test_digest(cookie, acceptor_challenge);
    assert_eq!(reply_digest, expected_reply_digest, "reply digest");

    // Step 3: feed challenge_ack from acceptor
    // ack digest = MD5(cookie ++ initiator_challenge)
    let ack_digest = test_digest(cookie, initiator_challenge);
    let ack_frame = build_challenge_ack(&ack_digest);
    let events = hs.feed_bytes(&ack_frame);
    assert_eq!(events.len(), 1, "should emit HandshakeComplete");
    match &events[0] {
        HandshakeEvent::HandshakeComplete {
            peer,
            negotiated_flags,
        } => {
            assert_eq!(peer.name, peer_name);
            assert_eq!(peer.creation, acceptor_creation);
            // Negotiated flags = expand(local) AND expand(peer).
            // Local carries Spawn; peer does NOT.  The AND must drop Spawn.
            // This assertion fails if the AND is skipped or inverted.
            assert!(
                !negotiated_flags.contains(DFlag::Spawn),
                "Spawn is absent from the peer's flags: AND must drop it; \
                 negotiated = {negotiated_flags:?}"
            );
            // Flags present in BOTH sides must survive negotiation.
            assert!(
                negotiated_flags.contains(DFlag::DistHdrAtomCache),
                "DistHdrAtomCache is in both sides: must survive AND; \
                 negotiated = {negotiated_flags:?}"
            );
            assert!(
                negotiated_flags.contains(DFlag::BigCreation),
                "BigCreation (via Mandatory25Digest expansion) is in both sides: \
                 must survive AND; negotiated = {negotiated_flags:?}"
            );
        }
        other => panic!("expected HandshakeComplete, got {other:?}"),
    }
    assert!(matches!(hs.state(), HandshakeState::Complete));
}

// ---------------------------------------------------------------------------
// Negotiated flags = peer AND local (mismatched flag sets test)
// ---------------------------------------------------------------------------

#[test]
fn negotiated_flags_are_peer_and_local() {
    // Local sends DFlags::default(); peer sends a SUPERSET that adds
    // DFLAG_HIDDEN_ATOM_CACHE (not in the local default). The negotiated set
    // keeps flags present on both sides and drops what only the peer has.
    let local = local_identity("local@host", 1, HandshakeRole::Initiator);
    let peer_name = node("peer@host");
    let cookie = "x";
    let init_chal: u32 = 1;
    let acc_chal: u32 = 2;

    let (mut hs, _) =
        Handshake::with_initiate_challenge(local, peer_name.clone(), cookie, 1, init_chal);

    hs.feed_bytes(&build_status(b"ok"));

    let peer_flags = DFlags::default().set(DFlag::HiddenAtomCache).bits();
    let challenge = build_send_challenge(peer_flags, acc_chal, 7, "peer@host");
    hs.feed_bytes(&challenge);

    let ack = build_challenge_ack(&test_digest(cookie, init_chal));
    let events = hs.feed_bytes(&ack);

    let complete = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::HandshakeComplete {
                negotiated_flags, ..
            } => Some(*negotiated_flags),
            _ => None,
        })
        .expect("HandshakeComplete should fire");
    assert!(
        !complete.contains(DFlag::HiddenAtomCache),
        "a peer-only flag must be dropped by negotiation"
    );
    assert!(
        complete.contains(DFlag::Fragments),
        "Fragments in both defaults: must survive negotiation"
    );
    assert!(
        complete.contains(DFlag::DistHdrAtomCache),
        "DistHdrAtomCache in both defaults: must survive negotiation"
    );
    assert!(
        complete.contains(DFlag::Handshake23),
        "shared mandatory flag must remain in negotiated set"
    );
}

// ---------------------------------------------------------------------------
// NameMismatch: initiator's recv_challenge names a different peer
// ---------------------------------------------------------------------------

#[test]
fn initiator_name_mismatch_in_recv_challenge() {
    use erly_dist::{CloseReason, DistError};

    let local = local_identity("local@host", 1, HandshakeRole::Initiator);
    let expected_peer = node("expected@host");
    let cookie = "x";

    let (mut hs, _) = Handshake::with_initiate_challenge(local, expected_peer, cookie, 1, 99);

    hs.feed_bytes(&build_status(b"ok"));

    // Peer's send_challenge names a DIFFERENT node.
    let challenge = build_send_challenge(DFlags::default().bits(), 7, 1, "wrong@host");
    let events = hs.feed_bytes(&challenge);

    let closed = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::Closed { reason } => Some(reason),
            _ => None,
        })
        .expect("Closed event should fire on name mismatch");
    match closed {
        CloseReason::ProtocolError(err) => match err.as_ref() {
            DistError::NameMismatch { expected, got } => {
                assert_eq!(expected.as_str(), "expected@host");
                assert_eq!(got, "wrong@host");
            }
            other => panic!("expected NameMismatch, got {other:?}"),
        },
        other => panic!("expected ProtocolError, got {other:?}"),
    }
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// Initiator status branches
// ---------------------------------------------------------------------------

#[test]
fn initiator_recv_status_nok() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let events = hs.feed_bytes(&build_status(b"nok"));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. })),
        "nok status should produce Closed event"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

#[test]
fn initiator_recv_status_not_allowed() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let events = hs.feed_bytes(&build_status(b"not_allowed"));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. })),
        "not_allowed status should produce Closed event"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

#[test]
fn initiator_recv_status_ok_simultaneous() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let events = hs.feed_bytes(&build_status(b"ok_simultaneous"));
    // ok_simultaneous transitions to AwaitingChallenge, no events emitted.
    assert!(
        events.is_empty(),
        "ok_simultaneous should produce no events"
    );
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallenge),
        "should be AwaitingChallenge after ok_simultaneous"
    );
}

// ---------------------------------------------------------------------------
// Initiator auth failure
// ---------------------------------------------------------------------------

#[test]
fn initiator_bad_cookie_at_ack() {
    let cookie = "rightcookie";
    let initiator_challenge: u32 = 100;
    let acceptor_challenge: u32 = 200;
    let acceptor_creation: u32 = 5;

    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        initiator_challenge,
    );

    hs.feed_bytes(&build_status(b"ok"));
    hs.feed_bytes(&build_send_challenge(
        DFlags::default().bits(),
        acceptor_challenge,
        acceptor_creation,
        "peer@host",
    ));

    // Provide a wrong ack digest (computed with the wrong cookie).
    let wrong_ack_digest = test_digest("wrongcookie", initiator_challenge);
    let ack_frame = build_challenge_ack(&wrong_ack_digest);
    let events = hs.feed_bytes(&ack_frame);

    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::AuthFailed {
                stage: AuthStage::ChallengeAck
            }
        )),
        "wrong ack digest should produce AuthFailed(ChallengeAck)"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::Closed {
                reason: CloseReason::ProtocolError(_)
            }
        )),
        "wrong ack digest should also produce terminal Closed; got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

#[test]
fn initiator_cookie_encoding_error_is_diagnostic_and_closed() {
    let initiator_challenge: u32 = 100;
    let acceptor_challenge: u32 = 200;
    let acceptor_creation: u32 = 5;

    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "\u{0100}",
        1,
        initiator_challenge,
    );

    hs.feed_bytes(&build_status(b"ok"));
    let events = hs.feed_bytes(&build_send_challenge(
        DFlags::default().bits(),
        acceptor_challenge,
        acceptor_creation,
        "peer@host",
    ));

    let cookie_error_pos = events.iter().position(|e| {
        matches!(
            e,
            HandshakeEvent::CookieEncodingError {
                stage: AuthStage::ChallengeReply
            }
        )
    });
    let auth_failed_pos = events.iter().position(|e| {
        matches!(
            e,
            HandshakeEvent::AuthFailed {
                stage: AuthStage::ChallengeReply
            }
        )
    });
    let closed_pos = events
        .iter()
        .position(|e| matches!(e, HandshakeEvent::Closed { .. }));

    assert!(
        cookie_error_pos.is_some(),
        "expected CookieEncodingError; got {events:?}"
    );
    assert!(
        auth_failed_pos.is_some(),
        "expected AuthFailed; got {events:?}"
    );
    assert!(closed_pos.is_some(), "expected Closed; got {events:?}");
    assert!(
        cookie_error_pos.unwrap() < auth_failed_pos.unwrap()
            && auth_failed_pos.unwrap() < closed_pos.unwrap(),
        "expected CookieEncodingError before AuthFailed before Closed; got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// Acceptor happy path
// ---------------------------------------------------------------------------

#[test]
fn acceptor_full_handshake_happy_path() {
    // Full acceptor-side handshake:
    //   accept() -> hs
    //   feed_bytes(send_name) -> [WriteBytes(status), WriteBytes(challenge)]
    //   feed_bytes(challenge_reply) -> [WriteBytes(ack), HandshakeComplete]

    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let cookie = "testcookie";
    let acceptor_challenge: u32 = 77;
    let initiator_challenge: u32 = 55;
    let initiator_creation: u32 = 9;

    let mut hs = Handshake::with_accept_challenge(local, cookie, acceptor_challenge);

    // Step 1: feed send_name from initiator.
    //
    // The initiator omits DFLAG_ALIAS (in DFlags::default() via
    // DFLAG_DIST_HOPEFULLY, but not mandatory).  After the AND negotiation
    // the negotiated set must NOT include Alias -- the assertion genuinely
    // depends on the AND logic.  Using DFlags::default() for both sides would
    // make the negotiated-flags assertion tautological.
    let initiator_flags = DFlags::default().clear(DFlag::Alias);
    let send_name = build_send_name(initiator_flags.bits(), initiator_creation, "initiator@host");
    let events = hs.feed_bytes(&send_name);
    assert_eq!(
        events.len(),
        2,
        "should emit WriteBytes(status) + WriteBytes(challenge)"
    );
    let status_bytes = match &events[0] {
        HandshakeEvent::WriteBytes(b) => b.clone(),
        other => panic!("expected WriteBytes for status, got {other:?}"),
    };
    let challenge_bytes = match &events[1] {
        HandshakeEvent::WriteBytes(b) => b.clone(),
        other => panic!("expected WriteBytes for challenge, got {other:?}"),
    };

    // Status should be "ok"
    assert_eq!(status_bytes[2], b's', "status tag");
    assert_eq!(&status_bytes[3..], b"ok", "status value");

    // Challenge frame: [len][N][Flags:8][Challenge:4][Creation:4][NameLen:2][Name]
    assert_eq!(challenge_bytes[2], b'N', "challenge tag");
    let ch_challenge = u32::from_be_bytes(challenge_bytes[11..15].try_into().expect("4 bytes"));
    assert_eq!(
        ch_challenge, acceptor_challenge,
        "acceptor challenge in frame"
    );

    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeReply));

    // Step 2: feed challenge_reply from initiator
    // Digest = MD5(cookie ++ acceptor_challenge)
    let reply_digest = test_digest(cookie, acceptor_challenge);
    let reply_frame = build_challenge_reply(initiator_challenge, &reply_digest);
    let events = hs.feed_bytes(&reply_frame);

    assert_eq!(
        events.len(),
        2,
        "should emit WriteBytes(ack) + HandshakeComplete"
    );
    let ack_bytes = match &events[0] {
        HandshakeEvent::WriteBytes(b) => b.clone(),
        other => panic!("expected WriteBytes for ack, got {other:?}"),
    };

    // Ack frame: [len][a][digest:16]
    assert_eq!(ack_bytes[2], b'a', "ack tag");
    let ack_digest_received: [u8; 16] = ack_bytes[3..19].try_into().expect("16 bytes");
    // Ack digest = MD5(cookie ++ initiator_challenge)
    let expected_ack_digest = test_digest(cookie, initiator_challenge);
    assert_eq!(ack_digest_received, expected_ack_digest, "ack digest");

    match &events[1] {
        HandshakeEvent::HandshakeComplete {
            peer,
            negotiated_flags,
        } => {
            assert_eq!(peer.name, node("initiator@host"));
            assert_eq!(peer.creation, initiator_creation);
            // Negotiated flags = expand(local) AND expand(peer).
            // Initiator does NOT carry Alias; local (acceptor) does.
            // The AND must drop Alias from the result.
            // This assertion fails if the AND is skipped or inverted.
            assert!(
                !negotiated_flags.contains(DFlag::Alias),
                "Alias is absent from the initiator's flags: AND must drop it; \
                 negotiated = {negotiated_flags:?}"
            );
            // Flags present in BOTH sides must survive.
            assert!(
                negotiated_flags.contains(DFlag::DistHdrAtomCache),
                "DistHdrAtomCache is in both sides: must survive AND; \
                 negotiated = {negotiated_flags:?}"
            );
            assert!(
                negotiated_flags.contains(DFlag::BigCreation),
                "BigCreation (via Mandatory25Digest expansion) is in both sides: \
                 must survive AND; negotiated = {negotiated_flags:?}"
            );
        }
        other => panic!("expected HandshakeComplete, got {other:?}"),
    }
    assert!(matches!(hs.state(), HandshakeState::Complete));
}

// ---------------------------------------------------------------------------
// Acceptor auth failure
// ---------------------------------------------------------------------------

#[test]
fn acceptor_bad_cookie_at_reply() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let cookie = "rightcookie";
    let acceptor_challenge: u32 = 77;
    let initiator_challenge: u32 = 55;
    let initiator_creation: u32 = 9;

    let mut hs = Handshake::with_accept_challenge(local, cookie, acceptor_challenge);

    let send_name = build_send_name(
        DFlags::default().bits(),
        initiator_creation,
        "initiator@host",
    );
    hs.feed_bytes(&send_name);

    // Wrong digest: use "wrongcookie" instead of "rightcookie"
    let wrong_digest = test_digest("wrongcookie", acceptor_challenge);
    let reply_frame = build_challenge_reply(initiator_challenge, &wrong_digest);
    let events = hs.feed_bytes(&reply_frame);

    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::AuthFailed {
                stage: AuthStage::ChallengeReply
            }
        )),
        "wrong reply digest should produce AuthFailed(ChallengeReply)"
    );
    assert!(
        matches!(
            events.last(),
            Some(HandshakeEvent::Closed {
                reason: CloseReason::ProtocolError(e)
            }) if matches!(**e, DistError::BadCookieDigest)
        ),
        "authentication failure must end with terminal Closed(BadCookieDigest); got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// Legacy 'n' packet rejection
// ---------------------------------------------------------------------------

#[test]
fn acceptor_legacy_n_send_name_rejected_with_terminal_closed() {
    // A legacy 'n' (lowercase) packet: version(2) + flags(4) + name bytes.
    // The decoder rejects it with the UnsupportedVersion diagnostic followed
    // by a terminal Closed, so adapters that tear down on Closed receive
    // their signal on this path too.
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 1);

    // Legacy 'n' frame: tag='n', version=5 (2 bytes), flags=0 (4 bytes), name
    let mut body = vec![b'n'];
    body.extend_from_slice(&5u16.to_be_bytes()); // version
    body.extend_from_slice(&0u32.to_be_bytes()); // flags
    body.extend_from_slice(b"old@node");
    let legacy_frame = frame(&body);

    let events = hs.feed_bytes(&legacy_frame);

    assert!(
        matches!(
            events.as_slice(),
            [
                HandshakeEvent::UnsupportedVersion {
                    peer_supports: Some(5)
                },
                HandshakeEvent::Closed {
                    reason: CloseReason::ProtocolError(e)
                },
            ] if matches!(**e, DistError::BadHandshakeMessage { tag: b'n', .. })
        ),
        "legacy 'n' must emit UnsupportedVersion(5) then terminal Closed; got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// Partial-frame buffering
// ---------------------------------------------------------------------------

#[test]
fn feed_bytes_handles_partial_frames() {
    // Split a status frame into two pieces; assert the event sequence
    // matches delivering it all at once.
    let (mut hs1, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let (mut hs2, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );

    let status = build_status(b"ok");
    // hs1: deliver all at once
    let events1 = hs1.feed_bytes(&status);

    // hs2: split at byte 1 (just the first byte of the length prefix)
    let events2a = hs2.feed_bytes(&status[..1]);
    let events2b = hs2.feed_bytes(&status[1..]);
    let events2: Vec<_> = events2a.into_iter().chain(events2b).collect();

    // Both should produce the same (empty) event list and end in AwaitingChallenge.
    assert_eq!(
        events1.len(),
        events2.len(),
        "partial vs full delivery event count"
    );
    assert!(matches!(hs1.state(), HandshakeState::AwaitingChallenge));
    assert!(matches!(hs2.state(), HandshakeState::AwaitingChallenge));
}

#[test]
fn feed_bytes_handles_two_frames_in_one_call() {
    // Deliver status + challenge frame in a single feed_bytes call.
    let initiator_challenge = 42u32;
    let acceptor_challenge = 88u32;
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        initiator_challenge,
    );

    let mut combined = build_status(b"ok");
    combined.extend(build_send_challenge(
        DFlags::default().bits(),
        acceptor_challenge,
        2,
        "peer@host",
    ));

    let events = hs.feed_bytes(&combined);
    // Should get exactly one WriteBytes for the challenge reply.
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], HandshakeEvent::WriteBytes(_)));
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeAck));
}

/// A read holding a complete status frame plus all but the last byte of the
/// challenge consumes the status and waits; the single remaining byte then
/// completes the challenge. That progression is the observable witness that
/// the partial challenge prefix was retained.
#[test]
fn complete_frame_then_partial_frame_resumes_on_the_final_byte() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let challenge = build_send_challenge(DFlags::default().bits(), 88, 2, "peer@host");
    let split = challenge.len() - 1;
    let mut first_read = build_status(b"ok");
    first_read.extend_from_slice(&challenge[..split]);

    let first_events = hs.feed_bytes(&first_read);
    assert!(first_events.is_empty());
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallenge));

    let final_events = hs.feed_bytes(&challenge[split..]);
    assert_eq!(final_events.len(), 1);
    assert!(matches!(final_events[0], HandshakeEvent::WriteBytes(_)));
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeAck));
}

// ---------------------------------------------------------------------------
// into_connection
// ---------------------------------------------------------------------------

#[test]
fn into_connection_returns_err_when_incomplete() {
    let (hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    // Not yet complete; into_connection should return Err.
    let result = hs.into_connection();
    assert!(result.is_err(), "incomplete handshake should return Err");
}

#[test]
fn into_connection_succeeds_after_complete() {
    let cookie = "testcookie";
    let initiator_challenge: u32 = 42;
    let acceptor_challenge: u32 = 99;
    let acceptor_creation: u32 = 7;

    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        initiator_challenge,
    );

    hs.feed_bytes(&build_status(b"ok"));
    hs.feed_bytes(&build_send_challenge(
        DFlags::default().bits(),
        acceptor_challenge,
        acceptor_creation,
        "peer@host",
    ));
    let ack_digest = test_digest(cookie, initiator_challenge);
    hs.feed_bytes(&build_challenge_ack(&ack_digest));

    assert!(matches!(hs.state(), HandshakeState::Complete));
    let connection = hs.into_connection();
    assert!(
        connection.is_ok(),
        "completed handshake should return Ok(Connection)"
    );
}

// ---------------------------------------------------------------------------
// Per-error: BadHandshakeMessage (wrong tag)
// ---------------------------------------------------------------------------

#[test]
fn initiator_bad_tag_in_status_position() {
    // Feed a frame with tag 'x' (not 's') when AwaitingStatus.
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let body = b"xsomethingwrong";
    let bad_frame = frame(body);
    let events = hs.feed_bytes(&bad_frame);
    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::Closed {
                reason: CloseReason::ProtocolError(err)
            } if matches!(**err, DistError::BadHandshakeMessage { tag: b'x', expected: b"s" })
        )),
        "wrong tag in status position should produce Closed(BadHandshakeMessage); got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

#[test]
fn acceptor_bad_tag_in_name_position() {
    // Feed a frame with tag 'x' when acceptor is AwaitingName.
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 1);

    let body = b"xnot-a-name";
    let bad_frame = frame(body);
    let events = hs.feed_bytes(&bad_frame);
    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::Closed {
                reason: CloseReason::ProtocolError(err)
            } if matches!(**err, DistError::BadHandshakeMessage { tag: b'x', expected: b"N" })
        )),
        "wrong tag in name position should produce Closed(BadHandshakeMessage); got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// Per-error: MissingMandatoryFlag
// ---------------------------------------------------------------------------

#[test]
fn initiator_missing_mandatory_flag_handshake23() {
    // Peer flags lack DFLAG_HANDSHAKE_23; should produce MissingMandatoryFlag.
    let cookie = "cookie";
    let initiator_challenge: u32 = 42;
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        initiator_challenge,
    );
    hs.feed_bytes(&build_status(b"ok"));

    // Peer flags without Handshake23 (0x1000000). The MANDATORY_25_DIGEST
    // shorthand also asserts Handshake23 via expansion, so it must be cleared
    // too for the peer to genuinely lack the flag.
    let bad_flags = DFlags::default()
        .clear(DFlag::Handshake23)
        .clear(DFlag::Mandatory25Digest)
        .bits();
    let challenge_frame = build_send_challenge(bad_flags, 99, 7, "peer@host");
    let events = hs.feed_bytes(&challenge_frame);

    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::MissingMandatoryFlag {
                flag: DFlag::Handshake23
            }
        )),
        "missing Handshake23 should produce MissingMandatoryFlag"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

#[test]
fn initiator_rejects_peer_missing_legacy_mandatory_flags() {
    // All NAMED mandatory flags present, but the legacy MANDATORY_25 bits
    // (EXTENDED_REFERENCES, FUN_TAGS, ...) are absent and the digest shorthand
    // is not set. This is the unnamed-only-missing case: no per-flag
    // MissingMandatoryFlag event fires, but the handshake still fails with a
    // terminal Closed event carrying MandatoryFlagsMissing.
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    hs.feed_bytes(&build_status(b"ok"));

    // Construct a peer flag set that carries all NAMED mandatory flags
    // (Handshake23, UnlinkId, V4Nc, BigCreation, NewFunTags) but omits all
    // *unnamed* mandatory-25 bits (ExtendedReferences, FunTags,
    // ExtendedPidsPorts, ExportPtrTag, BitBinaries, NewFloats, Utf8Atoms,
    // MapTag) and the Mandatory25Digest shorthand (so expand_mandatory_25_flag
    // does not restore them). DFlags::default() now includes those individual
    // bits, so we must clear each one explicitly.
    let flags = DFlags::default()
        .clear(DFlag::Mandatory25Digest)
        .clear(DFlag::ExtendedReferences)
        .clear(DFlag::FunTags)
        .clear(DFlag::ExtendedPidsPorts)
        .clear(DFlag::ExportPtrTag)
        .clear(DFlag::BitBinaries)
        .clear(DFlag::NewFloats)
        .clear(DFlag::Utf8Atoms)
        .clear(DFlag::MapTag)
        .bits();
    let events = hs.feed_bytes(&build_send_challenge(flags, 99, 7, "peer@host"));

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::MissingMandatoryFlag { .. })),
        "no named flag is missing, so no MissingMandatoryFlag event: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. })),
        "expected a terminal Closed event; got {events:?}"
    );
    assert!(matches!(
        hs.state(),
        HandshakeState::Failed(DistError::MandatoryFlagsMissing { .. })
    ));
}

#[test]
fn acceptor_missing_mandatory_flag_unlink_id() {
    // Peer flags lack DFLAG_UNLINK_ID; should produce MissingMandatoryFlag.
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 1);

    let bad_flags = DFlags::default().clear(DFlag::UnlinkId).bits();
    let send_name = build_send_name(bad_flags, 9, "initiator@host");
    let events = hs.feed_bytes(&send_name);

    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::MissingMandatoryFlag {
                flag: DFlag::UnlinkId
            }
        )),
        "missing UnlinkId should produce MissingMandatoryFlag"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// Rejectable flags: per dist.h DFLAG_DIST_REJECTABLE, flags are negotiated
// as `peer & local`. A flag absent from our default gets masked out of the
// negotiated set; the handshake proceeds normally.
// DFLAG_DIST_HDR_ATOM_CACHE and DFLAG_FRAGMENTS are both in DFlags::default()
// from v0.2 onward, so when both sides advertise them they survive negotiation.
// ---------------------------------------------------------------------------

#[test]
fn initiator_peer_sets_atom_cache_flag_negotiates_on() {
    // Both local and peer include DistHdrAtomCache; negotiated set keeps it.
    let cookie = "cookie";
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        42,
    );
    hs.feed_bytes(&build_status(b"ok"));

    // Peer's default also includes DistHdrAtomCache; both sides have it.
    let peer_flags = DFlags::default().bits();
    let challenge_frame = build_send_challenge(peer_flags, 99, 7, "peer@host");
    hs.feed_bytes(&challenge_frame);
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeAck));

    let events = hs.feed_bytes(&build_challenge_ack(&test_digest(cookie, 42)));
    let negotiated = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::HandshakeComplete {
                negotiated_flags, ..
            } => Some(*negotiated_flags),
            _ => None,
        })
        .expect("HandshakeComplete should fire");
    assert!(
        negotiated.contains(DFlag::DistHdrAtomCache),
        "a flag both sides advertise must survive negotiation"
    );
}

#[test]
fn acceptor_peer_only_flag_negotiates_off() {
    // A peer-only flag (EtsCompressed, not in our default) must be masked
    // out of the negotiated set. Verifies the AND-negotiation masking logic.
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 1);

    // Peer sets DFLAG_ETS_COMPRESSED (not in our default); masked out.
    let peer_flags_with_extra = DFlags::default().set(DFlag::EtsCompressed).bits();
    let send_name = build_send_name(peer_flags_with_extra, 9, "initiator@host");
    hs.feed_bytes(&send_name);
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeReply));

    let reply = build_challenge_reply(55, &test_digest("cookie", 1));
    let events = hs.feed_bytes(&reply);
    let negotiated = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::HandshakeComplete {
                negotiated_flags, ..
            } => Some(*negotiated_flags),
            _ => None,
        })
        .expect("HandshakeComplete should fire");
    assert!(
        !negotiated.contains(DFlag::EtsCompressed),
        "a peer-only flag must be masked out of the negotiated set"
    );
    assert!(negotiated.contains(DFlag::DistHdrAtomCache));
}

// ---------------------------------------------------------------------------
// Truncated frame (mid-frame)
// ---------------------------------------------------------------------------

#[test]
fn initiator_truncated_challenge_frame() {
    // A send_challenge frame with a length prefix promising more bytes than present.
    let cookie = "cookie";
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        42,
    );
    hs.feed_bytes(&build_status(b"ok"));

    // Build a challenge frame but truncate the body: length prefix says 20 bytes
    // but we only provide 10.
    let mut truncated = vec![0u8, 20u8]; // length prefix = 20
    truncated.extend_from_slice(&[b'N', 0, 0, 0, 0, 0, 0, 0, 0, 0]); // 10 bytes body, not 20

    // This is fewer than the length prefix claims; the state machine should buffer it.
    let events = hs.feed_bytes(&truncated);
    // No events emitted; partial frame is buffered.
    assert!(events.is_empty(), "partial frame should produce no events");
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallenge),
        "state should remain AwaitingChallenge with buffered partial frame"
    );
}

/// `DistError::Truncated` fires when a *complete* frame (length-prefix matches
/// its body) carries a body shorter than the inner semantic minimum.
/// `parse_send_challenge` requires the post-tag body to hold at least
/// Flags(8) + Challenge(4) + Creation(4) + NameLen(2) = 18 bytes before it
/// reads any field; we feed a complete 5-byte body (just the `'N'`
/// tag plus 4 bytes of flag prefix) so the framer hands a 4-byte post-tag
/// body to the inner parser.
#[test]
fn initiator_recv_challenge_short_body_emits_truncated() {
    let cookie = "cookie";
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        42,
    );
    hs.feed_bytes(&build_status(b"ok"));

    // Complete frame: length = 5 bytes (tag + 4 bytes), body has 4 bytes
    // after the `'N'` tag -- well under the 18-byte minimum.
    let body: Vec<u8> = vec![b'N', 0, 0, 0, 0];
    let mut wire: Vec<u8> = (body.len() as u16).to_be_bytes().to_vec();
    wire.extend_from_slice(&body);

    let events = hs.feed_bytes(&wire);

    let mut saw_truncated = false;
    for evt in &events {
        if let HandshakeEvent::Closed {
            reason: CloseReason::ProtocolError(err),
        } = evt
            && matches!(err.as_ref(), DistError::Truncated { needed: 18, got: 4 })
        {
            saw_truncated = true;
            break;
        }
    }
    assert!(
        saw_truncated,
        "expected Closed(ProtocolError(Truncated {{ needed: 18, got: 4 }})); got {events:?}"
    );
    assert!(
        matches!(hs.state(), HandshakeState::Failed(_)),
        "state must be Failed; got {:?}",
        hs.state()
    );
}

#[test]
fn initiator_rejects_challenge_ack_with_trailing_bytes() {
    let cookie = "cookie";
    let initiator_challenge = 42;
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        initiator_challenge,
    );
    hs.feed_bytes(&build_status(b"ok"));
    hs.feed_bytes(&build_send_challenge(
        DFlags::default().bits(),
        77,
        2,
        "peer@host",
    ));

    let mut body = vec![b'a'];
    body.extend_from_slice(&test_digest(cookie, initiator_challenge));
    body.push(0);
    let events = hs.feed_bytes(&frame(&body));

    assert!(events.iter().any(|event| {
        matches!(
            event,
            HandshakeEvent::Closed {
                reason: CloseReason::ProtocolError(error)
            } if matches!(
                error.as_ref(),
                DistError::BadHandshakeBodyLength {
                    tag: b'a',
                    expected: 16,
                    got: 17
                }
            )
        )
    }));
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

#[test]
fn acceptor_rejects_challenge_reply_with_trailing_bytes() {
    let cookie = "cookie";
    let acceptor_challenge = 77;
    let mut hs = Handshake::with_accept_challenge(
        local_identity("acceptor@host", 1, HandshakeRole::Acceptor),
        cookie,
        acceptor_challenge,
    );
    hs.feed_bytes(&build_send_name(
        DFlags::default().bits(),
        2,
        "initiator@host",
    ));

    let mut body = vec![b'r'];
    body.extend_from_slice(&42u32.to_be_bytes());
    body.extend_from_slice(&test_digest(cookie, acceptor_challenge));
    body.push(0);
    let events = hs.feed_bytes(&frame(&body));

    assert!(events.iter().any(|event| {
        matches!(
            event,
            HandshakeEvent::Closed {
                reason: CloseReason::ProtocolError(error)
            } if matches!(
                error.as_ref(),
                DistError::BadHandshakeBodyLength {
                    tag: b'r',
                    expected: 20,
                    got: 21
                }
            )
        )
    }));
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// Status: alive -- pause-and-resume
// ---------------------------------------------------------------------------

#[test]
fn initiator_recv_status_alive_pauses_in_awaiting_alive_decision() {
    // On 'alive', the machine emits StatusAlive and transitions to
    // AwaitingAliveDecision. It does NOT auto-write 'false' or fail.
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let events = hs.feed_bytes(&build_status(b"alive"));

    let has_alive = events
        .iter()
        .any(|e| matches!(e, HandshakeEvent::StatusAlive { .. }));
    let has_write = events
        .iter()
        .any(|e| matches!(e, HandshakeEvent::WriteBytes(_)));
    assert!(has_alive, "'alive' should produce StatusAlive event");
    assert!(
        !has_write,
        "'alive' must NOT auto-emit WriteBytes before resolve_alive"
    );
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingAliveDecision),
        "state must be AwaitingAliveDecision after 'alive'; got {:?}",
        hs.state()
    );
}

#[test]
fn resolve_alive_accept_true_emits_true_and_continues() {
    // resolve_alive(true) must emit WriteBytes("strue") and transition to
    // AwaitingChallenge (the same state as after status "ok").
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    hs.feed_bytes(&build_status(b"alive"));
    assert!(matches!(hs.state(), HandshakeState::AwaitingAliveDecision));

    let events = hs.resolve_alive(true);

    let write_bytes = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("resolve_alive(true) must emit WriteBytes");

    // Wire: [len:u16][s][true]
    assert_eq!(write_bytes[2], b's', "status tag must be 's'");
    assert_eq!(&write_bytes[3..], b"true", "status body must be 'true'");
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallenge),
        "after accept=true, state must be AwaitingChallenge; got {:?}",
        hs.state()
    );
}

#[test]
fn resolve_alive_accept_false_emits_false_and_fails() {
    // resolve_alive(false) must emit WriteBytes("sfalse") and transition to
    // Failed(ConnectionAliveDeclined).
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    hs.feed_bytes(&build_status(b"alive"));

    let events = hs.resolve_alive(false);

    let write_bytes = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("resolve_alive(false) must emit WriteBytes");

    assert_eq!(write_bytes[2], b's', "status tag must be 's'");
    assert_eq!(&write_bytes[3..], b"false", "status body must be 'false'");
    assert!(
        matches!(
            hs.state(),
            HandshakeState::Failed(DistError::ConnectionAliveDeclined)
        ),
        "after accept=false, state must be Failed(ConnectionAliveDeclined); got {:?}",
        hs.state()
    );
}

#[test]
fn resolve_alive_accept_true_can_continue_full_handshake() {
    // After resolve_alive(true) the handshake continues normally through
    // recv_challenge -> send_challenge_reply -> recv_challenge_ack -> Complete.
    let cookie = "testcookie";
    let initiator_challenge: u32 = 42;
    let acceptor_challenge: u32 = 88;
    let acceptor_creation: u32 = 5;

    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        initiator_challenge,
    );

    // Receive "alive" -> pause
    hs.feed_bytes(&build_status(b"alive"));
    // Claim the existing connection
    hs.resolve_alive(true);
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallenge),
        "should be AwaitingChallenge after resolve_alive(true)"
    );

    // Continue: recv_challenge
    let challenge_frame = build_send_challenge(
        DFlags::default().bits(),
        acceptor_challenge,
        acceptor_creation,
        "peer@host",
    );
    let events = hs.feed_bytes(&challenge_frame);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::WriteBytes(_))),
        "should emit WriteBytes(challenge_reply) after recv_challenge"
    );
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeAck));

    // recv_challenge_ack
    let ack_digest = test_digest(cookie, initiator_challenge);
    let ack_frame = build_challenge_ack(&ack_digest);
    let events = hs.feed_bytes(&ack_frame);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::HandshakeComplete { .. })),
        "should emit HandshakeComplete"
    );
    assert!(matches!(hs.state(), HandshakeState::Complete));
}

#[test]
fn resolve_alive_out_of_state_is_no_op() {
    // Calling resolve_alive when NOT in AwaitingAliveDecision must return empty
    // events and leave state unchanged.
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    // State is AwaitingStatus at this point.
    let events = hs.resolve_alive(true);
    assert!(
        events.is_empty(),
        "resolve_alive out of state must return empty events"
    );
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingStatus),
        "state must be unchanged"
    );
}

// ---------------------------------------------------------------------------
// Multiple frames split at frame boundary
// ---------------------------------------------------------------------------

#[test]
fn acceptor_full_handshake_partial_delivery() {
    // Accept handshake but deliver send_name one byte at a time.
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let cookie = "testcookie";
    let acceptor_challenge: u32 = 77;
    let initiator_challenge: u32 = 55;
    let initiator_creation: u32 = 9;

    let mut hs = Handshake::with_accept_challenge(local, cookie, acceptor_challenge);

    let send_name = build_send_name(
        DFlags::default().bits(),
        initiator_creation,
        "initiator@host",
    );

    // Feed one byte at a time: nothing is emitted until the final byte
    // completes the frame.
    let (last, prefix) = send_name.split_last().expect("non-empty frame");
    for (i, &b) in prefix.iter().enumerate() {
        let evs = hs.feed_bytes(&[b]);
        assert!(evs.is_empty(), "byte {i} emitted early: {evs:?}");
    }

    // The final byte yields WriteBytes(status) then WriteBytes(challenge).
    let events = hs.feed_bytes(&[*last]);
    assert!(
        matches!(
            events.as_slice(),
            [HandshakeEvent::WriteBytes(status), HandshakeEvent::WriteBytes(challenge)]
                if status.get(2) == Some(&b's') && challenge.get(2) == Some(&b'N')
        ),
        "should emit status then challenge after the full frame; got {events:?}"
    );
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallengeReply),
        "should be AwaitingChallengeReply"
    );

    // Now send the challenge reply normally.
    let reply_digest = test_digest(cookie, acceptor_challenge);
    let reply_frame = build_challenge_reply(initiator_challenge, &reply_digest);
    let events = hs.feed_bytes(&reply_frame);
    assert!(
        matches!(
            events.as_slice(),
            [HandshakeEvent::WriteBytes(ack), HandshakeEvent::HandshakeComplete { .. }]
                if ack.get(2) == Some(&b'a')
        ),
        "should emit ack then HandshakeComplete; got {events:?}"
    );

    assert!(matches!(hs.state(), HandshakeState::Complete));
    let conn = hs.into_connection();
    assert!(conn.is_ok());
}

// ---------------------------------------------------------------------------
// Feed bytes stops processing after terminal state
// ---------------------------------------------------------------------------

#[test]
fn feed_bytes_stops_after_failed() {
    // After a terminal failure, further feed_bytes calls should return empty.
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    // Trigger failure with nok.
    hs.feed_bytes(&build_status(b"nok"));
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));

    // More bytes should produce no events.
    let events = hs.feed_bytes(&build_status(b"ok"));
    assert!(
        events.is_empty(),
        "failed state should not process more frames"
    );
}

// ---------------------------------------------------------------------------
// Test: DFLAG_MANDATORY_25_DIGEST expansion in negotiated flags
// ---------------------------------------------------------------------------

/// A peer that sends only `DFLAG_MANDATORY_25_DIGEST` (without the
/// individual MANDATORY_DFLAGS_25 bits set explicitly) must produce a
/// negotiated flag set that includes `DFLAG_BIG_CREATION` -- one of the
/// bits bundled by the shorthand.
///
/// This tests the `expand_mandatory_25_flag` normalization that mirrors
/// `dist_util.erl:expand_mandatory_25_flag/1` and `dist.hrl:MANDATORY_DFLAGS_25`.
#[test]
fn mandatory_25_digest_expands_before_negotiation() {
    let cookie = "expandcookie";

    // Peer flags: the MANDATORY_25_DIGEST shorthand plus the post-25
    // mandatory bits it does not cover (UnlinkId, V4Nc); Handshake23, which
    // the shorthand covers, is also set explicitly. BigCreation is NOT set
    // explicitly; it must appear in the negotiated set via expansion.
    let initiator_dflags = DFlags::from_bits(
        DFlag::Mandatory25Digest.bits()
            | DFlag::Handshake23.bits()
            | DFlag::UnlinkId.bits()
            | DFlag::V4Nc.bits(),
    );

    let init_id = HandshakeIdentity::new(
        node("init@host"),
        1,
        HandshakeRole::Initiator,
        initiator_dflags,
    );
    let acc_id = local_identity("acc@host", 2, HandshakeRole::Acceptor);

    let (mut initiator, init_bytes) =
        Handshake::with_initiate_challenge(init_id, node("acc@host"), cookie, 2, 0x1234_5678);
    let mut acceptor = Handshake::with_accept_challenge(acc_id, cookie, 0x8765_4321);

    // Drive the handshake to completion.
    let acc_events = acceptor.feed_bytes(&init_bytes);
    let mut acc_write: Vec<u8> = Vec::new();
    for e in &acc_events {
        if let HandshakeEvent::WriteBytes(b) = e {
            acc_write.extend_from_slice(b);
        }
    }

    let init_events = initiator.feed_bytes(&acc_write);
    let mut init_write: Vec<u8> = Vec::new();
    for e in &init_events {
        if let HandshakeEvent::WriteBytes(b) = e {
            init_write.extend_from_slice(b);
        }
    }

    let acc_events2 = acceptor.feed_bytes(&init_write);
    let mut acc_write2: Vec<u8> = Vec::new();
    let mut acceptor_negotiated: Option<DFlags> = None;
    for e in &acc_events2 {
        if let HandshakeEvent::WriteBytes(b) = e {
            acc_write2.extend_from_slice(b);
        }
        if let HandshakeEvent::HandshakeComplete {
            negotiated_flags, ..
        } = e
        {
            acceptor_negotiated = Some(*negotiated_flags);
        }
    }

    let neg = acceptor_negotiated.expect("acceptor HandshakeComplete not emitted");

    // Deliver the acceptor's final challenge_ack so the initiator completes
    // too; its own negotiated set expands its local shorthand the same way.
    let initiator_negotiated = initiator
        .feed_bytes(&acc_write2)
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::HandshakeComplete {
                negotiated_flags, ..
            } => Some(*negotiated_flags),
            _ => None,
        })
        .expect("initiator HandshakeComplete not emitted");
    assert_eq!(
        initiator_negotiated, neg,
        "both sides must negotiate the same flag set"
    );

    // BigCreation is in the MANDATORY_DFLAGS_25 expansion set (0x40000) and
    // also in DFlags::default() (both sides set it).  A peer that only sets
    // MANDATORY_25_DIGEST must have BigCreation treated as implicitly present
    // after expansion, so the AND with our local flags includes it.
    assert!(
        neg.contains(DFlag::BigCreation),
        "BigCreation must be negotiated when peer sends only MANDATORY_25_DIGEST; \
         negotiated = {neg:?}"
    );

    // NewFunTags (0x80) is also in the expansion set and in DFlags::default().
    assert!(
        neg.contains(DFlag::NewFunTags),
        "NewFunTags must be negotiated when peer sends only MANDATORY_25_DIGEST; \
         negotiated = {neg:?}"
    );
}

// ---------------------------------------------------------------------------
// Typed handshake errors: EarlyStatus, ChallengeReplyMismatch,
// FlagNegotiationFailed
// ---------------------------------------------------------------------------

/// Feed a status frame with an unknown body; assert EarlyStatus is emitted.
#[test]
fn initiator_early_status_unknown_body() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    // Feed a status with an unrecognised body.
    let events = hs.feed_bytes(&build_status(b"weird_status"));

    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::EarlyStatus { status }
            if status == b"weird_status"
        )),
        "expected EarlyStatus with 'weird_status' bytes; got {events:?}"
    );
    // A Closed event must also follow.
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. })),
        "expected Closed event alongside EarlyStatus; got {events:?}"
    );
    assert!(
        matches!(hs.state(), HandshakeState::Failed(_)),
        "handshake must be Failed after EarlyStatus"
    );
}

/// Feed a recv_challenge_reply with the wrong digest (acceptor side);
/// assert the exact terminal sequence: ChallengeReplyMismatch, then
/// AuthFailed(ChallengeReply), then Closed(BadCookieDigest).
#[test]
fn acceptor_challenge_reply_mismatch() {
    let acceptor_challenge: u32 = 0xDEAD_BEEF;
    let mut hs = Handshake::with_accept_challenge(
        local_identity("acc@host", 2, HandshakeRole::Acceptor),
        "goodcookie",
        acceptor_challenge,
    );

    // Feed a valid send_name from the initiator.
    let init_flags = DFlags::default().bits();
    let send_name = build_send_name(init_flags, 1, "init@host");
    let _ = hs.feed_bytes(&send_name);

    // Now feed a challenge_reply with a wrong digest (all-zero instead of real MD5).
    let wrong_digest = [0u8; 16];
    let init_challenge: u32 = 0x1234;
    let reply = build_challenge_reply(init_challenge, &wrong_digest);
    let events = hs.feed_bytes(&reply);

    assert!(
        matches!(
            events.as_slice(),
            [
                HandshakeEvent::ChallengeReplyMismatch,
                HandshakeEvent::AuthFailed {
                    stage: AuthStage::ChallengeReply
                },
                HandshakeEvent::Closed {
                    reason: CloseReason::ProtocolError(err)
                },
            ] if matches!(**err, DistError::BadCookieDigest)
        ),
        "expected ChallengeReplyMismatch, AuthFailed(ChallengeReply), Closed(BadCookieDigest); \
         got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

/// Debug output of the mismatch event must not expose the compared digest
/// values: the expected digest is derived from the cookie, so printing it
/// would let the holder of a challenge verify cookie guesses offline.
#[test]
fn challenge_reply_mismatch_debug_omits_digests() {
    let acceptor_challenge: u32 = 0xABCD_EF01;
    let mut hs = Handshake::with_accept_challenge(
        local_identity("acc@host", 2, HandshakeRole::Acceptor),
        "goodcookie",
        acceptor_challenge,
    );

    let send_name = build_send_name(DFlags::default().bits(), 1, "init@host");
    let _ = hs.feed_bytes(&send_name);

    let wrong_digest = [0x5Au8; 16];
    let reply = build_challenge_reply(0x1234, &wrong_digest);
    let events = hs.feed_bytes(&reply);

    let mismatch = events
        .iter()
        .find(|e| matches!(e, HandshakeEvent::ChallengeReplyMismatch))
        .expect("expected ChallengeReplyMismatch");

    let debug = format!("{mismatch:?}");
    let expected_debug = format!("{:?}", test_digest("goodcookie", acceptor_challenge));
    let received_debug = format!("{wrong_digest:?}");
    assert!(
        !debug.contains(&expected_debug),
        "Debug must not carry the expected digest, got: {debug}"
    );
    assert!(
        !debug.contains(&received_debug),
        "Debug must not carry the received digest, got: {debug}"
    );
}

/// Feed a recv_challenge with a missing mandatory flag (initiator side);
/// assert both MissingMandatoryFlag and FlagNegotiationFailed are emitted.
#[test]
fn initiator_flag_negotiation_failed() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        99,
    );
    hs.feed_bytes(&build_status(b"ok"));

    // Peer flags without Handshake23 (clear the digest too -- it would
    // otherwise re-assert Handshake23 via expansion).
    let bad_flags = DFlags::default()
        .clear(DFlag::Handshake23)
        .clear(DFlag::Mandatory25Digest)
        .bits();
    let challenge_frame = build_send_challenge(bad_flags, 1, 1, "peer@host");
    let events = hs.feed_bytes(&challenge_frame);

    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::MissingMandatoryFlag {
                flag: DFlag::Handshake23
            }
        )),
        "expected MissingMandatoryFlag(Handshake23); got {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::FlagNegotiationFailed {
                missing: DFlag::Handshake23,
                ..
            }
        )),
        "expected FlagNegotiationFailed(Handshake23); got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

/// Feed a send_name with a missing mandatory flag (acceptor side);
/// assert both MissingMandatoryFlag and FlagNegotiationFailed are emitted.
#[test]
fn acceptor_flag_negotiation_failed() {
    let local = local_identity("acc@host", 2, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 1);

    let bad_flags = DFlags::default().clear(DFlag::UnlinkId).bits();
    let send_name = build_send_name(bad_flags, 1, "init@host");
    let events = hs.feed_bytes(&send_name);

    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::MissingMandatoryFlag {
                flag: DFlag::UnlinkId
            }
        )),
        "expected MissingMandatoryFlag(UnlinkId); got {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::FlagNegotiationFailed {
                missing: DFlag::UnlinkId,
                ..
            }
        )),
        "expected FlagNegotiationFailed(UnlinkId); got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// Framing::Packet4 (TLS dist) full self-loop round trip
// ---------------------------------------------------------------------------

/// Drive a full initiator <-> acceptor handshake using [`Framing::Packet4`]
/// (the wire framing OTP `inet_tls_dist` uses; see
/// `lib/ssl/src/inet_tls_dist.erl:657,369`). The randomness in
/// `gen_challenge()` is fine here -- we are not comparing against a fixed
/// oracle, only proving the two sides talk to each other end-to-end with
/// 4-byte length-prefix framing. This is cheap insurance against the
/// framing decode and encode sides drifting from each other; the realotp
/// test covers the live differential against a real OTP node separately.
#[test]
fn packet4_self_loop_round_trip() {
    use erly_dist::Framing;

    let init_local = local_identity("initiator@host", 1, HandshakeRole::Initiator);
    let acc_local = local_identity("acceptor@host", 2, HandshakeRole::Acceptor);
    let cookie = "tls_round_trip_cookie";
    let peer_name = NodeName::parse("acceptor@host").expect("parse acceptor name");

    let (mut hs_init, initial_bytes) =
        Handshake::initiate(init_local, peer_name.clone(), cookie, 1, Framing::Packet4);
    let mut hs_acc = Handshake::accept(acc_local, cookie, Framing::Packet4);

    // Sanity: initiator's first frame should carry a 4-byte length prefix.
    assert!(
        initial_bytes.len() >= 4,
        "initial_bytes large enough for 4-byte prefix"
    );
    let decoded_len = u32::from_be_bytes(initial_bytes[..4].try_into().expect("4 bytes")) as usize;
    assert_eq!(
        decoded_len + 4,
        initial_bytes.len(),
        "Packet4 prefix should declare body length excluding the prefix itself"
    );

    // Drive the dialogue: feed each side's WriteBytes into the other until
    // both observe HandshakeComplete. Cap iterations to fail loud on a stall.
    let mut to_acc: Vec<u8> = initial_bytes;
    let mut to_init: Vec<u8> = Vec::new();
    let mut init_done = false;
    let mut acc_done = false;

    for _ in 0..16 {
        if !to_acc.is_empty() {
            let events = hs_acc.feed_bytes(&to_acc);
            to_acc.clear();
            for event in events {
                match event {
                    HandshakeEvent::WriteBytes(bytes) => to_init.extend_from_slice(&bytes),
                    HandshakeEvent::HandshakeComplete { .. } => acc_done = true,
                    other => panic!("acceptor unexpected event: {other:?}"),
                }
            }
        }
        if !to_init.is_empty() {
            let events = hs_init.feed_bytes(&to_init);
            to_init.clear();
            for event in events {
                match event {
                    HandshakeEvent::WriteBytes(bytes) => to_acc.extend_from_slice(&bytes),
                    HandshakeEvent::HandshakeComplete { .. } => init_done = true,
                    other => panic!("initiator unexpected event: {other:?}"),
                }
            }
        }
        if init_done && acc_done {
            break;
        }
    }

    assert!(init_done, "initiator should reach HandshakeComplete");
    assert!(acc_done, "acceptor should reach HandshakeComplete");
    assert!(matches!(hs_init.state(), HandshakeState::Complete));
    assert!(matches!(hs_acc.state(), HandshakeState::Complete));
}

// ---------------------------------------------------------------------------
// DFlags::default() includes dist-monitor flags
// ---------------------------------------------------------------------------

#[test]
fn default_flags_include_dist_monitor() {
    // DFLAG_DIST_MONITOR (0x08) and DFLAG_DIST_MONITOR_NAME (0x20) are in
    // OTP's DFLAG_DIST_HOPEFULLY and therefore in DFLAG_DIST_DEFAULT.
    // the codec already decodes MonitorP/DemonitorP/MonitorPExit DOPs;
    // not advertising these flags means peers will never send monitor signals.
    //
    // References:
    //   dist.h:33  DFLAG_DIST_MONITOR       = 0x08
    //   dist.h:35  DFLAG_DIST_MONITOR_NAME  = 0x20
    //   dist.h:105-111 DFLAG_DIST_HOPEFULLY includes both
    let flags = DFlags::default();
    assert!(
        flags.contains(DFlag::DistMonitor),
        "DFlags::default() must include DFLAG_DIST_MONITOR (0x08)"
    );
    assert!(
        flags.contains(DFlag::DistMonitorName),
        "DFlags::default() must include DFLAG_DIST_MONITOR_NAME (0x20)"
    );
}

#[test]
fn dist_monitor_flag_bits_match_otp_defines() {
    // Verify the raw bit values match the dist.h defines exactly.
    assert_eq!(
        DFlag::DistMonitor.bits(),
        0x08,
        "DFLAG_DIST_MONITOR must be 0x08"
    );
    assert_eq!(
        DFlag::DistMonitorName.bits(),
        0x20,
        "DFLAG_DIST_MONITOR_NAME must be 0x20"
    );
}

// ---------------------------------------------------------------------------
// typed DistError variants for nok / not_allowed / alive status
// Each test asserts the specific typed variant, not BadFraming { reason }.
// ---------------------------------------------------------------------------

/// Receiving "nok" must produce a Closed event carrying
/// DistError::PeerStatusNok, not BadFraming.
#[test]
fn initiator_recv_status_nok_typed_error() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let events = hs.feed_bytes(&build_status(b"nok"));
    let closed = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::Closed { reason } => Some(reason),
            _ => None,
        })
        .expect("Closed event must be emitted on nok status");
    match closed {
        CloseReason::ProtocolError(err) => match err.as_ref() {
            DistError::PeerStatusNok => {}
            other => panic!("expected DistError::PeerStatusNok for 'nok' status, got {other:?}"),
        },
        other => panic!("expected ProtocolError, got {other:?}"),
    }
    assert!(matches!(
        hs.state(),
        HandshakeState::Failed(DistError::PeerStatusNok)
    ));
}

/// Receiving "not_allowed" must produce a Closed event carrying
/// DistError::PeerStatusNotAllowed, not BadFraming.
#[test]
fn initiator_recv_status_not_allowed_typed_error() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let events = hs.feed_bytes(&build_status(b"not_allowed"));
    let closed = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::Closed { reason } => Some(reason),
            _ => None,
        })
        .expect("Closed event must be emitted on not_allowed status");
    match closed {
        CloseReason::ProtocolError(err) => match err.as_ref() {
            DistError::PeerStatusNotAllowed => {}
            other => panic!(
                "expected DistError::PeerStatusNotAllowed for 'not_allowed' status, got {other:?}"
            ),
        },
        other => panic!("expected ProtocolError, got {other:?}"),
    }
    assert!(matches!(
        hs.state(),
        HandshakeState::Failed(DistError::PeerStatusNotAllowed)
    ));
}

/// Receiving "alive" and then calling resolve_alive(false) must produce
/// Failed(ConnectionAliveDeclined) with a "sfalse" WriteBytes reply.
#[test]
fn initiator_recv_status_alive_typed_error() {
    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let events = hs.feed_bytes(&build_status(b"alive"));
    // StatusAlive event must fire; no WriteBytes yet (machine is paused).
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::StatusAlive { .. })),
        "alive status must emit StatusAlive"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::WriteBytes(_))),
        "alive must NOT auto-emit WriteBytes before resolve_alive"
    );
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingAliveDecision),
        "state must be AwaitingAliveDecision, got {:?}",
        hs.state()
    );

    // Now decline: resolve_alive(false) emits "sfalse" and transitions to
    // Failed(ConnectionAliveDeclined).
    let resolve_events = hs.resolve_alive(false);
    let write = resolve_events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("resolve_alive(false) must emit WriteBytes");
    assert_eq!(&write[3..], b"false", "decline reply must be 'false'");
    assert!(
        matches!(
            hs.state(),
            HandshakeState::Failed(DistError::ConnectionAliveDeclined)
        ),
        "resolve_alive(false) must land in Failed(ConnectionAliveDeclined), got {:?}",
        hs.state()
    );
}

// ---------------------------------------------------------------------------
// correctness-bound cap on handshake frame length
// A Packet4 length prefix can claim up to ~4 GB.  The state machine must
// reject oversized declared lengths with a typed error instead of buffering.
// This mirrors the post-handshake MAX_FRAME_LEN guard in Connection.
// ---------------------------------------------------------------------------

/// Feed a handshake frame header (Packet4) claiming a length above the
/// handshake cap; assert the typed HandshakeFrameTooLarge error is returned
/// without attempting the large allocation.
#[test]
fn feed_bytes_rejects_oversized_handshake_frame_length() {
    use erly_dist::Framing;

    // Use Packet4 framing so we can express lengths up to u32::MAX.
    let local = local_identity("local@host", 1, HandshakeRole::Initiator);
    let peer_name = node("peer@host");
    // Build via the public Handshake::initiate to get a Packet4 initiator.
    let (mut hs, _) =
        erly_dist::Handshake::initiate(local, peer_name, "cookie", 0, Framing::Packet4);

    // Feed a status OK to advance to AwaitingChallenge.
    // Status frames in Packet4: [len:u32][s][ok]
    let mut status_frame = vec![0u8, 0, 0, 3]; // length = 3
    status_frame.push(b's');
    status_frame.extend_from_slice(b"ok");
    hs.feed_bytes(&status_frame);

    // Now feed only a Packet4 length prefix declaring 64 KiB + 1, one byte
    // over the 64 KiB handshake cap. No body follows: the cap check fires on
    // the declared length before any body is buffered.
    let oversized_len: u32 = 64 * 1024 + 1;
    let events = hs.feed_bytes(&oversized_len.to_be_bytes());

    let has_too_large = events.iter().any(|e| {
        if let HandshakeEvent::Closed {
            reason: CloseReason::ProtocolError(err),
        } = e
        {
            matches!(
                err.as_ref(),
                DistError::HandshakeFrameTooLarge {
                    len: 65_537,
                    max: 65_536
                }
            )
        } else {
            false
        }
    });
    assert!(
        has_too_large,
        "oversized handshake frame length must produce HandshakeFrameTooLarge; got {events:?}"
    );
    assert!(
        matches!(hs.state(), HandshakeState::Failed(_)),
        "state must be Failed after oversized frame"
    );
}

// ---------------------------------------------------------------------------
// acceptor sends not_allowed before closing on missing mandatory flags
// OTP dist_util.erl ~282-294: when OtherStarted=true and mandatory flags are
// missing, send_status(HSData, not_allowed) before shutdown.
// The acceptor path always has the initiator as the sender (OtherStarted=true).
// ---------------------------------------------------------------------------

/// When the acceptor detects missing mandatory flags in the initiator's
/// send_name, it must emit WriteBytes carrying the `not_allowed` status
/// frame BEFORE the failure events. This pins the local event order an
/// adapter acts on (write the status, then tear down); whether the bytes
/// reach the initiator is a transport property tested by the adapters.
///
/// Verifies OTP dist_util.erl ~282-294: `send_status(HSData, not_allowed)`
/// when `OtherStarted` is true and mandatory flags are missing.
#[test]
fn acceptor_missing_mandatory_flag_sends_not_allowed_before_failure() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 1);

    // Initiator flags missing DFLAG_UNLINK_ID (a mandatory flag).
    let bad_flags = DFlags::default().clear(DFlag::UnlinkId).bits();
    let send_name = build_send_name(bad_flags, 9, "initiator@host");
    let events = hs.feed_bytes(&send_name);

    // A WriteBytes event must carry the complete "not_allowed" status frame:
    // [len:u16][s][not_allowed].
    let not_allowed = build_status(b"not_allowed");
    let write_pos = events
        .iter()
        .position(|e| matches!(e, HandshakeEvent::WriteBytes(bytes) if *bytes == not_allowed))
        .unwrap_or_else(|| {
            panic!(
                "acceptor must emit WriteBytes with 'not_allowed' status when mandatory flags \
                 missing; got events: {events:?}"
            )
        });

    // WriteBytes(not_allowed) must appear BEFORE the failure events.
    let failure_pos = events
        .iter()
        .position(|e| {
            matches!(
                e,
                HandshakeEvent::MissingMandatoryFlag { .. }
                    | HandshakeEvent::FlagNegotiationFailed { .. }
            )
        })
        .expect("MissingMandatoryFlag or FlagNegotiationFailed must fire");
    assert!(
        write_pos < failure_pos,
        "WriteBytes(not_allowed) must precede the failure events; \
         write_pos={write_pos}, failure_pos={failure_pos}"
    );

    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

// ---------------------------------------------------------------------------
// into_connection_with_remainder preserves post-handshake bytes
// ---------------------------------------------------------------------------

/// `into_connection_with_remainder` must return buffered bytes that arrived
/// alongside the final `challenge_ack` frame.
///
/// Scenario: a post-handshake dist tick frame [0,0,0,0] is pipelined in the
/// same delivery as `challenge_ack`.  The state machine transitions to
/// `Complete` after consuming the ack, but the extra bytes remain in its
/// internal buffer.  `into_connection_with_remainder` must return those bytes
/// so the caller can feed them into the `Connection` instead of discarding
/// them silently.
///
/// Fail-when-reverted: if the implementation reverts to `into_connection`
/// (which drops the buffer), `remainder.len()` would be 0 and the assert
/// below would fail.
#[test]
fn into_connection_with_remainder_returns_buffered_bytes() {
    let cookie = "testcookie";
    let initiator_challenge: u32 = 42;
    let acceptor_challenge: u32 = 99;
    let acceptor_creation: u32 = 7;

    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        initiator_challenge,
    );

    hs.feed_bytes(&build_status(b"ok"));
    hs.feed_bytes(&build_send_challenge(
        DFlags::default().bits(),
        acceptor_challenge,
        acceptor_creation,
        "peer@host",
    ));

    // Build challenge_ack.
    let ack_digest = test_digest(cookie, initiator_challenge);
    let ack_frame = build_challenge_ack(&ack_digest);

    // A post-handshake tick pipelined immediately after challenge_ack: a
    // zero-length frame, i.e. just a 4-byte length prefix of zero.
    let tick_frame: &[u8] = &[0u8, 0, 0, 0];

    // Deliver both in the same feed_bytes call, simulating TCP coalescing.
    let mut combined = ack_frame.clone();
    combined.extend_from_slice(tick_frame);

    let events = hs.feed_bytes(&combined);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::HandshakeComplete { .. })),
        "HandshakeComplete should fire; got {events:?}"
    );
    assert!(matches!(hs.state(), HandshakeState::Complete));

    let (_, remainder) = hs
        .into_connection_with_remainder()
        .expect("handshake is Complete");

    assert_eq!(
        remainder, tick_frame,
        "remainder must contain the pipelined post-handshake bytes; got {remainder:?}"
    );
}

/// `into_connection_with_remainder` returns an empty remainder when no bytes
/// were buffered beyond the final handshake frame.
#[test]
fn into_connection_with_remainder_empty_when_no_extra_bytes() {
    let cookie = "testcookie";
    let initiator_challenge: u32 = 42;
    let acceptor_challenge: u32 = 99;
    let acceptor_creation: u32 = 7;

    let (mut hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        cookie,
        1,
        initiator_challenge,
    );

    hs.feed_bytes(&build_status(b"ok"));
    hs.feed_bytes(&build_send_challenge(
        DFlags::default().bits(),
        acceptor_challenge,
        acceptor_creation,
        "peer@host",
    ));
    let ack_digest = test_digest(cookie, initiator_challenge);
    hs.feed_bytes(&build_challenge_ack(&ack_digest));

    assert!(matches!(hs.state(), HandshakeState::Complete));

    let (_, remainder) = hs
        .into_connection_with_remainder()
        .expect("handshake is Complete");

    assert!(
        remainder.is_empty(),
        "no extra bytes were fed; remainder must be empty, got {remainder:?}"
    );
}

/// `into_connection_with_remainder` returns `Err` when the handshake is not
/// yet complete, boxing the `Handshake` so the caller can continue feeding bytes.
#[test]
fn into_connection_with_remainder_returns_err_when_incomplete() {
    let (hs, _) = Handshake::with_initiate_challenge(
        local_identity("local@host", 1, HandshakeRole::Initiator),
        node("peer@host"),
        "cookie",
        1,
        42,
    );
    let Err(mut hs) = hs.into_connection_with_remainder() else {
        panic!("incomplete handshake must return Err from into_connection_with_remainder");
    };
    assert!(matches!(hs.state(), HandshakeState::AwaitingStatus));

    // The returned handshake resumes where it stopped.
    let events = hs.feed_bytes(&build_status(b"ok"));
    assert!(events.is_empty(), "status ok emits nothing; got {events:?}");
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallenge));
}

// ---------------------------------------------------------------------------
// expand_mandatory_25_flag applied before intersection
// (manual acceptor path -- unit test at the codec level)
// ---------------------------------------------------------------------------

/// The local side also requires expand_mandatory_25_flag before the AND.
///
/// The local (initiator) mask below sets `DFLAG_MANDATORY_25_DIGEST` but
/// explicitly clears two of the individual mandatory-25 flags
/// (`EXTENDED_REFERENCES`, `FUN_TAGS`): a word that only the expansion can
/// normalise. The peer sends those individual bits explicitly, without the
/// digest shorthand, so peer-side expansion has no effect on them: their
/// presence in the negotiated set can only come from expanding the LOCAL
/// word before the intersection.
///
/// Fail-when-reverted: if only peer bits are expanded in negotiated_flags(),
/// the peer's explicit bits are AND-ed away by the un-expanded local word and
/// both asserts fail.
#[test]
fn expand_mandatory_25_applied_to_local_side_before_intersection() {
    let cookie = "localexpandcookie";

    let local_flags = DFlags::default()
        .clear(DFlag::ExtendedReferences)
        .clear(DFlag::FunTags);
    assert!(
        local_flags.contains(DFlag::Mandatory25Digest),
        "premise: the local mask must keep the digest shorthand for the expansion to act on"
    );
    assert!(
        !local_flags.contains(DFlag::ExtendedReferences) && !local_flags.contains(DFlag::FunTags),
        "premise: the individual bits must be absent from the un-expanded local word"
    );
    let local_id = HandshakeIdentity::new(
        NodeName::parse("local@host").expect("valid node name"),
        1,
        HandshakeRole::Initiator,
        local_flags,
    );

    // Peer (acceptor) sends the individual mandatory-25 flags explicitly,
    // without the digest shorthand.  This simulates an OTP-23/24 peer that
    // has the individual bits in DFLAG_DIST_DEFAULT rather than the digest.
    // The peer does NOT set DFLAG_MANDATORY_25_DIGEST so expand_mandatory_25_flag
    // on the peer side has no effect -- the individual bits must survive via
    // local-side expansion.
    const EXTENDED_REFERENCES: u64 = 0x04; // DFLAG_EXTENDED_REFERENCES
    const FUN_TAGS: u64 = 0x10; // DFLAG_FUN_TAGS
    const EXTENDED_PIDS_PORTS: u64 = 0x100; // DFLAG_EXTENDED_PIDS_PORTS
    const EXPORT_PTR_TAG: u64 = 0x200; // DFLAG_EXPORT_PTR_TAG
    const BIT_BINARIES: u64 = 0x400; // DFLAG_BIT_BINARIES
    const NEW_FLOATS: u64 = 0x800; // DFLAG_NEW_FLOATS
    const UTF8_ATOMS: u64 = 0x10000; // DFLAG_UTF8_ATOMS
    const MAP_TAG: u64 = 0x20000; // DFLAG_MAP_TAG

    let peer_flags_with_individual_bits: u64 = EXTENDED_REFERENCES
        | FUN_TAGS
        | DFlag::NewFunTags.bits()
        | EXTENDED_PIDS_PORTS
        | EXPORT_PTR_TAG
        | BIT_BINARIES
        | NEW_FLOATS
        | UTF8_ATOMS
        | MAP_TAG
        | DFlag::BigCreation.bits()
        | DFlag::Handshake23.bits()
        | DFlag::UnlinkId.bits()
        | DFlag::V4Nc.bits()
        | DFlag::DistHdrAtomCache.bits();

    let peer_name = node("peer@host");
    let (mut hs, _) = Handshake::with_initiate_challenge(local_id, peer_name, cookie, 1, 0x4321);

    hs.feed_bytes(&build_status(b"ok"));

    let challenge_frame =
        build_send_challenge(peer_flags_with_individual_bits, 0x9999, 3, "peer@host");
    let _events = hs.feed_bytes(&challenge_frame);

    let ack_digest = test_digest(cookie, 0x4321);
    let ack_frame = build_challenge_ack(&ack_digest);
    let events = hs.feed_bytes(&ack_frame);

    let negotiated = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::HandshakeComplete {
                negotiated_flags, ..
            } => Some(*negotiated_flags),
            _ => None,
        })
        .expect("HandshakeComplete should fire");

    assert!(
        negotiated.bits() & EXTENDED_REFERENCES != 0,
        "DFLAG_EXTENDED_REFERENCES (0x04) must be in the negotiated set: \
         absent from the raw local word, so only local-side expansion recovers it; \
         negotiated = {negotiated:?}"
    );
    assert!(
        negotiated.bits() & FUN_TAGS != 0,
        "DFLAG_FUN_TAGS (0x10) must be in the negotiated set; \
         negotiated = {negotiated:?}"
    );
}

/// A peer that sends only `DFLAG_MANDATORY_25_DIGEST` (without the individual
/// flags) must have those flags expanded before the local & peer AND is applied.
/// This is the state-machine path; the blocking adapter's manual acceptor
/// applies the peer-side expansion separately.
///
/// This test is distinct from `mandatory_25_digest_expands_before_negotiation`
/// in that it focuses on a PEER that ONLY sends the digest shorthand -- no
/// individual mandatory-25 flags at all -- and verifies the negotiated set
/// includes individual flags like `BigCreation`.
///
/// Fail-when-reverted: if `expand_mandatory_25_flag` is not applied before the
/// AND in `negotiated_flags()`, the individual bits would be absent from the
/// peer's raw flag set and would be AND-ed away.
#[test]
fn expand_mandatory_25_applied_before_intersection_state_machine() {
    let cookie = "cookiex";

    // Peer sends only the MANDATORY_25_DIGEST shorthand plus the post-25
    // mandatory bits it does not cover (UnlinkId, V4Nc), so mandatory-flag
    // validation passes; Handshake23, which the shorthand covers, is also
    // set explicitly. BigCreation is NOT set explicitly: it must appear via
    // expansion.
    let peer_flags_raw = DFlag::Mandatory25Digest.bits()
        | DFlag::Handshake23.bits()
        | DFlag::UnlinkId.bits()
        | DFlag::V4Nc.bits();

    let local_id = local_identity("local@host", 1, HandshakeRole::Initiator);
    let peer_name = node("peer@host");

    let (mut hs, _) = Handshake::with_initiate_challenge(local_id, peer_name, cookie, 1, 0x1234);

    hs.feed_bytes(&build_status(b"ok"));

    let challenge_frame = build_send_challenge(peer_flags_raw, 0x5678, 3, "peer@host");
    let _events = hs.feed_bytes(&challenge_frame);
    // State machine proceeds to AwaitingChallengeAck (peer flags are valid
    // after expansion; UnlinkId and V4Nc are present).

    // Now feed the ack to reach Complete.
    let ack_digest = test_digest(cookie, 0x1234);
    let ack_frame = build_challenge_ack(&ack_digest);
    let events = hs.feed_bytes(&ack_frame);

    let negotiated = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::HandshakeComplete {
                negotiated_flags, ..
            } => Some(*negotiated_flags),
            _ => None,
        })
        .expect("HandshakeComplete should fire");

    assert!(
        negotiated.contains(DFlag::BigCreation),
        "BigCreation (in MANDATORY_DFLAGS_25 expansion set) must be present \
         in the negotiated flags when peer sends only MANDATORY_25_DIGEST; \
         negotiated = {negotiated:?}"
    );
}

// ---------------------------------------------------------------------------
// Acceptor up_pending simultaneous-connect path
// Reference: dist_util.erl mark_pending/1 ~326-368 (up_pending branch),
//            do_alive/1 ~385-388, recv_status_reply/1 ~1092-1110.
// ---------------------------------------------------------------------------

/// `mark_up_pending` before feeding bytes causes `handle_recv_name` to emit
/// `WriteBytes("salive")` and `AcceptorUpPending` instead of the normal
/// `WriteBytes("ok") + WriteBytes(challenge)`.
///
/// Fail-when-reverted: without `mark_up_pending`, the state machine takes the
/// normal path and emits "ok" + challenge instead of "alive".
#[test]
fn acceptor_mark_up_pending_sends_alive_on_recv_name() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let cookie = "testcookie";
    let acceptor_challenge: u32 = 77;

    let mut hs = Handshake::with_accept_challenge(local, cookie, acceptor_challenge);
    hs.mark_up_pending(); // signal up_pending before feeding any bytes

    let send_name = build_send_name(DFlags::default().bits(), 9, "initiator@host");
    let events = hs.feed_bytes(&send_name);

    // Must emit WriteBytes carrying "alive", not "ok".
    let write_bytes: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .collect();

    assert_eq!(
        write_bytes.len(),
        1,
        "up_pending recv_name must emit exactly one WriteBytes (alive); got {write_bytes:?}"
    );
    // Frame: [len:u16][s][alive]
    assert_eq!(write_bytes[0][2], b's', "tag must be 's'");
    assert_eq!(
        &write_bytes[0][3..],
        b"alive",
        "status body must be 'alive'"
    );

    // Must also emit AcceptorUpPending with the peer info.
    assert!(
        events.iter().any(|e| matches!(
            e,
            HandshakeEvent::AcceptorUpPending { peer }
            if *peer == PeerInfo { name: node("initiator@host"), creation: 9 }
        )),
        "expected AcceptorUpPending with initiator peer; got {events:?}"
    );

    // State must be AwaitingAliveReply.
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingAliveReply),
        "state must be AwaitingAliveReply after up_pending recv_name; got {:?}",
        hs.state()
    );
}

/// In `AwaitingAliveReply`, a `"strue"` reply causes the state machine to
/// emit `WriteBytes(challenge)` and transition to `AwaitingChallengeReply`.
///
/// Fail-when-reverted: without the `AwaitingAliveReply` handler, the state
/// machine would not process the reply frame and would stall.
#[test]
fn acceptor_up_pending_true_reply_emits_challenge_and_continues() {
    let cookie = "testcookie";
    let acceptor_challenge: u32 = 77;
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);

    let mut hs = Handshake::with_accept_challenge(local, cookie, acceptor_challenge);
    hs.mark_up_pending();

    // Drive recv_name -> AwaitingAliveReply.
    hs.feed_bytes(&build_send_name(
        DFlags::default().bits(),
        9,
        "initiator@host",
    ));
    assert!(matches!(hs.state(), HandshakeState::AwaitingAliveReply));

    // Feed "strue" reply.
    let true_frame = build_status(b"true");
    let events = hs.feed_bytes(&true_frame);

    // Must emit WriteBytes containing the challenge.
    let challenge_write = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("'strue' reply must emit WriteBytes(challenge)");

    // Challenge frame: [len:u16][N][Flags:u64][Challenge:u32][Creation:u32][NameLen:u16][Name]
    assert_eq!(challenge_write[2], b'N', "challenge frame tag must be 'N'");
    let ch = u32::from_be_bytes(challenge_write[11..15].try_into().expect("4 bytes"));
    assert_eq!(ch, acceptor_challenge, "challenge value must match");

    // State must be AwaitingChallengeReply.
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallengeReply),
        "state must be AwaitingChallengeReply after 'strue'; got {:?}",
        hs.state()
    );
}

/// In `AwaitingAliveReply`, a `"sfalse"` reply causes the state machine to
/// fail with `PeerAbortedAlive`.
///
/// Fail-when-reverted: without `PeerAbortedAlive`, the error would be
/// untyped or missing.
#[test]
fn acceptor_up_pending_false_reply_fails_with_peer_aborted_alive() {
    let cookie = "testcookie";
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);

    let mut hs = Handshake::with_accept_challenge(local, cookie, 77);
    hs.mark_up_pending();

    hs.feed_bytes(&build_send_name(
        DFlags::default().bits(),
        9,
        "initiator@host",
    ));
    assert!(matches!(hs.state(), HandshakeState::AwaitingAliveReply));

    let false_frame = build_status(b"false");
    let events = hs.feed_bytes(&false_frame);

    // Must emit Closed with ProtocolError(PeerAbortedAlive).
    let closed = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::Closed { reason } => Some(reason),
            _ => None,
        })
        .expect("'sfalse' reply must emit Closed; got {events:?}");
    match closed {
        CloseReason::ProtocolError(err) => match err.as_ref() {
            DistError::PeerAbortedAlive => {}
            other => panic!("expected PeerAbortedAlive, got {other:?}"),
        },
        other => panic!("expected ProtocolError, got {other:?}"),
    }
    assert!(
        matches!(
            hs.state(),
            HandshakeState::Failed(DistError::PeerAbortedAlive)
        ),
        "state must be Failed(PeerAbortedAlive); got {:?}",
        hs.state()
    );
}

/// In `AwaitingAliveReply`, a malformed reply (not "true" or "false") causes
/// the state machine to fail with `BadAliveReply`.
#[test]
fn acceptor_up_pending_malformed_reply_fails_with_bad_alive_reply() {
    let cookie = "testcookie";
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);

    let mut hs = Handshake::with_accept_challenge(local, cookie, 77);
    hs.mark_up_pending();

    hs.feed_bytes(&build_send_name(
        DFlags::default().bits(),
        9,
        "initiator@host",
    ));
    assert!(matches!(hs.state(), HandshakeState::AwaitingAliveReply));

    // Feed a malformed reply (not "true" or "false").
    let bad_frame = build_status(b"maybe");
    let events = hs.feed_bytes(&bad_frame);

    let closed = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::Closed { reason } => Some(reason),
            _ => None,
        })
        .expect("malformed reply must emit Closed");
    match closed {
        CloseReason::ProtocolError(err) => match err.as_ref() {
            DistError::BadAliveReply { got } => {
                assert_eq!(got, b"maybe", "BadAliveReply.got must be the raw body");
            }
            other => panic!("expected BadAliveReply, got {other:?}"),
        },
        other => panic!("expected ProtocolError, got {other:?}"),
    }
    assert!(matches!(hs.state(), HandshakeState::Failed(_)));
}

/// Full up_pending round-trip: initiator side replies "true" and both sides
/// complete the handshake successfully.
///
/// This drives the full acceptor up_pending path end-to-end using the
/// sans-io state machine on both sides.
#[test]
fn up_pending_full_handshake_round_trip_true_reply() {
    let cookie = "upcookie";
    let acc_challenge: u32 = 0xBEEF_CAFE;
    let init_challenge: u32 = 0xDEAD_C0DE;

    let acc_local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let init_local = local_identity("initiator@host", 7, HandshakeRole::Initiator);

    // Build the acceptor state machine in up_pending mode.
    let mut acc_hs = Handshake::with_accept_challenge(acc_local, cookie, acc_challenge);
    acc_hs.mark_up_pending();

    // Build the initiator state machine.
    let (mut init_hs, send_name_bytes) = Handshake::with_initiate_challenge(
        init_local,
        NodeName::parse("acceptor@host").expect("parse"),
        cookie,
        3,
        init_challenge,
    );

    // Acceptor receives send_name -> emits WriteBytes("salive") + AcceptorUpPending.
    let acc_events1 = acc_hs.feed_bytes(&send_name_bytes);
    assert!(matches!(acc_hs.state(), HandshakeState::AwaitingAliveReply));
    let alive_bytes = acc_events1
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("acceptor must emit WriteBytes('alive')");
    assert_eq!(&alive_bytes[3..], b"alive");

    // Initiator receives "alive" -> emits StatusAlive, transitions to AwaitingAliveDecision.
    let init_events1 = init_hs.feed_bytes(&alive_bytes);
    assert!(matches!(
        init_hs.state(),
        HandshakeState::AwaitingAliveDecision
    ));
    assert!(
        init_events1
            .iter()
            .any(|e| matches!(e, HandshakeEvent::StatusAlive { .. }))
    );

    // Initiator resolves alive with true -> emits WriteBytes("strue").
    let resolve_events = init_hs.resolve_alive(true);
    assert!(matches!(init_hs.state(), HandshakeState::AwaitingChallenge));
    let true_bytes = resolve_events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("resolve_alive(true) must emit WriteBytes");
    assert_eq!(&true_bytes[3..], b"true");

    // Acceptor receives "strue" -> emits WriteBytes(challenge), transitions to AwaitingChallengeReply.
    let acc_events2 = acc_hs.feed_bytes(&true_bytes);
    assert!(matches!(
        acc_hs.state(),
        HandshakeState::AwaitingChallengeReply
    ));
    let challenge_bytes = acc_events2
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("acceptor must emit WriteBytes(challenge) after 'strue'");
    assert_eq!(challenge_bytes[2], b'N', "challenge tag");

    // Initiator receives challenge -> emits WriteBytes(challenge_reply).
    let init_events2 = init_hs.feed_bytes(&challenge_bytes);
    assert!(matches!(
        init_hs.state(),
        HandshakeState::AwaitingChallengeAck
    ));
    let reply_bytes = init_events2
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("initiator must emit WriteBytes(challenge_reply)");
    assert_eq!(reply_bytes[2], b'r', "reply tag");

    // Acceptor receives challenge_reply -> emits WaitPending (up_pending path),
    // transitions to AwaitingPendingResolution.
    let acc_events3 = acc_hs.feed_bytes(&reply_bytes);
    assert!(
        matches!(acc_hs.state(), HandshakeState::AwaitingPendingResolution),
        "up_pending path must pause at AwaitingPendingResolution; got {:?}",
        acc_hs.state()
    );
    assert!(
        acc_events3
            .iter()
            .any(|e| matches!(e, HandshakeEvent::WaitPending { .. })),
        "up_pending path must emit WaitPending; got {acc_events3:?}"
    );

    // Consumer calls resolve_pending() after coordinating old-connection teardown.
    let acc_events4 = acc_hs.resolve_pending();
    assert!(matches!(acc_hs.state(), HandshakeState::Complete));
    let ack_bytes = acc_events4
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("resolve_pending must emit WriteBytes(ack)");
    assert_eq!(ack_bytes[2], b'a', "ack tag");
    assert!(
        acc_events4
            .iter()
            .any(|e| matches!(e, HandshakeEvent::HandshakeComplete { .. }))
    );

    // Initiator receives ack -> HandshakeComplete.
    let init_events3 = init_hs.feed_bytes(&ack_bytes);
    assert!(matches!(init_hs.state(), HandshakeState::Complete));
    assert!(
        init_events3
            .iter()
            .any(|e| matches!(e, HandshakeEvent::HandshakeComplete { .. }))
    );
}

/// `mark_up_pending` after bytes have been fed is a no-op.
#[test]
fn mark_up_pending_after_feed_bytes_is_no_op() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let cookie = "c";
    let acc_challenge: u32 = 1;
    let mut hs = Handshake::with_accept_challenge(local, cookie, acc_challenge);

    // Feed the send_name first (state advances to AwaitingChallengeReply).
    let send_name = build_send_name(DFlags::default().bits(), 1, "init@host");
    hs.feed_bytes(&send_name);
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeReply));

    // Now call mark_up_pending -- must be no-op since state is no longer AwaitingName.
    hs.mark_up_pending();
    // State unchanged.
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallengeReply),
        "mark_up_pending after feed_bytes must not change state; got {:?}",
        hs.state()
    );

    // The guarded MODE, not only the state, must be unchanged: the late
    // marker must not switch the challenge_reply handling onto the up_pending
    // path. Feeding a valid challenge_reply therefore completes the handshake
    // directly, with no WaitPending pause and no AwaitingPendingResolution.
    let digest = test_digest(cookie, acc_challenge);
    let events = hs.feed_bytes(&build_challenge_reply(0x1122_3344, &digest));
    assert!(
        matches!(hs.state(), HandshakeState::Complete),
        "the acceptor must complete directly on challenge_reply; got {:?}",
        hs.state()
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::WaitPending { .. })),
        "the late mark_up_pending must not have armed the up_pending mode; got {events:?}"
    );
}

/// A dynamic peer never passes through the alive exchange, so its
/// handshake must complete normally: the inapplicable up_pending marker
/// must not turn a valid challenge_reply into a WaitPending retirement
/// request.
#[test]
fn dynamic_peer_up_pending_completes_without_wait_pending() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let cookie = "cookie";
    let acc_challenge: u32 = 77;
    let mut hs = Handshake::with_accept_challenge(local, cookie, acc_challenge);
    hs.mark_up_pending();

    // A dynamic initiator announces NAME_ME with a host-only name.
    let flags_with_name_me = DFlags::default().set(DFlag::NameMe).bits();
    let send_name = build_send_name(flags_with_name_me, 0, "myhost");
    let events = hs.feed_bytes(&send_name);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::DynamicPeerName { .. })),
        "expected DynamicPeerName; got {events:?}"
    );

    // Assign the concrete identity: named: status + challenge, no alive frame.
    let assigned = NodeName::parse("dyn@myhost").unwrap();
    let events = hs.assign_dynamic_peer(assigned, 44);
    assert!(
        !events.iter().any(
            |e| matches!(e, HandshakeEvent::WriteBytes(b) if b[2] == b's' && &b[3..] == b"alive")
        ),
        "dynamic peer must skip the alive exchange; got {events:?}"
    );

    // A valid challenge_reply completes the handshake without WaitPending.
    let reply = build_challenge_reply(5, &test_digest(cookie, acc_challenge));
    let events = hs.feed_bytes(&reply);
    assert!(
        matches!(hs.state(), HandshakeState::Complete),
        "dynamic-peer handshake must complete normally; got {:?} / {events:?}",
        hs.state()
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::WaitPending { .. })),
        "retirement must not be requested without the alive transition; got {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::HandshakeComplete { .. })),
        "expected HandshakeComplete; got {events:?}"
    );
}

/// A failed handshake accepts no further input: feeding bytes into a dead
/// exchange must not accumulate retained storage.
#[test]
fn failed_handshake_retains_no_new_input() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 1);

    // An unexpected tag fails the machine (Packet2 frame: len=1, body='X'),
    // fed together with 1000 trailing bytes that belong to no complete
    // frame yet. Neither the failure nor the unread tail of the batch may
    // be retained.
    let mut batch = vec![0u8, 1, b'X'];
    batch.extend(vec![b'z'; 1000]);
    let events = hs.feed_bytes(&batch);
    assert!(
        matches!(hs.state(), HandshakeState::Failed(_)),
        "unexpected tag must fail the handshake; got {:?} / {events:?}",
        hs.state()
    );
    let debug = format!("{hs:?}");
    assert!(
        debug.contains("buffer_len: 0"),
        "the unread tail of a failed batch must not be retained, got: {debug}"
    );

    // Further input must not accumulate in the retained buffer either.
    let more = vec![b'w'; 1000];
    assert!(hs.feed_bytes(&more).is_empty());
    let debug = format!("{hs:?}");
    assert!(
        debug.contains("buffer_len: 0"),
        "a failed handshake must retain no new input, got: {debug}"
    );
}

/// `mark_up_pending` has no effect on an initiator handshake.
#[test]
fn mark_up_pending_on_initiator_is_no_op() {
    let local = local_identity("local@host", 1, HandshakeRole::Initiator);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "c", 1, 42);

    // Calling mark_up_pending on an initiator (state AwaitingStatus) must be no-op.
    hs.mark_up_pending();

    // Feed status "ok" -> normal AwaitingChallenge transition.
    let events = hs.feed_bytes(&build_status(b"ok"));
    assert!(events.is_empty());
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallenge));
}

/// The up_pending path works with Packet4 framing (TLS dist).
#[test]
fn up_pending_packet4_framing_sends_alive() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let cookie = "c";
    let acceptor_challenge: u32 = 1;

    let mut hs = Handshake::accept_with_challenge_and_framing(
        local,
        cookie,
        acceptor_challenge,
        Framing::Packet4,
    );
    hs.mark_up_pending();

    // Build a Packet4-framed send_name.
    let name_bytes = b"init@host";
    let name_len = name_bytes.len() as u16;
    let mut body = Vec::new();
    body.push(b'N');
    body.extend_from_slice(&DFlags::default().bits().to_be_bytes());
    body.extend_from_slice(&1u32.to_be_bytes()); // creation
    body.extend_from_slice(&name_len.to_be_bytes());
    body.extend_from_slice(name_bytes);
    let body_len = body.len() as u32;
    let mut frame = body_len.to_be_bytes().to_vec();
    frame.extend_from_slice(&body);

    let events = hs.feed_bytes(&frame);

    // Must emit "alive" with a 4-byte prefix.
    let write = events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("must emit WriteBytes");

    // Packet4: [len:u32][s][alive]
    let frame_len = u32::from_be_bytes(write[..4].try_into().expect("4 bytes")) as usize;
    assert_eq!(frame_len + 4, write.len(), "Packet4 length prefix correct");
    assert_eq!(write[4], b's', "tag");
    assert_eq!(&write[5..], b"alive", "status body");

    assert!(matches!(hs.state(), HandshakeState::AwaitingAliveReply));
}

// ---------------------------------------------------------------------------
// Acceptor up_pending wait_pending coordination hook
// Reference: dist_util.erl:237-240 (up_pending branch before send_challenge_ack),
//            dist_util.erl:371-381 (wait_pending/1 sends {wait_pending, Node} to
//            kernel and blocks on {Kernel, pending} before returning).
// ---------------------------------------------------------------------------

/// After challenge_reply validation on the up_pending path, the state machine
/// must emit `WaitPending { peer_name }` instead of immediately writing the ack.
///
/// Fail-when-reverted: without the WaitPending hook, the state machine emits
/// WriteBytes(ack) + HandshakeComplete directly, skipping kernel coordination.
#[test]
fn acceptor_up_pending_emits_wait_pending_before_ack() {
    let cookie = "testcookie";
    let acceptor_challenge: u32 = 77;
    let initiator_challenge: u32 = 42;
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);

    let mut hs = Handshake::with_accept_challenge(local, cookie, acceptor_challenge);
    hs.mark_up_pending();

    // Drive recv_name -> AwaitingAliveReply.
    hs.feed_bytes(&build_send_name(
        DFlags::default().bits(),
        9,
        "initiator@host",
    ));
    assert!(matches!(hs.state(), HandshakeState::AwaitingAliveReply));

    // Feed "strue" -> AwaitingChallengeReply (challenge emitted).
    let challenge_events = hs.feed_bytes(&build_status(b"true"));
    let _challenge_write = challenge_events
        .iter()
        .find_map(|e| match e {
            HandshakeEvent::WriteBytes(b) => Some(b.clone()),
            _ => None,
        })
        .expect("'strue' reply must emit WriteBytes(challenge)");
    assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeReply));

    // Feed challenge_reply with the correct digest.
    let digest = test_digest(cookie, acceptor_challenge);
    let reply_frame = build_challenge_reply(initiator_challenge, &digest);
    let events = hs.feed_bytes(&reply_frame);

    // Must emit only WaitPending: no write of any kind and no
    // HandshakeComplete before resolve_pending.
    assert!(
        matches!(
            events.as_slice(),
            [HandshakeEvent::WaitPending { peer_name }] if *peer_name == node("initiator@host")
        ),
        "up_pending path must emit only WaitPending after challenge_reply; got {events:?}"
    );

    // State must be AwaitingPendingResolution.
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingPendingResolution),
        "state must be AwaitingPendingResolution; got {:?}",
        hs.state()
    );
}

/// After `WaitPending`, calling `resolve_pending()` must emit `WriteBytes(ack)`
/// and `HandshakeComplete`, then transition to `Complete`.
///
/// Fail-when-reverted: without resolve_pending, consumers have no way to resume
/// after kernel coordination.
#[test]
fn acceptor_resolve_pending_emits_ack_and_complete() {
    let cookie = "testcookie";
    let acceptor_challenge: u32 = 77;
    let initiator_challenge: u32 = 42;
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);

    let mut hs = Handshake::with_accept_challenge(local, cookie, acceptor_challenge);
    hs.mark_up_pending();

    // Drive to AwaitingPendingResolution.
    hs.feed_bytes(&build_send_name(
        DFlags::default().bits(),
        9,
        "initiator@host",
    ));
    hs.feed_bytes(&build_status(b"true"));
    let digest = test_digest(cookie, acceptor_challenge);
    hs.feed_bytes(&build_challenge_reply(initiator_challenge, &digest));
    assert!(matches!(
        hs.state(),
        HandshakeState::AwaitingPendingResolution
    ));

    // Resolve: must emit the complete ack frame, then HandshakeComplete for
    // the initiator.
    let events = hs.resolve_pending();
    let expected_ack = build_challenge_ack(&test_digest(cookie, initiator_challenge));
    let expected_peer = PeerInfo {
        name: node("initiator@host"),
        creation: 9,
    };
    assert!(
        matches!(
            events.as_slice(),
            [
                HandshakeEvent::WriteBytes(ack),
                HandshakeEvent::HandshakeComplete { peer, .. },
            ] if *ack == expected_ack && *peer == expected_peer
        ),
        "resolve_pending must emit WriteBytes(ack) then HandshakeComplete; got {events:?}"
    );

    assert!(
        matches!(hs.state(), HandshakeState::Complete),
        "state must be Complete after resolve_pending; got {:?}",
        hs.state()
    );
}

/// `resolve_pending()` called outside `AwaitingPendingResolution` is a no-op.
///
/// Fail-when-reverted: without the guard, resolve_pending on a fresh handshake
/// would panic or produce garbage.
#[test]
fn resolve_pending_is_noop_outside_awaiting_pending_resolution() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "c", 1);
    // Fresh state: AwaitingName.
    let events = hs.resolve_pending();
    assert!(
        events.is_empty(),
        "resolve_pending on wrong state must return empty vec"
    );
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingName),
        "state must be unchanged; got {:?}",
        hs.state()
    );
}

/// Normal (non-up_pending) acceptor path must never emit `WaitPending`.
///
/// Fail-when-reverted: if WaitPending were emitted unconditionally, normal
/// acceptor paths would stall waiting for a resolve_pending call.
#[test]
fn acceptor_normal_path_does_not_emit_wait_pending() {
    let cookie = "testcookie";
    let acceptor_challenge: u32 = 99;
    let initiator_challenge: u32 = 11;
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);

    let mut hs = Handshake::with_accept_challenge(local, cookie, acceptor_challenge);
    // No mark_up_pending: normal path.

    let events1 = hs.feed_bytes(&build_send_name(DFlags::default().bits(), 5, "init@host"));
    let digest = test_digest(cookie, acceptor_challenge);
    let events2 = hs.feed_bytes(&build_challenge_reply(initiator_challenge, &digest));

    for events in [&events1, &events2] {
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, HandshakeEvent::WaitPending { .. })),
            "WaitPending must not appear on the normal acceptor path; got {events:?}"
        );
    }

    // Normal path completes immediately.
    assert!(
        matches!(hs.state(), HandshakeState::Complete),
        "normal path must reach Complete; got {:?}",
        hs.state()
    );
}

// ---------------------------------------------------------------------------
// Dynamic-initiator status guard
// Reference: dist_util.erl:1052-1063 {_, dynamic} guard on recv_status.
// ---------------------------------------------------------------------------

/// A dynamic-name initiator (DFLAG_NAME_ME) receiving status "ok" must fail
/// closed with DynamicStatusUnexpected, not advance to AwaitingChallenge.
///
/// OTP's dist_util.erl:1052-1063 guards each status arm with `{_, dynamic}`:
/// a dynamic initiator is only allowed `not_allowed` or `named:`.
#[test]
fn dynamic_initiator_recv_status_ok_is_rejected() {
    let flags = default_flags().set(DFlag::NameMe);
    let local =
        HandshakeIdentity::new(node("undefined@myhost"), 0, HandshakeRole::Initiator, flags);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 0, 42);
    let events = hs.feed_bytes(&build_status(b"ok"));
    assert!(
        matches!(hs.state(), HandshakeState::Failed(_)),
        "dynamic initiator with 'ok' status must fail; got {:?}",
        hs.state()
    );
    let closed = events
        .iter()
        .find(|e| matches!(e, HandshakeEvent::Closed { .. }));
    assert!(
        closed.is_some(),
        "DynamicStatusUnexpected path must emit Closed; got {events:?}"
    );
}

/// A dynamic-name initiator receiving "ok_simultaneous" must also fail.
#[test]
fn dynamic_initiator_recv_status_ok_simultaneous_is_rejected() {
    let flags = default_flags().set(DFlag::NameMe);
    let local =
        HandshakeIdentity::new(node("undefined@myhost"), 0, HandshakeRole::Initiator, flags);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 0, 42);
    let events = hs.feed_bytes(&build_status(b"ok_simultaneous"));
    assert!(
        matches!(hs.state(), HandshakeState::Failed(_)),
        "dynamic initiator with 'ok_simultaneous' must fail"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. })),
        "must emit Closed; got {events:?}"
    );
}

/// A dynamic-name initiator receiving "nok" must fail with
/// DynamicStatusUnexpected (not PeerStatusNok) because the guard fires first.
#[test]
fn dynamic_initiator_recv_status_nok_is_rejected_by_dynamic_guard() {
    let flags = default_flags().set(DFlag::NameMe);
    let local =
        HandshakeIdentity::new(node("undefined@myhost"), 0, HandshakeRole::Initiator, flags);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 0, 42);
    let events = hs.feed_bytes(&build_status(b"nok"));
    // The guard runs before the per-status arms, so the typed failure is the
    // guard's DynamicStatusUnexpected carrying the received status, not the
    // ordinary PeerStatusNok the plain initiator would get.
    assert!(
        matches!(
            hs.state(),
            HandshakeState::Failed(DistError::DynamicStatusUnexpected { stat })
                if stat == b"nok"
        ),
        "dynamic initiator with 'nok' must fail with DynamicStatusUnexpected(nok); got {:?}",
        hs.state()
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. })),
        "must emit Closed; got {events:?}"
    );
}

/// A dynamic-name initiator receiving "not_allowed" follows the normal path
/// (not rejected by the dynamic guard) per OTP dist_util.erl:1052-1063.
#[test]
fn dynamic_initiator_recv_status_not_allowed_is_allowed() {
    let flags = default_flags().set(DFlag::NameMe);
    let local =
        HandshakeIdentity::new(node("undefined@myhost"), 0, HandshakeRole::Initiator, flags);
    let (mut hs, _) = Handshake::with_initiate_challenge(local, node("peer@host"), "cookie", 0, 42);
    let events = hs.feed_bytes(&build_status(b"not_allowed"));
    // PeerStatusNotAllowed is the expected error, NOT DynamicStatusUnexpected.
    assert!(matches!(
        hs.state(),
        HandshakeState::Failed(DistError::PeerStatusNotAllowed)
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::Closed { .. })),
        "must emit Closed; got {events:?}"
    );
}

// ---------------------------------------------------------------------------
// Acceptor handles host-only send_name from dynamic initiators
// Reference: dist_util.erl recv_name_new/2 ~784-790, name_type/1.
// ---------------------------------------------------------------------------

/// When the acceptor receives a send_name with DFLAG_NAME_ME set, the name
/// field carries only a host string (not name@host). The state machine must
/// emit DynamicPeerName and pause until the adapter assigns a concrete name.
///
/// OTP dist_util.erl:784-790 accepts host-only names when NameType = dynamic.
#[test]
fn acceptor_handles_dynamic_initiator_host_only_name() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 77);

    // Build send_name with DFLAG_NAME_ME set and host-only name "myhost".
    let flags_with_name_me = DFlags::default().set(DFlag::NameMe).bits();
    let send_name = build_send_name(flags_with_name_me, 0, "myhost");
    let events = hs.feed_bytes(&send_name);

    // Must emit DynamicPeerName with the raw host.
    let dynamic_event = events.iter().find_map(|e| match e {
        HandshakeEvent::DynamicPeerName {
            host,
            creation,
            peer_flags,
        } => Some((host.clone(), *creation, *peer_flags)),
        _ => None,
    });
    assert!(
        dynamic_event.is_some(),
        "acceptor must emit DynamicPeerName for a DFLAG_NAME_ME send_name; got {events:?}"
    );
    let (host, creation, _) = dynamic_event.unwrap();
    assert_eq!(host, "myhost", "DynamicPeerName host must be 'myhost'");
    assert_eq!(creation, 0, "dynamic initiator must send creation=0");

    // Must not send plain ok to a dynamic initiator. The acceptor pauses until
    // the adapter assigns the concrete node identity.
    let write_count = events
        .iter()
        .filter(|e| matches!(e, HandshakeEvent::WriteBytes(_)))
        .count();
    assert_eq!(
        write_count, 0,
        "acceptor must not write before dynamic assignment; got {events:?}"
    );
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingDynamicNameAssignment),
        "state must await dynamic assignment after dynamic send_name; got {:?}",
        hs.state()
    );

    let assigned = NodeName::parse("dyn@myhost").unwrap();
    let events = hs.assign_dynamic_peer(assigned, 44);
    assert!(
        matches!(
            events.as_slice(),
            [HandshakeEvent::WriteBytes(named), HandshakeEvent::WriteBytes(challenge)]
                if *named == build_named_status("dyn@myhost", 44) && challenge.get(2) == Some(&b'N')
        ),
        "assignment should emit the named status for dyn@myhost, then the challenge; \
         got {events:?}"
    );
    assert!(
        matches!(hs.state(), HandshakeState::AwaitingChallengeReply),
        "state must continue to AwaitingChallengeReply after assignment; got {:?}",
        hs.state()
    );
}

/// A static send_name (no DFLAG_NAME_ME) with a host-only name is rejected
/// as an invalid node name (no DynamicPeerName event is emitted).
#[test]
fn acceptor_rejects_host_only_name_without_name_me_flag() {
    let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
    let mut hs = Handshake::with_accept_challenge(local, "cookie", 77);

    // No DFLAG_NAME_ME; host-only name is invalid for a static initiator.
    let send_name = build_send_name(DFlags::default().bits(), 5, "myhost");
    let events = hs.feed_bytes(&send_name);

    // Must fail (host-only is not a valid name@host for a static initiator).
    assert!(
        matches!(hs.state(), HandshakeState::Failed(_)),
        "host-only name without DFLAG_NAME_ME must fail; got {:?}",
        hs.state()
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HandshakeEvent::DynamicPeerName { .. })),
        "DynamicPeerName must not appear for a static initiator; got {events:?}"
    );
}

// ---------------------------------------------------------------------------
// DFlags::default() must not include Published
// Reference: OTP dist.h DFLAG_DIST_DEFAULT; adjust_flags sets PUBLISHED
//            conditionally based on hidden/published policy.
// ---------------------------------------------------------------------------

/// DFlags::default() must NOT include DFLAG_PUBLISHED (0x01).
/// OTP's DFLAG_DIST_DEFAULT omits it; it is set conditionally in
/// adjust_flags/1 based on the node's hidden/published policy.
#[test]
fn default_flags_do_not_include_published() {
    let flags = DFlags::default();
    assert!(
        !flags.contains(DFlag::Published),
        "DFlags::default() must NOT include DFLAG_PUBLISHED; \
         OTP omits it from DFLAG_DIST_DEFAULT and sets it conditionally \
         in adjust_flags based on hidden/published policy. \
         Consumers that want it must set it explicitly. \
         Raw bits: {:#018x}",
        flags.bits()
    );
}

/// Published can be set explicitly on top of default.
#[test]
fn published_can_be_set_explicitly() {
    let flags = DFlags::default().set(DFlag::Published);
    assert!(
        flags.contains(DFlag::Published),
        "Published must be settable explicitly; got {flags:?}"
    );
}

/// Acceptor admission paths that reach the deferred cookie selection.
#[derive(Clone, Copy, Debug)]
enum Admission {
    Ordinary,
    Simultaneous,
    Alive,
    Dynamic,
}

impl Admission {
    const ALL: [Self; 4] = [
        Self::Ordinary,
        Self::Simultaneous,
        Self::Alive,
        Self::Dynamic,
    ];

    /// Configure `hs` for this path, feed the initiator's `send_name` (split
    /// after its first byte of body), and resolve any intermediate pause,
    /// asserting the events of each earlier phase. Returns the final phase's
    /// events and the peer the cookie selection must name.
    fn drive_to_cookie_selection(self, hs: &mut Handshake) -> (Vec<HandshakeEvent>, NodeName) {
        match self {
            Self::Simultaneous => hs.mark_allow_simultaneous(),
            Self::Alive => hs.mark_up_pending(),
            Self::Ordinary | Self::Dynamic => {}
        }
        let dynamic = matches!(self, Self::Dynamic);
        let flags = if dynamic {
            default_flags().set(DFlag::NameMe)
        } else {
            default_flags()
        };
        let name = if dynamic { "host" } else { "initiator@host" };
        let name_frame = build_send_name(flags.bits(), 9, name);
        assert!(hs.feed_bytes(&name_frame[..3]).is_empty());
        let events = hs.feed_bytes(&name_frame[3..]);
        match self {
            Self::Ordinary | Self::Simultaneous => (events, node("initiator@host")),
            Self::Alive => {
                assert!(
                    matches!(
                        events.as_slice(),
                        [
                            HandshakeEvent::WriteBytes(alive),
                            HandshakeEvent::AcceptorUpPending { peer },
                        ] if *alive == build_status(b"alive") && peer.name == node("initiator@host")
                    ),
                    "{self:?} name phase: {events:?}"
                );
                (
                    hs.feed_bytes(&build_status(b"true")),
                    node("initiator@host"),
                )
            }
            Self::Dynamic => {
                assert!(
                    matches!(
                        events.as_slice(),
                        [HandshakeEvent::DynamicPeerName { host, creation: 9, .. }] if host == "host"
                    ),
                    "{self:?} name phase: {events:?}"
                );
                (
                    hs.assign_dynamic_peer(node("assigned@host"), 44),
                    node("assigned@host"),
                )
            }
        }
    }
}

#[test]
fn accept_cookie_resolution_uses_final_peer_once_at_challenge() {
    for mode in Admission::ALL {
        for selected in [None, Some("selected_cookie_secret"), Some("")] {
            let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
            let mut hs = Handshake::with_accept_challenge(local, "fallback_cookie_secret", 77)
                .with_deferred_accept_cookie();
            assert!(!format!("{hs:?}").contains("fallback_cookie_secret"));
            let (events, expected_peer) = mode.drive_to_cookie_selection(&mut hs);
            assert!(
                matches!(events.as_slice(), [HandshakeEvent::CookieSelection { peer }] if peer == &expected_peer),
                "{mode:?}: {events:?}"
            );
            assert!(matches!(
                hs.state(),
                HandshakeState::AwaitingCookieSelection
            ));
            assert!(hs.feed_bytes(&[]).is_empty());
            let selected_events = hs.resolve_accept_cookie(Ok(selected.map(str::to_owned)));
            assert!(
                selected_events
                    .iter()
                    .any(|event| matches!(event, HandshakeEvent::WriteBytes(_)))
            );
            assert!(matches!(hs.state(), HandshakeState::AwaitingChallengeReply));
            assert!(!format!("{hs:?}").contains("selected_cookie_secret"));

            // The accepted selection is owned by this handshake. A second
            // completion cannot replace its cookie or publish another frame.
            assert!(
                hs.resolve_accept_cookie(Ok(Some("changed_after_challenge".to_owned())))
                    .is_empty()
            );
            let cookie = selected.unwrap_or("fallback_cookie_secret");
            let mut events = hs.feed_bytes(&build_challenge_reply(55, &test_digest(cookie, 77)));
            if matches!(mode, Admission::Alive) {
                assert!(
                    events
                        .iter()
                        .any(|event| matches!(event, HandshakeEvent::WaitPending { .. }))
                );
                events = hs.resolve_pending();
            }
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, HandshakeEvent::HandshakeComplete { .. })),
                "{mode:?}: {events:?}"
            );
            let ack = events
                .iter()
                .find_map(|event| match event {
                    HandshakeEvent::WriteBytes(bytes) => Some(bytes),
                    _ => None,
                })
                .expect("accepted handshake ack");
            assert_eq!(*ack, build_challenge_ack(&test_digest(cookie, 55)));
            assert!(hs.resolve_accept_cookie(Ok(None)).is_empty());
            assert!(hs.feed_bytes(&[]).is_empty());
            assert!(hs.resolve_accept_cookie(Ok(None)).is_empty());
        }
    }
}

#[test]
fn accept_cookie_resolution_failure_closes_before_challenge() {
    use erly_dist::CookieResolverError;

    for mode in Admission::ALL {
        for failure in [
            CookieResolverError::InvalidCookie,
            CookieResolverError::Unavailable,
        ] {
            let local = local_identity("acceptor@host", 3, HandshakeRole::Acceptor);
            let mut hs = Handshake::with_accept_challenge(local, "must_not_fallback", 77)
                .with_deferred_accept_cookie();
            let (mut events, expected_peer) = mode.drive_to_cookie_selection(&mut hs);
            assert!(
                matches!(events.as_slice(), [HandshakeEvent::CookieSelection { peer }] if peer == &expected_peer),
                "{mode:?}: {events:?}"
            );
            assert!(matches!(
                hs.state(),
                HandshakeState::AwaitingCookieSelection
            ));
            events = hs.resolve_accept_cookie(Err(failure));
            assert!(
                matches!(hs.state(), HandshakeState::Failed(DistError::CookieResolution { source }) if *source == failure)
            );
            assert!(
                matches!(events.as_slice(), [HandshakeEvent::Closed { reason: CloseReason::ProtocolError(error) }] if matches!(error.as_ref(), DistError::CookieResolution { source } if *source == failure)),
                "{mode:?}: {events:?}"
            );
            assert!(!format!("{hs:?}").contains("must_not_fallback"));
            assert!(hs.feed_bytes(&[]).is_empty());
            assert!(hs.resolve_accept_cookie(Ok(None)).is_empty());
        }
    }
}
