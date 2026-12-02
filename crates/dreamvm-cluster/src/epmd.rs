//! EPMD ownership for a distributed DREAM node.
//!
//! A runtime can borrow an existing EPMD daemon or host one in its Tokio
//! runtime. [`EpmdLease`] records which choice was made and keeps an embedded
//! daemon alive until the distributed node shuts down. The lease owns no VM,
//! scheduler, or process-global configuration, so separate local VMs can use
//! separate private EPMD instances.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use erly_epmd::tokio::EpmdHost;
use tokio::sync::oneshot;

/// How a runtime obtains the EPMD service used for node registration and
/// discovery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EpmdStrategy {
    /// Reuse a reachable daemon, or host one when the address is unused.
    #[default]
    Auto,
    /// Always host EPMD in the current Tokio runtime, binding every interface
    /// of the address's family at the address's port, as OTP's epmd does
    /// without `-address`.
    Embedded,
    /// Always host EPMD in the current Tokio runtime, listening on exactly the
    /// configured address and nowhere else. Never probes or borrows a daemon
    /// that answers there. `127.0.0.1` with port `0` gives a daemon that only
    /// this host can reach, on a port no other daemon uses; [`EpmdLease::address`]
    /// reports the bound port. OTP's `epmd -address 127.0.0.1 -port P` is the
    /// equivalent.
    Private,
    /// Use a separately managed daemon without probing or hosting it.
    External,
}

/// Who owns the EPMD service behind an [`EpmdLease`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpmdOwnership {
    /// This lease owns an in-process EPMD task.
    Embedded,
    /// Another process or runtime owns EPMD.
    External,
}

/// Why DREAM could not prepare an EPMD service.
#[derive(Debug, thiserror::Error)]
pub enum EpmdStartError {
    /// The embedded host could not bind its listener.
    #[error("could not bind embedded EPMD for {address}: {source}")]
    Bind {
        /// The address nodes would use for registration and discovery.
        address: SocketAddr,
        /// The EPMD host failure.
        #[source]
        source: erly_epmd::tokio::EpmdHostError,
    },
    /// The embedded host bound successfully but could not report its address.
    #[error("could not read embedded EPMD address: {source}")]
    LocalAddress {
        /// The EPMD host failure.
        #[source]
        source: erly_epmd::tokio::EpmdHostError,
    },
}

/// EPMD service ownership for one runtime composition.
///
/// Create a lease before constructing [`crate::CoreDreamNode`], then pass
/// [`Self::address`] to [`crate::CoreDreamNode::with_epmd`]. An embedded lease must
/// remain alive for as long as nodes register through it.
///
/// Dropping the lease signals an embedded daemon to stop. Call
/// [`Self::shutdown`] when shutdown must wait until the listening port is
/// released.
#[must_use = "keep the EPMD lease alive while distributed nodes use it"]
pub struct EpmdLease {
    address: SocketAddr,
    ownership: EpmdOwnership,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl std::fmt::Debug for EpmdLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EpmdLease")
            .field("address", &self.address)
            .field("ownership", &self.ownership)
            .finish_non_exhaustive()
    }
}

impl EpmdLease {
    /// Prepare EPMD at `address` according to `strategy`.
    ///
    /// Embedded mode listens on all interfaces of `address`'s family at its
    /// port, matching OTP's local EPMD behavior; Private mode listens on
    /// exactly `address` and never probes. Both retain the configured IP and
    /// use the actual bound port as the returned registration address, which
    /// matters when port `0` requests an ephemeral private EPMD.
    ///
    /// Auto mode probes the configured address for 250 ms. A successful probe
    /// returns an external lease. Otherwise DREAM tries to bind an embedded
    /// host. If another process wins that race, DREAM re-probes before deciding
    /// whether the bind failure is safe to treat as an external daemon.
    ///
    /// # Errors
    ///
    /// Returns [`EpmdStartError`] when an embedded service cannot bind or
    /// report its listening address. External mode defers reachability errors
    /// to the node registration or lookup which uses the service.
    ///
    /// # Cancellation
    ///
    /// Cancelling startup releases a partially bound host. Once this future
    /// returns, the lease owns the serving task.
    pub async fn start(
        strategy: EpmdStrategy,
        address: SocketAddr,
    ) -> Result<Self, EpmdStartError> {
        match strategy {
            EpmdStrategy::External => Ok(Self::external(address)),
            EpmdStrategy::Auto => {
                if epmd_reachable(address).await {
                    return Ok(Self::external(address));
                }
                match Self::hosted(Self::all_interfaces(address), address).await {
                    Err(EpmdStartError::Bind { address, source }) => {
                        if epmd_reachable(address).await {
                            Ok(Self::external(address))
                        } else {
                            Err(EpmdStartError::Bind { address, source })
                        }
                    }
                    other => other,
                }
            }
            EpmdStrategy::Embedded => Self::hosted(Self::all_interfaces(address), address).await,
            EpmdStrategy::Private => Self::hosted(address, address).await,
        }
    }

