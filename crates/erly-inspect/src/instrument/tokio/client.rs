//! `InstrumentTokioClient` connection type and async BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_instrument::{
    Allocations, Carriers, parse_allocations_term, parse_carriers_term,
};
use crate::deps::erly_rpc::{LocalCaller, Rpc, is_badrpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use crate::instrument::blocking::_internals::{encode_allocations_call, encode_carriers_call};
use crate::instrument::blocking::{AllocationsOptions, CarriersOptions};
use erly_etf::Term;
use erly_symbols::NodeName;

use crate::instrument::tokio::error::InstrumentTokioClientError;

/// An async connection to a remote BEAM node that snapshots allocator
/// instrumentation via `instrument:allocations/1` and
/// `instrument:carriers/1`.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed instrument query surface. Generic over the control-plane adapter so
/// tests can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`InstrumentTokioClient::connect`].
pub struct InstrumentTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, InstrumentTokioClientError>,
    PeerInfo,
);

impl InstrumentTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`]. A local identity
    /// with a zero creation is rejected with
    /// [`InstrumentTokioClientError::ZeroCreation`] before any network
    /// I/O.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, InstrumentTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(InstrumentTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(InstrumentTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> InstrumentTokioClient<A> {
    /// Build an `InstrumentTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke). Bypasses
    /// [`InstrumentTokioClient::connect`] when the caller already holds an
    /// authenticated `(adapter, rpc, peer_info)` triple, so several client
    /// types can chain on a single connection without re-running EPMD lookup
    /// and dist handshake. Also the entry point tests use to drive the
    /// lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`InstrumentTokioClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.1
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    /// Snapshot `instrument:allocations/1` per `opts`.
    ///
    /// Returns the same typed shape `erly_trace::instrument::parse_allocations_term`
    /// produces from a saved ETF blob. Surfaces the `{error, not_enabled}`
    /// BIF signal as [`InstrumentTokioClientError::NotEnabled`].
    pub async fn allocations(
        &self,
        opts: &AllocationsOptions,
    ) -> Result<Allocations, InstrumentTokioClientError> {
        let reply = self.0.run_rpc(encode_allocations_call(opts)).await?;
        check_not_enabled_or_unexpected(&reply, "instrument:allocations")?;
        parse_allocations_term(reply).map_err(|source| InstrumentTokioClientError::Decode {
            call: "instrument:allocations",
            source,
        })
    }

    /// Snapshot `instrument:carriers/1` per `opts`.
    ///
    /// Returns the same typed shape `erly_trace::instrument::parse_carriers_term`
    /// produces from a saved ETF blob. Surfaces the `{error, not_enabled}`
    /// signal as [`InstrumentTokioClientError::NotEnabled`].
    pub async fn carriers(
        &self,
        opts: &CarriersOptions,
    ) -> Result<Carriers, InstrumentTokioClientError> {
        let reply = self.0.run_rpc(encode_carriers_call(opts)).await?;
        check_not_enabled_or_unexpected(&reply, "instrument:carriers")?;
        parse_carriers_term(reply).map_err(|source| InstrumentTokioClientError::Decode {
            call: "instrument:carriers",
            source,
        })
    }
}

// ---------------------------------------------------------------------------
// Reply pre-flight check
// ---------------------------------------------------------------------------

/// Check a reply term for `{error, not_enabled}` or unexpected shape
/// before handing it to `erly_trace::instrument`'s parser.
///
/// Mirrors the blocking sibling's `check_not_enabled_or_unexpected`.
fn check_not_enabled_or_unexpected(
    term: &Term,
    call: &'static str,
) -> Result<(), InstrumentTokioClientError> {
    if let Some(reason) = is_badrpc(term) {
        return Err(InstrumentTokioClientError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match term {
        Term::Tuple(elems) if elems.len() == 2 => match &elems[0] {
            Term::Atom(tag) if tag.as_str() == "ok" => Ok(()),
            Term::Atom(tag) if tag.as_str() == "error" => match &elems[1] {
                Term::Atom(reason) if reason.as_str() == "not_enabled" => {
                    Err(InstrumentTokioClientError::NotEnabled { call })
                }
                _ => Err(InstrumentTokioClientError::UnexpectedReply {
                    call,
                    term: Box::new(term.clone()),
                }),
            },
            _ => Err(InstrumentTokioClientError::UnexpectedReply {
                call,
                term: Box::new(term.clone()),
            }),
        },
        _ => Err(InstrumentTokioClientError::UnexpectedReply {
            call,
            term: Box::new(term.clone()),
        }),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
    use erly_symbols::NodeName;

    use super::*;

    /// A local identity with creation 0 is rejected with `ZeroCreation`
    /// before any transport setup: no EPMD lookup or handshake runs, so
    /// an unreachable peer cannot preempt the local-identity error.
    #[tokio::test]
    async fn connect_rejects_zero_creation_before_transport_setup() {
        let local = HandshakeIdentity::new(
            NodeName::parse("erly@127.0.0.1").expect("valid node name"),
            0,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        let peer = NodeName::parse("nosuchpeer@127.0.0.1").expect("valid node name");
        let result = InstrumentTokioClient::connect(
            &local,
            &peer,
            "cookie",
            &crate::deps::erly_erldist_tokio::ConnectOptions::default(),
        )
        .await;
        let Err(err) = result else {
            panic!("expected ZeroCreation before transport setup, got Ok");
        };
        assert!(
            matches!(err, InstrumentTokioClientError::ZeroCreation(_)),
            "expected ZeroCreation before transport setup, got {err:?}"
        );
    }
}
