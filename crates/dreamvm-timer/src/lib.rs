//! Deadline-ordered timer wheel backing `erlang:start_timer/3,4`,
//! `erlang:send_after/3,4`, `erlang:cancel_timer/1,2`, and
//! `erlang:read_timer/1,2`.
//!
//! # What this crate owns
//!
//! The public surface is [`TimerWheel`] plus its two carried types
//! [`TimerEntry`] and [`DeliveryKind`], and a shared monotonic clock
//! [`now_ms`]. Each timer is a one-shot entry carrying an unresolved
//! destination [`Term`] (a pid term *or* a registered-name atom term -- the
//! wheel never resolves names), a payload [`Term`], a deadline in monotonic
//! milliseconds, and a [`DeliveryKind`] that controls the message shape on
//! expiry. The wheel allocates a fresh [`ErlRef`] per timer and supports
//! start / cancel / read / bulk-expire.
//!
//! # Time-source-agnostic by construction
//!
//! The wheel never reads the clock. Every method that needs the current time
//! takes `now: u64` (monotonic milliseconds) as a parameter. This keeps the
//! data structure pure and trivially testable: a unit test advances `now` by
//! hand and observes deterministic expiry, with no `sleep` and no flakiness.
//! The clock lives at the call site (the scheduler), per the same separation
//! `dreamvm-port` uses between async producers and the scheduler poll site.
//!
//! # Firing mechanism (the substrate decision)
//!
//! The wheel is the *data structure*; it does not fire timers on its own. The
//! scheduler drives expiry by calling [`TimerWheel::expire`] each slot with a
//! fresh `now` and delivering the returned fired entries. The scheduler's A4
//! idle-park loop bounds an idle sleep on [`TimerWheel::next_deadline`] so even
//! a fully-idle node reaches the next `expire`. See
//! `docs/crates/dreamvm-timer.md` for why scheduler-polled (option A) is the
//! shipped mechanism.
//!
//! # Thread-safety contract
//!
//! [`TimerWheel`] carries **no internal synchronization** and is **not** `Sync`.
//! Every mutating method takes `&mut self`, so the borrow checker forbids two
//! references from touching one wheel at once. The contract is:
//!
//! > **One wheel is owned exclusively by exactly one thread. Never share a
//! > single `TimerWheel` instance across threads.**
//!
//! The wheel **is** `Send` (see the compile-time assertion below), which is the
//! *movable* half of the contract: a wheel is constructed and then handed to the
//! one scheduler thread that owns it for the rest of its life.
//!
//! This is how DREAM actually runs under the N=CPU multi-scheduler default. The
//! wheel is **per-scheduler-sharded, not node-shared**: each `Scheduler` owns
//! its own `ProcessTable`, and each `ProcessTable` owns its own `TimerWheel`
//! (`Scheduler::new_sibling` builds a *fresh* wheel per sibling, unlike the
//! node-global `name_registry` / `alias_registry` / `live_set` handles, which
//! are `Arc`-shared). A given wheel is armed, read, cancelled, and expired only
//! by the scheduler thread that owns it -- `erlang:start_timer` / `send_after` /
//! `cancel_timer` / `read_timer` reach it through `&mut ProcessTable`, and the
//! wheel tick (`expire` / `next_deadline`) runs on that same thread's slot loop.
//! So a single wheel is **never** touched concurrently: the "race-free" property
//! holds by construction (exclusive ownership + `&mut self`), with no `Mutex` on
//! the hot arm/tick path.
//!
//! The one piece of process-global state the wheel reaches into is the shared
//! reference counter that [`TimerWheel::start`] / `start_abs` mint from
//! ([`dreamvm_term::next_ref_counter`], an `AtomicU64` `fetch_add`), plus the two
//! `OnceLock` clock/atom statics (`mono_epoch` and `nonode_atom`). All three are
//! thread-safe, so N wheels minting refs on N scheduler threads at once still
//! produce **globally-unique** timer refs -- no two wheels can collide on a ref.
//! That global uniqueness is the load-bearing cross-thread invariant under N=CPU,
//! and it is pinned by a multi-threaded stress test
//! (`concurrent_wheels_mint_globally_unique_refs`).
//!
//! Cross-scheduler cancel / read: a timer is armed into the *arming* scheduler's
//! wheel, so a `cancel_timer` / `read_timer` issued from a process that has since
//! migrated to a sibling scheduler cannot find the ref in the *sibling's* wheel.
//! The wheel stamps the arming scheduler's home into every minted ref (the third
//! id word, [`TimerWheel::set_arming_home`] / [`arming_home_of_ref`]) so the BIF layer
//! recovers the arming scheduler from the ref alone and ROUTES the cancel / read
//! to the wheel that holds the timer -- OTP's `esdp->no`-in-the-ref discipline
//! (`erl_hl_timer.c` `access_bif_timer`). Fire-time *delivery* is likewise routed
//! cross-scheduler (`deliver_to_local_pid_routed`). Neither shares one wheel
//! behind a lock: each wheel stays single-owner and lock-free on the hot path.
//!
//! # OTP mapping
//!
//! OTP's real implementation is a hierarchical timing wheel plus a red-black
//! tree of BIF timers (`erts/emulator/beam/erl_hl_timer.c`,
//! `time.c::erts_twheel_*`). DREAM's structure is a deadline-ordered binary
//! heap (next-to-fire ordering) plus a `HashMap<ErlRef, TimerEntry>` for O(1)
//! lookup by ref (cancel / read). Same observable contract; simpler internals
//! appropriate for a single-node v0.4 substrate.
//!
//! OTP semantics matched:
//!
//! - `start_timer(Time, Dest, Msg)` returns a fresh ref immediately; after
//!   `Time` ms, sends `{timeout, Ref, Msg}` to `Dest`
//!   (`erl_hl_timer.c` `setup_bif_timer` / `tmr->btm.message`).
//! - `send_after(Time, Dest, Msg)` returns a fresh ref; after `Time` ms,
//!   sends the bare `Msg` to `Dest` (no `{timeout, Ref, Msg}` wrapper).
//!   OTP: `erl_hl_timer.c send_after_3/4` calls `setup_bif_timer` with
//!   the `wrap` flag cleared; DREAM uses [`DeliveryKind`] to distinguish.
//! - `cancel_timer(Ref)` / `read_timer(Ref)` return the remaining ms if the
//!   timer is still active, or `false` if it already fired or was cancelled
//!   (`erl_hl_timer.c` `return_info`: `time_left < 0 -> am_false`).
//! - `read_timer` is a non-destructive peek; `cancel_timer` removes the timer.

use std::cmp::{Ordering as CmpOrdering, Reverse};
use std::collections::{BinaryHeap, HashMap};

use dreamvm_term::{OffHeapTerm, Term};
use erly_symbols::{Atom, Ref as ErlRef};

use std::sync::OnceLock;

