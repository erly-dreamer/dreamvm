//! Socket statistics, deferred shutdown and output subscriptions.

use super::*;

// OTP inet_drv retains incremental floating histories. This scalar lock
// serializes counters and preadmitted output-empty associations. Notice
// publication and wake callbacks run only after releasing this lock.
#[derive(Debug, Default)]
pub(crate) struct SocketStatsHistory {
    recv_avg: f64,
    recv_dvi: f64,
    send_avg: f64,
    pub(super) deferred_shutdown: Option<PreparedDeferredShutdown>,
    pub(super) empty_out_first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    pub(super) empty_out_batches: Option<Vec<OutputSubscriptionBatch>>,
    pub(crate) output_cohort: Arc<SocketOutputCohort>,
    pub(crate) output_busy: bool,
    // Original Home owns the Closing seat until this exact output reaches zero.
    pub(super) closing_notify: Option<Arc<tokio::sync::Notify>>,
}

// Original weak resource avoids a Stats -> SocketInner -> Stats ownership cycle.
pub(crate) struct PreparedDeferredShutdown {
    source: dreamvm_resources::WeakResource<SocketState>,
    how: std::net::Shutdown,
    notice: dreamvm_resources::socket_delivery::PreparedSocketNotice,
}

impl std::fmt::Debug for PreparedDeferredShutdown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedDeferredShutdown")
            .field("how", &self.how)
            .finish_non_exhaustive()
    }
}

impl PreparedDeferredShutdown {
    pub(crate) fn new(
        source: dreamvm_resources::WeakResource<SocketState>,
        how: std::net::Shutdown,
        notice: dreamvm_resources::socket_delivery::PreparedSocketNotice,
    ) -> Self {
        Self {
            source,
            how,
            notice,
        }
    }

    fn finish(self) {
        let Some(source) = self.source.upgrade() else {
            return;
        };
        let Ok(inner) = source.with_value(SocketState::clone_inner) else {
            return;
        };
        if !socket_driver_is_connected(&inner) {
            return;
        }
        match inner.socket_fd.shutdown(self.how) {
            Ok(()) => {
                inner
                    .io_terminal
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .shutdown_wr_done = true;
                if self.how == std::net::Shutdown::Both {
                    inner.shutdown.notify_waiters();
                }
            }
            Err(error) => {
                // tcp_shutdown_error calls tcp_send_or_shutdown_error directly;
                // it does not apply tcp_send_error's EPIPE reset conversion.
                let active = inner
                    .active_budget
                    .load(std::sync::atomic::Ordering::SeqCst)
                    != 0;
                let shown_reset = error.raw_os_error() == Some(libc::ECONNRESET)
                    && inner
                        .show_econnreset
                        .load(std::sync::atomic::Ordering::Relaxed);
                {
                    let mut terminal = inner
                        .io_terminal
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    terminal.read_closed = true;
                    terminal.write_closed = true;
                    terminal.active_notice = None;
                    if !active {
                        // tcp_inet_output replies at the low watermark before
                        // the subsequent zero-queue tcp_shutdown_async. There is
                        // no blocking caller left to receive this shutdown error.
                        let reason = if shown_reset {
                            TerminalReason::ConnectionReset
                        } else {
                            TerminalReason::Closed
                        };
                        terminal.delayed_read = Some(reason);
                        terminal.delayed_write = Some(reason);
                    }
                }
                let _ = inner.socket_fd.shutdown_terminal(std::net::Shutdown::Both);
                inner.shutdown.notify_waiters();
                let close_port = active
                    && inner
                        .exit_on_close
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0;
                self.notice.commit_driver_failure(
                    if active && shown_reset {
                        Some(erly_symbols::Atom::known("econnreset"))
                    } else {
                        None
                    },
                    active && inner.tcp_callback.claim_closed_notice(),
                    close_port,
                );
            }
        }
    }
}

// inet_drv accepts a one-byte unknown direction while output is pending;
// it installs no pending flag. With an empty queue the syscall rejects it.
pub(crate) fn socket_shutdown_driver_invalid(inner: &SocketInner) -> std::io::Result<()> {
    let history = inner
        .stats
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let pending = inner
        .stats
        .pending_send
        .load(std::sync::atomic::Ordering::SeqCst);
    drop(history);
    if pending != 0 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(libc::EINVAL))
    }
}

/// Existing terminal state carries descriptor disconnect independently of
/// explicit Resource close, whose notify may bypass delayed receive errors.
pub(crate) fn socket_driver_is_connected(inner: &SocketInner) -> bool {
    if *inner.role.lock().expect("TCP role mutex poisoned") != TcpRole::Connected {
        return false;
    }
    let terminal = inner
        .io_terminal
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    !(inner.closed.load(std::sync::atomic::Ordering::Acquire)
        || terminal.read_closed && terminal.write_closed)
}

