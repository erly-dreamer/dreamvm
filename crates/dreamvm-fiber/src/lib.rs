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
//! wrapper to its scheduler is audited in [`future`]. Polling enforces the
//! scheduler-thread pin, while a wrong-thread drop contains the violation
//! without touching thread-affine stack state.
//!
//! Process bodies normally receive a [`Fiber`] through
//! `dreamvm_native::process::ProcessSpec::fiber`. The handle can also be used
//! in runtime integrations that define the body elsewhere:
//!
//! ```
//! use dreamvm_fiber::Fiber;
//! use dreamvm_messaging::Delivery;
//!
//! fn receive_one(fiber: &mut Fiber<'_>) {
//!     match fiber.recv::<u64>() {
//!         Delivery::Call { .. } | Delivery::Cast(_) | Delivery::Info(_) => {}
//!         _ => {}
//!     }
//! }
//! ```
//!
//! See `docs/crates/dreamvm-fiber.md` for the crate contract and
//! `docs/rust-interop/03-env-and-suspend.md` for author guidance.

// The only unsafe code is the pinning-justified `Send` implementation on the
// fiber-future wrapper. `future.rs` documents the invariant, enforces thread
// identity on poll, and safely contains a wrong-thread drop. Everything else
// denies unsafe code.
#![deny(unsafe_code)]

pub mod channel;
pub mod future;
pub mod handle;
pub mod registry;

pub use channel::{Desire, Resume};
pub use future::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, FiberOutcome, TestCoroutine};
pub use handle::{
    CallError, Deadline, EvalError, Fiber, MultiCallOutcome, RecvTimeout, UnroutableDest,
    exit_outcome, normal_result_term,
};
pub use registry::{deposit_pending_fiber, fiber_bootstrap, take_pending_fiber};
