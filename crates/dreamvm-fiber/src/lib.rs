//! `dreamvm-fiber` -- the fiber process tier (v0.8 D3, experimental).
//!
//! A fiber is a BEAM-visible process whose body is blocking-STYLE Rust on a
//! VM-owned stack: a [`corosensei`] coroutine wrapped as the trap future
//! living in the SHIPPED `Process.pending_trap` slot, polled by the
//! scheduler's `resume_completed_traps` -- the composition proven by
//! `spikes/fiber-integration` with zero new VM seams.
//!
//! The tier contract, the ownership triangle (`Fiber` derefs to its
//! `Env<CanSuspend>`; `Delivery` is fully owned), the borrow law, and the
//! ONE audited `unsafe impl Send` (sound under the R5 pin + home-thread
//! drops) are specified in `docs/crates/dreamvm-fiber.md` and
//! `docs/rust-interop/03-env-and-suspend.md`. The resume protocol mirrors
//! the shipped per-poll ambient-arena mechanism: the poller installs an
//! ambient fiber channel around each poll; a suspending verb writes its
//! park DESIRE there and yields; the poller (which holds `&mut Process`)
//! applies the desire to process state -- the future itself never touches
//! the `Process`.
//!
//! Build order (session plan `d3-fiber-impl-plan.md`): the `FiberFuture`
//! core + resume protocol land next; then the suspend verbs (recv -> A5
//! AwaitMailbox, sleep -> timer, call -> gen_call + refs await, eval ->
//! HostOp::Eval), the R5 pin, and the panic/kill paths.

// The ONE unsafe this crate carries is the pinning-justified
// `unsafe impl Send` on the dedicated fiber-future newtype (ADR 0033),
// scoped to `future.rs` (module-level `allow` with the audit in its
// docs + debug thread-identity assertions). Everything else denies.
#![deny(unsafe_code)]

pub mod channel;
pub mod future;
pub mod handle;
pub mod registry;

pub use channel::{Desire, Resume};
pub use future::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, FiberOutcome};
pub use handle::{
    CallError, Deadline, Fiber, RecvTimeout, UnroutableDest, exit_outcome, normal_result_term,
};
pub use registry::{deposit_pending_fiber, fiber_bootstrap, take_pending_fiber};
