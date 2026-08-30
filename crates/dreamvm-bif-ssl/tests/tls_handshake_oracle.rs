//! TLS handshake differential oracle test for `dreamvm-bif-ssl`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/tls_handshake_oracle.toml`, iterates each entry, and
//! drives DREAM's TLS path to assert that handshake outcomes match OTP's
//! observable behaviour (ADR 0008).
//!
//! # Observable under test
//!
//! The wire format is NOT the observable (rustls proves TLS interop separately).
//! The observable is the Erlang-visible result of a TLS handshake:
//!   - success vs failure (`{ok, Socket}` vs `{error, Reason}`)
//!   - negotiated TLS version (`{protocol, Atom}` from `connection_information/1`)
//!   - negotiated cipher family (cipher atom in `selected_cipher_suite` map)
//!   - peer certificate presence (DER binary vs `undefined`)
//!   - handshake failure reason (error tag atom / tuple tag)
//!
//! # Why integration tests, not BIF dispatch tests
//!
//! The existing `oracle.rs` covers the deterministic handshake-free surface
//! (error shapes for bad argument types) via `BifTable::dispatch`.  Handshake
//! outcomes require a real network round-trip; both sides are DREAM's TLS path
//! (rustls server + rustls client via the ssl:connect BIF inner), so the test
//! is hermetic and offline.
//!
//! # Design
//!
//! Each oracle entry names a `server_config` variant (which controls the
//! server-side rustls ServerConfig) and a `connect_opts` variant (which
//! controls the ssl:connect/3 options term passed to DREAM).  The runner
//! spins up the server in a background task on the shared runtime, enters the
//! runtime (so `trap_io` takes the off-slot synchronous path), calls
//! `BifTable::dispatch("ssl", "connect", 3, args)`, and asserts the result.
//!
//! # Regenerating OTP reference values
//!
//! See the comment at the top of `tests/oracles/tls_handshake_oracle.toml`.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::io::{BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::OnceLock;

use dreamvm_bif_ssl::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use rcgen::{CertificateParams, KeyPair};
use rustls::ServerConfig;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

// ---------------------------------------------------------------------------
// Oracle file types
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct HandshakeOracleFile {
    provenance: Provenance,
    entries: Vec<HandshakeEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct Provenance {
    otp_version: String,
    #[allow(dead_code)]
    generated_at: String,
    #[allow(dead_code)]
    xtask_command: String,
}

#[derive(Debug, serde::Deserialize)]
struct HandshakeEntry {
    name: String,
    /// Server configuration variant (see `spawn_server`).
    server_config: String,
    /// Connect options variant (see `build_connect_opts`).
    connect_opts: String,
    /// "ok" or "error".
    expected_outcome: String,
    /// Hostname to connect to (default "127.0.0.1"). Use "localhost" when the
    /// server cert has a DNS SAN for "localhost" and verify_peer is active.
    #[serde(default = "default_connect_host")]
    connect_host: String,
    /// Expected `{protocol, Atom}` value (e.g. "tlsv1.3"). None = not checked.
    #[serde(default)]
    expected_protocol: Option<String>,
    /// Expected cipher family substring (e.g. "aes_gcm"). None = not checked.
    #[serde(default)]
    expected_cipher_family: Option<String>,
    /// Expected error tag atom (e.g. "tls_alert"). None = not checked.
    #[serde(default)]
    expected_error_tag: Option<String>,
    /// Expected inner alert description atom for a `{tls_alert, {Atom, Desc}}`
    /// reason (e.g. "no_application_protocol"). Only set where the alert atom
    /// is deterministic across TLS stacks (peer-sent alerts and the wrong-CA
    /// case); cert-validation faults are classified library-specifically and
    /// only the `{tls_alert, {atom(), string()}}` *shape* is asserted.
    /// None = atom not checked (shape still checked when `expected_error_tag`
    /// is `tls_alert`).
    #[serde(default)]
    expected_alert_atom: Option<String>,
    /// Expected peercert presence: "present" or "absent". None = not checked.
    #[serde(default)]
    expected_peercert: Option<String>,
    /// Expected ALPN protocol string (e.g. "h2"). None = not checked.
    #[serde(default)]
    expected_alpn: Option<String>,
}

fn default_connect_host() -> String {
    "127.0.0.1".to_string()
}

// ---------------------------------------------------------------------------
// Shared tokio runtime
// ---------------------------------------------------------------------------

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        // Install the ring crypto provider once. Idempotent.
        let _ = rustls::crypto::ring::default_provider().install_default();
        tokio::runtime::Runtime::new().expect("test tokio runtime")
    })
}

