//! Distribution output-queue back-pressure: the `busy_dist_port` model.
//!
//! # What this is
//!
//! The distribution-send analogue of `dreamvm-port`'s local-port output-queue
//! busy watermark. When a peer's outbound distribution queue
//! exceeds the `+zdbbl` busy limit (`erlang:system_info(dist_buf_busy_limit)`),
//! OTP marks the distribution entry busy, suspends the sending process, and,
//! if `system_monitor` has the `busy_dist_port` flag, fires a
//! `{monitor, SusPid, busy_dist_port, DistPort}` message to the monitor. The
//! entry un-busies (and suspended senders resume) once the queue drains below
//! half the limit.
//!
//! [`DistOutQueueShared`] carries the atomic queue state, shared between the
//! [`crate::PeerConnection`] and the connection's `TrafficObserver` (which sees
//! every outbound wire frame and feeds its byte count into the queue). The
//! non-shared [`DistOutQueue`] wrapper additionally records the `(SusPid,
//! DistPort)` pairs the scheduler drains to fire the `busy_dist_port` monitor,
//! mirroring `dreamvm_port::PortTable::busy_suspends` /
//! `take_busy_suspends`.
//!
//! # Watermark semantics
//!
//! - Busy when `qsize >= erts_dist_buf_busy_limit` after enqueuing the frame.
//! - Resume (un-busy) when the queue drains below
//!   `erts_dist_buf_busy_limit/2`. The hysteresis band is `[limit/2, limit)`,
//!   identical in shape to the local-port `{busy_limits_port, {Low, High}}`
//!   band.
//! - The default limit is `ERTS_DE_BUSY_LIMIT` = 1 MiB.
//! - `busy_dist_port` monitor message + suspend fire on the *entry into* busy
//!   only, so the queue exposes a monotonic
//!   [`DistOutQueueShared::busy_edges`] generation counter: the send path
//!   attributes exactly one suspend per false-to-true crossing.
//!
//! # DREAM architecture note (why the frame is enqueued *and* drained per send)
//!
//! C BEAM's distribution port has a genuinely asynchronous output buffer
//! (`dep->qsize`): the scheduler keeps running the sender while the port drains
//! bytes to the socket in the background, so the queue accumulates across
//! messages. DREAM's dist send path (`PeerConnection::send_term` ->
//! `erly-erldist-tokio`) flushes each frame to the socket synchronously within
//! the `.await`, so there is no persistent buffer that lingers between frames.
//! [`DistOutQueueShared::observe_outbound`] therefore enqueues the frame's wire
//! bytes and immediately drains them: a single frame at or above `+zdbbl` trips
//! the busy edge (OTP's "one oversized message" case), and the
//! `enqueue`/`drain` primitives remain separable so a future accumulating path
//! (batched pipelining, or a persistent per-peer counter fed at
//! `pending_dist_sends` enqueue time) can reuse the exact watermark logic
//! without change.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tokio::sync::Notify;

use dreamvm_term::{Pid as DreamPid, Port as DreamPort};

/// OTP's default distribution buffer busy limit (`+zdbbl`), 1 MiB.
pub const DEFAULT_DIST_BUF_BUSY_LIMIT: u64 = 1024 * 1024;

/// The disabled sentinel: a limit the queue can never reach, so the connection
/// is never busy (back-pressure off). Mirrors `dreamvm_port::BusyLimits::DISABLED`.
const DISABLED_SENTINEL: u64 = u64::MAX;

/// Atomic output-queue state for one peer connection, shared (via `Arc`) between
/// the [`crate::PeerConnection`] and its outbound-traffic observer.
#[derive(Debug)]
pub struct DistOutQueueShared {
    /// Live queued-but-not-yet-flushed byte count. OTP: `dep->qsize`.
    bytes: AtomicU64,
    /// Busy flag: set on the up-crossing of `limit`, cleared on the
    /// down-crossing of `limit/2`. OTP: `ERTS_DE_QFLG_BUSY`.
    busy: AtomicBool,
    /// The `+zdbbl` high watermark (bytes). `low = limit/2`. `u64::MAX` (or `0`)
    /// disables back-pressure. OTP: `erts_dist_buf_busy_limit`.
    limit: AtomicU64,
    /// Monotonic count of false->true busy crossings. The send path reads this
    /// before/after a send to attribute exactly one `busy_dist_port` suspend to
    /// the frame that crossed the watermark. OTP fires
    /// `monitor_busy_dist_port` once per crossing (`dist.c:3746`).
    busy_edges: AtomicU64,
    /// Resume wakeup for any sender parked on this busy connection. Fired on the
    /// busy->non-busy edge. OTP: `erts_resume_processes(get_suspended_on_de(...))`
    /// (`dist.c:4720`). Present for the async-park path; under DREAM's
    /// synchronous flush the busy edge opens and closes within one send.
    notify: Notify,
}

