//! Peer-free local identity validation.

use erly_port_info_tokio::{
    ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, PortInfoTokioClient,
    PortInfoTokioClientError,
};
use erly_symbols::NodeName;

#[tokio::test]
async fn zero_creation_fails_before_network_io() {
    let local = HandshakeIdentity::new(
        NodeName::parse("inspector@127.0.0.1").unwrap(),
        0,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("absent@127.0.0.1").unwrap();
    let result =
        PortInfoTokioClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).await;
    assert!(matches!(
        result,
        Err(PortInfoTokioClientError::ZeroCreation(_))
    ));
}
