//! Per-VM socket-wire accounting for `erlang:statistics(io)`.
//!
//! OTP counts bytes crossing the `inet_drv` port boundary. DREAM's native TCP,
//! UDP, TLS, and distribution transports bypass that driver, so their objects
//! capture one VM-owned [`IoAccounting`] handle and update it at their wire-I/O
//! completion points. Async work must use the captured handle; it must not try
//! to recover VM identity from scheduler-thread context.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic socket-wire byte totals belonging to one VM.
#[derive(Debug, Default)]
pub struct IoAccounting {
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
}

impl IoAccounting {
    /// Construct zeroed counters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record payload or framed wire bytes received by this VM.
    pub fn record_input(&self, n: usize) {
        if n != 0 {
            self.bytes_in.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    /// Record payload or framed wire bytes written by this VM.
    pub fn record_output(&self, n: usize) {
        if n != 0 {
            self.bytes_out.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    /// Snapshot `(bytes_in, bytes_out)`.
    #[must_use]
    pub fn totals(&self) -> (u64, u64) {
        (
            self.bytes_in.load(Ordering::Relaxed),
            self.bytes_out.load(Ordering::Relaxed),
        )
    }
}

thread_local! {
    static STANDALONE: Arc<IoAccounting> = Arc::new(IoAccounting::new());
}

/// Clone the current VM's handle at a synchronous construction boundary.
///
/// Direct no-scheduler tests receive a per-thread standalone handle. Callers
/// must move the returned `Arc` into any async or background object.
#[must_use]
pub fn current_or_standalone() -> Arc<IoAccounting> {
    dreamvm_resources_current().unwrap_or_else(|| STANDALONE.with(Arc::clone))
}

fn dreamvm_resources_current() -> Option<Arc<IoAccounting>> {
    crate::vm_settings::current_io_accounting()
}

#[cfg(test)]
mod tests {
    use super::IoAccounting;

    #[test]
    fn independent_handles_accumulate_without_cross_talk() {
        let a = IoAccounting::new();
        let b = IoAccounting::new();

        a.record_output(5);
        b.record_input(3);
        a.record_output(7);

        assert_eq!(a.totals(), (0, 12));
        assert_eq!(b.totals(), (3, 0));
    }

    #[test]
    fn zero_byte_transfers_are_not_counted() {
        let accounting = IoAccounting::new();
        accounting.record_output(0);
        accounting.record_input(0);
        assert_eq!(accounting.totals(), (0, 0));
    }
}