impl DistOutQueueShared {
    /// A fresh queue with the given `+zdbbl` limit (`0` or `u64::MAX` = disabled).
    pub fn new(limit: u64) -> Self {
        Self {
            bytes: AtomicU64::new(0),
            busy: AtomicBool::new(false),
            limit: AtomicU64::new(limit),
            busy_edges: AtomicU64::new(0),
            notify: Notify::new(),
        }
    }

    /// `true` when back-pressure is off (the queue can never reach the limit).
    fn is_disabled(&self) -> bool {
        let l = self.limit.load(Ordering::Relaxed);
        l == 0 || l == DISABLED_SENTINEL
    }

    /// The current `+zdbbl` high watermark.
    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    /// Set the `+zdbbl` high watermark (bytes).
    pub fn set_limit(&self, limit: u64) {
        self.limit.store(limit, Ordering::Relaxed);
    }

    /// The live queued byte count (`erlang:system_info` observability parity;
    /// OTP `dep->qsize`).
    pub fn queue_size(&self) -> u64 {
        self.bytes.load(Ordering::Acquire)
    }

    /// `true` while the connection is busy (queue at or above `+zdbbl`).
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// The monotonic busy-crossing generation. The send path compares
    /// before/after a frame to detect a crossing it must attribute.
    pub fn busy_edges(&self) -> u64 {
        self.busy_edges.load(Ordering::Acquire)
    }

    /// Enqueue `len` bytes. Returns `true` if this enqueue crossed the queue
    /// into busy (false-to-true edge), which is exactly when OTP suspends the
    /// sender and fires the `busy_dist_port` monitor.
    pub fn enqueue(&self, len: u64) -> bool {
        if self.is_disabled() {
            return false;
        }
        let limit = self.limit.load(Ordering::Relaxed);
        let after = self.bytes.fetch_add(len, Ordering::AcqRel) + len;
        if after >= limit && !self.busy.swap(true, Ordering::AcqRel) {
            self.busy_edges.fetch_add(1, Ordering::AcqRel);
            return true;
        }
        false
    }

    /// Drain `len` bytes (a flushed frame). Returns `true` if this drain
    /// resumed the connection (busy true-to-false), which wakes any parked sender.
    pub fn drain(&self, len: u64) -> bool {
        if self.is_disabled() {
            return false;
        }
        let limit = self.limit.load(Ordering::Relaxed);
        let remaining = self
            .bytes
            .fetch_sub(len, Ordering::AcqRel)
            .saturating_sub(len);
        if remaining < limit / 2 && self.busy.swap(false, Ordering::AcqRel) {
            self.notify.notify_waiters();
            return true;
        }
        false
    }

    /// Account one outbound wire frame under DREAM's synchronous-flush model:
    /// enqueue the frame's bytes (recording the busy edge if it crosses `+zdbbl`)
    /// and immediately drain them (the frame is already on the socket). Called
    /// from the connection's `TrafficObserver` on every outbound message frame.
    pub fn observe_outbound(&self, len: u64) {
        if self.is_disabled() {
            return;
        }
        self.enqueue(len);
        self.drain(len);
    }

    /// Await a resume (the busy->non-busy edge). For an async-parked sender; not
    /// used by the synchronous send path but part of the reusable model.
    pub async fn resumed(&self) {
        self.notify.notified().await;
    }
}

