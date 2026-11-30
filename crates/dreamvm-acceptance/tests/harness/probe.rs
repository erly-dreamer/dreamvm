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

/// The outcome of a `cluster ping`.
#[derive(Debug, PartialEq, Eq)]
pub enum Pong {
    /// `pong`: the prober reached the peer (handshake completed).
    Reachable,
    /// `pang` with the runtime-exception exit class: the prober ran and
    /// reported the peer unreachable.
    Unreachable,
    /// The prober could not be run, or printed neither `pong` nor `pang`.
    Failed(String),
}

/// Run `dreamvm-cli cluster ping <peer> --cookie <c> --epmd-address <a>` and
/// classify the result. `pong` with a successful exit is `Reachable`; `pang`
/// with the runtime-exception exit class (1) is `Unreachable`. A prober that
/// cannot run, a usage error that still prints `pang`, or output of neither
/// kind is `Failed`: it says nothing about the peer.
pub fn ping(bin: &Path, peer: &str, cookie: &str, epmd_address: &str) -> Pong {
    let out = Command::new(bin)
        .arg("cluster")
        .arg("ping")
        .arg(peer)
        .arg("--cookie")
        .arg(cookie)
        .arg("--epmd-address")
        .arg(epmd_address)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output();
    match out {
        Ok(o) => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            let says = |token: &str| stdout.lines().any(|l| l.trim() == token);
            match (says("pong"), says("pang"), o.status.code()) {
                (true, false, Some(0)) => Pong::Reachable,
                (false, true, Some(1)) => Pong::Unreachable,
                _ => Pong::Failed(format!("exit {:?}, stdout {stdout:?}", o.status.code())),
            }
        }
        Err(e) => Pong::Failed(format!("could not run the prober: {e}")),
    }
}
