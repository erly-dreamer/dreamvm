//! `impl NodeSubstrate` for the tokio node, via a lock guard (ADR 0034/0035).
//!
//! The trait is synchronous; the tokio node's state is behind an async mutex.
//! The consumer's drive loop awaits the lock (via [`crate::Node::substrate`])
//! and then calls the sync trait ops on this guard -- the `await` lives in the
//! driver, never behind a trait method, so one sync trait serves blocking,
//! tokio, and BYO runtimes (ADR 0034).

use erly_etf::Term;
use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
use tokio::sync::MutexGuard;

use crate::core::NodeCore;
use crate::error::NodeError;
use crate::mailbox::{AsyncMailbox, MailboxOptions, MailboxOverflowPolicy};

/// A locked handle to the node's core that implements [`NodeSubstrate`].
///
/// The trait is synchronous; the tokio node's state is behind an async mutex.
/// The consumer's drive loop awaits the lock (via [`crate::Node::substrate`])
/// and then calls the sync trait ops on this guard -- the `await` lives in the
/// driver, never behind a trait method, so one sync trait serves blocking,
/// tokio, and BYO runtimes (ADR 0034).
pub struct NodeSubstrateGuard<'a> {
    core: MutexGuard<'a, NodeCore>,
}

impl<'a> NodeSubstrateGuard<'a> {
    pub(crate) fn new(core: MutexGuard<'a, NodeCore>) -> Self {
        Self { core }
    }
}

/// Translate substrate-neutral spawn options into the Node's mailbox options.
///
/// `SpawnOptions` carries only the universal `trap_exit` flag; the overflow
/// policy is the Node's concern, and `Unbounded` matches OTP's mailbox
/// semantics (no bounds check on enqueue).
fn mailbox_options(options: SpawnOptions) -> MailboxOptions {
    MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: options.trap_exit,
    }
}

impl NodeSubstrate for NodeSubstrateGuard<'_> {
    type Mailbox = AsyncMailbox;
    type Error = NodeError;

    fn local_pid(&mut self) -> Pid {
        self.core.local_pid()
    }

    fn local_ref(&mut self) -> Ref {
        self.core.local_ref()
    }

    fn spawn_local(&mut self, options: SpawnOptions) -> Result<(Pid, AsyncMailbox), NodeError> {
        Ok(self.core.spawn_local(mailbox_options(options)))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(Pid, AsyncMailbox), NodeError> {
        self.core.spawn_local_named(name, mailbox_options(options))
    }

    fn terminate_local(&mut self, pid: &Pid) {
        self.core.terminate_local(pid)
    }

    fn send(&mut self, target: SendTarget, message: Term) -> Result<(), NodeError> {
        self.core.send(target, message)
    }

    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        self.core.monitor(from, target)
    }

    fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), NodeError> {
        self.core.demonitor(from, ref_)
    }

    fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        self.core.link(from, to)
    }

    fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        self.core.unlink(from, to)
    }

    fn exit(&mut self, to: Pid, reason: Term) -> Result<(), NodeError> {
        self.core.exit(to, reason)
    }

    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        self.core.register_name(name, pid)
    }

    fn unregister(&mut self, name: Atom) -> Result<(), NodeError> {
        self.core.unregister_name(name)
    }

    fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.core.whereis(name)
    }

    fn is_process_alive(&self, pid: &Pid) -> bool {
        self.core.is_process_alive(pid)
    }

    fn is_local_pid(&self, pid: &Pid) -> bool {
        self.core.is_local_pid(pid)
    }

    fn reply_gen_call(&mut self, envelope: &GenCallEnvelope, reply: Term) -> Result<(), NodeError> {
        self.core.reply_gen_call(envelope, reply)
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        _requester: &Pid,
        response: SpawnResponse,
    ) -> Result<(), NodeError> {
        // The tokio core stashes the requester (`to`) in its keyed reply context,
        // needed for the deferred-reply timeout sweep that fires with no host call
        // to supply a requester; that stashed copy is authoritative and equals the
        // host-supplied `_requester` (OTP `DOP_SPAWN_REPLY` `To`). The param exists
        // for stash-free substrates (DREAM); here it is redundant.
        self.core.reply_spawn_request(request_ref, response)
    }

    fn request_apply(
        &mut self,
        _device: Pid,
        _token: u64,
        _module: Atom,
        _function: Atom,
        _args: Vec<Term>,
    ) -> Result<(), NodeError> {
        // The tokio node is a Rust-side BEAM participant, not a VM: it cannot
        // evaluate arbitrary loaded bytecode (`io_lib:get_until` driving
        // `erl_scan:tokens`). The native file device's `get_until` path is
        // VM-backed only (DREAM), so a tokio-node file host is never driven with
        // a `get_until` request. Fail loud rather than silently drop the apply
        // (which would hang the caller awaiting an io_reply).
        Err(NodeError::ApplyUnsupported)
    }
}