/// Per-connection output-queue back-pressure state.
///
/// Owns the [`DistOutQueueShared`] (cloned into the traffic observer) plus the
/// `busy_dist_port` suspend log the scheduler drains. Mirrors the
/// `dreamvm_port` split: the `Port` carries the shared atomics; the `PortTable`
/// carries the `busy_suspends` log.
#[derive(Debug)]
pub struct DistOutQueue {
    shared: Arc<DistOutQueueShared>,
    /// The distribution controller port term (OTP `dep->cid`) reported as the
    /// `Port` element of the `{monitor, SusPid, busy_dist_port, DistPort}`
    /// message. `None` for a connection with no registered local node identity
    /// (e.g. a bare `DistClient` before EPMD registration), where no `+zdbbl`
    /// monitor can meaningfully fire.
    dist_port: Option<DreamPort>,
    /// `(SusPid, DistPort)` pairs recorded on each busy crossing; drained by the
    /// scheduler once per slot via [`crate::PeerConnection::take_busy_dist_suspends`].
    suspends: Vec<(DreamPid, DreamPort)>,
    /// `(SusPid, DistPort)` pairs recorded on each busy up-crossing under the
    /// ACCUMULATING producer model ([`Self::note_frame_queued`]) -- the senders
    /// the scheduler must TRULY suspend (park off the run queue), not merely
    /// report to `system_monitor`. Drained via
    /// [`crate::PeerConnection::take_busy_dist_parks`].
    ///
    /// Distinct from [`Self::suspends`] (monitor-only) because a real park is
    /// only safe when the queue STAYS busy across sends. The synchronous-flush
    /// producer that once fed `suspends` alone could never record a park: it
    /// drained each frame within the same send, so no down-crossing would ever
    /// arrive to resume the sender.
    parks: Vec<(DreamPid, DreamPort)>,
    /// `DistPort`s recorded on each busy DOWN-crossing (queue drained below
    /// `+zdbbl / 2`) under the accumulating producer model
    /// ([`Self::note_frame_flushed`]): the ports whose parked senders the
    /// scheduler must resume ALL at once. Drained via
    /// [`crate::PeerConnection::take_busy_dist_resumes`].
    resumes: Vec<DreamPort>,
    #[cfg(test)]
    fail_next_prepared_notification_reservation: bool,
}

impl DistOutQueue {
    /// Bind the existing controller and pending notifications to their VM.
    ///
    /// Admission precedes mutation. The byte account, busy generation, limits,
    /// sender lists, and notification order remain unchanged.
    pub(crate) fn bind_controller_domain(
        &mut self,
        domain: &dreamvm_term::VmIdentityDomain,
        controller_id: Option<u64>,
    ) -> Result<(), crate::DistError> {
        let Some(id) = controller_id else {
            return Ok(());
        };
        if let Some(original) = self.dist_port.as_ref() {
            if original.local_parts(domain).is_some() {
                return Ok(());
            }
            if original.is_internal() {
                return Err(crate::DistError::InboundDestinationChanged);
            }
        }
        let controller = domain.mint_port(id)?;
        self.retain_controller_port(controller);
        Ok(())
    }

    pub(crate) fn retain_controller_port(&mut self, controller: DreamPort) {
        for (_, port) in &mut self.suspends {
            *port = controller.clone();
        }
        for (_, port) in &mut self.parks {
            *port = controller.clone();
        }
        for port in &mut self.resumes {
            *port = controller.clone();
        }
        self.dist_port = Some(controller);
    }

    /// A queue with the given `+zdbbl` limit and distribution-port identity.
    pub fn new(limit: u64, dist_port: Option<DreamPort>) -> Self {
        Self {
            shared: Arc::new(DistOutQueueShared::new(limit)),
            dist_port,
            suspends: Vec::new(),
            parks: Vec::new(),
            resumes: Vec::new(),
            #[cfg(test)]
            fail_next_prepared_notification_reservation: false,
        }
    }

    /// The shared atomics, to hand to the connection's outbound-traffic observer.
    pub fn shared(&self) -> Arc<DistOutQueueShared> {
        Arc::clone(&self.shared)
    }

    /// The current busy-crossing generation (read before a send).
    pub fn busy_edges(&self) -> u64 {
        self.shared.busy_edges()
    }

    /// `true` while the connection is busy.
    pub fn is_busy(&self) -> bool {
        self.shared.is_busy()
    }

