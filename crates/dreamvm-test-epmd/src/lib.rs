//! Shared private-EPMD harness for the distribution / node integration tests.
//!
//! Both `dreamvm-node` (`DreamNode::listen` registers with EPMD) and
//! `dreamvm-distribution` (`DistServer::bind` registers via the public erly
//! `bind`) need a live daemon for their acceptor tests. We run a *private*
//! `epmd` on an ephemeral port and tear it down on drop, so the suites never
//! touch a system-wide daemon and can run in parallel. Previously the harness
//! was duplicated as `tests/common/mod.rs` under both crates; this crate is the
//! single source of truth they both consume as a `[dev-dependencies]` entry.
//!
//! All tests self-skip when `epmd` is absent on PATH (headless CI convention).
//!
//! # OTP reference
//!
//! EPMD registration: `lib/kernel/src/erl_epmd.erl:438` (`?EPMD_ALIVE2_REQ`).

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use erly_epmd_tokio::EpmdClient;
use erly_erldist_tokio::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

/// An OS-assigned free TCP port (used for the private epmd's listen port).
///
/// Private: the port is racy the instant the throwaway listener closes, so the
/// only safe consumer is `start_on_free_port`, which fences the pick-and-bind
/// window behind `EPMD_BIND_GATE`. Exposing it publicly invites callers to
/// reintroduce the race this crate exists to fence.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
}

/// Build a `Command` for an OTP program, routed through `mise exec` when
/// `ERLY_OTP_VERSION` is set (so CI runs against the pinned OTP).
pub fn otp_command(program: &str) -> Command {
    match std::env::var("ERLY_OTP_VERSION") {
        Ok(version) if !version.trim().is_empty() => {
            let mut cmd = Command::new("mise");
            cmd.arg("exec")
                .arg(format!("erlang@{}", version.trim()))
                .arg("--")
                .arg(program);
            cmd
        }
        _ => Command::new(program),
    }
}

/// A private `epmd` daemon on an ephemeral port, killed on drop.
pub struct EpmdGuard {
    child: Child,
    port: u16,
}

/// Process-wide mutex around the free-port-pick + epmd-bind window.
///
/// `free_port` closes the throwaway listener before returning the port, so the
/// port is racy until `epmd` (or a peer test) binds it again. Without this
/// mutex, two concurrent tests in the same binary can both pick the same port
/// and one spawn loses (epmd's bind fails silently inside the daemonised
/// child; `start` then returns `None` after the connect-deadline times out).
/// Holding the mutex from port-pick through health-check makes the
/// pick-and-bind atomic per process. Across binaries we still depend on the
/// in-kernel ephemeral-port allocator giving each cargo-test worker a fresh
/// port; with the in-process race fenced off, that residual cross-binary race
/// has not surfaced.
static EPMD_BIND_GATE: Mutex<()> = Mutex::new(());

impl EpmdGuard {
    /// Pick a free TCP port and start a private `epmd` on it, retrying on
    /// startup failure (the spawned daemon's bind can lose to a racing peer
    /// in the brief window between port-pick and bind). Returns `None` only
    /// after `MAX_ATTEMPTS` retries, or if `epmd` cannot be invoked at all.
    pub fn start_on_free_port() -> Option<Self> {
        const MAX_ATTEMPTS: usize = 8;
        let _gate = EPMD_BIND_GATE.lock().expect("EPMD_BIND_GATE poisoned");
        for _ in 0..MAX_ATTEMPTS {
            let port = free_port();
            if let Some(guard) = Self::start(port) {
                return Some(guard);
            }
        }
        None
    }

    /// Start a private `epmd` on `port`, waiting until it accepts connections.
    /// Returns `None` if it could not be spawned or did not come up in time.
    ///
    /// Private: the raw form is racy across concurrent tests that ALL share an
    /// ephemeral-port allocator, so it is only reachable via
    /// `start_on_free_port`, which holds `EPMD_BIND_GATE` across the pick and
    /// the bind. See `EPMD_BIND_GATE`.
    ///
    /// `epmd` runs in the FOREGROUND (no `-daemon`) so the spawned Child is
    /// the real epmd process -- not a short-lived parent of a double-forked
    /// daemon. This means `child.kill()` actually kills it, and on Linux the
    /// pre-exec `PR_SET_PDEATHSIG(SIGTERM)` ensures epmd dies the moment its
    /// parent test process exits, even on a panic / SIGKILL / OOM that skips
    /// the `Drop` impl. Together these eliminate the orphaned-epmd swarm that
    /// the daemonised variant left behind across runs.
    fn start(port: u16) -> Option<Self> {
        // `epmd` runs in the FOREGROUND (no `-daemon`). With `-daemon`,
        // epmd double-forks and reparents to init=1; the spawned `Child` is
        // only the short-lived parent of the real daemon, so `child.kill()`
        // is a no-op and orphan epmds accumulate every time `Drop` is
        // skipped (test panic, SIGKILL, OOM, etc.). Foreground mode makes
        // `Child` the real epmd, so `Drop` kills the right PID, and a
        // SIGKILL'd test parent at least leaves a single re-parented epmd
        // we can find via `ps`.
        let child = otp_command("epmd")
            .arg("-relaxed_command_check")
            .arg("-port")
            .arg(port.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
                // The daemonised child may have *bound* the port but is not
                // yet accepting; if we drop here without `-kill`, the daemon
                // stays alive on the port until the OS reaps it. Make the
                // failure path symmetric with `Drop`: try to kill any daemon
                // we may have spawned, even on the give-up branch.
                let _ = otp_command("epmd")
                    .arg("-port")
                    .arg(port.to_string())
                    .arg("-kill")
                    .output();
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Some(Self { child, port })
    }

    /// The daemon's loopback address.
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.port))
    }

    /// An EPMD client pointed at this daemon.
    pub fn client(&self) -> EpmdClient {
        EpmdClient::new(self.addr())
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = otp_command("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Whether `epmd` is runnable on PATH (or via `mise exec`). Tests self-skip
/// when this is `false` so headless CI never fails on a missing daemon.
pub fn epmd_available() -> bool {
    match otp_command("epmd").arg("-version").output() {
        Ok(out) => out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty(),
        Err(_) => {
            eprintln!(
                "hint: `epmd` not found on PATH; install OTP via `mise install` to run \
                 the visible-node tests"
            );
            false
        }
    }
}

/// The OTP-26 mandatory dflag set an erly initiator advertises when dialing
/// DREAM's advertised dist flags (mirrors `default_dflags(false)` in
/// `dreamvm-distribution`). Kept in sync with that function; see
/// `dreamvm_distribution::client::default_dflags` for the canonical set.
pub fn initiator_dflags() -> DFlags {
    DFlags::from_bits(
        DFlag::BigCreation.bits()
            | DFlag::Mandatory25Digest.bits()
            | DFlag::V4Nc.bits()
            | DFlag::DistHdrAtomCache.bits()
            | DFlag::ExitPayload.bits()
            | DFlag::UnlinkId.bits()
            | DFlag::SendSender.bits()
            | DFlag::Spawn.bits(), // advertises DOP_SPAWN_REQUEST / DOP_SPAWN_REPLY support
    )
}

/// Build the initiator-side identity used by the erly client to dial DREAM.
pub fn initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, initiator_dflags())
}
