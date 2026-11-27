//! Real TLS client helpers for the harness.
//!
//! Two uses:
//!
//! 1. **Dist-TLS liveness** (`dist_tls_handshake_ok`): bring up a real DREAM
//!    TLS *initiator* (`DistClient::with_tls`) and dial a daemon by its
//!    EPMD-registered node name over mutual TLS. DREAM's acceptor performs the
//!    TLS handshake and the Erlang dist handshake as one atomic operation, so
//!    only a genuine DREAM (or OTP) initiator can complete it -- a raw TLS-only
//!    socket cannot. A successful `connect_peer` therefore proves the daemon is
//!    serving `-proto_dist inet_tls` end to end into the real process: EPMD
//!    `port_please` -> TLS handshake (mutual-auth, cert chains to the shared CA)
//!    -> dist handshake. This is C5's `tls_mutual_auth_roundtrip` pattern,
//!    carried across an OS-process boundary into the spawned daemon.
//!
//! 2. **Client-facing HTTPS connectivity** (`https_connect`): the G1b seam.
//!    A raw `tokio-rustls` client that opens a TLS connection to a node's
//!    client-facing HTTPS port (the Phoenix endpoint, once B1b boots it). Today
//!    the endpoint runs `server: false`, so nothing listens -- `https_connect`
//!    returns the connect error and the G1b test treats that as the documented
//!    "endpoint not yet serving" pending state rather than faking a mount.
//!
//! Both paths use the `ring` rustls provider (matching the dist-TLS stack) so
//! the harness and the VM agree on the crypto backend.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub use dreamvm_acceptance::ws::{https_client_config, open_tls};
use dreamvm_cluster::{CoreDreamNode, NodeTlsConfig};
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

