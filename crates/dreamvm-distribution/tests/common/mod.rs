//! Shared private-EPMD harness for the distribution integration tests.
//!
//! Since v0.5 C2, `DistServer::bind` registers with EPMD (the public erly
//! `bind`), so the acceptor tests need a live daemon. We run a *private* `epmd`
//! on an ephemeral port and tear it down on drop, so the suite never touches a
//! system-wide daemon and can run in parallel. The C2 review flagged the
//! per-file duplication of this harness; this module is the single copy the
//! distribution crate's tests (`loopback_acceptor`, `epmd_visible_node`) share.
//!
//! All tests self-skip when `epmd` is absent on PATH (headless CI convention).
//!
//! # OTP reference
//!
//! EPMD registration: `lib/kernel/src/erl_epmd.erl:438` (`?EPMD_ALIVE2_REQ`).

// Not every test binary uses every item; silence dead-code per-binary warnings.
#![allow(dead_code)]

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use erly_epmd_tokio::EpmdClient;
use erly_erldist_tokio::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

/// An OS-assigned free TCP port (used for the private epmd's listen port).
pub fn free_port() -> u16 {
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

impl EpmdGuard {
    /// Start a private `epmd` on `port`, waiting until it accepts connections.
    /// Returns `None` if it could not be spawned or did not come up in time.
    pub fn start(port: u16) -> Option<Self> {
        let child = otp_command("epmd")
            .arg("-daemon")
            .arg("-relaxed_command_check")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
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
/// DREAM's acceptor (mirrors `default_dflags(false)` in `client.rs`).
pub fn initiator_dflags() -> DFlags {
    DFlags::from_bits(
        DFlag::BigCreation.bits()
            | DFlag::Mandatory25Digest.bits()
            | DFlag::V4Nc.bits()
            | DFlag::DistHdrAtomCache.bits()
            | DFlag::ExitPayload.bits()
            | DFlag::UnlinkId.bits()
            | DFlag::SendSender.bits(),
    )
}

/// Build the initiator-side identity used by the erly client to dial DREAM.
pub fn initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, initiator_dflags())
}
