//! The BIF-visible face of the native child-spawn seam.
//!
//! `dreamvm:spawn_native/2,3` must reach the host runtime's `spawn_gen_server`
//! (which needs `&mut Scheduler`) from a `#[bif]` body in `dreamvm-bif-erlang`,
//! a crate below the scheduler. The same erasure the
//! [`ExportLookup`](crate::ExportLookup) hook uses closes the gap: the concrete
//! spawner is built where the scheduler and the child-type registry are
//! nameable, erased to `Arc<dyn NativeSpawner>`, and installed through the
//! scheduler's capability boundary at daemon boot. The current scheduler then
//! retains it in its sole process-store slot. The BIF reaches it through
//! `Env`.
//!
//! ## Why the reply is an owned future and not a pid
//!
//! A `#[bif]` runs on the scheduler thread, inside a slot. The child factory
//! needs `&mut Scheduler`, which the scheduler only grants at a slot boundary.
//! So the BIF cannot spawn synchronously and cannot block waiting for one;
//! blocking the scheduler thread on its own drain is a deadlock.
//!
//! Instead the BIF pushes a request and returns a cancellation-owning future as
//! a trap. The calling BEAM process parks while the scheduler accepts and
//! drives the child transaction. The future owns cleanup until the poll that
//! returns the PID. Dropping it before that poll cancels admission or closes
//! the exact admitted generation, including while initialization is pending.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;

use dreamvm_term::{OffHeapTerm, Pid};
use erly_symbols::Atom;

/// Why a native-child spawn request could not be issued.
///
/// A failure inside the factory (an `init` error, a name collision, or a
/// contained panic) is not one of these. It arrives through the returned future
/// as an owned BEAM reason because by then the request was issued successfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeSpawnError {
    /// This VM has no native child registry installed.
    NotSupported,
    /// No native child type is registered under this name. The message names
    /// the registered set, because the overwhelmingly likely cause is a typo or
    /// a native crate that was not linked into this binary.
    UnknownType {
        /// The type the caller asked for.
        requested: String,
        /// Every type the linked binary DOES register.
        known: Vec<String>,
    },
    /// The scheduler is gone (shutdown raced the spawn).
    SchedulerGone,
}

/// The reply a spawn request resolves to: the child's pid, or its exact BEAM
/// start-failure reason.
pub type NativeSpawnReply = Result<Pid, OffHeapTerm>;

/// Cancellation-owning future for one exact native child request.
///
/// Dropping this value cancels admission or closes the admitted generation.
/// A successful PID is accepted only in the poll that returns it.
pub type NativeSpawnFuture = Pin<Box<dyn Future<Output = NativeSpawnReply> + Send + 'static>>;

/// Opaque current-resident authority carried into native child admission.
///
/// The process layer is the only production constructor. The host runtime
/// consumes and downcasts the payload without exposing PID-generation facts to
/// a BIF body.
#[doc(hidden)]
pub struct NativeSpawnOrigin(Box<dyn Any + Send>);

impl NativeSpawnOrigin {
    /// Erase one process-layer exact requester authority.
    #[doc(hidden)]
    #[must_use]
    pub fn erase(authority: impl Any + Send) -> Self {
        Self(Box::new(authority))
    }

    /// Recover the exact process-layer requester authority in its owner.
    #[doc(hidden)]
    pub fn downcast<T: Any + Send>(self) -> Result<T, Self> {
        match self.0.downcast::<T>() {
            Ok(authority) => Ok(*authority),
            Err(authority) => Err(Self(authority)),
        }
    }
}

/// The installed child-spawn seam. Implemented by `dreamvm-host-runtime`'s
/// `SchedulerNativeSpawner` (which holds the scheduler's `SpawnChildRequest`
/// sender and walks the `NativeChildType` inventory); installed through the
/// scheduler-owned capability boundary at daemon boot.
///
/// Object-safe by construction: the BIF surface holds it as
/// `Arc<dyn NativeSpawner>`.
pub trait NativeSpawner: Send + Sync {
    /// Issue a spawn of the registered native child type `ty`.
    ///
    /// `init_args` is detached from the caller's process heap before it crosses
    /// this channel. Typed native services decode it directly. Adapters whose
    /// callback API explicitly uses ETF perform that conversion at their own
    /// boundary.
    ///
    /// `name`, when given, is registered onto the child atomically before its
    /// `init` runs (OTP's `gen:init_it` contract: a collision fails the start,
    /// it does not leave an unregistered server running). `origin` is exact
    /// current-resident authority minted by the process layer. It authorizes
    /// both admission and the ready link without exposing generation facts to
    /// the BIF. The link commits after successful initialization and before the
    /// returned future can produce the child PID.
    ///
    /// Returns the cancellation-owning result future. `Err` here means the
    /// request was never issued (see [`NativeSpawnError`]).
    ///
    /// # Errors
    ///
    /// Returns [`NativeSpawnError::UnknownType`] when `ty` names no native
    /// child type registered in the linked binary, and
    /// [`NativeSpawnError::SchedulerGone`] when the scheduler has already
    /// shut down and cannot accept the request. A failure inside the child's
    /// own `init` is not one of these: it arrives later through the future as an
    /// `Err(OffHeapTerm)` in [`NativeSpawnReply`].
    fn request_spawn(
        &self,
        origin: NativeSpawnOrigin,
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<Atom>,
    ) -> Result<NativeSpawnFuture, NativeSpawnError>;

    /// Every native child type the linked binary registers. Backs
    /// `dreamvm:native_types/0` and the `UnknownType` diagnostic.
    fn types(&self) -> Vec<String>;
}
