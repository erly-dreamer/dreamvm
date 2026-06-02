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
use std::sync::Mutex;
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

/// Process-wide mutex around the free-port-pick + epmd-bind window.
///
/// Mirrors the fix in `dreamvm-node/tests/common/mod.rs`: `free_port`
/// returns a port after dropping its throwaway listener, leaving the port
/// racy until something rebinds it. Without serialisation, two concurrent
/// tests in the same binary can both pick the same port and one spawn
/// loses (epmd's bind fails silently inside the daemonised child; `start`
/// then returns `None` after the connect-deadline times out). Holding the
/// mutex through pick + health-check makes the window atomic per process.
static EPMD_BIND_GATE: Mutex<()> = Mutex::new(());

impl EpmdGuard {
    /// Pick a free port and start a private `epmd`, retrying on startup
    /// failure (a peer's bind can race the daemonised child's). Returns
    /// `None` only after `MAX_ATTEMPTS` retries.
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
    /// Callers picking the port via `free_port` should prefer
    /// `start_on_free_port` -- raw `start(port)` is racy across concurrent
    /// tests that share an ephemeral-port allocator.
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

// ---------------------------------------------------------------------------
// TLS cert harness (v0.5 C5)
// ---------------------------------------------------------------------------

use std::path::{Path, PathBuf};

/// A self-signed CA plus one CA-signed node cert/key, written to PEM files in a
/// throwaway temp dir (removed on drop). Used by the TLS-dist integration tests
/// so no cert bytes are committed: every run generates a fresh trust root via
/// `rcgen`.
///
/// The node cert carries `localhost` (SAN DNS) + `127.0.0.1` (SAN IP) so the
/// initiator's server-cert verification passes regardless of whether the peer
/// node name's host is `localhost` or `127.0.0.1` (the SNI is the host string
/// extracted from the `name@host` node name).
pub struct TlsCertFiles {
    dir: PathBuf,
    /// PEM path of the CA certificate (the trust anchor).
    pub ca_pem: PathBuf,
    /// PEM path of the node certificate (signed by the CA).
    pub cert_pem: PathBuf,
    /// PEM path of the node private key.
    pub key_pem: PathBuf,
}

impl TlsCertFiles {
    /// Generate a fresh CA + node cert/key and write them to a unique temp dir.
    ///
    /// `tag` disambiguates concurrent test temp dirs.
    pub fn generate(tag: &str) -> Self {
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256,
            SanType,
        };

        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
        let mut ca_params = CertificateParams::new(vec![]).expect("CA params");
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "DREAM Dist Test CA");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");

        let node_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("node key");
        let mut node_params =
            CertificateParams::new(vec!["localhost".to_owned()]).expect("node params");
        node_params
            .distinguished_name
            .push(DnType::CommonName, "localhost");
        node_params
            .subject_alt_names
            .push(SanType::IpAddress("127.0.0.1".parse().expect("valid IP")));
        let node_cert = node_params
            .signed_by(&node_key, &ca_cert, &ca_key)
            .expect("sign node cert");

        let dir = unique_temp_dir(tag);
        std::fs::create_dir_all(&dir).expect("create temp cert dir");
        let ca_pem = dir.join("ca.pem");
        let cert_pem = dir.join("cert.pem");
        let key_pem = dir.join("key.pem");
        std::fs::write(&ca_pem, ca_cert.pem()).expect("write ca pem");
        std::fs::write(&cert_pem, node_cert.pem()).expect("write cert pem");
        std::fs::write(&key_pem, node_key.serialize_pem()).expect("write key pem");

        Self {
            dir,
            ca_pem,
            cert_pem,
            key_pem,
        }
    }
}

impl Drop for TlsCertFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A unique temp dir path for the current process + a tag + a nanosecond stamp.
fn unique_temp_dir(tag: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "dreamvm-dist-tls-{tag}-{}-{stamp}",
        std::process::id()
    ))
}

/// Path helper: borrow the three PEM paths as `&Path` for `DistTlsConfig`.
pub fn pem_paths(c: &TlsCertFiles) -> (&Path, &Path, &Path) {
    (&c.cert_pem, &c.key_pem, &c.ca_pem)
}
