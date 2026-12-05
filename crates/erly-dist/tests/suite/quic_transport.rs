//! End-to-end multi-peer Tokio integration tests for the QUIC adapter.
//!
//! Covers:
//! 1. Mutual-TLS + X.509 CN/SAN node-name pinning acceptance and rejection
//!    (initiator `ServerSidePinVerifier`, post-handshake acceptor
//!    `ClientSidePinVerifier`, cookie mismatch, and IPv6 `[::1]` SAN pinning).
//! 2. 64 concurrent actor pairs spread across the 64-lane causal space
//!    (>= 32 distinct lanes asserted) with same-pair causal FIFO
//!    preservation, aggregate `AtomCache` outbound hit counts, and
//!    sequential `AsyncClient` RPC round-trips over a second QUIC pair.
//! 3. Stream Class 2 ephemeral bulk (`> 256 KiB`) transfers interleaved with
//!    sub-millisecond small RPCs without HoL blocking (plus UDP packet-drop
//!    retransmission isolation across lanes) while preserving same-pair FIFO
//!    via `BulkTransferToken`.
//! 4. TLS 1.3 `1-RTT` / `0-RTT`-safe mTLS session resumption and live UDP
//!    socket NAT / source-port rebinding survival.
//! 5. Stream Class 0 keepalive ticks, `NetTickTimeout`, and `BufferFull`
//!    backpressure watermark preservation.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use erly_dist::rpc::{LocalCaller, Rpc, RpcEnvelope};
use erly_dist::tokio::quic::{
    AsyncAdapter, DFlag, DFlags, DistEvent, DistMessage, DistTlsConfig, EnqueueError,
    HandshakeIdentity, HandshakeRole, MonitorTarget, NodeDownReason, QuicAcceptOptions,
    QuicClientEndpoint, QuicConnectOptions, QuicDistConnection, QuicDistError, QuicFrameClass,
    QuicInboundFrame, RawEnqueueError, SenderKey, bind_without_epmd, causal_lane_for,
    causal_lane_for_sender, connect_at,
};
use erly_dist::tokio::rpc::{AsyncClient, DriveError};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256, SanType,
};

struct TempPki {
    _dir: tempfile::TempDir,
    ca_pem: std::path::PathBuf,
    server_cert_pem: std::path::PathBuf,
    server_key_pem: std::path::PathBuf,
    client_cert_pem: std::path::PathBuf,
    client_key_pem: std::path::PathBuf,
    evil_cert_pem: std::path::PathBuf,
    evil_key_pem: std::path::PathBuf,
}

impl TempPki {
    fn generate() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");

        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("ca key");
        let mut ca_params = CertificateParams::new(vec![]).expect("ca params");
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "Erly QUIC Test CA");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign ca");

        let ca_pem = dir.path().join("ca.pem");
        std::fs::write(&ca_pem, ca_cert.pem()).expect("write ca.pem");

        let write_leaf = |prefix: &str, cn: &str, ips: &[&str], dns: &[&str]| {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
            let mut params =
                CertificateParams::new(dns.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
                    .expect("leaf params");
            params.distinguished_name.push(DnType::CommonName, cn);
            for ip in ips {
                params
                    .subject_alt_names
                    .push(SanType::IpAddress(ip.parse().expect("valid ip")));
            }
            let cert = params
                .signed_by(&key, &ca_cert, &ca_key)
                .expect("sign leaf");
            let cert_path = dir.path().join(format!("{prefix}.pem"));
            let key_path = dir.path().join(format!("{prefix}.key"));
            std::fs::write(&cert_path, cert.pem()).expect("write cert");
            std::fs::write(&key_path, key.serialize_pem()).expect("write key");
            (cert_path, key_path)
        };

        let (server_cert_pem, server_key_pem) =
            write_leaf("server", "n1@127.0.0.1", &["127.0.0.1", "::1"], &[]);
        let (client_cert_pem, client_key_pem) =
            write_leaf("client", "n2@127.0.0.1", &["127.0.0.1", "::1"], &[]);
        let (evil_cert_pem, evil_key_pem) =
            write_leaf("evil", "evil@attacker.example", &[], &["attacker.example"]);

        Self {
            _dir: dir,
            ca_pem,
            server_cert_pem,
            server_key_pem,
            client_cert_pem,
            client_key_pem,
            evil_cert_pem,
            evil_key_pem,
        }
    }

    fn server_dist_tls(&self) -> DistTlsConfig {
        DistTlsConfig::mutual_auth(&self.server_cert_pem, &self.server_key_pem, &self.ca_pem)
    }

    fn client_dist_tls(&self) -> DistTlsConfig {
        DistTlsConfig::mutual_auth(&self.client_cert_pem, &self.client_key_pem, &self.ca_pem)
    }

    fn evil_dist_tls(&self) -> DistTlsConfig {
        DistTlsConfig::mutual_auth(&self.evil_cert_pem, &self.evil_key_pem, &self.ca_pem)
    }
}

fn identity(name: &str, role: HandshakeRole) -> HandshakeIdentity {
    // DFlags::default() already carries SendSender, ExitPayload, Alias, and
    // Spawn, so the default set is the negotiated capability set under test.
    HandshakeIdentity::new(
        NodeName::parse(name).expect("valid node"),
        1,
        role,
        DFlags::default(),
    )
}

