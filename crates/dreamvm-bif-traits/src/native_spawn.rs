//! `NativeSpawner` -- the BIF-visible face of the C1 child-spawn seam.
//!
//! `dreamvm:spawn_native/2,3` must reach `dreamvm-host-runtime`'s
//! `spawn_gen_server` (which needs `&mut Scheduler`) from a `#[bif]` body in
//! `dreamvm-bif-erlang` -- a crate FAR below the scheduler. The same erasure the
//! `ExportLookup` hook uses closes the gap: the concrete spawner is built where
//! `Scheduler` and the child-type registry are nameable (host-runtime), erased
//! to `Arc<dyn NativeSpawner>`, and installed on the per-scheduler
//! `ProcessTable` at daemon boot. The BIF reaches it through `Env`.
//!
//! ## Why the reply is a channel and not a pid
//!
//! A `#[bif]` runs ON the scheduler thread, inside a slot. The child factory
//! needs `&mut Scheduler`, which the scheduler only grants at a SLOT BOUNDARY
//! (`Scheduler::drain_spawn_child_requests`). So the BIF cannot spawn
//! synchronously and cannot block waiting for one -- blocking the scheduler
//! thread on its own drain is a deadlock.
//!
//! Instead the BIF pushes a request, gets this receiver, and returns a TRAP over
//! it: the calling BEAM process parks, the scheduler runs on, drains the request
//! at the boundary, the factory runs under `&mut Scheduler`, and the reply wakes
//! the trap. The caller sees an ordinary synchronous `{ok, Pid}` return. This is
//! the shipped trap seam, not a new mechanism.
//!
//! The reply channel is a `tokio::sync::oneshot` -- a bare future, NOT a runtime
//! handle. Awaiting it needs no reactor, so it resolves identically under the
//! daemon's multi-thread runtime and under the no-runtime boot-eval path.

use erly_symbols::{Atom, Pid};
use tokio::sync::oneshot::Receiver;

/// Why a native-child spawn request could not be issued.
///
/// A failure INSIDE the factory (an `init` that returned `{error, _}`, a name
/// collision, a panic) is not one of these -- it arrives on the reply channel as
/// `Err(String)`, because by then the request was issued successfully.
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

/// The reply a spawn request resolves to: the child's pid, or the typed
/// start failure rendered for the BEAM caller.
pub type NativeSpawnReply = Result<Pid, String>;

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
    /// `init_args_etf` is the init argument term, ETF-encoded: the factory runs
    /// on the scheduler thread and the erly cores speak `erly_etf::Term`, so the
    /// argument crosses the seam as bytes rather than as a `Term` (which is
    /// neither `Send` nor meaningful off its owning arena).
    ///
    /// `name`, when given, is registered onto the child atomically BEFORE its
    /// `init` runs (OTP's `gen:init_it` contract: a collision fails the start,
    /// it does not leave an unregistered server running). `link_to` is linked to
    /// the child before a successful reply resolves. Homes whose init completes
    /// asynchronously defer that link until the init acknowledgement, so a
    /// pre-ack failure is a start failure rather than a linked crash.
    ///
    /// Returns the channel the reply arrives on. `Err` here means the request
    /// was never issued (see [`NativeSpawnError`]).
    fn request_spawn(
        &self,
        ty: &str,
        init_args_etf: Vec<u8>,
        name: Option<Atom>,
        link_to: Pid,
    ) -> Result<Receiver<NativeSpawnReply>, NativeSpawnError>;

    /// Every native child type the linked binary registers. Backs
    /// `dreamvm:native_types/0` and the `UnknownType` diagnostic.
    fn types(&self) -> Vec<String>;
}
