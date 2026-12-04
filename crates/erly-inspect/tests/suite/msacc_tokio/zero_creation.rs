use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_inspect::msacc::tokio::{ConnectOptions, MsaccTokioClient, MsaccTokioClientError};
use erly_symbols::NodeName;

#[tokio::test]
async fn connect_with_zero_creation_returns_typed_error_before_network_io() {
    let local = HandshakeIdentity::new(
        NodeName::parse("erly@127.0.0.1").unwrap(),
        0,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("nonexistent@127.0.0.1").unwrap();
    let result =
        MsaccTokioClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).await;
    assert!(matches!(
        result,
        Err(MsaccTokioClientError::ZeroCreation(_))
    ));
}