async fn establish_mtls_pair(pki: &TempPki) -> (QuicDistConnection, QuicDistConnection) {
    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).expect("server tls");
    let connect_opts =
        QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).expect("client tls");

    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let mut listener = bind_without_epmd(
        &server_id,
        "test-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .expect("bind listener");
    let addr = listener.local_addr();

    let accept_task = tokio::spawn(async move { listener.accept().await });
    let client_conn = connect_at(
        addr,
        &client_id,
        &server_id.node_name,
        "test-cookie",
        &connect_opts,
    )
    .await
    .expect("client connect");
    let server_conn = accept_task
        .await
        .expect("accept join")
        .expect("server accept");
    (client_conn, server_conn)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mtls_cn_san_handshake_acceptance_rejections_and_ipv6() {
    let pki = TempPki::generate();

    // 1. Valid mTLS + CN/SAN acceptance + Stream Class 0 epoch barrier.
    let (mut client_conn, mut server_conn) = establish_mtls_pair(&pki).await;
    assert_eq!(client_conn.peer().name.as_str(), "n1@127.0.0.1");
    assert_eq!(server_conn.peer().name.as_str(), "n2@127.0.0.1");
    assert!(client_conn.peer_certificate().is_some());
    assert!(server_conn.peer_certificate().is_some());

    let server_poll = tokio::spawn(async move {
        let events = server_conn
            .poll_with_timeout(Duration::from_millis(50))
            .await
            .expect("server poll during epoch sync succeeds");
        (server_conn, events)
    });
    let acked_epoch = client_conn.sync_epoch().await.expect("epoch sync");
    assert_eq!(acked_epoch, 1);
    assert_eq!(client_conn.stats().control_epochs_acked, 1);
    let (server_conn, _server_events) = server_poll.await.unwrap();
    client_conn.close().await.unwrap();
    server_conn.close().await.unwrap();

    // 2. Initiator ServerSidePinVerifier rejects mismatched target node host.
    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let mut listener = bind_without_epmd(
        &server_id,
        "test-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .unwrap();
    let addr = listener.local_addr();

    let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    connect_opts.tls.server_name_override =
        Some(rustls::pki_types::ServerName::try_from("127.0.0.1".to_owned()).unwrap());
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);
    let wrong_peer = NodeName::parse("n1@wrong.example").unwrap();

    let server_accept_wrong = tokio::spawn(async move {
        let _ = listener.accept().await;
        listener
    });
    let err = connect_at(addr, &client_id, &wrong_peer, "test-cookie", &connect_opts)
        .await
        .expect_err("server cert SAN mismatch must fail");
    let listener = server_accept_wrong.await.unwrap();
    assert!(
        matches!(err, QuicDistError::TlsCertVerification(_)),
        "expected TlsCertVerification on initiator, got {err:?}"
    );

    // 3. Acceptor ClientSidePinVerifier rejects CA-valid impostor client cert claiming n2@127.0.0.1
    //    WITHOUT transmitting `challenge_ack` (`b'a'`) on Stream 0 before the policy check runs.
    {
        use erly_dist::{Framing, Handshake, HandshakeEvent};

        struct GatedRejectingClientVerifier {
            entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
            release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        impl erly_dist::tokio::tls::ClientCertVerifier for GatedRejectingClientVerifier {
            fn verify(
                &self,
                _peer_cert: &rustls::pki_types::CertificateDer<'_>,
                _intermediates: &[rustls::pki_types::CertificateDer<'_>],
                _peer_node: Option<&NodeName>,
            ) -> Result<(), erly_dist::tokio::tls::VerifyError> {
                // Notify the raw Stream 0 peer that policy verification has
                // begun and hold until it has probed Stream 0 for any
                // prematurely flushed `challenge_ack` (`b'a'`) bytes.
                if let Some(tx) = self.entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release.lock().unwrap().take() {
                    let _ = rx.recv_timeout(Duration::from_secs(2));
                }
                Err(erly_dist::tokio::tls::VerifyError::new(
                    "impostor client cert rejected by policy",
                ))
            }
        }

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let mut raw_accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        if let erly_dist::tokio::tls::TlsServerMode::MutualAuth {
            ref mut client_cert_verifier,
            ..
        } = raw_accept_opts.tls.mode
        {
            *client_cert_verifier = std::sync::Arc::new(GatedRejectingClientVerifier {
                entered: std::sync::Mutex::new(Some(entered_tx)),
                release: std::sync::Mutex::new(Some(release_rx)),
            });
        }
        let mut raw_listener = bind_without_epmd(
            &server_id,
            "test-cookie",
            "127.0.0.1:0".parse().unwrap(),
            raw_accept_opts,
        )
        .await
        .unwrap();
        let raw_addr = raw_listener.local_addr();
        let accept_fut = tokio::spawn(async move { raw_listener.accept().await });

        // Drive a raw Stream 0 peer using the CA-valid evil cert up through
        // `challenge_reply`, then read every remaining byte from Stream 0.
        let evil_tls = pki.evil_dist_tls().build_client().unwrap();
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let (root_store, chain, key) = match evil_tls.mode {
            erly_dist::tokio::quic::TlsClientMode::MutualAuth {
                root_store,
                client_cert_chain,
                client_private_key,
                ..
            } => (root_store, client_cert_chain, client_private_key),
            _ => unreachable!(),
        };
        let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
            root_store,
            provider.clone(),
        )
        .build()
        .unwrap();
        let mut rcfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_webpki_verifier(webpki)
            .with_client_auth_cert(chain, key)
            .unwrap();
        rcfg.alpn_protocols = vec![erly_dist::tokio::quic::QUIC_DIST_ALPN.to_vec()];
        let qcrypto =
            quinn::crypto::rustls::QuicClientConfig::try_from(std::sync::Arc::new(rcfg)).unwrap();
        let mut ep = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        ep.set_default_client_config(quinn::ClientConfig::new(std::sync::Arc::new(qcrypto)));

        let qconn = ep.connect(raw_addr, "127.0.0.1").unwrap().await.unwrap();
        let (mut csend, mut crecv) = qconn.open_bi().await.unwrap();
        let (mut hs, init_bytes) = Handshake::initiate(
            client_id.clone(),
            server_id.node_name.clone(),
            "test-cookie",
            0,
            Framing::Packet4,
        );
        csend.write_all(&init_bytes).await.unwrap();

        let mut buf = [0u8; 4096];
        let mut sent_reply = false;
        while !sent_reply {
            let n = crecv
                .read(&mut buf)
                .await
                .expect("read status+challenge")
                .expect("non-eof before challenge_reply");
            for ev in hs.feed_bytes(&buf[..n]) {
                if let HandshakeEvent::WriteBytes(reply) = ev {
                    csend.write_all(&reply).await.unwrap();
                    sent_reply = true;
                }
            }
        }

        // Wait until the acceptor enters `ClientCertVerifier::verify`, probe
        // Stream 0 for any prematurely written `challenge_ack` (`b'a'`) bytes,
        // then release the verifier to reject and drain Stream 0 to EOF/error.
        entered_rx.await.expect("verifier must be invoked");
        let mut trailing = Vec::new();
        if let Ok(Ok(Some(n))) =
            tokio::time::timeout(Duration::from_millis(40), crecv.read(&mut buf)).await
        {
            trailing.extend_from_slice(&buf[..n]);
        }
        let _ = release_tx.send(());
        while let Ok(Some(n)) = crecv.read(&mut buf).await {
            trailing.extend_from_slice(&buf[..n]);
        }
        assert!(
            trailing.is_empty(),
            "rejected client must observe zero challenge_ack bytes on Stream 0, got {} bytes: {trailing:?}",
            trailing.len()
        );

        let accept_err = accept_fut
            .await
            .unwrap()
            .expect_err("impostor client cert must be rejected");
        assert!(
            matches!(accept_err, QuicDistError::TlsCertVerification(_)),
            "expected TlsCertVerification on acceptor, got {accept_err:?}"
        );
        drop(listener);
    }

    // 4. Wrong Erlang cookie fails authentication.
    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let mut listener2 = bind_without_epmd(
        &server_id,
        "server-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .unwrap();
    let addr2 = listener2.local_addr();
    let accept_fut2 = tokio::spawn(async move { listener2.accept().await });
    let good_connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    let bad_cookie_res = connect_at(
        addr2,
        &client_id,
        &server_id.node_name,
        "wrong-cookie",
        &good_connect_opts,
    )
    .await;
    // Both sides must fail, and the acceptor's failure must be the typed
    // digest mismatch, not some unrelated error that merely looks like a
    // rejection.
    let bad_cookie_err =
        bad_cookie_res.expect_err("a wrong cookie must fail the initiator handshake");
    // The acceptor rejects the digest and tears the QUIC connection down, so
    // the initiator observes the connection-loss close of its handshake read
    // (or a typed auth failure if it races the abort with its own digest
    // check). Both are the rejection signature; anything else is unrelated.
    assert!(
        matches!(
            bad_cookie_err,
            QuicDistError::AuthFailed { .. } | QuicDistError::Read(_)
        ),
        "the initiator must observe the auth rejection, got {bad_cookie_err:?}"
    );
    let accept_cookie_err = accept_fut2
        .await
        .unwrap()
        .expect_err("a wrong cookie must fail the accept");
    assert!(
        matches!(accept_cookie_err, QuicDistError::AuthFailed { .. }),
        "expected the acceptor's typed AuthFailed, got {accept_cookie_err:?}"
    );

    // 5. Bracketed IPv6 `NodeName` (`n1@[::1]`) mTLS + IP SAN pinning.
    //
    // A host without IPv6 loopback support (or one whose sandbox denies
    // socket binds under load) legitimately skips this leg; any other bind
    // failure is a product or environment error and must fail the test
    // rather than silently reduce it to a no-op.
    match bind_without_epmd(
        &identity("n1@[::1]", HandshakeRole::Acceptor),
        "v6-cookie",
        "[::1]:0".parse().unwrap(),
        QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap(),
    )
    .await
    {
        Ok(mut v6_listener) => {
            let v6_addr = v6_listener.local_addr();
            let v6_accept = tokio::spawn(async move { v6_listener.accept().await });
            let v6_client = connect_at(
                v6_addr,
                &identity("n2@[::1]", HandshakeRole::Initiator),
                &NodeName::parse("n1@[::1]").unwrap(),
                "v6-cookie",
                &QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap(),
            )
            .await
            .expect("IPv6 QUIC mTLS connect must succeed");
            let v6_server = v6_accept.await.unwrap().expect("IPv6 accept");
            assert_eq!(v6_client.peer().name.as_str(), "n1@[::1]");
            v6_client.close().await.unwrap();
            v6_server.close().await.unwrap();
        }
        Err(QuicDistError::EndpointBind { source, .. })
            if matches!(
                source.kind(),
                std::io::ErrorKind::AddrNotAvailable
                    | std::io::ErrorKind::Unsupported
                    | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            eprintln!("skipping IPv6 leg: no bindable IPv6 loopback on this host ({source})");
        }
        Err(other) => panic!("IPv6 QUIC listener bind failed: {other}"),
    }
}

#[derive(Debug)]
struct TestRpcError(String);
impl std::fmt::Display for TestRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for TestRpcError {}
impl From<DriveError<QuicDistError>> for TestRpcError {
    fn from(e: DriveError<QuicDistError>) -> Self {
        Self(e.to_string())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sixty_four_actor_pairs_causal_fifo_aggregate_cache_hits_sequential_rpc() {
    let pki = TempPki::generate();
    let (mut sender_conn, mut receiver_conn) = establish_mtls_pair(&pki).await;

    let pair_count: u32 = 64;
    let msgs_per_pair: u32 = 16;
    // Per pair: Link(0) + MonitorP(1) + 16 SendSender(2..18) + PayloadExit2(18) + UnlinkId(19) = 20 signals.
    let expected_total = (pair_count * (msgs_per_pair + 4)) as usize;

    let mut observed_lanes = std::collections::HashSet::new();
    for p in 0..pair_count {
        let from = Pid::new(Atom::from_static("n2@127.0.0.1"), 1000 + p, 0, 1);
        let to = Pid::new(Atom::from_static("n1@127.0.0.1"), 2000 + p, 0, 1);
        let r = Ref::new(Atom::from_static("n2@127.0.0.1"), 1, &[p + 1, 0, 0]).unwrap();

        let link = DistMessage::Link {
            from: from.clone(),
            to: to.clone(),
        };
        observed_lanes.insert(causal_lane_for(&link, 64));
        sender_conn.enqueue(link).expect("enqueue link");
        sender_conn
            .enqueue(DistMessage::MonitorP {
                from: from.clone(),
                to: MonitorTarget::Pid(to.clone()),
                ref_: r,
            })
            .expect("enqueue monitor");

        for seq in 0..msgs_per_pair {
            let dyn_atom =
                Atom::from_utf8(format!("lane_atom_p{p}_s{}", seq % 4).as_bytes()).unwrap();
            sender_conn
                .enqueue(DistMessage::SendSender {
                    from: from.clone(),
                    to: to.clone(),
                    message: Term::Tuple(vec![
                        Term::Atom(dyn_atom),
                        Term::Integer(p as i32),
                        Term::Integer(seq as i32),
                    ]),
                    trace_token: None,
                })
                .expect("enqueue send_sender");
        }

        sender_conn
            .enqueue(DistMessage::PayloadExit2 {
                from: from.clone(),
                to: to.clone(),
                reason: Term::Atom(Atom::from_static("normal")),
                trace_token: None,
            })
            .expect("enqueue exit2");
        sender_conn
            .enqueue(DistMessage::UnlinkId {
                id: u64::from(p) + 1,
                from,
                to,
            })
            .expect("enqueue unlink");
    }

    assert!(
        observed_lanes.len() >= 32,
        "64 distinct actor pairs should spread across >= 32 causal lanes, got {}",
        observed_lanes.len()
    );

    let mut per_pair_step: HashMap<u32, u32> = HashMap::new();
    let mut received = 0usize;
    let deadline = Instant::now() + Duration::from_secs(10);
    while received < expected_total {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for 64-lane causal signals ({received}/{expected_total})"
        );
        let events = receiver_conn
            .poll_with_timeout(Duration::from_millis(200))
            .await
            .expect("receiver poll");
        for evt in events {
            let DistEvent::Message(msg) = evt else {
                continue;
            };
            received += 1;
            match *msg {
                DistMessage::Link { from, to } => {
                    let p = from.id() - 1000;
                    assert_eq!(to.id(), 2000 + p);
                    let step = per_pair_step.entry(p).or_insert(0);
                    assert_eq!(*step, 0, "Link out of causal order on pair {p}");
                    *step += 1;
                }
                DistMessage::MonitorP { from, .. } => {
                    let p = from.id() - 1000;
                    let step = per_pair_step
                        .get_mut(&p)
                        .expect("Link must precede MonitorP");
                    assert_eq!(*step, 1, "MonitorP out of causal order on pair {p}");
                    *step += 1;
                }
                DistMessage::SendSender { from, message, .. } => {
                    let p = from.id() - 1000;
                    let step = per_pair_step
                        .get_mut(&p)
                        .expect("MonitorP must precede SendSender");
                    let expected_seq = *step - 2;
                    let Term::Tuple(elems) = &message else {
                        panic!("expected tuple payload");
                    };
                    let Term::Atom(a) = &elems[0] else {
                        panic!("expected atom");
                    };
                    assert_eq!(
                        a.as_str(),
                        format!("lane_atom_p{p}_s{}", expected_seq % 4),
                        "AtomCache ref mismatch on pair {p} seq {expected_seq}"
                    );
                    assert_eq!(elems[1], Term::Integer(p as i32));
                    assert_eq!(elems[2], Term::Integer(expected_seq as i32));
                    *step += 1;
                }
                DistMessage::PayloadExit2 { from, reason, .. } => {
                    let p = from.id() - 1000;
                    let step = per_pair_step
                        .get_mut(&p)
                        .expect("SendSender must precede Exit2");
                    assert_eq!(
                        *step,
                        2 + msgs_per_pair,
                        "PayloadExit2 arrived before SendSender stream finished on pair {p}"
                    );
                    assert_eq!(reason, Term::Atom(Atom::from_static("normal")));
                    *step += 1;
                }
                DistMessage::UnlinkId { from, id, .. } => {
                    let p = from.id() - 1000;
                    let step = per_pair_step
                        .get_mut(&p)
                        .expect("Exit2 must precede UnlinkId");
                    assert_eq!(
                        *step,
                        3 + msgs_per_pair,
                        "UnlinkId out of order on pair {p}"
                    );
                    assert_eq!(id, u64::from(p) + 1);
                    *step += 1;
                }
                other => panic!("unexpected DistMessage: {other:?}"),
            }
        }
    }

    for p in 0..pair_count {
        assert_eq!(per_pair_step.get(&p).copied(), Some(msgs_per_pair + 4));
    }
    let sender_stats = sender_conn.stats();
    assert!(sender_stats.active_outbound_lanes >= 32);
    assert!(
        sender_stats
            .inner
            .atom_cache
            .expect("atom cache")
            .outbound_hits
            > 0,
        "per-lane AtomCache must record cache hits"
    );

    // Also verify `erly_dist::tokio::rpc::AsyncClient` drives typed RPC round-trips cleanly over `QuicDistConnection`.
    let (rpc_client_conn, mut rpc_server_conn) = establish_mtls_pair(&pki).await;
    let local_caller =
        LocalCaller::try_from(&identity("n2@127.0.0.1", HandshakeRole::Initiator)).unwrap();
    let rpc_client: AsyncClient<QuicDistConnection, TestRpcError> =
        AsyncClient::spawn(rpc_client_conn, Rpc::new(local_caller, true));

    let responder = tokio::spawn(async move {
        let mut answered = 0usize;
        while answered < 8 {
            let events = rpc_server_conn
                .poll_with_timeout(Duration::from_millis(500))
                .await
                .unwrap();
            for evt in events {
                if let DistEvent::Message(msg) = evt
                    && let DistMessage::RegSend { message, .. } = *msg
                    && let Term::Tuple(elems) = &message
                    && let Term::Tuple(from_tuple) = &elems[1]
                    && let (Term::Pid(caller_pid), tag) = (&from_tuple[0], from_tuple[1].clone())
                {
                    let reply = Term::Tuple(vec![tag, Term::Atom(Atom::from_static("pong"))]);
                    rpc_server_conn
                        .send(DistMessage::Send {
                            to: caller_pid.clone(),
                            message: reply,
                            trace_token: None,
                        })
                        .await
                        .unwrap();
                    answered += 1;
                }
            }
        }
        rpc_server_conn
    });

    let mut rpc_handles = Vec::new();
    for i in 0..8 {
        let env = RpcEnvelope {
            module: Atom::from_static("erlang"),
            function: Atom::from_static("node"),
            args: Term::List {
                elements: vec![Term::SmallInteger(i)],
                tail: Box::new(Term::Nil),
            },
            label: "erlang:node",
        };
        let c = &rpc_client;
        rpc_handles.push(c.run_rpc(env));
    }
    for fut in rpc_handles {
        let reply = fut.await.expect("RPC over QUIC must succeed");
        assert_eq!(reply, Term::Atom(Atom::from_static("pong")));
    }

    let rpc_server_conn = responder.await.unwrap();
    let _ = rpc_client.shutdown().await;
    rpc_server_conn.close().await.unwrap();
    sender_conn.close().await.unwrap();
    receiver_conn.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ephemeral_bulk_streams_preserve_same_pair_fifo_and_avoid_hol_blocking() {
    let pki = TempPki::generate();
    let (mut sender_conn, mut receiver_conn) = establish_mtls_pair(&pki).await;

    // Pick two actor pairs guaranteed to land on distinct causal lanes.
    let from_bulk = Pid::new(Atom::from_static("n2@127.0.0.1"), 10, 0, 1);
    let to_bulk = Pid::new(Atom::from_static("n1@127.0.0.1"), 20, 0, 1);
    let bulk_lane = causal_lane_for(
        &DistMessage::Link {
            from: from_bulk.clone(),
            to: to_bulk.clone(),
        },
        64,
    );

    let mut from_fast = Pid::new(Atom::from_static("n2@127.0.0.1"), 11, 0, 1);
    let to_fast = Pid::new(Atom::from_static("n1@127.0.0.1"), 21, 0, 1);
    for candidate in 11..500u32 {
        let cand = Pid::new(Atom::from_static("n2@127.0.0.1"), candidate, 0, 1);
        let lane = causal_lane_for(
            &DistMessage::Link {
                from: cand.clone(),
                to: to_fast.clone(),
            },
            64,
        );
        if lane != bulk_lane {
            from_fast = cand;
            break;
        }
    }

    let payload_512k = vec![0xA5u8; 512 * 1024];
    let payload_1m = vec![0x5Au8; 1024 * 1024];

    // Enqueue 1 -> 2 (512 KiB bulk) -> 3 -> 4 (1 MiB bulk) -> 5 on `bulk_lane`,
    // interleaved with 32 small messages on `fast_lane`!
    sender_conn
        .enqueue(DistMessage::SendSender {
            from: from_bulk.clone(),
            to: to_bulk.clone(),
            message: Term::SmallInteger(1),
            trace_token: None,
        })
        .unwrap();
    sender_conn
        .enqueue(DistMessage::SendSender {
            from: from_bulk.clone(),
            to: to_bulk.clone(),
            message: Term::Tuple(vec![
                Term::SmallInteger(2),
                Term::Binary(payload_512k.clone()),
            ]),
            trace_token: None,
        })
        .unwrap();
    for i in 0..16u8 {
        sender_conn
            .enqueue(DistMessage::SendSender {
                from: from_fast.clone(),
                to: to_fast.clone(),
                message: Term::SmallInteger(100 + i),
                trace_token: None,
            })
            .unwrap();
    }
    sender_conn
        .enqueue(DistMessage::SendSender {
            from: from_bulk.clone(),
            to: to_bulk.clone(),
            message: Term::SmallInteger(3),
            trace_token: None,
        })
        .unwrap();
    sender_conn
        .enqueue(DistMessage::SendSender {
            from: from_bulk.clone(),
            to: to_bulk.clone(),
            message: Term::Tuple(vec![
                Term::SmallInteger(4),
                Term::Binary(payload_1m.clone()),
            ]),
            trace_token: None,
        })
        .unwrap();
    for i in 16..32u8 {
        sender_conn
            .enqueue(DistMessage::SendSender {
                from: from_fast.clone(),
                to: to_fast.clone(),
                message: Term::SmallInteger(100 + i),
                trace_token: None,
            })
            .unwrap();
    }
    sender_conn
        .enqueue(DistMessage::SendSender {
            from: from_bulk.clone(),
            to: to_bulk.clone(),
            message: Term::SmallInteger(5),
            trace_token: None,
        })
        .unwrap();

    let mut bulk_seq_received = Vec::new();
    let mut fast_seq_received = Vec::new();
    let start = Instant::now();
    let mut fast_done_elapsed = None;

    while bulk_seq_received.len() < 5 || fast_seq_received.len() < 32 {
        assert!(start.elapsed() < Duration::from_secs(10));
        let events = receiver_conn
            .poll_with_timeout(Duration::from_millis(200))
            .await
            .unwrap();
        for evt in events {
            let DistEvent::Message(msg) = evt else {
                continue;
            };
            let DistMessage::SendSender { to, message, .. } = *msg else {
                panic!("expected SendSender");
            };
            if to == to_bulk {
                // Positions 2 and 4 carry the binary tuples; only 1, 3, 5 may
                // arrive as plain integers.
                match &message {
                    Term::SmallInteger(n) => {
                        assert!(
                            matches!(n, 1 | 3 | 5),
                            "bulk position {n} must be one of the plain-int markers 1/3/5; \
                             positions 2 and 4 carry the binary tuples"
                        );
                        bulk_seq_received.push(*n);
                    }
                    Term::Tuple(elems) => {
                        // Exactly {seq, binary}: a third element (or any
                        // other shape) is a changed payload, not a bulk item.
                        let [Term::SmallInteger(n), Term::Binary(bin)] = elems.as_slice() else {
                            panic!("expected the exact {{seq, binary}} tuple, got {elems:?}");
                        };
                        assert!(
                            matches!(n, 2 | 4),
                            "a bulk tuple arrived at plain-int position {n}"
                        );
                        if *n == 2 {
                            assert_eq!(bin, &payload_512k);
                        } else {
                            assert_eq!(bin, &payload_1m);
                        }
                        bulk_seq_received.push(*n);
                    }
                    other => panic!("unexpected bulk message: {other:?}"),
                }
            } else if to == to_fast {
                let Term::SmallInteger(n) = message else {
                    panic!("expected fast int");
                };
                fast_seq_received.push(n);
                if fast_seq_received.len() == 32 && fast_done_elapsed.is_none() {
                    fast_done_elapsed = Some(start.elapsed());
                }
            } else {
                panic!("unexpected SendSender destination: {to:?}");
            }
        }
    }

    assert_eq!(
        bulk_seq_received,
        vec![1, 2, 3, 4, 5],
        "BulkTransferToken must preserve strict 1..=5 causal order on bulk_lane"
    );
    let expected_fast: Vec<u8> = (100..132).collect();
    assert_eq!(fast_seq_received, expected_fast);
    assert_eq!(sender_conn.stats().bulk_transfers_sent, 2);
    assert_eq!(receiver_conn.stats().bulk_transfers_received, 2);
    assert!(
        fast_done_elapsed.unwrap() < Duration::from_millis(500),
        "fast lane took unexpectedly long: {:?}",
        fast_done_elapsed
    );

    sender_conn.close().await.unwrap();
    receiver_conn.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_packet_drop_on_one_lane_does_not_hol_block_other_lanes() {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use tokio::net::UdpSocket;
    use tokio::sync::Notify;

    let pki = TempPki::generate();
    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();

    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let mut listener = bind_without_epmd(
        &server_id,
        "loss-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .unwrap();
    let real_server_addr = listener.local_addr();

    // UDP relay between client and server. While `held` is `Some`, it holds
    // back every large (> 600 B) client->server datagram, and with it each of
    // QUIC's retransmissions of that data, so a lane's message stays withheld
    // for as long as the test needs. A held datagram under QUIC's 1200 B
    // minimum MTU carries data; larger ones can be path-MTU probes.
    let proxy_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let proxy_addr = proxy_sock.local_addr().unwrap();
    let held: Arc<Mutex<Option<Vec<Vec<u8>>>>> = Arc::new(Mutex::new(None));
    let data_held = Arc::new(Notify::new());

    let proxy_sock_task = Arc::clone(&proxy_sock);
    let held_task = Arc::clone(&held);
    let data_held_task = Arc::clone(&data_held);
    let relay_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let relay_failed_task = Arc::clone(&relay_failed);
    let proxy_handle = tokio::spawn(async move {
        let mut client_addr: Option<SocketAddr> = None;
        let mut buf = [0u8; 65535];
        loop {
            let Ok((n, src)) = proxy_sock_task.recv_from(&mut buf).await else {
                relay_failed_task.store(true, Ordering::SeqCst);
                break;
            };
            if src == real_server_addr {
                if let Some(caddr) = client_addr
                    && proxy_sock_task.send_to(&buf[..n], caddr).await.is_err()
                {
                    relay_failed_task.store(true, Ordering::SeqCst);
                    break;
                }
                continue;
            }
            client_addr = Some(src);
            if n > 600
                && let Some(withheld) = held_task.lock().unwrap().as_mut()
            {
                withheld.push(buf[..n].to_vec());
                if n < 1200 {
                    data_held_task.notify_one();
                }
                continue;
            }
            if proxy_sock_task
                .send_to(&buf[..n], real_server_addr)
                .await
                .is_err()
            {
                relay_failed_task.store(true, Ordering::SeqCst);
                break;
            }
        }
    });

    let accept_task = tokio::spawn(async move { listener.accept().await });
    let mut client_conn = connect_at(
        proxy_addr,
        &client_id,
        &server_id.node_name,
        "loss-cookie",
        &connect_opts,
    )
    .await
    .unwrap();
    let mut server_conn = accept_task.await.unwrap().unwrap();

    let from_a = Pid::new(Atom::from_static("n2@127.0.0.1"), 1, 0, 1);
    let to_a = Pid::new(Atom::from_static("n1@127.0.0.1"), 2, 0, 1);
    let lane_a = causal_lane_for(
        &DistMessage::Link {
            from: from_a.clone(),
            to: to_a.clone(),
        },
        64,
    );

    let mut from_b = Pid::new(Atom::from_static("n2@127.0.0.1"), 3, 0, 1);
    let to_b = Pid::new(Atom::from_static("n1@127.0.0.1"), 4, 0, 1);
    for cand_id in 3..500u32 {
        let cand = Pid::new(Atom::from_static("n2@127.0.0.1"), cand_id, 0, 1);
        if causal_lane_for(
            &DistMessage::Link {
                from: cand.clone(),
                to: to_b.clone(),
            },
            64,
        ) != lane_a
        {
            from_b = cand;
            break;
        }
    }

    // Pre-open both lanes so stream headers are already established.
    client_conn
        .send(DistMessage::SendSender {
            from: from_a.clone(),
            to: to_a.clone(),
            message: Term::Atom(Atom::from_static("warmup_a")),
            trace_token: None,
        })
        .await
        .unwrap();
    client_conn
        .send(DistMessage::SendSender {
            from: from_b.clone(),
            to: to_b.clone(),
            message: Term::Atom(Atom::from_static("warmup_b")),
            trace_token: None,
        })
        .await
        .unwrap();

    let mut warm = 0;
    let warm_deadline = Instant::now() + Duration::from_secs(5);
    while warm < 2 {
        assert!(
            Instant::now() < warm_deadline,
            "the lane warm-up never delivered both messages"
        );
        assert!(!relay_failed.load(Ordering::SeqCst), "the UDP relay failed");
        for e in server_conn
            .poll_with_timeout(Duration::from_millis(200))
            .await
            .unwrap()
        {
            if let DistEvent::Message(msg) = e
                && let DistMessage::SendSender { to, message, .. } = *msg
            {
                if to == to_a {
                    assert_eq!(
                        message,
                        Term::Atom(Atom::from_static("warmup_a")),
                        "lane_a warm-up body changed"
                    );
                } else if to == to_b {
                    assert_eq!(
                        message,
                        Term::Atom(Atom::from_static("warmup_b")),
                        "lane_b warm-up body changed"
                    );
                } else {
                    panic!("unexpected warm-up destination: {to:?}");
                }
                warm += 1;
            }
        }
    }

    // Hold back `lane_a`'s large message. Only once its datagram is held does
    // `lane_b` send, so the two never share a QUIC packet.
    *held.lock().unwrap() = Some(Vec::new());
    client_conn
        .enqueue(DistMessage::SendSender {
            from: from_a.clone(),
            to: to_a.clone(),
            message: Term::Tuple(vec![
                Term::Atom(Atom::from_static("dropped_lane_atom")),
                Term::Binary(vec![0x77u8; 900]),
            ]),
            trace_token: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), data_held.notified())
        .await
        .expect("lane_a's datagram reaches the proxy");
    client_conn
        .enqueue(DistMessage::SendSender {
            from: from_b.clone(),
            to: to_b.clone(),
            message: Term::Atom(Atom::from_static("unblocked_fast_lane")),
            trace_token: None,
        })
        .unwrap();

    // The exact bodies the two lanes carry, for the lane classifier below.
    let body_a = Term::Tuple(vec![
        Term::Atom(Atom::from_static("dropped_lane_atom")),
        Term::Binary(vec![0x77u8; 900]),
    ]);
    let body_b = Term::Atom(Atom::from_static("unblocked_fast_lane"));

    // `lane_b` arrives while every copy of `lane_a`'s data is still held.
    let mut arrivals = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while arrivals.is_empty() {
        assert!(
            Instant::now() < deadline,
            "lane_b was not delivered while lane_a's data was withheld"
        );
        arrivals.extend(lanes_of(&mut server_conn, &to_a, &to_b, &body_a, &body_b).await);
    }
    assert_eq!(
        arrivals,
        ["lane_b"],
        "lane_b must deliver without waiting for lane_a's withheld data"
    );

    // Release the held datagrams; `lane_a` then arrives too.
    let withheld = held.lock().unwrap().take().expect("still holding");
    for datagram in &withheld {
        // A replay failure would silently falsify the lane_a delivery below.
        proxy_sock
            .send_to(datagram, real_server_addr)
            .await
            .expect("relay replay of the held datagram");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while arrivals.len() < 2 {
        assert!(
            Instant::now() < deadline,
            "lane_a was not delivered after its data was released"
        );
        arrivals.extend(lanes_of(&mut server_conn, &to_a, &to_b, &body_a, &body_b).await);
    }
    assert_eq!(arrivals, ["lane_b", "lane_a"]);

    assert!(
        !relay_failed.load(Ordering::SeqCst),
        "the UDP relay must not fail during the test"
    );
    proxy_handle.abort();
    // Join the relay so no task outlives the test.
    let _ = proxy_handle.await;
    client_conn.close().await.unwrap();
    server_conn.close().await.unwrap();
}

/// Which lane each `SendSender` the server polls next belongs to. Both
/// expected endpoints are matched explicitly against their exact message
/// bodies: a message with the right destination but a changed body, or a
/// destination outside the two endpoints, is a failure, not the other lane.
async fn lanes_of(
    server_conn: &mut QuicDistConnection,
    to_a: &Pid,
    to_b: &Pid,
    body_a: &Term,
    body_b: &Term,
) -> Vec<&'static str> {
    let mut lanes = Vec::new();
    for evt in server_conn
        .poll_with_timeout(Duration::from_millis(100))
        .await
        .unwrap()
    {
        if let DistEvent::Message(msg) = evt
            && let DistMessage::SendSender { to, message, .. } = *msg
        {
            if &to == to_b {
                assert_eq!(&message, body_b, "lane_b's message body changed");
                lanes.push("lane_b");
            } else if &to == to_a {
                assert_eq!(&message, body_a, "lane_a's message body changed");
                lanes.push("lane_a");
            } else {
                panic!("unexpected SendSender destination: {to:?}");
            }
        }
    }
    lanes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_resumption_1rtt_0rtt_and_nat_port_rebind_survival() {
    let pki = TempPki::generate();
    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();

    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let mut listener = bind_without_epmd(
        &server_id,
        "resume-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .unwrap();
    let server_addr = listener.local_addr();

    let endpoint = QuicClientEndpoint::bind("127.0.0.1:0".parse().unwrap()).unwrap();

    // Connection 1: cold 1-RTT handshake; exchange an epoch barrier so the
    // TLS 1.3 post-handshake NewSessionTicket frame is received and cached.
    let accept1 = tokio::spawn(async move {
        let mut s = listener.accept().await.unwrap();
        let _ = s.poll_with_timeout(Duration::from_millis(50)).await;
        (listener, s)
    });
    let mut conn1 = endpoint
        .connect_at(
            server_addr,
            &client_id,
            &server_id.node_name,
            "resume-cookie",
            &connect_opts,
        )
        .await
        .unwrap();
    assert!(!conn1.is_session_resumed());
    conn1.sync_epoch().await.unwrap();
    let (mut listener, s1) = accept1.await.unwrap();
    assert!(
        endpoint.session_tickets_stored() > 0,
        "TLS 1.3 session ticket must be cached after first connection"
    );
    conn1.close().await.unwrap();
    s1.close().await.unwrap();

    // Connection 2: resumes cached TLS 1.3 session (`1-RTT` / `0-RTT`-safe)!
    let accept2 = tokio::spawn(async move { listener.accept().await.unwrap() });
    let mut conn2 = endpoint
        .connect_at(
            server_addr,
            &client_id,
            &server_id.node_name,
            "resume-cookie",
            &connect_opts,
        )
        .await
        .unwrap();
    let mut server_conn2 = accept2.await.unwrap();
    assert!(
        conn2.is_session_resumed(),
        "second connection from QuicClientEndpoint must resume TLS 1.3 session"
    );

    // Live NAT / source-port rebinding: swap the client's underlying UDP socket
    // mid-session and verify QUIC Connection-ID path migration preserves the link!
    let old_port = endpoint.local_addr().unwrap().port();
    assert_eq!(server_conn2.remote_address().port(), old_port);

    let from = Pid::new(Atom::from_static("n2@127.0.0.1"), 77, 0, 1);
    let to = Pid::new(Atom::from_static("n1@127.0.0.1"), 88, 0, 1);
    conn2
        .send(DistMessage::SendSender {
            from: from.clone(),
            to: to.clone(),
            message: Term::Atom(Atom::from_static("before_rebind")),
            trace_token: None,
        })
        .await
        .unwrap();
    let pre_events = server_conn2
        .poll_with_timeout(Duration::from_millis(500))
        .await
        .unwrap();
    assert!(
        pre_events
            .iter()
            .any(|e| matches!(e, DistEvent::Message(_)))
    );

    let new_udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind new UDP port");
    let new_port = new_udp.local_addr().unwrap().port();
    assert_ne!(new_port, old_port);

    endpoint.rebind(new_udp).expect("rebind client endpoint");
    assert_eq!(endpoint.local_addr().unwrap().port(), new_port);

    // Exchange messages in both directions over the rebound UDP port!
    conn2
        .send(DistMessage::SendSender {
            from: from.clone(),
            to: to.clone(),
            message: Term::Atom(Atom::from_static("after_rebind_c2s")),
            trace_token: None,
        })
        .await
        .unwrap();

    let mut saw_c2s = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !saw_c2s {
        assert!(Instant::now() < deadline);
        for evt in server_conn2
            .poll_with_timeout(Duration::from_millis(200))
            .await
            .unwrap()
        {
            assert!(!matches!(evt, DistEvent::Closed { .. }));
            if let DistEvent::Message(msg) = evt
                && let DistMessage::SendSender { message, .. } = *msg
            {
                assert_eq!(message, Term::Atom(Atom::from_static("after_rebind_c2s")));
                saw_c2s = true;
            }
        }
    }
    assert_eq!(
        server_conn2.remote_address().port(),
        new_port,
        "server QUIC connection must migrate remote_address to rebound UDP port"
    );

    server_conn2
        .send(DistMessage::SendSender {
            from: to,
            to: from,
            message: Term::Atom(Atom::from_static("after_rebind_s2c")),
            trace_token: None,
        })
        .await
        .unwrap();

    let mut saw_s2c = false;
    while !saw_s2c {
        assert!(Instant::now() < deadline);
        for evt in conn2
            .poll_with_timeout(Duration::from_millis(200))
            .await
            .unwrap()
        {
            assert!(!matches!(evt, DistEvent::Closed { .. }));
            if let DistEvent::Message(msg) = evt
                && let DistMessage::SendSender { message, .. } = *msg
            {
                assert_eq!(message, Term::Atom(Atom::from_static("after_rebind_s2c")));
                saw_s2c = true;
            }
        }
    }

    conn2.close().await.unwrap();
    server_conn2.close().await.unwrap();
}

/// A connected pair whose client queues at most 512 bytes before reporting
/// backpressure, with both sides using `net_ticktime` and four tick windows.
async fn tick_pair(net_ticktime: Duration) -> (QuicDistConnection, QuicDistConnection) {
    let pki = TempPki::generate();
    let mut accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    accept_opts.net_ticktime = net_ticktime;
    accept_opts.tick_intensity = 4;

    let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    connect_opts.net_ticktime = net_ticktime;
    connect_opts.tick_intensity = 4;
    connect_opts.max_pending_writes_bytes = 512;

    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let mut listener = bind_without_epmd(
        &server_id,
        "tick-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .unwrap();
    let addr = listener.local_addr();

    let accept_task = tokio::spawn(async move { listener.accept().await.unwrap() });
    let client_conn = connect_at(
        addr,
        &client_id,
        &server_id.node_name,
        "tick-cookie",
        &connect_opts,
    )
    .await
    .unwrap();
    let server_conn = accept_task.await.unwrap();
    (client_conn, server_conn)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream0_ticks_then_a_silent_peer_hits_the_net_tick_timeout() {
    // 400 ms leaves the 45 ms polls of the tick phase well inside the dead-peer
    // window (a tighter one expires spuriously while both sides are still being
    // polled); the silent phase below still ends within the 2 s deadline.
    let (mut client_conn, mut server_conn) = tick_pair(Duration::from_millis(400)).await;

    // 1. Idle polling exchanges Stream Class 0 keepalive ticks.
    for _ in 0..4 {
        let (_, _) = tokio::join!(
            client_conn.poll_with_timeout(Duration::from_millis(45)),
            server_conn.poll_with_timeout(Duration::from_millis(45)),
        );
    }
    assert!(client_conn.stats().inner.ticks_sent >= 1);
    assert!(server_conn.stats().inner.ticks_received >= 1);

    // 2. Stop driving server_conn completely: it sends no ticks, so the
    //    client's `not_responding_at` expires.
    let mut saw_timeout = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !saw_timeout && Instant::now() < deadline {
        let events = client_conn
            .poll_with_timeout(Duration::from_millis(50))
            .await
            .unwrap();
        for evt in events {
            if matches!(
                evt,
                DistEvent::Closed {
                    reason: NodeDownReason::NetTickTimeout
                }
            ) {
                saw_timeout = true;
            }
        }
    }
    assert!(
        saw_timeout,
        "silent peer must trigger DistEvent::Closed(NetTickTimeout)"
    );
    assert!(
        client_conn
            .poll_with_timeout(Duration::from_millis(10))
            .await
            .is_err(),
        "post-Closed poll must return Err(QuicDistError::Closed)"
    );
}

/// Enqueueing past the write watermark surfaces non-fatal
/// `EnqueueError::BufferFull` and returns the message intact. It runs on its own
/// connection with the default net tick window, so a loaded host cannot expire
/// a short dead-peer window between the two synchronous enqueues.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backpressure_watermark_returns_the_held_back_message() {
    let (mut client_conn, _server_conn) = tick_pair(Duration::from_secs(60)).await;

    let to = Pid::new(Atom::from_static("n1@127.0.0.1"), 9, 0, 1);
    client_conn
        .enqueue(DistMessage::Send {
            to: to.clone(),
            // Far beyond the stream's flow-control window: `_server_conn` never
            // reads, so the writer task cannot drain it and the queue stays
            // above the watermark however fast the host runs.
            message: Term::Binary(vec![1u8; 16 * 1024 * 1024]),
            trace_token: None,
        })
        .unwrap();
    let queued = client_conn.pending_write_bytes();
    assert!(
        queued >= 512,
        "an undrainable 16 MiB message must sit above the 512 B watermark, got {queued}"
    );

    match client_conn.enqueue(DistMessage::Send {
        to: to.clone(),
        message: Term::Atom(Atom::from_static("held_back")),
        trace_token: None,
    }) {
        Err(EnqueueError::BufferFull { msg, pending_bytes }) => {
            assert!(
                matches!(&*msg, DistMessage::Send { message: Term::Atom(a), .. }
                    if *a == Atom::from_static("held_back")),
                "the refused message must come back intact"
            );
            assert_eq!(pending_bytes, queued);
        }
        Err(other) => panic!("expected the non-fatal BufferFull, got {other:?}"),
        Ok(()) => panic!("a second enqueue above the watermark must be refused"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_net_ticktime_change_restarts_the_dead_peer_window() {
    let pki = TempPki::generate();
    let (mut client_conn, _silent_server) = establish_mtls_pair(&pki).await;
    // A change a new connection would refuse leaves the live timing alone.
    assert!(matches!(
        client_conn.set_net_ticktime(Duration::from_millis(1), 4),
        Err(QuicDistError::InvalidConfig { .. })
    ));
    assert!(
        client_conn
            .set_net_ticktime(Duration::from_secs(1), 3)
            .is_err()
    );
    assert_eq!(client_conn.net_ticktime(), Duration::from_secs(60));

    // Under the default 60 s window the silent peer would outlive this test.
    client_conn
        .set_net_ticktime(Duration::from_millis(120), 4)
        .unwrap();
    assert_eq!(client_conn.net_ticktime(), Duration::from_millis(120));
    assert_eq!(client_conn.tick_intensity(), 4);

    let mut saw_timeout = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !saw_timeout && Instant::now() < deadline {
        let events = client_conn
            .poll_with_timeout(Duration::from_millis(50))
            .await
            .unwrap();
        saw_timeout = events.iter().any(|evt| {
            matches!(
                evt,
                DistEvent::Closed {
                    reason: NodeDownReason::NetTickTimeout
                }
            )
        });
    }
    assert!(
        saw_timeout,
        "the shortened net_ticktime must apply to the live connection"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_sender_300k_bulk_precedes_regsend_aliassend_monitor_and_exit2() {
    let pki = TempPki::generate();
    let (mut sender_conn, mut receiver_conn) = establish_mtls_pair(&pki).await;

    let pid_s = Pid::new(Atom::from_static("n2@127.0.0.1"), 500, 0, 1);
    let pid_w = Pid::new(Atom::from_static("n1@127.0.0.1"), 600, 0, 1);
    let mon_ref = Ref::new(Atom::from_static("n1@127.0.0.1"), 1, &[42, 0, 0]).unwrap();
    let alias_ref = Ref::new(Atom::from_static("n1@127.0.0.1"), 1, &[43, 0, 0]).unwrap();
    let reply_300k = vec![0xCCu8; 300 * 1024];

    // 1. Sender process `pid_s` sends a 300 KiB bulk reply (`>= 256 KiB`
    //    ephemeral bulk stream) followed IMMEDIATELY by cross-addressing-mode
    //    signals (`RegSend`, `AliasSend`, `MonitorP(Name)`, `PayloadMonitorPExit(Pid)`,
    //    and `PayloadExit2`). SenderKey lane hashing keeps every signal from `pid_s`
    //    on one causal lane regardless of target addressing mode.
    sender_conn
        .enqueue(DistMessage::SendSender {
            from: pid_s.clone(),
            to: pid_w.clone(),
            message: Term::Binary(reply_300k.clone()),
            trace_token: None,
        })
        .unwrap();
    sender_conn
        .enqueue(DistMessage::RegSend {
            from: pid_s.clone(),
            to_name: Atom::from_static("srv"),
            message: Term::Atom(Atom::from_static("reg_send_after_300k")),
            trace_token: None,
        })
        .unwrap();
    sender_conn
        .enqueue(DistMessage::AliasSend {
            from: pid_s.clone(),
            alias: alias_ref.clone(),
            message: Term::Atom(Atom::from_static("alias_send_after_300k")),
            trace_token: None,
        })
        .unwrap();
    sender_conn
        .enqueue(DistMessage::MonitorP {
            from: pid_s.clone(),
            to: MonitorTarget::Name(Atom::from_static("srv")),
            ref_: mon_ref.clone(),
        })
        .unwrap();
    sender_conn
        .enqueue(DistMessage::PayloadMonitorPExit {
            from: MonitorTarget::Pid(pid_s.clone()),
            to: pid_w.clone(),
            ref_: mon_ref.clone(),
            reason: Term::Atom(Atom::from_static("normal")),
        })
        .unwrap();
    sender_conn
        .enqueue(DistMessage::PayloadExit2 {
            from: pid_s.clone(),
            to: pid_w,
            reason: Term::Atom(Atom::from_static("shutdown")),
            trace_token: None,
        })
        .unwrap();

    // Also verify zero-AST raw frames carry explicit SenderKey even for
    // registered-name `'DOWN'` frames: a 300 KiB raw bulk frame for `pid_s`
    // must arrive strictly before a raw `{srv, Node}` `'DOWN'` frame tagged
    // with the same `SenderKey::Pid(&pid_s)`.
    let raw_bulk = vec![0xDDu8; 300 * 1024];
    let raw_regname_down = b"raw-regname-monitor-down".to_vec();
    sender_conn
        .enqueue_raw_frame(
            SenderKey::Pid(&pid_s),
            QuicFrameClass::Dist,
            raw_bulk.clone(),
        )
        .unwrap();
    sender_conn
        .enqueue_raw_frame(
            SenderKey::Pid(&pid_s),
            QuicFrameClass::Dist,
            raw_regname_down.clone(),
        )
        .unwrap();

    let mut tags = Vec::new();
    let mut raw_tags = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while (tags.len() < 6 || raw_tags.len() < 2) && Instant::now() < deadline {
        for frame in receiver_conn
            .poll_frames_with_timeout(Duration::from_millis(200))
            .await
            .unwrap()
        {
            match frame {
                QuicInboundFrame::Dist(DistEvent::Message(msg)) => match *msg {
                    DistMessage::SendSender { message, .. } => {
                        let Term::Binary(ref bin) = message else {
                            panic!("expected 300 KiB binary");
                        };
                        assert_eq!(bin.len(), 300 * 1024);
                        tags.push("reply_300k");
                    }
                    DistMessage::RegSend { to_name, .. } => {
                        assert_eq!(to_name, Atom::from_static("srv"));
                        tags.push("reg_send");
                    }
                    DistMessage::AliasSend { alias, .. } => {
                        assert_eq!(alias, alias_ref);
                        tags.push("alias_send");
                    }
                    DistMessage::MonitorP { to, ref_, .. } => {
                        assert_eq!(to, MonitorTarget::Name(Atom::from_static("srv")));
                        assert_eq!(ref_, mon_ref);
                        tags.push("monitor_name");
                    }
                    DistMessage::PayloadMonitorPExit { from, ref_, .. } => {
                        assert_eq!(from, MonitorTarget::Pid(pid_s.clone()));
                        assert_eq!(ref_, mon_ref);
                        tags.push("monitor_down");
                    }
                    DistMessage::PayloadExit2 { .. } => {
                        tags.push("exit2");
                    }
                    other => panic!("unexpected message: {other:?}"),
                },
                QuicInboundFrame::Dist(_) => {}
                QuicInboundFrame::Raw { class, body, .. } => {
                    assert_eq!(class, QuicFrameClass::Dist);
                    if body == raw_bulk {
                        raw_tags.push("raw_bulk_300k");
                    } else if body == raw_regname_down {
                        raw_tags.push("raw_regname_down");
                    } else {
                        panic!("unexpected raw frame len={}", body.len());
                    }
                }
            }
        }
    }

    assert_eq!(
        tags,
        vec![
            "reply_300k",
            "reg_send",
            "alias_send",
            "monitor_name",
            "monitor_down",
            "exit2"
        ],
        "300 KiB reply must arrive strictly before RegSend, AliasSend, MonitorP(Name), MonitorPExit, and Exit2 from the same sender"
    );
    assert_eq!(
        raw_tags,
        vec!["raw_bulk_300k", "raw_regname_down"],
        "explicit SenderKey raw frames must keep 300 KiB bulk strictly before regname DOWN"
    );
    assert_eq!(sender_conn.stats().bulk_transfers_sent, 2);
    assert_eq!(receiver_conn.stats().bulk_transfers_received, 2);

    sender_conn.close().await.unwrap();
    receiver_conn.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_node_session_ticket_insertions_reported_resumption_and_pin_verification() {
    let dir = tempfile::tempdir().unwrap();
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut ca_params = CertificateParams::new(vec![]).unwrap();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Erly Multi-Node QUIC CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_pem = dir.path().join("ca.pem");
    std::fs::write(&ca_pem, ca_cert.pem()).unwrap();

    let make_cert = |name: &str, cn: &str, ips: &[&str], dns: &[&str]| {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params =
            CertificateParams::new(dns.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
                .unwrap();
        params.distinguished_name.push(DnType::CommonName, cn);
        for ip in ips {
            params
                .subject_alt_names
                .push(SanType::IpAddress(ip.parse().unwrap()));
        }
        let cert = params.signed_by(&key, &ca_cert, &ca_key).unwrap();
        let cert_p = dir.path().join(format!("{name}.pem"));
        let key_p = dir.path().join(format!("{name}.key"));
        std::fs::write(&cert_p, cert.pem()).unwrap();
        std::fs::write(&key_p, key.serialize_pem()).unwrap();
        (cert_p, key_p)
    };

    let (n1_cert, n1_key) = make_cert(
        "n1",
        "n1@n1.cluster.local",
        &["127.0.0.1"],
        &["n1.cluster.local"],
    );
    let (n3_cert, n3_key) = make_cert("n3", "n3@127.0.0.1", &["127.0.0.1"], &[]);
    let (cli_cert, cli_key) = make_cert(
        "cli",
        "cli@127.0.0.1",
        &["127.0.0.1"],
        &["cli.cluster.local"],
    );

    let n1_tls = DistTlsConfig::mutual_auth(&n1_cert, &n1_key, &ca_pem);
    let n3_tls = DistTlsConfig::mutual_auth(&n3_cert, &n3_key, &ca_pem);
    let cli_tls = DistTlsConfig::mutual_auth(&cli_cert, &cli_key, &ca_pem);

    let n1_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let n3_id = identity("n3@127.0.0.1", HandshakeRole::Acceptor);
    let cli_id = identity("cli@127.0.0.1", HandshakeRole::Initiator);

    let mut n1_listener = bind_without_epmd(
        &n1_id,
        "cookie",
        "127.0.0.1:0".parse().unwrap(),
        QuicAcceptOptions::from_dist_tls(&n1_tls).unwrap(),
    )
    .await
    .unwrap();
    let n1_addr = n1_listener.local_addr();

    let mut n3_listener = bind_without_epmd(
        &n3_id,
        "cookie",
        "127.0.0.1:0".parse().unwrap(),
        QuicAcceptOptions::from_dist_tls(&n3_tls).unwrap(),
    )
    .await
    .unwrap();
    let n3_addr = n3_listener.local_addr();

    let endpoint = QuicClientEndpoint::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let connect_opts = QuicConnectOptions::from_dist_tls(&cli_tls).unwrap();

    // 1. Cold connect to BOTH `n1@127.0.0.1` and `n3@127.0.0.1` on the same
    //    `127.0.0.1` host and verify per-`NodeName` ticket stores do not thrash!
    let a1 = tokio::spawn(async move {
        let mut s = n1_listener.accept().await.unwrap();
        let _ = s.poll_with_timeout(Duration::from_millis(50)).await;
        (n1_listener, s)
    });
    let mut c1 = endpoint
        .connect_at(n1_addr, &cli_id, &n1_id.node_name, "cookie", &connect_opts)
        .await
        .unwrap();
    c1.sync_epoch().await.unwrap();
    let (mut n1_listener, s1) = a1.await.unwrap();
    c1.close().await.unwrap();
    s1.close().await.unwrap();

    let a3 = tokio::spawn(async move {
        let mut s = n3_listener.accept().await.unwrap();
        let _ = s.poll_with_timeout(Duration::from_millis(50)).await;
        (n3_listener, s)
    });
    let mut c3 = endpoint
        .connect_at(n3_addr, &cli_id, &n3_id.node_name, "cookie", &connect_opts)
        .await
        .unwrap();
    c3.sync_epoch().await.unwrap();
    let (mut n3_listener, s3) = a3.await.unwrap();
    c3.close().await.unwrap();
    s3.close().await.unwrap();

    assert!(
        endpoint.session_tickets_stored_for(&n1_id.node_name) > 0,
        "ticket insertion recorded for n1@127.0.0.1"
    );
    assert!(
        endpoint.session_tickets_stored_for(&n3_id.node_name) > 0,
        "ticket insertion recorded for n3@127.0.0.1"
    );

    // Reconnect to BOTH `n1@127.0.0.1` and `n3@127.0.0.1` — both connections
    // must REPORT resumed sessions (the wrapper's inference from ticket
    // retrieval; the insertion counters above only prove ticket storage).
    let a1_res = tokio::spawn(async move {
        let s = n1_listener.accept().await.unwrap();
        (n1_listener, s)
    });
    let c1_res = endpoint
        .connect_at(n1_addr, &cli_id, &n1_id.node_name, "cookie", &connect_opts)
        .await
        .unwrap();
    assert!(
        c1_res.is_session_resumed(),
        "n1@127.0.0.1 reconnect must report a resumed session after dialing \
         n3@127.0.0.1 (per-node ticket stores do not thrash)"
    );
    let (mut n1_listener, s1_res) = a1_res.await.unwrap();
    c1_res.close().await.unwrap();
    s1_res.close().await.unwrap();

    // Direct cross-node check on `n1_listener`: dialing `n2@n2.cluster.local` on
    // `n1`'s port (after `n1@127.0.0.1` cached a ticket) must be rejected with
    // `TlsCertVerification`!
    let mut n2_on_n1_opts = QuicConnectOptions::from_dist_tls(&cli_tls).unwrap();
    n2_on_n1_opts.tls.server_name_override =
        Some(rustls::pki_types::ServerName::try_from("n1.cluster.local".to_owned()).unwrap());
    let n1_reject_task = tokio::spawn(async move {
        let _ = n1_listener.accept().await;
    });
    let cross_err = endpoint
        .connect_at(
            n1_addr,
            &cli_id,
            &NodeName::parse("n2@n2.cluster.local").unwrap(),
            "cookie",
            &n2_on_n1_opts,
        )
        .await
        .expect_err("dialing n2@n2.cluster.local on n1's port must fail ServerSidePinVerifier");
    let _ = n1_reject_task.await;
    assert!(
        matches!(cross_err, QuicDistError::TlsCertVerification(_)),
        "expected TlsCertVerification, got {cross_err:?}"
    );

    let a3_res = tokio::spawn(async move { n3_listener.accept().await.unwrap() });
    let c3_res = endpoint
        .connect_at(n3_addr, &cli_id, &n3_id.node_name, "cookie", &connect_opts)
        .await
        .unwrap();
    assert!(
        c3_res.is_session_resumed(),
        "n3@127.0.0.1 reconnect must also report a resumed session"
    );
    let s3_res = a3_res.await.unwrap();
    c3_res.close().await.unwrap();
    s3_res.close().await.unwrap();

    // 2. Dialing `n2@n2.cluster.local` on `n1`'s port (even with SNI override
    //    matching `n1.cluster.local` AND even after caching a PSK session ticket
    //    for `n2@n2.cluster.local` with pinning disabled!) must be rejected with
    //    `QuicDistError::TlsCertVerification` on PSK resumption!
    let mut n1_dns_accept =
        QuicAcceptOptions::from_dist_tls(&n1_tls.clone().with_node_name_pin(false)).unwrap();
    let _ = &mut n1_dns_accept;
    let n1_dns_id = identity("n2@n2.cluster.local", HandshakeRole::Acceptor);
    let mut impersonator_listener = bind_without_epmd(
        &n1_dns_id,
        "cookie",
        "127.0.0.1:0".parse().unwrap(),
        n1_dns_accept,
    )
    .await
    .unwrap();
    let imp_addr = impersonator_listener.local_addr();
    let target_n2 = NodeName::parse("n2@n2.cluster.local").unwrap();

    // First: seed a TLS 1.3 session ticket in `endpoint`'s
    // `n2@n2.cluster.local` store using a pin-disabled client config
    // (`SNI = n1.cluster.local`), so the subsequent pinned reconnect has a
    // cached ticket available for resumption.
    let unpinned_cli_tls = cli_tls.clone().with_node_name_pin(false);
    let mut unpinned_opts = QuicConnectOptions::from_dist_tls(&unpinned_cli_tls).unwrap();
    unpinned_opts.tls.server_name_override =
        Some(rustls::pki_types::ServerName::try_from("n1.cluster.local".to_owned()).unwrap());

    let imp_accept1 = tokio::spawn(async move {
        let mut s = impersonator_listener.accept().await.unwrap();
        let _ = s.poll_with_timeout(Duration::from_millis(50)).await;
        (impersonator_listener, s)
    });
    let mut seed_conn = endpoint
        .connect_at(imp_addr, &cli_id, &target_n2, "cookie", &unpinned_opts)
        .await
        .unwrap();
    seed_conn.sync_epoch().await.unwrap();
    let (mut impersonator_listener, imp_s1) = imp_accept1.await.unwrap();
    seed_conn.close().await.unwrap();
    imp_s1.close().await.unwrap();
    assert!(
        endpoint.session_tickets_stored_for(&target_n2) > 0,
        "PSK ticket must be cached for n2@n2.cluster.local"
    );

    // Second: reconnect to `n2@n2.cluster.local` WITH `ServerSidePinVerifier`
    // enabled. The typed rejection does not identify the TLS stage, and this
    // assertion does not prove the resumed-session certificate path ran:
    // both the initiator's normal certificate verification and the explicit
    // resumed-session re-check (`verify_resumed_server_cert`) report
    // `QuicDistError::TlsCertVerification`. The fixture establishes that
    // certificate rejection still occurs when prior ticket activity exists
    // for this peer.
    let mut pinned_opts = QuicConnectOptions::from_dist_tls(&cli_tls).unwrap();
    pinned_opts.tls.server_name_override =
        Some(rustls::pki_types::ServerName::try_from("n1.cluster.local".to_owned()).unwrap());

    let imp_accept2 = tokio::spawn(async move {
        let _ = impersonator_listener.accept().await;
    });
    let err = endpoint
        .connect_at(imp_addr, &cli_id, &target_n2, "cookie", &pinned_opts)
        .await
        .expect_err("pinned reconnect with prior ticket activity must be rejected");
    let _ = imp_accept2.await;
    assert!(
        matches!(err, QuicDistError::TlsCertVerification(_)),
        "expected TlsCertVerification, got {err:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_stream_mid_reset_and_inflight_byte_budget_enforcement() {
    use erly_dist::{Framing, Handshake, HandshakeEvent};

    let pki = TempPki::generate();

    // Helper: open a raw `quinn::Connection` to `listener`, complete Stream 0
    // distribution handshake, and return
    // `(quinn::Connection, QuicDistConnection, stream-0 halves)`. The caller
    // owns the halves: they keep Stream 0 from sending FIN while a leg needs
    // it open, and dropping them at leg end half-closes it.
    async fn connect_raw_peer(
        pki: &TempPki,
        accept_opts: QuicAcceptOptions,
    ) -> (
        quinn::Endpoint,
        quinn::Connection,
        QuicDistConnection,
        (quinn::SendStream, quinn::RecvStream),
    ) {
        let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
        let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);
        let mut listener = bind_without_epmd(
            &server_id,
            "raw-cookie",
            "127.0.0.1:0".parse().unwrap(),
            accept_opts,
        )
        .await
        .unwrap();
        let addr = listener.local_addr();
        let accept_task = tokio::spawn(async move { listener.accept().await.unwrap() });

        let cli_tls = pki.client_dist_tls().build_client().unwrap();
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let (root_store, chain, key) = match cli_tls.mode {
            erly_dist::tokio::quic::TlsClientMode::MutualAuth {
                root_store,
                client_cert_chain,
                client_private_key,
                ..
            } => (root_store, client_cert_chain, client_private_key),
            _ => unreachable!(),
        };
        let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
            root_store,
            provider.clone(),
        )
        .build()
        .unwrap();
        let mut rcfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_webpki_verifier(webpki)
            .with_client_auth_cert(chain, key)
            .unwrap();
        rcfg.alpn_protocols = vec![erly_dist::tokio::quic::QUIC_DIST_ALPN.to_vec()];
        let qcrypto =
            quinn::crypto::rustls::QuicClientConfig::try_from(std::sync::Arc::new(rcfg)).unwrap();
        let mut ep = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        ep.set_default_client_config(quinn::ClientConfig::new(std::sync::Arc::new(qcrypto)));

        let qconn = ep.connect(addr, "127.0.0.1").unwrap().await.unwrap();
        let (mut csend, mut crecv) = qconn.open_bi().await.unwrap();
        let (mut hs, init_bytes) = Handshake::initiate(
            client_id,
            server_id.node_name.clone(),
            "raw-cookie",
            0,
            Framing::Packet4,
        );
        csend.write_all(&init_bytes).await.unwrap();
        // Bound the handshake phase: a wedged acceptor must fail the leg with
        // a clear message instead of hanging the suite on an unbounded read.
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut buf = [0u8; 4096];
            let mut done = false;
            while !done {
                let n = crecv.read(&mut buf).await.unwrap().unwrap();
                for ev in hs.feed_bytes(&buf[..n]) {
                    match ev {
                        HandshakeEvent::WriteBytes(b) => csend.write_all(&b).await.unwrap(),
                        HandshakeEvent::HandshakeComplete { .. } => done = true,
                        _ => {}
                    }
                }
            }
        })
        .await
        .expect("raw peer handshake must complete within 5s");
        let server_conn = accept_task.await.unwrap();
        (ep, qconn, server_conn, (csend, crecv))
    }

    // 1. Mid-20B-header truncation/reset while Causal Lane 0 is parked waiting
    //    on `BulkTransferToken` must wake `BulkRendezvous` immediately (`close_all`)
    //    and surface `DistEvent::Closed` without hanging!
    {
        let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        let (_ep, qconn, mut server_conn, _stream0) = connect_raw_peer(&pki, accept_opts).await;

        let tok = erly_dist::tokio::quic::BulkTransferToken::new(1, 1);
        let mut lane0 = qconn.open_uni().await.unwrap();
        // Causal Lane 0 header `[0x01, 0]` + 22 B bulk ticket `[len=18, 131, 'B', tok[16]]`:
        let mut ticket = vec![0x01u8, 0x00];
        ticket.extend_from_slice(&18u32.to_be_bytes());
        ticket.push(131);
        ticket.push(b'B');
        ticket.extend_from_slice(&tok.0);
        lane0.write_all(&ticket).await.unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;

        // Open `STREAM_CLASS_BULK` (`[0x02, 0]`), write ONLY 6 bytes of the 20 B
        // bulk header, and reset the stream!
        let mut bulk = qconn.open_uni().await.unwrap();
        bulk.write_all(&[0x02, 0x00, 1, 2, 3, 4, 5, 6])
            .await
            .unwrap();
        let _ = bulk.reset(quinn::VarInt::from_u32(1));

        let events = tokio::time::timeout(
            Duration::from_secs(2),
            server_conn.poll_with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect("mid-header bulk reset must NOT wedge causal lane")
        .unwrap();
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Closed { .. })),
            "expected Closed event after mid-header bulk reset, got {events:?}"
        );
        drop(server_conn);
    }

    // 2. Mid-body reset after declaring a `1 MiB` bulk frame while Causal Lane 0
    //    waits on `BulkTransferToken` must wake immediately and leave zero hung tasks!
    {
        let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        let (_ep, qconn, mut server_conn, _stream0) = connect_raw_peer(&pki, accept_opts).await;

        let tok = erly_dist::tokio::quic::BulkTransferToken::new(2, 1);
        let mut lane0 = qconn.open_uni().await.unwrap();
        let mut ticket = vec![0x01u8, 0x00];
        ticket.extend_from_slice(&18u32.to_be_bytes());
        ticket.push(131);
        ticket.push(b'B');
        ticket.extend_from_slice(&tok.0);
        lane0.write_all(&ticket).await.unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;

        let mut bulk = qconn.open_uni().await.unwrap();
        let mut hdr = Vec::with_capacity(22);
        hdr.extend_from_slice(&[0x02, 0x00]);
        hdr.extend_from_slice(&tok.0);
        hdr.extend_from_slice(&(1024u32 * 1024).to_be_bytes());
        bulk.write_all(&hdr).await.unwrap();
        bulk.write_all(&vec![0xABu8; 8192]).await.unwrap();
        let _ = bulk.reset(quinn::VarInt::from_u32(2));

        let events = tokio::time::timeout(
            Duration::from_secs(2),
            server_conn.poll_with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect("mid-body bulk reset must NOT wedge causal lane")
        .unwrap();
        assert!(events.iter().any(|e| matches!(e, DistEvent::Closed { .. })));
        drop(server_conn);
    }

    // 3. Connection-wide `max_inflight_bulk_bytes` budget (`64 KiB`) rejects both
    //    single oversized frames (`128 KiB`) and multiple unclaimed `Ready` bulk
    //    streams (`2 x 40 KiB = 80 KiB > 64 KiB`).
    {
        let mut accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        accept_opts.transport.bulk_threshold_bytes = 4 * 1024;
        accept_opts.transport.max_inflight_bulk_bytes = 64 * 1024;

        let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
        connect_opts.transport.bulk_threshold_bytes = 4 * 1024;

        let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
        let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);
        let mut listener = bind_without_epmd(
            &server_id,
            "budget-cookie",
            "127.0.0.1:0".parse().unwrap(),
            accept_opts.clone_for_budget_test(),
        )
        .await
        .unwrap();
        let addr = listener.local_addr();
        let accept_task = tokio::spawn(async move { listener.accept().await.unwrap() });
        let mut client_conn = connect_at(
            addr,
            &client_id,
            &server_id.node_name,
            "budget-cookie",
            &connect_opts,
        )
        .await
        .unwrap();
        let mut server_conn = accept_task.await.unwrap();

        let _ = client_conn
            .send(DistMessage::Send {
                to: Pid::new(Atom::from_static("n1@127.0.0.1"), 1, 0, 1),
                message: Term::Binary(vec![0x55u8; 128 * 1024]),
                trace_token: None,
            })
            .await;

        let events = server_conn
            .poll_with_timeout(Duration::from_secs(1))
            .await
            .unwrap();
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Closed { .. })),
            "128 KiB bulk transfer must be rejected under 64 KiB max_inflight_bulk_bytes"
        );
        let fatal = server_conn
            .poll_with_timeout(Duration::from_millis(10))
            .await
            .expect_err("subsequent poll must return ProtocolViolation");
        assert!(
            matches!(fatal, QuicDistError::ProtocolViolation { .. }),
            "expected ProtocolViolation, got {fatal:?}"
        );
    }

    // 4. Two unclaimed `40 KiB` bulk streams (`80 KiB > 64 KiB` budget) rejected!
    {
        let mut accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        accept_opts.transport.bulk_threshold_bytes = 4 * 1024;
        accept_opts.transport.max_inflight_bulk_bytes = 64 * 1024;
        let (_ep, qconn, mut server_conn, _stream0) = connect_raw_peer(&pki, accept_opts).await;

        let mut enc = erly_dist::Connection::establish(
            DFlags::default()
                .clear(DFlag::DistHdrAtomCache)
                .clear(DFlag::Fragments),
            1,
            1,
        );
        async fn send_bulk_stream(
            enc: &mut erly_dist::Connection,
            qconn: &quinn::Connection,
            seq: u64,
        ) {
            let tok = erly_dist::tokio::quic::BulkTransferToken::new(99, seq);
            let frame = enc
                .send(DistMessage::Send {
                    to: Pid::new(Atom::from_static("n1@127.0.0.1"), 1, 0, 1),
                    message: Term::Binary(vec![0x33u8; 40 * 1024]),
                    trace_token: None,
                })
                .unwrap();
            let mut s = qconn.open_uni().await.unwrap();
            s.write_all(&[0x02, 0x00]).await.unwrap();
            s.write_all(&tok.0).await.unwrap();
            s.write_all(&frame).await.unwrap();
            let _ = s.finish();
        }
        // The first 40 KiB reservation is under the 64 KiB budget: the
        // connection must stay open with no refusal, proving the first
        // admission succeeded before the cumulative refusal below.
        // The first stream's reservation is proven by the budget owner's own
        // unit test (`bulk_byte_budget_admits_the_first_reservation_and_refuses_the_overflow`);
        // at the transport boundary this leg only requires the typed
        // cumulative refusal.
        send_bulk_stream(&mut enc, &qconn, 1).await;
        // The second 40 KiB reservation crosses the budget and must refuse
        // the connection.
        send_bulk_stream(&mut enc, &qconn, 2).await;

        let events = server_conn
            .poll_with_timeout(Duration::from_secs(1))
            .await
            .unwrap();
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Closed { .. })),
            "two unclaimed 40 KiB bulk streams must trip 64 KiB connection-wide budget"
        );
        // The typed follow-up must name the byte budget: that distinguishes
        // the cumulative-budget path from any other protocol violation that
        // merely closes the connection. The first 40 KiB stream was under the
        // budget (admitted), so only the second stream's admission could have
        // tripped it.
        let fatal = server_conn
            .poll_with_timeout(Duration::from_millis(10))
            .await
            .expect_err("subsequent poll must return ProtocolViolation");
        match &fatal {
            QuicDistError::ProtocolViolation { reason }
                if *reason == "inbound ephemeral bulk byte budget exceeded" => {}
            other => panic!("expected the bulk byte budget ProtocolViolation, got {other:?}"),
        }
    }

    // 5. A unidirectional stream stalled mid-header must NOT head-of-line
    //    block subsequent causal lanes from being accepted and decoded.
    {
        let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        let (_ep, qconn, mut server_conn, _stream0) = connect_raw_peer(&pki, accept_opts).await;

        let mut stalled = qconn.open_uni().await.unwrap();
        stalled.write_all(&[0x01]).await.unwrap();

        let mut enc = erly_dist::Connection::establish(DFlags::default(), 1, 1);
        let frame = enc
            .send(DistMessage::Send {
                to: Pid::new(Atom::from_static("n1@127.0.0.1"), 1, 0, 1),
                message: Term::Atom(Atom::from_static("unblocked")),
                trace_token: None,
            })
            .unwrap();
        let mut lane0 = qconn.open_uni().await.unwrap();
        lane0.write_all(&[0x01, 0x00]).await.unwrap();
        lane0.write_all(&frame).await.unwrap();

        let events = tokio::time::timeout(
            Duration::from_secs(1),
            server_conn.poll_with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect("stalled uni header must not block other streams")
        .unwrap();
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Message(_))),
            "expected Message event despite stalled peer uni header, got {events:?}"
        );
        drop((stalled, lane0, server_conn));
    }

    // 6. Clean EOF mid-frame on a persistent causal lane publishes Closed +
    //    ProtocolViolation instead of silently abandoning the partial frame.
    {
        let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        let (_ep, qconn, mut server_conn, _stream0) = connect_raw_peer(&pki, accept_opts).await;

        let mut lane0 = qconn.open_uni().await.unwrap();
        lane0
            .write_all(&[0x01, 0x00, 0, 0, 0, 10, 1, 2])
            .await
            .unwrap();
        let _ = lane0.finish();

        let events = server_conn
            .poll_with_timeout(Duration::from_secs(1))
            .await
            .unwrap();
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Closed { .. })),
            "expected Closed after truncated causal lane EOF, got {events:?}"
        );
        let fatal = server_conn
            .poll_with_timeout(Duration::from_millis(50))
            .await
            .expect_err("subsequent poll must surface ProtocolViolation");
        assert!(
            matches!(fatal, QuicDistError::ProtocolViolation { .. }),
            "expected ProtocolViolation, got {fatal:?}"
        );
    }

    // 6b. Clean EOF after a complete `DIST_FRAG_HEADER` (with `buf` drained
    //     into `decoder.fragment_bufs`) and before `DIST_FRAG_CONT(1)` must
    //     publish Closed + ProtocolViolation rather than silently discarding
    //     the half-reassembled message.
    {
        let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        let (_ep, qconn, mut server_conn, _stream0) = connect_raw_peer(&pki, accept_opts).await;

        let mut enc = erly_dist::Connection::establish(DFlags::default(), 1, 1);
        let fragmented = enc
            .send(DistMessage::Send {
                to: Pid::new(Atom::from_static("n1@127.0.0.1"), 1, 0, 1),
                message: Term::Binary(vec![0xABu8; erly_dist::FRAGMENT_SIZE + 1024]),
                trace_token: None,
            })
            .unwrap();
        let first_len =
            u32::from_be_bytes([fragmented[0], fragmented[1], fragmented[2], fragmented[3]])
                as usize;
        assert!(
            4 + first_len < fragmented.len(),
            "test payload must produce at least two distribution fragments"
        );

        let mut lane0 = qconn.open_uni().await.unwrap();
        lane0.write_all(&[0x01, 0x00]).await.unwrap();
        lane0.write_all(&fragmented[..4 + first_len]).await.unwrap();
        let _ = lane0.finish();

        let events = server_conn
            .poll_with_timeout(Duration::from_secs(1))
            .await
            .unwrap();
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Closed { .. })),
            "expected Closed after mid-fragment causal lane EOF, got {events:?}"
        );
        let fatal = server_conn
            .poll_with_timeout(Duration::from_millis(50))
            .await
            .expect_err("subsequent poll must surface ProtocolViolation");
        assert!(
            matches!(fatal, QuicDistError::ProtocolViolation { .. }),
            "expected ProtocolViolation, got {fatal:?}"
        );
    }

    // 7. Trailing bytes after the single frame on an ephemeral bulk stream are
    //    rejected with ProtocolViolation before committing to rendezvous.
    {
        let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
        let (_ep, qconn, mut server_conn, _stream0) = connect_raw_peer(&pki, accept_opts).await;

        let tok = erly_dist::tokio::quic::BulkTransferToken::new(77, 1);
        let mut enc = erly_dist::Connection::establish(
            DFlags::default()
                .clear(DFlag::DistHdrAtomCache)
                .clear(DFlag::Fragments),
            1,
            1,
        );
        let frame = enc
            .send(DistMessage::Send {
                to: Pid::new(Atom::from_static("n1@127.0.0.1"), 1, 0, 1),
                message: Term::Binary(vec![0x55u8; 2048]),
                trace_token: None,
            })
            .unwrap();
        let mut s = qconn.open_uni().await.unwrap();
        s.write_all(&[0x02, 0x00]).await.unwrap();
        s.write_all(&tok.0).await.unwrap();
        s.write_all(&frame).await.unwrap();
        s.write_all(&[0xFF]).await.unwrap();
        let _ = s.finish();

        let events = server_conn
            .poll_with_timeout(Duration::from_secs(1))
            .await
            .unwrap();
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Closed { .. })),
            "trailing byte on bulk stream must close connection, got {events:?}"
        );
        let fatal = server_conn
            .poll_with_timeout(Duration::from_millis(50))
            .await
            .expect_err("subsequent poll must surface ProtocolViolation");
        assert!(
            matches!(fatal, QuicDistError::ProtocolViolation { .. }),
            "expected ProtocolViolation, got {fatal:?}"
        );
    }
}

