//! The driver-fed event a host handles.

use erly_etf::Term;
use erly_symbols::{NodeName, Pid, Ref};

use crate::spawn::SpawnRequest;
use crate::system::SystemMessage;
use crate::value_types::{GenCallEnvelope, GenCallTag};

/// An event the consumer's drive loop produces and feeds into a host's
/// event handler.
///
/// This is the inbound side of the [`NodeSubstrate`](crate::NodeSubstrate)
/// contract: it specifies the *event type* a host handles, NOT a blocking
/// `recv` that produces them. The consumer's loop produces these events by
/// blocking, awaiting, or yielding on its own substrate (driver-supplied
/// waiting) and hands each one to the host. Keeping the wait in the driver is
/// what lets one synchronous trait serve the blocking, tokio, and cooperative
/// runtimes alike (ADR 0034, Open Question 2).
#[derive(Debug, Clone)]
pub enum SubstrateEvent {
    /// A plain message delivered to the process mailbox.
    Message(Term),
    /// An exit signal delivered as a message (the process traps exits).
    Exit {
        /// The pid the exit signal came from.
        from: Pid,
        /// The exit reason.
        reason: Term,
    },
    /// A monitor fired: the monitored target went down.
    MonitorDown {
        /// The monitor reference returned by `monitor`.
        ref_: Ref,
        /// The monitored target (pid, or `{name, node}` for a named monitor).
        target: Term,
        /// The DOWN reason.
        reason: Term,
    },
    /// A decoded `'$gen_call'` arrived for this process.
    GenCall {
        /// The decoded envelope; reply via `reply_gen_call`.
        envelope: GenCallEnvelope,
    },
    /// A decoded `'$gen_cast'` arrived for this process.
    ///
    /// Wire shape `{'$gen_cast', Msg}` per `gen.erl:240-340` and
    /// `gen_server.erl:cast/2`. Symmetric with [`GenCall`](Self::GenCall): the
    /// substrate strips the `'$gen_cast'` wrapper so substrate-generic hosts
    /// (`erly-genserver-*`) don't repeat the same one-tag match in every
    /// implementation. Cast is fire-and-forget -- no reply contract.
    Cast {
        /// The inner message (the stripped-`'$gen_cast'` payload).
        msg: Term,
    },
    /// A decoded `sys`-protocol message arrived for this process.
    ///
    /// The sys-protocol inbound, mirroring `erly-node-blocking`'s
    /// `MailboxEvent::SysCall`. Wire shape `{system, {FromPid, Tag}, Request}`
    /// per `sys.erl:748-758`. Reply via
    /// [`reply_gen_call`](crate::NodeSubstrate::reply_gen_call) with a
    /// [`GenCallEnvelope`] reconstructed from `from_pid` and `tag` (the sys and
    /// gen_call reply tags share the same wire shape).
    SysCall {
        /// The caller's pid.
        from_pid: Pid,
        /// The reply tag (same shape as gen_call tags).
        tag: GenCallTag,
        /// The decoded sys message.
        message: SystemMessage,
    },
    /// An inbound `SPAWN_REQUEST` arrived from a peer (e.g. an `erpc:call`).
    ///
    /// The substrate has stashed a reply slot keyed by `request.ref_`; the host
    /// MUST reply -- accept or refuse -- via
    /// [`reply_spawn_request`](crate::NodeSubstrate::reply_spawn_request) with
    /// that ref, or the requesting peer waits (its spawn monitor times out).
    /// This is the inbound counterpart of the node-internal spawn-handler
    /// callback the seam replaces (ADR 0034 follow-on): every inbound request
    /// surfaces as this event, and the host decides accept / refuse / dispatch
    /// in its own event loop.
    SpawnRequest {
        /// The fully-decoded request; reply by `request.ref_`.
        request: SpawnRequest,
    },
    /// A peer node came up (the substrate established a connection).
    NodeUp(NodeName),
    /// A peer node went down.
    ///
    /// The reason is a substrate-neutral [`Term`]: the Node driver maps its
    /// typed `NodeDownReason` (connection closed, net-tick timeout, ...) onto
    /// a term so the host stays decoupled from any one substrate's error model.
    NodeDown {
        /// The peer node that went down.
        node: NodeName,
        /// The down reason as a term.
        reason: Term,
    },
}
