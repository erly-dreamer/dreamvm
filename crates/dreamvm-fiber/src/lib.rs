//! Stackful Rust process fibers integrated with DREAM's scheduler (`ADR 0033`).
//!
//! A fiber is a cooperative, stackful coroutine backed by `corosensei`: a Rust
//! process body written in straight-line style (`recv`, `sleep`, `send`, `call`,
//! `apply`, `eval`) that parks its coroutine stack at each operation rather than
//! blocking an operating-system thread.
//!
//! Because a fiber is permanently pinned to the scheduler shard that first steps
//! it (`MigrationError::PinnedFiberSystemLimit`), its stack may safely hold
//! ordinary `!Send` values such as `std::rc::Rc` across suspension points.
//!
//! # Safety ledger
//!
//! Crate root sets `#![deny(unsafe_code)]`; [`coroutine`] is the single audited
//! module (`#[allow(unsafe_code)]`) implementing `unsafe impl Send` on
//! [`PinnedCoroutine`] with release-build thread-identity checks and wrong-thread
//! drop containment.

#![deny(unsafe_code)]

pub mod channel;
#[allow(unsafe_code)]
pub mod coroutine;
pub mod effects;
pub mod handle;

pub use channel::{FiberDesire, FiberResume, MAX_TEARDOWN_VERBS};
pub use coroutine::{
    DEFAULT_STACK_BYTES, FiberBuild, FiberHostContext, FiberSignalTrapper, FiberStepOutcome,
    FiberTerminal, FiberTimerProvider, IntoProcessExitReason, PinnedCoroutine, ProcessExit,
};
pub use effects::{IntoStopReason, ProcessEffectError, ProcessMonitor};
pub use handle::{
    Delivery, DownObject, Fiber, FiberApplyError, FiberCallError, FiberDest, FiberMultiCallOutcome,
    FiberSendError, FiberTimeout, NodeDownReason, NodeInfo, NodeType, RecvTimeout, ReplyTo,
    SIGNAL_TAG, TrapSignalError, UnreadableMessage, classify_delivery_slab,
};
