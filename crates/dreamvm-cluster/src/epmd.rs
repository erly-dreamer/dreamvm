//! EPMD ownership for a distributed DREAM node.
//!
//! A runtime can borrow an existing EPMD daemon or host one on a thread of its
//! own. [`EpmdLease`] records which choice was made and keeps an embedded
//! daemon alive until the distributed node shuts down. The lease owns no VM,
//! scheduler, or process-global configuration, so separate local VMs can use
//! separate private EPMD instances.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use erly_epmd::tokio::{EpmdHost, EpmdHostError};
use tokio::sync::oneshot;

/// How a runtime obtains the EPMD service used for node registration and
/// discovery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EpmdStrategy {
    /// Reuse a reachable daemon, or host one when the address is unused.
    #[default]
    Auto,
    /// Always host EPMD in this process, binding every interface of the
    /// address's family at the address's port, as OTP's epmd does without
    /// `-address`.
    Embedded,
    /// Always host EPMD in this process, listening on exactly the configured
    /// address and nowhere else. Never probes or borrows a daemon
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
    /// This lease owns an in-process EPMD daemon.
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
/// An embedded daemon runs on a thread of its own with a private Tokio
/// runtime, so releasing the lease never depends on the caller's runtime.
/// Dropping the lease stops the daemon and waits, bounded, until its listening
/// port is released; an immediate rebind of the port succeeds even on a
/// current-thread runtime. [`Self::shutdown`] does the same wait without
/// blocking the caller's runtime.
#[must_use = "keep the EPMD lease alive while distributed nodes use it"]
pub struct EpmdLease {
    address: SocketAddr,
    ownership: EpmdOwnership,
    shutdown: Option<oneshot::Sender<()>>,
    /// Signaled once the daemon thread has dropped its listener and runtime.
    released: Option<ReleaseGate>,
}

type ReleaseGate = Arc<(Mutex<bool>, Condvar)>;

struct ReleaseSignal(ReleaseGate);

