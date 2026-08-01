//! The BIF-visible face of the native child-spawn seam.
//!
//! `dreamvm:spawn_native/2,3` must reach the host runtime's `spawn_gen_server`
//! (which needs `&mut Scheduler`) from a `#[bif]` body in `dreamvm-bif-erlang`,
//! a crate below the scheduler. The same erasure the
//! [`ExportLookup`](crate::ExportLookup) hook uses closes the gap: the concrete
//! spawner is built where the scheduler and the child-type registry are
//! nameable, erased to `Arc<dyn NativeSpawner>`, and installed on the
//! per-scheduler process table at daemon boot. The BIF reaches it through
//! `Env`.
//!
//! ## Why the reply is a channel and not a pid
//!
//! A `#[bif]` runs on the scheduler thread, inside a slot. The child factory
//! needs `&mut Scheduler`, which the scheduler only grants at a slot boundary.
//! So the BIF cannot spawn synchronously and cannot block waiting for one;
//! blocking the scheduler thread on its own drain is a deadlock.
//!
//! Instead the BIF pushes a request, gets this receiver, and returns a trap
//! over it: the calling BEAM process parks, the scheduler runs on, drains the
//! request at the boundary, the factory runs under `&mut Scheduler`, and the
//! reply wakes the trap. The caller sees an ordinary synchronous `{ok, Pid}`
//! return.
//!
//! The reply channel is a `tokio::sync::oneshot`, a bare future rather than a
//! runtime handle. Awaiting it needs no reactor, so it resolves identically
//! under the daemon's multi-thread runtime and under the no-runtime boot-eval
//! path.

use dreamvm_term::{OffHeapTerm, Pid};
use erly_symbols::Atom;
use tokio::sync::oneshot::Receiver;

/// Why a native-child spawn request could not be issued.
///
/// A failure inside the factory (an `init` error, a name collision, or a
/// contained panic) is not one of these. It arrives on the reply channel as an
/// owned BEAM reason because by then the request was issued successfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeSpawnError {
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

/// The installed child-spawn seam. Implemented by `dreamvm-host-runtime`'s
/// `SchedulerNativeSpawner` (which holds the scheduler's `SpawnChildRequest`
/// sender and walks the `NativeChildType` inventory); installed on
/// `ProcessTable` at daemon boot.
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
    /// it does not leave an unregistered server running). `link_to` is linked to
    /// the child before a successful reply resolves. Homes whose init completes
    /// asynchronously defer that link until the init acknowledgement, so a
    /// pre-ack failure is a start failure rather than a linked crash.
    ///
    /// Returns the channel the reply arrives on. `Err` here means the request
    /// was never issued (see [`NativeSpawnError`]).
    ///
    /// # Errors
    ///
    /// Returns [`NativeSpawnError::UnknownType`] when `ty` names no native
    /// child type registered in the linked binary, and
    /// [`NativeSpawnError::SchedulerGone`] when the scheduler has already
    /// shut down and cannot accept the request. A failure inside the child's
    /// own `init` is not one of these: it arrives later on the reply
    /// channel as an `Err(OffHeapTerm)` in [`NativeSpawnReply`].
    fn request_spawn(
        &self,
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<Atom>,
        link_to: Pid,
    ) -> Result<Receiver<NativeSpawnReply>, NativeSpawnError>;

    /// Every native child type the linked binary registers. Backs
    /// `dreamvm:native_types/0` and the `UnknownType` diagnostic.
    fn types(&self) -> Vec<String>;
}
