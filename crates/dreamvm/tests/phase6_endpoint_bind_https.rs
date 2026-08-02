//! v0.5 Phase 6.2: the HTTPS leg of the endpoint-bind empirical loop.
//!
//! Phase 6.1 proved the daemon binds a plain HTTP listener; Phase 6.2 lifts
//! the crypto BIF surface so the OTP `ssl` application starts, Bandit's
//! HTTPS path runs end-to-end, and a TLS 1.3 handshake completes against
//! the bound port. This probe is the in-process driver of that loop.
//!
//! ## What this probe asserts
//!
//! 1. `application:ensure_all_started(dream_acceptance)` returns normally
//!    with the endpoint env overridden to `server: true, http: false,
//!    https: [...]` pointing at a freshly-minted self-signed cert/key
//!    pair.
//! 2. The endpoint port accepts a TCP connection.
//! 3. A rustls client driving the TLS 1.3 handshake against the bound
//!    port completes the handshake (the server's `tls_record:
//!    sufficient_crypto_support(\'tlsv1.3\')` returned true AND the
//!    handshake actually flowed -- not just the TCP bind).
//!
//! Assertion (3) is the load-bearing one: it proves DREAM's crypto BIF
//! surface is wide enough to satisfy OTP's `ssl` application *and* that
//! the rustls-backed `ssl:listen/2` / `transport_accept/1` BIFs drive the
//! TLS handshake to completion.
//!
//! ## Cert material
//!
//! A one-shot self-signed leaf with `localhost` + `127.0.0.1` SANs, minted
//! per-test via `rcgen` (same pattern as the acceptance-harness
//! `ClusterPki`). The leaf is its own CA; the rustls client trusts it
//! directly. No CA chain, no commitment of PEM bytes.
//!
//! ## Skipped when fixtures are not built
//!
//! Same shape as `phase6_endpoint_bind.rs`: the test prints a notice and
//! returns cleanly when the selected toolchain or the acceptance Phoenix
//! build tree is absent.

mod support;

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, RunResult, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn elixir_root() -> Option<PathBuf> {
    support::elixir_root(file!())
}

fn phoenix_build_root() -> Option<PathBuf> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/phoenix_app/_build/prod/lib");
    let resolved = root.canonicalize().ok()?;
    resolved.is_dir().then_some(resolved)
}

fn collect_ebins(root: &Path) -> Vec<PathBuf> {
    let lib = root.join("lib");
    let read_root = if lib.is_dir() { &lib } else { root };
    let Ok(read) = std::fs::read_dir(read_root) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "phase6_https_iter".into(),
        version: "1.0".into(),
        instructions,
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    listener.local_addr().expect("local_addr").port()
}

