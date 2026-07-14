//! EPMD ownership for a distributed DREAM node.
//!
//! A runtime can borrow an existing EPMD daemon or host one in its Tokio
//! runtime. [`EpmdLease`] records which choice was made and keeps an embedded
//! daemon alive until the distributed node shuts down. The lease owns no VM,
//! scheduler, or process-global configuration, so separate local VMs can use
//! separate private EPMD instances.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use erly_epmd_host_tokio::EpmdHost;
use tokio::sync::oneshot;

/// How a runtime obtains the EPMD service used for node registration and
/// discovery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EpmdStrategy {
    /// Reuse a reachable daemon, or host one when the address is unused.
    #[default]
    Auto,
    /// Always host EPMD in the current Tokio runtime.
    Embedded,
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
        source: erly_epmd_host_tokio::EpmdHostError,
    },
    /// The embedded host bound successfully but could not report its address.
    #[error("could not read embedded EPMD address: {source}")]
    LocalAddress {
        /// The EPMD host failure.
        #[source]
        source: erly_epmd_host_tokio::EpmdHostError,
    },
}

/// EPMD service ownership for one runtime composition.
///
/// Create a lease before constructing [`crate::DreamNode`], then pass
/// [`Self::address`] to [`crate::DreamNode::with_epmd`]. An embedded lease must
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
    /// Embedded mode listens on all IPv4 interfaces when `address` is IPv4,
    /// matching OTP's local EPMD behavior. The returned registration address
    /// retains the configured IP and uses the actual bound port, which matters
    /// when port `0` requests an ephemeral private EPMD.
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
        if strategy == EpmdStrategy::External {
            return Ok(Self::external(address));
        }
        if strategy == EpmdStrategy::Auto && epmd_reachable(address).await {
            return Ok(Self::external(address));
        }

        let bind_address = match address.ip() {
            IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), address.port()),
            IpAddr::V6(_) => {
                SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), address.port())
            }
        };
        let host = match EpmdHost::bind(bind_address).await {
            Ok(host) => host,
            Err(source) => {
                if strategy == EpmdStrategy::Auto && epmd_reachable(address).await {
                    return Ok(Self::external(address));
                }
                return Err(EpmdStartError::Bind { address, source });
            }
        };
        let bound = host
            .local_addr()
            .map_err(|source| EpmdStartError::LocalAddress { source })?;
        let address = SocketAddr::new(address.ip(), bound.port());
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

async fn epmd_reachable(address: SocketAddr) -> bool {
    tokio::time::timeout(
        Duration::from_millis(250),
        tokio::net::TcpStream::connect(address),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}

#[cfg(test)]
mod tests {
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
        borrowed.shutdown().await;
        owner.shutdown().await;
    }
}
