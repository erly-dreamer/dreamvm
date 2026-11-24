//! Integration tests for mutual-TLS X.509 CN/SAN node-name pinning on [`NamedVm`]
//! and live multi-stream QUIC (`inet_quic_dist`) clustering (`64` causal actor lanes,
//! `>= 256 KiB` Stream Class 2 ephemeral bulk transfers, and remote monitor teardown).

#![cfg(feature = "cluster")]

#[cfg(feature = "tls")]
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(feature = "tls")]
use std::path::PathBuf;
#[cfg(feature = "tls")]
use std::time::Duration;

#[cfg(feature = "tls")]
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DnType, IsCa, KeyPair,
    PKCS_ECDSA_P256_SHA256, SanType,
};

#[cfg(feature = "tls")]
struct TestCa {
    _dir: tempfile::TempDir,
    ca_cert: Certificate,
    ca_key: KeyPair,
    ca_pem: PathBuf,
}

#[cfg(feature = "tls")]
impl TestCa {
    fn new() -> Self {
        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate CA key");
        let mut params = CertificateParams::new(Vec::new()).expect("CA params");
        params
            .distinguished_name
            .push(DnType::CommonName, "DREAM Test Cluster CA");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = params.self_signed(&ca_key).expect("self-sign CA");
        let dir = tempfile::tempdir().expect("tempdir");
        let ca_pem = dir.path().join("ca.pem");
        std::fs::write(&ca_pem, ca_cert.pem()).expect("write CA pem");
        Self {
            _dir: dir,
            ca_cert,
            ca_key,
            ca_pem,
        }
    }

    fn issue_leaf(&self, label: &str, dns_sans: &[&str], ip_sans: &[IpAddr]) -> (PathBuf, PathBuf) {
        let leaf_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
        let mut params = CertificateParams::new(Vec::new()).expect("leaf params");
        params
            .distinguished_name
            .push(DnType::CommonName, label.to_owned());
        for &dns in dns_sans {
            params
                .subject_alt_names
                .push(SanType::DnsName(dns.try_into().expect("valid DNS SAN")));
        }
        for &ip in ip_sans {
            params.subject_alt_names.push(SanType::IpAddress(ip));
        }
        let cert = params
            .signed_by(&leaf_key, &self.ca_cert, &self.ca_key)
            .expect("sign leaf");
        let cert_path = self._dir.path().join(format!("{label}.crt.pem"));
        let key_path = self._dir.path().join(format!("{label}.key.pem"));
        std::fs::write(&cert_path, cert.pem()).expect("write cert");
        std::fs::write(&key_path, leaf_key.serialize_pem()).expect("write key");
        (cert_path, key_path)
    }
}

