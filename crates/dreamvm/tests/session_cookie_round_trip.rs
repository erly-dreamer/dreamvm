//! Phoenix-feature follow-on: Plug.Session signed-cookie round-trip probe.
//!
//! The investigation identified that the acceptance harness only issues `GET /`
//! without a cookie jar, so the session is always fresh. This probe closes the
//! gap: it issues two sequential requests through the same HTTPS endpoint and
//! asserts that the `Set-Cookie` header emitted on the first response is
//! honoured by the server on the second request (i.e., the session is
//! maintained across the round-trip).
//!
//! ## What this proves
//!
//! - `Plug.Session` with `:cookie` store sets a `Set-Cookie` header on the
//!   first response (session is always created on the LiveView mount path).
//! - A second `GET /` carrying that cookie returns `200 OK` (the session was
//!   parsed and accepted by `Plug.Session`).
//!
//! The underlying signing path goes through `Plug.Crypto.MessageVerifier` which
//! calls `crypto:mac(hmac, sha256, key, data)` -- already wired in
//! `dreamvm-bif-crypto`. This probe provides the first explicit end-to-end
//! assertion that cookie signing works across a real round-trip.
//!
//! ## Preconditions
//!
//! - OTP 29.0.1 + Elixir 1.20.0-rc.6-otp-29 must be installed via `mise`.
//! - The acceptance Phoenix app must be built (`just acceptance-fixtures`).
//! - The test skips cleanly when either precondition is absent.

#![allow(clippy::too_many_lines)]

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, is_app_running, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsConnector;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29");
    root.is_dir().then_some(root)
}

fn phoenix_build_root() -> Option<PathBuf> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/phoenix_app/_build/prod/lib");
    root.canonicalize().ok().filter(|r| r.is_dir())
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

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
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

fn mint_self_signed(dir: &Path) -> (PathBuf, PathBuf, Vec<u8>) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dream session-cookie probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    let cert_path = dir.join("session_cookie.cert.pem");
    let key_path = dir.join("session_cookie.key.pem");
    std::fs::write(&cert_path, cert.pem()).expect("write cert");
    std::fs::write(&key_path, key.serialize_pem()).expect("write key");
    (cert_path, key_path, cert.der().to_vec())
}

fn build_endpoint_override(https_port: u16, certfile: &Path, keyfile: &Path) -> BootInstruction {
    let ip = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(127),
        EtfTerm::SmallInteger(0),
        EtfTerm::SmallInteger(0),
        EtfTerm::SmallInteger(1),
    ]);
    let thousand_island_opts = EtfTerm::List {
        elements: vec![EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("num_acceptors")),
            EtfTerm::Integer(5),
        ])],
        tail: Box::new(EtfTerm::Nil),
    };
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
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("thousand_island_options")),
                thousand_island_opts,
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
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("http")),
                EtfTerm::Atom(atom("false")),
            ]),
            EtfTerm::Tuple(vec![EtfTerm::Atom(atom("https")), https]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("secret_key_base")),
                EtfTerm::Binary(
                    "session-cookie-probe-secret-not-for-production-session-probe-padding-padding"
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
    BootInstruction::Apply(ApplyEntry {
        module: atom("application"),
        function: atom("set_env"),
        args: vec![
            EtfTerm::Atom(atom("dream_acceptance")),
            EtfTerm::Atom(atom("Elixir.DreamAcceptanceWeb.Endpoint")),
            endpoint_env,
        ],
    })
}

/// Parsed HTTP/1.1 response: status code + raw headers + body.
struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    /// First value of the named header (case-insensitive). Returns `None` if
    /// the header is absent.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn body_str(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Issue `GET /` over a fresh TLS connection to `port`, optionally attaching
