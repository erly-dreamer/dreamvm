//! Peer-free `ZeroCreation` guard test.
//!
//! `EprofClient::connect` with a `creation == 0` identity returns
//! `Err(EprofClientError::ZeroCreation)` before attempting the network
//! handshake (ADR 0022). The `LocalCaller::try_from` check runs inside
//! `erly-rpc-blocking::BlockingClient::connect`, ahead of the network
//! round-trip and the group-leader bootstrap, so this arm is reachable
//! from a standalone unit test with no live peer. Revert that early guard
//! and this test panics instead of returning the typed error.

use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_erldist_blocking::ConnectOptions;
use erly_symbols::NodeName;

use erly_eprof_blocking::{EprofClient, EprofClientError};

#[test]
fn connect_with_zero_creation_returns_typed_error() {
    let local = HandshakeIdentity::new(
        NodeName::parse("erly@127.0.0.1").unwrap(),
        0,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("nonexistent@127.0.0.1").unwrap();
    let result = EprofClient::connect(&local, &peer, "cookie", &ConnectOptions::default());
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("expected ZeroCreation error, but connect succeeded"),
    };
    assert!(
        matches!(err, EprofClientError::ZeroCreation(_)),
        "expected ZeroCreation error, got {err:?}"
    );
}