/// Recheck the actual driver queue under its existing scalar lock before effect.
pub(crate) fn socket_shutdown_driver_or_defer(
    inner: &SocketInner,
    how: std::net::Shutdown,
    mut prepared: PreparedDeferredShutdown,
) -> std::io::Result<()> {
    let mut history = inner
        .stats
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if inner
        .stats
        .pending_send
        .load(std::sync::atomic::Ordering::SeqCst)
        == 0
    {
        drop(history);
        drop(prepared);
        return socket_shutdown_driver_immediate(inner, how);
    }
    if let Some(original) = history.deferred_shutdown.as_mut() {
        if how == std::net::Shutdown::Write {
            original.how = how;
        }
        drop(history);
        drop(prepared);
    } else {
        prepared.how = how;
        history.deferred_shutdown = Some(prepared);
        drop(history);
    }
    Ok(())
}

// OTP tcp_inet_output publishes output-empty subscribers before deferred shutdown.
pub(super) fn publish_output_drain(
    deferred: Option<PreparedDeferredShutdown>,
    first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    batches: Option<Vec<OutputSubscriptionBatch>>,
) {
    let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        publish_empty_out_notices(first, batches)
    }))
    .err();
    let later = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(deferred) = deferred {
            deferred.finish();
        }
    }))
    .err();
    match (incident, later) {
        (Some(first), Some(later)) => {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)));
            std::panic::resume_unwind(first);
        }
        (Some(incident), None) | (None, Some(incident)) => std::panic::resume_unwind(incident),
        (None, None) => {}
    }
}

// One preadmitted association batch, matching inet_drv's first subscriber
// followed by insertion after that first seat. It is not a delivery queue.
#[derive(Debug)]
pub(super) struct OutputSubscriptionBatch {
    first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    rest: Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    next: Option<Vec<OutputSubscriptionBatch>>,
}

/// Allocation-complete subscriber custody before the scalar snapshot commits.
#[derive(Debug)]
pub(crate) struct PreparedOutputSubscriptions {
    stats: Arc<SocketStats>,
    batch: Option<Vec<OutputSubscriptionBatch>>,
}

impl PreparedOutputSubscriptions {
    pub(crate) fn try_new(
        stats: Arc<SocketStats>,
        mut notices: Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    ) -> Result<
        Self,
        (
            std::collections::TryReserveError,
            Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
        ),
    > {
        let mut batch = Vec::new();
        if let Err(error) = batch.try_reserve_exact(1) {
            return Err((error, notices));
        }
        let first = if notices.is_empty() {
            None
        } else {
            Some(notices.remove(0))
        };
        batch.push(OutputSubscriptionBatch {
            first,
            rest: notices,
            next: None,
        });
        Ok(Self {
            stats,
            batch: Some(batch),
        })
    }

    /// Capture the exact quantity and install every duplicate subscription once.
    /// A zero snapshot returns original unused credits for postloan cancellation.
    pub(crate) fn commit(mut self) -> (u32, Option<Self>) {
        let mut history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = self
            .stats
            .pending_send
            .load(std::sync::atomic::Ordering::SeqCst);
        if pending == 0 {
            drop(history);
            return (0, Some(self));
        }
        let mut batch = self
            .batch
            .take()
            .expect("one subscription batch commits once");
        if history.empty_out_first.is_none() {
            history.empty_out_first = batch[0].first.take();
        }
        batch[0].next = history.empty_out_batches.take();
        history.empty_out_batches = Some(batch);
        drop(history);
        (pending as u32, None)
    }
}

pub(super) fn publish_empty_out_notices(
    first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    mut batches: Option<Vec<OutputSubscriptionBatch>>,
) {
    // Callback panics cannot strand later accepted subscription credits.
    let mut incident = None;
    let mut publish = |notice: dreamvm_resources::socket_delivery::PreparedSocketNotice| {
        if let Err(payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notice.commit()))
        {
            if incident.is_none() {
                incident = Some(payload);
            } else {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)));
            }
        }
    };
    if let Some(first) = first {
        publish(first);
    }
    while let Some(mut batch) = batches {
        let mut node = batch
            .pop()
            .expect("one preadmitted batch owns one metadata node");
        assert!(batch.is_empty());
        batches = node.next.take();
        while let Some(notice) = node.rest.pop() {
            publish(notice);
        }
        if let Some(first) = node.first.take() {
            publish(first);
        }
    }
    if let Some(incident) = incident {
        std::panic::resume_unwind(incident);
    }
}

/// Per-socket driver counters and the exact accepted ordinary send remainder.
/// The scalar history lock serializes each producer and query cohort; relaxed
/// atomics remain the compatibility projections used by existing observers.
#[derive(Debug)]
pub(crate) struct SocketStats {
    pub(crate) history: std::sync::Mutex<SocketStatsHistory>,
    pub(super) pending_send: std::sync::atomic::AtomicU64,
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    pub(crate) recv_oct: std::sync::atomic::AtomicU64,
    pub(crate) recv_cnt: std::sync::atomic::AtomicU64,
    pub(crate) recv_max: std::sync::atomic::AtomicU64,
    pub(crate) send_oct: std::sync::atomic::AtomicU64,
    pub(crate) send_cnt: std::sync::atomic::AtomicU64,
    pub(crate) send_max: std::sync::atomic::AtomicU64,
}

