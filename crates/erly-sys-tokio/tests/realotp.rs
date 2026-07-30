//! Real-OTP integration coverage for the async sys client.

use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_otp_harness::{OtpFixture, OtpNodeSpec};
use erly_symbols::Atom;
use erly_sys::{LogFlag, StatisticsFlag, SysState, name_local};
use erly_sys_tokio::{ConnectOptions, SysTokioClient, SysTokioClientError};

fn code_server_name() -> Term {
    name_local(Atom::known("code_server"))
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
) -> SysTokioClient<erly_erldist_tokio::DistConnection> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let local = fixture.local_identity("sys_tokio_client");
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_owned();
    let options = connect_options(fixture);

    loop {
        assert!(
            Instant::now() < deadline,
            "warmed async sys client not obtained within 10s"
        );
        let client = match SysTokioClient::connect(&local, &peer, &cookie, &options).await {
            Ok(client) => client,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        match client.get_status(code_server_name()).await {
            Ok(_) => return client,
            Err(SysTokioClientError::NodeDown { .. })
            | Err(SysTokioClientError::RpcTimeout { .. })
            | Err(SysTokioClientError::UnexpectedReply { .. })
            | Err(SysTokioClientError::DecodeStatus { .. }) => {
                client.close().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("get_status sentinel failed: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sys_tokio_methods_round_trip_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("systokio")) {
        Some(fixture) => fixture,
        None => return,
    };
    let client = connect_to_fixture(&fixture).await;
    let name = code_server_name();

    let status = client.get_status(name.clone()).await.expect("get_status");
    assert_eq!(status.module.as_str(), "code_server");
    assert_eq!(status.sys_state, SysState::Running);

    let state = client
        .get_state(name.clone())
        .await
        .expect("get_state preserves raw reply");
    assert!(
        matches!(
            &state,
            Term::Tuple(fields)
                if fields.len() == 2
                    && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "badrpc")
        ),
        "code_server get_state should preserve the ambiguous badrpc-shaped state"
    );

    client.log(name.clone(), LogFlag::Get).await.expect("log");
    client
        .statistics(name, StatisticsFlag::Get)
        .await
        .expect("statistics");

    assert!(client.close().await.clean);
}
