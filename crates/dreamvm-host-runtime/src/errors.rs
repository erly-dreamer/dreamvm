#![forbid(unsafe_code)]

//! Errors from calling, sending to, and waiting on processes.
//!
//! These mirror what OTP code observes: a call to a process that is gone ends
//! with the process's exit reason (`noproc` when it never existed), a send to
//! a dead pid is silently dropped, and a send to an unregistered name fails.

use dreamvm_core_bif::nif_rustler_bridge::NifError;
use dreamvm_nif::core_codec::{CoreDecodeError, CoreEncodeError, OwnedTerm};
use dreamvm_nif::imports::ImportError;
use erly_symbols::{Atom, NodeName, Pid};

/// Why a term could not cross between a process heap and a detached slab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlabTransferError {
    /// The copy exceeds a VM representation bound.
    SystemLimit,
    /// A word of the source names no valid term.
    MalformedTerm,
}

impl From<NifError> for SlabTransferError {
    fn from(err: NifError) -> Self {
        match err {
            NifError::RaiseAtom("system_limit") => Self::SystemLimit,
            _ => Self::MalformedTerm,
        }
    }
}

/// An outgoing term. The codec reports a malformed slab as `SystemLimit` too.
impl From<SlabTransferError> for CoreEncodeError {
    fn from(_: SlabTransferError) -> Self {
        Self::SystemLimit
    }
}

const MALFORMED_REPLY: &str = "the returned term is malformed";

/// A value an evaluation returned.
impl From<SlabTransferError> for crate::sdk::EvalError {
    fn from(err: SlabTransferError) -> Self {
        match err {
            SlabTransferError::SystemLimit => Self::Encode(CoreEncodeError::SystemLimit),
            SlabTransferError::MalformedTerm => Self::InvalidReply(MALFORMED_REPLY.to_owned()),
        }
    }
}

/// A value an imported function returned.
impl From<SlabTransferError> for ImportError {
    fn from(err: SlabTransferError) -> Self {
        match err {
            SlabTransferError::SystemLimit => Self::Encode(CoreEncodeError::SystemLimit),
            SlabTransferError::MalformedTerm => Self::InvalidReply,
        }
    }
}

/// A value BEAM code returned to a fiber.
#[cfg(feature = "fiber")]
impl From<SlabTransferError> for dreamvm_fiber::FiberApplyError {
    fn from(err: SlabTransferError) -> Self {
        match err {
            SlabTransferError::SystemLimit => Self::Encode(CoreEncodeError::SystemLimit),
            SlabTransferError::MalformedTerm => Self::InvalidReply(MALFORMED_REPLY.to_owned()),
        }
    }
}

/// A server's reply to a fiber.
#[cfg(feature = "fiber")]
impl From<SlabTransferError> for dreamvm_fiber::FiberCallError {
    fn from(err: SlabTransferError) -> Self {
        match err {
            SlabTransferError::SystemLimit => Self::Encode(CoreEncodeError::SystemLimit),
            SlabTransferError::MalformedTerm => Self::Decode(CoreDecodeError::WrongType {
                expected: "reply term",
                actual: "malformed term",
            }),
        }
    }
}

/// A service initialization context can no longer be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("service initialization has ended")]
pub struct InitExpired;

