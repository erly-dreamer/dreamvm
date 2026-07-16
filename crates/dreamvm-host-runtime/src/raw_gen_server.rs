//! Raw ETF callbacks for Rust services hosted by DREAM.
//!
//! This is the escape hatch below [`TypedGenServer`](crate::TypedGenServer).
//! Calls carry an owned reply capability, so a service can answer immediately
//! or move the capability to another task without knowing how OTP encoded the
//! caller's reply tag.
//!
//! Timeout actions use integer milliseconds, matching OTP's raw callback
//! contract and the erly action types re-exported here. The typed service API
//! uses Rust [`std::time::Duration`] values instead.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_node_substrate::{DreamSubstrateTx, HostOpSender, SubstrateError};
use dreamvm_process::PidGenerator;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Pid, Pid as ErlPid};

pub use erly_genserver_core::{
    CastReply, ContinueReply, InfoReply, SysReply, SystemMessage, Timeout,
};

/// One raw `gen_server:call` request.
///
/// `reply_to` is consumed when it is used. Move it to a worker to reply later,
/// or return an immediate [`CallReply`] and let DREAM use the same capability
/// on the service's behalf.
pub struct Call {
    /// The process that made the call.
    pub caller: Pid,
    /// The request term after the `$gen_call` envelope has been removed.
    pub request: EtfTerm,
    /// A VM-bound capability for replying to this call.
    pub reply_to: ReplyTo,
}

impl Call {
    /// Reply immediately and continue with `state`.
    pub fn reply<S>(self, reply_term: EtfTerm, state: S) -> CallReply<S> {
        CallReply::Reply(ImmediateReply {
            reply_to: self.reply_to,
            reply_term,
            state,
        })
    }

    /// Reply with the request term itself, without cloning it.
    pub fn echo<S>(self, state: S) -> CallReply<S> {
        let Self {
            request, reply_to, ..
        } = self;
        CallReply::Reply(ImmediateReply {
            reply_to,
            reply_term: request,
            state,
        })
    }

    /// Reply immediately, continue, and arm a receive timeout.
    pub fn reply_timeout<S>(self, reply_term: EtfTerm, state: S, after_ms: u64) -> CallReply<S> {
        CallReply::ReplyTimeout(ImmediateReplyTimeout {
            reply_to: self.reply_to,
            reply_term,
            state,
            after_ms,
        })
    }

    /// Reply immediately, then hibernate while waiting for another message.
    pub fn reply_hibernate<S>(self, reply_term: EtfTerm, state: S) -> CallReply<S> {
        CallReply::ReplyHibernate(ImmediateReply {
            reply_to: self.reply_to,
            reply_term,
            state,
        })
    }

    /// Stop the service with `reason` and reply to the caller.
    ///
    /// As in OTP, DREAM calls [`GenServer::terminate`] before queuing the
    /// reply. The reply is still attempted if `terminate` panics, then the
    /// panic becomes the service's exit reason.
    pub fn stop<S>(self, reply_term: EtfTerm, reason: EtfTerm, state: S) -> CallReply<S> {
        CallReply::Stop(StopWithReply {
            reply_to: self.reply_to,
            reply_term,
            reason,
            state,
        })
    }

    /// Split the call when a deferred worker needs its individual parts.
    pub fn into_parts(self) -> (Pid, EtfTerm, ReplyTo) {
        (self.caller, self.request, self.reply_to)
    }
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Call")
            .field("caller", &self.caller)
            .field("request", &self.request)
            .field("reply_to", &self.reply_to)
            .finish()
    }
}

/// A one-use capability for answering a raw call from any thread.
///
/// The capability remembers the complete OTP reply tag, including the nested
/// tag used by `gen_server:multi_call/4`. A successful call queues the reply;
/// it does not guarantee that a still-live caller consumed it. Replies to dead
/// callers and expired aliases remain best-effort, as they are on OTP.
pub struct ReplyTo {
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    service_pid: ErlPid,
    inner: dreamvm_messaging::ReplyTo,
}

impl std::fmt::Debug for ReplyTo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplyTo")
            .field("service_pid", &self.service_pid)
            .finish_non_exhaustive()
    }
}

impl ReplyTo {
    /// Queue a reply through the VM that created this capability.
    ///
    /// This method is synchronous and nonblocking. It returns
    /// [`ReplyError::VmStopped`] if the VM no longer accepts effects, and a
    /// conversion error if the ETF value cannot be admitted by that VM.
    pub fn reply(self, value: EtfTerm) -> Result<(), ReplyError> {
        let value = dreamvm_etf::etf_to_dream(&value, &self.atom_table)
            .map_err(|error| ReplyError::TermConversion(error.into()))?;
        let mut tx = DreamSubstrateTx::with_self_pid(
            self.host_op_tx,
            self.pid_gen,
            self.atom_table,
            self.service_pid,
        );
        match tx.reply_term(self.inner, value) {
            Ok(()) => Ok(()),
            Err(SubstrateError::ChannelClosed) => Err(ReplyError::VmStopped),
            Err(error) => panic!("valid raw reply capability was rejected: {error}"),
        }
    }

    pub(crate) fn new(router: &ReplyRouter, inner: dreamvm_messaging::ReplyTo) -> Self {
        Self {
            host_op_tx: router.host_op_tx.clone(),
            pid_gen: Arc::clone(&router.pid_gen),
            atom_table: Arc::clone(&router.atom_table),
            service_pid: router
                .service_pid
                .clone()
                .expect("raw reply router is bound before the drive loop starts"),
            inner,
        }
    }

