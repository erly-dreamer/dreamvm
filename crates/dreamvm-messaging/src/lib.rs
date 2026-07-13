//! `dreamvm-messaging` -- the native messaging vocabulary (v0.8 C2,
//! `docs/rust-interop/04-messaging.md`).
//!
//! The typed surface a native process reaches for when it speaks the OTP
//! mailbox protocol. It composes the codec ([`dreamvm_nif`]) with the call
//! context ([`dreamvm_bif_traits`]) into the messaging layer every service
//! tier wraps:
//!
//! - [`Delivery<T>`] -- the OTP envelope unwrapped exactly once ([`classify`]).
//!   An Elixir `GenServer.call` and a native `.call()` land in the SAME match
//!   arm. `Delivery::Foreign` is a variant of the enum itself, so rustc's
//!   ordinary match-exhaustiveness makes the open world unskippable.
//! - [`ReplyTo`] -- the typed reply capability (DATA, not a connection). Its
//!   [`ReplyTo::reply`] is POLE-GENERIC: a reply is a SEND, not a suspend, so a
//!   `NoSuspend` callback replies exactly like a fiber.
//! - [`Request`] -- one call shape defined once, consumed by every caller tier.
//! - [`Dest`] / [`IntoDest`] -- the full OTP destination grammar.
//! - [`gen_call_send`] -- the internal gen_call CLIENT wire helper the tiers
//!   wrap.
//! - [`ProcessMonitor`] / [`ProcessEffectError`] -- the lifecycle vocabulary
//!   shared by every application-facing process home.
//!
//! ## The owned-delivery invariant (load-bearing)
//!
//! `Delivery<T>` borrows NOTHING from the fiber or its `Env` -- it owns its
//! detached [`OffHeapTerm`](dreamvm_term::OffHeapTerm) backings outright. That
//! is the single fact the whole suspend borrow story rests on (`03`): an owned
//! `Delivery` survives a suspend, and so does a [`Delivery::borrow`] of it,
//! because no collection moves detached storage. A `'a`-tied zero-copy
//! `Delivery` is rejected by construction. Tribunal F3-positive pins it.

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

pub use delivery::{Delivery, classify, classify_with_kernel};
pub use dest::{Dest, DestError, IntoDest};
pub use env_import::EnvImportHost;
pub use gen_call::{GenCallError, GenCallRefs, gen_call_send};
pub use kernel::{NodeDownReason, NodeInfo, NodeType};
pub use lifecycle::{ProcessEffectError, ProcessMonitor};
pub use reply::{ReplyError, ReplyHost, ReplyTo};
pub use request::Request;

/// The kernel-subscription vocabulary the `Env` verbs take and `ProcessFlags`
/// stores, re-exported from `dreamvm-bif-traits` (its home layer) so a native
/// author reaches it through `dreamvm-messaging` like the rest of the surface.
pub use dreamvm_bif_traits::{KernelMask, Sig};

/// The detached term backing [`Delivery::Foreign`] and the `Down`/`Exit`
/// reasons expose. Re-exported so matching those arms needs no direct
/// `dreamvm-term` dependency.
pub use dreamvm_term::OffHeapTerm;

/// `#[derive(Request)]` with `#[reply(T)]` -- emits `impl Request` naming the
/// associated `Reply` type. Re-exported from `dreamvm-nif-derive` so a protocol
/// crate needs only `dreamvm-messaging` in scope.
pub use dreamvm_nif_derive::Request;

/// Trait-only path for facades that provide their own derive expansion.
#[doc(hidden)]
pub mod traits {
    pub use super::request::Request;
}