/// Why a `gen_server:call`-style request failed.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The service initializer that made this call has already finished.
    #[error(transparent)]
    InitExpired(#[from] InitExpired),
    /// The VM stopped before the call completed.
    #[error("VM is stopped")]
    VmStopped,
    /// A process called itself (OTP exits with `calling_self`).
    #[error("process called itself")]
    CallingSelf,
    /// No reply arrived before the deadline; the reply alias and monitor are retired.
    #[error("call timed out")]
    Timeout,
    /// The server was gone or exited before replying: `noproc`, or its exit reason.
    #[error("server is down: {}", .0.display_limited(1024))]
    ServerDown(OwnedTerm),
    /// The process dictionary key was refused by the VM atom table.
    #[error("invalid process dictionary key: {0}")]
    Atom(#[from] AtomInternError),
    /// The request could not be encoded.
    #[error("request encode error: {0}")]
    Encode(#[source] CoreEncodeError),
    /// The reply does not have the shape the request expects; the reply is kept.
    #[error("reply decode error: {error}")]
    Decode {
        /// The reply term.
        source: OwnedTerm,
        /// Why it did not decode.
        #[source]
        error: CoreDecodeError,
    },
    /// The reply has the right shape but a part of it could not be projected,
    /// such as a resource of the wrong type; the reply is kept.
    #[error("reply decode rejected: {error}")]
    DecodeRejected {
        /// The reply term.
        source: OwnedTerm,
        /// Why it was rejected.
        #[source]
        error: CoreDecodeError,
    },
    /// A `global` or `via` destination did not resolve.
    #[error("{0}")]
    Resolve(#[from] ResolveError),
    /// The destination cannot be used from this node.
    #[error("{0}")]
    Destination(#[from] NodeDestError),
    /// The call could not be made or finished on this side while the VM kept
    /// running: the process making it was killed, the process limit was
    /// reached, or its host worker could not start or panicked.
    #[error("call worker unavailable: {0}")]
    WorkerUnavailable(String),
}

impl CallError {
    /// The server never existed or already exited before the call (`noproc`).
    pub(crate) fn noproc() -> Self {
        Self::ServerDown(OwnedTerm::from_atom(Atom::known("noproc")))
    }

    /// Classifies a reply decode failure.
    pub(crate) fn decode(source: OwnedTerm, error: CoreDecodeError) -> Self {
        if matches!(error, CoreDecodeError::Resource(_)) {
            Self::DecodeRejected { source, error }
        } else {
            Self::Decode { source, error }
        }
    }

    #[cfg_attr(feature = "tokio", allow(dead_code))]
    pub(crate) fn from_spawn_blocking(err: crate::oneshot::SpawnBlockingError) -> Self {
        Self::WorkerUnavailable(err.to_string())
    }
}

/// Why a send or cast failed. A send to a dead pid succeeds, as in OTP.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// No process is registered under the name (OTP's `badarg` for `Name ! Msg`).
    #[error("no process is registered as {name}")]
    NotRegistered {
        /// The unregistered name.
        name: Atom,
    },
    /// The reply handle came from a different VM.
    #[error("reply handle belongs to a different VM")]
    ForeignReplyHandle,
    /// The message could not be encoded.
    #[error("message encode error: {0}")]
    Encode(#[source] CoreEncodeError),
    /// A `global` or `via` destination did not resolve.
    #[error("{0}")]
    Resolve(#[from] ResolveError),
    /// The destination cannot be used from this node.
    #[error("{0}")]
    Destination(#[from] NodeDestError),
}

/// Why waiting for a process to exit failed.
#[derive(Debug, thiserror::Error)]
pub enum WaitError {
    /// The VM stopped before the exit reason arrived.
    #[error("VM is stopped")]
    VmStopped,
    /// The process was still running at the deadline; it keeps running.
    #[error("wait timed out")]
    Timeout,
    /// The process that was waiting exited first; the VM is still running.
    #[error("waiting process exited before the exit reason arrived")]
    ProcessClosed,
    /// A process or worker pool limit refused the wait.
    #[error("wait worker unavailable: {0}")]
    WorkerLimit(String),
    /// The operating system could not start a blocking wait worker thread.
    #[error("wait worker thread failed to start: {0}")]
    WorkerSpawn(#[source] std::io::Error),
    /// The blocking wait worker terminated unexpectedly before publishing a result.
    #[error("wait worker terminated unexpectedly")]
    WorkerPanicked,
}

impl WaitError {
    pub(crate) fn from_spawn_blocking(err: crate::oneshot::SpawnBlockingError) -> Self {
        match err {
            crate::oneshot::SpawnBlockingError::SpawnFailed(io) => Self::WorkerSpawn(io),
            crate::oneshot::SpawnBlockingError::Panicked => Self::WorkerPanicked,
        }
    }
}

/// Why a `global` or `via` destination did not resolve.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// `Module:whereis_name/1` could not run or raised.
    #[error("{module}:whereis_name/1 failed: {source}")]
    Eval {
        /// The registry module.
        module: Atom,
        /// The evaluation failure.
        #[source]
        source: crate::sdk::EvalError,
    },
    /// `Module:whereis_name/1` returned something other than a pid
    /// (`undefined` when nothing is registered).
    #[error("{module}:whereis_name/1 returned no pid: {}", returned.display_limited(1024))]
    NotPid {
        /// The registry module.
        module: Atom,
        /// What it returned.
        returned: OwnedTerm,
    },
}

/// Why a destination cannot be used from this node.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NodeDestError {
    /// The process handle belongs to another VM's node.
    #[error("process handle {pid} belongs to another VM")]
    ForeignProcessHandle {
        /// The handle's pid.
        pid: Pid,
    },
    /// The name is registered on another node and this VM has no distribution.
    #[error("{name} on {node} needs distribution")]
    RemoteUnsupported {
        /// The registered name.
        name: Atom,
        /// Its node.
        node: NodeName,
    },
    /// The pid belongs to another node and this VM has no distribution.
    #[error("{pid} is on another node and needs distribution")]
    RemotePidUnsupported {
        /// The pid.
        pid: Pid,
    },
    /// The registered name is longer than an atom allows (255 characters).
    #[error("registered name {name:?} is longer than an atom allows")]
    InvalidName {
        /// The name as given.
        name: String,
    },
}

/// Why [`Node::intern_atom`](crate::Node::intern_atom) did not create an atom.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AtomInternError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// The name is longer than OTP's 255-character atom limit.
    #[error("atom name exceeds 255 characters")]
    NameTooLong,
    /// The atom table is full; BEAM code gets `system_limit` here.
    #[error("atom table is full ({limit} atoms)")]
    TableFull {
        /// The configured atom limit.
        limit: u32,
    },
}

/// Why [`Node::make_ref`](crate::Node::make_ref) did not mint a reference.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceMintError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
}

/// Why [`Node::try_assume_pid_scope`](crate::Node::try_assume_pid_scope) did
/// not scope a pid.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PidScopeError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// The pid names another node or another incarnation of this one, or a
    /// process number this node cannot have; it needs distribution to reach.
    #[error("{pid} is not a pid of this node")]
    NotLocal {
        /// The pid.
        pid: Pid,
    },
}