// ---------------------------------------------------------------------------
// Term construction helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a: erly_symbols::Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn binary(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn int(n: i64) -> Term {
    Term::from(n)
}

fn nil() -> Term {
    Term::nil()
}

fn list(items: Vec<Term>) -> Term {
    items.into_iter().rev().fold(nil(), |t, h| Term::cons(h, t))
}

/// Execute a BIF call through `BifTable::dispatch` and resolve the result Term.
///
/// When `owning_pid_attribution()` is `None` (off-slot: true in all test
/// contexts), `trap_io` takes the synchronous `block_on` path and returns
/// `NativeOutcome::Return` rather than `NativeOutcome::Trap`. We panic on `Trap` to
/// catch any regression that breaks the off-slot path.
fn dispatch(table: &BifTable, module: &str, function: &str, args: &[Term]) -> Term {
    let arity = args.len() as u32;
    let bif_ref = table
        .lookup(module, function, arity)
        .unwrap_or_else(|| panic!("{module}:{function}/{arity} must be in BifTable"));
    let br = table
        .dispatch(bif_ref, args)
        .unwrap_or_else(|e| panic!("{module}:{function}/{arity} raised exception: {e:?}"));
    match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => unreachable!("Except is surfaced via the outer Err, not Ok"),
        NativeOutcome::Trap(_) => panic!(
            "{module}:{function}/{arity} returned Trap in off-slot test -- \
             owning_pid_attribution() must be None here"
        ),
        NativeOutcome::Yielding(_) => {
            unreachable!("SSL BIFs do not yield CPU continuations")
        }
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("SSL BIFs do not await; AwaitMailbox is impossible")
        }
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("SSL BIFs are not HO BIFs; ApplyFunCall is impossible")
        }
    }
}

fn is_ok_tuple(t: &Term) -> bool {
    match t.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")
        }
        _ => false,
    }
}

fn extract_inner(t: &Term) -> &Term {
    match t.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => &elems[1],
        _ => panic!("expected 2-tuple, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// PEM temp-file helpers
// ---------------------------------------------------------------------------

struct TempPem(tempfile::NamedTempFile);

impl TempPem {
    fn path(&self) -> &std::path::Path {
        self.0.path()
    }
}

impl std::ops::Deref for TempPem {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.path().to_str().expect("temporary PEM path is UTF-8")
    }
}

fn write_temp_pem(prefix: &str, pem: &[u8]) -> TempPem {
    let filename_prefix = format!("dreamvm-ssl-oracle-{prefix}-{}-", std::process::id());
    let mut file = tempfile::Builder::new()
        .prefix(&filename_prefix)
        .suffix(".pem")
        .tempfile()
        .expect("create temp pem file");
    file.write_all(pem).expect("write pem");
    TempPem(file)
}

#[test]
fn temp_pem_is_removed_when_its_owner_drops() {
    let path = {
        let pem = write_temp_pem("cleanup-proof", b"test pem contents");
        let path = pem.path().to_owned();
        assert_eq!(
            std::fs::read(&path).expect("read temp PEM"),
            b"test pem contents"
        );
        path
    };

    assert!(!path.exists(), "dropping TempPem must remove its file");
}

// ---------------------------------------------------------------------------
// Cert generation helpers
// ---------------------------------------------------------------------------

/// Generate a self-signed ECDSA cert + PKCS#8 key valid for "localhost".
fn gen_self_signed() -> (Vec<u8>, Vec<u8>) {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
        .expect("rcgen self-signed");
    (
        cert.cert.pem().into_bytes(),
        cert.key_pair.serialize_pem().into_bytes(),
    )
}

/// Generate a CA cert + server cert signed by that CA.
/// Returns `(ca_cert_pem, server_cert_pem, server_key_pem)`.
fn gen_ca_signed() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let ca_kp = KeyPair::generate().expect("CA KeyPair");
    let mut ca_params = CertificateParams::new(vec!["test-ca".to_string()]).expect("CA params");
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_kp).expect("CA self-sign");

    let server_kp = KeyPair::generate().expect("server KeyPair");
    let server_params =
        CertificateParams::new(vec!["localhost".to_string()]).expect("server params");
    let server_cert = server_params
        .signed_by(&server_kp, &ca_cert, &ca_kp)
        .expect("server signed by CA");

    (
        ca_cert.pem().into_bytes(),
        server_cert.pem().into_bytes(),
        server_kp.serialize_pem().into_bytes(),
    )
}