impl Drop for ReleaseSignal {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *done = true;
        cv.notify_all();
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<EpmdLease>();
};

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
    /// Cancelling startup releases a partially bound host before the future is
    /// dropped. Once this future returns, the lease owns the serving thread.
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
    /// keep the serving thread alive until shutdown. A bind failure is a typed
    /// [`EpmdStartError::Bind`] naming `address`.
    async fn hosted(
        bind_address: SocketAddr,
        mut address: SocketAddr,
    ) -> Result<Self, EpmdStartError> {
        let (shutdown, stopped) = oneshot::channel();
        let (bound_tx, bound_rx) = oneshot::channel();
        let released: ReleaseGate = Arc::new((Mutex::new(false), Condvar::new()));
        let released_signal = ReleaseSignal(Arc::clone(&released));
        std::thread::Builder::new()
            .name("dreamvm-epmd".to_owned())
            .spawn(move || serve_embedded(bind_address, stopped, bound_tx, released_signal))
            .map_err(|source| EpmdStartError::Bind {
                address,
                source: EpmdHostError::Bind {
                    addr: bind_address,
                    source,
                },
            })?;
        // The lease exists before the bind is awaited, so cancelling this
        // future drops it and releases the daemon synchronously.
        let mut lease = Self {
            address,
            ownership: EpmdOwnership::Embedded,
            shutdown: Some(shutdown),
            released: Some(released),
        };
        let bound = bound_rx.await.unwrap_or_else(|_| {
            Err(EpmdHostError::Bind {
                addr: bind_address,
                source: std::io::Error::other("the embedded EPMD thread ended before binding"),
            })
        });
        match bound {
            Ok(local) => {
                address.set_port(local.port());
                lease.address = address;
                Ok(lease)
            }
            Err(source @ EpmdHostError::LocalAddress { .. }) => {
                Err(EpmdStartError::LocalAddress { source })
            }
            Err(source) => Err(EpmdStartError::Bind { address, source }),
        }
    }

    fn external(address: SocketAddr) -> Self {
        Self {
            address,
            ownership: EpmdOwnership::External,
            shutdown: None,
            released: None,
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

    /// Signal an embedded daemon and wait for it to release the port.
    /// External leases return immediately.
    ///
    /// # Cancellation
    ///
    /// Once polled, shutdown signals the daemon before waiting for it. If the
    /// caller is cancelled during that wait, the daemon still releases the
    /// listener on its own thread.
    pub async fn shutdown(mut self) {
        self.signal_shutdown();
        if let Some(released) = self.released.take() {
            let _ = tokio::task::spawn_blocking(move || await_release(&released)).await;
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
        if let Some(released) = self.released.take() {
            await_release(&released);
        }
    }
}

/// The longest a lease waits for its daemon thread to release the listener.
/// Teardown only drops sockets, so this bounds a wedged thread, not normal use.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// Blocks until the daemon thread has dropped its listener, or the timeout.
fn await_release(released: &ReleaseGate) {
    let deadline = Instant::now() + RELEASE_TIMEOUT;
    let (lock, cv) = &**released;
    let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
    while !*done {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let (guard, timeout) = cv
            .wait_timeout(done, remaining)
            .unwrap_or_else(PoisonError::into_inner);
        done = guard;
        if timeout.timed_out() {
            break;
        }
    }
}

/// The embedded daemon's thread: bind, report the bound address, then serve
/// until `stopped` fires. The listener and every accepted connection are
/// dropped with the runtime before `released` signals completion.
fn serve_embedded(
    bind_address: SocketAddr,
    stopped: oneshot::Receiver<()>,
    bound: oneshot::Sender<Result<SocketAddr, EpmdHostError>>,
    released: ReleaseSignal,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(source) => {
            let _ = bound.send(Err(EpmdHostError::Bind {
                addr: bind_address,
                source,
            }));
            return;
        }
    };
    runtime.block_on(async move {
        let host = match EpmdHost::bind(bind_address).await {
            Ok(host) => host,
            Err(error) => {
                let _ = bound.send(Err(error));
                return;
            }
        };
        match host.local_addr() {
            Ok(local) => {
                let _ = bound.send(Ok(local));
            }
            Err(error) => {
                let _ = bound.send(Err(error));
                return;
            }
        }
        tokio::select! {
            _ = stopped => {}
            result = host.serve() => {
                if let Err(error) = result {
                    tracing::warn!(%error, "embedded EPMD stopped unexpectedly");
                }
            }
        }
    });
    drop(runtime);
    drop(released);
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

    /// A cancelled or dropped start must hand the port back before it returns,
    /// on a runtime that cannot run a background teardown while the caller
    /// blocks.
    #[tokio::test(flavor = "current_thread")]
    async fn dropping_a_lease_releases_its_port_for_an_immediate_rebind() {
        let first = EpmdLease::start(
            EpmdStrategy::Private,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .await
        .expect("start embedded EPMD");
        let address = first.address();
        drop(first);

        let second = EpmdLease::start(EpmdStrategy::Private, address)
            .await
            .expect("the port is free as soon as the dropped lease returns");
        assert_eq!(second.address(), address);
        second.shutdown().await;
    }

    /// Cancelling `start` between spawning the daemon and its bind report
    /// still releases the port before the future is gone.
    #[tokio::test(flavor = "current_thread")]
    async fn cancelling_start_releases_the_port_for_an_immediate_retry() {
        let probe = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("reserve a port");
        let address = probe.local_addr().expect("probe address");
        drop(probe);

        let mut start = Box::pin(EpmdLease::start(EpmdStrategy::Private, address));
        // One poll spawns the daemon thread; the bind report is not awaited.
        let _ = poll_once(&mut start);
        drop(start);

        let retry = EpmdLease::start(EpmdStrategy::Private, address)
            .await
            .expect("an immediate retry on the same port must not hit AddrInUse");
        retry.shutdown().await;
    }

    /// Polls `future` once with a no-op waker.
    fn poll_once<F: std::future::Future + Unpin>(future: &mut F) -> std::task::Poll<F::Output> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::pin::Pin::new(future).poll(&mut context)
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