/// Delivery kind: controls the message shape that the scheduler sends on expiry.
///
/// OTP uses a single `setup_bif_timer` helper for both `start_timer` and
/// `send_after`; the difference is the `wrap` flag in the BIF timer struct
/// (`erl_hl_timer.c` `setup_bif_timer`: `is_head_in_value` for `start_timer`,
/// cleared for `send_after`). DREAM keeps that message-shape choice alongside
/// internal no-message wake kinds in `TimerEntry`; the wheel itself remains
/// delivery-agnostic and I/O-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryKind {
    /// Deliver `{timeout, Ref, Msg}` (the `start_timer` shape).
    Wrapped,
    /// Deliver the bare `Msg` directly (the `send_after` shape).
    Bare,
    /// A `receive ... after T` timeout: deliver **no** message. On expiry the
    /// scheduler resumes the waiting process past its receive block (at the
    /// `timeout` opcode) rather than appending anything to its mailbox.
    ///
    /// OTP: the receive-after timer set by `erts_set_proc_timer_*` in
    /// `wait.src`/`wait.int` (`emu/msg_instrs.tab`) does not enqueue a message;
    /// the timer callback sets `c_p->i` to `def_arg_reg[0]` (the instruction
    /// after `wait_timeout`) and reschedules the process. DREAM mirrors this:
    /// `expire_timers` flips the target `Waiting -> Runnable` and the scheduler
    /// reads the stored resume IP off the process.
    ReceiveTimeout,
    /// A native selective-receive (`NativeOutcome::AwaitMailbox`) deadline (v0.8
    /// A5): deliver **no** message. On expiry, if the target is still
    /// mailbox-awaiting WITH this exact timer ref recorded in its await state,
    /// `expire_timers` sets the state's `timed_out` flag and wakes the process
    /// (through `wake_eligible`, already trap-aware); slot-entry resolution then
    /// writes the atom `timeout` into `X[0]`. Analogous to [`Self::ReceiveTimeout`]
    /// but tracked by its OWN ref field on the await state (it must NOT ride
    /// `receive_timer`), and left to the stale-ref guard rather than actively
    /// cancelled -- a fired-late entry finds no matching await and no-ops.
    AwaitTimeout,
    /// Wake a scheduler-owned Rust fiber without delivering a mailbox message.
    ///
    /// Fiber sleep, receive-any timeout, and multi-call deadline parks keep the
    /// matching timer ref in the process's cold state. On expiry the process
    /// table republishes that fiber's trap for one readiness check. A stale
    /// entry whose ref is no longer current is ignored.
    FiberWake,
}

/// A single registered timer.
///
/// `msg` is the user payload. `dest` is the destination as the caller supplied
/// it: a pid `Term` or a registered-name atom `Term`. The wheel deliberately
/// does not resolve names -- name resolution belongs to the process table and
/// happens at *fire* time (matching OTP `erl_hl_timer.c:1168` which calls
/// `erts_whereis_name_to_id` when the timer expires, not when it is set).
///
/// Both terms are [`OffHeapTerm`]: the wheel is node-wide non-root storage that
/// outlives the arming process's slot, so a raw process-arena `Term` stored here
/// would dangle after that process's next minor GC (the producer-side reclaim
/// UAF the inets httpc round-trip exercises). Taking `OffHeapTerm` makes the
/// `copy_into(off_heap())` detach UNSKIPPABLE at compile time -- the wheel can no
/// longer be handed a collectable cell. The detach is the BIF caller's job
/// (`OffHeapTerm::detach` at the `start_timer` / `send_after` boundary); the
/// wheel just stores the already-detached value and hands it back on expiry.
///
/// OTP analogue: `erl_hl_timer.c::create_tmo_msg` copies the message into the
/// timer's own heap fragment, independent of the process heap.
#[derive(Debug, Clone)]
pub struct TimerEntry {
    /// Destination (pid `Term` or registered-name atom `Term`) that receives
    /// the message on expiry, detached off-heap so it survives the arming
    /// process's GC.
    pub dest: OffHeapTerm,
    /// User payload (`Msg`), detached off-heap.
    pub msg: OffHeapTerm,
    /// Absolute deadline in monotonic milliseconds.
    pub deadline: u64,
    /// How to deliver the message on expiry.
    pub kind: DeliveryKind,
}

/// A heap entry: orders on `(deadline, seq)` only.
///
/// `ErlRef` is deliberately not `Ord` in `erly-symbols` (its manual `Hash`/`Eq`
/// compare node + creation + the significant id words, ignoring only the
/// zero-padded tail; total ordering would be a lie). So the heap cannot key on
/// the ref directly. We order on the deadline plus a monotone `seq` tiebreaker
/// (FIFO among equal deadlines, matching OTP's insertion order for
/// same-deadline timers) and carry the ref as an unordered payload.
///
/// Because `Eq`/`Hash` include the creation, a ref that crossed the dist wire
/// (where the encode rewrite stamps the EPMD-assigned creation onto the
/// mint-time `0`) no longer equals the wheel's stored key; the BIF layer
/// re-mints such refs back to the creation-0 shape before lookup
/// (`normalize_timer_ref_for_lookup` in `dreamvm-bif-erlang`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeapSlot {
    deadline: u64,
    seq: u64,
    timer_ref: ErlRef,
}

impl Ord for HeapSlot {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        (self.deadline, self.seq).cmp(&(other.deadline, other.seq))
    }
}