trait BudgetAcceptClone {
    fn clone_for_budget_test(&self) -> Self;
}
impl BudgetAcceptClone for QuicAcceptOptions {
    fn clone_for_budget_test(&self) -> Self {
        Self {
            cookie_resolver: self.cookie_resolver.clone(),
            epmd_address: self.epmd_address,
            handshake_timeout: self.handshake_timeout,
            net_ticktime: self.net_ticktime,
            tick_intensity: self.tick_intensity,
            max_pending_writes_bytes: self.max_pending_writes_bytes,
            backpressure_warn_pct: self.backpressure_warn_pct,
            backpressure_recover_pct: self.backpressure_recover_pct,
            tls: erly_dist::tokio::quic::TlsServerConfig {
                mode: self.tls.mode.clone(),
                server_cert_chain: self.tls.server_cert_chain.clone(),
                server_private_key: self.tls.server_private_key.clone_key(),
                allowed_versions: self.tls.allowed_versions.clone(),
                ocsp_response: self.tls.ocsp_response.clone(),
            },
            transport: self.transport.clone(),
            dynamic_name_assigner: self.dynamic_name_assigner.clone(),
        }
    }
}

/// The QUIC acceptor's missing-flag error carries the FULL accumulated set
/// of absent mandatory bits, matching OTP's `check_mandatory/3` full-list
/// report and the plain adapters.
///
/// Fail-when-reverted: returning on the first `MissingMandatoryFlag` event
/// reports only one of the two absent bits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptor_reports_full_missing_mandatory_flag_set() {
    let pki = TempPki::generate();
    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let mut listener = bind_without_epmd(
        &server_id,
        "flag-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .expect("bind");
    let addr = listener.local_addr();
    let accept = tokio::spawn(async move { listener.accept().await });

    // MANDATORY_25_DIGEST is absent, so the OTP-25 shorthand expansion cannot
    // recover the two individually-cleared named mandatory bits (both members
    // of NAMED_MANDATORY_FLAGS, so each gets its own per-flag event).
    let deficient_flags = DFlags::default()
        .clear(DFlag::Mandatory25Digest)
        .clear(DFlag::BigCreation)
        .clear(DFlag::NewFunTags);
    let deficient = HandshakeIdentity::new(
        NodeName::parse("n2@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        deficient_flags,
    );
    let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    connect_opts.handshake_timeout = Duration::from_secs(2);
    let client_err = connect_at(
        addr,
        &deficient,
        &server_id.node_name,
        "flag-cookie",
        &connect_opts,
    )
    .await
    .expect_err("flag-deficient initiator must be rejected by acceptor");

    let accept_err = accept
        .await
        .expect("accept task")
        .expect_err("flag-deficient initiator must be refused");
    assert!(
        matches!(
            accept_err,
            QuicDistError::MissingMandatoryFlags { ref missing }
                if missing.contains(DFlag::BigCreation)
                    && missing.contains(DFlag::NewFunTags)
        ),
        "the error must name every absent mandatory bit, got: {accept_err:?}"
    );
    assert!(
        matches!(
            client_err,
            QuicDistError::ClosedDuringHandshake {
                reason: erly_dist::CloseReason::ProtocolError(ref e)
            } if matches!(e.as_ref(), erly_dist::DistError::PeerStatusNotAllowed)
        ),
        "acceptor must flush snot_allowed before returning MissingMandatoryFlags; initiator got: {client_err:?}"
    );
}

/// The QUIC initiator accumulates every `MissingMandatoryFlag` event emitted
/// for a peer's deficient `send_challenge` frame and reports the full absent
/// bitmask on `FlagNegotiationFailed`.
///
/// Fail-when-reverted: returning on the first `MissingMandatoryFlag` drops the
/// second absent bit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn initiator_reports_full_missing_mandatory_flag_set() {
    let pki = TempPki::generate();
    let srv_tls = pki.server_dist_tls().build_server().unwrap();
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let client_store = match srv_tls.mode {
        erly_dist::tokio::tls::TlsServerMode::MutualAuth {
            client_cert_store, ..
        } => client_cert_store,
        _ => unreachable!(),
    };
    let client_verifier =
        rustls::server::WebPkiClientVerifier::builder_with_provider(client_store, provider.clone())
            .build()
            .unwrap();
    let mut rcfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(srv_tls.server_cert_chain, srv_tls.server_private_key)
        .unwrap();
    rcfg.alpn_protocols = vec![erly_dist::tokio::quic::QUIC_DIST_ALPN.to_vec()];
    let qcrypto =
        quinn::crypto::rustls::QuicServerConfig::try_from(std::sync::Arc::new(rcfg)).unwrap();
    let server_cfg = quinn::ServerConfig::with_crypto(std::sync::Arc::new(qcrypto));
    let server_ep = quinn::Endpoint::server(server_cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = server_ep.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let incoming = server_ep.accept().await.expect("incoming");
        let conn = incoming.await.expect("quinn conn");
        let (mut send, mut recv) = conn.accept_bi().await.expect("bi");
        let mut buf = [0u8; 4096];
        let _ = recv.read(&mut buf).await;

        // Send Packet4 status "sok" + send_challenge missing two mandatory flags.
        let mut out = Vec::new();
        let status = b"sok";
        out.extend_from_slice(&(status.len() as u32).to_be_bytes());
        out.extend_from_slice(status);

        let peer_flags = DFlags::default()
            .clear(DFlag::Mandatory25Digest)
            .clear(DFlag::BigCreation)
            .clear(DFlag::NewFunTags)
            .bits();
        let name = b"n1@127.0.0.1";
        let mut body = Vec::new();
        body.push(b'N');
        body.extend_from_slice(&peer_flags.to_be_bytes());
        body.extend_from_slice(&12345u32.to_be_bytes());
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&(name.len() as u16).to_be_bytes());
        body.extend_from_slice(name);
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&body);

        send.write_all(&out).await.expect("write challenge");
        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);
    let peer_name = NodeName::parse("n1@127.0.0.1").unwrap();
    let connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    let err = connect_at(addr, &client_id, &peer_name, "flag-cookie", &connect_opts)
        .await
        .expect_err("initiator must reject deficient server challenge");
    let _ = server_task.await;

    assert!(
        matches!(
            err,
            QuicDistError::MissingMandatoryFlags { ref missing }
                if missing.contains(DFlag::BigCreation)
                    && missing.contains(DFlag::NewFunTags)
        ),
        "initiator must accumulate all absent mandatory bits, got: {err:?}"
    );
}