#[cfg(feature = "tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn named_vm_mutual_tls_enforces_x509_cn_san_node_name_pinning() {
    use dreamvm_cluster::{EpmdLease, EpmdStrategy, NodeTlsConfig};
    use dreamvm_host_runtime::embedded::{NamedNodeConfig, NamedVm};
    use dreamvm_host_runtime::{AsyncCtx, Delivery, ProcessSpec, ShutdownOutcome, VmConfig};
    use erly_symbols::{Atom, NodeName, Pid};

    let pki = TestCa::new();
    let (alpha_cert, alpha_key) =
        pki.issue_leaf("alpha-leaf", &[], &[IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let (beta_cert, beta_key) =
        pki.issue_leaf("beta-leaf", &[], &[IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    // Issued by the SAME trusted CA, but only for `intruder.internal` (NOT `127.0.0.1`!).
    let (wrong_san_cert, wrong_san_key) =
        pki.issue_leaf("intruder-leaf", &["intruder.internal"], &[]);

    let epmd = EpmdLease::start(
        EpmdStrategy::Private,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start private EPMD");

    let alpha_name = NodeName::parse("alpha@127.0.0.1").unwrap();
    let beta_name = NodeName::parse("beta@127.0.0.1").unwrap();
    let intruder_name = NodeName::parse("intruder@127.0.0.1").unwrap();

    let alpha = NamedVm::start(
        VmConfig::new(),
        NamedNodeConfig::new(alpha_name.clone(), "pin-cookie")
            .epmd(EpmdStrategy::External, epmd.address())
            .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .tls(NodeTlsConfig::mutual_auth(
                &alpha_cert,
                &alpha_key,
                &pki.ca_pem,
            )),
    )
    .await
    .expect("start alpha");

    let beta = NamedVm::start(
        VmConfig::new(),
        NamedNodeConfig::new(beta_name.clone(), "pin-cookie")
            .epmd(EpmdStrategy::External, epmd.address())
            .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .tls(NodeTlsConfig::mutual_auth(
                &beta_cert,
                &beta_key,
                &pki.ca_pem,
            )),
    )
    .await
    .expect("start beta");

    let intruder = NamedVm::start(
        VmConfig::new(),
        NamedNodeConfig::new(intruder_name.clone(), "pin-cookie")
            .epmd(EpmdStrategy::External, epmd.address())
            .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .tls(NodeTlsConfig::mutual_auth(
                &wrong_san_cert,
                &wrong_san_key,
                &pki.ca_pem,
            )),
    )
    .await
    .expect("start intruder");

    // 1. Valid per-node SAN (`127.0.0.1`) succeeds and exchanges messages over mutual TLS.
    assert!(alpha.connect(&beta_name).await.expect("alpha -> beta mTLS"));
    let beta_echo = beta
        .node()
        .spawn_process(
            ProcessSpec::async_task(|mut ctx| async move {
                if let Some(Delivery::Info((reply_to, text))) = ctx.recv::<(Pid, String)>().await {
                    ctx.send(reply_to, format!("echo:{text}"))
                        .await
                        .expect("send echo");
                }
                Ok(())
            })
            .registered(Atom::from_static("mtls_echo")),
        )
        .await
        .expect("spawn echo");

    let alpha_node = alpha.node().clone();
    let target = (Atom::from_static("mtls_echo"), beta_name.clone());
    let reply: String = alpha
        .node()
        .with_process(async move |ctx: &mut AsyncCtx| {
            let self_pid = ctx.self_pid();
            alpha_node
                .send(target, (self_pid, "pinned".to_owned()))
                .await
                .unwrap();
            match ctx.recv_timeout::<String>(Duration::from_secs(3)).await {
                Ok(Delivery::Info(s)) => s,
                other => panic!("unexpected reply: {other:?}"),
            }
        })
        .await
        .expect("with_process");
    assert_eq!(reply, "echo:pinned");
    let _ = tokio::time::timeout(Duration::from_secs(2), beta_echo.wait()).await;

    // 2. Initiator-side pin (`alpha -> intruder`): `intruder` presents a CA-valid cert for
    //    `intruder.internal` while `alpha` dials `intruder@127.0.0.1` -> MUST reject!
    assert!(
        alpha.connect(&intruder_name).await.is_err(),
        "initiator CN/SAN pin must reject CA-valid cert with mismatched SAN"
    );
    assert!(!alpha.connected_nodes().contains(&intruder_name));

    // 3. Acceptor-side post-handshake pin (`intruder -> alpha`): `intruder` dials `alpha`
    //    (whose cert matches `127.0.0.1`), completes TLS, claims `intruder@127.0.0.1` in
    //    `send_name`, and `alpha` rejects `intruder`'s client cert before admission!
    let _ = intruder.connect(&alpha_name).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !alpha.connected_nodes().contains(&intruder_name),
        "acceptor CN/SAN pin must reject client cert whose SAN does not match claimed NodeName"
    );

    assert_eq!(intruder.stop().await.unwrap(), ShutdownOutcome::Drained);
    assert_eq!(beta.stop().await.unwrap(), ShutdownOutcome::Drained);
    assert_eq!(alpha.stop().await.unwrap(), ShutdownOutcome::Drained);
    epmd.shutdown().await;
}

#[cfg(feature = "quic")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_two_node_multistream_quic_causal_lanes_bulk_offload_and_monitor_down() {
    use dreamvm_cluster::{EpmdLease, EpmdStrategy, NodeQuicConfig};
    use dreamvm_host_runtime::embedded::{NamedNodeConfig, NamedVm};
    use dreamvm_host_runtime::{
        AsyncCtx, Delivery, DownObject, ProcessSpec, ShutdownOutcome, VmConfig,
    };
    use dreamvm_nif::Bytes;
    use erly_symbols::{Atom, NodeName, Pid};

    let pki = TestCa::new();
    let (q1_cert, q1_key) = pki.issue_leaf("q1-leaf", &[], &[IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let (q2_cert, q2_key) = pki.issue_leaf("q2-leaf", &[], &[IpAddr::V4(Ipv4Addr::LOCALHOST)]);

    let epmd = EpmdLease::start(
        EpmdStrategy::Private,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start private EPMD");

    let q1_name = NodeName::parse("quic_one@127.0.0.1").unwrap();
    let q2_name = NodeName::parse("quic_two@127.0.0.1").unwrap();

    let q1_cfg = NodeQuicConfig::mutual_auth(&q1_cert, &q1_key, &pki.ca_pem)
        .with_causal_lanes(64)
        .with_bulk_threshold_bytes(256 * 1024);
    let q2_cfg = NodeQuicConfig::mutual_auth(&q2_cert, &q2_key, &pki.ca_pem)
        .with_causal_lanes(64)
        .with_bulk_threshold_bytes(256 * 1024);

    let vm1 = NamedVm::start(
        VmConfig::new(),
        NamedNodeConfig::new(q1_name.clone(), "quic-cookie")
            .epmd(EpmdStrategy::External, epmd.address())
            .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .net_ticktime(Duration::from_secs(10))
            .quic(q1_cfg),
    )
    .await
    .expect("start QUIC node 1");

    let vm2 = NamedVm::start(
        VmConfig::new(),
        NamedNodeConfig::new(q2_name.clone(), "quic-cookie")
            .epmd(EpmdStrategy::External, epmd.address())
            .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .net_ticktime(Duration::from_secs(10))
            .quic(q2_cfg),
    )
    .await
    .expect("start QUIC node 2");

    assert!(vm1.connect(&q2_name).await.expect("connect over QUIC"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !vm2.connected_nodes().contains(&q1_name) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "vm2 did not observe vm1"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Spawn 8 distinct receiver processes on `vm2` to fan traffic across multiple
    // Stream Class 1 causal QUIC lanes while verifying strict per-receiver FIFO order!
    let mut worker_pids = Vec::with_capacity(8);
    let mut worker_handles = Vec::with_capacity(8);
    for worker_idx in 0..8usize {
        let handle = vm2
            .node()
            .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
                let mut reply_target: Option<Pid> = None;
                for expected_seq in 0..16u64 {
                    match ctx.recv_timeout::<(Pid, u64)>(Duration::from_secs(5)).await {
                        Ok(Delivery::Info((sender, seq))) => {
                            assert_eq!(
                                seq, expected_seq,
                                "worker {worker_idx} observed out-of-order causal sequence"
                            );
                            reply_target = Some(sender);
                        }
                        other => panic!("worker {worker_idx} unexpected delivery: {other:?}"),
                    }
                }
                if let Some(sender) = reply_target {
                    ctx.send(sender, (worker_idx as u64, 16u64))
                        .await
                        .expect("send causal ack");
                }
                Ok(())
            }))
            .await
            .expect("spawn causal worker");
        worker_pids.push(handle.pid().clone());
        worker_handles.push(handle);
    }

    // Spawn a bulk-echo receiver on `vm2` that receives a `384 KiB` (`> 256 KiB`) binary
    // over a Stream Class 2 ephemeral bulk QUIC stream and echoes its checksum + size back,
    // then stays alive so `vm1` can observe a remote monitor `'DOWN'` on node disconnect!
    let bulk_echo = vm2
        .node()
        .spawn_process(
            ProcessSpec::async_task(|mut ctx| async move {
                if let Some(Delivery::Info((reply_to, payload))) = ctx.recv::<(Pid, Bytes)>().await
                {
                    let checksum: u64 = payload
                        .as_slice()
                        .iter()
                        .fold(0u64, |acc, &b| acc.wrapping_add(u64::from(b)));
                    // Echo both checksum and the `384 KiB` payload back so both directions
                    // exercise Stream Class 2 ephemeral bulk transfers!
                    ctx.send(reply_to, (checksum, payload))
                        .await
                        .expect("send bulk echo");
                }
                // Park until `vm2` shuts down so `vm1`'s remote monitor fires `'DOWN'`.
                let _ = ctx.recv::<()>().await;
                Ok(())
            })
            .registered(Atom::from_static("quic_bulk_echo")),
        )
        .await
        .expect("spawn bulk echo");
    let bulk_echo_pid = bulk_echo.pid().clone();

    let payload_len = 384 * 1024;
    let large_bytes: Vec<u8> = (0..payload_len)
        .map(|i| ((i * 31 + 7) & 0xFF) as u8)
        .collect();
    let expected_sum: u64 = large_bytes
        .iter()
        .fold(0u64, |acc, &b| acc.wrapping_add(u64::from(b)));

    let vm1_node = vm1.node().clone();
    let q2_for_client = q2_name.clone();
    let pids_for_client = worker_pids.clone();
    let bytes_for_client = Bytes::from(large_bytes.clone());
    let (echoed_sum, echoed_len) = vm1
        .node()
        .with_process(async move |ctx: &mut AsyncCtx| {
            let self_pid = ctx.self_pid();
            for seq in 0..16u64 {
                for target_pid in &pids_for_client {
                    ctx.send(target_pid.clone(), (self_pid.clone(), seq))
                        .await
                        .expect("send causal");
                }
            }
            for _ in 0..8 {
                match ctx.recv_timeout::<(u64, u64)>(Duration::from_secs(5)).await {
                    Ok(Delivery::Info((_idx, count))) => assert_eq!(count, 16),
                    other => panic!("unexpected causal summary: {other:?}"),
                }
            }

            vm1_node
                .send(
                    (Atom::from_static("quic_bulk_echo"), q2_for_client),
                    (self_pid, bytes_for_client),
                )
                .await
                .expect("send 384 KiB bulk payload");

            match ctx
                .recv_timeout::<(u64, Bytes)>(Duration::from_secs(5))
                .await
            {
                Ok(Delivery::Info((sum, echoed))) => (sum, echoed.len()),
                other => panic!("unexpected bulk echo reply: {other:?}"),
            }
        })
        .await
        .expect("run QUIC client workload");

    assert_eq!(echoed_sum, expected_sum);
    assert_eq!(echoed_len, payload_len);
    for h in worker_handles {
        let _ = tokio::time::timeout(Duration::from_secs(3), h.wait()).await;
    }

    // Inspect live `QuicDistStats` on both nodes: multiple causal lanes opened AND
    // Stream Class 2 ephemeral bulk transfers executed in both directions!
    let stats_1 = vm1
        .core_node()
        .peer_quic_stats(&q2_name)
        .expect("vm1 QUIC stats");
    let stats_2 = vm2
        .core_node()
        .peer_quic_stats(&q1_name)
        .expect("vm2 QUIC stats");
    assert!(
        stats_1.active_outbound_lanes >= 2,
        "expected multiple active outbound causal lanes across 8 PIDs, got {:?}",
        stats_1
    );
    assert!(
        stats_2.active_inbound_lanes >= 2,
        "expected multiple active inbound causal lanes on receiver, got {:?}",
        stats_2
    );
    assert!(
        stats_1.bulk_transfers_sent >= 1 && stats_2.bulk_transfers_received >= 1,
        "384 KiB payload must offload onto Stream Class 2 ephemeral bulk stream: s1={stats_1:?}, s2={stats_2:?}"
    );
    assert!(
        stats_2.bulk_transfers_sent >= 1 && stats_1.bulk_transfers_received >= 1,
        "384 KiB echoed reply must offload onto Stream Class 2 ephemeral bulk stream: s1={stats_1:?}, s2={stats_2:?}"
    );

    // Verify remote process monitor `'DOWN'` (`noconnection`) when `vm2` stops!
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (down_tx, down_rx) = tokio::sync::oneshot::channel();
    let expected_pid = bulk_echo_pid.clone();
    let _watcher = vm1
        .node()
        .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
            let _mon = ctx.monitor(&expected_pid).expect("monitor remote pid");
            let _ = ready_tx.send(());
            match ctx.recv_timeout::<()>(Duration::from_secs(5)).await {
                Ok(Delivery::Down {
                    object: DownObject::Pid(pid),
                    reason_atom,
                    ..
                }) => {
                    let _ = down_tx.send((pid, reason_atom));
                }
                other => panic!("expected remote monitor DOWN on QUIC disconnect, got {other:?}"),
            }
            Ok(())
        }))
        .await
        .expect("spawn remote monitor watcher");
    ready_rx.await.expect("monitor installed");
    // Give outbound `DOP_MONITOR_P` a moment to flush onto QUIC before stopping `vm2`.
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(vm2.stop().await.unwrap(), ShutdownOutcome::Drained);
    let (down_pid, down_reason) = tokio::time::timeout(Duration::from_secs(5), down_rx)
        .await
        .expect("watcher DOWN timeout")
        .expect("watcher delivered DOWN");
    assert_eq!(down_pid, bulk_echo_pid);
    assert_eq!(down_reason.as_deref(), Some("noconnection"));

    assert_eq!(vm1.stop().await.unwrap(), ShutdownOutcome::Drained);
    epmd.shutdown().await;
}
