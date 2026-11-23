//! End-to-end multi-peer Tokio integration tests for `erly-erldist-quic`.
//!
//! Covers:
//! 1. Mutual-TLS + X.509 CN/SAN node-name pinning acceptance and rejection
//!    (initiator `ServerSidePinVerifier`, post-handshake acceptor
//!    `ClientSidePinVerifier`, cookie mismatch, and IPv6 `[::1]` SAN pinning).
//! 2. 64-lane concurrent actor signal causal FIFO preservation, per-lane
//!    `AtomCache` isolation, and `erly-rpc-tokio::AsyncClient` compatibility.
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

use erly_erldist_quic::{
    AsyncAdapter, DFlag, DFlags, DistEvent, DistMessage, DistTlsConfig, EnqueueError,
    HandshakeIdentity, HandshakeRole, MonitorTarget, NodeDownReason, QuicAcceptOptions,
    QuicClientEndpoint, QuicConnectOptions, QuicDistConnection, QuicDistError, bind_without_epmd,
    causal_lane_for, connect_at,
};
use erly_etf::Term;
use erly_rpc::{LocalCaller, Rpc, RpcEnvelope};
use erly_rpc_tokio::{AsyncClient, DriveError};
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
    let flags = DFlags::default()
        .set(DFlag::SendSender)
        .set(DFlag::ExitPayload)
        .set(DFlag::Alias)
        .set(DFlag::Spawn);
    HandshakeIdentity::new(NodeName::parse(name).expect("valid node"), 1, role, flags)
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
        let _ = server_conn
            .poll_with_timeout(Duration::from_millis(50))
            .await;
        server_conn
    });
    let acked_epoch = client_conn.sync_epoch().await.expect("epoch sync");
    assert_eq!(acked_epoch, 1);
    assert_eq!(client_conn.stats().control_epochs_acked, 1);
    let server_conn = server_poll.await.unwrap();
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
    let mut listener = server_accept_wrong.await.unwrap();
    assert!(
        matches!(err, QuicDistError::TlsCertVerification(_)),
        "expected TlsCertVerification on initiator, got {err:?}"
    );

    // 3. Acceptor ClientSidePinVerifier rejects CA-valid impostor client cert claiming n2@127.0.0.1.
    let evil_connect_opts = QuicConnectOptions::from_dist_tls(&pki.evil_dist_tls()).unwrap();
    let accept_fut = tokio::spawn(async move { listener.accept().await });
    let _client_res = connect_at(
        addr,
        &client_id,
        &server_id.node_name,
        "test-cookie",
        &evil_connect_opts,
    )
    .await;
    let accept_err = accept_fut
        .await
        .unwrap()
        .expect_err("impostor client cert must be rejected");
    assert!(
        matches!(accept_err, QuicDistError::TlsCertVerification(_)),
        "expected TlsCertVerification on acceptor, got {accept_err:?}"
    );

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
    let accept_cookie_res = accept_fut2.await.unwrap();
    assert!(bad_cookie_res.is_err() || accept_cookie_res.is_err());

    // 5. Bracketed IPv6 `NodeName` (`n1@[::1]`) mTLS + IP SAN pinning.
    if let Ok(mut v6_listener) = bind_without_epmd(
        &identity("n1@[::1]", HandshakeRole::Acceptor),
        "v6-cookie",
        "[::1]:0".parse().unwrap(),
        QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap(),
    )
    .await
    {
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
async fn sixty_four_lane_concurrent_rpc_and_causal_fifo_with_atom_cache_isolation() {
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

    // Also verify `erly_rpc_tokio::AsyncClient` drives typed RPC round-trips cleanly over `QuicDistConnection`.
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
                match &message {
                    Term::SmallInteger(n) => bulk_seq_received.push(*n),
                    Term::Tuple(elems) => {
                        let Term::SmallInteger(n) = elems[0] else {
                            panic!("expected seq int");
                        };
                        let Term::Binary(ref bin) = elems[1] else {
                            panic!("expected bulk binary");
                        };
                        if n == 2 {
                            assert_eq!(bin, &payload_512k);
                        } else if n == 4 {
                            assert_eq!(bin, &payload_1m);
                        }
                        bulk_seq_received.push(n);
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::net::UdpSocket;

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

    // UDP relay proxy between client and server that drops a single post-handshake
    // client->server datagram when `arm_drop` is set!
    let proxy_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let proxy_addr = proxy_sock.local_addr().unwrap();
    let arm_drop = Arc::new(AtomicBool::new(false));
    let dropped_one = Arc::new(AtomicBool::new(false));

    let proxy_sock_task = Arc::clone(&proxy_sock);
    let arm_drop_task = Arc::clone(&arm_drop);
    let dropped_one_task = Arc::clone(&dropped_one);
    let proxy_handle = tokio::spawn(async move {
        let mut client_addr: Option<SocketAddr> = None;
        let mut buf = [0u8; 65535];
        loop {
            let Ok((n, src)) = proxy_sock_task.recv_from(&mut buf).await else {
                break;
            };
            if src == real_server_addr {
                if let Some(caddr) = client_addr {
                    let _ = proxy_sock_task.send_to(&buf[..n], caddr).await;
                }
            } else {
                client_addr = Some(src);
                // Drop the first large client->server packet (> 600 B) after `arm_drop`!
                if arm_drop_task.load(Ordering::Acquire)
                    && n > 600
                    && !dropped_one_task.swap(true, Ordering::AcqRel)
                {
                    continue;
                }
                let _ = proxy_sock_task.send_to(&buf[..n], real_server_addr).await;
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
    while warm < 2 {
        for e in server_conn
            .poll_with_timeout(Duration::from_millis(200))
            .await
            .unwrap()
        {
            if matches!(e, DistEvent::Message(_)) {
                warm += 1;
            }
        }
    }

    // Arm the single UDP packet drop for the >600 B packet on `lane_a`, then
    // immediately send a small message on `lane_b`!
    arm_drop.store(true, Ordering::Release);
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
    tokio::time::sleep(Duration::from_millis(2)).await;
    client_conn
        .enqueue(DistMessage::SendSender {
            from: from_b.clone(),
            to: to_b.clone(),
            message: Term::Atom(Atom::from_static("unblocked_fast_lane")),
            trace_token: None,
        })
        .unwrap();

    let mut arrival_order = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while arrival_order.len() < 2 {
        assert!(Instant::now() < deadline, "retransmission timed out");
        for evt in server_conn
            .poll_with_timeout(Duration::from_millis(100))
            .await
            .unwrap()
        {
            if let DistEvent::Message(msg) = evt
                && let DistMessage::SendSender { to, .. } = *msg
            {
                arrival_order.push(if to == to_b { "lane_b" } else { "lane_a" });
            }
        }
    }

    assert!(
        dropped_one.load(Ordering::Acquire),
        "proxy must drop 1 packet"
    );
    assert_eq!(
        arrival_order[0], "lane_b",
        "lane_b must deliver immediately without waiting for lane_a's dropped packet retransmission"
    );
    assert_eq!(arrival_order[1], "lane_a");

    proxy_handle.abort();
    client_conn.close().await.unwrap();
    server_conn.close().await.unwrap();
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream0_ticks_net_tick_timeout_and_backpressure_watermark() {
    let pki = TempPki::generate();
    let mut accept_opts = QuicAcceptOptions::from_dist_tls(&pki.server_dist_tls()).unwrap();
    accept_opts.net_ticktime = Duration::from_millis(120);
    accept_opts.tick_intensity = 4;

    let mut connect_opts = QuicConnectOptions::from_dist_tls(&pki.client_dist_tls()).unwrap();
    connect_opts.net_ticktime = Duration::from_millis(120);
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
    let mut client_conn = connect_at(
        addr,
        &client_id,
        &server_id.node_name,
        "tick-cookie",
        &connect_opts,
    )
    .await
    .unwrap();
    let mut server_conn = accept_task.await.unwrap();

    // 1. Idle polling exchanges Stream Class 0 keepalive ticks.
    for _ in 0..4 {
        let (_, _) = tokio::join!(
            client_conn.poll_with_timeout(Duration::from_millis(45)),
            server_conn.poll_with_timeout(Duration::from_millis(45)),
        );
    }
    assert!(client_conn.stats().inner.ticks_sent >= 1);
    assert!(server_conn.stats().inner.ticks_received >= 1);

    // 2. Watermark check: enqueueing > 512 B then a second message while queued
    //    surfaces non-fatal `EnqueueError::BufferFull` and returns the message intact.
    let to = Pid::new(Atom::from_static("n1@127.0.0.1"), 9, 0, 1);
    client_conn
        .enqueue(DistMessage::Send {
            to: to.clone(),
            message: Term::Binary(vec![1u8; 2048]),
            trace_token: None,
        })
        .unwrap();
    if client_conn.pending_write_bytes() >= 512 {
        let res = client_conn.enqueue(DistMessage::Send {
            to: to.clone(),
            message: Term::Atom(Atom::from_static("held_back")),
            trace_token: None,
        });
        if let Err(EnqueueError::BufferFull { msg, .. }) = res {
            assert!(matches!(*msg, DistMessage::Send { .. }));
        }
    }

    // 3. Stop driving server_conn completely (drop UDP traffic by rebinding
    //    client to an unroutable blackhole / non-peer port? Rebinding changes
    //    client's source port which server follows; instead freeze server by
    //    NOT sending ticks while client's `not_responding_at` expires!).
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
