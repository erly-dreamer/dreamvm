use erly_erldist_blocking::DistBlockingError;
use erly_symbols::{Atom, NodeName, Pid};
use thiserror::Error;

use crate::conn::PeerConnError;

/// Errors returned by [`crate::node::Node`] operations.
#[derive(Debug, Error)]
pub enum NodeError {
    /// TCP listener bind failed.
    #[error("bind failed on {addr}: {source}")]
    BindFailed {
        /// Address that was attempted.
        addr: std::net::SocketAddr,
        /// The underlying bind error. Preserved as a typed, downcastable
        /// source (plaintext `std::io::Error` from the TCP path,
        /// `TlsBindError` from the TLS `TlsListener::bind` path, or
        /// `EpmdBlockingError` from the EPMD-registration path) rather
        /// than stringified, so consumers can downcast to distinguish
        /// `AddrInUse` / TLS-config-invalid / EPMD-down. Boxed because
        /// the bind path is heterogeneous over plaintext / TLS / EPMD;
        /// mirrors `ConnectFailed`'s boxed source.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// A `NodeConfig` field violated an invariant.
    #[error("invalid config: {reason}")]
    InvalidConfig {
        /// Human-readable description of the violation.
        reason: String,
    },

    /// Pid is not in the registry at all.
    #[error("unknown pid: {pid:?}")]
    UnknownPid {
        /// The unrecognised pid.
        pid: Pid,
    },

    /// Pid is valid but belongs to a remote node.
    #[error("pid is not local: {pid:?}")]
    PidNotLocal {
        /// The foreign pid.
        pid: Pid,
    },

    /// A second `subscribe` was attempted for a pid that already has a live
    /// mailbox slot. OTP: a process's mailbox lives once, from spawn to death;
    /// re-subscribing an already-subscribed pid would orphan the prior handle.
    #[error("pid is already subscribed: {pid:?}")]
    AlreadySubscribed {
        /// The pid that already holds an active mailbox subscription.
        pid: Pid,
    },

    /// Attempted to `register_name` with `undefined` as the name. OTP
    /// `erlang:register/2` rejects this atom specifically
    /// (`register.c::erts_register_name`); `undefined` is OTP's "no name"
    /// sentinel, returned by `whereis/1` to signal absence.
    #[error("'undefined' is not a valid registered name")]
    InvalidName,

    /// Attempted to register a name that is already taken.
    #[error("name already registered: {name} -> {current:?}")]
    NameAlreadyRegistered {
        /// The contested name.
        name: Atom,
        /// The pid currently holding the name.
        current: Pid,
    },

    /// Attempted to unregister a name that is not registered.
    #[error("name not registered: {name}")]
    NameNotRegistered {
        /// The absent name.
        name: Atom,
    },

    /// Attempted to `register_name` a pid that is not alive (no subscribed
    /// mailbox). OTP `erlang:register/2` rejects this with `badarg`
    /// (`bif.c` `BIF_RETTYPE register_2`).
    #[error("pid not alive: {pid:?}")]
    ProcessNotAlive {
        /// The dead-or-never-subscribed pid.
        pid: Pid,
    },

    /// Attempted to `register_name` a pid that already holds a name. OTP
    /// `erlang:register/2` rejects this with `badarg`: a pid may hold at
    /// most one registered name.
    #[error("pid already registered as {existing}: {pid:?}")]
    PidAlreadyRegistered {
        /// The pid that already holds a name.
        pid: Pid,
        /// The existing name the pid is registered under.
        existing: Atom,
    },

    /// Operation requires a connected peer that is not present.
    #[error("peer not connected: {node}")]
    PeerNotConnected {
        /// The absent peer.
        node: NodeName,
    },

    /// Outbound connection attempt failed.
    #[error("connect failed to {node}: {source}")]
    ConnectFailed {
        /// The target peer.
        node: NodeName,
        /// The underlying connect error. Preserved as a typed, downcastable
        /// source (the plaintext `DistBlockingError` or the TLS
        /// `TlsDistBlockingError`, depending on the configured transport)
        /// rather than stringified, so a consumer can distinguish
        /// peer-not-registered / auth-failed / timeout / version-too-old.
        /// Boxed because the connect path is heterogeneous over the two
        /// transports; symmetric with `BindFailed`'s boxed source.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// A message or spawn-reply could not be dispatched.
    ///
    /// The typed [`PeerConnError`] source is preserved so callers can
    /// downcast via [`Error::source`](std::error::Error::source) to recover the underlying plaintext
    /// or TLS error rather than reading a stringified summary.
    #[error("dispatch failed: {reason}")]
    DispatchFailed {
        /// The underlying connection error.
        #[source]
        reason: PeerConnError,
    },

    /// A listener-setup dist error that was not a bind failure (e.g. EPMD
    /// registration). Carries the typed `DistBlockingError` source so callers
    /// can downcast rather than read a stringified summary; mirrors the
    /// `ConnectFailed` / `BindFailed` typed-source discipline.
    #[error("handshake failed: {source}")]
    HandshakeFailed {
        /// The underlying dist error from the listener-setup path.
        #[source]
        source: DistBlockingError,
    },

    /// Node has been shut down.
    #[error("node shut down")]
    Shutdown,

    /// A `request_apply` (VM-apply trampoline) was attempted. The blocking node
    /// is a Rust-side BEAM participant with no local VM; it cannot evaluate
    /// arbitrary loaded bytecode (`io_lib:get_until` / `erl_scan:tokens`). The
    /// native file device's `get_until` path is VM-backed only (DREAM); a
    /// blocking-node file host is never driven with a `get_until` request.
    #[error("request_apply requires a BEAM VM; the blocking node hosts none")]
    ApplyUnsupported,
}