impl Drop for SocketStats {
    fn drop(&mut self) {
        // Final socket custody cancels unused credits without recursive batch
        // destruction. No history guard or queue publication is retained.
        let history = self
            .history
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let deferred = history.deferred_shutdown.take();
        let first = history.empty_out_first.take();
        let mut batches = history.empty_out_batches.take();
        drop(deferred);
        drop(first);
        while let Some(mut batch) = batches {
            let mut node = batch.pop().expect("one preadmitted subscription node");
            batches = node.next.take();
            drop(node);
        }
    }
}

impl SocketStats {
    pub(super) fn io_accounting(&self) -> Arc<dreamvm_resources::io_accounting::IoAccounting> {
        Arc::clone(&self.io_accounting)
    }

    pub(crate) fn new(io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>) -> Self {
        Self {
            history: std::sync::Mutex::new(SocketStatsHistory::default()),
            pending_send: std::sync::atomic::AtomicU64::new(0),
            io_accounting,
            recv_oct: std::sync::atomic::AtomicU64::new(0),
            recv_cnt: std::sync::atomic::AtomicU64::new(0),
            recv_max: std::sync::atomic::AtomicU64::new(0),
            send_oct: std::sync::atomic::AtomicU64::new(0),
            send_cnt: std::sync::atomic::AtomicU64::new(0),
            send_max: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Record one completed receive of `n` bytes: bump `recv_oct` by `n`,
    /// `recv_cnt` by one, and raise `recv_max` to `n` if larger. An accepted
    /// zero-length datagram counts. TCP EOF paths do not call this producer.
    pub(crate) fn record_recv(&self, n: usize) {
        // Node-wide `statistics(io)` input aggregate. In C BEAM a `gen_tcp` /
        // `gen_udp` socket is an `inet_drv` port, so the driver bumps the global
        // `bytes_in` at the same read-accounting point it bumps this per-socket
        // `recv_oct`. This mirror keeps DREAM's `statistics(io)` in step. Every
        // TCP recv path (passive, framed, http, active-mode reader) funnels
        // through here, so this single site covers them all. Process-global and
        // reachable off the scheduler slot (async trap futures poll off-slot).
        self.io_accounting.record_input(n);
        use std::sync::atomic::Ordering::Relaxed;
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bytes = n as u64;
        let count = (self.recv_cnt.load(Relaxed) as usize)
            .wrapping_add(1)
            .max(1) as u64;
        self.recv_oct.fetch_add(bytes, Relaxed);
        self.recv_cnt.store(count, Relaxed);
        self.recv_max.fetch_max(bytes, Relaxed);
        let avg = history.recv_avg + (bytes as f64 - history.recv_avg) / count as f64;
        let dvi = history.recv_dvi + ((bytes as f64 - avg) - history.recv_dvi) / count as f64;
        history.recv_avg = avg;
        history.recv_dvi = dvi;
    }

    /// Record one accepted output of `n` bytes, including zero-length output.
    pub(crate) fn record_send(&self, n: usize) {
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.record_send_locked(&mut history, n);
    }

    pub(super) fn record_send_locked(&self, history: &mut SocketStatsHistory, n: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.io_accounting.record_output(n);
        let bytes = n as u64;
        let count = (self.send_cnt.load(Relaxed) as usize)
            .wrapping_add(1)
            .max(1) as u64;
        self.send_oct.fetch_add(bytes, Relaxed);
        self.send_cnt.store(count, Relaxed);
        self.send_max.fetch_max(bytes, Relaxed);
        let avg = history.send_avg + (bytes as f64 - history.send_avg) / count as f64;
        history.send_avg = avg;
    }

    /// Observe the actual accepted output remainder without reply-width truncation.
    pub(crate) fn pending_output_bytes(&self) -> u64 {
        self.pending_send.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Snapshot one scalar driver cohort using inet_drv reply widths.
    pub(crate) fn snapshot(&self) -> [u64; 10] {
        use std::sync::atomic::Ordering::Relaxed;
        let history = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let word = |value: u64| u64::from(value as u32);
        [
            self.recv_oct.load(Relaxed),
            word(self.recv_cnt.load(Relaxed)),
            word(self.recv_max.load(Relaxed)),
            word(history.recv_avg as u64),
            word(history.recv_dvi.abs() as u64),
            self.send_oct.load(Relaxed),
            word(self.send_cnt.load(Relaxed)),
            word(self.send_max.load(Relaxed)),
            word(history.send_avg as u64),
            word(self.pending_send.load(Relaxed)),
        ]
    }
}