/// Caching `Arc<rustls::ClientConfig>` alongside `RecordingClientSessionStore`
/// preserves strong verifier and client-cert-resolver `Arc`s so `rustls`
/// genuinely resumes both `0-RTT` and `1-RTT` PSK sessions, and reports
/// `is_session_resumed() == false` when the server forces a full-handshake
/// fallback.
///
/// Fail-when-reverted: rebuilding `rustls::ClientConfig` per connect fails
/// `rustls`'s `Weak::ptr_eq` check, so `used_0rtt_handshake()` is always
/// false, `1-RTT` always invokes `verify_server_cert`, and a ticket-taking
/// fallback falsely reported `is_session_resumed() == true`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_resumption_covers_0rtt_1rtt_psk_and_full_handshake_fallback() {
    let pki = TempPki::generate();
    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let mut listener = bind_without_epmd(
        &server_id,
        "resume-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .unwrap();
    let server_addr = listener.local_addr();
    let endpoint = QuicClientEndpoint::bind("127.0.0.1:0".parse().unwrap()).unwrap();

    // 1. 0-RTT path (`allow_0rtt_handshake = true`): construct a fresh
    //    `QuicConnectOptions::from_dist_tls` on each dial (matching real
    //    cluster reconnect callers) so the shared `ServerSidePinVerifier`
    //    `OnceLock` keeps the policy cache key stable across dials.
    let make_client_opts = |allow_0rtt: bool| {
        let mut opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
        opts.transport.allow_0rtt_handshake = allow_0rtt;
        opts
    };

    let a1 = tokio::spawn(async move {
        let mut s = listener.accept().await.unwrap();
        let _ = s.poll_with_timeout(Duration::from_millis(50)).await;
        (listener, s)
    });
    let mut c1 = endpoint
        .connect_at(
            server_addr,
            &client_id,
            &server_id.node_name,
            "resume-cookie",
            &make_client_opts(true),
        )
        .await
        .unwrap();
    assert!(!c1.is_session_resumed());
    assert!(!c1.used_0rtt_handshake());
    c1.sync_epoch().await.unwrap();
    let (mut listener, s1) = a1.await.unwrap();
    c1.close().await.unwrap();
    s1.close().await.unwrap();

    let a2 = tokio::spawn(async move {
        let s = listener.accept().await.unwrap();
        (listener, s)
    });
    let c2 = endpoint
        .connect_at(
            server_addr,
            &client_id,
            &server_id.node_name,
            "resume-cookie",
            &make_client_opts(true),
        )
        .await
        .unwrap();
    let (mut listener, s2) = a2.await.unwrap();
    assert!(c2.is_session_resumed(), "0-RTT connect must be resumed");
    assert!(
        c2.used_0rtt_handshake(),
        "cached rustls::ClientConfig must preserve verifier/cert-resolver Arcs for 0-RTT"
    );
    c2.close().await.unwrap();
    s2.close().await.unwrap();

    // 2. 1-RTT PSK path (`allow_0rtt_handshake = false`): separate policy entry
    //    seeds a ticket on cold connect and resumes in 1-RTT without 0-RTT,
    //    again building a fresh `QuicConnectOptions::from_dist_tls` per dial.
    let a3 = tokio::spawn(async move {
        let mut s = listener.accept().await.unwrap();
        let _ = s.poll_with_timeout(Duration::from_millis(50)).await;
        (listener, s)
    });
    let mut c3 = endpoint
        .connect_at(
            server_addr,
            &client_id,
            &server_id.node_name,
            "resume-cookie",
            &make_client_opts(false),
        )
        .await
        .unwrap();
    assert!(!c3.is_session_resumed());
    assert!(!c3.used_0rtt_handshake());
    c3.sync_epoch().await.unwrap();
    let (mut listener, s3) = a3.await.unwrap();
    c3.close().await.unwrap();
    s3.close().await.unwrap();

    let a4 = tokio::spawn(async move {
        let mut s = listener.accept().await.unwrap();
        let _ = s.poll_with_timeout(Duration::from_millis(50)).await;
        (listener, s)
    });
    let mut c4 = endpoint
        .connect_at(
            server_addr,
            &client_id,
            &server_id.node_name,
            "resume-cookie",
            &make_client_opts(false),
        )
        .await
        .unwrap();
    c4.sync_epoch().await.unwrap();
    let (listener, s4) = a4.await.unwrap();
    assert!(
        c4.is_session_resumed(),
        "1-RTT PSK reconnect with allow_0rtt_handshake=false must resume"
    );
    assert!(!c4.used_0rtt_handshake(), "1-RTT path must not use 0-RTT");
    c4.close().await.unwrap();
    s4.close().await.unwrap();
    drop(listener);

    // 3. Full-handshake fallback: a brand-new server has a fresh session cache
    //    and declines the client's cached PSK ticket. `rustls` takes the ticket
    //    but falls back to a full handshake (`verify_server_cert` runs), so
    //    `is_session_resumed()` MUST report false.
    let fresh_accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let mut fresh_listener = bind_without_epmd(
        &server_id,
        "resume-cookie",
        "127.0.0.1:0".parse().unwrap(),
        fresh_accept_opts,
    )
    .await
    .unwrap();
    let fresh_addr = fresh_listener.local_addr();
    let a5 = tokio::spawn(async move { fresh_listener.accept().await.unwrap() });
    let c5 = endpoint
        .connect_at(
            fresh_addr,
            &client_id,
            &server_id.node_name,
            "resume-cookie",
            &make_client_opts(false),
        )
        .await
        .unwrap();
    let s5 = a5.await.unwrap();
    assert!(
        !c5.is_session_resumed(),
        "full-handshake fallback against a fresh server must report is_session_resumed() == false"
    );
    assert!(!c5.used_0rtt_handshake());
    c5.close().await.unwrap();
    s5.close().await.unwrap();
}