// ---------------------------------------------------------------------------
// Server infrastructure
// ---------------------------------------------------------------------------

fn server_config_from_pems(cert_pem: &[u8], key_pem: &[u8]) -> ServerConfig {
    let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
        rustls_pemfile::certs(&mut BufReader::new(cert_pem))
            .filter_map(|r| r.ok())
            .collect();
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem))
        .ok()
        .flatten()
        .expect("server private key");
    ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("server TLS config")
}

fn server_config_tls13_only(cert_pem: &[u8], key_pem: &[u8]) -> ServerConfig {
    static TLS13_ONLY: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS13];
    let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
        rustls_pemfile::certs(&mut BufReader::new(cert_pem))
            .filter_map(|r| r.ok())
            .collect();
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem))
        .ok()
        .flatten()
        .expect("server private key");
    rustls::ServerConfig::builder_with_protocol_versions(TLS13_ONLY)
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("TLS-1.3-only server config")
}

fn server_config_alpn_h2(cert_pem: &[u8], key_pem: &[u8]) -> ServerConfig {
    let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
        rustls_pemfile::certs(&mut BufReader::new(cert_pem))
            .filter_map(|r| r.ok())
            .collect();
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem))
        .ok()
        .flatten()
        .expect("server private key");
    let mut cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("ALPN h2 server config");
    cfg.alpn_protocols = vec![b"h2".to_vec()];
    cfg
}

struct ServerHandle {
    port: u16,
    /// CA cert PEM bytes (only set for `ca_signed` config).
    ca_cert_pem: Option<Vec<u8>>,
}

/// Spin up a TLS server for the named variant and return its port.
///
/// Accepts exactly one connection in a background task; handshake errors are
/// silently dropped (expected for the version-mismatch and untrusted-CA
/// scenarios).
fn spawn_server(server_cfg_name: &str) -> ServerHandle {
    let (cert_pem, key_pem, ca_pem): (Vec<u8>, Vec<u8>, Option<Vec<u8>>) = match server_cfg_name {
        "self_signed" | "tls13_only" | "tls12_allowed" | "alpn_h2" => {
            let (c, k) = gen_self_signed();
            (c, k, None)
        }
        "ca_signed" => {
            let (ca, c, k) = gen_ca_signed();
            (c, k, Some(ca))
        }
        other => panic!("unknown server_config: {other:?}"),
    };

    let server_config: ServerConfig = match server_cfg_name {
        "self_signed" | "ca_signed" | "tls12_allowed" => {
            server_config_from_pems(&cert_pem, &key_pem)
        }
        "tls13_only" => server_config_tls13_only(&cert_pem, &key_pem),
        "alpn_h2" => server_config_alpn_h2(&cert_pem, &key_pem),
        other => panic!("unknown server_config: {other:?}"),
    };

    let acceptor = TlsAcceptor::from(Arc::new(server_config));

    let std_listener =
        std::net::TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .expect("bind ephemeral");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let port = std_listener.local_addr().expect("local_addr").port();

    rt().spawn(async move {
        let listener = TcpListener::from_std(std_listener).expect("tokio listener");
        if let Ok((tcp, _)) = listener.accept().await {
            // Drop the result: handshake failures are expected for some scenarios.
            let _ = acceptor.accept(tcp).await;
        }
    });

    ServerHandle {
        port,
        ca_cert_pem: ca_pem,
    }
}

// ---------------------------------------------------------------------------
// Connect options builder
// ---------------------------------------------------------------------------

struct ConnectOptions {
    term: Term,
    _owned_pem: Option<TempPem>,
}

