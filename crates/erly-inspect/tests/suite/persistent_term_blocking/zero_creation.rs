use erly_dist::blocking::ConnectOptions;
use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

use erly_inspect::persistent_term::blocking::{PersistentTermClient, PersistentTermClientError};

#[test]
fn connect_with_zero_creation_returns_typed_error() {
    let local = HandshakeIdentity::new(
        NodeName::parse("erly@127.0.0.1").unwrap(),
        0,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("nonexistent@127.0.0.1").unwrap();
    let result = PersistentTermClient::connect(&local, &peer, "cookie", &ConnectOptions::default());
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("expected ZeroCreation error, but connect succeeded"),
    };
    assert!(
        matches!(err, PersistentTermClientError::ZeroCreation(_)),
        "expected ZeroCreation error, got {err:?}"
    );
}