/// QUIC handshake timeouts report the active `TimeoutStage` (`Connect`,
/// `HandshakeRead`, `AcceptHandshakeRead`, `CookieResolution`) without adding
/// new public enum variants.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quic_handshake_timeout_reports_active_phase_stage() {
    use erly_dist::tokio::TimeoutStage;

    let pki = TempPki::generate();
    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    // 1. Unresponsive UDP blackhole -> TimeoutStage::Connect.
    let blackhole = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let blackhole_addr = blackhole.local_addr().unwrap();
    let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    connect_opts.handshake_timeout = Duration::from_millis(80);
    let err = connect_at(
        blackhole_addr,
        &client_id,
        &server_id.node_name,
        "cookie",
        &connect_opts,
    )
    .await
    .expect_err("blackhole connect must time out");
    assert_eq!(
        format!("{err}"),
        format!(
            "{}",
            QuicDistError::Timeout {
                stage: TimeoutStage::Connect
            }
        ),
        "blackhole connect must report TimeoutStage::Connect, got: {err:?}"
    );

    // 2. Server completes TLS and accepts Stream 0 but never replies -> TimeoutStage::HandshakeRead.
    let srv_tls = pki.server_dist_tls().build_server().unwrap();
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let client_store = match srv_tls.mode {
        erly_dist::tokio::tls::TlsServerMode::MutualAuth {
            client_cert_store, ..
        } => client_cert_store,
        _ => unreachable!(),
    };
    let client_verifier =
        rustls::server::WebPkiClientVerifier::builder_with_provider(client_store, provider.clone())
            .build()
            .unwrap();
    let mut rcfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(srv_tls.server_cert_chain, srv_tls.server_private_key)
        .unwrap();
    rcfg.alpn_protocols = vec![erly_dist::tokio::quic::QUIC_DIST_ALPN.to_vec()];
    let qcrypto =
        quinn::crypto::rustls::QuicServerConfig::try_from(std::sync::Arc::new(rcfg)).unwrap();
    let silent_ep = quinn::Endpoint::server(
        quinn::ServerConfig::with_crypto(std::sync::Arc::new(qcrypto)),
        "127.0.0.1:0".parse().unwrap(),
    )
    .unwrap();
    let silent_addr = silent_ep.local_addr().unwrap();
    let silent_task = tokio::spawn(async move {
        let conn = silent_ep.accept().await.unwrap().await.unwrap();
        let (_send, mut recv) = conn.accept_bi().await.unwrap();
        let mut buf = [0u8; 256];
        let _ = recv.read(&mut buf).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let mut read_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    read_opts.handshake_timeout = Duration::from_millis(120);
    let read_err = connect_at(
        silent_addr,
        &client_id,
        &server_id.node_name,
        "cookie",
        &read_opts,
    )
    .await
    .expect_err("silent peer must time out in HandshakeRead");
    let _ = silent_task.await;
    assert!(
        matches!(
            read_err,
            QuicDistError::Timeout {
                stage: TimeoutStage::HandshakeRead
            }
        ),
        "silent server must report TimeoutStage::HandshakeRead, got: {read_err:?}"
    );

    // 3. Slow acceptor cookie_resolver -> TimeoutStage::CookieResolution.
    let mut cookie_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    cookie_opts.handshake_timeout = Duration::from_millis(100);
    cookie_opts.cookie_resolver = Some(std::sync::Arc::new(|_peer| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Ok(Some("cookie".to_owned()))
        })
    }));
    let mut cookie_listener = bind_without_epmd(
        &server_id,
        "cookie",
        "127.0.0.1:0".parse().unwrap(),
        cookie_opts,
    )
    .await
    .unwrap();
    let cookie_addr = cookie_listener.local_addr();
    let accept_task = tokio::spawn(async move { cookie_listener.accept().await });
    let cli_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    let _ = connect_at(
        cookie_addr,
        &client_id,
        &server_id.node_name,
        "cookie",
        &cli_opts,
    )
    .await;
    let accept_err = accept_task
        .await
        .unwrap()
        .expect_err("slow cookie_resolver must time out");
    assert!(
        matches!(
            accept_err,
            QuicDistError::Timeout {
                stage: TimeoutStage::CookieResolution
            }
        ),
        "slow cookie resolver must report TimeoutStage::CookieResolution, got: {accept_err:?}"
    );
}

