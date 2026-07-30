//! Real-OTP integration coverage for the async persistent-term client.

use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_otp_harness::{OtpFixture, OtpNodeSpec};
use erly_persistent_term_tokio::{
    ConnectOptions, PersistentTermTokioClient, PersistentTermTokioClientError,
};
use erly_symbols::Atom;

fn connect_options(fixture: &OtpFixture) -> ConnectOptions {
    ConnectOptions {
        epmd_address: ([127, 0, 0, 1], fixture.epmd_port()).into(),
        connect_timeout: Duration::from_secs(1),
        ..ConnectOptions::default()
    }
}

async fn connect_to_fixture(
    fixture: &OtpFixture,
) -> PersistentTermTokioClient<erly_erldist_tokio::DistConnection> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let local = fixture.local_identity("persistent_term_tokio_client");
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_owned();
    let options = connect_options(fixture);

    loop {
        assert!(
            Instant::now() < deadline,
            "warmed async persistent-term client not obtained within 10s"
        );
        let client =
            match PersistentTermTokioClient::connect(&local, &peer, &cookie, &options).await {
                Ok(client) => client,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
        match client.info().await {
            Ok(_) => return client,
            Err(PersistentTermTokioClientError::NodeDown { .. })
            | Err(PersistentTermTokioClientError::RpcTimeout { .. })
            | Err(PersistentTermTokioClientError::UnexpectedReply { .. }) => {
                client.close().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("info sentinel failed: {error:?}"),
        }
    }
}

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("test atom"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_term_tokio_methods_round_trip_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("persistenttermtokio")) {
        Some(fixture) => fixture,
        None => return,
    };
    let client = connect_to_fixture(&fixture).await;

    let info = client.info().await.expect("info");
    assert!(info.memory > 0);
    client.get_all().await.expect("get_all");

    let absent_key = atom("erly_pt_tokio_absent_key");
    let default = atom("erly_pt_tokio_default");
    assert_eq!(
        client
            .get_with_default(absent_key.clone(), default.clone())
            .await
            .expect("get_with_default"),
        default
    );
    assert_eq!(client.get(absent_key).await.expect("get absent"), None);

    let key = atom("erly_pt_tokio_roundtrip_key");
    let value = Term::Integer(1234);
    client.put(key.clone(), value.clone()).await.expect("put");
    assert_eq!(
        client.get(key.clone()).await.expect("get present"),
        Some(value)
    );

    let put_new_key = atom("erly_pt_tokio_put_new_key");
    let put_new_value = Term::Integer(5678);
    client
        .put_new(put_new_key.clone(), put_new_value.clone())
        .await
        .expect("put_new new key");
    client
        .put_new(put_new_key.clone(), put_new_value)
        .await
        .expect("put_new same value");
    let err = client
        .put_new(put_new_key.clone(), Term::Integer(8765))
        .await
        .expect_err("put_new different existing value");
    assert!(matches!(err, PersistentTermTokioClientError::BadRpc { .. }));
    assert!(client.erase(put_new_key).await.expect("erase put_new key"));

    assert!(client.erase(key.clone()).await.expect("erase present"));
    assert!(!client.erase(key).await.expect("erase absent"));

    assert!(client.close().await.clean);
}