impl PartialOrd for HeapSlot {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

/// A deadline-ordered set of one-shot timers.
///
/// The min-heap orders by `(deadline, seq)` so the next timer to fire is always
/// at the top; the `HashMap` gives O(1) cancel / read by ref. A cancelled or
/// fired timer is removed from the map but may linger in the heap as a stale
/// entry until [`TimerWheel::expire`] pops it -- at which point the missing map
/// entry marks it dead and it is skipped (lazy deletion). This avoids an O(n)
/// heap rebuild on every cancel.
///
/// The `node_atom` field carries the node atom that is baked into every
/// freshly-minted timer ref. On a non-distributed node this is `nonode@nohost`
/// (the boot sentinel, preserved verbatim per OTP). On a node that boots with a
/// name the caller supplies the live node atom at construction time (via
/// [`TimerWheel::with_node`], matching the pid generator's node) so that refs
/// minted by `start_timer` / `send_after` carry the live name and compare
/// correctly inside the VM (e.g. `ref_to_list` renders `0` for a local ref, not
/// the node name string). On-demand `net_kernel:start` from `nonode@nohost` does
/// NOT restamp the wheel -- see [`TimerWheel::set_node`] for why the sentinel is
/// kept and pre-dist timers survive dist bring-up unchanged.
/// The `dreamvm-distribution::local_identity::resolve` encode-time rewrite
/// still fires for any ref that reaches the wire, so both the sentinel and the
/// live-node shape are handled correctly on the outbound path.
#[derive(Debug)]
pub struct TimerWheel {
    /// Min-heap of `(deadline, seq, ref)`, soonest deadline on top.
    heap: BinaryHeap<Reverse<HeapSlot>>,
    /// Live timers keyed by ref. Absence from this map means cancelled/fired.
    entries: HashMap<ErlRef, TimerEntry>,
    /// Monotone insertion counter; FIFO tiebreak among equal deadlines.
    seq: u64,
    /// Node atom baked into every freshly-minted timer ref.
    ///
    /// `nonode@nohost` on a non-distributed VM (the boot sentinel).
    /// Set to the live node atom by the caller when distribution is up.
    node_atom: Atom,
    /// The `0`-based home index of the scheduler that owns this wheel, or `None`
    /// at N=1 (single scheduler -- no cross-scheduler routing).
    ///
    /// Stamped into the third id word of every freshly-minted timer ref
    /// ([`Self::fresh_timer_ref`]) as a `1`-based scheduler number (`home + 1`),
    /// so `cancel_timer` / `read_timer` issued from a process that has since
    /// MIGRATED to a sibling scheduler can recover the arming scheduler from the
    /// ref alone and route the access there ([`arming_home_of_ref`]). This is the
    /// exact discipline OTP uses -- it encodes `esdp->no` in the timer ref numbers
    /// and `access_bif_timer` extracts it with `erts_get_ref_numbers_thr_id`
    /// (`erl_hl_timer.c:2255`) to schedule the access on the arming scheduler.
    ///
    /// `None` (N=1) mints the third word as `0` -- byte-identical to the pre-N>1
    /// mint shape, and `arming_home_of_ref` reads `0` as "no home / local".
    arming_home: Option<usize>,
}

impl Default for TimerWheel {
    fn default() -> Self {
        Self {
            heap: BinaryHeap::new(),
            entries: HashMap::new(),
            seq: 0,
            node_atom: nonode_atom().clone(),
            arming_home: None,
        }
    }
}

/// Recover the `0`-based home index of the scheduler that armed a timer from its
/// ref, or `None` when the ref carries no home stamp (a ref minted at N=1, or any
/// non-timer ref -- `make_ref/0` / monitor refs mint the third word as `0`).
///
/// The arming home rides the third id word as a `1`-based scheduler number
/// (`home + 1`); a third word of `0` -- or a ref with fewer than three id words --
/// means "no home." This is DREAM's analogue of OTP's
/// `erts_get_ref_numbers_thr_id` (`erl_hl_timer.c`), which reads the arming
/// scheduler id back out of the ref numbers so a cross-scheduler `cancel_timer` /
/// `read_timer` can route to the wheel that actually holds the timer.
pub fn arming_home_of_ref(r: &ErlRef) -> Option<usize> {
    match r.ids().get(2).copied() {
        Some(word) if word != 0 => Some((word - 1) as usize),
        _ => None,
    }
}

/// Boot-sentinel node atom embedded in every locally-minted timer ref.
///
/// `nonode@nohost` is the discriminator that `dreamvm-distribution::
/// local_identity::is_local_node` checks at wire-encode time: any ref
/// bearing this atom is rewritten to the live EPMD-registered node name +
/// creation before being serialised to the peer. On a non-distributed node
/// the sentinel is preserved -- matching OTP (`erts_this_node` = `am_Noname`
/// / creation 0 before `setnode`). This value MUST remain `nonode@nohost`
/// to match `local_identity::LOCAL_NODE_SENTINEL`.
fn nonode_atom() -> &'static Atom {
    static NODE: OnceLock<Atom> = OnceLock::new();
    NODE.get_or_init(|| {
        "nonode@nohost"
            .parse::<Atom>()
            .expect("static node name is valid")
    })
}

impl TimerWheel {
    /// Create an empty wheel with the `nonode@nohost` boot sentinel.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an empty wheel that stamps `node` onto every minted timer ref.
    ///
    /// Use this when the VM already knows its live node name (distributed
    /// daemon started with a node name). Timer refs will carry the live atom
    /// so that `erlang:ref_to_list/1` renders `0` for the node slot (local)
    /// rather than the atom string.
    pub fn with_node(node: Atom) -> Self {
        Self {
            node_atom: node,
            ..Self::default()
        }
    }

    /// Replace the node atom stamped onto future timer refs. Already-armed
    /// timers are untouched: the wheel keys each entry under the exact ref it
    /// minted, so a pre-change ref still reads, cancels, and fires (pinned by
    /// `ref_minted_before_set_node_still_resolves_after_the_epoch_change`).
    ///
    /// # NOT the on-demand-distribution hook
    ///
    /// This must NOT be wired to adopt the live node name when `net_kernel:start`
    /// brings distribution up on a node that booted as `nonode@nohost`. DREAM's
    /// timer refs are already node-independent for local lookup, exactly as OTP's
    /// internal timer refs are: OTP keys the wheel on the ref's number words alone
    /// (`btm_rbt_lookup(srv->btm_tree, trefn)`, `erl_hl_timer.c:2106`), gated only
    /// by `is_not_internal_ref` (`erl_hl_timer.c:2245`), and a ref minted before
    /// `setnode` stays an internal ref afterwards -- so it survives the epoch.
    ///
    /// DREAM's equivalent: the wheel mints at `pid_gen.node()`, which stays
    /// `nonode@nohost` across on-demand `net_kernel:start` (the pid generator's
    /// node atom is immutable; only its creation is adopted at `setnode`), and the
    /// BIF-layer `normalize_timer_ref_for_lookup` recognizes a local ref by that
    /// same `pid_gen.node()` or the `nonode@nohost` sentinel. A pre-dist timer
    /// therefore already survives distribution bring-up with no restamp. Calling
    /// `set_node(live_name)` at that point would be actively harmful: post-dist
    /// mints would carry `live_name`, which `normalize_timer_ref_for_lookup` does
    /// NOT recognize (it never adopts the live name), so `read_timer` /
    /// `cancel_timer` on a post-dist ref would miss. The one legitimate hook is
    /// [`Self::with_node`] at construction, used by `ProcessTable` to match the
    /// pid generator's node up front.
    pub fn set_node(&mut self, node: Atom) {
        self.node_atom = node;
    }

    /// The node atom currently used for newly-minted timer refs.
    pub fn node_atom(&self) -> &Atom {
        &self.node_atom
    }

    /// Record the `0`-based home index of the scheduler that owns this wheel, so
    /// freshly-minted timer refs carry it (see [`Self::arming_home`]).
    ///
    /// The `ProcessTable` calls this when its cross-scheduler outbox is installed
    /// (N>1); at N=1 no outbox exists, `arming_home` stays `None`, and the mint
    /// shape is byte-identical to the pre-N>1 wheel. Already-armed timers are
    /// untouched -- each entry keeps the exact ref it was minted under.
    pub fn set_arming_home(&mut self, home: usize) {
        self.arming_home = Some(home);
    }

    /// The `0`-based home index stamped onto newly-minted timer refs, or `None`
    /// at N=1.
    pub fn arming_home(&self) -> Option<usize> {
        self.arming_home
    }