    /// The live queued byte count.
    pub fn queue_size(&self) -> u64 {
        self.shared.queue_size()
    }

    /// Update the `+zdbbl` limit (from a live `erlang:system_flag` /
    /// `set_dist_buf_busy_limit`).
    pub fn set_limit(&self, limit: u64) {
        self.shared.set_limit(limit);
    }

    /// Drain the recorded `(SusPid, DistPort)` busy crossings, clearing the log.
    ///
    /// Mirrors `dreamvm_port::PortTable::take_busy_suspends`: the scheduler
    /// drains this once per slot and, when `system_monitor` has the
    /// `busy_dist_port` flag, delivers `{monitor, SusPid, busy_dist_port,
    /// DistPort}` to the monitor.
    pub fn take_suspends(&mut self) -> Vec<(DreamPid, DreamPort)> {
        std::mem::take(&mut self.suspends)
    }

    /// Reserve every scheduler notification which one prepared frame can
    /// publish after transport admission.
    ///
    /// The prepared-send commit path calls this before its irreversible caller
    /// publication. Later queue accounting is then allocation-free even when
    /// this frame opens and immediately closes a busy interval.
    pub(crate) fn reserve_prepared_frame_notifications(
        &mut self,
        from: Option<&DreamPid>,
    ) -> Result<(), std::collections::TryReserveError> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_prepared_notification_reservation) {
            return Vec::<u8>::new().try_reserve(usize::MAX);
        }
        if self.dist_port.is_none() {
            return Ok(());
        }
        self.resumes.try_reserve(1)?;
        if from.is_some() {
            self.suspends.try_reserve(1)?;
            self.parks.try_reserve(1)?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn fail_next_prepared_notification_reservation(&mut self) {
        self.fail_next_prepared_notification_reservation = true;
    }

    /// Enqueue an outbound frame's `len` wire bytes under the ACCUMULATING
    /// producer model (bytes buffered but NOT yet flushed), attributing the busy
    /// up-crossing to `from`.
    ///
    /// The accumulating counterpart of the synchronous-flush
    /// [`DistOutQueueShared::observe_outbound`] path: where that path enqueues
    /// and immediately drains each frame (so the busy edge opens and closes
    /// within one send), this ONLY enqueues: the bytes linger
    /// in the peer's write buffer until a later [`Self::note_frame_flushed`]
    /// drains what the (possibly slow) socket accepted. Because the queue can now
    /// STAY busy across many sends, a busy up-crossing here records BOTH:
    ///
    /// - a `system_monitor` crossing (`suspends`), the `busy_dist_port`
    ///   monitor hook, same as the sync path; and
    /// - a true park (`parks`), the sender the scheduler suspends off
    ///   the run queue until the queue drains.
    ///
    /// A crossing with no `from` pid (system-originated send) or no registered
    /// dist port is dropped: OTP only suspends/monitors a real caller process.
    pub fn note_frame_queued(&mut self, from: Option<&DreamPid>, len: u64) {
        if !self.shared.enqueue(len) {
            return;
        }
        let (Some(from), Some(dist_port)) = (from, self.dist_port.as_ref()) else {
            return;
        };
        self.suspends.push((from.clone(), dist_port.clone()));
        self.parks.push((from.clone(), dist_port.clone()));
    }

    /// Account one suspending group control, including an already-busy queue.
    ///
    /// The current admission reserves the park, monitor, and resume storage
    /// before this callback-free terminal. OTP's group-leader control uses
    /// `no_suspend = 0`, so every caller of a busy queue joins its park list.
    pub(crate) fn note_group_leader_control_queued(&mut self, from: &DreamPid, len: u64) {
        self.shared.enqueue(len);
        if !self.shared.is_busy() {
            return;
        }
        let Some(port) = self.dist_port.as_ref() else {
            return;
        };
        self.suspends.push((from.clone(), port.clone()));
        self.parks.push((from.clone(), port.clone()));
    }

    /// Drain `len` flushed wire bytes under the accumulating producer model (a
    /// [`crate::PeerConnection`] `try_flush` moved `len` bytes onto the socket),
    /// recording a resume when the queue drains below `+zdbbl / 2`.
    ///
    /// The down-crossing counterpart of [`Self::note_frame_queued`]: when the
    /// queue crosses below half the limit, the peer's parked senders must all be
    /// resumed, so the peer's dist port is recorded in `resumes` for the
    /// scheduler to apply via `dreamvm_resources::DistEvent::ResumeDistSenders`.
    pub fn note_frame_flushed(&mut self, len: u64) {
        if self.shared.drain(len)
            && let Some(dist_port) = self.dist_port.as_ref()
        {
            self.resumes.push(dist_port.clone());
        }
    }

    /// Reconcile the queued-byte counter down to the transport's ACTUAL pending
    /// write-buffer size, recording a resume on the down-crossing.
    ///
    /// The robust drain the serve-loop backstop (and the send path) use instead
    /// of a raw [`Self::note_frame_flushed`]: rather than trusting a single
    /// `try_flush` return value, it treats `pending_now` (the transport's live
    /// `pending_write_bytes()`) as the source of truth and drains whatever left
    /// the write buffer since the last reconcile -- however it left. This closes
    /// the accounting hole where the buffer is flushed by a path OTHER than the
    /// accumulating `try_flush`: erly's `poll` flushes the whole buffer
    /// (`flush_write_buf` / `write_all`) once a slow peer starts reading, and the
    /// other synchronous `conn.send()` control frames (exit, monitor-down,
    /// spawn-reply) flush it too. Without this reconcile those bytes leave the
    /// socket but the watermark counter stays high, so the queue reads busy
    /// forever and parked senders never resume.
    ///
    /// Draining exactly `queued - pending_now` keeps the counter equal to the
    /// real buffer occupancy, so the busy->non-busy edge (below `+zdbbl / 2`)
    /// fires exactly once when the buffer genuinely drains, whichever path
    /// emptied it.
    pub fn reconcile_flushed(&mut self, pending_now: u64) {
        let queued = self.shared.queue_size();
        if queued > pending_now {
            self.note_frame_flushed(queued - pending_now);
        }
    }

    /// Drain the TRUE-park crossings recorded by [`Self::note_frame_queued`],
    /// clearing the log. The scheduler suspends each `SusPid` on its `DistPort`.
    pub fn take_parks(&mut self) -> Vec<(DreamPid, DreamPort)> {
        std::mem::take(&mut self.parks)
    }

    /// Drain the resume crossings recorded by [`Self::note_frame_flushed`],
    /// clearing the log. The scheduler resumes every sender parked on each
    /// returned `DistPort`.
    pub fn take_resumes(&mut self) -> Vec<DreamPort> {
        std::mem::take(&mut self.resumes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(n: u32) -> DreamPid {
        let node = erly_symbols::Atom::from_utf8(b"a@host").expect("atom");
        DreamPid::external(erly_symbols::Pid::new(node, n, 0, 0))
    }

    fn dist_port() -> DreamPort {
        let node = erly_symbols::Atom::from_utf8(b"a@host").expect("atom");
        DreamPort::external(erly_symbols::Port::new(node, 1, 0))
    }

    /// Below the limit the queue never goes busy; crossing `>= limit` trips it
    /// exactly once (the busy-edge generation advances by one).
    #[test]
    fn enqueue_crosses_high_watermark_once() {
        let q = DistOutQueueShared::new(1000);
        assert!(!q.enqueue(600), "first frame under limit is not a crossing");
        assert!(!q.is_busy());
        // 600 + 500 = 1100 >= 1000 -> busy.
        assert!(q.enqueue(500), "crossing the limit is a busy edge");
        assert!(q.is_busy());
        assert_eq!(q.busy_edges(), 1);
        // A further enqueue while already busy is not a new edge.
        assert!(!q.enqueue(100));
        assert_eq!(q.busy_edges(), 1);
    }

    /// The queue stays busy through the hysteresis band `[limit/2, limit)` and
    /// only resumes once it drains below `limit/2`.
    #[test]
    fn drain_resumes_below_half_limit() {
        let q = DistOutQueueShared::new(1000);
        q.enqueue(1200); // busy, qsize = 1200
        assert!(q.is_busy());
        // Drain to 700: still >= 500 (limit/2) -> stays busy, no resume.
        assert!(!q.drain(500));
        assert!(q.is_busy(), "queue stays busy inside the hysteresis band");
        // Drain to 200: below 500 -> resume edge.
        assert!(q.drain(500));
        assert!(!q.is_busy());
    }

    /// The exact `>= limit` boundary is busy (OTP `qsize >= limit`).
    #[test]
    fn enqueue_at_exact_limit_is_busy() {
        let q = DistOutQueueShared::new(1000);
        assert!(q.enqueue(1000), "qsize == limit is busy per OTP `>=`");
        assert!(q.is_busy());
    }

    /// A disabled limit never goes busy regardless of volume.
    #[test]
    fn disabled_limit_never_busy() {
        let q = DistOutQueueShared::new(DISABLED_SENTINEL);
        assert!(!q.enqueue(u64::MAX / 2));
        assert!(!q.is_busy());
        let z = DistOutQueueShared::new(0);
        assert!(!z.enqueue(1_000_000));
        assert!(!z.is_busy());
    }

    /// `observe_outbound` (synchronous flush) records the busy edge for an
    /// oversized frame but leaves the queue drained (bytes back to 0).
    #[test]
    fn observe_outbound_records_edge_and_drains() {
        let q = DistOutQueueShared::new(1000);
        q.observe_outbound(1500);
        assert_eq!(q.busy_edges(), 1, "an oversized frame is a busy crossing");
        assert_eq!(
            q.queue_size(),
            0,
            "synchronous flush leaves the queue empty"
        );
        assert!(!q.is_busy(), "the busy edge closes within the same send");
    }

    // -----------------------------------------------------------------------
    // Accumulating producer: TRUE park (note_frame_queued) + resume
    // (note_frame_flushed). The queue STAYS busy across sends until drained.
    // -----------------------------------------------------------------------

    #[test]
    fn group_control_parks_its_caller_on_an_already_busy_queue() {
        let mut queue = DistOutQueue::new(1000, Some(dist_port()));
        let caller = pid(7);
        queue.note_frame_queued(None, 1200);
        assert!(queue.is_busy());
        assert!(queue.take_parks().is_empty());
        queue
            .reserve_prepared_frame_notifications(Some(&caller))
            .unwrap();
        queue.note_group_leader_control_queued(&caller, 100);
        assert_eq!(queue.take_parks(), vec![(caller.clone(), dist_port())]);
        assert_eq!(queue.take_suspends(), vec![(caller, dist_port())]);
        assert_eq!(queue.busy_edges(), 1);
        queue.note_frame_flushed(901);
        assert!(!queue.is_busy());
        assert_eq!(queue.take_resumes(), vec![dist_port()]);
        assert!(queue.take_resumes().is_empty());
    }

    /// The accumulating path enqueues without draining, so the queue crosses the
    /// busy watermark on one frame and STAYS busy on the next -- recording a TRUE
    /// park (and a monitor crossing) for the sender that crossed, and NOTHING for
    /// the sender that merely added to an already-busy queue (only the crossing
    /// is attributed). Then a flush that drains below `limit/2` records exactly
    /// one resume for the port.
    #[test]
    fn accumulating_park_then_resume_across_sends() {
        let mut q = DistOutQueue::new(1000, Some(dist_port()));
        let alice = pid(1);
        let bob = pid(2);

        // Frame 1 (600 bytes): under the limit, no crossing, no park.
        q.note_frame_queued(Some(&alice), 600);
        assert!(q.take_parks().is_empty());
        assert!(!q.is_busy());

        // Frame 2 (600 bytes): 1200 >= 1000 -> busy up-crossing. Alice parks.
        q.note_frame_queued(Some(&alice), 600);
        assert!(q.is_busy(), "queue stays busy -- nothing drained it");
        let parks = q.take_parks();
        assert_eq!(parks.len(), 1);
        assert_eq!(parks[0].0, alice);
        // The monitor crossing is recorded too (same up-crossing).
        assert_eq!(q.take_suspends().len(), 1);

        // Frame 3 (500 bytes) while ALREADY busy: no new crossing, no new park.
        q.note_frame_queued(Some(&bob), 500);
        assert!(q.take_parks().is_empty());
        assert!(q.take_suspends().is_empty());

        // Now the slow socket accepts bytes. qsize = 1700; drain 400 -> 1300,
        // still >= 500 (limit/2): no resume yet.
        q.note_frame_flushed(400);
        assert!(q.is_busy());
        assert!(q.take_resumes().is_empty());

        // Drain 1000 more -> 300 < 500 (limit/2): resume down-crossing.
        q.note_frame_flushed(1000);
        assert!(!q.is_busy());
        let resumes = q.take_resumes();
        assert_eq!(resumes.len(), 1, "one resume for the port");
        // One-shot drain.
        assert!(q.take_resumes().is_empty());
    }

    /// `reconcile_flushed` drains the watermark down to the transport's real
    /// pending bytes and fires the resume down-crossing -- even when the bytes
    /// left the buffer via a path (erly `poll` `write_all`, a control `send`)
    /// that never called `note_frame_flushed`. This is the accounting hole the
    /// serve-loop backstop closes: without it the counter stays busy forever and
    /// parked senders never resume.
    #[test]
    fn reconcile_flushed_drains_to_real_pending_and_resumes() {
        let mut q = DistOutQueue::new(1000, Some(dist_port()));
        let alice = pid(1);

        // Two frames accumulate to 1200 bytes -> busy up-crossing, alice parks.
        q.note_frame_queued(Some(&alice), 700);
        q.note_frame_queued(Some(&alice), 500);
        assert!(q.is_busy());
        assert_eq!(q.take_parks().len(), 1);
        assert_eq!(q.queue_size(), 1200);

        // The peer starts reading and erly's `poll` `write_all` empties the whole
        // buffer -- pending_write_bytes is now 0 -- but no `note_frame_flushed`
        // ran. Reconciling to 0 drains all 1200 and records the resume.
        q.reconcile_flushed(0);
        assert_eq!(q.queue_size(), 0);
        assert!(
            !q.is_busy(),
            "the queue is no longer busy after the buffer emptied"
        );
        assert_eq!(
            q.take_resumes().len(),
            1,
            "reconciling to empty fires exactly one resume down-crossing"
        );

        // Idempotent: a reconcile with the counter already at/under pending is a
        // no-op (no spurious drain, no phantom resume).
        q.reconcile_flushed(0);
        assert!(q.take_resumes().is_empty());
    }

    /// Under the accumulating path a system-originated frame (no `from` pid) that
    /// crosses the limit records neither a park nor a monitor crossing, matching
    /// the synchronous-flush rule.
    #[test]
    fn accumulating_park_without_sender_records_nothing() {
        let mut q = DistOutQueue::new(1000, Some(dist_port()));
        q.note_frame_queued(None, 1500);
        assert!(q.is_busy());
        assert!(q.take_parks().is_empty());
        assert!(q.take_suspends().is_empty());
    }

    #[test]
    fn prepared_notification_reservation_failure_is_state_neutral() {
        let mut q = DistOutQueue::new(1000, Some(dist_port()));
        let sender = pid(7);
        q.fail_next_prepared_notification_reservation();
        assert!(
            q.reserve_prepared_frame_notifications(Some(&sender))
                .is_err()
        );
        assert_eq!(q.queue_size(), 0);
        assert!(!q.is_busy());
        assert!(q.take_suspends().is_empty());
        assert!(q.take_parks().is_empty());
        assert!(q.take_resumes().is_empty());
        q.reserve_prepared_frame_notifications(Some(&sender))
            .expect("the exact retry can reserve after the injected failure");
    }

    /// The FAST-PEER path: a frame flushed within the same send (synchronous
    /// `observe_outbound`, no accumulation) leaves the queue drained, so the
    /// accumulating park log stays empty -- the fast peer never parks a sender.
    #[test]
    fn fast_peer_synchronous_flush_never_parks() {
        let mut q = DistOutQueue::new(1000, Some(dist_port()));
        // A big frame, but drained immediately (fast socket).
        q.shared().observe_outbound(5000);
        assert!(!q.is_busy(), "fast peer: busy edge closed within the send");
        // The accumulating park log is untouched by the synchronous path.
        assert!(q.take_parks().is_empty());
        assert!(q.take_resumes().is_empty());
    }
}
