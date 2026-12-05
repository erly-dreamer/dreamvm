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
    assert_eq!(object.module, Atom::known("code"));
    assert!(object.filename.ends_with("/code.beam"));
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
    // A preloaded module is refused at finish-loading: after preparation
    // succeeds, OTP's finish-loading pass checks stickiness
    // (`lib/kernel/src/code_server.erl:1222`), and the preloaded area is
    // sticky. Observed against pinned OTP 29.1.2:
    // `code:atomic_load([erlang])` returns {error, [{erlang,
    // sticky_directory}]}.
    assert_eq!(
        client
            .atomic_load(&[AtomicLoadItem::Module(Atom::known("erlang"))])
            .await
            .expect("atomic_load preloaded module"),
        AtomicLoadOutcome::Failed(vec![(
            Atom::known("erlang"),
            AtomicLoadErrorReason::StickyDirectory
        )])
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

    // Disposable compiled BEAM: mixed with a missing module the request
    // fails with `nofile` and the candidate stays unloaded; alone it is
    // accepted, loaded, and reported under the request's filename.
    // Observed against pinned OTP 29.1.2.
    let module_name = "erly_code_tokio_atomic_probe";
    let probe_source = format!("-module({module_name}).\n-export([hello/0]).\nhello() -> world.\n");
    let beam = crate::compile_beam_bytes(&fixture, module_name, &probe_source);
    let probe = Atom::known(module_name);
    assert_eq!(
        client
            .atomic_load(&[
                AtomicLoadItem::Binary {
                    module: probe.clone(),
                    filename: format!("{module_name}.beam"),
                    binary: beam.clone(),
                },
                AtomicLoadItem::Module(Atom::known("erly_code_tokio_atomic_absent")),
            ])
            .await
            .expect("atomic_load mixed candidate"),
        AtomicLoadOutcome::Failed(vec![(
            Atom::known("erly_code_tokio_atomic_absent"),
            AtomicLoadErrorReason::NoFile
        )])
    );
    assert_eq!(
        client
            .is_loaded(&probe)
            .await
            .expect("is_loaded after failed mix"),
        None,
        "a failed atomic load must leave the candidate unloaded"
    );
    assert_eq!(
        client
            .atomic_load(&[AtomicLoadItem::Binary {
                module: probe.clone(),
                filename: format!("{module_name}.beam"),
                binary: beam,
            }])
            .await
            .expect("atomic_load accepted candidate"),
        AtomicLoadOutcome::Loaded
    );
    assert_eq!(
        client
            .is_loaded(&probe)
            .await
            .expect("is_loaded after accept"),
        Some(ModuleSource::File(format!("{module_name}.beam"))),
        "the accepted candidate must be reported under the request's filename"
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