    /// Number of live (not-yet-fired, not-cancelled) timers.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if there are no live timers.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` if the heap has any slots left to poll.
    ///
    /// This includes live timers and cancelled-timer tombstones that have not
    /// surfaced at the heap root yet. Scheduler polling uses this predicate so
    /// an entirely empty wheel can skip the clock read while a wheel with lazy
    /// tombstones still gets its normal expiry sweep.
    pub fn has_scheduled_slots(&self) -> bool {
        !self.heap.is_empty()
    }

    /// Monotonic-ms deadline at the HEAP ROOT -- the soonest deadline of any
    /// slot (a live timer OR a not-yet-swept tombstone), or `None` if the heap
    /// is empty.
    ///
    /// Unlike [`TimerWheel::next_deadline`], this does NOT pop leading
    /// tombstones, so it is an O(1) immutable peek fit for a hot-path predicate.
    /// A tombstone at the root can make it report the deadline of an
    /// already-cancelled timer; the caller must tolerate that. The R2c
    /// fast-resume gate does: it treats a root deadline `<= now` as "a timer may
    /// be due", which at worst forces ONE normal scheduler slot whose `expire`
    /// sweep drops the stale tombstone -- never a correctness issue, since
    /// `expire` fires only LIVE due timers. Cancelled timers with a FUTURE
    /// deadline (e.g. a `gen_server:call` timeout cancelled on reply) sit in the
    /// heap as future-dated tombstones and correctly read as "not due".
    pub fn peek_earliest_deadline(&self) -> Option<u64> {
        self.heap.peek().map(|Reverse(slot)| slot.deadline)
    }

    /// Register a one-shot timer firing `delay_ms` after `now`.
    ///
    /// Returns the freshly-minted [`ErlRef`] that identifies the timer for
    /// later cancel / read. `kind` controls the message shape on expiry:
    /// [`DeliveryKind::Wrapped`] delivers `{timeout, Ref, Msg}` (`start_timer`
    /// shape); [`DeliveryKind::Bare`] delivers the raw `Msg` (`send_after`
    /// shape). A `delay_ms` of 0 is valid: the timer is due at `now` and fires
    /// on the next [`TimerWheel::expire`] (matching OTP, where
    /// `start_timer(0, ...)` / `send_after(0, ...)` fires "immediately").
    pub fn start(
        &mut self,
        now: u64,
        delay_ms: u64,
        dest: OffHeapTerm,
        msg: OffHeapTerm,
        kind: DeliveryKind,
    ) -> ErlRef {
        let deadline = now.saturating_add(delay_ms);
        self.start_abs(deadline, dest, msg, kind)
    }

    /// Register a one-shot timer with an absolute monotonic deadline.
    ///
    /// Backs `start_timer/4` and `send_after/4` with `{abs, true}`: the caller
    /// supplies the absolute deadline directly. A deadline already in the past
    /// fires on the next [`TimerWheel::expire`].
    pub fn start_abs(
        &mut self,
        deadline: u64,
        dest: OffHeapTerm,
        msg: OffHeapTerm,
        kind: DeliveryKind,
    ) -> ErlRef {
        let r = self.fresh_timer_ref();
        self.start_abs_with_ref(r.clone(), deadline, dest, msg, kind);
        r
    }

    /// Register a one-shot timer at `now + delay_ms` keyed by a **caller-supplied**
    /// `ErlRef`, rather than a freshly-minted one.
    ///
    /// The push-only substrate seam ([`arm_native_timer_with_ref`] ->
    /// `dreamvm_process::ProcessTable`) needs this: a tokio host task's
    /// `NodeSubstrate::start_timer` must return the timer ref **synchronously**
    /// (the erly gen_server receive-timeout stores it to match the fire and to
    /// cancel on the next message), but the actual arming happens later, on the
    /// scheduler thread, at the `HostOp` drain. So the substrate mints the ref
    /// (the creation-0 local shape `local_ref` uses) and hands it here for the
    /// drain to arm the wheel with -- the ref the host already returned is the
    /// wheel key, so a subsequent [`cancel`](Self::cancel) by that ref matches.
    ///
    /// `r` must be unique (the substrate mints it from the global ref counter, so
    /// it is); re-using a live ref would overwrite the earlier entry.
    ///
    /// [`arm_native_timer_with_ref`]: dreamvm-process (`ProcessTable`)
    pub fn start_with_ref(
        &mut self,
        r: ErlRef,
        now: u64,
        delay_ms: u64,
        dest: OffHeapTerm,
        msg: OffHeapTerm,
        kind: DeliveryKind,
    ) {
        let deadline = now.saturating_add(delay_ms);
        self.start_abs_with_ref(r, deadline, dest, msg, kind);
    }

    /// Insert a timer entry keyed by `r` with an absolute deadline -- the shared
    /// body of [`start_abs`](Self::start_abs) (fresh ref) and
    /// [`start_with_ref`](Self::start_with_ref) (caller-supplied ref).
    fn start_abs_with_ref(
        &mut self,
        r: ErlRef,
        deadline: u64,
        dest: OffHeapTerm,
        msg: OffHeapTerm,
        kind: DeliveryKind,
    ) {
        self.entries.insert(
            r.clone(),
            TimerEntry {
                dest,
                msg,
                deadline,
                kind,
            },
        );
        let seq = self.seq;
        self.seq += 1;
        self.heap.push(Reverse(HeapSlot {
            deadline,
            seq,
            timer_ref: r,
        }));
    }

    /// Remaining milliseconds until the timer fires, or `None` if the ref is
    /// not a live timer (already fired / cancelled / never existed).
    ///
    /// Non-destructive: backs `read_timer`. Saturates at 0 for a past-due
    /// timer that has not yet been swept by [`TimerWheel::expire`] (OTP returns
    /// the actual remaining value, which is >= 0 for a still-active timer).
    pub fn read(&self, r: &ErlRef, now: u64) -> Option<u64> {
        self.entries.get(r).map(|e| e.deadline.saturating_sub(now))
    }

    /// Cancel a timer, returning the remaining milliseconds it had left, or
    /// `None` if the ref is not a live timer.
    ///
    /// Destructive: backs `cancel_timer`. The heap entry is left as a stale
    /// tombstone and skipped on the next [`TimerWheel::expire`] sweep.
    pub fn cancel(&mut self, r: &ErlRef, now: u64) -> Option<u64> {
        self.entries
            .remove(r)
            .map(|e| e.deadline.saturating_sub(now))
    }

