use erly_dist::blocking::ConnectOptions;
use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

use erly_inspect::code::blocking::{CodeClient, CodeClientError};

#[test]
fn connect_with_zero_creation_returns_typed_error() {
    let local = HandshakeIdentity::new(
        NodeName::parse("erly@127.0.0.1").unwrap(),
        0,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("nonexistent@127.0.0.1").unwrap();
    let result = CodeClient::connect(&local, &peer, "cookie", &ConnectOptions::default());
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("expected ZeroCreation error, but connect succeeded"),
    };
    assert!(
        matches!(err, CodeClientError::ZeroCreation(_)),
        "expected ZeroCreation error, got {err:?}"
    );
}
