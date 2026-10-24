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
//! A native DREAM process receives a canonical owned value. [`classify`]
//! inspects it through a bounded session and returns a [`Delivery`]: a typed
//! [`Delivery::Call`] when the envelope matches and its payload decodes as the
//! protocol `T`, or a [`Delivery::Foreign`] carrying the untouched original
//! owner when the payload has another valid shape. If the decoder refuses
//! projection or output storage, [`Delivery::DecodeRejected`] carries the
//! complete original envelope and the codec rejection. That refusal is a
//! terminal receive result, so callers can inspect or retry the source without
//! the mailbox owner spinning on the same message.
//!
//! # Main entry points
//!
//! - [`classify`] decodes one mailbox term into a [`Delivery<T>`], recognizing
//!   the kernel event sources enabled by its [`KernelMask`] argument.
//! - [`Delivery`] is the result: call, cast, info, down, exit, signal, node,
//!   pg, foreign, or a source-preserving decode rejection.
//! - [`ReplyTo`] is the single-use reply capability carried by
//!   [`Delivery::Call`].
//! - [`Request`] and its derive associate a request type with its reply type.
//! - [`Dest`] and [`IntoDest`] name the destination forms accepted by OTP
//!   calls: pid, registered name, `{name, node}`, `global`, and `via`.
//! - [`Timeout`] represents a finite request deadline or an unbounded wait.
//! - [`ProcessCallError`] preserves request failures and exact typed-decode
//!   sources across native process homes.
//! - [`ProcessMonitor`] wraps a monitor ref so it compares directly with the
//!   one carried by [`Delivery::Down`].
//!
//! # Related crates
//!
//! Application authors normally reach these types through the `dreamvm-native`
//! facade (`dreamvm_native::messaging`). `dreamvm-term` supplies the canonical
//! owned storage the deliveries own, and `erly-symbols` supplies the
//! canonical pid, ref, and atom identities this crate wraps.
//!
//! # Runtime stance
//!
//! This crate is data only. It performs no I/O, holds no scheduler or runtime
//! handle, and has no dependency on Tokio, the process table, or the VM.
//! Runtime effects cross the selected owner boundary and an opaque VM scope
//! supplied by the runtime facade.
//!
//! Every [`Delivery`] owns its canonical [`OwnedTerm`] storage, so a native
//! process can keep one across a cooperative suspension (a receive that
//! yields, then resumes) without retaining a borrow into a movable process
//! heap.

// The messaging vocabulary has no reason to touch `unsafe`.
#![forbid(unsafe_code)]

// `#[derive(Request)]` emits `impl ::dreamvm_messaging::Request`; alias self so
// that path resolves inside this crate too (the serde `extern crate self`
// pattern), letting the crate's own tests + examples use the derive.
extern crate self as dreamvm_messaging;

#[path = "selected_delivery.rs"]
mod delivery;
mod dest;
#[path = "selected_kernel.rs"]
mod kernel;
mod lifecycle;
mod timeout;
pub use timeout::Timeout;
mod process_apply;
mod process_call;
#[path = "selected_reply.rs"]
mod reply;
mod request;

pub use delivery::{Delivery, DownObject, classify, classify_scoped};
pub use delivery::{
    OpenGenServerDelivery, OpenGenServerDeliveryProgress, OpenGenServerDeliverySession,
    SelectedDeliveryProgress, SelectedDeliverySession, classify_open_gen_server,
};
pub use dest::{Dest, DestCohortForward, DestCohortInverse, DestCohortTransfer, IntoDest};
pub use kernel::{NodeDownReason, NodeInfo, NodeType};
pub use lifecycle::{ProcessEffectError, ProcessMonitor};
pub use process_apply::{
    ProcessApplyArguments, ProcessApplyError, ProcessApplyResult, ProcessApplyTarget,
    process_import_failure,
};
pub use process_call::{ProcessCallError, UnroutableDest};
pub use reply::{ReplyError, ReplyScope, ReplyScopeError, ReplyTo};
pub use reply::{
    SelectedNodeReplyPanic, SelectedNodeReplyPreparation, SelectedNodeReplySourceFailure,
    SelectedNodeSource, SelectedReplyFailure,
};
pub use request::{ProcessRequestEnvelope, Request};

#[cfg(test)]
mod timeout_tests {
    use super::Timeout;
    use std::time::Duration;

    #[test]
    fn timeout_lowering_never_shortens_a_finite_wait() {
        assert_eq!(Timeout::from(Duration::ZERO).as_relative_ms(), Some(0));
        assert_eq!(
            Timeout::from(Duration::from_nanos(1)).as_relative_ms(),
            Some(1)
        );
        assert_eq!(
            Timeout::from(Duration::from_millis(1) + Duration::from_nanos(1)).as_relative_ms(),
            Some(2)
        );
        assert_eq!(
            Timeout::from(Duration::new(u64::MAX, 999_999_999)).as_relative_ms(),
            Some(u64::MAX)
        );
        assert_eq!(Timeout::infinity().as_relative_ms(), None);
    }
}

/// The kernel-subscription vocabulary native process homes take and
/// `ProcessFlags` stores, re-exported from `dreamvm-bif-traits` so authors reach it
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
/// process authors receive reply capabilities through typed deliveries;
/// runtime adapters settle the exact tag and reply through their VM owner.
#[doc(hidden)]
pub mod runtime {
    pub use dreamvm_nif::{Encode, EncodeRecipe};

    pub use super::reply::ReplyTarget;
    use super::{
        ReplyScope, ReplyTo, SelectedNodeReplySourceFailure, SelectedNodeSource,
        SelectedReplyFailure,
    };

    /// Seal one unscoped selected reply for resident scheduler settlement.
    #[allow(
        clippy::result_large_err,
        reason = "the delegated failure preserves the exact reply source and roles without allocating an error wrapper"
    )]
    pub fn into_unscoped_reply_recipe<T: Encode>(
        reply_to: ReplyTo,
        value: T,
    ) -> Result<(ReplyTarget, EncodeRecipe), SelectedReplyFailure<T>> {
        reply_to.into_unscoped_reply_recipe(value)
    }

    /// Seal one Send semantic reply source for the ordered Node HostOp lane.
    pub fn into_unscoped_node_reply_source<T: Encode + Send + 'static>(
        reply_to: ReplyTo,
        value: T,
    ) -> Result<(ReplyTarget, SelectedNodeSource), SelectedNodeReplySourceFailure<T>> {
        reply_to.into_unscoped_node_reply_source(value)
    }

    /// Verify one VM scope and retain a Send semantic reply source.
    pub fn into_scoped_node_reply_source<T: Encode + Send + 'static>(
        reply_to: ReplyTo,
        scope: &ReplyScope,
        value: T,
    ) -> Result<(ReplyTarget, SelectedNodeSource), SelectedNodeReplySourceFailure<T>> {
        reply_to.into_scoped_node_reply_source(scope, value)
    }

    /// Verify one selected capability and seal its destination-owned reply.
    #[allow(
        clippy::result_large_err,
        reason = "the delegated failure preserves the exact reply source and roles without allocating an error wrapper"
    )]
    pub fn into_scoped_reply_parts<T: Encode>(
        reply_to: ReplyTo,
        scope: &ReplyScope,
        value: T,
    ) -> Result<(ReplyTarget, EncodeRecipe), SelectedReplyFailure<T>> {
        reply_to.into_scoped_reply_parts(scope, value)
    }
}
