//! Test-only harness for rizer's real-OTP integration tests.
//!
//! This crate exists exclusively to consolidate the boilerplate that
//! every `tests/realotp.rs` file in the workspace was duplicating:
//! locating a free TCP port pair, spawning an ephemeral `epmd`,
//! spawning an `erl` node pinned to that EPMD instance, polling EPMD
//! until the node has registered (replacing a fixed
//! `thread::sleep(800ms)` that five crates copied), and tearing the
//! processes down on `Drop`.
//!
//! See `docs/crates/rizer-otp-harness.md` for scope, behavioural
//! guarantees, and the consumer migration plan.
//!
//! # Example
//!
//! ```no_run
//! use rizer_otp_harness::{OtpFixture, OtpNodeSpec};
//!
//! let spec = OtpNodeSpec::new("mytest");
//! let fixture = match OtpFixture::start(&spec) {
//!     Some(f) => f,
//!     None => return, // toolchain unavailable; skip the test.
//! };
//! let _opts = fixture.connect_options();
//! let _peer = fixture.peer_node_name();
//! ```

use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use rizer_etf::Term;
use rizer_rpc::{LocalCaller, Rpc, Status};

// Serialise fixture start across threads within the same test binary.
//
// `free_port()` has a TOCTOU window: the port is released between the
// TcpListener::bind probe and the subsequent epmd/erl bind. When several
// tests start their OtpFixtures concurrently, two probes can observe the
// same port, causing EPMD bind conflicts or node drops during handshake.
// Holding this lock for the duration of OtpFixture::start eliminates the
// race at the cost of serialising fixture creation (startup is ~100ms; the
// overhead is negligible compared to the test run time).
static FIXTURE_START_LOCK: Mutex<()> = Mutex::new(());

use rizer_app_runtime_live::AppRuntimeLive;
use rizer_epmd_blocking::PortResponse;
use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{AddressFamily, ConnectOptions, DistConnection};
use rizer_symbols::NodeName;

#[cfg(feature = "mock")]
pub mod mock;

/// The OTP major-release prefix the mise.toml-pinned toolchain
/// reports via `erlang:system_info(otp_release)`.
///
/// Consumers that need to assert "remote BEAM matches the pinned
/// toolchain" in a realotp suite do
/// `assert!(s.starts_with(EXPECTED_OTP_RELEASE))`. The constant lives
/// here so the assertion does not duplicate the literal across six
/// crates' realotp tests; bump it in lock-step with `mise.toml`'s
/// `erlang` entry.
pub const EXPECTED_OTP_RELEASE: &str = "28";

/// Convenience accessor for [`EXPECTED_OTP_RELEASE`].
///
/// Returns the same string the constant carries. Exposed as a function
/// for symmetry with future variants (e.g. a per-crate override) and so
/// `use rizer_otp_harness::expected_otp_release;` lets test code read
/// naturally as `assert!(s.starts_with(expected_otp_release()));`.
pub fn expected_otp_release() -> &'static str {
    EXPECTED_OTP_RELEASE
}

const DEFAULT_COOKIE: &str = "rizer_testcookie";
const DEFAULT_EVAL: &str = "timer:sleep(infinity).";
const DEFAULT_READINESS_TIMEOUT: Duration = Duration::from_secs(5);
const READINESS_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Returns a free localhost TCP port. The kernel picks the port by binding
/// to port 0; the listener is dropped immediately after reading the
/// assigned port. Under parallel `cargo test` two threads can pick the same
/// port in the window between the drop and the subsequent bind -- retrying
/// with a fresh bind on collision reduces but does not eliminate the race.
///
/// If 16 attempts all fail to yield an `Ok` addr the function panics; in
/// practice this cannot happen on a healthy machine.
pub fn free_port() -> u16 {
    for _ in 0..16 {
        if let Ok(l) = TcpListener::bind(("127.0.0.1", 0))
            && let Ok(addr) = l.local_addr()
        {
            return addr.port();
        }
    }
    panic!("free_port: failed to obtain a free port after 16 attempts");
}