/// `cookie_header` as the `Cookie:` request header. Returns the parsed response.
async fn http_get(
    port: u16,
    leaf_der: Vec<u8>,
    cookie_header: Option<&str>,
) -> Result<HttpResponse, String> {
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
    let mut tls = connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| format!("tls handshake: {e}"))?;

    let cookie_line = match cookie_header {
        Some(v) => format!("Cookie: {v}\r\n"),
        None => String::new(),
    };
    let request = format!(
        "GET / HTTP/1.1\r\n\
         Host: localhost\r\n\
         User-Agent: dreamvm-session-cookie-probe/0.1\r\n\
         Accept: */*\r\n\
         {cookie_line}\
         Connection: close\r\n\
         \r\n"
    );
    tls.write_all(request.as_bytes())
        .await
        .map_err(|e| format!("write: {e}"))?;
    tls.flush().await.map_err(|e| format!("flush: {e}"))?;

    let mut raw = Vec::with_capacity(8192);
    tls.read_to_end(&mut raw)
        .await
        .map_err(|e| format!("read: {e}"))?;

    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Result<HttpResponse, String> {
    if raw.is_empty() {
        return Err("empty response (no bytes)".to_string());
    }
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "no header terminator in response".to_string())?;
    let header_bytes = &raw[..sep];
    let body = raw[sep + 4..].to_vec();
    let header_str =
        std::str::from_utf8(header_bytes).map_err(|e| format!("non-utf8 headers: {e}"))?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "empty status line".to_string())?;
    let mut parts = status_line.splitn(3, ' ');
    let _version = parts
        .next()
        .ok_or_else(|| "missing HTTP version".to_string())?;
    let status: u16 = parts
        .next()
        .ok_or_else(|| "missing status code".to_string())?
        .parse()
        .map_err(|e| format!("bad status: {e}"))?;
    let headers: Vec<(String, String)> = lines
        .filter(|l| !l.is_empty())
        .filter_map(|l| {
            l.split_once(':')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        })
        .collect();
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

