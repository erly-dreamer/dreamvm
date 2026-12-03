use std::io;
use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec};
use erly_dist::tokio::{DistTokioError, EpmdTokioError, TimeoutStage};
use erly_inspect::code::tokio::{
    AtomicLoadErrorReason, AtomicLoadItem, AtomicLoadOutcome, CodeMode, CodeTokioClient,
    CodeTokioClientError, ConnectOptions, DebugInfo, DocOutcome, DocSource, ModuleSource,
    ModuleStatus, PathCache, PathNameOrDir,
};
use erly_symbols::Atom;

/// Connect failures worth another warmup attempt, matched from the typed
/// variants before rendering: an unregistered EPMD name, an EPMD daemon
/// that is itself still unreachable, a connect-stage deadline, or a
/// refused/unready dist socket. Every other error is a permanent setup
/// failure and surfaces immediately with its context.
fn is_transient_connect_error(error: &CodeTokioClientError) -> bool {
    let CodeTokioClientError::Connect(dist) = error else {
        return false;
    };
    match dist {
        DistTokioError::PeerNotRegistered { .. } => true,
        DistTokioError::Timeout {
            stage: TimeoutStage::Connect,
        } => true,
        // During fixture boot the EPMD daemon itself may be unreachable;
        // an EPMD decode failure is permanent.
        DistTokioError::EpmdLookup(source) => matches!(
            source,
            EpmdTokioError::Connect { source, .. }
                if matches!(
                    source.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                )
        ),
        DistTokioError::Connect { source, .. } => matches!(
            source.kind(),
            io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ),
        _ => false,
    }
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
) -> CodeTokioClient<erly_dist::tokio::DistConnection> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let local = fixture.local_identity("code_tokio_code_tokio_client");
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_owned();
    let options = connect_options(fixture);

    loop {
        assert!(
            Instant::now() < deadline,
            "warmed async code client not obtained within 10s"
        );
        let client = match CodeTokioClient::connect(&local, &peer, &cookie, &options).await {
            Ok(client) => client,
            Err(error) if is_transient_connect_error(&error) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            Err(error) => panic!("permanent connect failure: {error:?}"),
        };
        match client.all_loaded().await {
            Ok(_) => return client,
            Err(CodeTokioClientError::NodeDown { .. })
            | Err(CodeTokioClientError::RpcTimeout { .. }) => {
                client.close().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("all_loaded sentinel failed: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_tokio_methods_round_trip_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("codetokio")) {
        Some(fixture) => fixture,
        None => return,
    };
    let client = connect_to_fixture(&fixture).await;

    let modules = client.all_loaded().await.expect("all_loaded");
    assert!(
        modules
            .iter()
            .any(|entry| entry.module.as_str() == "kernel")
    );

    let kernel = Atom::known("kernel");
    assert!(matches!(
        client.which(&kernel).await.expect("which kernel"),
        Some(ModuleSource::File(path)) if path.ends_with("/kernel.beam")
    ));
    assert_eq!(
        client
            .which(&Atom::known("erly_code_tokio_absent"))
            .await
            .expect("which absent"),
        None
    );
    assert!(matches!(
        client
            .where_is_file("code.beam")
            .await
            .expect("where_is_file"),
        Some(path) if path.ends_with("/code.beam")
    ));
    assert!(matches!(
        client.is_loaded(&kernel).await.expect("is_loaded"),
        Some(ModuleSource::File(path)) if path.ends_with("/kernel.beam")
    ));
    assert_eq!(
        client.module_status(&kernel).await.expect("module_status"),
        ModuleStatus::Loaded
    );
    assert!(!client.get_path().await.expect("get_path").is_empty());
    assert_eq!(
        client.get_mode().await.expect("get_mode"),
        CodeMode::Interactive
    );

    let object = client
        .get_object_code(&Atom::known("code"))
        .await
        .expect("get_object_code")
        .expect("code object exists");
    assert_eq!(
        client
            .module_md5(&object.binary)
            .await
            .expect("module_md5")
            .expect("valid BEAM md5")
            .len(),
        16
    );
    assert!(
        client
            .get_chunk(&object.binary, "AtU8")
            .await
            .expect("get_chunk")
            .is_some()
    );
    assert!(matches!(
        client
            .get_doc_with_sources(&Atom::known("code"), &[DocSource::Eep48])
            .await
            .expect("get_doc eep48"),
        DocOutcome::Found(_)
    ));
    assert!(matches!(
        client
            .get_debug_info(&Atom::known("code"))
            .await
            .expect("get_debug_info"),
        DebugInfo::None | DebugInfo::Lines(_)
    ));
    assert_eq!(
        client.atomic_load(&[]).await.expect("atomic_load empty"),
        AtomicLoadOutcome::Loaded
    );
    assert_eq!(
        client
            .atomic_load(&[AtomicLoadItem::Module(Atom::known(
                "erly_code_tokio_absent"
            ))])
            .await
            .expect("atomic_load absent"),
        AtomicLoadOutcome::Failed(vec![(
            Atom::known("erly_code_tokio_absent"),
            AtomicLoadErrorReason::NoFile
        )])
    );
    assert!(
        client
            .modified_modules()
            .await
            .expect("modified_modules")
            .is_empty()
    );

    let absent_dirs = vec!["/definitely/absent/erly_inspect::code::tokio".to_owned()];
    client.add_paths(&absent_dirs).await.expect("add_paths");
    client
        .add_pathsa_cache(&absent_dirs, PathCache::NoCache)
        .await
        .expect("add_pathsa nocache");
    client
        .add_pathsz_cache(&absent_dirs, PathCache::Cache)
        .await
        .expect("add_pathsz cache");
    client
        .del_paths(&[
            PathNameOrDir::Name(Atom::known("erly_code_tokio_absent")),
            PathNameOrDir::Dir("/definitely/absent/erly_inspect::code::tokio".to_owned()),
        ])
        .await
        .expect("del_paths");
    client.clear_cache().await.expect("clear_cache");

    assert!(client.close().await.clean);
}
