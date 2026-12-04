//! Error type for `erly_inspect::cover::tokio`.
//!
//! Mirrors `erly_inspect::cover::blocking::CoverClientError`, replacing blocking
//! transport variants with tokio-specific `DriveError` variants.
//!
//! [`TermDescription`] is the canonical type re-exported from `erly-etf`,
//! so callers pattern-matching [`UnexpectedReply`] can name it without
//! adding `erly-etf` as a direct dep.
//!
//! [`UnexpectedReply`]: CoverTokioClientError::UnexpectedReply

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use erly_etf::Term;
use erly_symbols::Atom;

pub use erly_etf::TermDescription;

use crate::cover::tokio::CoverPath;
use crate::cover::tokio::CoverageMode;

/// Errors returned by [`CoverTokioClient`](crate::cover::tokio::CoverTokioClient).
#[allow(missing_docs)] // Struct fields within error variants are self-documenting.
#[derive(Debug, thiserror::Error)]
pub enum CoverTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`CoverTokioClient::connect`](crate::cover::tokio::CoverTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// Peer reported `coverage_support() = false` and the caller asked for
    /// `CoverPath::Native` explicitly (or `Auto` resolved to no viable native
    /// path).
    #[error("native coverage not available on peer: {reason}")]
    CoverNotAvailable {
        /// Human-readable reason from the peer-side error term.
        reason: String,
    },

    /// Requested mode is not supported on the resolved path (e.g. `Branch` on
    /// `Native`, `Line` on `Native` for a module compiled without
    /// `[line_coverage]`).
    #[error("coverage mode {mode:?} is not supported on path {path:?}")]
    CoverModeUnsupported {
        /// The mode that was requested.
        mode: CoverageMode,
        /// The path that does not support it.
        path: CoverPath,
    },

    /// The form-patch path is not implemented by this crate. Returned when
    /// [`CoverPath::FormPatch`] is requested, or when [`CoverPath::Auto`]
    /// resolves to it (e.g. `Branch` mode, or `Line`/`LineCounters` on a
    /// peer without native coverage support). Use `erly_inspect::cover::blocking`
    /// for form-patch coverage.
    #[error("form-patch path deferred: {reason}")]
    FormPatchDeferred {
        /// Static description of why form-patch was needed but not available.
        reason: &'static str,
    },

    /// The underlying connection did not negotiate `DFLAG_SPAWN`; erpc methods
    /// require it.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope
    /// that does not map to a special cover outcome.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3`). The full reason term is preserved so
    /// callers can write cross-capability retry logic against the uniform
    /// top-level `BadRpc` convention. Mirrors
    /// `erly_inspect::cover::blocking::CoverClientError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// Reply term did not match any expected shape for the driven BIF.
    #[error("unexpected reply in {context}: {term:?}")]
    UnexpectedReply {
        /// The BIF or RPC call whose reply was malformed.
        context: &'static str,
        /// Description of the unexpected term.
        term: TermDescription,
    },

    /// `code:get_coverage/2` rejected the module with `badarg` on the
    /// peer: the peer cannot currently report coverage for it (not
    /// loaded, not loaded with coverage enabled, or the requested level
    /// is not available for it). The reply carries only the module name.
    #[error("peer cannot report coverage for module {module} (code:get_coverage/2 raised badarg)")]
    NotCovered {
        /// The module whose coverage read the peer rejected.
        module: Atom,
    },

    /// `end`, `snapshot`, `reset`, `snapshot_and_reset`, etc. called before
    /// `begin`. This is a client-side precondition violation, not a
    /// wire-level error.
    #[error("cover session has not been begun (call begin first): {call}")]
    SessionNotBegun {
        /// Static call name describing which method was rejected.
        call: &'static str,
    },

    /// `begin` called while a session is already active. The active
    /// session must be closed with `end` (which collects its final
    /// snapshot and stops the peer's coverage mode) before a new one
    /// can begin. This is a client-side precondition violation, not a
    /// wire-level error.
    #[error("cover session is already begun (call end first): {call}")]
    SessionAlreadyBegun {
        /// Static call name describing which method was rejected.
        call: &'static str,
    },

    /// Round-trip exceeded the per-call timeout.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
    ///
    /// Surfaces when the peer closed the dist channel (orderly close,
    /// net_tick timeout, or peer-side send failure) before the reply
    /// arrived. Local adapter send/poll errors surface as `Adapter`, not
    /// `NodeDown`.
    #[error("dist channel went down before {call} completed ({reason:?})")]
    NodeDown {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
        /// The dist-layer close reason captured by the drive loop.
        reason: ClosedReason,
    },

    /// The async driver task exited unexpectedly while the call was in flight.
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone {
        /// The remote call we were waiting for.
        call: &'static str,
    },

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),

    /// Received a `{badrpc, {'EXIT', {undef, _}}}` reply from
    /// `code:coverage_support/0`. Consistent with a peer predating OTP 27,
    /// though the reply shape alone cannot identify the cause or peer
    /// version. The native path requires OTP 27 or newer; callers targeting
    /// older peers should switch to `CoverPath::FormPatch` via the blocking
    /// sibling.
    #[error(
        "code:coverage_support/0 is undefined on peer (OTP < 27?); \
         native path requires OTP 27+"
    )]
    CoverageSupportUndef,

    /// Surfaces an `erly_inspect::cover::blocking` typed error that does not map to
    /// a tokio-specific variant. Use cases: blocking-only error variants
    /// (`InstrumentationFailed`, `CompanionRequired`, `AnchorRequired`,
    /// `AlreadyCovered`, `ActionCountOverflow`) that the tokio surface does
    /// not separately model. The typed source is preserved for downcasting.
    #[error("backend error: {source}")]
    Backend {
        /// The original typed blocking-side error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
}

