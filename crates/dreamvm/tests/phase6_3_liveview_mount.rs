//! Phase 6.3 in-process probe: HTTP GET / through the Phoenix endpoint.
//!
//! Phase 6.2 closed the TLS handshake against the bound endpoint; Phase 6.3
//! closes the full request path: HTTP GET / through Bandit + Plug +
//! Phoenix.Router, asserting a 200 with the LiveView mount markup (`id=
//! "counter"`). PASSING as of the Phase 6.3 substrate work.
//!
//! This runs in-process (no daemon spawn). The test auto-skips when the
//! acceptance Phoenix build tree is absent (`just acceptance-fixtures` builds
//! it) -- same skip shape as `phase6_endpoint_bind_https.rs`. The daemon
//! cluster path (G1b in `dreamvm-acceptance/tests/cluster.rs`) still has a
//! Tracker.Shard registration race that this in-process probe avoids by
//! mounting after `ensure_all_started` settles.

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
        .push(DnType::CommonName, "dream phase6.3 probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    let cert_path = dir.join("phase6_3.cert.pem");
    let key_path = dir.join("phase6_3.key.pem");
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
    // ThousandIsland defaults to 100 acceptors. Each acceptor is a BEAM
    // process that spawns, calls into the listener supervisor, parks on
    // ssl:transport_accept. With the in-process probe driving a small
    // scheduler thread, 100 acceptor-spawn rounds dominate the boot
    // budget and starve the request-handler. 5 is plenty for the
    // single-GET probe.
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
                    "acceptance-skeleton-secret-not-for-production-phase6-3-probe-padding-padding"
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

/// Issue HTTP GET / over TLS to the endpoint, returning the raw response bytes.
async fn http_get(port: u16, leaf_der: Vec<u8>) -> Result<Vec<u8>, String> {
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
    let request = b"GET / HTTP/1.1\r\n\
                    Host: localhost\r\n\
                    User-Agent: dreamvm-phase6.3/0.1\r\n\
                    Accept: */*\r\n\
                    Connection: close\r\n\
                    \r\n";
    tls.write_all(request)
        .await
        .map_err(|e| format!("write: {e}"))?;
    tls.flush().await.map_err(|e| format!("flush: {e}"))?;
    let mut buf = Vec::with_capacity(8192);
    tls.read_to_end(&mut buf)
        .await
        .map_err(|e| format!("read: {e}"))?;
    Ok(buf)
}

#[test]
fn phase6_3_get_root_returns_liveview_html() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping phase6.3 probe: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root() else {
        eprintln!("skipping phase6.3 probe: mise Elixir 1.19.4-otp-28 not installed");
        return;
    };
    let Some(phoenix_root) = phoenix_build_root() else {
        eprintln!(
            "skipping phase6.3 probe: acceptance Phoenix app not built. \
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

    // Chain A #36 keystone: prepend the OTP-faithful AC kernelProcess directive.
    let atoms_for_pack = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms_for_pack)
        .expect("kernel.app must be on the code path for phase6.3 boot");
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
        name: "phase6_3".into(),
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

    // ADR 0033: this probe has the DAEMON's scheduler-threading shape -- it boots
    // on a scoped `phase6_3-bootexec` thread and then MOVES the `Scheduler` by
    // value into the `phase6_3-driver` thread below. The acceptance app's tree
    // contains a fiber (`:doc_watcher`, element 8), and a fiber pins to the OS
    // thread of its FIRST poll. Polling it during boot would pin it to the
    // bootexec thread and every later poll would come from the driver thread --
    // which the hard pin assert catches (it caught exactly this, here). Defer
    // fiber polls across boot; the driver claims its home thread below.
    sched.set_defer_fiber_polls(true);

    // Run the BootExecutor on a scoped thread with a 32 MiB stack. The
    // debug-build interpreter's Inspect.Algebra recursion through
    // apply_fun on the Rust stack exhausts the default 8 MiB during
    // logger formatter setup. Matches the workaround already used by
    // `phase6_endpoint_bind{,_https}.rs`. Future Phase 6.x in-process
    // tests will need the same shape until apply_fun trap+resume lands
    // (see backlog *BEAM-compat bugs (substantial substrate)*).
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("phase6_3-bootexec".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let _guard = handle.enter();
                BootExecutor::new(&mut sched)
                    .run(&script)
                    .unwrap_or_else(|e| panic!("phase6.3 boot failed:\n  {e}"));
            })
            .expect("spawn phase6_3 boot driver thread")
            .join()
            .expect("phase6_3 boot driver thread panicked");
    });

    let _guard = runtime.enter();

    // Chain A #36 item 4: running check via `ac_tab` lookup.
    let atoms_for_check = sched.arc_atom_table();
    {
        let (ctrl, ets) = sched.application_env_mut();
        let caller_pid = ctrl.ac.controller_pid().clone();
        assert!(
            is_app_running(ets, &atoms_for_check, &caller_pid, "dream_acceptance"),
            "dream_acceptance not running after boot per `ac_tab` lookup"
        );
    } // ctrl guard (and MutexGuard) dropped here before sched is moved into the closure

    assert!(
        tcp_connectable(https_port, Duration::from_secs(5)),
        "endpoint port {https_port} must be TCP-connectable",
    );

    // Drive the scheduler in a background thread while the HTTP request
    // runs. The endpoint is bound on bandit's listener process which lives
    // inside the scheduler; without continuous scheduling, the accept
    // handler cannot fire.
    //
    // CRITICAL: the driver thread must enter the tokio runtime context
    // so the BIF traps (`trap_io`) can spawn their driver tasks onto the
    // shared runtime. Without `Handle::enter()`, `tokio::runtime::Handle::
    // try_current()` returns Err inside `trap_io`, the BIF returns badarg,
    // and the acceptor crash-loops forever.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_drive = stop.clone();
    let handle = runtime.handle().clone();
    // 32 MiB stack: the LiveView render + Plug pipeline + Bandit response
    // path runs Inspect.Algebra recursion through apply_fun on the Rust
    // stack, same shape as the BootExecutor thread above. Default 8 MiB
    // overflows on the GET handler dispatch.
    let drive_handle = std::thread::Builder::new()
        .name("phase6_3-driver".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let _guard = handle.enter();
            // ADR 0033: the scheduler now lives (and will be dropped) on THIS
            // thread. Release the boot-phase fiber deferral: the supervised
            // fiber's first poll happens here and pins here.
            sched.claim_fiber_home_thread();
            while !stop_drive.load(std::sync::atomic::Ordering::Relaxed) {
                for _ in 0..64 {
                    let _ = sched.run_one();
                }
            }
        })
        .expect("spawn phase6_3 driver thread");

    let result = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(120), http_get(https_port, leaf_der)).await
    });

    // Signal the driver to stop. Do NOT join: a stuck scheduler loop would
    // hang the test (we're already past the load-bearing assertion); the
    // process exit reaps the thread cleanly. The std::thread::JoinHandle's
    // destructor detaches rather than blocks.
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(drive_handle);

    match result {
        Ok(Ok(bytes)) => {
            let text = String::from_utf8_lossy(&bytes);
            eprintln!("response bytes: {}", bytes.len());
            eprintln!("response preview:\n{}", &text[..text.len().min(1024)]);
            assert!(
                text.starts_with("HTTP/1.1 200"),
                "expected 200 OK, got: {}",
                &text[..text.len().min(200)]
            );
            assert!(
                text.contains("id=\"counter\""),
                "expected LiveView mount marker, body: {text}"
            );
            // Test passed. The leaked drive thread would otherwise keep
            // looping until the test runner's idle reaper kicks in; force-
            // exit so the test runner sees the OK promptly. Heavy-handed,
            // but cleanest for a fast inner loop.
            std::process::exit(0);
        }
        Ok(Err(e)) => panic!("phase6.3: HTTP GET failed: {e}"),
        Err(_) => {
            panic!("phase6.3: HTTP GET timed out (120s) — bandit/plug never produced a response")
        }
    }
}