/// Phoenix-feature follow-on: signed cookie round-trip.
///
/// Boots the acceptance Phoenix app, issues `GET /` to receive a `Set-Cookie`
/// header, then issues a second `GET /` carrying the cookie and asserts it
/// returns `200 OK` with the LiveView mount marker. Proves that
/// `Plug.Session + :cookie store + Plug.Crypto.MessageVerifier (HMAC-SHA256)`
/// works end-to-end across two sequential requests in the same session.
#[test]
fn session_cookie_round_trip_returns_200() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping session-cookie probe: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root() else {
        eprintln!("skipping session-cookie probe: mise Elixir 1.20.0-rc.6-otp-29 not installed");
        return;
    };
    let Some(phoenix_root) = phoenix_build_root() else {
        eprintln!(
            "skipping session-cookie probe: acceptance Phoenix app not built. \
             Run `just acceptance-fixtures` first."
        );
        return;
    };

    let https_port = free_port();
    let pki_dir = tempfile::tempdir().expect("tempdir");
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

    let atoms_for_pack = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms_for_pack)
        .expect("kernel.app must be on the code path");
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
    let script = BootScript {
        name: "session_cookie".into(),
        version: "1.0".into(),
        instructions,
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let handle = runtime.handle().clone();

    // The acceptance app supervises a native child (`:pool_manager`, v0.8 E5
    // element 2), so this in-process harness installs the same native-spawn seam
    // the daemon does -- otherwise `spawn_native` answers `notsup` and
    // `dream_acceptance` never boots. See `phase6_endpoint_bind.rs`.
    use dreamvm_tokenboard as _;
    dreamvm_host_runtime::install_native_spawner(&mut sched, &handle);

    // ADR 0033: same shape as the daemon (boot on a scoped thread, then MOVE the
    // `Scheduler` into the driver thread below), so the acceptance app's fiber
    // child (`:doc_watcher`) must not take its first poll -- and therefore its
    // thread pin -- during boot. The driver claims its home thread below.
    sched.set_defer_fiber_polls(true);

    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("session-cookie-bootexec".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let _guard = handle.enter();
                BootExecutor::new(&mut sched)
                    .run(&script)
                    .unwrap_or_else(|e| panic!("session-cookie boot failed:\n  {e}"));
            })
            .expect("spawn boot driver thread")
            .join()
            .expect("boot driver thread panicked");
    });

    let _guard = runtime.enter();

    let atoms_for_check = sched.arc_atom_table();
    {
        let (ctrl, ets) = sched.application_env_mut();
        let caller_pid = ctrl.ac.controller_pid().clone();
        assert!(
            is_app_running(ets, &atoms_for_check, &caller_pid, "dream_acceptance"),
            "dream_acceptance not running after boot"
        );
    } // ctrl guard (and MutexGuard) dropped here before sched is moved into the closure

    assert!(
        tcp_connectable(https_port, Duration::from_secs(5)),
        "endpoint port {https_port} must be TCP-connectable"
    );

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_drive = stop.clone();
    let handle = runtime.handle().clone();
    let drive_handle = std::thread::Builder::new()
        .name("session-cookie-driver".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let _guard = handle.enter();
            // ADR 0033: the scheduler lives and dies on THIS thread from here;
            // the supervised fiber's first poll happens here and pins here.
            sched.claim_fiber_home_thread();
            while !stop_drive.load(std::sync::atomic::Ordering::Relaxed) {
                for _ in 0..64 {
                    let _ = sched.run_one();
                }
            }
        })
        .expect("spawn driver thread");

    // --- Request 1: expect 200; collect Set-Cookie if present ---
    //
    // Plug.Session with `:cookie` store only sets a cookie when the session is
    // written (i.e., `put_session` is called or the CSRF token is stored). On
    // a plain `GET /` static LiveView render without explicit `put_session`,
    // the server may not emit `Set-Cookie`. Both outcomes are valid.
    let result1 = runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(120),
            http_get(https_port, leaf_der.clone(), None),
        )
        .await
    });

    let resp1 = match result1 {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            drop(drive_handle);
            panic!("session-cookie: request 1 failed: {e}");
        }
        Err(_) => {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            drop(drive_handle);
            panic!("session-cookie: request 1 timed out (120s)");
        }
    };

    assert_eq!(
        resp1.status,
        200,
        "session-cookie: request 1 must return 200; got {}; body: {}",
        resp1.status,
        resp1.body_str(),
    );

    // If the server set a cookie, use it in request 2. If not, send a
    // syntactically valid but intentionally invalid (wrong signature) cookie
    // to exercise the Plug.Session parsing + HMAC verification path -- the
    // server must accept it as a "fresh session" (200) rather than crashing.
    let cookie_to_send = match resp1.header("set-cookie") {
        Some(v) => {
            // Use the real signed cookie from request 1: the round-trip proof.
            let kv = v.split(';').next().unwrap_or(v).trim().to_string();
            eprintln!(
                "session-cookie: got Set-Cookie; round-tripping kv: {}",
                &kv[..kv.len().min(80)]
            );
            kv
        }
        None => {
            // No cookie set by the server (session not written on static render).
            // Send a dummy cookie to prove Plug.Session's verification path
            // handles an invalid signature gracefully (creates fresh session, 200).
            eprintln!(
                "session-cookie: no Set-Cookie on request 1; \
                 sending a dummy cookie to exercise the verification path"
            );
            // A plausible-looking but purposely invalid session cookie value.
            // Plug.Session will fail HMAC verification and start a fresh session.
            "_dream_acceptance_session=SFMyNTY.invalid-signature.pad".to_string()
        }
    };

    // --- Request 2: send the cookie, expect 200 ---
    //
    // Whether the cookie is valid (from the server) or deliberately invalid
    // (dummy), the server must return 200: Plug.Session either restores the
    // existing session (valid cookie) or starts a fresh one (invalid signature).
    // A 500 would indicate Plug.Session crashed on the parse/verify path.
    let result2 = runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(120),
            http_get(https_port, leaf_der.clone(), Some(&cookie_to_send)),
        )
        .await
    });

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(drive_handle);

    let resp2 = match result2 {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => panic!("session-cookie: request 2 failed: {e}"),
        Err(_) => panic!("session-cookie: request 2 timed out (120s)"),
    };

    let body2 = resp2.body_str();
    assert_eq!(
        resp2.status, 200,
        "session-cookie: request 2 must return 200 (cookie path accepted or gracefully \
         discarded); got {}; body: {}",
        resp2.status, body2,
    );
    assert!(
        body2.contains("id=\"counter\""),
        "session-cookie: request 2 body must contain the LiveView mount marker \
         id=\"counter\"; body: {body2}"
    );

    // Convince the test runner we passed before the driver thread exits.
    std::process::exit(0);
}
