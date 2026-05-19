//! `InstrumentLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_instrument::{Allocations, Carriers, parse_allocations_term, parse_carriers_term};
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::NodeName;

use crate::error::InstrumentLiveError;
use crate::options::{
    AllocationsOptions, CarriersOptions, RpcEnvelope, encode_allocations_call, encode_carriers_call,
};
use rizer_erldist_blocking::Adapter;

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node that snapshots allocator
/// instrumentation via `instrument:allocations/1` and
/// `instrument:carriers/1`.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default
/// [`DistConnection`] adapter via [`InstrumentLive::connect`].
pub struct InstrumentLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
}

impl InstrumentLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, InstrumentLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(InstrumentLiveError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local)
            .expect("caller-supplied HandshakeIdentity must carry non-zero creation for distribution-tier RPC");
        let rpc = Rpc::new(lc, false);
        Ok(Self {
            adapter: conn,
            rpc,
            peer_info,
        })
    }
}

impl<A: Adapter> InstrumentLive<A> {
    /// Build an `InstrumentLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`InstrumentLive::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
        }
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to letting `InstrumentLive` drop --
    /// the wrapper holds no resources of its own, so this is a marker
    /// for call-site clarity, not a structured-shutdown handle. Unlike
    /// `rizer-erldist-blocking::DistConnection::close`, this method
    /// does not surface adapter-level teardown errors; if a caller
    /// needs them, drop the wrapper, recover the adapter (out of scope
    /// for v0.1; see Open Questions), and call its own close.
    pub fn close(self) {
        drop(self);
    }

    /// Snapshot `instrument:allocations/1` per `opts`.
    ///
    /// Returns the same typed shape `rizer_instrument::parse_allocations_term`
    /// produces from a saved ETF blob. Surfaces the `{error, not_enabled}`
    /// BIF signal as [`InstrumentLiveError::NotEnabled`].
    pub fn allocations(
        &mut self,
        opts: &AllocationsOptions,
    ) -> Result<Allocations, InstrumentLiveError> {
        let env = encode_allocations_call(opts);
        let reply = self.run_rpc(env)?;
        check_not_enabled_or_unexpected(&reply, "instrument:allocations")?;
        parse_allocations_term(reply).map_err(|source| InstrumentLiveError::Decode {
            call: "instrument:allocations",
            source,
        })
    }

    /// Snapshot `instrument:carriers/1` per `opts`.
    ///
    /// Returns the same typed shape `rizer_instrument::parse_carriers_term`
    /// produces from a saved ETF blob. Surfaces the `{error, not_enabled}`
    /// signal as [`InstrumentLiveError::NotEnabled`].
    pub fn carriers(&mut self, opts: &CarriersOptions) -> Result<Carriers, InstrumentLiveError> {
        let env = encode_carriers_call(opts);
        let reply = self.run_rpc(env)?;
        check_not_enabled_or_unexpected(&reply, "instrument:carriers")?;
        parse_carriers_term(reply).map_err(|source| InstrumentLiveError::Decode {
            call: "instrument:carriers",
            source,
        })
    }

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, InstrumentLiveError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        send_msg(&mut self.adapter, msg)?;
        drive_pending(&mut self.adapter, &mut self.rpc, pending_id, label)
    }
}

// ---------------------------------------------------------------------------
// Reply pre-flight check
// ---------------------------------------------------------------------------

/// Check a reply term for `{error, not_enabled}` or unexpected shape
/// before handing it to `rizer_instrument`'s parser.
///
/// The instrument parsers already handle `{ok, Inner}` -> typed value
/// and surface their own `InstrumentError::NotEnabled` for the
/// `{error, not_enabled}` shape. We intercept `not_enabled` *before*
/// the parser so we can surface it as `InstrumentLiveError::NotEnabled`
/// (the typed wrapper-layer variant) rather than a `Decode` wrapping
/// `InstrumentError::NotEnabled` (the parser-layer variant).
///
/// Any term that is not a recognisable 2-tuple envelope at all returns
/// `UnexpectedReply` so the consumer sees a useful diagnostic without
/// having to inspect the raw parser error.
fn check_not_enabled_or_unexpected(
    term: &Term,
    call: &'static str,
) -> Result<(), InstrumentLiveError> {
    match term {
        Term::Tuple(elems) if elems.len() == 2 => match &elems[0] {
            Term::Atom(tag) if tag.as_str() == "ok" => Ok(()),
            Term::Atom(tag) if tag.as_str() == "error" => match &elems[1] {
                Term::Atom(reason) if reason.as_str() == "not_enabled" => {
                    Err(InstrumentLiveError::NotEnabled { call })
                }
                _ => Err(InstrumentLiveError::UnexpectedReply {
                    call,
                    term: Box::new(term.clone()),
                }),
            },
            _ => Err(InstrumentLiveError::UnexpectedReply {
                call,
                term: Box::new(term.clone()),
            }),
        },
        _ => Err(InstrumentLiveError::UnexpectedReply {
            call,
            term: Box::new(term.clone()),
        }),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), InstrumentLiveError> {
    adapter
        .send(msg)
        .map_err(|e| InstrumentLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, InstrumentLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| InstrumentLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
) -> Result<Term, InstrumentLiveError> {
    let deadline = Instant::now() + DEFAULT_RPC_TIMEOUT;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(InstrumentLiveError::RpcTimeout { call: label });
        }
        let events = poll_events(adapter, remaining.min(Duration::from_millis(200)))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            send_msg(adapter, out)?;
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {
                if Instant::now() >= deadline {
                    return Err(InstrumentLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(InstrumentLiveError::NodeDown { call: label }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_symbols::Atom;

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    // ---------------------------------------------------------------------------
    // check_not_enabled_or_unexpected unit tests
    // ---------------------------------------------------------------------------

    #[test]
    fn check_surfaces_not_enabled() {
        let term = Term::Tuple(vec![
            Term::Atom(known_atom("error")),
            Term::Atom(known_atom("not_enabled")),
        ]);
        let err = check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap_err();
        assert!(
            matches!(
                err,
                InstrumentLiveError::NotEnabled {
                    call: "instrument:allocations"
                }
            ),
            "expected NotEnabled, got {err:?}"
        );
    }

    #[test]
    fn check_bare_atom_is_unexpected() {
        let term = Term::Atom(known_atom("yolo"));
        let err = check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap_err();
        assert!(
            matches!(
                err,
                InstrumentLiveError::UnexpectedReply {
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
            Term::Atom(known_atom("error")),
            Term::Atom(known_atom("badarg")),
        ]);
        let err = check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap_err();
        assert!(
            matches!(
                err,
                InstrumentLiveError::UnexpectedReply {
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
            Term::Atom(known_atom("wat")),
            Term::Atom(known_atom("something")),
        ]);
        let err = check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap_err();
        assert!(matches!(err, InstrumentLiveError::UnexpectedReply { .. }));
    }

    #[test]
    fn check_ok_tag_passes() {
        let inner = Term::Atom(known_atom("payload"));
        let term = Term::Tuple(vec![Term::Atom(known_atom("ok")), inner]);
        check_not_enabled_or_unexpected(&term, "instrument:allocations").unwrap();
    }
}