/// Probes whether `epmd` is on PATH. Prints a `mise install` hint to
/// stderr when it is not, so the realotp test output explains why a
/// suite skipped itself.
///
/// The output check tolerates non-zero exit codes that still emit to
/// stdout/stderr: some OTP `epmd -version` builds exit non-zero while
/// printing the version banner. "Spawn succeeded and *something*
/// arrived" is the practical "epmd is here" signal.
pub fn epmd_available() -> bool {
    match Command::new("epmd").arg("-version").output() {
        Ok(out) => out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty(),
        Err(_) => {
            eprintln!("hint: `epmd` not found on PATH; install OTP via `mise install`");
            false
        }
    }
}

/// Probes whether `erl` is on PATH. Prints a `mise install` hint when
/// it is not.
pub fn erl_available() -> bool {
    match Command::new("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("halt().")
        .output()
    {
        Ok(_) => true,
        Err(_) => {
            eprintln!("hint: `erl` not found on PATH; install OTP via `mise install`");
            false
        }
    }
}

/// Ephemeral `epmd -daemon -port <port>` child. Killed via
/// `epmd -kill` plus `Child::kill` on `Drop`.
pub struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    /// Spawn `epmd -daemon -port <port>`. Returns `None` if the spawn
    /// itself fails (e.g. `epmd` not on PATH). The caller is expected
    /// to follow up with [`poll_epmd_for_node`] (or any equivalent
    /// EPMD round trip) to confirm the daemon is listening; this
    /// constructor does not block on readiness.
    pub fn start(port: u16) -> Option<Self> {
        let child = Command::new("epmd")
            .arg("-daemon")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        Some(Self { child, port })
    }

    /// The port this epmd instance is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = Command::new("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Ephemeral `erl` child. Killed via `Child::kill` on `Drop`.
pub struct OtpNodeGuard {
    child: Child,
}

impl Drop for OtpNodeGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Specification for the BEAM node `OtpFixture::start` boots.
#[derive(Debug, Clone)]
pub struct OtpNodeSpec {
    /// Short name (without `@host`); the node registers as
    /// `<short_name>@127.0.0.1`.
    pub short_name: String,
    /// Cookie used by both peers. Default: `rizer_testcookie`.
    pub cookie: String,
    /// Erlang expression passed via `-eval`. Default:
    /// `"timer:sleep(infinity)."`.
    pub eval: String,
    /// Maximum wall-clock budget for the post-spawn EPMD readiness
    /// probe. Default: 5 seconds.
    pub readiness_timeout: Duration,
    /// `-kernel net_ticktime <secs>` for the peer node. `None` means
    /// leave OTP's default (60s). Tests run alongside the full
    /// workspace can starve a peer of CPU long enough that 60s isn't
    /// enough; a longer value buys headroom. Typical stress-tolerant
    /// value: 300 (5 minutes).
    pub net_ticktime: Option<u32>,
}

impl OtpNodeSpec {
    /// Build a spec with the given short name and the defaults for
    /// every other field.
    pub fn new(short_name: impl Into<String>) -> Self {
        Self {
            short_name: short_name.into(),
            cookie: DEFAULT_COOKIE.to_string(),
            eval: DEFAULT_EVAL.to_string(),
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            net_ticktime: None,
        }
    }

    /// Override the cookie.
    pub fn cookie(mut self, c: impl Into<String>) -> Self {
        self.cookie = c.into();
        self
    }

    /// Override the `-eval` expression. Use this for tests that need
    /// the spawned node to drive workload (e.g. `rizer-trace-live`'s
    /// `lists:seq/2` loop).
    pub fn eval(mut self, e: impl Into<String>) -> Self {
        self.eval = e.into();
        self
    }

    /// Override the readiness-probe budget.
    pub fn readiness_timeout(mut self, d: Duration) -> Self {
        self.readiness_timeout = d;
        self
    }

    /// Override the peer node's `-kernel net_ticktime` (seconds). Use
    /// a longer value (e.g. 300) when running alongside the workspace
    /// test suite to avoid the peer being declared down due to
    /// scheduler starvation rather than real failure.
    pub fn net_ticktime(mut self, secs: u32) -> Self {
        self.net_ticktime = Some(secs);
        self
    }
}

/// A booted-and-ready epmd + erl pair.
///
/// Field order is load-bearing: Rust drops fields top-to-bottom, so
/// `_node` is declared first to ensure the `erl` child is killed
/// before the `epmd` daemon. This matches the historical per-crate
/// guard ordering and keeps the dist port alive while the node
/// shuts down.
pub struct OtpFixture {
    _node: OtpNodeGuard,
    _epmd: EpmdGuard,
    epmd_port: u16,
    node_name: String,
    cookie: String,
    peer_node_name: NodeName,
}

impl OtpFixture {
    /// Boot epmd + erl per `spec`. Returns `None` when:
    /// - `epmd` or `erl` are not on PATH (CI without OTP installed),
    /// - the `epmd` daemon fails to spawn,
    /// - the `erl` child fails to spawn,
    /// - the EPMD readiness probe times out within
    ///   `spec.readiness_timeout`.
    ///
    /// All four shapes are handled by skipping the test (the historic
    /// realotp behaviour) rather than panicking.
    pub fn start(spec: &OtpNodeSpec) -> Option<Self> {
        if !epmd_available() || !erl_available() {
            return None;
        }
        let _guard = FIXTURE_START_LOCK
            .lock()
            .expect("FIXTURE_START_LOCK poisoned");
        let epmd_port = free_port();
        let dist_port = free_port();
        let epmd = EpmdGuard::start(epmd_port)?;
        let node_name = format!("{}@127.0.0.1", spec.short_name);

        // ERL_EPMD_PORT is read by erlexec.c's add_epmd_port() and injected
        // as -epmd_port automatically; passing the flag explicitly alongside
        // the env var is redundant.
        let mut cmd = Command::new("erl");
        cmd.env("ERL_EPMD_PORT", epmd_port.to_string())
            .arg("-name")
            .arg(&node_name)
            .arg("-setcookie")
            .arg(&spec.cookie)
            .arg("-noshell")
            .arg("-noinput")
            .arg("-kernel")
            .arg("inet_dist_listen_min")
            .arg(dist_port.to_string())
            .arg("-kernel")
            .arg("inet_dist_listen_max")
            .arg(dist_port.to_string());
        if let Some(secs) = spec.net_ticktime {
            cmd.arg("-kernel").arg("net_ticktime").arg(secs.to_string());
        }
        let erl_child = cmd.arg("-eval").arg(&spec.eval).spawn().ok()?;
        let node_guard = OtpNodeGuard { child: erl_child };

        if !poll_epmd_for_node(epmd_port, &spec.short_name, spec.readiness_timeout) {
            // node failed to register; node_guard's Drop kills erl,
            // epmd's Drop kills the daemon.
            eprintln!(
                "rizer-otp-harness: node `{}` did not register with epmd \
                 within {:?}; skipping",
                spec.short_name, spec.readiness_timeout,
            );
            return None;
        }

        let peer_node_name = match NodeName::parse(&node_name) {
            Ok(n) => n,
            Err(e) => {
                eprintln!(
                    "rizer-otp-harness: invalid node name `{node_name}`: {e}; \
                     check that short_name does not contain `@`; skipping"
                );
                return None;
            }
        };
        let fixture = Self {
            _node: node_guard,
            _epmd: epmd,
            epmd_port,
            node_name,
            cookie: spec.cookie.clone(),
            peer_node_name,
        };

        // EPMD readiness confirms net_kernel is listening, but the
        // application_controller's running set is populated slightly
        // later in the OTP boot sequence. The fresh-connection
        // NodeDown / RpcTimeout flakes that surface under
        // workspace-parallel test load almost always trace back to this
        // gap: a test connects, fires its first RPC, and the peer
        // hasn't finished promoting kernel/stdlib to running.
        //
        // Gating fixture creation on kernel + stdlib readiness here
        // means every consumer benefits automatically. The wait runs
        // on a transient connection that we discard before returning,
        // so the test gets a fresh connection against an already-ready
        // peer.
        if !fixture.wait_for_applications(&["kernel", "stdlib"], spec.readiness_timeout) {
            eprintln!(
                "rizer-otp-harness: node `{}` did not promote kernel + stdlib \
                 to application_controller running set within {:?}; skipping",
                spec.short_name, spec.readiness_timeout,
            );
            return None;
        }
        Some(fixture)
    }

    /// The port the harness's `epmd` is listening on.
    pub fn epmd_port(&self) -> u16 {
        self.epmd_port
    }

    /// Full node name, e.g. `processinfotest@127.0.0.1`.
    pub fn node_name(&self) -> &str {
        &self.node_name
    }

    /// The cookie shared between both peers.
    pub fn cookie(&self) -> &str {
        &self.cookie
    }

    /// Default `ConnectOptions` pointing at this fixture's EPMD /
    /// dist pair, with 5-second connect / read / write timeouts.
    pub fn connect_options(&self) -> ConnectOptions {
        ConnectOptions {
            epmd: rizer_epmd_blocking::ConnectOptions {
                port: self.epmd_port,
                address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                address_family: AddressFamily::V4,
                connect_timeout: Duration::from_secs(5),
                read_timeout: Duration::from_secs(5),
                write_timeout: Duration::from_secs(5),
            },
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            address_family: AddressFamily::V4,
            connect_timeout: Duration::from_secs(10),
            ..Default::default()
        }
    }

    /// `HandshakeIdentity` for a local-side initiator with the given
    /// short name and creation = 1.
    pub fn local_identity(&self, local_short_name: &str) -> HandshakeIdentity {
        let local_node = NodeName::parse(&format!("{local_short_name}@127.0.0.1"))
            .expect("local short name must form a valid NodeName");
        HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default())
    }

    /// Parsed `NodeName` for the spawned peer.
    pub fn peer_node_name(&self) -> NodeName {
        self.peer_node_name.clone()
    }

    /// Block until `application:which_applications/0` on the peer reports
    /// every app named in `required` as running, or `budget` elapses.
    ///
    /// Opens one connection, polls at 50ms cadence, and only reconnects
    /// when `which_applications` returns an error (NodeDown or I/O
    /// failure). The connect attempt uses a 1-second timeout so a
    /// failing peer cannot burn more than ~1s per attempt rather than
    /// the full 10s `connect_timeout` from `connect_options()`.
    /// Returns `true` once all names appear; `false` on budget exhaustion.
    ///
    /// Use this before any test that exercises application BIFs to close
    /// the application_controller boot race: the EPMD readiness probe in
    /// [`OtpFixture::start`] confirms the dist port is open (net_kernel up),
    /// but `kernel` and `stdlib` are added to the running set slightly later
    /// in the OTP boot sequence.
    pub fn wait_for_applications(&self, required: &[&str], budget: Duration) -> bool {
        let local = self.local_identity("harness_appwait");
        let peer = self.peer_node_name();
        let deadline = Instant::now() + budget;

        // Build a tight-timeout variant of the default options so that a
        // single failed connect does not burn more than 1s of the budget.
        let mut opts = self.connect_options();
        opts.connect_timeout = Duration::from_secs(1);

        // Outer loop: (re)connect, then hand off to the inner polling loop.
        // We reconnect only when the inner loop surfaces a connection error,
        // rather than reconnecting on every poll iteration.
        loop {
            if Instant::now() >= deadline {
                return false;
            }
            let mut live = match AppRuntimeLive::connect(&local, &peer, &self.cookie, &opts) {
                Ok(l) => l,
                Err(_) => {
                    thread::sleep(READINESS_POLL_INTERVAL);
                    continue;
                }
            };

            // Inner loop: poll the open connection until apps appear, the
            // connection drops, or the deadline elapses.
            loop {
                match live.which_applications() {
                    Ok(apps) => {
                        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
                        if required.iter().all(|r| names.contains(r)) {
                            return true;
                        }
                    }
                    Err(_) => {
                        // Connection lost. Sleep before reconnecting to avoid
                        // tight-spinning against a hammering peer.
                        thread::sleep(READINESS_POLL_INTERVAL);
                        break; // back to outer loop to reconnect.
                    }
                }
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(READINESS_POLL_INTERVAL);
            }
        }
    }

    /// Wait until `name` is registered on the peer node, or `budget` elapses.
    ///
    /// Polls `erlang:whereis(Name)` via a fresh dist connection. Returns
    /// `true` once whereis returns a Pid (any pid -- the name is registered);
    /// returns `false` if the budget exhausts.
    ///
    /// Companion to [`wait_for_applications`]: that one waits for OTP
    /// applications (`application:which_applications/0`); this waits for
    /// arbitrary registered process names, which is the synchronization
    /// point tests need when their peer-node setup uses `-eval` (e.g.
    /// `dbg:tracer(), register(tracer_ready, self()), timer:sleep(infinity)`).
    /// OTP runs `-eval` AFTER net_kernel accepts dist connections, so a
    /// `connect_live_with_retry`'s `probe()` sentinel does not confirm that
    /// `-eval` has executed -- this helper closes that gap.
    ///
    /// Use a test-controlled sentinel atom (e.g. `tracer_ready`) rather than
    /// polling for an internal-state atom (e.g. `dbg`) so the test does not
    /// compete with the peer's own teardown of the internal state.
    ///
    /// [`wait_for_applications`]: OtpFixture::wait_for_applications
    pub fn wait_for_registered_name(&self, name: &str, budget: Duration) -> bool {
        use rizer_symbols::Atom;

        let deadline = Instant::now() + budget;
        let mut opts = self.connect_options();
        opts.connect_timeout = Duration::from_secs(1);

        let name_atom = match Atom::from_utf8(name.as_bytes()) {
            Ok(a) => a,
            Err(_) => return false,
        };
        let args = Term::List {
            elements: vec![Term::Atom(name_atom)],
            tail: Box::new(Term::Nil),
        };

        loop {
            if Instant::now() >= deadline {
                return false;
            }
            let local_id = self.local_identity("harness_regwait");
            let local_node = local_id.node_name.clone();
            let peer = self.peer_node_name();
            let mut conn =
                match rizer_erldist_blocking::connect(&local_id, &peer, self.cookie(), &opts) {
                    Ok(c) => c,
                    Err(_) => {
                        thread::sleep(READINESS_POLL_INTERVAL);
                        continue;
                    }
                };
            let local_caller = match LocalCaller::try_from_raw(local_node, 1) {
                Some(lc) => lc,
                None => return false,
            };
            let mut rpc = Rpc::new(local_caller, false);
            let erlang_atom = Atom::from_utf8(b"erlang").expect("static atom");
            let whereis_atom = Atom::from_utf8(b"whereis").expect("static atom");
            let (pending_id, msg) = rpc.call(erlang_atom, whereis_atom, args.clone());
            if DistConnection::send(&mut conn, msg).is_err() {
                thread::sleep(READINESS_POLL_INTERVAL);
                continue;
            }
            // Poll for the reply, tolerating transient timeouts.
            let poll_deadline = (Instant::now() + Duration::from_secs(1)).min(deadline);
            loop {
                let now = Instant::now();
                if now >= poll_deadline {
                    break; // reconnect
                }
                let remaining = poll_deadline.saturating_duration_since(now);
                let events = match DistConnection::poll(
                    &mut conn,
                    remaining.min(Duration::from_millis(200)),
                ) {
                    Ok(v) => v,
                    Err(_) => break, // reconnect
                };
                for ev in &events {
                    rpc.on_event(ev);
                }
                match rpc.poll(pending_id) {
                    Status::Ready(reply) => {
                        // whereis returns a Pid when registered, `undefined` otherwise.
                        return matches!(reply, Term::Pid(_));
                    }
                    Status::Pending => continue,
                    Status::Unknown => break, // reconnect
                }
            }
            thread::sleep(READINESS_POLL_INTERVAL);
        }
    }
}