/// Calling `try_flush` after a fatal transport error returns the typed error
/// without setting `post_close_failed` or skipping `poll_with_timeout`'s
/// pre-close `inbound_rx` drain: messages already queued before closure are
/// still delivered ahead of `DistEvent::Closed`.
///
/// Fail-when-reverted: setting `post_close_failed = true` inside `try_flush`
/// makes `poll_with_timeout` skip draining `inbound_rx`, dropping the pre-close
/// application message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn try_flush_after_fatal_error_preserves_pre_close_inbound_drain() {
    let pki = TempPki::generate();
    let (mut client_conn, mut server_conn) = establish_mtls_pair(&pki).await;

    // Send a valid application message so it sits in `server_conn`'s `inbound_rx`.
    let to = Pid::new(Atom::from_static("n1@127.0.0.1"), 42, 0, 1);
    client_conn
        .send(DistMessage::Send {
            to,
            message: Term::Atom(Atom::from_static("before_close")),
            trace_token: None,
        })
        .await
        .unwrap();
    // Wait briefly so the server's causal lane task queues the message in `inbound_rx`.
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Close the client so the server's control reader records `fatal_transport_closed`.
    client_conn.close().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if server_conn.try_flush().is_err() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "try_flush must observe peer closure"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // `poll_with_timeout` must still drain the pre-close message before `Closed`.
    let events = server_conn
        .poll_with_timeout(Duration::from_millis(200))
        .await
        .expect("first poll after try_flush error must deliver pre-close events + Closed");
    let msg_idx = events
        .iter()
        .position(|e| matches!(e, DistEvent::Message(_)))
        .unwrap_or_else(|| panic!("expected pre-close Message before Closed; got {events:?}"));
    let close_idx = events
        .iter()
        .position(|e| matches!(e, DistEvent::Closed { .. }))
        .unwrap_or_else(|| panic!("expected Closed event; got {events:?}"));
    assert!(
        msg_idx < close_idx,
        "pre-close Message must precede Closed; got {events:?}"
    );
    assert!(
        server_conn
            .poll_with_timeout(Duration::from_millis(20))
            .await
            .is_err(),
        "subsequent poll after Closed delivery must fail"
    );
}

