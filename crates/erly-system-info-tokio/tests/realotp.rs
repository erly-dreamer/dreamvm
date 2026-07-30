//! Real-OTP integration coverage for the async system-info client.

use std::time::{Duration, Instant};

use erly_otp_harness::{OtpFixture, OtpNodeSpec, expected_otp_release};
use erly_system_info_tokio::{
    ConnectOptions, Endianness, MemoryType, NodeFilter, NodesInfoOptions, OsFamily, StatisticsKey,
    StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfoKey, SystemInfoTokioClient,
    SystemInfoTokioClientError, SystemInfoValue,
};

fn connect_options(fixture: &OtpFixture) -> ConnectOptions {
    ConnectOptions {
        epmd_address: ([127, 0, 0, 1], fixture.epmd_port()).into(),
        connect_timeout: Duration::from_secs(1),
        ..ConnectOptions::default()
    }
}

async fn connect_to_fixture(
    fixture: &OtpFixture,
) -> SystemInfoTokioClient<erly_erldist_tokio::DistConnection> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let local = fixture.local_identity("sysinfo_tokio_client");
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_owned();
    let options = connect_options(fixture);

    loop {
        assert!(
            Instant::now() < deadline,
            "warmed async system-info client not obtained within 10s"
        );
        let client = match SystemInfoTokioClient::connect(&local, &peer, &cookie, &options).await {
            Ok(client) => client,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        match client.schedulers_online().await {
            Ok(_) => return client,
            Err(SystemInfoTokioClientError::NodeDown { .. })
            | Err(SystemInfoTokioClientError::RpcTimeout { .. })
            | Err(SystemInfoTokioClientError::UnexpectedReply { .. }) => {
                client.close().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("schedulers_online sentinel failed: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_info_tokio_methods_round_trip_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("systeminfotokio")) {
        Some(fixture) => fixture,
        None => return,
    };
    let client = connect_to_fixture(&fixture).await;

    let release = client
        .system_info(SystemInfoKey::OtpRelease)
        .await
        .expect("system_info");
    let SystemInfoValue::String(release) = release else {
        panic!("expected string OTP release");
    };
    assert!(release.starts_with(&expected_otp_release()));

    let aggregate = client
        .system_info_many(&[
            SystemInfoKey::SchedulersOnline,
            SystemInfoKey::CompatRel,
            SystemInfoKey::OsType,
            SystemInfoKey::OsVersion,
            SystemInfoKey::Endian,
            SystemInfoKey::BreakIgnored,
            SystemInfoKey::ProcessCount,
            SystemInfoKey::EtsReallocMoves,
            SystemInfoKey::EtsAlwaysCompress,
            SystemInfoKey::Snifs,
            SystemInfoKey::SequentialTracer,
        ])
        .await
        .expect("system_info_many");
    assert!(aggregate.schedulers_online.is_some());
    assert!(aggregate.compat_rel.is_some_and(|release| release > 0));
    assert!(
        aggregate
            .os_type
            .as_ref()
            .is_some_and(|os_type| matches!(os_type.family, OsFamily::Unix | OsFamily::Win32))
    );
    assert!(aggregate.os_version.is_some());
    assert!(matches!(
        aggregate.endianness,
        Some(Endianness::Big | Endianness::Little)
    ));
    assert!(aggregate.break_ignored.is_some());
    assert!(aggregate.process_count.is_some());
    assert!(aggregate.ets_realloc_moves.is_some());
    assert!(aggregate.ets_always_compress.is_some());
    assert!(aggregate.snifs.is_some());
    assert!(aggregate.sequential_tracer.is_some());

    assert!(matches!(
        client
            .statistics(StatisticsKey::RunQueue)
            .await
            .expect("statistics"),
        StatisticsValue::Integer(_)
    ));
    let memory = client.memory().await.expect("memory");
    assert!(memory.total.is_some_and(|total| total > 0));
    assert!(
        client
            .memory_one(MemoryType::Total)
            .await
            .expect("memory_one")
            > 0
    );
    client.nodes().await.expect("nodes");
    let this_node = client
        .nodes_filtered(NodeFilter::This)
        .await
        .expect("nodes_filtered");
    assert!(this_node.contains(&fixture.peer_node_name()));
    let info = client
        .nodes_with_info(
            NodeFilter::This,
            NodesInfoOptions {
                connection_id: true,
                node_type: true,
            },
        )
        .await
        .expect("nodes_with_info");
    assert!(!info.is_empty());
    assert!(info[0].connection_id.is_some());
    assert!(info[0].node_type.is_some());

    let previous = client
        .system_flag(SystemFlag::BacktraceDepth(8))
        .await
        .expect("set backtrace_depth");
    let previous = match previous {
        SystemFlagPrevious::UnsignedInteger(value) => {
            u32::try_from(value).expect("backtrace depth fits u32")
        }
        other => panic!("expected previous backtrace depth, got {other:?}"),
    };
    client
        .system_flag(SystemFlag::BacktraceDepth(previous))
        .await
        .expect("restore backtrace_depth");
    assert!(client.schedulers_online().await.expect("schedulers_online") >= 1);

    assert!(client.close().await.clean);
}
