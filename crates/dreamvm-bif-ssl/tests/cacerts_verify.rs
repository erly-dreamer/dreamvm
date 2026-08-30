//! End-to-end: `ssl:connect` with `{verify, verify_peer}` +
//! `{cacerts, [#cert{}]}` (the `public_key:cacerts_get()` shape) builds a
//! working rustls verifier, and `{verify, verify_none}` accepts a self-signed
//! peer.
//!
//! ## What this proves
//!
//! The cacerts lane wires `public_key:cacerts_get/0 -> [#cert{}]` into
//! `ssl`'s `{cacerts, ...}` option. OTP accepts `{cacerts, [combined_cert()]}`
//! (`#cert{der=Der, otp=_}`) directly -- `ssl_config:init_cacerts/2` pulls the
//! `der` field. These tests pin DREAM's matching behaviour:
//!
//! 1. `verify_peer` + `{cacerts, [#cert{der=CaDer}]}` against a server whose
//!    leaf chains to that CA -> `{ok, _}` (the record's DER is read and a real
//!    `WebPkiServerVerifier` is built; the chain validates).
//! 2. `verify_peer` + `{cacerts, [#cert{der=WrongCaDer}]}` against the same
//!    server -> handshake failure (the verifier is genuine, not a bypass).
//! 3. `verify_none` against a self-signed server -> `{ok, _}`.
//!
//! ## Hermetic
//!
//! Certs are generated in-process with `rcgen`; the server is an in-process
//! `tokio-rustls` acceptor on an ephemeral loopback port. No external network,
//! no sleeps -- the server accepts exactly one connection then exits.
//!
//! OTP source: `lib/ssl/src/ssl.erl` (`client_option_cert/0`:
//! `{cacerts, [der_encoded()] | [combined_cert()]}`),
//! `lib/ssl/src/ssl_config.erl:init_cacerts/2`,
//! `lib/public_key/src/pubkey_os_cacerts.erl` (`#cert{}` shape).

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::io::BufReader;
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
// Shared runtime
// ---------------------------------------------------------------------------

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
}

/// Install the ring crypto provider exactly once (idempotent). The client
/// `ssl:connect` path and the server `ServerConfig::builder()` both require a
/// process-level default provider; install it before any rustls construction.
fn install_provider() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::atom(s.parse::<erly_symbols::Atom>().expect("valid atom"))
}
fn binary(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}
fn int(n: i64) -> Term {
    Term::from(n)
}
fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |t, h| Term::cons(h, t))
}

/// A `#cert{der=Der, otp=OtpCert}` record = `{cert, Der, OtpCert}`. The `otp`
/// field is irrelevant to the verifier (only `der` is read), so a placeholder
/// stands in -- matching the tolerance OTP's `ssl_config` shows (it pulls the
/// `der` field and ignores `otp` for trust-anchor purposes).
fn cert_record(der: &[u8]) -> Term {
    Term::tuple(vec![atom_term("cert"), binary(der), atom_term("undefined")])
}

fn dispatch(table: &BifTable, module: &str, function: &str, args: &[Term]) -> Term {
    let arity = args.len() as u32;
    let bif_ref = table
        .lookup(module, function, arity)
        .unwrap_or_else(|| panic!("{module}:{function}/{arity} must be in BifTable"));
    match table.dispatch(bif_ref, args) {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => panic!("{module}:{function}/{arity} must not trap off-slot"),
        Err(e) => panic!("{module}:{function}/{arity} raised: {e:?}"),
    }
}