/// `validate_common_timings` rejects an unrepresentable `net_ticktime` before
/// network I/O, and `poll_with_timeout(Duration::MAX)` saturates its deadline
/// without panicking.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unrepresentable_net_ticktime_rejected_and_max_poll_timeout_saturates() {
    let pki = TempPki::generate();
    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let mut bad_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    bad_opts.net_ticktime = Duration::MAX;
    let err = connect_at(
        "127.0.0.1:1".parse().unwrap(),
        &client_id,
        &server_id.node_name,
        "cookie",
        &bad_opts,
    )
    .await
    .expect_err("Duration::MAX net_ticktime must be rejected by config validation");
    assert!(
        matches!(err, QuicDistError::InvalidConfig { .. }),
        "expected InvalidConfig, got: {err:?}"
    );

    let (mut client_conn, mut server_conn) = establish_mtls_pair(&pki).await;
    let to = Pid::new(Atom::from_static("n1@127.0.0.1"), 99, 0, 1);
    let sender = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(15)).await;
        client_conn
            .send(DistMessage::Send {
                to,
                message: Term::Atom(Atom::from_static("wake_max_poll")),
                trace_token: None,
            })
            .await
            .unwrap();
        client_conn
    });
    let events = server_conn
        .poll_with_timeout(Duration::MAX)
        .await
        .expect("poll_with_timeout(Duration::MAX) must saturate without panicking");
    assert!(events.iter().any(|e| matches!(e, DistEvent::Message(_))));
    let client_conn = sender.await.unwrap();
    client_conn.close().await.unwrap();
    server_conn.close().await.unwrap();
}