    pub(crate) fn into_inner(self) -> dreamvm_messaging::ReplyTo {
        self.inner
    }
}

/// Why a raw reply could not be queued.
#[derive(Debug, thiserror::Error)]
pub enum ReplyError {
    /// The ETF reply could not be converted into a term owned by this VM.
    #[error("reply term could not be converted for this VM: {0}")]
    TermConversion(#[source] TermConversionError),
    /// The VM has stopped accepting process effects.
    #[error("VM stopped before the reply could be queued")]
    VmStopped,
}

/// An ETF value could not be admitted by the VM that owns the reply.
#[derive(Debug)]
pub struct TermConversionError(dreamvm_etf::EtfError);

impl std::fmt::Display for TermConversionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for TermConversionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl From<dreamvm_etf::EtfError> for TermConversionError {
    fn from(error: dreamvm_etf::EtfError) -> Self {
        Self(error)
    }
}

/// The result of handling a raw call.
pub enum CallReply<S> {
    /// Reply immediately and continue with `state`.
    Reply(ImmediateReply<S>),
    /// Reply immediately, continue, and arm a receive timeout.
    ReplyTimeout(ImmediateReplyTimeout<S>),
    /// Reply immediately, then hibernate while waiting for another message.
    ReplyHibernate(ImmediateReply<S>),
    /// Continue without an immediate reply. The callback must retain or move
    /// the call's [`ReplyTo`] capability if it intends to answer later.
    Defer {
        /// State used for the next callback.
        state: S,
    },
    /// Defer the reply and arm a receive timeout.
    DeferTimeout {
        /// State used for the next callback.
        state: S,
        /// Milliseconds until the timeout message arrives.
        after_ms: u64,
    },
    /// Defer the reply, then hibernate.
    DeferHibernate {
        /// State retained across hibernation.
        state: S,
    },
    /// Stop after running `terminate` and queuing the promised reply.
    Stop(StopWithReply<S>),
    /// Stop without replying.
    StopNoReply {
        /// Process exit reason.
        reason: EtfTerm,
        /// Final state passed to [`GenServer::terminate`].
        state: S,
    },
}

/// Internal payload for an immediate reply action.
#[doc(hidden)]
pub struct ImmediateReply<S> {
    pub(crate) reply_to: ReplyTo,
    pub(crate) reply_term: EtfTerm,
    pub(crate) state: S,
}

/// Internal payload for an immediate reply-and-timeout action.
#[doc(hidden)]
pub struct ImmediateReplyTimeout<S> {
    pub(crate) reply_to: ReplyTo,
    pub(crate) reply_term: EtfTerm,
    pub(crate) state: S,
    pub(crate) after_ms: u64,
}

/// Internal payload for a stop-with-reply action.
#[doc(hidden)]
pub struct StopWithReply<S> {
    pub(crate) reply_to: ReplyTo,
    pub(crate) reply_term: EtfTerm,
    pub(crate) reason: EtfTerm,
    pub(crate) state: S,
}

/// ETF-level callbacks for an OTP-compatible Rust service.
pub trait GenServer: Send + 'static {
    /// State owned by one service process.
    type State: Send + 'static;

    /// Build the initial state or return the process exit reason.
    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm>;

    /// The receive timeout to arm after initialization.
    fn init_timeout(_state: &Self::State) -> Timeout {
        Timeout::Infinity
    }

    /// An optional continue instruction to run before the first message.
    fn init_continue(_state: &Self::State) -> Option<EtfTerm> {
        None
    }

    /// Handle a continue instruction.
    fn handle_continue(state: Self::State, msg: EtfTerm) -> ContinueReply<Self::State> {
        ContinueReply::Stop {
            reason: EtfTerm::Tuple(vec![
                EtfTerm::Atom(erly_symbols::Atom::known("bad_continue")),
                msg,
            ]),
            state,
        }
    }

    /// Handle a raw call.
    fn handle_call(state: Self::State, call: Call) -> CallReply<Self::State>;

    /// Handle a cast after DREAM removes its `$gen_cast` envelope.
    fn handle_cast(state: Self::State, msg: EtfTerm) -> CastReply<Self::State>;

    /// Handle any other mailbox message.
    fn handle_info(state: Self::State, msg: EtfTerm) -> InfoReply<Self::State>;

    /// Handle an OTP `sys` request. The default ignores it.
    fn handle_sys(state: Self::State, _message: SystemMessage) -> SysReply<Self::State> {
        SysReply::Ignore { state }
    }

    /// Whether linked exits should arrive through `handle_info`.
    fn trap_exit() -> bool {
        false
    }

    /// Run just before the service stops.
    fn terminate(_reason: EtfTerm, _state: Self::State) {}
}

/// A raw service whose working state can be compacted while it is idle.
pub trait Hibernate: GenServer {
    /// The cheaper state retained while the service sleeps.
    type Dormant: Send + 'static;

    /// Replace the working state with its dormant form.
    fn hibernate(state: Self::State) -> Self::Dormant;

    /// Rebuild the working state, or return the service exit reason.
    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm>;
}

#[derive(Clone)]
pub(crate) struct ReplyRouter {
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    service_pid: Option<ErlPid>,
}

impl ReplyRouter {
    pub(crate) fn from_scheduler(sched: &dreamvm_sched::Scheduler) -> Self {
        Self {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            service_pid: None,
        }
    }

    pub(crate) fn bind_pid(&mut self, pid: &ErlPid) {
        self.service_pid = Some(pid.clone());
    }
}
