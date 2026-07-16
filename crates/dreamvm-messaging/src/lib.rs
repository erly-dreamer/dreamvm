//! Typed mailbox protocols for native DREAM processes.
//!
//! This crate defines request/reply types, OTP destination forms, and the
//! [`Delivery`] values returned by native receive operations. Most applications
//! use these items through `dreamvm_native::messaging` or
//! `dreamvm_native::prelude`.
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
//! [`classify`] decodes ordinary messages, gen_call and gen_cast envelopes,
//! monitor downs, and trapped exits into [`Delivery`]. A message that does not
//! match the chosen protocol remains available as [`Delivery::Foreign`] with
//! its original detached term intact. [`classify_with_kernel`] additionally
//! recognizes node, signal, and pg notifications selected by a [`KernelMask`].
//!
//! [`ReplyTo`] answers a received call through its native process context or
//! the VM-scoped host facade. A capability parsed from a raw envelope inside
//! an in-scheduler native call uses
//! [`ReplyTo::reply_in_env`] with [`EnvOps`](dreamvm_bif_traits::EnvOps).
//! [`Dest`] and [`IntoDest`] represent the destination forms accepted by OTP
//! calls. [`ProcessMonitor`] and [`ProcessEffectError`] are shared by the
//! native process homes.
//!
//! Deliveries own all detached term storage. A process may therefore keep a
//! delivery across a cooperative suspension without retaining a borrow into a
//! movable process heap.

// The messaging vocabulary reaches no privileged VM effect except through the
// `Env` facade; it has no reason to touch `unsafe`.
#![forbid(unsafe_code)]

// `#[derive(Request)]` emits `impl ::dreamvm_messaging::Request`; alias self so
// that path resolves inside this crate too (the serde `extern crate self`
// pattern), letting the crate's own tests + examples use the derive.
extern crate self as dreamvm_messaging;

mod delivery;
mod dest;
mod env_import;
mod gen_call;
mod kernel;
mod lifecycle;
mod reply;
mod request;

#[cfg(test)]
mod tests;

pub use delivery::{Delivery, classify, classify_with_kernel, classify_with_kernel_scoped};
pub use dest::{Dest, DestError, IntoDest};
pub use env_import::EnvImportHost;
pub use gen_call::{GenCallError, GenCallRef, gen_call_send};
pub use kernel::{NodeDownReason, NodeInfo, NodeType};
pub use lifecycle::{ProcessEffectError, ProcessMonitor};
pub use reply::{ReplyError, ReplyScope, ReplyScopeError, ReplyTo};
pub use request::Request;

/// The kernel-subscription vocabulary the `Env` verbs take and `ProcessFlags`
/// stores, re-exported from `dreamvm-bif-traits` (its home layer) so a native
/// author reaches it through `dreamvm-messaging` like the rest of the surface.
pub use dreamvm_bif_traits::{KernelMask, Sig};

/// The application-facing owner for arbitrary BEAM values carried by
/// deliveries and destinations.
pub use dreamvm_nif::OwnedTerm;

/// `#[derive(Request)]` with `#[reply(T)]` -- emits `impl Request` naming the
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
    use dreamvm_nif::Encode;
    use dreamvm_term::Term;

    pub use super::reply::ReplyTarget;
    use super::{ReplyError, ReplyScope, ReplyScopeError, ReplyTo};

    /// Parse an OTP `{FromPid, Tag}` gen_call reply capability.
    #[must_use]
    pub fn reply_to_from_wire(from: &Term) -> Option<ReplyTo> {
        ReplyTo::from_wire(from)
    }

    /// Build an unscoped reply around an already encoded DREAM term.
    pub fn into_unscoped_reply_term(
        reply_to: ReplyTo,
        value: Term,
    ) -> Result<(Term, Term), ReplyError> {
        reply_to.into_unscoped_reply_term(value)
    }

    /// Verify the VM scope and build a typed reply target plus wire message.
    pub fn into_scoped_reply_parts(
        reply_to: ReplyTo,
        scope: &ReplyScope,
        value: impl Encode,
    ) -> Result<(ReplyTarget, Term), ReplyScopeError> {
        reply_to.into_scoped_reply_parts(scope, value)
    }
}
