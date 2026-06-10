//! `InstrumentClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_erldist::HandshakeIdentity;
use erly_erldist::PeerInfo;
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_etf::Term;
use erly_instrument::{Allocations, Carriers, parse_allocations_term, parse_carriers_term};
use erly_rpc::{Rpc, is_badrpc};
use erly_rpc_blocking::BlockingClient;
use erly_symbols::NodeName;

use crate::error::InstrumentClientError;
use crate::options::{
    AllocationsOptions, CarriersOptions, encode_allocations_call, encode_carriers_call,
};

/// A live connection to a remote BEAM node that snapshots allocator
/// instrumentation via `instrument:allocations/1` and
/// `instrument:carriers/1`.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed instrument query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`InstrumentClient::connect`].
pub struct InstrumentClient<A: Adapter = DistConnection>(BlockingClient<A, InstrumentClientError>);

impl InstrumentClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, InstrumentClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> InstrumentClient<A> {
    /// Build an `InstrumentClient` from caller-supplied parts.
    ///
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`InstrumentClient::connect`] when the
    /// consumer already holds an authenticated `(adapter, rpc,
    /// peer_info)` triple -- chain several client constructors on a
    /// single connection without re-running EPMD lookup + dist
    /// handshake. Also the entry point tests use to drive the
    /// lifecycle through a recording `erly_otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`InstrumentClientError::RpcTimeout`]).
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
        self.0.peer()
    }

    /// Consume the client and run the inner blocking client's `close`.
    ///
    /// The wrapper holds no resources of its own; calling `close` is
    /// equivalent to letting the client drop. The method exists as a
    /// call-site marker (it consumes `self`, so the lifetime of the
    /// client is visibly ended at the call site) rather than a
    /// structured-shutdown handle. Unlike
    /// `erly-erldist-blocking::DistConnection::close`, this method does
    /// not surface adapter-level teardown errors -- the underlying
    /// adapter is dropped as part of `self`.
    pub fn close(self) {
        self.0.close();
    }

    /// Snapshot `instrument:allocations/1` per `opts`.
    ///
    /// Returns the same typed shape `erly_instrument::parse_allocations_term`
    /// produces from a saved ETF blob. Surfaces the `{error, not_enabled}`
    /// BIF signal as [`InstrumentClientError::NotEnabled`].
    pub fn allocations(
        &mut self,
        opts: &AllocationsOptions,
    ) -> Result<Allocations, InstrumentClientError> {
        let reply = self.0.run_rpc(encode_allocations_call(opts))?;
        check_not_enabled_or_unexpected(&reply, "instrument:allocations")?;
        parse_allocations_term(reply).map_err(|source| InstrumentClientError::Decode {
            call: "instrument:allocations",
            source,
        })
    }

    /// Snapshot `instrument:carriers/1` per `opts`.
    ///
    /// Returns the same typed shape `erly_instrument::parse_carriers_term`
    /// produces from a saved ETF blob. Surfaces the `{error, not_enabled}`
    /// signal as [`InstrumentClientError::NotEnabled`].
    pub fn carriers(&mut self, opts: &CarriersOptions) -> Result<Carriers, InstrumentClientError> {
        let reply = self.0.run_rpc(encode_carriers_call(opts))?;
        check_not_enabled_or_unexpected(&reply, "instrument:carriers")?;
        parse_carriers_term(reply).map_err(|source| InstrumentClientError::Decode {
            call: "instrument:carriers",
            source,
        })
    }
}

// ---------------------------------------------------------------------------
// Reply pre-flight check
// ---------------------------------------------------------------------------

/// Check a reply term for `{error, not_enabled}` or unexpected shape
/// before handing it to `erly_instrument`'s parser.
///
/// The instrument parsers already handle `{ok, Inner}` -> typed value
/// and surface their own `InstrumentError::NotEnabled` for the
/// `{error, not_enabled}` shape. We intercept `not_enabled` *before*
/// the parser so we can surface it as `InstrumentClientError::NotEnabled`
/// (the typed wrapper-layer variant) rather than a `Decode` wrapping
/// `InstrumentError::NotEnabled` (the parser-layer variant).
///
/// Any term that is not a recognisable 2-tuple envelope at all returns
/// `UnexpectedReply` so the consumer sees a useful diagnostic without
/// having to inspect the raw parser error.
fn check_not_enabled_or_unexpected(
    term: &Term,
    call: &'static str,
) -> Result<(), InstrumentClientError> {
    if let Some(reason) = is_badrpc(term) {
        return Err(InstrumentClientError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match term {
        Term::Tuple(elems) if elems.len() == 2 => match &elems[0] {
            Term::Atom(tag) if tag.as_str() == "ok" => Ok(()),
            Term::Atom(tag) if tag.as_str() == "error" => match &elems[1] {
                Term::Atom(reason) if reason.as_str() == "not_enabled" => {
                    Err(InstrumentClientError::NotEnabled { call })
                }
                _ => Err(InstrumentClientError::UnexpectedReply {
                    call,
                    term: Box::new(term.clone()),
                }),
            },
            _ => Err(InstrumentClientError::UnexpectedReply {
                call,
                term: Box::new(term.clone()),
            }),
        },
        _ => Err(InstrumentClientError::UnexpectedReply {
            call,
            term: Box::new(term.clone()),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    // ---------------------------------------------------------------------------
    // check_not_enabled_or_unexpected unit tests
    // ---------------------------------------------------------------------------

    #[test]
    fn check_surfaces_not_enabled() {
        let term = Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("not_enabled")),
        ]);
        let err = check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap_err();
        assert!(
            matches!(
                err,
                InstrumentClientError::NotEnabled {
                    call: "instrument:allocations"
                }
            ),
            "expected NotEnabled, got {err:?}"
        );
    }

    #[test]
    fn check_bare_atom_is_unexpected() {
        let term = Term::Atom(Atom::known("yolo"));
        let err = check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap_err();
        assert!(
            matches!(
                err,
                InstrumentClientError::UnexpectedReply {
                    call: "instrument:allocations",
                    ..
                }
            ),
            "expected UnexpectedReply, got {err:?}"
        );
    }

    #[test]
    fn check_unexpected_error_reason() {
        let term = Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("badarg")),
        ]);
        let err = check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap_err();
        assert!(
            matches!(
                err,
                InstrumentClientError::UnexpectedReply {
                    call: "instrument:allocations",
                    ..
                }
            ),
            "expected UnexpectedReply, got {err:?}"
        );
    }

    #[test]
    fn check_unknown_tag_is_unexpected() {
        let term = Term::Tuple(vec![
            Term::Atom(Atom::known("wat")),
            Term::Atom(Atom::known("something")),
        ]);
        let err = check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap_err();
        assert!(matches!(err, InstrumentClientError::UnexpectedReply { .. }));
    }

    #[test]
    fn check_ok_tag_passes() {
        let inner = Term::Atom(Atom::known("payload"));
        let term = Term::Tuple(vec![Term::Atom(Atom::known("ok")), inner]);
        check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap();
    }
}
