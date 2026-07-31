//! End-to-end round-trip: the real `erly-epmd-tokio` CLIENT drives our
//! `erly-epmd-host-tokio` daemon over a real loopback TCP connection.
//!
//! This is the strongest available proof of OTP-faithfulness short of an
//! OTP node: the client crate is independently pinned to OTP's wire bytes
//! via its ADR-0008 `epmd_oracle` differential test, so if the daemon's
//! request decoding or response encoding deviated from OTP, the client
//! would fail to parse the daemon's replies. The client encodes exactly
//! what OTP's `erl_epmd.erl` encodes and decodes exactly what OTP's
//! `epmd_srv.c` emits.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use erly_epmd::{NodeType, PortResponse, Protocol, RegisterRequest};
use erly_epmd_host_core::MAX_REQUEST_BODY;
use erly_epmd_host_tokio::EpmdHost;
use erly_epmd_tokio::{EpmdClient, EpmdTokioError};

/// Bind the host on an ephemeral loopback port and spawn its accept loop.
async fn spawn_host() -> SocketAddr {
    let host = EpmdHost::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind ephemeral EPMD host");
    let addr = host.local_addr().expect("host local addr");
    tokio::spawn(async move {
        let _ = host.serve().await;
    });
    // Give the accept loop a tick to start.
    tokio::time::sleep(Duration::from_millis(20)).await;
    addr
}

#[tokio::test]
async fn real_client_registers_looks_itself_up_lists_then_close_drops_it() {
    let addr = spawn_host().await;
    let client = EpmdClient::new(addr);

    // --- REGISTER: the real client holds the connection open. ---
    let registration = client
        .register(&RegisterRequest::new("rensselaer".to_owned(), 4711))
        .await
        .expect("daemon accepts the registration");
    assert!(
        registration.creation() >= 4,
        "version-6 creation is floored at 4, got {}",
        registration.creation()
    );

    // --- PORT_PLEASE2: look the node up. ---
    match client.port_please("rensselaer").await.expect("port_please") {
        PortResponse::Found(reg) => {
            assert_eq!(reg.port, 4711);
            assert_eq!(reg.name, "rensselaer");
            assert_eq!(reg.node_type, NodeType::Normal);
            assert_eq!(reg.protocol, Protocol::TcpIpv4);
        }
        PortResponse::NotFound { .. } => panic!("registered node should be found"),
    }

    // --- NAMES: the node appears in the dump. ---
    let names = client.names().await.expect("names");
    assert_eq!(names.epmd_port, u32::from(addr.port()));
    assert!(
        names
            .entries
            .iter()
            .any(|e| e.name == "rensselaer" && e.port == 4711),
        "registered node appears in NAMES, got {:?}",
        names.entries
    );

    // --- CONNECTION CLOSE: dropping the registration shuts the socket. ---
    drop(registration);
    // The daemon observes the close on its next read; give it a moment.
    tokio::time::sleep(Duration::from_millis(150)).await;

    match client
        .port_please("rensselaer")
        .await
        .expect("port_please after close")
    {
        PortResponse::NotFound { .. } => {}
        PortResponse::Found(_) => {
            panic!("node must be unregistered once its connection closes")
        }
    }
}

#[tokio::test]
async fn duplicate_registration_is_refused() {
    let addr = spawn_host().await;
    let client = EpmdClient::new(addr);

    let _first = client
        .register(&RegisterRequest::new("twin".to_owned(), 100))
        .await
        .expect("first registration accepted");

    let err = client
        .register(&RegisterRequest::new("twin".to_owned(), 200))
        .await
        .expect_err("duplicate name is refused");
    match err {
        EpmdTokioError::RegistrationRejected { raw_result } => assert_eq!(raw_result, 1),
        other => panic!("expected RegistrationRejected, got {other:?}"),
    }
}

/// A frame whose declared length exceeds what OTP's fixed input buffer would
/// hold is refused without the body ever being read: OTP logs "invalid packet
/// size" and closes the connection (`epmd_srv.c:673-682`). The daemon must do
/// the same rather than allocate up to 64 KiB on a 16-bit length prefix.
#[tokio::test]
async fn oversized_frame_length_closes_the_connection_without_reading_a_body() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let addr = spawn_host().await;
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to daemon");

    // Declare a body one byte longer than OTP would read, then send nothing.
    let declared = u16::try_from(MAX_REQUEST_BODY + 1).expect("fits in the length prefix");
    stream
        .write_all(&declared.to_be_bytes())
        .await
        .expect("write length prefix");

    let mut buf = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
        .await
        .expect("daemon must close promptly, not wait for a body it will not read");
    assert_eq!(
        read.expect("read outcome"),
        0,
        "daemon closes the connection with no reply"
    );

    // The daemon itself is still serving: only the offending connection went.
    let client = EpmdClient::new(addr);
    let _ok = client
        .register(&RegisterRequest::new("survivor".to_owned(), 4712))
        .await
        .expect("daemon still accepts registrations");
}
