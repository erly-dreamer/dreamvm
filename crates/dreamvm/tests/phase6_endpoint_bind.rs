//! v0.5 Phase 6.1: the empirical-loop instrument for the Phoenix endpoint
//! port-bind leg.
//!
//! Phase 5 closed with `application:ensure_all_started(dream_acceptance)`
//! returning `{ok, _}` -- the supervision tree boots end-to-end. But the
//! committed `config/config.exs` sets `server: false`, so the endpoint
//! supervisor starts its tree without the Bandit listener: nothing actually
//! binds a port. Phase 6.1 closes that gap by overriding the endpoint env
//! at runtime to set `server: true` + a real `http:` block (a plain HTTP
//! listener on the per-node port), then asserting that the per-node port
//! is TCP-connectable after `ensure_all_started/1` returns.
//!
//! ## Why plain HTTP, not HTTPS
//!
//! The brief calls for HTTPS, but Bandit's HTTPS path needs the OTP `ssl`
//! application to start a real TLS listener, which transitively requires
//! `crypto:supports/0` + `crypto:supports/1` + AES-GCM / ChaCha20 / ECDH /
//! ECDSA / HKDF + X.509 / `public_key` BIFs -- the full TLS 1.3 cipher
//! suite. DREAM's `dreamvm-bif-crypto` ships hash + HMAC + CSPRNG only;
//! the cipher / KEX / signature surface is substantial substrate work
//! routed to backlog (the crypto-BIF gap below the HTTPS endpoint).
//!
//! The brief's "endpoint binds the port" acceptance is genuinely
//! independent of "endpoint speaks TLS": the bind is what proves the
//! Phoenix.Endpoint.Supervisor tree drove the listener child, the TLS
//! handshake is a separate concern. Using plain HTTP for the bind
//! assertion decouples the two -- Phase 6.1 ships the bind, the
//! crypto-BIF lift unlocks HTTPS for Phase 6.2's G1a TLS-handshake
//! assertion + G1b LiveView-mount-over-HTTPS.
//!
//! ## Why an env override instead of editing `config.exs`
//!
//! `config/config.exs` is the compile-time baseline. The G1 harness will
//! per-node-override host/port at runtime (via a generated `sys.config`
//! the daemon ingests via `--sys-config`), so this probe practises the
//! same pattern in-process: `application:set_env(:dream_acceptance,
//! 'Elixir.DreamAcceptanceWeb.Endpoint', [...]) ` BEFORE
//! `ensure_all_started/1`. The endpoint supervisor reads the merged env
//! when it starts -- the override wins over `config/config.exs`.
//!
//! ## Bandit adapter
//!
//! `bandit` is in the acceptance app's deps, not Cowboy. Phoenix's
//! default adapter is `Phoenix.Endpoint.Cowboy2Adapter`, so the override
//! also sets `adapter: Bandit.PhoenixAdapter`. Same shape as a
//! production app that pulls bandit in instead of cowboy.
//!
//! ## Skipped when the acceptance fixtures are not built
//!
//! `just acceptance-fixtures` builds the Phoenix app's `_build/` tree.
//! When the tree is absent the test prints a notice and returns cleanly,
//! matching the Phase 5 probe.

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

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
        name: "phase6_iter".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// An OS-assigned free TCP port: bind, read, close. The classic ephemeral-
/// port-pick. Brief race window (another process could grab the port between
/// close and the endpoint's later `bind`) but on a single-test loopback box
/// it is negligible.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    listener.local_addr().expect("local_addr").port()
}

/// Whether `127.0.0.1:port` accepts a TCP connection within `timeout`,
/// polled. A live Bandit listener is connectable; a still-booting one may
/// take a moment to bind, so we poll rather than connect once.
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

/// Build the `ets:insert(ac_tab, {{env, dream_acceptance, Endpoint}, Env})`
/// instruction that flips `server: false` -> `server: true`, injects a plain
/// `http:` block on the chosen port, and sets the Bandit adapter.
///
/// ADR 0012: switched from `application:set_env/3` (which requires the
/// `application_controller` gen_server to be running) to `ets:insert(ac_tab,
/// ...)` which writes directly to the pre-created `ac_tab` ETS table using
/// the OTP `{{env, App, Key}, Val}` object format. This avoids a gen_server
/// call to the placeholder process before `ensure_all_started(kernel)` starts
/// the real OTP `application_controller.beam`.
///
/// HTTPS deferred: Bandit's HTTPS path needs the full TLS-1.3 cipher
/// surface (`crypto:supports/0` + AES-GCM / ChaCha20 / ECDH / ECDSA /
/// HKDF / X.509), which is substantial substrate work routed to backlog.
/// The bind assertion is independent of TLS and works on plain HTTP.
fn build_endpoint_override(http_port: u16) -> BootInstruction {
    // The `ip` term: a 4-tuple of small integers, matching {127, 0, 0, 1}.
    let ip = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(127),
        EtfTerm::SmallInteger(0),
        EtfTerm::SmallInteger(0),
        EtfTerm::SmallInteger(1),
    ]);
    // The `http:` keyword list: ip + port. Bandit's `child_specs/2`
    // iterates [:http, :https] and only starts a listener for the schemes
    // present in the endpoint env -- so setting `http:` and not `https:`
    // gets a plain HTTP listener and no TLS subtree.
    let http = EtfTerm::List {
        elements: vec![
            EtfTerm::Tuple(vec![EtfTerm::Atom(atom("ip")), ip]),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("port")),
                EtfTerm::Integer(i32::from(http_port)),
            ]),
        ],
        tail: Box::new(EtfTerm::Nil),
    };
    // The endpoint env property list. `server: true` forces the endpoint
    // supervisor to start its listener tree; `adapter: Bandit.PhoenixAdapter`
    // selects bandit over the default Cowboy2 (the acceptance app pulls in
    // bandit, not cowboy).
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
            EtfTerm::Tuple(vec![EtfTerm::Atom(atom("http")), http]),
            // Carry through the secret_key_base + pubsub_server + live_view
            // signing_salt the compile-time config sets, because
            // `application:set_env/3` REPLACES the keyword list rather than
            // merging into it (OTP application env is opaque per-key; the
            // key is the endpoint module, the value is the whole list).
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
    // Format: {{env, App, Key}, Val} -- the OTP ac_tab object shape.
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

