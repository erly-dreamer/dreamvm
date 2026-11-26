//! `PersistentTermClient` connection type and BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_rpc::Rpc;
use crate::deps::erly_rpc_blocking::BlockingClient;
use crate::persistent_term::{
    encode_erase_call, encode_get_all_call, encode_get_call, encode_get_default_call,
    encode_info_call, encode_put_call, encode_put_new_call, parse_erase_reply, parse_get_all_reply,
    parse_get_default_reply, parse_get_reply, parse_info_reply, parse_put_new_reply,
    parse_put_reply,
};
use erly_etf::Term;
use erly_symbols::NodeName;

use crate::persistent_term::blocking::error::PersistentTermClientError;

pub(crate) use crate::persistent_term::PersistentTermInfo;

/// A live connection to a remote BEAM node for `persistent_term` state.
///
/// Wraps the query BIFs (`persistent_term:get/0`, `get/1`, `get/2`,
/// `info/0`) and the mutation BIFs (`put/2`, `put_new/2`, `erase/1`) via the BEAM
/// distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed `persistent_term` query surface. Generic over the
/// control-plane adapter so tests can substitute a recording mock; production
/// code uses the default [`DistConnection`] adapter via
/// [`PersistentTermClient::connect`].
pub struct PersistentTermClient<A: Adapter = DistConnection>(
    BlockingClient<A, PersistentTermClientError>,
);

