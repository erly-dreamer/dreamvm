//! Blocking-style Rust processes on VM-owned coroutine stacks.
//!
//! A fiber has a BEAM pid and mailbox. Its body calls methods on [`Fiber`] to
//! receive, sleep, send, or call. Those methods yield the coroutine; the
//! scheduler performs the requested effect and later resumes the same Rust
//! stack. The coroutine never holds direct process-table access.
//!
//! Received deliveries own detached term storage, so a parked fiber does not
//! retain a borrow into a movable process heap. Fibers are pinned to the
//! scheduler thread that first polls them, which permits ordinary `!Send`
//! locals inside the body. The narrow `unsafe impl Send` used to hand the
//! wrapper to its scheduler is audited in [`future`] and protected by runtime
//! poll and drop checks.
//!
//! See `docs/crates/dreamvm-fiber.md` for the crate contract and
//! `docs/rust-interop/03-env-and-suspend.md` for author guidance.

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