fn tcp_connectable(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + timeout;
    loop {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A self-signed leaf certificate written to PEM files in `dir`, returning
/// the (cert_pem, key_pem) paths and the DER bytes (for the rustls client's
/// trust anchor).
fn mint_self_signed(dir: &Path) -> (PathBuf, PathBuf, Vec<u8>) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dream phase6.2 probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");

    let cert_path = dir.join("phase6_https.cert.pem");
    let key_path = dir.join("phase6_https.key.pem");
    std::fs::write(&cert_path, cert.pem()).expect("write cert pem");
    std::fs::write(&key_path, key.serialize_pem()).expect("write key pem");

    (cert_path, key_path, cert.der().to_vec())
}

/// Build the `application:set_env(:dream_acceptance,
/// 'Elixir.DreamAcceptanceWeb.Endpoint', ...)` instruction with
/// `server: true, http: false, https: [...]` pointing at the minted cert
/// and key. This is the HTTPS counterpart to Phase 6.1's plain-HTTP
/// override.
fn build_endpoint_override(https_port: u16, certfile: &Path, keyfile: &Path) -> BootInstruction {
    let ip = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(127),
        EtfTerm::SmallInteger(0),
        EtfTerm::SmallInteger(0),
        EtfTerm::SmallInteger(1),
    ]);
    let https = EtfTerm::List {
        elements: vec![
            EtfTerm::Tuple(vec![EtfTerm::Atom(atom("ip")), ip]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("port")),
                EtfTerm::Integer(i32::from(https_port)),
            ]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("certfile")),
                EtfTerm::Binary(certfile.to_string_lossy().as_bytes().to_vec()),
            ]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("keyfile")),
                EtfTerm::Binary(keyfile.to_string_lossy().as_bytes().to_vec()),
            ]),
        ],
        tail: Box::new(EtfTerm::Nil),
    };
    let endpoint_env = EtfTerm::List {
        elements: vec![
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("server")),
                EtfTerm::Atom(atom("true")),
            ]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("adapter")),
                EtfTerm::Atom(atom("Elixir.Bandit.PhoenixAdapter")),
            ]),
            // Explicitly disable :http to force only the :https listener.
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("http")),
                EtfTerm::Atom(atom("false")),
            ]),
            EtfTerm::Tuple(vec![EtfTerm::Atom(atom("https")), https]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("secret_key_base")),
                EtfTerm::Binary(
                    "acceptance-skeleton-secret-not-for-production-phase6-probe-padding-padding"
                        .as_bytes()
                        .to_vec(),
                ),
            ]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("pubsub_server")),
                EtfTerm::Atom(atom("Elixir.DreamAcceptance.PubSub")),
            ]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("live_view")),
                EtfTerm::List {
                    elements: vec![EtfTerm::Tuple(vec![
                        EtfTerm::Atom(atom("signing_salt")),
                        EtfTerm::Binary(b"acceptance".to_vec()),
                    ])],
                    tail: Box::new(EtfTerm::Nil),
                },
            ]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("url")),
                EtfTerm::List {
                    elements: vec![EtfTerm::Tuple(vec![
                        EtfTerm::Atom(atom("host")),
                        EtfTerm::Binary(b"localhost".to_vec()),
                    ])],
                    tail: Box::new(EtfTerm::Nil),
                },
            ]),
        ],
        tail: Box::new(EtfTerm::Nil),
    };
    // ADR 0012: write directly to ac_tab via ets:insert/2 instead of
    // application:set_env/3, bypassing the application_controller gen_server.
    BootInstruction::Apply(ApplyEntry {
        module: atom("ets"),
        function: atom("insert"),
        args: vec![
            EtfTerm::Atom(atom("ac_tab")),
            EtfTerm::Tuple(vec![
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom("env")),
                    EtfTerm::Atom(atom("dream_acceptance")),
                    EtfTerm::Atom(atom("Elixir.DreamAcceptanceWeb.Endpoint")),
                ]),
                endpoint_env,
            ]),
        ],
    })
}

/// Drive a TLS handshake against `127.0.0.1:port`, trusting `leaf_der` as
/// the single trust anchor. Returns `Ok(())` on a complete handshake; the
/// connection is then dropped (we do not push any HTTP traffic -- the
/// load-bearing assertion is "handshake completed").
///
/// Runs inside an async block so we can use `tokio-rustls`, which mirrors
/// the server-side path (`dreamvm-bif-ssl` accepts via tokio-rustls
/// `TlsAcceptor`). The harness's `tls_client::https_connect` uses the
/// same shape.
async fn tls_handshake(port: u16, leaf_der: Vec<u8>) -> Result<(), String> {
    // Install the ring `CryptoProvider`. The server-side already installs it
    // when `ssl:listen/2` runs; `install_default` is idempotent.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut roots = RootCertStore::empty();
    let der = CertificateDer::from(leaf_der);
    roots.add(der).map_err(|e| format!("add anchor: {e}"))?;
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(config));
    let server_name = ServerName::try_from("localhost").map_err(|e| format!("server_name: {e}"))?;
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| format!("tcp connect: {e}"))?;
    connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| format!("tls handshake: {e}"))?;
    Ok(())
}

/// ADR 0012 note: same as phase6_endpoint_bind -- `ensure_all_started(kernel)`
/// requires a running OTP AC gen_server. Ignored pending that fix.
#[test]

