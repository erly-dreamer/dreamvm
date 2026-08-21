//! Dynamic TLS `{sni_fun, F}` end-to-end: a real Scheduler runs the user's
//! `sni_fun` closure ON THE VM per ClientHello, and the fun-chosen certificate
//! is actually SERVED over a real TLS handshake to a real rustls client.
//!
//! This is the payoff of the native-callback-into-BEAM primitive + the Blocker A
//! relocation: `dreamvm_bif_ssl::tls_listener_accept_sni` drives a rustls
//! `LazyConfigAcceptor`, reads the ClientHello SNI, applies `F(SNIHostname)` on
//! the VM through the relocated `NativeCallbackHandle`, builds the per-SNI
//! `ServerConfig`, and completes the handshake. Nothing is stubbed:
//!   - the `sni_fun` closure is a REAL `.beam` fixture compiled by the
//!     `mise`-pinned OTP 29 `erlc`, evaluated on a REAL `Scheduler`;
//!   - the certificate selection is proven by a REAL rustls client reading the
//!     leaf certificate the server actually served.
//!
//! Differential vs OTP (`ssl_gen_statem:update_ssl_options_from_sni/2`):
//!   - SNI "sni-a.test" -> `F` returns per-SNI opts -> cert A is served;
//!   - SNI "other.test" -> `F` returns `undefined`  -> the listener default
//!     cert is served (the OTP `undefined` fallback).
//!
//! Skips when the pinned `erlc` is absent (matches the repo's erlc-gated tests).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_ssl::{SniFunState, TlsListenerCell, TlsListenerShared, tls_listener_accept_sni};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{NativeCallbackHandle, RunResult, Scheduler};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;

// ---------------------------------------------------------------------------
// erlc fixture harness (mirrors native_callback_into_beam.rs)
// ---------------------------------------------------------------------------

/// The `sni_fun` fixture: `make_sni_fun(CertA, KeyA)` returns a closure that
/// selects cert A's options for the SNI name "sni-a.test" and `undefined`
/// (default-cert fallback) for anything else. `CertA`/`KeyA` are captured as
/// the returned option paths.
const PROBE_SRC: &str = "\
-module(sni_probe).
-export([make_sni_fun/2]).
make_sni_fun(CertA, KeyA) ->
    fun(Name) ->
        case Name of
            \"sni-a.test\" -> [{certfile, CertA}, {keyfile, KeyA}];
            _ -> undefined
        end
    end.
