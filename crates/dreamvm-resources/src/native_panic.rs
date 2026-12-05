//! Native panic containment primitives.
//!
//! The native panic contract turns a Rust `panic!` inside DREAM's native surface
//! into a contained, typed fault rather than a VM crash. This module provides the two pieces that synchronous native
//! catch sites and the daemon panic hook must agree on:
//!
//! - [`RustPanicMessage`] carries bounded panic text to the destination term
//!   owner, which constructs the BEAM-visible exit reason.
//!
//! - [`CaughtDispatch`] and [`in_caught_dispatch`] mark a synchronous
//!   `catch_unwind` region. The process host, BIF dispatch macro, and JIT use
//!   this guard. Because Rust's panic hook runs before unwinding reaches the
//!   catcher, the daemon hook checks the flag and avoids writing a crash dump
//!   for a panic that is about to be contained.

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::Arc;

/// Hard cap on the byte length of a `{rust_panic, Msg}` message.
///
/// A panic message is diagnostic; bounding it keeps a runaway payload from
/// bloating the exit signal that propagates to every linked / monitoring
/// process. This is a correctness bound.
pub const MAX_PANIC_MSG_BYTES: usize = 256;

/// Bounded, immutable panic text crossing a selected host-effect lane.
///
/// Construction is the only way to create this DTO, so every instance is
/// valid UTF-8 and already satisfies [`MAX_PANIC_MSG_BYTES`]. Cloning shares
/// the immutable allocation. The scheduler can borrow the exact bytes or take
/// a fallible private snapshot before constructing a destination-owned term.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RustPanicMessage {
    text: Arc<str>,
}

/// Exact byte snapshot allocation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RustPanicMessageSnapshotError;

impl std::fmt::Display for RustPanicMessageSnapshotError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("rust panic message snapshot allocation failed")
    }
}

impl std::error::Error for RustPanicMessageSnapshotError {}

impl RustPanicMessage {
    /// Copy one message into bounded immutable host-effect storage.
    #[must_use]
    pub fn new(message: &str) -> Self {
        Self {
            text: Arc::from(truncate_panic_message(message)),
        }
    }

    /// Borrow the complete bounded UTF-8 message.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Borrow the complete bounded byte message.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    /// Copy the complete message into scheduler-owned byte storage.
    ///
    /// Reservation is the only fallible step. Extending the vector cannot
    /// allocate after the exact byte capacity has been admitted.
    ///
    /// # Errors
    ///
    /// Returns [`RustPanicMessageSnapshotError`] when exact byte storage cannot
    /// be reserved. The DTO remains intact for retry.
    pub fn try_snapshot_bytes(&self) -> Result<Vec<u8>, RustPanicMessageSnapshotError> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.text.len())
            .map_err(|_| RustPanicMessageSnapshotError)?;
        bytes.extend_from_slice(self.as_bytes());
        Ok(bytes)
    }
}

/// Truncate `msg` to at most [`MAX_PANIC_MSG_BYTES`] bytes, on a UTF-8 char
/// boundary so the result is always valid text.
///
/// Returns `msg` unchanged when it already fits.
pub fn truncate_panic_message(msg: &str) -> &str {
    if msg.len() <= MAX_PANIC_MSG_BYTES {
        return msg;
    }
    // Walk back from the cap to the nearest char boundary so we never split a
    // multi-byte codepoint.
    let mut end = MAX_PANIC_MSG_BYTES;
    while end > 0 && !msg.is_char_boundary(end) {
        end -= 1;
    }
    &msg[..end]
}

#[cfg(test)]
mod rust_panic_message_tests {
    use super::*;

    #[test]
    fn construction_truncates_on_the_existing_utf8_boundary() {
        // The trailing codepoints differ from the retained prefix, so a
        // truncation that returned the last 255 bytes could not reproduce
        // the expected prefix.
        let wide = format!("{}{}", "あ".repeat(85), "い".repeat(15));
        let message = RustPanicMessage::new(&wide);
        // The cap retains the first 85 whole 'あ' codepoints (255 bytes).
        assert_eq!(message.as_str(), "あ".repeat(85));
        assert!(message.as_bytes().len() <= MAX_PANIC_MSG_BYTES);
        assert!(wide.is_char_boundary(message.as_bytes().len()));
        assert_eq!(message.try_snapshot_bytes().unwrap(), message.as_bytes());
    }

    #[test]
    fn clones_share_one_allocation_until_the_last_drop() {
        let message = RustPanicMessage::new("watcher panic");
        let allocation = Arc::downgrade(&message.text);
        let clone = message.clone();
        assert!(Arc::ptr_eq(&message.text, &clone.text));
        assert_eq!(message, clone);
        assert_eq!(Arc::strong_count(&message.text), 2);

        drop(message);
        assert_eq!(allocation.strong_count(), 1);
        assert_eq!(clone.as_str(), "watcher panic");
        drop(clone);
        assert!(allocation.upgrade().is_none());
    }
}

thread_local! {
    /// Nesting depth of active [`CaughtDispatch`] guards on this thread. `> 0`
    /// means a synchronous native catch_unwind is in progress, so a panic on
    /// this thread is about to be isolated; the daemon panic hook must stay
    /// quiet and skip the crash dump.
    static CAUGHT_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// RAII marker: a synchronous native dispatch catch_unwind is in progress on the
/// current thread.
///
/// Hold it across the `catch_unwind` (drop after it returns). While at least one
/// is live on a thread, [`in_caught_dispatch`] returns `true`, telling the
/// daemon panic hook that a panic on this thread is being isolated and must not
/// trigger the real-crash path. The counter is decremented in `Drop`, which
/// runs even when the guarded region unwinds, so the flag is self-healing.
///
/// The guard is deliberately `!Send`: the depth counter is thread-local, so a
/// live marker must always enter and retire on the same thread.
#[derive(Debug)]
pub struct CaughtDispatch {
    // Private field forces construction through `new` (which increments the
    // depth); a bare literal would decrement in `Drop` without a matching
    // increment.
    _private: (),
    // Raw pointer keeps the guard `!Send` (and `!Sync`) without affecting its
    // size or layout.
    _thread: PhantomData<*const ()>,
}

impl CaughtDispatch {
    /// Enter a caught-dispatch region on the current thread.
    pub fn new() -> Self {
        CAUGHT_DEPTH.with(|d| d.set(d.get() + 1));
        Self {
            _private: (),
            _thread: PhantomData,
        }
    }
}

impl Default for CaughtDispatch {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CaughtDispatch {
    fn drop(&mut self) {
        // `saturating_sub` is defensive: the counter can never legitimately be
        // 0 here (a live guard implies a prior increment), but underflow would
        // be worse than a no-op if it somehow were.
        CAUGHT_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Is a synchronous native catch_unwind in progress on the current thread?
///
/// The daemon panic hook consults this to skip the crash-dump / stderr path for
/// a panic that is about to be caught and isolated; crash-backtrace capture
/// skips when this is `true`.
pub fn in_caught_dispatch() -> bool {
    CAUGHT_DEPTH.with(|d| d.get() > 0)
}

/// Runs `f` inside a contained panic boundary and disposes of any caught
/// panic payload without letting a panicking payload destructor escape.
pub(crate) fn invoke_isolated(f: impl FnOnce()) {
    let _caught = CaughtDispatch::new();
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        && let Err(secondary) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(payload)))
        && let Err(tertiary) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(secondary)))
    {
        std::mem::forget(tertiary);
    }
}
