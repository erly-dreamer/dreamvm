//! Run blocking-style Rust process bodies on VM-owned coroutine stacks.
//!
//! A *fiber* is a cooperative, stackful coroutine: a Rust process body that
//! writes ordinary straight-line code (receive, sleep, send, call) but parks
//! its coroutine at each such operation instead of holding an OS thread. The
//! scheduler performs the requested effect and later resumes the same Rust
//! stack on the same OS thread. Many fibers share one scheduler thread.
//!
//! Each fiber has a normal BEAM pid and mailbox, so it joins links, monitors,
//! distribution, and tracing like any other process. The body never holds
//! direct process-table access: it calls methods on [`Fiber`] to receive,
//! sleep, send, or call; those methods record a [`Desire`] on a per-poll
//! channel, yield the coroutine, and read the scheduler's result on resume.
//!
//! # Quick start
//!
//! A process body receives `&mut Fiber` and drives its mailbox and effects
//! through it. This compiles against the crate as written:
//!
//! ```
//! use dreamvm_fiber::Fiber;
//! use dreamvm_messaging::Delivery;
//!
//! fn worker(fiber: &mut Fiber<'_>) {
//!     loop {
//!         match fiber.recv::<u64>() {
//!             Delivery::Info(0) => break,
//!             Delivery::Info(_) | Delivery::Cast(_) | Delivery::Call { .. } => {}
//!             _ => {}
//!         }
//!     }
//! }
//! ```
//!
//! Application code normally reaches this type through
//! `dreamvm_native::process::ProcessSpec::fiber`, which wraps the body as a
//! [`FiberFuture`] and spawns the process.
//!
//! # Background
//!
//! A fiber is the Rust analogue of a green thread or goroutine. Unlike a
//! Tokio task, the body is stackful: local variables, borrows, and destructors
//! live across a suspension, so the body may use ordinary `!Send` values such
//! as `Rc`. That is sound only because a fiber is permanently pinned to the
//! scheduler thread that first polls it; it never migrates.
//!
//! Messages delivered to a body are detached values, so a parked fiber does
//! not retain a borrow into a movable process heap. Fiber processes also use
//! off-heap message queues for the same ownership reason.
//!
//! # Main entry points
//!
//! - [`Fiber`]: the body's handle for mailbox receives and VM effects.
//! - [`FiberFuture`] and [`FiberBuild`]: the trap future the scheduler polls
//!   and its construction controls. The default configuration also exposes
//!   `FiberOutcome` for its compatibility terminal.
//! - [`Desire`], [`Resume`]: the per-poll request and result protocol between a
//!   suspending method and the scheduler.
//! - [`fiber_bootstrap`]: the synthetic entry BIF that turns a deposited
//!   [`FiberFuture`] into a process trap.
//!
//! # Related crates
//!
//! - `dreamvm-native` exposes `ProcessSpec::fiber`, the public spawn path most
//!   authors use.
//! - `dreamvm-host-runtime` constructs fibers through the process tier.
//! - `dreamvm-sched` owns the process-table effects, mailbox wakeups, timers,
//!   and distribution queues that the desires resolve against.
//!
//! # Runtime stance and limitations
//!
//! Fibers are cooperative and thread-pinned, not a standalone async runtime.
//! The crate contains one audited `unsafe impl Send` on [`FiberFuture`],
//! justified by thread pinning plus a wrong-thread drop that leaks the
//! coroutine rather than run thread-affine destructors; see the safety
//! discussion on [`FiberFuture`].
//!
//! This tier is experimental. The process and safety semantics are settled,
//! but parts of the effect surface and idle scheduling are still maturing. The
//! crate is not a general-purpose green-thread library: it provides no detached
//! fibers and no scheduler of its own.

// The crate's one `unsafe` item is the pinning-justified `Send` implementation
// on the fiber-future wrapper. `future.rs` documents the invariant, enforces
// thread identity on poll, and safely contains a wrong-thread drop.
//
// The level is `deny` rather than `forbid` because that `unsafe impl` is
// unconditional: unlike `dreamvm-gc`'s `unsafe-arena` or
// `dreamvm-jit-cranelift`'s `unsafe-jit`, there is no feature whose absence
// leaves a build with no unsafe item at all, so ADR 0009 section 4's
// `cfg_attr(not(feature = ...), forbid(unsafe_code))` shape has nothing to
// switch on. This is the audited-kernel posture ADR 0013 sanctions and
// `dreamvm-term` uses.
//
// That posture requires the crate root to name the modules allowed to contain
// unsafe, which is why the relaxation is written on the `future` module
// declaration below rather than as an inner attribute in `future.rs`: a module
// cannot quietly grant itself the exemption, and this list is the ledger.
#![deny(unsafe_code)]

pub mod channel;
#[allow(unsafe_code)]
pub mod future;
pub mod handle;
pub mod registry;

pub use channel::{Desire, Resume, TimerDeadline};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use future::FiberOutcome;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use future::selected_normal_completion;
pub use future::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, TestCoroutine};
pub use handle::{
    CallError, EvalError, Fiber, MultiCallOutcome, RecvTimeout, Timeout, UnroutableDest,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use handle::{exit_outcome, normal_result_term};
pub use registry::{deposit_pending_fiber, fiber_bootstrap, take_pending_fiber};
