use std::time::Duration;

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec, expected_otp_major, selected_otp_version,
};
use erly_etf::Term;
use erly_inspect::persistent_term::tokio::{
    ConnectOptions, PersistentTermTokioClient, PersistentTermTokioClientError,
};
use erly_symbols::Atom;

/// `persistent_term:put_new/2` was introduced in OTP 28.4
/// (`erts/preloaded/src/persistent_term.erl`); older selectable peers do not
/// export it, so the put_new assertions only run when the selected peer
/// supports it.
fn put_new_available() -> bool {
    let (major, minor) = match selected_otp_version() {
        Some(version) => {
            let mut parts = version.split('.');
            let major = parts
                .next()
                .and_then(|part| part.parse::<u32>().ok())
                .unwrap_or(0);
            let minor = parts
                .next()
                .and_then(|part| part.parse::<u32>().ok())
                .unwrap_or(0);
            (major, minor)
        }
        None => (expected_otp_major(), 0),
    };
    major > 28 || (major == 28 && minor >= 4)
}

fn connect_options(fixture: &OtpFixture) -> ConnectOptions {
    ConnectOptions {
        epmd_address: ([127, 0, 0, 1], fixture.epmd_port()).into(),
        connect_timeout: Duration::from_secs(1),
        ..ConnectOptions::default()
    }
}

async fn connect_to_fixture(
    fixture: &OtpFixture,
) -> PersistentTermTokioClient<erly_dist::tokio::DistConnection> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let local = fixture.local_identity("persistent_term_tokio_persistent_term_tokio_client");
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_owned();
    let options = connect_options(fixture);

    loop {
        // The whole attempt (transport setup plus the info sentinel) is
        // bounded by the remaining warmup budget, so the warmup cannot
        // report success after its stated deadline.
        let attempt = async {
            let client =
                match PersistentTermTokioClient::connect(&local, &peer, &cookie, &options).await {
                    Ok(client) => client,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        return None;
                    }
                };
            match client.info().await {
                Ok(_) => Some(client),
                Err(PersistentTermTokioClientError::NodeDown { .. })
                | Err(PersistentTermTokioClientError::RpcTimeout { .. })
                | Err(PersistentTermTokioClientError::UnexpectedReply { .. }) => {
                    client.close().await;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    None
                }
                Err(error) => panic!("info sentinel failed: {error:?}"),
            }
        };
        match tokio::time::timeout_at(deadline, attempt).await {
            Ok(Some(client)) => {
                // Tokio polls the inner future before the timer, so a reply
                // and the deadline can both be ready on the same poll; a
                // success past the deadline is not a warm-up success.
                if tokio::time::Instant::now() >= deadline {
                    client.close().await;
                    panic!("warmed async persistent-term client not obtained within 10s");
                }
                return client;
            }
            Ok(None) => {}
            Err(_elapsed) => {
                panic!("warmed async persistent-term client not obtained within 10s")
            }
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

    if put_new_available() {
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
    } else {
        eprintln!("skipping put_new assertions: persistent_term:put_new/2 requires OTP 28.4+");
    }

    assert!(client.erase(key.clone()).await.expect("erase present"));
    assert!(!client.erase(key).await.expect("erase absent"));

    assert!(client.close().await.clean);
}