// ---------------------------------------------------------------------------
// Sentinel-RPC retry helper for fresh-connection NodeDown race
// ---------------------------------------------------------------------------

/// Result of a sentinel probe in [`OtpFixture::connect_live_with_retry`].
#[derive(Debug)]
pub enum SentinelStep {
    /// The peer is ready; return the live to the caller.
    Ready,
    /// A known transient (peer still booting, fresh-connection NodeDown,
    /// RpcTimeout). The helper drops the live and reconnects.
    Transient,
    /// A non-recoverable error. The helper panics with the message;
    /// retrying would mask a real bug.
    Fatal(String),
}

impl OtpFixture {
    /// Open a `-live` connection that has already round-tripped a sentinel
    /// RPC, retrying through transient NodeDown / RpcTimeout / connect
    /// errors until the sentinel returns [`SentinelStep::Ready`] or `budget`
    /// elapses.
    ///
    /// This is the helper that retires the fresh-connection NodeDown race
    /// flagged in `plan.md`: even after `OtpFixture::start`'s auto-
    /// readiness gate, a brand-new dist channel can hit NodeDown on its
    /// first RPC under workspace-parallel load (the gate probe runs on a
    /// transient connection that is dropped before the test's own
    /// connection is opened). By baking the sentinel into the helper, the
    /// returned live has already proven itself with one round-trip.
    ///
    /// `connect` builds the live from handshake identity / peer / cookie /
    /// options; `None` means "treat this connect attempt as transient"
    /// (cookie mismatches and other permanent failures should be surfaced
    /// via `panic!` inside the closure, not by returning `None`).
    /// `sentinel` issues one minimal RPC -- something cheap and
    /// idempotent like `info()` or `nodename()` -- and classifies the
    /// result.
    ///
    /// Returns `None` only when the budget elapses before a `Ready`
    /// sentinel; the typical caller follows this with `.expect("warmed
    /// <Foo>Live within Nm")`.
    pub fn connect_live_with_retry<L, C, S>(
        &self,
        client_name: &str,
        budget: Duration,
        mut connect: C,
        mut sentinel: S,
    ) -> Option<L>
    where
        C: FnMut(&HandshakeIdentity, &NodeName, &str, &ConnectOptions) -> Option<L>,
        S: FnMut(&mut L) -> SentinelStep,
    {
        let deadline = Instant::now() + budget;
        // Tight connect_timeout so a single bad attempt does not burn more
        // than ~1s of the budget. Mirrors `wait_for_applications`.
        let mut opts = self.connect_options();
        opts.connect_timeout = Duration::from_secs(1);

        loop {
            if Instant::now() >= deadline {
                return None;
            }
            let local = self.local_identity(client_name);
            let peer = self.peer_node_name();
            let mut live = match connect(&local, &peer, &self.cookie, &opts) {
                Some(l) => l,
                None => {
                    thread::sleep(READINESS_POLL_INTERVAL);
                    continue;
                }
            };

            match sentinel(&mut live) {
                SentinelStep::Ready => return Some(live),
                SentinelStep::Transient => {
                    drop(live);
                    thread::sleep(READINESS_POLL_INTERVAL);
                }
                SentinelStep::Fatal(msg) => {
                    panic!("connect_live_with_retry sentinel fatal: {msg}");
                }
            }
        }
    }
}

