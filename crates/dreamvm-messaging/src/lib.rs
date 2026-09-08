//! Typed mailbox protocols and delivery classification for native DREAM
//! processes.
//!
//! Define a request/reply protocol as a Rust type, then classify an incoming
//! mailbox term into a [`Delivery`] that separates OTP envelopes (`gen_call`,
//! `gen_cast`, monitor downs, trapped exits) and the kernel events a process
//! subscribed to, from ordinary messages. [`ReplyTo`] answers a received call;
//! [`Dest`] and [`IntoDest`] name a call's destination; [`Request`] ties a
//! request type to its reply type.
//!
//! Most applications use these items through `dreamvm_native::messaging` or
//! `dreamvm_native::prelude` rather than depending on this crate directly.
//!
//! # Quick start
//!
//! Derive [`Request`] on a term-encoded struct to give it a typed reply. The
//! same protocol serves a fiber, a typed service, and an Erlang or Elixir
//! `gen_server:call` caller, with no separate bridge protocol:
//!
//! ```
//! use dreamvm_messaging::Request;
//! use dreamvm_nif::{Decode, Encode};
//!
//! #[derive(Clone, Decode, Encode, dreamvm_messaging::Request)]
//! #[term(tuple)]
//! #[reply(u64)]
//! struct Increment {
//!     by: u64,
//! }
//!
//! fn reply_type_is_part_of_the_protocol<R: Request>(_request: R) {}
//! reply_type_is_part_of_the_protocol(Increment { by: 2 });
//! ```
//!
//! # Background: how BEAM processes talk
//!
//! BEAM processes communicate only by asynchronous message passing: one
//! process places a term in another's mailbox, and the receiver decides when
//! to read it. OTP's `gen` behaviors layer request/reply semantics on top of
//! that by wrapping the payload in an envelope the receiver recognizes, such
//! as `{'$gen_call', {FromPid, Tag}, Msg}` for a synchronous call or
//! `{'$gen_cast', Msg}` for a fire-and-forget cast.
//!
//! A native DREAM process pulls the raw term out of its mailbox. [`classify`]
//! inspects that term and returns a [`Delivery`]: a typed [`Delivery::Call`]
//! when the envelope matches and its payload decodes as the protocol `T`, or a
//! [`Delivery::Foreign`] carrying the untouched original term when it does not.
//! This keeps protocol mismatches visible to the receiver instead of silently
//! dropping them.
//!
//! # Main entry points
//!
//! - [`classify`] decodes one mailbox term into a [`Delivery<T>`], recognizing
//!   the kernel event sources enabled by its [`KernelMask`] argument.
//! - [`Delivery`] is the result: call, cast, info, down, exit, signal, node,
//!   pg, or foreign.
//! - [`ReplyTo`] is the single-use reply capability carried by
//!   [`Delivery::Call`].
//! - [`Request`] and its derive associate a request type with its reply type.
//! - [`Dest`] and [`IntoDest`] name the destination forms accepted by OTP
//!   calls: pid, registered name, `{name, node}`, `global`, and `via`.
//! - Default `gen_call_send` issues an OTP `$gen_call` from inside an in-scheduler
//!   [`EnvOps`](dreamvm_bif_traits::EnvOps) and returns the ref to await.
//! - [`ProcessMonitor`] wraps a monitor ref so it compares directly with the
//!   one carried by [`Delivery::Down`].
//!
//! # Related crates
//!
//! Application authors normally reach these types through the `dreamvm-native`
//! facade (`dreamvm_native::messaging`). `dreamvm-term` supplies the term and
//! detached storage the deliveries own, and `erly-symbols` supplies the
//! canonical pid, ref, and atom identities this crate wraps.
//!
//! # Runtime stance
//!
//! This crate is data only. It performs no I/O, holds no scheduler or runtime
//! handle, and has no dependency on Tokio, the process table, or the VM.
//! Runtime effects cross [`EnvOps`](dreamvm_bif_traits::EnvOps) or an opaque
//! VM scope supplied by the runtime facade.
//!
//! Every [`Delivery`] owns its detached [`OwnedTerm`] storage, so a native
//! process can keep one across a cooperative suspension (a receive that
//! yields, then resumes) without retaining a borrow into a movable process
//! heap.

// The messaging vocabulary reaches no privileged VM effect except through the
// `Env` facade; it has no reason to touch `unsafe`.
#![forbid(unsafe_code)]

// `#[derive(Request)]` emits `impl ::dreamvm_messaging::Request`; alias self so
// that path resolves inside this crate too (the serde `extern crate self`
// pattern), letting the crate's own tests + examples use the derive.
extern crate self as dreamvm_messaging;

#[cfg(not(feature = "term-heap-kernel-migration"))]
mod delivery;
#[cfg(feature = "term-heap-kernel-migration")]
#[path = "selected_delivery.rs"]
mod delivery;
mod dest;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod env_import;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod gen_call;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod kernel;
#[cfg(feature = "term-heap-kernel-migration")]
#[path = "selected_kernel.rs"]
mod kernel;
mod lifecycle;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod reply;
#[cfg(feature = "term-heap-kernel-migration")]
#[path = "selected_reply.rs"]
mod reply;
mod request;

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests;