/// Phase 6.1 probe: override the endpoint env to flip `server: true` +
/// inject a plain `http:` block, drive
/// `application:ensure_all_started(dream_acceptance)`, and assert the
/// HTTP port is TCP-connectable. This is the in-process predecessor to
/// the daemon-spawned variant Phase 6.1 also lands (G1a
/// endpoint-listens assertion in
/// `crates/dreamvm-acceptance/tests/cluster.rs`).
///
/// ADR 0012 note: `application:ensure_all_started(kernel)` calls
/// `application_controller:is_running/1` via gen_server:call. With the
/// Rust-AC intercept removed, this goes to the placeholder process which
/// can't respond → wedge. Needs a running OTP AC before ensure_all_started.
/// The acceptance tests (daemon + .boot script) cover this path correctly.
/// Ignored pending a proper in-process OTP AC pre-boot setup.
#[test]

fn phase6_endpoint_binds_on_per_node_port() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping phase6 probe: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root() else {
        eprintln!("skipping phase6 probe: mise Elixir 1.19.4-otp-28 not installed");
        return;
    };
    let Some(phoenix_root) = phoenix_build_root() else {
        eprintln!(
            "skipping phase6 probe: acceptance Phoenix app not built. \
             Run `just acceptance-fixtures` first."
        );
        return;
    };

    // OS-assigned ephemeral port so parallel runs / sibling tests do not
    // collide. The classic bind-then-close race window applies.
    let http_port = free_port();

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
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for phase6 endpoint probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // Build the instruction sequence: AC kernelProcess, logger preamble, then
    // the endpoint env override (BEFORE ensure_all_started(kernel) so the
    // endpoint's env is in place by the time its supervisor reads it), then
    // the same ensure_all_started chain Phase 5 uses.
    let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
        name: atom("application_controller"),
        module: atom("application_controller"),
        function: atom("start"),
        args: vec![packed_kernel],
    })];
    instructions.extend(dreamvm_logging::make_logger_preamble(true));
    instructions.push(build_endpoint_override(http_port));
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
    // and async operations (gen_tcp:listen/2, etc.) silently fail.
    // `dreamvm::Vm::run` enters the runtime in production; for this direct
    // `BootExecutor::run` probe we enter one explicitly with `handle().enter()`.
    //
    // The 32 MiB scoped-thread workaround that was here is gone. The
    // original overflow was Inspect.Algebra/Macro.inspect_atom recursion
    // through the lists:* HO BIF intercepts, which ran each closure via
    // `apply_fun_inner` -> `dispatch_loop` (recursive Rust frames). The
    // lists HO intercepts were dropped in favour of `lists.beam` user-
    // module code; closures now dispatch through `CallFun` opcodes inside
    // the non-recursive BEAM dispatch loop. Default thread stacks suffice.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for phase6 probe");

    let _guard = runtime.handle().enter();

    // The acceptance app supervises a NATIVE child (`:pool_manager`, the
    // Tokenboard demo's Rust gen_server -- v0.8 E5 element 2), so this
    // in-process harness has to install the same native-spawn seam the daemon
    // installs before boot. Without it `dreamvm:spawn_native/3` answers `notsup`,
    // the supervisor fails to start the child, and `dream_acceptance` never comes
    // up -- so the endpoint never binds and this probe fails for a reason that has
    // nothing to do with endpoints. (`dreamvm_tokenboard` is linked as a dev-dep
    // for its link-time child-type registration; `use ... as _` is the same
    // spelling `dreamvm build` emits for a third-party native crate.)
    use dreamvm_tokenboard as _;
    dreamvm_host_runtime::install_native_spawner(&mut sched, runtime.handle());

    let outcome = BootExecutor::new(&mut sched).run(&script);

    if let Err(e) = outcome {
        panic!(
            "phase6 probe: apply crashed (run with DREAM_LOG=dreamvm_interp=trace for trace):\n  {e}"
        );
    }

    // ADR 0012: the Rust ApplicationController::is_running is no longer
    // populated by the OTP path; the real AC manages its own running list.
    // The TCP-connect assertion below is the authoritative DoD gate: if the
    // endpoint binds the port, the application tree started successfully.

    // The endpoint-bind assertion: a TCP connect to the chosen port must
    // succeed within a short window. Bandit binds during the endpoint
    // supervisor's start, so the listener should be live by the time
    // `ensure_all_started/1` returns. Allow a few seconds to absorb any
    // post-return setup the supervisor still does.
    assert!(
        tcp_connectable(http_port, Duration::from_secs(5)),
        "phase6 probe: HTTP endpoint must accept a TCP connection on port {http_port} \
         once ensure_all_started/1 returned, but the port is not connectable."
    );
}