";

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-sni-fun-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn scheduler_with_probe(dir: &Path, erlc: &Path) -> Scheduler {
    let erl = dir.join("sni_probe.erl");
    std::fs::write(&erl, PROBE_SRC).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for sni_probe");

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = std::fs::read(dir.join("sni_probe.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module));
    sched
}

fn atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid atom")
}

/// Build an Erlang `string()` (charlist) ETF term from a Rust `&str`.
fn etf_charlist(s: &str) -> EtfTerm {
    EtfTerm::List {
        elements: s.chars().map(|c| EtfTerm::SmallInteger(c as u8)).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

// ---------------------------------------------------------------------------
// Test certificates + client
// ---------------------------------------------------------------------------

/// A self-signed cert for `san`. Returns (cert PEM, key PEM, cert DER).
fn gen_cert(san: &str) -> (String, String, Vec<u8>) {
    let ck = rcgen::generate_simple_self_signed(vec![san.to_string()]).expect("rcgen cert");
    let cert_der = ck.cert.der().to_vec();
    (ck.cert.pem(), ck.key_pair.serialize_pem(), cert_der)
}

fn write_pem(dir: &Path, name: &str, pem: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, pem).expect("write pem");
    path.to_string_lossy().into_owned()
}

/// Build a rustls `ServerConfig` from a cert+key DER pair (no PEM files needed
/// for the listener's default / `undefined`-fallback config).
fn server_config_from_der(cert_der: &[u8], key_pkcs8_der: Vec<u8>) -> ServerConfig {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let certs = vec![CertificateDer::from(cert_der.to_vec())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pkcs8_der));
    ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("default server config")
}

/// A danger accept-all server-cert verifier that lets the test client complete
/// the handshake against a self-signed cert and then read the served leaf.
#[derive(Debug)]
struct AcceptAll {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for AcceptAll {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Connect a real rustls client to `port`, sending SNI `sni`, and return the
/// leaf certificate DER the server actually served.
async fn client_served_cert(port: u16, sni: &'static str) -> Vec<u8> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAll {
            provider: Arc::clone(&provider),
        }))
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(config));
    let server_name = ServerName::try_from(sni).expect("valid SNI");
    let tcp = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("client TCP connect");
    let tls = connector
        .connect(server_name, tcp)
        .await
        .expect("client TLS handshake");
    let (_io, conn) = tls.get_ref();
    conn.peer_certificates()
        .and_then(|c| c.first())
        .map(|c| c.to_vec())
        .expect("server must present a leaf certificate")
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// Run one accept+connect round: pump the scheduler while `tls_listener_accept_sni`
/// drives the handshake for one inbound `sni` connection, and return the leaf
/// cert the client saw.
async fn one_round(
    cell: &TlsListenerCell,
    sni_state: &SniFunState,
    handle: &NativeCallbackHandle,
    io_accounting: &Arc<dreamvm_resources::io_accounting::IoAccounting>,
    port: u16,
    sni: &'static str,
) -> Vec<u8> {
    let (accept_res, served) = tokio::join!(
        tls_listener_accept_sni(cell, sni_state, handle, io_accounting.clone()),
        client_served_cert(port, sni),
    );
    accept_res.expect("server-side accept + handshake must succeed");
    served
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sni_fun_selects_cert_per_client_hello_on_the_vm() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("select");

    // Cert A (served for "sni-a.test", chosen by the fun) written as PEM files
    // so the fun can return their paths and `resolve_sni_config` loads them.
    let (cert_a_pem, key_a_pem, cert_a_der) = gen_cert("sni-a.test");
    let cert_a_path = write_pem(&dir, "cert_a.pem", &cert_a_pem);
    let key_a_path = write_pem(&dir, "key_a.pem", &key_a_pem);

    // The default cert (served on the `undefined` fallback), built straight from
    // DER as the listener's default_config.
    let def_ck = rcgen::generate_simple_self_signed(vec!["default.test".to_string()])
        .expect("rcgen default cert");
    let def_der = def_ck.cert.der().to_vec();
    let default_config = Arc::new(server_config_from_der(
        &def_der,
        def_ck.key_pair.serialize_der(),
    ));

    let sched = scheduler_with_probe(&dir, &erlc);
    let handle = sched.native_callback_handle();
    let io_accounting = sched.io_accounting();

    // Tokio may move this test future after any await. Move the still-unclaimed
    // scheduler onto one dedicated owner thread before its first slot, then
    // keep apply, close, and drop on that thread for the full test.
    let stop = Arc::new(AtomicBool::new(false));
    let pump = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut sched = sched;
            while !stop.load(Ordering::Relaxed) {
                for _ in 0..256 {
                    if matches!(sched.run_one(), RunResult::Drained) {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };

    // Obtain the live sni_fun closure from the VM as an ETF fun value:
    // make_sni_fun(CertAPath, KeyAPath). Pumped so the apply resolves.
    let fun = handle
        .apply(
            atom("sni_probe"),
            atom("make_sni_fun"),
            vec![etf_charlist(&cert_a_path), etf_charlist(&key_a_path)],
        )
        .await
        .expect("make_sni_fun must apply");
    assert!(
        matches!(fun, EtfTerm::NewFun(_)),
        "make_sni_fun/2 must yield a NEW_FUN_EXT closure, got {fun:?}"
    );

    let sni_state = SniFunState {
        fun,
        default_config,
        alpn: vec![],
    };

    // Bind the TLS listener and wrap it in the production cell shape.
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind listener");
    let port = listener.local_addr().expect("local_addr").port();
    let cell: TlsListenerCell = TlsListenerShared::new(listener);

    // Round 1: SNI "sni-a.test" -> the fun runs on the VM, returns cert A opts,
    // and cert A is served.
    let served_a = one_round(
        &cell,
        &sni_state,
        &handle,
        &io_accounting,
        port,
        "sni-a.test",
    )
    .await;
    assert_eq!(
        served_a, cert_a_der,
        "the fun-chosen cert A must be served for SNI sni-a.test"
    );

    // Round 2: SNI "other.test" -> the fun returns `undefined` -> the listener
    // default cert is served (the OTP `undefined` fallback), NOT cert A.
    let served_default = one_round(
        &cell,
        &sni_state,
        &handle,
        &io_accounting,
        port,
        "other.test",
    )
    .await;
    assert_eq!(
        served_default, def_der,
        "an unrecognised SNI must fall back to the listener default cert"
    );
    assert_ne!(
        served_default, cert_a_der,
        "the undefined fallback must NOT serve cert A"
    );

    stop.store(true, Ordering::Relaxed);
    pump.join().expect("scheduler owner thread joins");
    let _ = std::fs::remove_dir_all(&dir);
}