/// Dial `peer_node` (an EPMD-registered daemon) as a real DREAM TLS initiator,
/// over mutual TLS configured against the shared CA. Returns `true` if the full
/// TLS + dist handshake completed -- the proof the daemon serves TLS dist.
///
/// `cert_pem` / `key_pem` are this initiator's client identity (any leaf that
/// chains to `ca_pem`; the harness reuses a node dist leaf). The initiator's
/// own node name is `dream_tls_probe@127.0.0.1`, a transient hidden node.
/// `epmd_port` is the harness's private EPMD port (#53), so the initiator's
/// `port_please` lookup hits the same daemon the nodes registered with.
pub async fn dist_tls_handshake_ok(
    peer_node: &str,
    epmd_port: u16,
    ca_pem: &Path,
    cert_pem: &Path,
    key_pem: &Path,
) -> bool {
    let tls = NodeTlsConfig::mutual_auth(cert_pem, key_pem, ca_pem);
    let epmd = std::net::SocketAddr::from(([127, 0, 0, 1], epmd_port));
    let probe_name = match erly_symbols::NodeName::parse("dream_tls_probe@127.0.0.1") {
        Ok(name) => name,
        Err(e) => {
            eprintln!("dist_tls_handshake_ok: invalid probe node name: {e}");
            return false;
        }
    };
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let nodes = Arc::new(NodeIdentityTable::new());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let client = match CoreDreamNode::start(probe_name, super::COOKIE, atoms, nodes, dir) {
        Ok(c) => c.with_visibility(false).with_epmd(epmd).with_tls(tls),
        Err(e) => {
            eprintln!("dist_tls_handshake_ok: building initiator failed: {e}");
            return false;
        }
    };
    let peer_name = match erly_symbols::NodeName::parse(peer_node) {
        Ok(name) => name,
        Err(e) => {
            eprintln!("dist_tls_handshake_ok: invalid peer node {peer_node:?}: {e}");
            return false;
        }
    };

    // The daemon's accept loop budgets a short window per tick for the whole
    // handshake, so a single dial may race the window. Retry a few times before
    // concluding the node is unreachable; a dead node fails every attempt
    // (EPMD `port_please` returns "not registered"), so retries do not mask a
    // genuine crash.
    let attempt = async {
        for i in 0..8u32 {
            match client.connect_node(&peer_name).await {
                Ok(true) => {
                    let _ = client.disconnect_node(&peer_name).await;
                    return true;
                }
                Ok(false) => {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
                Err(e) => {
                    if i + 1 == 8 {
                        eprintln!("dist_tls_handshake_ok: dialing {peer_node} failed: {e}");
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
            }
        }
        false
    };
    // 30s window so a parallel cluster test (the G1a Phase 6.1
    // endpoint-listens variant boots the full Phoenix supervision
    // tree on three daemons, dominating CPU + EPMD churn) does not
    // starve this dialer past the prior 15s budget. The dial itself
    // is fast under no load (sub-second); the budget protects against
    // contention, not steady-state latency.
    match tokio::time::timeout(Duration::from_secs(30), attempt).await {
        Ok(ok) => ok,
        Err(_) => {
            eprintln!("dist_tls_handshake_ok: dialing {peer_node} timed out");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// G1b client-facing HTTPS seam
// ---------------------------------------------------------------------------

/// G1b seam: attempt to open a TLS connection to a node's client-facing HTTPS
/// port. Returns `Ok(())` if the TLS handshake completed (the Phoenix endpoint
/// is serving over HTTPS), or `Err(reason)` otherwise.
///
/// Until B1b boots the Phoenix app, the endpoint runs `server: false` and
/// nothing listens on the HTTPS port, so this returns `Err`. The G1b test
/// records that as the documented pending state -- it does NOT fake a response.
/// Once B1b lands, flip the endpoint to `server: true`, fill the `https:` cert
/// block, and this helper begins returning `Ok`, at which point the HTTP /
/// WebSocket request leg can be layered on top of the established TLS stream.
pub async fn https_connect(
    port: u16,
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<(), String> {
    let attempt = async {
        let _stream = open_tls(port, ca_pem, client_cert, client_key).await?;
        Ok::<(), String>(())
    };
    match tokio::time::timeout(Duration::from_secs(5), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out connecting to HTTPS port".to_string()),
    }
}

/// Open a TLS connection to the daemon's HTTPS port offering an ALPN list, and
/// return the protocol the *server* selected (rustls `alpn_protocol()` on the
/// established connection). `None` means no ALPN protocol was negotiated.
///
/// This drives the server-side ALPN selection path end to end: the rustls
/// client offers `offer` (e.g. `["h2", "http/1.1"]`), DREAM's `ssl:listen`
/// (with `{alpn_preferred_protocols, [...]}` supplied by Bandit) selects the
/// first match, and the selected protocol comes back on the client socket.
/// A returned `Some(b"h2")` proves DREAM negotiated HTTP/2 over TLS.
pub async fn negotiated_alpn(
    port: u16,
    offer: &[&[u8]],
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<Option<Vec<u8>>, String> {
    let Some(base) = https_client_config(ca_pem, client_cert, client_key) else {
        return Err("could not build TLS client config".to_string());
    };
    // Clone the established config and graft the ALPN offer on. `ClientConfig`
    // does not expose a post-build mutator for `alpn_protocols` except via the
    // public field, so rebuild from the same roots/identity is unnecessary --
    // the field is `pub`.
    let mut config = (*base).clone();
    config.alpn_protocols = offer.iter().map(|p| p.to_vec()).collect();
    let connector = TlsConnector::from(Arc::new(config));
    let server_name =
        ServerName::try_from("localhost").map_err(|e| format!("bad server name: {e}"))?;
    let attempt = async {
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| format!("tcp connect: {e}"))?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("tls handshake: {e}"))?;
        let (_, conn) = tls.get_ref();
        Ok::<Option<Vec<u8>>, String>(conn.alpn_protocol().map(|p| p.to_vec()))
    };
    match tokio::time::timeout(Duration::from_secs(5), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out negotiating ALPN over HTTPS port".to_string()),
    }
}

// ---------------------------------------------------------------------------
// HTTP/1.1 + WebSocket over the established TLS stream
// ---------------------------------------------------------------------------
//
// Shared by every suite that includes the harness; each uses a subset.
#[allow(unused_imports)]
pub use dreamvm_acceptance::{
    https::{HttpResponse, https_get, ws_connect},
    ws::{WsClient, WsFrame, WsOpcode},
};
