//! Result vocabulary for a same-pid service request.

use dreamvm_term::OwnedTerm;

/// A process request destination could not be routed by the current runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnroutableDest;

impl std::fmt::Display for UnroutableDest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("process request destination is not routable")
    }
}

impl std::error::Error for UnroutableDest {}

/// Why a typed request made by a native process did not return a reply.
#[derive(Debug)]
pub enum ProcessCallError {
    /// The resolved destination is the calling process.
    CallingSelf,
    /// The current runtime has no route for the destination.
    Unroutable(UnroutableDest),
    /// The runtime does not provide the BEAM resolver required by this name.
    Unavailable,
    /// The request's source encoder rejected its value before publication.
    EncodeRejected(dreamvm_nif::EncodeRejection),
    /// Request admission or outcome storage was unavailable before publication.
    EncodingUnavailable,
    /// The calling process or VM closed before the request completed.
    Closed,
    /// The admitted server exited with its exact monitor reason.
    ServerDown(OwnedTerm),
    /// The original-process destination resolver failed.
    Resolve(crate::ProcessApplyError),
    /// The resolver returned a non-pid value; this owns that exact result.
    InvalidResolverResult(OwnedTerm),
    /// The reply arrived but did not decode into the request's reply type.
    Decode {
        /// Exact reply value retained for inspection or another decoder.
        source: OwnedTerm,
        /// Typed shape or conversion failure.
        error: dreamvm_nif::ConvError,
    },
    /// Reply projection or bounded decoder storage was refused.
    DecodeRejected {
        /// Exact reply value retained at the point of refusal.
        source: OwnedTerm,
        /// Projection, resource, or storage refusal.
        rejection: dreamvm_nif::OwnedDecodeRejection,
    },
    /// The request's single monotonic deadline elapsed.
    Timeout,
    /// A finite timeout could not be represented by the monotonic clock.
    DeadlineOutOfRange,
}

impl std::fmt::Display for ProcessCallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CallingSelf => formatter.write_str("a process cannot call itself"),
            Self::Unroutable(error) => error.fmt(formatter),
            Self::Unavailable => formatter.write_str("request resolver is unavailable"),
            Self::EncodeRejected(rejection) => {
                write!(formatter, "request encoding was rejected: {rejection:?}")
            }
            Self::EncodingUnavailable => formatter.write_str("request admission was unavailable"),
            Self::Closed => formatter.write_str("requesting process closed"),
            Self::ServerDown(reason) => write!(formatter, "request server exited: {reason:?}"),
            Self::Resolve(error) => write!(formatter, "request resolver failed: {error}"),
            Self::InvalidResolverResult(source) => {
                write!(
                    formatter,
                    "request resolver returned a non-pid value: {source:?}"
                )
            }
            Self::Decode { error, .. } => write!(formatter, "request reply decode failed: {error}"),
            Self::DecodeRejected { rejection, .. } => {
                write!(
                    formatter,
                    "request reply decode was rejected: {rejection:?}"
                )
            }
            Self::Timeout => formatter.write_str("request timed out"),
            Self::DeadlineOutOfRange => {
                formatter.write_str("finite request timeout exceeds the monotonic clock range")
            }
        }
    }
}

impl std::error::Error for ProcessCallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unroutable(error) => Some(error),
            Self::Resolve(error) => Some(error),
            Self::Decode { error, .. } => Some(error),
            _ => None,
        }
    }
}