pub use delivery::{Delivery, DownObject, classify, classify_scoped};
#[cfg(feature = "term-heap-kernel-migration")]
pub use delivery::{
    OpenGenServerDelivery, OpenGenServerDeliveryProgress, OpenGenServerDeliverySession,
    SelectedDeliveryProgress, SelectedDeliverySession, classify_open_gen_server,
};
pub use dest::{Dest, DestError, IntoDest};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use env_import::EnvImportHost;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use gen_call::{GenCallError, GenCallRef, gen_call_send};
pub use kernel::{NodeDownReason, NodeInfo, NodeType};
pub use lifecycle::{ProcessEffectError, ProcessMonitor};
pub use reply::{ReplyError, ReplyScope, ReplyScopeError, ReplyTo};
#[cfg(feature = "term-heap-kernel-migration")]
pub use reply::{
    SelectedNodeMessageSource, SelectedNodeReplyPanic, SelectedNodeReplyPreparation,
    SelectedNodeReplySource, SelectedNodeReplySourceFailure, SelectedReplyFailure,
};
pub use request::Request;

/// The kernel-subscription vocabulary the `Env` verbs take and `ProcessFlags`
/// stores, re-exported from `dreamvm-bif-traits` so a native author reaches it
/// through `dreamvm-messaging` alongside the rest of the surface.
pub use dreamvm_bif_traits::{KernelMask, Sig};

/// The application-facing owner for arbitrary BEAM values carried by
/// deliveries and destinations.
pub use dreamvm_nif::OwnedTerm;

/// `#[derive(Request)]` with `#[reply(T)]` emits `impl Request`, naming the
/// associated `Reply` type. Re-exported from `dreamvm-nif-derive` so a protocol
/// crate needs only `dreamvm-messaging` in scope.
pub use dreamvm_nif_derive::Request;

/// Trait-only path for facades that provide their own derive expansion.
#[doc(hidden)]
pub mod traits {
    pub use super::request::Request;
}

/// Narrow seams used by runtime adapters below the native-author facade.
///
/// These functions deliberately stay off [`ReplyTo`]'s inherent API. Native
/// process authors receive reply capabilities through typed deliveries; only
/// runtime adapters need to parse raw gen_call envelopes or send an already
/// encoded DREAM term.
#[doc(hidden)]
pub mod runtime {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use dreamvm_nif::Encode;
    #[cfg(feature = "term-heap-kernel-migration")]
    pub use dreamvm_nif::{Encode, SelectedEncodeRecipe};
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use dreamvm_term::Term;

    pub use super::reply::ReplyTarget;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use super::{ReplyError, ReplyScope, ReplyScopeError, ReplyTo};
    #[cfg(feature = "term-heap-kernel-migration")]
    use super::{
        ReplyScope, ReplyTo, SelectedNodeReplySource, SelectedNodeReplySourceFailure,
        SelectedReplyFailure,
    };

    /// Parse an OTP `{FromPid, Tag}` gen_call reply capability.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn reply_to_from_wire(from: &Term) -> Option<ReplyTo> {
        ReplyTo::from_wire(from)
    }

    /// Build an unscoped reply around an already encoded DREAM term.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn into_unscoped_reply_term(
        reply_to: ReplyTo,
        value: Term,
    ) -> Result<(Term, Term), ReplyError> {
        reply_to.into_unscoped_reply_term(value)
    }

    /// Seal one unscoped selected reply for resident scheduler settlement.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn into_unscoped_reply_recipe<T: Encode>(
        reply_to: ReplyTo,
        value: T,
    ) -> Result<(ReplyTarget, SelectedEncodeRecipe), SelectedReplyFailure<T>> {
        reply_to.into_unscoped_reply_recipe(value)
    }

    /// Seal one Send semantic reply source for the ordered Node HostOp lane.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn into_unscoped_node_reply_source<T: Encode + Send + 'static>(
        reply_to: ReplyTo,
        value: T,
    ) -> Result<(ReplyTarget, SelectedNodeReplySource), SelectedNodeReplySourceFailure<T>> {
        reply_to.into_unscoped_node_reply_source(value)
    }

    /// Verify one VM scope and retain a Send semantic reply source.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn into_scoped_node_reply_source<T: Encode + Send + 'static>(
        reply_to: ReplyTo,
        scope: &ReplyScope,
        value: T,
    ) -> Result<(ReplyTarget, SelectedNodeReplySource), SelectedNodeReplySourceFailure<T>> {
        reply_to.into_scoped_node_reply_source(scope, value)
    }

    /// Verify the VM scope and build a typed reply target plus wire message.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn into_scoped_reply_parts(
        reply_to: ReplyTo,
        scope: &ReplyScope,
        value: impl Encode,
    ) -> Result<(ReplyTarget, Term), ReplyScopeError> {
        reply_to.into_scoped_reply_parts(scope, value)
    }

    /// Verify one selected capability and seal its destination-owned reply.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn into_scoped_reply_parts<T: Encode>(
        reply_to: ReplyTo,
        scope: &ReplyScope,
        value: T,
    ) -> Result<(ReplyTarget, SelectedEncodeRecipe), SelectedReplyFailure<T>> {
        reply_to.into_scoped_reply_parts(scope, value)
    }
}