fn build_connect_opts(variant: &str, ca_cert_path: Option<&str>) -> ConnectOptions {
    let mut owned_pem = None;
    let term = match variant {
        "verify_none" => list(vec![Term::tuple(vec![
            atom_term("verify"),
            atom_term("verify_none"),
        ])]),

        "verify_peer_trusted_ca" => {
            let ca = ca_cert_path.expect("ca_cert_path required for verify_peer_trusted_ca");
            list(vec![
                Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
                Term::tuple(vec![atom_term("cacertfile"), binary(ca.as_bytes())]),
            ])
        }

        "verify_peer_wrong_ca" => {
            // A cert that did NOT sign the server cert.
            let (wrong_ca_pem, _) = gen_self_signed();
            let wrong_ca_path = write_temp_pem("wrong-ca", &wrong_ca_pem);
            let term = list(vec![
                Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
                Term::tuple(vec![
                    atom_term("cacertfile"),
                    binary(wrong_ca_path.as_bytes()),
                ]),
            ]);
            owned_pem = Some(wrong_ca_path);
            term
        }

        "verify_peer_no_ca" => list(vec![Term::tuple(vec![
            atom_term("verify"),
            atom_term("verify_peer"),
        ])]),

        "verify_none_tls13_only" => list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![
                atom_term("versions"),
                list(vec![atom_term("tlsv1.3")]),
            ]),
        ]),

        "verify_none_tls12_only" => list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![
                atom_term("versions"),
                list(vec![atom_term("tlsv1.2")]),
            ]),
        ]),

        "alpn_h2" => list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            // Client-side ALPN uses `alpn_advertised_protocols` (OTP
            // `ssl.erl:1409`); `alpn_preferred_protocols` is server-only and
            // OTP's `assert_client_only/2` rejects it on a client.
            Term::tuple(vec![
                atom_term("alpn_advertised_protocols"),
                list(vec![binary(b"h2")]),
            ]),
        ]),

        // Client advertises a protocol the server does not offer; the server
        // must abort the handshake with a no_application_protocol alert.
        // OTP: ssl:connect -> {error, {tls_alert, {no_application_protocol, _}}}.
        "alpn_mismatch" => list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![
                atom_term("alpn_advertised_protocols"),
                list(vec![binary(b"spdy/3")]),
            ]),
        ]),

        other => panic!("unknown connect_opts variant: {other:?}"),
    };
    ConnectOptions {
        term,
        _owned_pem: owned_pem,
    }
}

// ---------------------------------------------------------------------------
// Assertion helpers
// ---------------------------------------------------------------------------

fn atom_str(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("expected atom, got {other:?}"),
    }
}

/// True if `t` is a proper list of small integers (an Erlang `string()` /
/// charlist), including the empty list. OTP's tls_alert description is a
/// `unicode:chardata()` observed as a charlist, never a binary.
fn is_charlist(t: &Term) -> bool {
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return true,
            ReprView::Cons(h, tail) => {
                if !matches!(h.view(), ReprView::Int(n) if (0..=0x10FFFF).contains(&n)) {
                    return false;
                }
                cur = tail.clone();
            }
            _ => return false,
        }
    }
}

fn find_proplist_value(proplist: &Term, key_name: &str) -> Option<Term> {
    let mut cur = proplist;
    loop {
        match cur.view() {
            ReprView::Nil => return None,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(pair) = cell_h.view()
                    && pair.len() == 2
                    && let ReprView::Atom(k) = pair[0].view()
                    && k.atom().as_str() == key_name
                {
                    return Some(pair[1].clone());
                }
                cur = cell_t;
            }
            _ => return None,
        }
    }
}