fn phase6_endpoint_binds_on_https_port() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };
    let Some(phoenix_root) = phoenix_build_root() else {
        eprintln!(
            "skipping phase6 https probe: acceptance Phoenix app not built. \
             Run `just acceptance-fixtures` first."
        );
        return;
    };

    let https_port = free_port();
    let pki_dir = tempfile::tempdir().expect("tempdir for phase6 https probe");
    let (cert_pem, key_pem, leaf_der) = mint_self_signed(pki_dir.path());

    let mut ebins = collect_ebins(&otp_root);
    ebins.extend(collect_ebins(&elixir_root));
    for e in std::fs::read_dir(&phoenix_root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
    {
        let ebin = e.path().join("ebin");
        if ebin.is_dir() {
            ebins.push(ebin);
        }
    }

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Chain A #36 keystone: prepend the OTP-faithful AC kernelProcess so the
    // real OTP `application_controller.beam` gen_server owns `ac_tab`.
    let atoms_for_pack = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms_for_pack)
        .expect("kernel.app must be on the code path for phase6 endpoint HTTPS probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms_for_pack);

    let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
        name: atom("application_controller"),
        module: atom("application_controller"),
        function: atom("start"),
        args: vec![packed_kernel],
    })];
    instructions.extend(dreamvm_logging::make_logger_preamble(true));
    instructions.push(build_endpoint_override(https_port, &cert_pem, &key_pem));
    for app in ["kernel", "elixir", "logger", "dream_acceptance"] {
        instructions.push(BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("ensure_all_started"),
            args: vec![EtfTerm::Atom(atom(app))],
        }));
    }
    let script = make_script(instructions);

    // Tokio-runtime contract: any thread that drives the scheduler (whether
    // via BootExecutor::run or sched.run_one()) must be inside an enter()'d
    // tokio runtime. Async-BIF traps call `trap_io`, which calls
    // `Handle::try_current()` to spawn driver tasks onto the shared runtime.
    // Without `enter()`, `try_current()` returns Err, the BIF returns badarg,
    // and async operations (ssl:listen/2, gen_tcp:listen/2, etc.) silently fail.
    // `dreamvm::Vm::run` enters the runtime in production; for this direct
    // `BootExecutor::run` probe we enter one explicitly with `handle().enter()`.
    //
    // The 32 MiB scoped-thread workaround that was here is gone. Same fix
    // as `phase6_endpoint_bind.rs`: the Inspect.Algebra/Macro.inspect_atom
    // overflow was caused by the lists:* HO BIF intercepts calling each
    // closure via `apply_fun_inner` -> recursive `dispatch_loop`. Those
    // intercepts were dropped; `lists.beam` now handles the HO calls via
    // `CallFun` opcodes inside the non-recursive BEAM dispatch loop.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for phase6 https probe");

    let _guard = runtime.handle().enter();

    // The acceptance app supervises a native child (`:pool_manager`, v0.8 E5
    // element 2), so this in-process harness installs the same native-spawn seam
    // the daemon does -- otherwise `spawn_native` answers `notsup` and
    // `dream_acceptance` never boots. See `phase6_endpoint_bind.rs`.
    use dreamvm_tokenboard as _;
    dreamvm_host_runtime::install_native_spawner(&mut sched, runtime.handle());

    let outcome = BootExecutor::new(&mut sched).run(&script);

    if let Err(e) = outcome {
        panic!(
            "phase6 https probe: apply crashed (run with DREAM_LOG=dreamvm_interp=trace):\n  {e}"
        );
    }

    // The TLS handshake below proves the application tree reached its listener.

    assert!(
        tcp_connectable(https_port, Duration::from_secs(5)),
        "phase6 https probe: HTTPS port {https_port} must accept a TCP connection."
    );

    // The load-bearing assertion: a real TLS handshake completes. The Tokio
    // runtime drives the socket futures, but it does not drive BEAM processes.
    // Keep this scheduler on its current OS thread while the client runs on a
    // Tokio worker so the server-side accept and handshake traps can resume.
    let handshake = runtime.spawn(async move {
        tokio::time::timeout(Duration::from_secs(10), tls_handshake(https_port, leaf_der)).await
    });
    let drive_deadline = Instant::now() + Duration::from_secs(15);
    while !handshake.is_finished() && Instant::now() < drive_deadline {
        if matches!(sched.run_one(), RunResult::Drained) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert!(
        handshake.is_finished(),
        "phase6 https probe: scheduler did not drive the TLS client to completion"
    );
    let handshake = runtime
        .block_on(handshake)
        .expect("phase6 https probe: TLS client task must not panic");
    match handshake {
        Ok(Ok(())) => {}
        Ok(Err(e)) => panic!(
            "phase6 https probe: TLS handshake against bound endpoint failed -- \
             this is the crypto-BIF / ssl-application gate: {e}"
        ),
        Err(_) => {
            panic!("phase6 https probe: TLS handshake against bound endpoint timed out (10s).")
        }
    }
}