impl PersistentTermClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `persistent_term` queries.
    ///
    /// Validates the local caller identity first (a zero creation is
    /// rejected before any network I/O), then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::blocking::connect`], and
    /// builds the RPC state machine from the validated caller and the
    /// negotiated flags.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, PersistentTermClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> PersistentTermClient<A> {
    /// Build a `PersistentTermClient` from caller-supplied parts.
    ///
    /// Constructor for wiring a non-default transport (TLS, bespoke) or
    /// an adapter with its own sharing policy. Takes ownership of the
    /// supplied adapter, [`Rpc`], and [`PeerInfo`]; nothing here
    /// re-validates them or negotiates a peer identity (`peer_info` is
    /// recorded as-is), and any connection sharing across BIF families is
    /// whatever the caller's adapter implements. This is also the entry
    /// point tests use to drive the lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`PersistentTermClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The peer identity this client holds: negotiated during the
    /// handshake by [`PersistentTermClient::connect`], or the
    /// caller-supplied value passed to [`PersistentTermClient::with_adapter`].
    pub fn peer(&self) -> &PeerInfo {
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `PersistentTermClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- get/0 -----

    /// Query `persistent_term:get/0`.
    ///
    /// Returns all stored persistent terms as a list of `(Key, Value)` pairs.
    /// Both Key and Value are arbitrary `term()` and are returned opaque.
    /// Returns an empty Vec when the persistent term dictionary is empty.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::get/0` spec,
    /// lines 173-176.
    pub fn get_all(&mut self) -> Result<Vec<(Term, Term)>, PersistentTermClientError> {
        let reply = self.0.run_rpc(encode_get_all_call())?;
        parse_get_all_reply(reply, "persistent_term:get/0").map_err(Into::into)
    }

    // ----- get/1 -----

    /// Query `persistent_term:get/1`.
    ///
    /// Returns `Ok(Some(value))` when the key is present. Returns `Ok(None)`
    /// when the key is absent (the BIF raises `error:badarg`, which
    /// `rpc:call/4` wraps as `{badrpc, {'EXIT', {badarg, _}}}`; the codec
    /// maps that shape to `None`).
    ///
    /// Because this facade drives the BIF through legacy `rpc:call`, the
    /// reply path cannot distinguish a stored value from an RPC error
    /// envelope: a stored value shaped like `{badrpc, {'EXIT', {badarg, _}}}`
    /// is misclassified as `Ok(None)`, and any other stored `{badrpc, _}`
    /// tuple is misclassified as [`PersistentTermClientError::BadRpc`] (see
    /// `parse_get_reply`). Values of `{badrpc, _}` shape are excluded from
    /// the reliable input domain.
    ///
    /// `key` is an arbitrary `term()` per `key() :: term()`.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::get/1` spec,
    /// lines 192-196.
    pub fn get(&mut self, key: Term) -> Result<Option<Term>, PersistentTermClientError> {
        let reply = self.0.run_rpc(encode_get_call(key))?;
        Ok(parse_get_reply(reply, "persistent_term:get/1")?)
    }

    // ----- get/2 -----

    /// Query `persistent_term:get/2`.
    ///
    /// Returns the stored value if the key is present, or `default` if the
    /// key is absent. The BIF never raises; the returned term is the stored
    /// value or the caller-supplied default. The codec cannot distinguish
    /// between the two cases.
    ///
    /// Caveat: as with the codec, a stored (or default) value structurally
    /// shaped like an RPC-error envelope (`{badrpc, _}`) is misclassified as
    /// an RPC error rather than returned as data. The reply path cannot
    /// tell a user value apart from `rpc:call`'s own `{badrpc, _}` wrapper.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::get/2` spec,
    /// lines 211-216.
    pub fn get_with_default(
        &mut self,
        key: Term,
        default: Term,
    ) -> Result<Term, PersistentTermClientError> {
        let reply = self.0.run_rpc(encode_get_default_call(key, default))?;
        Ok(parse_get_default_reply(reply, "persistent_term:get/2")?)
    }

    // ----- info/0 -----

    /// Query `persistent_term:info/0`.
    ///
    /// Returns [`PersistentTermInfo`] with the `count` and `memory` fields
    /// from OTP's statistics map.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::info/0` spec,
    /// lines 229-234.
    pub fn info(&mut self) -> Result<PersistentTermInfo, PersistentTermClientError> {
        let reply = self.0.run_rpc(encode_info_call())?;
        parse_info_reply(reply, "persistent_term:info").map_err(Into::into)
    }

    // ----- put/2 -----

    /// Call `persistent_term:put/2`.
    ///
    /// Stores `value` under `key`. Returns `Ok(())` on the `ok` reply. Both
    /// `key` and `value` are arbitrary `term()`. Replacing a key's value
    /// with a different term retires the old value; unless that old value
    /// fits in one machine word, OTP schedules a global GC before the call
    /// returns. Equal replacements do nothing quickly, and fresh
    /// insertions retire no old term.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::put/2` spec,
    /// lines 248-252.
    pub fn put(&mut self, key: Term, value: Term) -> Result<(), PersistentTermClientError> {
        let reply = self.0.run_rpc(encode_put_call(key, value))?;
        parse_put_reply(reply, "persistent_term:put/2").map_err(Into::into)
    }

    // ----- put_new/2 -----

    /// Call `persistent_term:put_new/2`.
    ///
    /// Stores `value` only when `key` is absent. A new key or the same
    /// existing value returns `Ok(())`; a different existing value raises
    /// `badarg` and surfaces as [`PersistentTermClientError::BadRpc`].
    ///
    /// Requires an OTP 28.4+ peer. Older peers surface `undef` as `BadRpc`.
    pub fn put_new(&mut self, key: Term, value: Term) -> Result<(), PersistentTermClientError> {
        let reply = self.0.run_rpc(encode_put_new_call(key, value))?;
        parse_put_new_reply(reply, "persistent_term:put_new/2").map_err(Into::into)
    }

    // ----- erase/1 -----

    /// Call `persistent_term:erase/1`.
    ///
    /// Removes the term stored under `key`. Returns `Ok(true)` if a term
    /// was present (and removed; when the removed value fits in one
    /// machine word it is released directly, otherwise OTP schedules a
    /// global GC before the call returns), `Ok(false)` if no term was
    /// associated with the key. Never raises for an absent key.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::erase/1` spec,
    /// lines 160-164.
    pub fn erase(&mut self, key: Term) -> Result<bool, PersistentTermClientError> {
        let reply = self.0.run_rpc(encode_erase_call(key))?;
        parse_erase_reply(reply, "persistent_term:erase/1").map_err(Into::into)
    }
}
