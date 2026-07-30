//! Real-OTP integration coverage for the async process-info client.

use std::time::{Duration, Instant};

use erly_otp_harness::{OtpFixture, OtpNodeSpec};
use erly_process_info_tokio::{
    ConnectOptions, Item, ProcessInfoTokioClient, ProcessInfoTokioClientError, ProcessStatus,
};
use erly_symbols::{Atom, Pid};

fn connect_options(fixture: &OtpFixture) -> ConnectOptions {
    ConnectOptions {
        epmd_address: ([127, 0, 0, 1], fixture.epmd_port()).into(),
        connect_timeout: Duration::from_secs(1),
        ..ConnectOptions::default()
    }
}

async fn connect_to_fixture(
    fixture: &OtpFixture,
) -> ProcessInfoTokioClient<erly_erldist_tokio::DistConnection> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let local = fixture.local_identity("process_info_tokio_client");
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_owned();
    let options = connect_options(fixture);

    loop {
        assert!(
            Instant::now() < deadline,
            "warmed async process-info client not obtained within 10s"
        );
        let client = match ProcessInfoTokioClient::connect(&local, &peer, &cookie, &options).await {
            Ok(client) => client,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        match client.list_processes().await {
            Ok(_) => return client,
            Err(ProcessInfoTokioClientError::NodeDown { .. })
            | Err(ProcessInfoTokioClientError::RpcTimeout { .. })
            | Err(ProcessInfoTokioClientError::UnexpectedReply { .. }) => {
                client.close().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("list_processes sentinel failed: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_info_tokio_methods_round_trip_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("processinfotokio")) {
        Some(fixture) => fixture,
        None => return,
    };
    let client = connect_to_fixture(&fixture).await;

    let pids = client.list_processes().await.expect("list_processes");
    assert!(!pids.is_empty());

    let mut code_server = None;
    for pid in pids {
        if let Some(info) = client.info(pid.clone()).await.expect("info")
            && info
                .registered_name
                .as_ref()
                .is_some_and(|name| name.as_str() == "code_server")
        {
            code_server = Some(pid);
            break;
        }
    }
    let code_server = code_server.expect("code_server process");

    let selected = client
        .info_items(
            code_server.clone(),
            &[Item::RegisteredName, Item::Status, Item::MessageQueueLen],
        )
        .await
        .expect("info_items")
        .expect("code_server alive");
    assert!(
        selected
            .registered_name
            .as_ref()
            .is_some_and(|name| name.as_str() == "code_server")
    );
    assert!(matches!(
        selected.status,
        Some(
            ProcessStatus::Waiting
                | ProcessStatus::Running
                | ProcessStatus::Runnable
                | ProcessStatus::GarbageCollecting
                | ProcessStatus::Suspended
        )
    ));
    assert!(selected.message_queue_len.is_some());

    let previous = client
        .process_flag_save_calls(code_server.clone(), 5)
        .await
        .expect("set save_calls");
    let observed = client
        .process_flag_save_calls(code_server, previous)
        .await
        .expect("restore save_calls");
    assert_eq!(observed, 5);

    let foreign = Pid::new(Atom::known("foreign@127.0.0.1"), 1, 0, 1);
    let error = client
        .process_flag_save_calls(foreign, 1)
        .await
        .expect_err("non-local pid");
    assert!(matches!(error, ProcessInfoTokioClientError::BadRpc { .. }));

    assert!(client.close().await.clean);
}