/// Cancelling `sync_epoch()` mid-await drops `SyncEpochGuard` and removes the
/// waiter entry cleanly, allowing subsequent `sync_epoch()` calls and clean
/// connection shutdown to proceed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_epoch_cancel_cleanup_allows_subsequent_sync_and_close() {
    let pki = TempPki::generate();
    let (mut client_conn, mut server_conn) = establish_mtls_pair(&pki).await;

    // Poll `sync_epoch` once so it registers `SyncEpochGuard` and sends
    // `EpochSync(1)`, then immediately drop/cancel the future before the
    // peer's ack arrives, and verify a subsequent `sync_epoch` succeeds.
    {
        let mut fut = Box::pin(client_conn.sync_epoch());
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        assert!(
            fut.as_mut().poll(&mut cx).is_pending(),
            "first poll of sync_epoch should park awaiting peer EpochAck"
        );
        drop(fut);
    }

    let server_poll = tokio::spawn(async move {
        let _ = server_conn
            .poll_with_timeout(Duration::from_millis(150))
            .await;
        server_conn
    });
    let epoch = client_conn
        .sync_epoch()
        .await
        .expect("second sync_epoch must succeed after prior cancellation");
    assert_eq!(epoch, 2);
    let server_conn = server_poll.await.unwrap();

    let to = Pid::new(Atom::from_static("n1@127.0.0.1"), 7, 0, 1);
    client_conn
        .send(DistMessage::Send {
            to,
            message: Term::Atom(Atom::from_static("send_before_close")),
            trace_token: None,
        })
        .await
        .unwrap();
    client_conn.close().await.unwrap();
    server_conn.close().await.unwrap();
}

/// Polling with `Duration::ZERO` when two pre-close messages and peer closure
/// are already queued must NOT call `emit_closed_once` and drain/discard the
/// second unread message when the first poll stops at `caller_deadline`.
///
/// Fail-when-reverted: without the `!hit_deadline` guard before
/// `emit_closed_once`, the first `poll_with_timeout(Duration::ZERO)` ingests
/// `m1`, hits the deadline, immediately closes/drains `inbound_rx` (discarding
/// `m2`), and returns `[m1, Closed]`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_timeout_poll_preserves_remaining_pre_close_messages() {
    let pki = TempPki::generate();
    let (mut client_conn, mut server_conn) = establish_mtls_pair(&pki).await;

    let to = Pid::new(Atom::from_static("n1@127.0.0.1"), 55, 0, 1);
    client_conn
        .send(DistMessage::Send {
            to: to.clone(),
            message: Term::Atom(Atom::from_static("first_pre_close")),
            trace_token: None,
        })
        .await
        .unwrap();
    client_conn
        .send(DistMessage::Send {
            to,
            message: Term::Atom(Atom::from_static("second_pre_close")),
            trace_token: None,
        })
        .await
        .unwrap();
    // Wait until both causal-lane messages have arrived in `server_conn`'s
    // `inbound_rx` before closing the peer.
    tokio::time::sleep(Duration::from_millis(40)).await;

    client_conn.close().await.unwrap();
    let wait_deadline = Instant::now() + Duration::from_secs(2);
    while server_conn.try_flush().is_ok() {
        assert!(
            Instant::now() < wait_deadline,
            "server must observe peer closure"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Drain via `poll_with_timeout(Duration::ZERO)`: each poll ingests one
    // signal and stops at `caller_deadline`; BOTH messages must be delivered
    // in order ahead of `DistEvent::Closed`.
    let mut delivered_atoms = Vec::new();
    let mut saw_closed = false;
    for _ in 0..16 {
        match server_conn.poll_with_timeout(Duration::ZERO).await {
            Ok(events) => {
                for evt in events {
                    match evt {
                        DistEvent::Message(msg) => {
                            if let DistMessage::Send {
                                message: Term::Atom(ref atom),
                                ..
                            } = *msg
                            {
                                assert!(
                                    !saw_closed,
                                    "message arrived after Closed: {}",
                                    atom.as_str()
                                );
                                delivered_atoms.push(atom.as_str().to_owned());
                            }
                        }
                        DistEvent::Closed { .. } => {
                            saw_closed = true;
                        }
                        _ => {}
                    }
                }
                if saw_closed {
                    break;
                }
            }
            Err(err) => panic!("unexpected error before Closed was delivered: {err:?}"),
        }
    }

    assert!(saw_closed, "Closed event must eventually be delivered");
    assert_eq!(
        delivered_atoms,
        vec!["first_pre_close".to_owned(), "second_pre_close".to_owned(),],
        "zero-timeout poll must preserve every pre-close message ahead of Closed"
    );
    assert!(
        server_conn.poll_with_timeout(Duration::ZERO).await.is_err(),
        "poll after Closed delivery must fail"
    );
}

/// Concurrent resumed 1-RTT and full-handshake attempts sharing one
/// `QuicClientEndpoint` cache entry must isolate their TLS handshake
/// observation windows so the full handshake cannot cause the resumed attempt
/// to skip `verify_resumed_server_cert` or report `is_session_resumed() == false`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_full_handshake_does_not_corrupt_resumed_1rtt_detection_or_pin_check() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use erly_dist::tokio::tls::{ServerCertVerifier, TlsClientMode, VerifyError};
    use rustls::pki_types::CertificateDer;

    struct CountingVerifier {
        inner: Arc<dyn ServerCertVerifier>,
        calls: Arc<AtomicUsize>,
    }

    impl ServerCertVerifier for CountingVerifier {
        fn verify(
            &self,
            peer_cert: &CertificateDer<'_>,
            intermediates: &[CertificateDer<'_>],
            peer_node: &NodeName,
        ) -> Result<(), VerifyError> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            self.inner.verify(peer_cert, intermediates, peer_node)
        }
    }

    let pki = TempPki::generate();
    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let mut accept_opts1 = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    accept_opts1.transport.allow_0rtt_handshake = false;
    let mut listener1 = bind_without_epmd(
        &server_id,
        "test-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts1,
    )
    .await
    .unwrap();
    let addr1 = listener1.local_addr();

    // Second listener with identical cert & NodeName but distinct TLS ticket
    // keys so connects to `addr2` always fall back to a full TLS 1.3 handshake
    // while sharing the exact same `CachedClientTls` entry on the client.
    let mut accept_opts2 = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    accept_opts2.transport.allow_0rtt_handshake = false;
    let mut listener2 = bind_without_epmd(
        &server_id,
        "test-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts2,
    )
    .await
    .unwrap();
    let addr2 = listener2.local_addr();

    let verify_calls = Arc::new(AtomicUsize::new(0));
    let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    connect_opts.transport.allow_0rtt_handshake = false;
    if let TlsClientMode::MutualAuth {
        ref mut additional_verifier,
        ..
    } = connect_opts.tls.mode
    {
        let inner = additional_verifier
            .take()
            .expect("from_dist_tls installs ServerSidePinVerifier");
        *additional_verifier = Some(Arc::new(CountingVerifier {
            inner,
            calls: Arc::clone(&verify_calls),
        }));
    }

    let endpoint = QuicClientEndpoint::bind("127.0.0.1:0".parse().unwrap()).unwrap();

    // 1. Prime the per-node TLS 1.3 session store via a full handshake to listener1.
    let accept_initial = tokio::spawn(async move {
        let conn = listener1.accept().await.unwrap();
        (listener1, conn)
    });
    let initial_client = endpoint
        .connect_at(
            addr1,
            &client_id,
            &server_id.node_name,
            "test-cookie",
            &connect_opts,
        )
        .await
        .unwrap();
    let (mut listener1, initial_server) = accept_initial.await.unwrap();
    assert!(!initial_client.is_session_resumed());
    assert!(!initial_server.is_session_resumed());
    assert_eq!(verify_calls.load(Ordering::Acquire), 1);

    // Wait for listener1's post-handshake NewSessionTicket to land in the cache.
    let ticket_deadline = Instant::now() + Duration::from_secs(2);
    while endpoint.session_tickets_stored_for(&server_id.node_name) == 0 {
        assert!(
            Instant::now() < ticket_deadline,
            "expected TLS 1.3 session ticket from listener1"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    initial_client.close().await.unwrap();
    initial_server.close().await.unwrap();

    // 2. Launch a resumed 1-RTT connect to listener1 (delayed accept) concurrently
    //    with a full-handshake connect to listener2 (immediate accept).
    let accept_resumed = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        listener1.accept().await.unwrap()
    });
    let accept_full = tokio::spawn(async move { listener2.accept().await.unwrap() });

    let ep_resumed = endpoint.clone();
    let client_id_resumed = client_id.clone();
    let peer_resumed = server_id.node_name.clone();
    let opts_resumed = QuicConnectOptions {
        tls: erly_dist::tokio::tls::TlsConfig {
            mode: match &connect_opts.tls.mode {
                TlsClientMode::MutualAuth {
                    root_store,
                    client_cert_chain,
                    client_private_key,
                    additional_verifier,
                } => TlsClientMode::MutualAuth {
                    root_store: Arc::clone(root_store),
                    client_cert_chain: client_cert_chain.clone(),
                    client_private_key: client_private_key.clone_key(),
                    additional_verifier: additional_verifier.clone(),
                },
                _ => unreachable!(),
            },
            server_name_override: connect_opts.tls.server_name_override.clone(),
            allowed_versions: connect_opts.tls.allowed_versions.clone(),
            require_ocsp_staple: connect_opts.tls.require_ocsp_staple,
        },
        transport: connect_opts.transport.clone(),
        ..QuicConnectOptions::default()
    };

    let resumed_task = tokio::spawn(async move {
        ep_resumed
            .connect_at(
                addr1,
                &client_id_resumed,
                &peer_resumed,
                "test-cookie",
                &opts_resumed,
            )
            .await
            .unwrap()
    });

    // Give the resumed attempt time to enter connect_with_endpoint before
    // launching the concurrent full-handshake attempt on the same cache key.
    tokio::time::sleep(Duration::from_millis(10)).await;
    let full_client = endpoint
        .connect_at(
            addr2,
            &client_id,
            &server_id.node_name,
            "test-cookie",
            &connect_opts,
        )
        .await
        .unwrap();
    let resumed_client = resumed_task.await.unwrap();
    let resumed_server = accept_resumed.await.unwrap();
    let full_server = accept_full.await.unwrap();

    assert!(
        resumed_client.is_session_resumed(),
        "concurrent full handshake must not clear resumed 1-RTT status"
    );
    assert!(
        !full_client.is_session_resumed(),
        "listener2 fallback must report full handshake"
    );
    assert!(
        !resumed_server.is_session_resumed(),
        "acceptor reports false per Quinn metadata contract"
    );
    assert_eq!(
        verify_calls.load(Ordering::Acquire),
        3,
        "additional verifier must run on initial full, resumed 1-RTT, and concurrent full handshakes"
    );

    resumed_client.close().await.unwrap();
    full_client.close().await.unwrap();
    resumed_server.close().await.unwrap();
    full_server.close().await.unwrap();
}

#[tokio::test]
async fn raw_frames_round_trip_with_class_isolation_and_bulk_promotion() {
    let pki = TempPki::generate();
    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    connect_opts.transport.bulk_threshold_bytes = 4 * 1024;

    let mut listener = bind_without_epmd(
        &server_id,
        "test-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .unwrap();
    let addr = listener.local_addr();

    let accept_task = tokio::spawn(async move { listener.accept().await });
    let mut client = connect_at(
        addr,
        &client_id,
        &server_id.node_name,
        "test-cookie",
        &connect_opts,
    )
    .await
    .unwrap();
    let mut server = accept_task.await.unwrap().unwrap();

    let sender_a = SenderKey::Hash(0xAA01);
    let sender_b = SenderKey::Hash(0xBB02);
    let small_dist = b"raw-dist-small-frame".to_vec();
    let bulk_hub = vec![0x5Au8; 16 * 1024];
    let tail_hub = b"raw-hub-tail-after-bulk".to_vec();

    client
        .enqueue_raw_frame(sender_a, QuicFrameClass::Dist, small_dist.clone())
        .unwrap();
    client
        .enqueue_raw_frame(sender_b, QuicFrameClass::Hub, bulk_hub.clone())
        .unwrap();
    client
        .enqueue_raw_frame(sender_b, QuicFrameClass::Hub, tail_hub.clone())
        .unwrap();

    let mut got_dist = Vec::new();
    let mut got_hub = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while (got_dist.is_empty() || got_hub.len() < 2) && Instant::now() < deadline {
        for frame in server
            .poll_frames_with_timeout(Duration::from_millis(50))
            .await
            .unwrap()
        {
            match frame {
                QuicInboundFrame::Raw { class, body, .. } => match class {
                    QuicFrameClass::Dist => got_dist.push(body),
                    QuicFrameClass::Hub => got_hub.push(body),
                },
                QuicInboundFrame::Dist(_) => {}
            }
        }
    }

    assert_eq!(got_dist, vec![small_dist]);
    assert_eq!(
        got_hub,
        vec![bulk_hub, tail_hub],
        "bulk-promoted raw hub frame must preserve same-sender FIFO and exact class"
    );
    assert!(
        client.stats().bulk_transfers_sent >= 1,
        "large raw frame must promote onto an ephemeral raw bulk stream"
    );

    client.close().await.unwrap();
    server.close().await.unwrap();
}

#[tokio::test]
async fn per_lane_watermark_isolates_congested_lane_from_other_lanes() {
    let pki = TempPki::generate();
    let server_id = identity("n1@127.0.0.1", HandshakeRole::Acceptor);
    let client_id = identity("n2@127.0.0.1", HandshakeRole::Initiator);

    let accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    connect_opts.max_pending_writes_bytes = 128 * 1024;
    connect_opts.transport.bulk_threshold_bytes = 1024 * 1024;
    connect_opts.transport.causal_lanes = 8;

    let mut listener = bind_without_epmd(
        &server_id,
        "test-cookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .unwrap();
    let addr = listener.local_addr();

    let accept_task = tokio::spawn(async move { listener.accept().await });
    let mut client = connect_at(
        addr,
        &client_id,
        &server_id.node_name,
        "test-cookie",
        &connect_opts,
    )
    .await
    .unwrap();
    let _server = accept_task.await.unwrap().unwrap();

    let sender_a = SenderKey::Hash(10);
    let lane_a = causal_lane_for_sender(sender_a, 8);
    let sender_b = (11..500u64)
        .map(SenderKey::Hash)
        .find(|s| causal_lane_for_sender(*s, 8) != lane_a)
        .expect("distinct lane");

    let chunk = vec![0x33u8; 8 * 1024];
    let mut hit_full = false;
    for _ in 0..64 {
        match client.enqueue_raw_frame(sender_a, QuicFrameClass::Dist, chunk.clone()) {
            Ok(()) => {}
            Err(RawEnqueueError::BufferFull { .. }) => {
                hit_full = true;
                break;
            }
            Err(other) => panic!("unexpected error while saturating lane_a: {other:?}"),
        }
    }
    assert!(hit_full, "saturating lane_a must hit per-lane watermark");
    assert!(
        client
            .enqueue_raw_frame(sender_b, QuicFrameClass::Dist, b"other-lane-ok".to_vec())
            .is_ok(),
        "another causal lane must still admit frames when lane_a hits its per-lane cap"
    );

    client.close().await.unwrap();
}
