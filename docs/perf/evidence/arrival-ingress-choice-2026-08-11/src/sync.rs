//! Synchronization facade shared by the physical and bounded Loom builds.

#[cfg(feature = "loom-model")]
pub use loom::sync::atomic::{AtomicU64, AtomicUsize};
#[cfg(feature = "loom-model")]
pub use loom::sync::{Condvar, Mutex, MutexGuard};

// Arc/Weak directory lifetime is deliberately outside the bounded Loom scope.
// Deterministic tests exercise exact old-cell pinning and Weak tombstone reuse.
pub use std::sync::Arc;

#[cfg(not(feature = "loom-model"))]
pub use std::sync::atomic::{AtomicU64, AtomicUsize};
#[cfg(not(feature = "loom-model"))]
pub use std::sync::{Condvar, Mutex, MutexGuard};