    /// Drain every timer whose deadline is `<= now`, in deadline order.
    ///
    /// Returns `(dest, msg, ref, kind)` quads for the caller (process table) to
    /// resolve `dest` (pid or registered name), build and deliver the message,
    /// and wake the destination. The `kind` field controls the message shape or
    /// names an internal no-message wake:
    /// [`DeliveryKind::Wrapped`] -> `{timeout, Ref, Msg}`;
    /// [`DeliveryKind::Bare`] -> `Msg` directly. Receive, await, and fiber wake
    /// kinds are interpreted by the process table before ordinary delivery.
    ///
    /// Stale heap tombstones (refs no longer in `entries` because they were
    /// cancelled or read) are skipped. Stops at the first heap entry whose
    /// deadline is in the future, since the heap is deadline-ordered.
    pub fn expire(&mut self, now: u64) -> Vec<(Term, Term, ErlRef, DeliveryKind)> {
        let mut fired = Vec::new();
        while let Some(Reverse(slot)) = self.heap.peek() {
            if slot.deadline > now {
                break;
            }
            // Deadline is due; pop it.
            let Reverse(slot) = self.heap.pop().expect("peek succeeded");
            // Skip tombstones: refs cancelled (or otherwise removed) since push.
            if let Some(entry) = self.entries.remove(&slot.timer_ref) {
                // Hand the stored values back as raw `Term`s: the caller
                // (process table) builds the message and copies it into the
                // *target* process's live arena, so the off-heap wrapper has done
                // its job (surviving the arming process's GC) and is unwrapped here.
                fired.push((
                    entry.dest.into_term(),
                    entry.msg.into_term(),
                    slot.timer_ref,
                    entry.kind,
                ));
            }
        }
        fired
    }

    /// Monotonic-ms deadline of the soonest live timer, or `None` if the wheel
    /// is empty (or holds only tombstones at the top).
    ///
    /// Lets the scheduler decide how long it may park before the next timer is
    /// due (the A4 idle-park loop bounds its sleep on this). Pops leading
    /// tombstones so the returned deadline always corresponds to a live timer.
    pub fn next_deadline(&mut self) -> Option<u64> {
        while let Some(Reverse(slot)) = self.heap.peek() {
            if self.entries.contains_key(&slot.timer_ref) {
                return Some(slot.deadline);
            }
            // Leading tombstone: drop it and look at the next.
            let _ = self.heap.pop();
        }
        None
    }

    /// Mint a fresh timer ref using the wheel's configured node atom.
    ///
    /// Draws from the single node-wide ref counter in `dreamvm-term`
    /// ([`dreamvm_term::next_ref_counter`]) shared with `make_ref/0` and process
    /// monitor refs. Previously this crate ran its own counter starting at 1, so
    /// a timer ref could be byte-identical to a monitor ref minted in
    /// `dreamvm-bif-erlang`; the unified counter (anticipated by this crate's
    /// own "unify at v0.5" note, now pulled forward) guarantees every minted ref
    /// is globally unique. The 64-bit counter is split into low/high id words
    /// matching `make_ref/0`'s wire shape.
    ///
    /// The node atom is `self.node_atom`: `nonode@nohost` for a non-distributed VM
    /// (the boot sentinel, identical to OTP's `erts_this_node = am_Noname /
    /// creation 0`), or the live node atom set at wheel construction
    /// ([`TimerWheel::with_node`]) for a node that boots with a name.
    ///
    /// The encode-time rewrite in `dreamvm-distribution::local_identity::resolve`
    /// still fires for any ref that reaches the wire: `nonode@nohost`-sentinel
    /// refs are rewritten via `is_local_node`, and live-node refs with creation=0
    /// are rewritten via the `creation == 0 && node == self.node` guard. Both
    /// shapes are handled correctly on the outbound path.
    fn fresh_timer_ref(&self) -> ErlRef {
        let counter = dreamvm_term::next_ref_counter();
        let (lo, hi) = dreamvm_term::ref_counter_words(counter);
        // The third id word carries the arming scheduler's home as a 1-based
        // scheduler number (`home + 1`), or `0` at N=1 (no cross-scheduler
        // routing). `cancel_timer` / `read_timer` read it back via
        // `arming_home_of_ref` to route the access to the wheel that holds the
        // timer -- OTP's `esdp->no`-in-the-ref discipline. The (lo, hi) pair is
        // already globally unique, so tagging the third word never collides.
        let home_word = self.arming_home.map(|h| h as u32 + 1).unwrap_or(0);
        ErlRef::new(self.node_atom.clone(), 0, &[lo, hi, home_word])
            .expect("fresh_timer_ref: ErlRef::new must succeed with valid inputs")
    }
}

/// Compile-time enforcement of the thread-safety contract (see the module doc):
/// a `TimerWheel` must be `Send` so it can be moved onto the one scheduler thread
/// that owns it. It is deliberately **not** asserted `Sync` -- sharing a single
/// wheel across threads by shared reference is a contract violation, and the type
/// system should refuse it rather than have callers reach for a lock.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<TimerWheel>();
};

/// The single node-wide monotonic epoch instant.
///
/// Both the millisecond timer clock ([`now_ms`]) and the nanosecond clock that
/// backs `erlang:monotonic_time` ([`now_ns`]) read from this one `Instant`, so
/// a deadline computed in `erlang:monotonic_time` units and an `{abs, true}`
/// timer's expiry sweep share the exact same epoch -- the invariant OTP's
/// single `erts_get_monotonic_time` source provides. A second, independent
/// epoch would leave the two clocks offset by the gap between their first
/// reads, silently skewing every `{abs, true}` deadline.
fn mono_epoch() -> std::time::Instant {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    *EPOCH.get_or_init(std::time::Instant::now)
}

/// Node-wide monotonic clock in milliseconds.
///
/// The wheel itself is time-source-agnostic (every method takes `now`), but
/// the timer BIFs and the scheduler need a *shared, consistent* clock so a
/// `start_timer` registered in one slot expires at the right wall-clock moment
/// in a later slot. This is that shared source: milliseconds since a fixed
/// process-global epoch (`mono_epoch`), which is monotonic and never goes
/// backwards.
///
/// OTP analogue: `erts_get_monotonic_time` (`erl_time_sup.c`) -- a monotonic
/// clock with a fixed offset, used by both `start_timer` argument conversion
/// and the timer-service expiry sweep. OTP's monotonic time is in native
/// units (sub-millisecond, typically nanoseconds); DREAM's wheel deals only
/// in whole milliseconds (BEAM timer resolution), so `now_ms` truncates to
/// ms rather than matching OTP's unit.
pub fn now_ms() -> u64 {
    mono_epoch().elapsed().as_millis() as u64
}

