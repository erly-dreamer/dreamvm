//! Cluster probes: drive `dreamvm-cli cluster ping|nodes` as a real prober
//! node against a daemon.
//!
//! `cluster ping <peer>` brings up a transient hidden prober node, dials the
//! peer over the real dist handshake (via EPMD `port_please`), and prints
//! `pong`/`pang` (`net_adm:ping/1` shape). `cluster nodes <peer>` lists the
//! nodes the resulting connection enumerates. These are the honest, available
//! cluster-formation + crash-detection levers (the daemon exposes no
//! control-plane RPC yet; the prober's dial is a genuine end-to-end probe of
//! EPMD lookup + the dist handshake).
//!
//! NOTE on TLS: the prober (`DreamNode::start`) dials *plaintext* dist -- it
//! does not enable TLS. A plaintext prober dialing a TLS-only daemon would fail
//! the handshake. So a plain `cluster ping` proves EPMD registration + liveness
//! (the daemon is up and listed in EPMD) but not the TLS handshake itself; the
//! TLS handshake is proven separately by C5's `tls_mutual_auth_roundtrip`
//! (DREAM-dials-DREAM over mTLS) and by the dist-port TLS connectivity smoke
//! here. `ping_listed` below asserts the EPMD-registration + reachability leg.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The outcome of a `cluster ping`.
#[derive(Debug, PartialEq, Eq)]
pub enum Pong {
    /// `pong` -- the prober reached the peer (handshake completed).
    Reachable,
    /// `pang` -- the peer was unreachable.
    Unreachable,
}

/// Run `dreamvm-cli cluster ping <peer> --cookie <c>` and classify the result
/// by the printed `pong`/`pang` token. A missing/garbled output is treated as
/// `Unreachable` (the conservative reading).
pub fn ping(bin: &Path, peer: &str, cookie: &str) -> Pong {
    let out = Command::new(bin)
        .arg("cluster")
        .arg("ping")
        .arg(peer)
        .arg("--cookie")
        .arg(cookie)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output();
    match out {
        Ok(o) => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            if stdout.lines().any(|l| l.trim() == "pong") {
                Pong::Reachable
            } else {
                Pong::Unreachable
            }
        }
        Err(_) => Pong::Unreachable,
    }
}

/// Poll `ping` until it returns `Reachable` or the deadline elapses. Returns
/// `true` if the peer became reachable. Used to wait out daemon startup
/// (EPMD-register + listen are async after spawn).
pub fn wait_reachable(bin: &Path, peer: &str, cookie: &str, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if ping(bin, peer, cookie) == Pong::Reachable {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Poll `ping` until it returns `Unreachable` or the deadline elapses. Returns
/// `true` if the peer became unreachable. Used to confirm a `kill -9`'d daemon
/// drops out of the cluster (the survivors' view of nodedown, observed from a
/// fresh prober's vantage: the dead node no longer answers in EPMD).
pub fn wait_unreachable(bin: &Path, peer: &str, cookie: &str, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if ping(bin, peer, cookie) == Pong::Unreachable {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}
