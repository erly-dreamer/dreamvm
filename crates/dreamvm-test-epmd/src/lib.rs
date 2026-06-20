//! Shared in-process EPMD harness for the distribution / node integration tests.
//!
//! Both `dreamvm-node` (`DreamNode::listen` registers with EPMD) and
//! `dreamvm-distribution` (`DistServer::bind` registers via the public erly
//! `bind`) need a live daemon for their acceptor tests. We run the erly-owned
//! EPMD daemon ([`erly_epmd_host_tokio::EpmdHost`]) *in process* on an ephemeral
//! port and tear it down on drop, so the suites never touch a system-wide daemon
//! and can run in parallel. Previously the harness shelled out to the external
//! OTP `epmd` binary; the in-process daemon removes that dependency entirely
//! (epmd is now always available, so the old self-skip is gone).
//!
//! The in-process daemon speaks the real EPMD protocol (ALIVE2_REQ register,
//! PORT_PLEASE2_REQ, NAMES_REQ) and honours EPMD's unregister-on-connection-close
//! semantics (`epmd_srv.c:615-635`), so DREAM nodes that register via
//! `erly_epmd_tokio::EpmdClient` against this daemon's [`EpmdGuard::addr`] behave
//! exactly as they would against C `epmd` -- the client registration lifecycle is
//! unchanged.
//!
//! # OTP reference
//!
//! EPMD registration: `lib/kernel/src/erl_epmd.erl:438` (`?EPMD_ALIVE2_REQ`).

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc;
use std::thread::JoinHandle;

use erly_epmd_host_tokio::EpmdHost;
use erly_epmd_tokio::EpmdClient;
use erly_erldist_tokio::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;
use tokio::sync::oneshot;

/// A private in-process EPMD daemon on an ephemeral loopback port, shut down on
/// drop.
///
/// The daemon runs on its own dedicated current-thread tokio runtime, so the
/// guard is constructible and droppable from any context -- a plain `#[test]`,
/// a `#[tokio::test]`, anywhere -- without colliding with (or requiring) the
/// caller's runtime.
pub struct EpmdGuard {
    addr: SocketAddr,
    /// Fires the daemon's shutdown; `Some` until `Drop` takes it.
    shutdown: Option<oneshot::Sender<()>>,
    /// The runtime thread; joined on `Drop` after shutdown is signalled.
    thread: Option<JoinHandle<()>>,
}

impl EpmdGuard {
    /// Bind the in-process EPMD daemon to an OS-assigned ephemeral loopback port
    /// and start serving.
    ///
    /// Returns `Some` once the daemon is bound and its accept loop is running.
    /// The `Option` return is retained for source-compatibility with the call
    /// sites (which previously skipped on `None`); the in-process daemon binds
    /// `127.0.0.1:0` directly, so binding only fails on a genuine OS error, in
    /// which case the test should fail rather than silently skip -- callers now
    /// `expect`/`unwrap` instead of skipping.
    pub fn start_on_free_port() -> Option<Self> {
        Some(Self::start())
    }

    /// Bind the in-process EPMD daemon to an OS-assigned ephemeral loopback port
    /// and start serving. Panics if the daemon cannot bind (a genuine OS
    /// failure, not a missing-toolchain skip).
    pub fn start() -> Self {
        // The daemon's TcpListener::bind and accept loop need a tokio runtime.
        // Give the guard its own current-thread runtime on a dedicated thread so
        // it works identically whether the caller is sync or already inside a
        // #[tokio::test] runtime (block_on cannot nest, hence the own thread).
        // A std mpsc (not a tokio oneshot) carries the bound address back: its
        // recv() is a plain OS block, safe to call even from inside a
        // #[tokio::test] runtime, where tokio's own blocking_recv would panic.
        let (addr_tx, addr_rx) = mpsc::channel::<std::io::Result<SocketAddr>>();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let thread = std::thread::Builder::new()
            .name("dream-test-epmd".to_owned())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build test-epmd runtime");
                rt.block_on(async move {
                    let bind_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
                    let host = match EpmdHost::bind(bind_addr).await {
                        Ok(host) => host,
                        Err(err) => {
                            let _ = addr_tx
                                .send(Err(std::io::Error::other(format!("epmd bind: {err}"))));
                            return;
                        }
                    };
                    let local = match host.local_addr() {
                        Ok(addr) => addr,
                        Err(err) => {
                            let _ = addr_tx.send(Err(std::io::Error::other(format!(
                                "epmd local_addr: {err}"
                            ))));
                            return;
                        }
                    };
                    if addr_tx.send(Ok(local)).is_err() {
                        // The constructor went away before we reported the addr;
                        // nothing to serve for.
                        return;
                    }
                    // Serve until the guard is dropped (shutdown fires) or an
                    // honoured KILL_REQ stops the daemon. Dropping the runtime
                    // when this returns aborts any in-flight connection tasks.
                    tokio::select! {
                        _ = shutdown_rx => {}
                        res = host.serve() => {
                            if let Err(err) = res {
                                eprintln!("dream-test-epmd serve ended: {err}");
                            }
                        }
                    }
                });
            })
            .expect("spawn test-epmd thread");

        let addr = addr_rx
            .recv()
            .expect("test-epmd thread dropped before reporting its bound address")
            .expect("in-process EPMD daemon failed to bind a loopback port");

        Self {
            addr,
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
        }
    }

    /// The daemon's loopback address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// An EPMD client pointed at this daemon.
    pub fn client(&self) -> EpmdClient {
        EpmdClient::new(self.addr)
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        // Signal the serve loop to stop, then join the runtime thread so the
        // bound port is released before the next test reuses an ephemeral port.
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The dflag set an erly initiator advertises when dialing DREAM's acceptor,
/// modelling a normal (VISIBLE) OTP node. Mirrors the *visible* arm of
/// `dreamvm_distribution::client::default_dflags(true)`; kept in sync with that
/// function (see it for the canonical set).
///
/// `DFLAG_PUBLISHED` is load-bearing: a node negotiates as VISIBLE only when
/// BOTH peers advertise it (`negotiated_flags` is the AND of both sides). A
/// normal node must publish so that a plain `net_kernel:monitor_nodes(true)`
/// subscriber -- which OTP filters to VISIBLE peers only -- receives this
/// peer's nodeup/nodedown. Omitting it made a "normal" test node negotiate as
/// HIDDEN, which the OTP-faithful `monitor_nodes` `node_type` filter correctly
/// drops (see `dreamvm_process::NodeTypeOpt::admits`). Tests that specifically
/// model a hidden node should construct their own flags without this bit.
pub fn initiator_dflags() -> DFlags {
    DFlags::from_bits(
        DFlag::BigCreation.bits()
            | DFlag::Mandatory25Digest.bits()
            | DFlag::V4Nc.bits()
            | DFlag::DistHdrAtomCache.bits()
            | DFlag::ExitPayload.bits()
            | DFlag::UnlinkId.bits()
            | DFlag::SendSender.bits()
            | DFlag::Spawn.bits() // advertises DOP_SPAWN_REQUEST / DOP_SPAWN_REPLY support
            | DFlag::Published.bits(), // a normal node is VISIBLE (negotiates DFLAG_PUBLISHED)
    )
}

/// Build the initiator-side identity used by the erly client to dial DREAM.
pub fn initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, initiator_dflags())
}