fn is_ok_tuple(t: &Term) -> bool {
    matches!(t.view(), ReprView::Tuple(e) if e.len() == 2
        && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"))
}

fn is_error_tuple(t: &Term) -> bool {
    matches!(t.view(), ReprView::Tuple(e) if e.len() == 2
        && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"))
}

// ---------------------------------------------------------------------------
// Cert generation
// ---------------------------------------------------------------------------

/// Self-signed ECDSA cert + PKCS#8 key valid for "localhost".
fn gen_self_signed() -> (Vec<u8>, Vec<u8>) {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
        .expect("rcgen self-signed");
    (
        cert.cert.pem().into_bytes(),
        cert.key_pair.serialize_pem().into_bytes(),
    )
}

/// CA cert + server cert signed by that CA (server SAN = "localhost").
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

/// Pull the single DER out of a one-cert PEM.
fn pem_to_der(pem: &[u8]) -> Vec<u8> {
    rustls_pemfile::certs(&mut BufReader::new(pem))
        .filter_map(|r| r.ok())
        .map(|c| c.as_ref().to_vec())
        .next()
        .expect("one cert in pem")
}

fn server_config(cert_pem: &[u8], key_pem: &[u8]) -> ServerConfig {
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

/// Spawn a one-shot TLS server on an ephemeral loopback port; return its port.
fn spawn_server(cfg: ServerConfig) -> u16 {
    let acceptor = TlsAcceptor::from(Arc::new(cfg));
    let std_listener =
        std::net::TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .expect("bind ephemeral");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let port = std_listener.local_addr().expect("local_addr").port();

    rt().spawn(async move {
        let listener = TcpListener::from_std(std_listener).expect("tokio listener");
        if let Ok((tcp, _)) = listener.accept().await {
            // Drive the handshake to completion (or failure) then drop.
            if let Ok(stream) = acceptor.accept(tcp).await {
                drop(stream);
            }
        }
    });

    port
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `verify_peer` + `{cacerts, [#cert{der=CaDer}]}` against a server whose leaf
/// chains to that CA -> `{ok, _}`. Proves DREAM reads the `der` field out of a
/// `#cert{}` record (the `cacerts_get/0` shape) and builds a working verifier.
#[test]
fn verify_peer_with_cacerts_record_trusts_chained_cert() {
    install_provider();
    let (ca_pem, server_cert_pem, server_key_pem) = gen_ca_signed();
    let ca_der = pem_to_der(&ca_pem);

    let port = spawn_server(server_config(&server_cert_pem, &server_key_pem));

    let table = BifTable::new();
    let _rt_guard = rt().enter();

    let opts = list(vec![
        Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
        Term::tuple(vec![atom_term("cacerts"), list(vec![cert_record(&ca_der)])]),
    ]);
    // Connect to "localhost" -- the server leaf SAN is "localhost", required for
    // hostname verification under verify_peer.
    let args = &[binary(b"localhost"), int(port as i64), opts];
    let result = dispatch(&table, "ssl", "connect", args);

    assert!(
        is_ok_tuple(&result),
        "verify_peer with {{cacerts, [#cert{{}}]}} chaining to the server CA \
         must succeed, got: {result:?}"
    );
}

/// `verify_peer` + `{cacerts, [#cert{der=WrongCaDer}]}` against a server that
/// did NOT chain to that CA -> handshake failure. Proves the verifier built
/// from the record is genuine (a real trust check, not a bypass).
#[test]
fn verify_peer_with_wrong_cacerts_record_rejects() {
    install_provider();
    let (_ca_pem, server_cert_pem, server_key_pem) = gen_ca_signed();
    // A different self-signed CA the server cert does NOT chain to.
    let (wrong_ca_pem, _wrong_key) = gen_self_signed();
    let wrong_ca_der = pem_to_der(&wrong_ca_pem);

    let port = spawn_server(server_config(&server_cert_pem, &server_key_pem));

    let table = BifTable::new();
    let _rt_guard = rt().enter();

    let opts = list(vec![
        Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
        Term::tuple(vec![
            atom_term("cacerts"),
            list(vec![cert_record(&wrong_ca_der)]),
        ]),
    ]);
    let args = &[binary(b"localhost"), int(port as i64), opts];
    let result = dispatch(&table, "ssl", "connect", args);

    assert!(
        is_error_tuple(&result),
        "verify_peer with a {{cacerts, [#cert{{}}]}} that the server cert does \
         not chain to must fail, got: {result:?}"
    );
}

/// `verify_none` against a self-signed server -> `{ok, _}`. The baseline HTTPS
/// drop-in path (no trust check).
#[test]
fn verify_none_accepts_self_signed() {
    install_provider();
    let (cert_pem, key_pem) = gen_self_signed();
    let port = spawn_server(server_config(&cert_pem, &key_pem));

    let table = BifTable::new();
    let _rt_guard = rt().enter();

    let opts = list(vec![Term::tuple(vec![
        atom_term("verify"),
        atom_term("verify_none"),
    ])]);
    let args = &[binary(b"127.0.0.1"), int(port as i64), opts];
    let result = dispatch(&table, "ssl", "connect", args);

    assert!(
        is_ok_tuple(&result),
        "verify_none to a self-signed server must succeed, got: {result:?}"
    );
}