/// Node-wide monotonic clock in nanoseconds, anchored on the *same* epoch as
/// [`now_ms`].
///
/// This is the value `erlang:monotonic_time/0,1` reads (truncated to the
/// requested unit). Sharing the crate's single epoch with [`now_ms`] is the load-bearing
/// part: `erlang:start_timer(monotonic_time(millisecond) + T, _, _, [{abs,
/// true}])` computes its deadline against this clock, and the timer wheel's
/// expiry sweep compares it against [`now_ms`]. If the two read different
/// epochs the absolute deadline is off by the inter-epoch gap. OTP avoids this
/// because both the BIF-arg conversion and the timer service read the one
/// `erts_get_monotonic_time` clock; DREAM mirrors that by routing both through
/// this crate's single epoch.
pub fn now_ns() -> i64 {
    // `Instant::elapsed` is a non-negative `Duration`; the cast is safe for any
    // realistic uptime (i64 ns overflows after ~292 years).
    mono_epoch().elapsed().as_nanos() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{Pid, ReprView};
    use erly_symbols::Pid as ErlPid;

    /// A pid destination `Term` for tests.
    fn pid(id: u32) -> Term {
        Term::pid(Pid::new(ErlPid::new(nonode_atom().clone(), id, 0, 0)))
    }

    fn int_msg(n: i64) -> Term {
        Term::int(n)
    }

    /// Convenience: start a wrapped (start_timer-style) timer. Detaches the
    /// dest/msg off-heap the way the BIF call site does.
    fn start_wrapped(w: &mut TimerWheel, now: u64, delay: u64, dest: Term, msg: Term) -> ErlRef {
        w.start(
            now,
            delay,
            OffHeapTerm::detach(&dest),
            OffHeapTerm::detach(&msg),
            DeliveryKind::Wrapped,
        )
    }

    /// Convenience: start a bare (send_after-style) timer.
    fn start_bare(w: &mut TimerWheel, now: u64, delay: u64, dest: Term, msg: Term) -> ErlRef {
        w.start(
            now,
            delay,
            OffHeapTerm::detach(&dest),
            OffHeapTerm::detach(&msg),
            DeliveryKind::Bare,
        )
    }

    #[test]
    fn arming_home_round_trips_through_the_minted_ref() {
        // Default (N=1) wheel: no home stamp -> the third id word is 0 and
        // `arming_home_of_ref` reads "no home" (byte-identical mint shape).
        let mut w = TimerWheel::new();
        assert_eq!(w.arming_home(), None);
        let r0 = start_wrapped(&mut w, 0, 100, pid(1), int_msg(9));
        assert_eq!(
            r0.ids().get(2).copied(),
            Some(0),
            "N=1 mint stamps word 3 = 0"
        );
        assert_eq!(arming_home_of_ref(&r0), None);

        // N>1 wheel homed on scheduler 3: the mint stamps `home + 1` (1-based, per
        // OTP's scheduler-id-in-the-ref), and `arming_home_of_ref` recovers 3.
        let mut w3 = TimerWheel::new();
        w3.set_arming_home(3);
        let r3 = start_wrapped(&mut w3, 0, 100, pid(1), int_msg(9));
        assert_eq!(
            r3.ids().get(2).copied(),
            Some(4),
            "home 3 stamps word 3 = 4"
        );
        assert_eq!(arming_home_of_ref(&r3), Some(3));

        // Home 0 must NOT collide with the "no home" sentinel: it stamps 1.
        let mut w0 = TimerWheel::new();
        w0.set_arming_home(0);
        let r = start_wrapped(&mut w0, 0, 100, pid(1), int_msg(9));
        assert_eq!(arming_home_of_ref(&r), Some(0));

        // The wheel still finds its own homed timer by the exact minted ref (the
        // local fast path keys on the same word-3-tagged ref).
        assert_eq!(w3.read(&r3, 0), Some(100));
        assert_eq!(w3.cancel(&r3, 0), Some(100));
        assert!(w3.read(&r3, 0).is_none());
    }

    #[test]
    fn start_then_expire_delivers_the_entry() {
        let mut w = TimerWheel::new();
        let r = start_wrapped(&mut w, 1_000, 500, pid(7), int_msg(42));
        assert_eq!(w.len(), 1);

        // Not due yet at now=1499.
        assert!(w.expire(1_499).is_empty());
        assert_eq!(w.len(), 1);

        // Due at the deadline (1500).
        let fired = w.expire(1_500);
        assert_eq!(fired.len(), 1);
        let (dest, msg, fired_ref, kind) = &fired[0];
        assert!(matches!(dest.view(), ReprView::Pid(_)));
        assert!(matches!(msg.view(), ReprView::Int(42)));
        assert_eq!(*fired_ref, r);
        assert_eq!(*kind, DeliveryKind::Wrapped);
        assert!(w.is_empty(), "fired timer must leave the wheel");
    }

    #[test]
    fn expire_drains_all_due_in_deadline_order() {
        let mut w = TimerWheel::new();
        // Register out of deadline order.
        let _r_late = start_wrapped(&mut w, 0, 300, pid(1), int_msg(3));
        let _r_early = start_wrapped(&mut w, 0, 100, pid(1), int_msg(1));
        let _r_mid = start_wrapped(&mut w, 0, 200, pid(1), int_msg(2));

        let fired = w.expire(250);
        // Two due (100, 200), one not (300).
        assert_eq!(fired.len(), 2);
        let payloads: Vec<i64> = fired
            .iter()
            .map(|(_, m, _, _)| match m.view() {
                ReprView::Int(n) => n,
                _ => panic!("expected int"),
            })
            .collect();
        assert_eq!(payloads, vec![1, 2], "must drain in deadline order");
        assert_eq!(w.len(), 1, "the 300ms timer remains");
    }

    #[test]
    fn read_is_non_destructive_and_returns_remaining() {
        let mut w = TimerWheel::new();
        let r = start_wrapped(&mut w, 1_000, 500, pid(1), int_msg(0));

        assert_eq!(w.read(&r, 1_000), Some(500));
        assert_eq!(w.read(&r, 1_200), Some(300));
        // Still present after reads.
        assert_eq!(w.len(), 1);
        // Past-due but unswept: saturates at 0, still readable.
        assert_eq!(w.read(&r, 2_000), Some(0));
    }

    #[test]
    fn cancel_returns_remaining_and_removes() {
        let mut w = TimerWheel::new();
        let r = start_wrapped(&mut w, 1_000, 500, pid(1), int_msg(0));

        assert_eq!(w.cancel(&r, 1_200), Some(300));
        assert!(w.is_empty());
        // Second cancel: gone.
        assert_eq!(w.cancel(&r, 1_200), None);
    }

    #[test]
    fn cancel_after_fire_returns_none() {
        let mut w = TimerWheel::new();
        let r = start_wrapped(&mut w, 0, 100, pid(1), int_msg(0));
        let fired = w.expire(100);
        assert_eq!(fired.len(), 1);
        // OTP: cancel_timer on an already-fired ref returns `false` -> None here.
        assert_eq!(w.cancel(&r, 100), None);
        assert_eq!(w.read(&r, 100), None);
    }

    #[test]
    fn read_or_cancel_unknown_ref_returns_none() {
        let mut w = TimerWheel::new();
        // Mint a ref that was never registered with this wheel, simulating an
        // unknown ref. Use a separate wheel to get a ref without registering.
        let mut other = TimerWheel::new();
        let r = other.start(
            0,
            0,
            OffHeapTerm::detach(&pid(99)),
            OffHeapTerm::detach(&int_msg(0)),
            DeliveryKind::Bare,
        );
        assert_eq!(w.read(&r, 0), None);
        assert_eq!(w.cancel(&r, 0), None);
    }

    #[test]
    fn cancelled_timer_is_not_redelivered_by_expire() {
        let mut w = TimerWheel::new();
        let r = start_wrapped(&mut w, 0, 100, pid(1), int_msg(0));
        assert_eq!(w.cancel(&r, 50), Some(50));
        // The heap still holds a tombstone; expire must skip it.
        let fired = w.expire(200);
        assert!(fired.is_empty(), "cancelled timer must not fire");
    }

    #[test]
    fn next_deadline_skips_tombstones_and_reports_soonest() {
        let mut w = TimerWheel::new();
        let r_soon = start_wrapped(&mut w, 0, 100, pid(1), int_msg(0));
        let _r_later = start_wrapped(&mut w, 0, 500, pid(1), int_msg(1));
        assert_eq!(w.next_deadline(), Some(100));

        // Cancel the soonest; next_deadline must skip its tombstone.
        w.cancel(&r_soon, 0);
        assert_eq!(w.next_deadline(), Some(500));
    }

    #[test]
    fn receive_timeout_kind_round_trips_through_expire() {
        // The wheel is delivery-kind agnostic: a `ReceiveTimeout` timer fires
        // in deadline order and reports its kind so the process table can
        // resume (rather than deliver) the target. The payload is unused for
        // this kind; `Repr::Nil` is the placeholder the table ignores.
        let mut w = TimerWheel::new();
        let r = w.start_abs(
            100,
            OffHeapTerm::detach(&pid(1)),
            OffHeapTerm::detach(&Term::nil()),
            DeliveryKind::ReceiveTimeout,
        );
        let fired = w.expire(100);
        assert_eq!(fired.len(), 1, "receive-after timer must fire at deadline");
        let (_dest, _msg, fired_ref, kind) = &fired[0];
        assert_eq!(*fired_ref, r, "fired ref must match the armed ref");
        assert_eq!(
            *kind,
            DeliveryKind::ReceiveTimeout,
            "the wheel must carry the ReceiveTimeout kind through to expiry"
        );
    }

    #[test]
    fn zero_delay_fires_on_next_expire() {
        let mut w = TimerWheel::new();
        let _r = start_wrapped(&mut w, 1_000, 0, pid(1), int_msg(9));
        let fired = w.expire(1_000);
        assert_eq!(fired.len(), 1, "delay_ms=0 is due immediately");
    }

    #[test]
    fn start_abs_uses_absolute_deadline() {
        let mut w = TimerWheel::new();
        let _r = w.start_abs(
            1_500,
            OffHeapTerm::detach(&pid(1)),
            OffHeapTerm::detach(&int_msg(0)),
            DeliveryKind::Wrapped,
        );
        assert!(w.expire(1_499).is_empty());
        assert_eq!(w.expire(1_500).len(), 1);
    }

    // -----------------------------------------------------------------------
    // send_after: bare delivery kind
    // -----------------------------------------------------------------------

    /// `send_after` timers must carry `DeliveryKind::Bare` and fire the raw
    /// message (not wrapped in `{timeout, Ref, Msg}`). The distinction is
    /// recorded in the fired tuple; the caller (scheduler/process table)
    /// uses it to decide the message shape.
    ///
    /// OTP source: `erl_hl_timer.c send_after_3` -- `setup_bif_timer` with
    /// the `is_head_in_value` flag cleared (bare delivery).
    #[test]
    fn send_after_bare_delivery_kind_is_preserved() {
        let mut w = TimerWheel::new();
        let r = start_bare(&mut w, 0, 100, pid(3), int_msg(99));
        let fired = w.expire(100);
        assert_eq!(fired.len(), 1);
        let (dest, msg, fired_ref, kind) = &fired[0];
        assert!(matches!(dest.view(), ReprView::Pid(_)));
        assert!(matches!(msg.view(), ReprView::Int(99)));
        assert_eq!(*fired_ref, r);
        assert_eq!(*kind, DeliveryKind::Bare, "send_after must yield Bare kind");
    }

    #[test]
    fn send_after_cancel_works_same_as_start_timer() {
        let mut w = TimerWheel::new();
        let r = start_bare(&mut w, 1_000, 500, pid(4), int_msg(0));
        assert_eq!(w.cancel(&r, 1_200), Some(300));
        assert!(w.is_empty());
    }

    #[test]
    fn wrapped_and_bare_timers_can_coexist() {
        let mut w = TimerWheel::new();
        let _rw = start_wrapped(&mut w, 0, 100, pid(1), int_msg(1));
        let _rb = start_bare(&mut w, 0, 100, pid(2), int_msg(2));
        let fired = w.expire(100);
        assert_eq!(fired.len(), 2);
        let kinds: Vec<_> = fired.iter().map(|(_, _, _, k)| *k).collect();
        assert!(kinds.contains(&DeliveryKind::Wrapped));
        assert!(kinds.contains(&DeliveryKind::Bare));
    }

    // -----------------------------------------------------------------------
    // Node-identity epoch transition (on-demand distribution bring-up)
    //
    // A node that mints timers as `nonode@nohost` and later brings distribution
    // up (`net_kernel:start`) must not lose those timers. OTP keys the wheel on
    // the ref's number words alone (`btm_rbt_lookup(srv->btm_tree, trefn)`,
    // `erl_hl_timer.c:2106`), gated only by `is_not_internal_ref`
    // (`erl_hl_timer.c:2245`); a ref minted before `setnode` stays an internal
    // ref afterwards, so it survives the epoch. This pins the equivalent property
    // at the wheel boundary: `set_node` restamps only FUTURE mints and must never
    // re-key or drop an already-armed timer.
    // -----------------------------------------------------------------------

    #[test]
    fn ref_minted_before_set_node_still_resolves_after_the_epoch_change() {
        // Pre-distribution epoch: timers mint with the `nonode@nohost` sentinel.
        let mut w = TimerWheel::new();
        let pre = start_wrapped(&mut w, 1_000, 500, pid(1), int_msg(7));
        assert_eq!(
            pre.node().as_str(),
            "nonode@nohost",
            "a pre-distribution ref carries the sentinel"
        );

        // Distribution comes up: the wheel adopts a live name for FUTURE mints.
        let live: Atom = "dream@host".parse().expect("valid node atom");
        w.set_node(live.clone());
        assert_eq!(w.node_atom(), &live, "set_node restamps future mints");

        // The pre-epoch ref is unchanged and still fully readable.
        assert_eq!(
            w.read(&pre, 1_000),
            Some(500),
            "a pre-epoch timer must still read after set_node"
        );

        // A ref minted after the epoch carries the live atom (set_node took).
        let post = start_wrapped(&mut w, 1_000, 500, pid(2), int_msg(8));
        assert_eq!(
            post.node().as_str(),
            "dream@host",
            "a post-epoch ref carries the live node atom"
        );

        // Cancel the pre-epoch timer by its ORIGINAL ref: must hit and remove.
        assert_eq!(
            w.cancel(&pre, 1_200),
            Some(300),
            "a pre-epoch timer must still cancel by its original ref after set_node"
        );

        // The post-epoch timer is independent and still fires on schedule.
        let fired = w.expire(1_500);
        assert_eq!(fired.len(), 1, "the post-epoch timer fires independently");
        assert_eq!(fired[0].2, post, "the fired timer is the post-epoch one");
    }

    // -----------------------------------------------------------------------
    // Thread-safety contract (v0.7 #200: harden the wheel under N=CPU)
    //
    // The wheel is single-owner per scheduler thread (see the module doc). Two
    // properties back that contract:
    //
    //   1. Single-wheel operational soundness: an arbitrary interleaving of
    //      arm / cancel / read / expire never loses a cancel, never double-fires,
    //      and never lies about the remaining time -- the data structure stays
    //      internally consistent under heavy churn. This is the exclusive-owner
    //      path a scheduler thread actually drives.
    //
    //   2. Cross-thread ref uniqueness: N wheels minting refs on N real threads
    //      at once still produce globally-unique timer refs, because the mint
    //      draws from one shared `AtomicU64`. A non-atomic counter (or a
    //      per-wheel counter, the pre-unification shape) would collide here.
    //
    // Together they are the "already race-free by construction, here's the proof"
    // outcome: (1) proves the owning thread's access pattern is sound, (2) proves
    // the one genuinely-shared cross-thread datum is safe.
    // -----------------------------------------------------------------------

    /// Tiny deterministic LCG so the stress interleaving is reproducible (no
    /// dev-dependency, no flakiness). Numerical Recipes constants.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[test]
    fn interleaved_arm_cancel_read_expire_preserves_invariants() {
        // Drive a long, mixed workload against one wheel and check it against a
        // shadow model: the set of live (ref -> deadline) timers we expect. Any
        // lost cancel (a cancelled timer that later fires), double-fire (a ref in
        // two expire batches), or read that disagrees with the model is caught.
        let mut w = TimerWheel::new();
        let mut rng = Lcg(0xDEADBEEF);
        let mut live: HashMap<ErlRef, u64> = HashMap::new();
        let mut ever_fired: std::collections::HashSet<ErlRef> = std::collections::HashSet::new();
        let mut now: u64 = 0;

        for _ in 0..20_000 {
            match rng.below(4) {
                // Arm a fresh timer somewhere in [now, now+500).
                0 => {
                    let deadline = now + rng.below(500);
                    let r = w.start_abs(
                        deadline,
                        OffHeapTerm::detach(&pid(1)),
                        OffHeapTerm::detach(&int_msg(0)),
                        DeliveryKind::Bare,
                    );
                    assert!(
                        !ever_fired.contains(&r),
                        "a freshly-minted ref must never collide with an already-fired ref"
                    );
                    assert!(
                        live.insert(r, deadline).is_none(),
                        "minted ref must be unique"
                    );
                }
                // Cancel a live (or already-dead) timer and check the return.
                1 => {
                    if let Some(r) = live.keys().next().cloned() {
                        let expect = live[&r].saturating_sub(now);
                        assert_eq!(
                            w.cancel(&r, now),
                            Some(expect),
                            "cancel of a live timer returns its remaining ms"
                        );
                        live.remove(&r);
                        // Second cancel of the same ref is a no-op.
                        assert_eq!(w.cancel(&r, now), None, "double-cancel returns None");
                    }
                }
                // Read a live timer; the wheel must not lie about remaining time.
                2 => {
                    if let Some((r, deadline)) = live.iter().next() {
                        assert_eq!(
                            w.read(r, now),
                            Some(deadline.saturating_sub(now)),
                            "read must report the true remaining ms and not mutate"
                        );
                    }
                }
                // Advance the clock and expire everything now due.
                _ => {
                    now += rng.below(120);
                    let fired = w.expire(now);
                    for (_dest, _msg, r, _kind) in fired {
                        // Fired timers must have been live and actually due.
                        let deadline = live
                            .remove(&r)
                            .expect("expire must only fire refs we believe are live (no lost cancel / phantom fire)");
                        assert!(
                            deadline <= now,
                            "a fired timer must be at or past its deadline"
                        );
                        assert!(
                            ever_fired.insert(r),
                            "a timer must never fire twice (no double-fire)"
                        );
                    }
                }
            }

            // Structural invariant every step: the wheel's live count equals the
            // shadow model's. A leaked tombstone that resurrected, or a dropped
            // live entry, would break this.
            assert_eq!(
                w.len(),
                live.len(),
                "wheel live-count must track the shadow model exactly"
            );
        }

        // Drain the tail: everything still live fires exactly once, nothing else.
        let drained = w.expire(u64::MAX);
        assert_eq!(
            drained.len(),
            live.len(),
            "the final drain fires every remaining live timer"
        );
        for (_d, _m, r, _k) in drained {
            assert!(live.remove(&r).is_some(), "drained ref was live");
            assert!(ever_fired.insert(r), "no double-fire in the final drain");
        }
        assert!(live.is_empty(), "no live timer left unaccounted for");
        assert!(w.is_empty(), "wheel is fully drained");
    }

    #[test]
    fn concurrent_wheels_mint_globally_unique_refs() {
        // Mirror the real N=CPU architecture: N threads, each owning its OWN
        // wheel (never shared), all arming + cancelling + reading + expiring at
        // once. Because every wheel mints from the one shared `AtomicU64` ref
        // counter, the union of refs minted across ALL wheels must be globally
        // unique. A per-wheel or non-atomic counter would collide here -- and a
        // collision means two distinct timers with the same ref, which would let
        // one process's cancel_timer nuke another's timer once cross-scheduler
        // routing lands. This is the one genuinely-shared cross-thread datum the
        // wheel touches, so this is where the data race would live.
        const THREADS: usize = 8;
        const PER_THREAD: usize = 4_000;

        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                std::thread::spawn(move || {
                    let mut w = TimerWheel::new();
                    let mut rng = Lcg(0x1000 + t as u64);
                    let mut minted: Vec<ErlRef> = Vec::with_capacity(PER_THREAD);
                    let mut now: u64 = 0;
                    for _ in 0..PER_THREAD {
                        let r = w.start_abs(
                            now + rng.below(200),
                            OffHeapTerm::detach(&pid(t as u32)),
                            OffHeapTerm::detach(&int_msg(t as i64)),
                            DeliveryKind::Bare,
                        );
                        minted.push(r.clone());
                        // Exercise the rest of the surface so the wheel churns
                        // under real thread scheduling, not just the mint path.
                        match rng.below(3) {
                            0 => {
                                let _ = w.cancel(&r, now);
                            }
                            1 => {
                                let _ = w.read(&r, now);
                            }
                            _ => {
                                now += rng.below(40);
                                let _ = w.expire(now);
                            }
                        }
                    }
                    minted
                })
            })
            .collect();

        let mut all: std::collections::HashSet<ErlRef> = std::collections::HashSet::new();
        let mut total = 0usize;
        for h in handles {
            let refs = h.join().expect("stress thread must not panic");
            total += refs.len();
            for r in refs {
                assert!(
                    all.insert(r),
                    "two concurrently-minted timer refs collided -- the shared ref \
                     counter is not race-free"
                );
            }
        }
        assert_eq!(
            total,
            THREADS * PER_THREAD,
            "every thread minted its full quota"
        );
        assert_eq!(
            all.len(),
            THREADS * PER_THREAD,
            "all timer refs across all wheels are globally unique"
        );
    }
}