fn map_get<'a>(map: &'a Term, key: &str) -> Option<&'a Term> {
    match map.view() {
        ReprView::Map(pairs) => pairs.iter().find_map(|(k, v)| {
            if let ReprView::Atom(a) = k.view()
                && a.atom().as_str() == key
            {
                Some(v)
            } else {
                None
            }
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Oracle runner
// ---------------------------------------------------------------------------

fn load_oracle() -> HandshakeOracleFile {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/tls_handshake_oracle.toml"
    );
    let bytes = std::fs::read_to_string(path).expect("read tls_handshake_oracle.toml");
    toml::from_str(&bytes).expect("parse tls_handshake_oracle.toml")
}

/// Every TLS handshake scenario in `tls_handshake_oracle.toml` matches OTP.
///
/// Each entry spins up a local in-process rustls server, calls DREAM's
/// `ssl:connect/3` via `BifTable::dispatch`, and asserts the outcome against
/// OTP-verified expected values. See ADR 0008.
#[test]
fn tls_handshake_oracle_passes() {
    let oracle = load_oracle();
    let table = BifTable::new();
    // Enter the tokio runtime so `trap_io` takes the synchronous block_on path
    // (off-slot: owning_pid_attribution() returns None in tests).
    let _rt_guard = rt().enter();

    let mut count = 0usize;

    for entry in &oracle.entries {
        count += 1;

        let server = spawn_server(&entry.server_config);

        // Resolve CA cert path for the verify_peer_trusted_ca scenario.
        let ca_path_storage: Option<TempPem> = if entry.connect_opts == "verify_peer_trusted_ca" {
            let ca_pem = server
                .ca_cert_pem
                .as_deref()
                .expect("ca_signed server must provide CA cert pem");
            Some(write_temp_pem("trusted-ca", ca_pem))
        } else {
            None
        };
        let ca_cert_path: Option<&str> = ca_path_storage.as_deref();

        let opts = build_connect_opts(&entry.connect_opts, ca_cert_path);
        let args = &[
            binary(entry.connect_host.as_bytes()),
            int(server.port as i64),
            opts.term.clone(),
        ];
        let result = dispatch(&table, "ssl", "connect", args);

        match entry.expected_outcome.as_str() {
            "ok" => {
                assert!(
                    is_ok_tuple(&result),
                    "entry {:?}: expected {{ok, _}}, got: {result:?}",
                    entry.name
                );

                let socket = extract_inner(&result).clone();

                // --- negotiated protocol ---
                if let Some(ref expected_proto) = entry.expected_protocol {
                    let ci = dispatch(
                        &table,
                        "ssl",
                        "connection_information",
                        std::slice::from_ref(&socket),
                    );
                    assert!(
                        is_ok_tuple(&ci),
                        "entry {:?}: connection_information/1 must return {{ok, _}}: {ci:?}",
                        entry.name
                    );
                    let proplist = extract_inner(&ci);
                    let proto_term = find_proplist_value(proplist, "protocol")
                        .unwrap_or_else(|| panic!(
                            "entry {:?}: protocol key missing from connection_information proplist",
                            entry.name
                        ));
                    let proto = atom_str(&proto_term);
                    assert_eq!(
                        proto, *expected_proto,
                        "entry {:?}: negotiated TLS version mismatch (got {proto:?}, want {expected_proto:?})",
                        entry.name
                    );
                }

                // --- cipher family ---
                if let Some(ref expected_family) = entry.expected_cipher_family {
                    let ci = dispatch(
                        &table,
                        "ssl",
                        "connection_information",
                        std::slice::from_ref(&socket),
                    );
                    let proplist = extract_inner(&ci);
                    let cs_map = find_proplist_value(proplist, "selected_cipher_suite")
                        .unwrap_or_else(|| panic!(
                            "entry {:?}: selected_cipher_suite missing from connection_information",
                            entry.name
                        ));
                    let cipher = atom_str(map_get(&cs_map, "cipher").unwrap_or_else(|| {
                        panic!(
                            "entry {:?}: cipher key missing from cipher suite map: {cs_map:?}",
                            entry.name
                        )
                    }));
                    // expected_cipher_family is a substring: "aes_gcm" matches
                    // "aes_128_gcm" and "aes_256_gcm".
                    let family_match = match expected_family.as_str() {
                        "aes_gcm" => cipher.contains("aes") && cipher.contains("gcm"),
                        other => cipher.contains(other),
                    };
                    assert!(
                        family_match,
                        "entry {:?}: cipher {cipher:?} does not belong to family {expected_family:?}",
                        entry.name
                    );
                }

                // --- peercert ---
                if let Some(ref expected_peercert) = entry.expected_peercert {
                    let pc = dispatch(&table, "ssl", "peercert", std::slice::from_ref(&socket));
                    match expected_peercert.as_str() {
                        "present" => {
                            assert!(
                                is_ok_tuple(&pc),
                                "entry {:?}: expected peercert present, got {pc:?}",
                                entry.name
                            );
                            match extract_inner(&pc).view() {
                                ReprView::Binary(b) => assert!(
                                    !b.is_empty(),
                                    "entry {:?}: peercert binary must be non-empty",
                                    entry.name
                                ),
                                other => panic!(
                                    "entry {:?}: peercert inner must be Binary, got {other:?}",
                                    entry.name
                                ),
                            }
                        }
                        "absent" => {
                            assert!(
                                !is_ok_tuple(&pc),
                                "entry {:?}: expected peercert absent, got {pc:?}",
                                entry.name
                            );
                        }
                        other => panic!("unknown expected_peercert value: {other:?}"),
                    }
                }

                // --- ALPN ---
                if let Some(ref expected_alpn) = entry.expected_alpn {
                    let np = dispatch(
                        &table,
                        "ssl",
                        "negotiated_protocol",
                        std::slice::from_ref(&socket),
                    );
                    assert!(
                        is_ok_tuple(&np),
                        "entry {:?}: expected negotiated_protocol {{ok, _}}, got {np:?}",
                        entry.name
                    );
                    match extract_inner(&np).view() {
                        ReprView::Binary(b) => {
                            let got = std::str::from_utf8(b).unwrap_or("<non-utf8>");
                            assert_eq!(
                                got,
                                expected_alpn.as_str(),
                                "entry {:?}: ALPN mismatch",
                                entry.name
                            );
                        }
                        other => panic!(
                            "entry {:?}: expected binary ALPN, got {other:?}",
                            entry.name
                        ),
                    }
                }
            }

            "error" => {
                assert!(
                    !is_ok_tuple(&result),
                    "entry {:?}: expected error, got {{ok, _}}: {result:?}",
                    entry.name
                );

                // --- error tag ---
                if let Some(ref expected_tag) = entry.expected_error_tag {
                    match result.view() {
                        ReprView::Tuple(outer) if outer.len() == 2 => {
                            let reason = &outer[1];
                            let tag = match reason.view() {
                                // {error, {tls_alert, _}} and {error, {options, incompatible, _}}
                                // both lead with a tag atom; take the first element.
                                ReprView::Tuple(inner) if inner.len() == 2 || inner.len() == 3 => {
                                    atom_str(&inner[0])
                                }
                                // {error, atom}
                                ReprView::Atom(_) => atom_str(reason),
                                other => panic!(
                                    "entry {:?}: unexpected error reason shape {other:?}",
                                    entry.name
                                ),
                            };
                            assert_eq!(
                                tag, *expected_tag,
                                "entry {:?}: error tag mismatch (got {tag:?}, want {expected_tag:?})",
                                entry.name
                            );

                            // For a tls_alert reason, OTP's inner shape is
                            // `{DescriptionAtom, DescriptionString::charlist}`
                            // (NOT a binary). Assert that shape, and the exact
                            // atom where deterministic.
                            // OTP: lib/ssl/src/ssl_alert.erl:58,70.
                            if tag == "tls_alert" {
                                let inner = match reason.view() {
                                    ReprView::Tuple(i) if i.len() == 2 => i,
                                    other => panic!(
                                        "entry {:?}: tls_alert reason must be {{tls_alert, Inner}}, got {other:?}",
                                        entry.name
                                    ),
                                };
                                let inner_reason = &inner[1];
                                match inner_reason.view() {
                                    ReprView::Tuple(pair) if pair.len() == 2 => {
                                        let alert_atom = atom_str(&pair[0]);
                                        assert!(
                                            is_charlist(&pair[1]),
                                            "entry {:?}: tls_alert description must be a charlist (string), got {:?}",
                                            entry.name,
                                            pair[1]
                                        );
                                        if let Some(ref want_atom) = entry.expected_alert_atom {
                                            assert_eq!(
                                                alert_atom, *want_atom,
                                                "entry {:?}: alert atom mismatch (got {alert_atom:?}, want {want_atom:?})",
                                                entry.name
                                            );
                                        }
                                    }
                                    other => panic!(
                                        "entry {:?}: tls_alert inner reason must be {{Atom, String}}, got {other:?}",
                                        entry.name
                                    ),
                                }
                            }

                            // `{options, incompatible, Details}` -- the OTP
                            // config-validation error raised BEFORE connecting
                            // (e.g. verify_peer with no CA roots). The shape is a
                            // 3-tuple `{options, incompatible, [{K, V}, ...]}`.
                            // OTP: lib/ssl/src/ssl_config.erl `option_incompatible/2`.
                            if tag == "options" {
                                let inner = match reason.view() {
                                    ReprView::Tuple(i) if i.len() == 3 => i,
                                    other => panic!(
                                        "entry {:?}: options error must be {{options, incompatible, _}}, got {other:?}",
                                        entry.name
                                    ),
                                };
                                assert_eq!(
                                    atom_str(&inner[1]),
                                    "incompatible",
                                    "entry {:?}: options error sub-tag must be `incompatible`",
                                    entry.name
                                );
                                assert!(
                                    matches!(inner[2].view(), ReprView::Cons(_, _)),
                                    "entry {:?}: options incompatible details must be a non-empty list, got {:?}",
                                    entry.name,
                                    inner[2]
                                );
                            }
                        }
                        other => panic!(
                            "entry {:?}: expected {{error, _}} 2-tuple, got {other:?}",
                            entry.name
                        ),
                    }
                }
            }

            other => panic!("unknown expected_outcome: {other:?}"),
        }

        eprintln!(
            "tls_handshake_oracle: [PASS] {:?}  server={} opts={}",
            entry.name, entry.server_config, entry.connect_opts
        );
    }

    eprintln!(
        "tls_handshake_oracle_passes: {count} scenarios verified against OTP {}",
        oracle.provenance.otp_version
    );
}