/// Poll EPMD on `epmd_port` for `short_name` registration with a
/// fixed 50ms cadence until either `Found` or `deadline` elapses.
/// Returns `true` once the node is registered, `false` on timeout.
///
/// Transient errors (node not yet registered, connection refused
/// while epmd is still binding, OS-level read/write timeouts) are
/// retried. Persistent failures (unresolvable host, protocol decode
/// error, unexpected connection closure) abort the loop immediately
/// and return `false` after logging; continuing to poll a broken
/// endpoint wastes the entire readiness budget.
fn poll_epmd_for_node(epmd_port: u16, short_name: &str, deadline: Duration) -> bool {
    use rizer_epmd_blocking::EpmdBlockingError;

    let opts = rizer_epmd_blocking::ConnectOptions {
        port: epmd_port,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(1),
        read_timeout: Duration::from_secs(1),
        write_timeout: Duration::from_secs(1),
    };
    let start = Instant::now();
    loop {
        match rizer_epmd_blocking::port_please(short_name, "127.0.0.1", &opts) {
            Ok(PortResponse::Found(_)) => return true,
            // Node not yet registered -- transient; keep polling.
            Ok(PortResponse::NotFound { .. }) => {}
            // TCP connect refused: epmd is still binding its socket.
            Err(EpmdBlockingError::Connect { source: ref e, .. })
                if e.kind() == std::io::ErrorKind::ConnectionRefused =>
            {
                // transient
            }
            // OS-level read/write timeouts: epmd is slow but present.
            Err(EpmdBlockingError::Timeout { .. }) => {
                // transient
            }
            Err(EpmdBlockingError::Read { ref source })
            | Err(EpmdBlockingError::Write { ref source })
                if source.kind() == std::io::ErrorKind::WouldBlock
                    || source.kind() == std::io::ErrorKind::TimedOut =>
            {
                // transient
            }
            // Anything else (Resolve, NoAddress, Decode, Closed, …) is
            // persistent; abort immediately rather than burning the full
            // readiness budget against a dead endpoint.
            Err(e) => {
                eprintln!(
                    "rizer-otp-harness: persistent EPMD error for `{short_name}`: {e}; \
                     aborting readiness poll"
                );
                return false;
            }
        }
        if start.elapsed() >= deadline {
            return false;
        }
        thread::sleep(READINESS_POLL_INTERVAL);
    }
}

