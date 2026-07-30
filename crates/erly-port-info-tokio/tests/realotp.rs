//! Live port inspection against the mise-pinned OTP.

use std::time::{Duration, Instant};

use erly_otp_harness::{OtpFixture, OtpNodeSpec};
use erly_port_info_tokio::{
    ConnectOptions, Item, PortInfoItem, PortInfoTokioClient, PortInfoTokioClientError,
};

fn options(fixture: &OtpFixture) -> ConnectOptions {
    ConnectOptions {
        epmd_address: ([127, 0, 0, 1], fixture.epmd_port()).into(),
        connect_timeout: Duration::from_secs(1),
        ..ConnectOptions::default()
    }
}

async fn connect(fixture: &OtpFixture) -> PortInfoTokioClient<erly_erldist_tokio::DistConnection> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let local = fixture.local_identity("port_info_tokio");
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_owned();
    let options = options(fixture);

    loop {
        assert!(Instant::now() < deadline, "port-info client did not warm");
        let client = match PortInfoTokioClient::connect(&local, &peer, &cookie, &options).await {
            Ok(client) => client,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        match client.ports().await {
            Ok(_) => return client,
            Err(PortInfoTokioClientError::NodeDown { .. })
            | Err(PortInfoTokioClientError::RpcTimeout { .. }) => {
                let _ = client.close().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("ports sentinel failed: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn port_info_tokio_round_trips_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("portinfotokio")) {
        Some(fixture) => fixture,
        None => return,
    };
    let client = connect(&fixture).await;

    let ports = client.ports().await.expect("ports");
    assert!(!ports.is_empty());
    let port = ports[0].clone();

    let info = client.info(port.clone()).await.expect("info");
    assert_eq!(info.id, Some(port.id()));
    assert!(info.connected.is_some());
    assert!(info.name.is_some());

    let items = [
        Item::Connected,
        Item::Id,
        Item::Input,
        Item::Links,
        Item::Locking,
        Item::Memory,
        Item::Monitors,
        Item::MonitoredBy,
        Item::Name,
        Item::OsPid,
        Item::Output,
        Item::Parallelism,
        Item::QueueSize,
        Item::RegisteredName,
    ];
    for item in items {
        let result = client
            .info_item(port.clone(), item)
            .await
            .expect("info_item");
        assert!(result.is_some(), "live system port returned undefined");
    }
    assert_eq!(
        client.info_item(port.clone(), Item::Id).await.expect("id"),
        Some(PortInfoItem::Id(port.id()))
    );

    assert!(client.close().await.clean);
}
