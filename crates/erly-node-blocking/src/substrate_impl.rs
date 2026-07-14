//! `impl NodeSubstrate for Node`.
//!
//! Maps each [`NodeSubstrate`] trait method onto the existing `Node` method.
//! The impl is thin because the operation surface mirrors `impl Node { ... }`;
//! the one piece of Node surface the trait required beyond what `Node` already
//! exposed was the unnamed [`Node::spawn_local`] counterpart of
//! `spawn_local_named`.
//!
//! The substrate-neutral [`SpawnOptions`] maps onto the Node's `MailboxOptions`
//! with the unbounded overflow policy (matching OTP's unbounded mailbox
//! semantics); `trap_exit` threads through directly.

use erly_etf::Term;
use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::error::NodeError;
use crate::mailbox::{Mailbox, MailboxOptions, MailboxOverflowPolicy};
use crate::node::Node;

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

impl NodeSubstrate for Node {
    type Mailbox = Mailbox;
    type Error = NodeError;

    fn local_pid(&mut self) -> Pid {
        Node::local_pid(self)
    }

    fn local_ref(&mut self) -> Ref {
        Node::local_ref(self)
    }

    fn spawn_local(&mut self, options: SpawnOptions) -> Result<(Pid, Self::Mailbox), Self::Error> {
        Ok(Node::spawn_local(self, mailbox_options(options)))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(Pid, Self::Mailbox), Self::Error> {
        Node::spawn_local_named(self, name, mailbox_options(options))
    }

    fn terminate_local(&mut self, pid: &Pid) {
        Node::terminate_local(self, pid)
    }

    fn send(&mut self, target: SendTarget, message: Term) -> Result<(), Self::Error> {
        Node::send(self, target, message)
    }

    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, Self::Error> {
        Node::monitor(self, from, target)
    }

    fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), Self::Error> {
        Node::demonitor(self, from, ref_)
    }

    fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        Node::link(self, from, to)
    }

    fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        Node::unlink(self, from, to)
    }

    fn exit(&mut self, to: Pid, reason: Term) -> Result<(), Self::Error> {
        Node::exit(self, to, reason)
    }

    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error> {
        Node::register_name(self, name, pid)
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        Node::unregister_name(self, name)
    }

    fn whereis(&self, name: &Atom) -> Option<Pid> {
        Node::whereis(self, name)
    }

    fn is_process_alive(&self, pid: &Pid) -> bool {
        Node::is_process_alive(self, pid)
    }

    fn is_local_pid(&self, pid: &Pid) -> bool {
        Node::is_local_pid(self, pid)
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), Self::Error> {
        Node::reply_gen_call(self, envelope, reply)
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        _requester: &Pid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        // `Node` stashes the requester (`to`) in its keyed reply context, which
        // it must keep for the deferred-reply timeout sweep that fires with no
        // host call to supply a requester; that stashed copy is authoritative and
        // equals the host-supplied `_requester` (OTP `DOP_SPAWN_REPLY` `To`). The
        // param exists for stash-free substrates (DREAM); here it is redundant.
        Node::reply_spawn_request(self, request_ref, response)
    }

    fn request_apply(
        &mut self,
        _device: Pid,
        _token: u64,
        _module: Atom,
        _function: Atom,
        _args: Vec<Term>,
    ) -> Result<(), Self::Error> {
        // The blocking node is a Rust-side BEAM participant, not a VM: it cannot
        // evaluate arbitrary loaded bytecode (`io_lib:get_until` driving
        // `erl_scan:tokens`). The native file device's `get_until` path is
        // VM-backed only (DREAM), so a blocking-node file host is never driven
        // with a `get_until` request. Fail loud rather than silently drop the
        // apply (which would hang the caller awaiting an io_reply).
        Err(NodeError::ApplyUnsupported)
    }
}