// ---------------------------------------------------------------------------
// Generic polling helper for realotp boot-race waits
// ---------------------------------------------------------------------------

/// One step of a [`poll_until`] iteration.
pub enum PollStep<T> {
    /// Probe succeeded; return `T` from `poll_until` as `Ok(T)`.
    Found(T),
    /// Probe is not yet ready (a transient empty / not-found / known-
    /// retryable error). Sleep one tick and try again.
    NotYet,
    /// Probe hit a non-recoverable error. Abort the loop; `poll_until`
    /// returns `Err(message)`.
    Fatal(String),
}

/// Poll `probe` at 50ms cadence until it returns
/// [`PollStep::Found`], the budget elapses, or it returns
/// [`PollStep::Fatal`].
///
/// Designed for realotp tests that need to wait out a boot race
/// between EPMD port registration and the peer's `-eval` boot
/// expression finishing its setup work (registering a name in
/// `global`, starting `pg`, etc.). The probe closure encapsulates
/// the per-test "are we there yet?" check and the error-vs-retry
/// classification; this helper provides the timing and the
/// fatal-vs-transient dispatch.
///
/// Returns `Ok(t)` on `Found(t)`. Returns `Err(msg)` on `Fatal(msg)`
/// or on budget exhaustion (with a formatted deadline message).
/// Callers typically `unwrap_or_else(|m| panic!("..."))` to fail
/// the test with context.
///
/// Example:
///
/// ```ignore
/// use rizer_otp_harness::{PollStep, poll_until};
/// poll_until(
///     || match live.registered_names() {
///         Ok(names) if names.iter().any(|n| matches!(n, Term::Atom(a) if a.as_str() == "my_name")) => {
///             PollStep::Found(())
///         }
///         Ok(_) => PollStep::NotYet,
///         Err(GlobalLiveError::UnexpectedReply { .. }) => PollStep::NotYet,
///         Err(e) => PollStep::Fatal(format!("{e:?}")),
///     },
///     Duration::from_secs(5),
/// )
/// .unwrap_or_else(|msg| panic!("wait_for_my_name: {msg}"));
/// ```
pub fn poll_until<T>(
    mut probe: impl FnMut() -> PollStep<T>,
    budget: Duration,
) -> Result<T, String> {
    let deadline = Instant::now() + budget;
    loop {
        match probe() {
            PollStep::Found(t) => return Ok(t),
            PollStep::NotYet => {}
            PollStep::Fatal(msg) => return Err(msg),
        }
        if Instant::now() >= deadline {
            return Err(format!("poll_until exceeded budget {budget:?}"));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Retry a fallible operation a fixed number of times with a delay
/// between attempts. The classifier decides which errors are
/// retry-worthy.
///
/// Designed for the recurring "fresh dist connect + first RPC
/// transiently fails because the peer's net_kernel is still cleaning
/// up the previous connection" race that surfaces in realotp tests as
/// the consumer's `Rpc(Unknown)` / `NodeDown` error variant. The
/// classifier returns `true` for transients we want to retry past;
/// any other error short-circuits as `Err`. Two data points so far:
/// `rizer-anchor`'s install (multi-RPC install on a fresh connection)
/// and the ets-table-existence probe (single RPC on a fresh
/// connection); both surface the same race differently because the
/// crate-specific error types wrap it differently.
///
/// `delay` is applied before every attempt after the first. Returns
/// the final error if all attempts fail; returns the success value
/// on the first attempt that succeeds.
pub fn try_with_retry<T, E, F, C>(
    attempts: u32,
    delay: Duration,
    classifier: C,
    mut op: F,
) -> Result<T, E>
where
    F: FnMut() -> Result<T, E>,
    C: Fn(&E) -> bool,
{
    let attempts = attempts.max(1);
    let mut last_err: Option<E> = None;
    for attempt in 0..attempts {
        if attempt > 0 {
            thread::sleep(delay);
        }
        match op() {
            Ok(t) => return Ok(t),
            Err(e) if attempt + 1 < attempts && classifier(&e) => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.expect("attempts >= 1 guarantees at least one error if we reached here"))
}

/// Retry `op` until `predicate(&result)` is true OR `deadline` is reached.
///
/// Returns the last result produced by `op` -- the caller asserts on its shape.
/// Unlike [`poll_until`] which returns `Result<T, String>` and loses the
/// partial result on timeout, this primitive returns the value type directly
/// so the caller can inspect partial-success state (e.g. how many of N peers
/// responded before the deadline).
///
/// `sleep_between` is applied before every attempt after the first. The
/// deadline is checked AFTER each attempt -- meaning at least one attempt
/// always runs, and the deadline bounds total elapsed time, not per-attempt
/// time.
///
/// Use this when:
///   - The operation produces a structured result (e.g. `FleetResult`) whose
///     partial state the test needs to inspect on timeout.
///   - The success condition is "good enough" rather than "no error" -- e.g.
///     "at least N peers responded" vs "the call succeeded."
///
/// For binary success/failure with a clear `Result` shape, prefer
/// [`try_with_retry`].
///
/// # Example
///
/// ```ignore
/// use std::time::{Duration, Instant};
/// use rizer_otp_harness::retry_until_threshold;
///
/// let deadline = Instant::now() + Duration::from_secs(30);
/// let result = retry_until_threshold(
///     deadline,
///     Duration::from_millis(300),
///     || run_fleet_survey(&mut pool),
///     |r| r.success_count() >= 3,
/// );
/// assert_eq!(result.success_count(), 3, "3 successes expected");
/// ```
pub fn retry_until_threshold<R, F, P>(
    deadline: Instant,
    sleep_between: Duration,
    mut op: F,
    predicate: P,
) -> R
where
    F: FnMut() -> R,
    P: Fn(&R) -> bool,
{
    loop {
        let r = op();
        if predicate(&r) || Instant::now() >= deadline {
            return r;
        }
        thread::sleep(sleep_between);
    }
}
