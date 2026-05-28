//! Unit tests for `erly-erldist-tokio`.
//!
//! Uses an in-process scripted-dist harness: a tokio `TcpListener` that
//! replays canonical handshake byte sequences. No OTP toolchain required.
//!
//! The wire helpers below are adapted from the blocking-adapter unit tests
//! (`erly-erldist-blocking/tests/unit.rs`); duplication is acceptable per
//! project convention -- tests can repeat themselves.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use erly_erldist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_erldist_tokio::{AcceptOptions, DistTokioError, bind_without_epmd, connect_at};
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Handshake wire helpers
// Packet-2 framing: 2-byte big-endian length prefix, then the body.
// ---------------------------------------------------------------------------

fn frame2(body: &[u8]) -> Vec<u8> {
    let len = body.len() as u16;
    let mut buf = Vec::with_capacity(2 + body.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(body);
    buf
}

/// Build a `send_status` frame.
fn build_status(status: &[u8]) -> Vec<u8> {
    let mut body = vec![b's'];
    body.extend_from_slice(status);
    frame2(&body)
}

/// Build a `send_challenge` frame (handshake-v6, tag 'N').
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
    frame2(&body)
}

/// Build a `send_name` frame (handshake-v6, tag 'N').
fn build_send_name(flags: u64, creation: u32, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut body = Vec::new();
    body.push(b'N');
    body.extend_from_slice(&flags.to_be_bytes());
    body.extend_from_slice(&creation.to_be_bytes());
    body.extend_from_slice(&name_len.to_be_bytes());
    body.extend_from_slice(name_bytes);
    frame2(&body)
}

const COOKIE: &str = "testcookie";
const HARNESS_CHALLENGE: u32 = 12345;
const HARNESS_CREATION: u32 = 7;

// ---------------------------------------------------------------------------
// Test: initiator accumulates all missing mandatory flags
//
// The peer (harness acceptor) sends `send_challenge` with two named mandatory
// flags absent: UnlinkId and V4Nc. The sans-io Handshake emits two
// MissingMandatoryFlag events followed by FlagNegotiationFailed.
//
// Before the fix: connect_at returns on the first MissingMandatoryFlag,
// reporting only one flag in the error.
// After the fix: connect_at returns at FlagNegotiationFailed with both
// flags accumulated in the error.
//
// Fail-when-reverted: if the fix is removed, this test panics because
// `missing.bits() & DFlag::V4Nc.bits() == 0` (the second flag is absent).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn initiator_accumulates_all_missing_mandatory_flags() {
    // Peer flags with UnlinkId and V4Nc stripped.
    // These two flags are NOT in the OTP-25 expand_mandatory_25_flag
    // expansion set, so they are still absent after expansion.
    let peer_flags = DFlags::default()
        .clear(DFlag::UnlinkId)
        .clear(DFlag::V4Nc)
        .bits();

    // Spawn a tokio task playing the acceptor side: accept one connection,
    // send status "ok" + send_challenge with the stripped flags.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let listen_addr: SocketAddr = listener.local_addr().expect("local_addr");

    let _peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");

        // Drain send_name from the initiator.
        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).await.ok();
        let frame_len = u16::from_be_bytes(len_buf) as usize;
        let mut frame_buf = vec![0u8; frame_len];
        stream.read_exact(&mut frame_buf).await.ok();

        // Reply: status "ok".
        stream
            .write_all(&build_status(b"ok"))
            .await
            .expect("write status");

        // Reply: send_challenge with stripped flags.
        stream
            .write_all(&build_send_challenge(
                peer_flags,
                HARNESS_CHALLENGE,
                HARNESS_CREATION,
                "peer@127.0.0.1",
            ))
            .await
            .expect("write send_challenge");

        // Hold open so the initiator can read all the bytes.
        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    let local = HandshakeIdentity::new(
        NodeName::parse("local@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("peer@127.0.0.1").expect("valid");
    let opts = erly_erldist_tokio::ConnectOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let err = connect_at(listen_addr, &local, &peer, COOKIE, &opts)
        .await
        .expect_err("peer missing mandatory flags must be rejected");

    let missing = match err {
        DistTokioError::MissingMandatoryFlags { missing } => missing,
        other => panic!("expected MissingMandatoryFlags, got: {other}"),
    };

    assert!(
        missing.bits() & DFlag::UnlinkId.bits() != 0,
        "UnlinkId must be in the missing set; got missing={:#x}",
        missing.bits()
    );
    assert!(
        missing.bits() & DFlag::V4Nc.bits() != 0,
        "V4Nc must be in the missing set; got missing={:#x}",
        missing.bits()
    );
}

// ---------------------------------------------------------------------------
// Test: acceptor accumulates all missing mandatory flags
//
// The initiator (harness) sends `send_name` with two named mandatory flags
// absent: UnlinkId and V4Nc. The sans-io Handshake emits two
// MissingMandatoryFlag events followed by FlagNegotiationFailed.
//
// Before the fix: accept returns on the first MissingMandatoryFlag, reporting
// only one flag in the error.
// After the fix: accept returns at FlagNegotiationFailed with both flags.
//
// Fail-when-reverted: if the fix is removed, this test panics because the
// second flag is absent from the reported missing set.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn acceptor_accumulates_all_missing_mandatory_flags() {
    // Initiator flags with UnlinkId and V4Nc stripped.
    let initiator_flags = DFlags::default()
        .clear(DFlag::UnlinkId)
        .clear(DFlag::V4Nc)
        .bits();

    let local = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        HARNESS_CREATION,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");
    let opts = AcceptOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let mut listener = bind_without_epmd(&local, COOKIE, bind_addr, opts)
        .await
        .expect("bind");
    let listen_addr = listener.local_addr();

    // Spawn a tokio task playing the initiator: connect and send send_name
    // with stripped flags, then hold open.
    let _initiator_task = tokio::spawn(async move {
        let mut stream = TcpStream::connect(listen_addr).await.expect("connect");

        stream
            .write_all(&build_send_name(initiator_flags, 1, "initiator@127.0.0.1"))
            .await
            .expect("write send_name");

        // Hold open so the acceptor can process the frame.
        tokio::time::sleep(Duration::from_millis(500)).await;
    });

    let err = listener
        .accept_with_timeout(Duration::from_secs(5))
        .await
        .expect_err("peer missing mandatory flags must be rejected");

    let missing = match err {
        DistTokioError::MissingMandatoryFlags { missing } => missing,
        other => panic!("expected MissingMandatoryFlags, got: {other}"),
    };

    assert!(
        missing.bits() & DFlag::UnlinkId.bits() != 0,
        "UnlinkId must be in the missing set; got missing={:#x}",
        missing.bits()
    );
    assert!(
        missing.bits() & DFlag::V4Nc.bits() != 0,
        "V4Nc must be in the missing set; got missing={:#x}",
        missing.bits()
    );
}