// ---------------------------------------------------------------------------
// From<DriveError<E>> -- required by AsyncClient<A, CoverTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for CoverTokioClientError
where
    E: StdError + Send + Sync + 'static,
{
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, .. } => Self::RpcTimeout { call: label },
            DriveError::NodeDown { label, reason } => Self::NodeDown {
                call: label,
                reason,
            },
            DriveError::Adapter(e) => Self::Adapter(Box::new(e)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            DriveError::SpawnNotNegotiated { label: _ } => {
                Self::SpawnNotNegotiated(SpawnNotNegotiated)
            }
        }
    }
}

impl From<SpawnNotNegotiated> for CoverTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        CoverTokioClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::erly_rpc_tokio::ClosedReason;
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_etf::TermDescription;
    use erly_symbols::Atom;

    #[test]
    fn unexpected_reply_displays_context() {
        let err = CoverTokioClientError::UnexpectedReply {
            context: "code:coverage_support/0",
            term: TermDescription::Atom("nope".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("code:coverage_support/0"), "{msg}");
    }

    #[test]
    fn cover_not_available_displays_reason() {
        let err = CoverTokioClientError::CoverNotAvailable {
            reason: "peer is OTP 26".to_owned(),
        };
        assert!(err.to_string().contains("peer is OTP 26"));
    }

    #[test]
    fn form_patch_deferred_displays_reason() {
        let err = CoverTokioClientError::FormPatchDeferred {
            reason: "not yet implemented",
        };
        assert!(err.to_string().contains("not yet implemented"));
    }

    #[test]
    fn cover_mode_unsupported_displays_mode_and_path() {
        let err = CoverTokioClientError::CoverModeUnsupported {
            mode: CoverageMode::Branch,
            path: CoverPath::Native,
        };
        let msg = err.to_string();
        assert!(msg.contains("Branch"), "{msg}");
        assert!(msg.contains("Native"), "{msg}");
    }

    #[test]
    fn not_covered_displays_module() {
        let err = CoverTokioClientError::NotCovered {
            module: Atom::known("my_mod"),
        };
        assert!(err.to_string().contains("my_mod"));
    }

    #[test]
    fn rpc_timeout_displays_call() {
        let err = CoverTokioClientError::RpcTimeout {
            call: "code:get_coverage/2",
        };
        assert!(err.to_string().contains("code:get_coverage/2"));
    }

    #[test]
    fn node_down_displays_call() {
        let err = CoverTokioClientError::NodeDown {
            call: "code:set_coverage_mode/1",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("code:set_coverage_mode/1"));
    }

    #[test]
    fn driver_gone_displays_call() {
        let err = CoverTokioClientError::DriverGone {
            call: "code:reset_coverage/1",
        };
        assert!(err.to_string().contains("code:reset_coverage/1"));
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: CoverTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "code:get_coverage/2",
            timeout: Duration::from_secs(5),
        }
        .into();
        assert!(
            matches!(err, CoverTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: CoverTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "code:get_coverage/2",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, CoverTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: CoverTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, CoverTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = CoverTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, CoverTokioClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn adapter_error_wraps_box() {
        #[derive(Debug)]
        struct MockErr;
        impl std::fmt::Display for MockErr {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "mock adapter err")
            }
        }
        impl std::error::Error for MockErr {}

        let err = CoverTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn session_not_begun_displays_call() {
        let err = CoverTokioClientError::SessionNotBegun { call: "snapshot" };
        let msg = err.to_string();
        assert!(msg.contains("snapshot"), "{msg}");
        assert!(msg.contains("begin"), "{msg}");
    }

    #[test]
    fn coverage_support_undef_displays() {
        let err = CoverTokioClientError::CoverageSupportUndef;
        let msg = err.to_string();
        assert!(msg.contains("OTP 27"), "{msg}");
    }

    #[test]
    fn backend_wraps_typed_source() {
        #[derive(Debug)]
        struct BackendErr;
        impl std::fmt::Display for BackendErr {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "backend err detail")
            }
        }
        impl std::error::Error for BackendErr {}

        let err = CoverTokioClientError::Backend {
            source: Box::new(BackendErr),
        };
        assert!(err.to_string().contains("backend err detail"), "{err}");
    }
}