    /// The bind address `Embedded` and `Auto`'s embedded fallback use: every
    /// interface of the address's family, at its port, matching OTP's local
    /// EPMD behavior. `Private` binds the configured address instead.
    fn all_interfaces(address: SocketAddr) -> SocketAddr {
        match address.ip() {
            IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), address.port()),
            IpAddr::V6(_) => {
                SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), address.port())
            }
        }
    }

    /// Bind an embedded host at `bind_address`, report it at `address`, and
    /// keep the serving task alive until shutdown. A bind failure is a typed
    /// [`EpmdStartError::Bind`] naming `address`.
    async fn hosted(
        bind_address: SocketAddr,
        mut address: SocketAddr,
    ) -> Result<Self, EpmdStartError> {
        let host = EpmdHost::bind(bind_address)
            .await
            .map_err(|source| EpmdStartError::Bind { address, source })?;
        let bound = host
            .local_addr()
            .map_err(|source| EpmdStartError::LocalAddress { source })?;
        address.set_port(bound.port());
        let (shutdown, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            tokio::select! {
                _ = stopped => {}
                result = host.serve() => {
                    if let Err(error) = result {
                        tracing::warn!(%error, "embedded EPMD stopped unexpectedly");
                    }
                }
            }
        });

        Ok(Self {
            address,
            ownership: EpmdOwnership::Embedded,
            shutdown: Some(shutdown),
            task: Some(task),
        })
    }

    fn external(address: SocketAddr) -> Self {
        Self {
            address,
            ownership: EpmdOwnership::External,
            shutdown: None,
            task: None,
        }
    }

    /// The address nodes use for EPMD registration and discovery.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Whether this lease owns EPMD or borrows it from another runtime.
    pub fn ownership(&self) -> EpmdOwnership {
        self.ownership
    }

    /// Signal an embedded daemon and wait for its task to release the port.
    /// External leases return immediately.
    ///
    /// # Cancellation
    ///
    /// Once polled, shutdown signals the daemon before waiting for it. If the
    /// caller is cancelled during that wait, the task still releases the
    /// listener in the background.
    pub async fn shutdown(mut self) {
        self.signal_shutdown();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }

    fn signal_shutdown(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

impl Drop for EpmdLease {
    fn drop(&mut self) {
        self.signal_shutdown();
    }
}

/// How long an `Auto` probe waits for a daemon to identify itself.
const PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Whether a live EPMD daemon answers at `address`.
///
/// A completed TCP connect is not evidence of EPMD: any service holding the
/// port accepts one, and `Auto` would then hand the node an address whose
/// registrations and lookups all fail with protocol errors instead of falling
/// back to an embedded daemon. The probe therefore speaks the protocol.
/// `names` cross-checks the port in the `NAMES_RESP` header against the port
/// that was dialled -- OTP applies the same guard through
/// `erl_epmd:get_epmd_port()` -- so a wrong-protocol listener is rejected
/// rather than adopted.
///
/// A port held by a service that accepts but never answers reads as
/// unreachable. The subsequent embedded bind then fails on the busy port and
/// surfaces `EpmdStartError::Bind`, which is the honest report.
async fn epmd_reachable(address: SocketAddr) -> bool {
    let client = erly_epmd::tokio::EpmdClient::new(address);
    tokio::time::timeout(PROBE_TIMEOUT, client.names())
        .await
        .is_ok_and(|result| result.is_ok())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn embedded_lease_uses_the_bound_ephemeral_port() {
        let requested = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let lease = EpmdLease::start(EpmdStrategy::Embedded, requested)
            .await
            .expect("start embedded EPMD");

        assert_eq!(lease.ownership(), EpmdOwnership::Embedded);
        assert_eq!(lease.address().ip(), requested.ip());
        assert_ne!(lease.address().port(), 0);
        lease.shutdown().await;
    }

    #[tokio::test]
    async fn auto_reuses_a_reachable_epmd() {
        let owner = EpmdLease::start(
            EpmdStrategy::Embedded,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .await
        .expect("start owner");
        let borrowed = EpmdLease::start(EpmdStrategy::Auto, owner.address())
            .await
            .expect("borrow reachable EPMD");

        assert_eq!(borrowed.ownership(), EpmdOwnership::External);
        assert_eq!(borrowed.address(), owner.address());
        let address = owner.address();
        borrowed.shutdown().await;
        assert!(
            tokio::net::TcpStream::connect(address).await.is_ok(),
            "shutting down a borrowed lease must leave the owner's daemon serving"
        );
        owner.shutdown().await;
        assert!(
            tokio::net::TcpStream::connect(address).await.is_err(),
            "shutting down the owning lease must release its listener"
        );
    }

    #[tokio::test]
    async fn private_lease_binds_the_given_loopback_address() {
        let requested = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let lease = EpmdLease::start(EpmdStrategy::Private, requested)
            .await
            .expect("start private EPMD");

        assert_eq!(lease.ownership(), EpmdOwnership::Embedded);
        assert_eq!(lease.address().ip(), requested.ip());
        assert_ne!(lease.address().port(), 0);
        lease.shutdown().await;
    }

    /// Private binds exactly the configured address. On Linux every address in
    /// `127.0.0.0/8` is loopback, so a listener on `127.0.0.1` does not answer
    /// at `127.0.0.2`, while `Embedded`'s all-interface bind does.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn private_listens_only_on_the_address_it_was_given() {
        let off_address =
            |port: u16| SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)), port);

        let private = EpmdLease::start(
            EpmdStrategy::Private,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .await
        .expect("start private EPMD");
        let refused = tokio::net::TcpStream::connect(off_address(private.address().port())).await;
        assert!(
            refused.is_err(),
            "a private EPMD must not answer off the address it was given"
        );
        private.shutdown().await;

        let embedded = EpmdLease::start(
            EpmdStrategy::Embedded,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .await
        .expect("start the embedded control");
        let accepted = tokio::net::TcpStream::connect(off_address(embedded.address().port())).await;
        assert!(
            accepted.is_ok(),
            "the embedded control must still bind every interface"
        );
        embedded.shutdown().await;
    }

    /// Private never probes and never borrows: a daemon already answering at
    /// the configured address is a bind conflict, not an external adoption.
    #[tokio::test]
    async fn private_never_probes_or_borrows_a_daemon_at_its_address() {
        let owner = EpmdLease::start(
            EpmdStrategy::Embedded,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .await
        .expect("start the owner daemon");

        let result = EpmdLease::start(EpmdStrategy::Private, owner.address()).await;
        assert!(
            matches!(result, Err(EpmdStartError::Bind { address, .. }) if address == owner.address()),
            "a live daemon at the address is a bind conflict for Private"
        );

        let decoy = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind the decoy listener");
        let decoy_address = decoy.local_addr().expect("decoy address");
        let accepted = Arc::new(AtomicUsize::new(0));
        let counting = Arc::clone(&accepted);
        // The task owns every accepted stream, so aborting it closes them.
        let serving = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = decoy.accept().await {
                counting.fetch_add(1, Ordering::SeqCst);
                held.push(stream);
            }
        });

        let result = EpmdLease::start(EpmdStrategy::Private, decoy_address).await;
        assert!(
            matches!(result, Err(EpmdStartError::Bind { address, .. }) if address == decoy_address),
            "a decoy holding the port is a bind conflict for Private"
        );
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            0,
            "Private must not dial the address it was given"
        );
        serving.abort();

        owner.shutdown().await;
    }

    /// A TCP service that is not EPMD must not be adopted as one.
    ///
    /// Accepting the connection is all a bare connect probe ever saw, and
    /// `Auto` would then hand every registration and lookup to a peer that
    /// cannot speak the protocol. The port is genuinely taken, so the embedded
    /// bind fails and the caller gets a typed `Bind` error naming the address.
    #[tokio::test]
    async fn auto_does_not_adopt_a_non_epmd_listener() {
        let decoy = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind the decoy service");
        let address = decoy.local_addr().expect("decoy address");
        // Accept and then say nothing: a plausible shape for an unrelated
        // service holding the port.
        let serving = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = decoy.accept().await {
                held.push(stream);
            }
        });

        let result = EpmdLease::start(EpmdStrategy::Auto, address).await;
        assert!(
            matches!(result, Err(EpmdStartError::Bind { address: a, .. }) if a == address),
            "a non-EPMD listener must not be reported as an external daemon"
        );

        serving.abort();
    }

    #[tokio::test]
    async fn hosted_ipv6_lease_preserves_flowinfo_and_scope_id() {
        use std::net::{Ipv6Addr, SocketAddrV6};

        let requested_v6 = SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0x1234, 1);
        let lease = EpmdLease::start(EpmdStrategy::Embedded, SocketAddr::V6(requested_v6))
            .await
            .expect("start embedded IPv6 EPMD");

        match lease.address() {
            SocketAddr::V6(reported) => {
                assert_eq!(*reported.ip(), Ipv6Addr::LOCALHOST);
                assert_ne!(reported.port(), 0);
                assert_eq!(reported.flowinfo(), 0x1234);
                assert_eq!(reported.scope_id(), 1);
            }
            other => panic!("expected SocketAddr::V6, got {other:?}"),
        }

        lease.shutdown().await;
    }
}
