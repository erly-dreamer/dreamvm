//! Per-MFA timing aggregation replicating `fprof:analyse/1`.
//!
//! [`FprofAnalysis::compute`] walks a decoded [`FprofEvent`] stream and
//! produces a global per-function `{cnt, acc, own}` table, equivalent to
//! running `fprof:analyse/1` with the `{totals, true}` option. Time
//! values are in microseconds throughout (OTP stores them as integer
//! microseconds; `fprof:analyse` displays them as fractional
//! milliseconds).
//!
//! ## Attribution semantics
//!
//! - **CNT** is the number of times a function was called. Incremented
//!   once per `Call` event that changes the active function.
//! - **OWN** is the wall-clock time a function spent executing,
//!   excluding time spent in its callees. Credited when a function is
//!   displaced from the stack top by a call, return, scheduling-out,
//!   or exit.
//! - **ACC** is the wall-clock time including callee time. Credited
//!   during stack unwind on `return_to` and at process exit. Each
//!   function is charged ACC at most once per return event; when a
//!   function appears recursively on the stack, the outermost
//!   (longest-span) instance is charged.
//!
//! Stack unwind is iterative. Deeply nested or tail-recursive trace
//! data does not consume the Rust call stack, while duplicate frames
//! retain OTP's rear-to-front, longest-span attribution.
//!
//! ## Pseudo-functions
//!
//! fprof inserts pseudo-function entries into the table:
//! - **`suspend`** represents time a process spent descheduled
//!   (`out`/`in` pairs, plus the initial level `trace_spawn` pushes for
//!   a spawned child). OWN is always zero because the process was
//!   not running.
//! - **`garbage_collect`** represents time spent in GC (`gc_*_start` /
//!   `gc_*_end` pairs). OWN equals ACC.
//! - **`undefined`** represents intervals a process ran in a function
//!   the tracer could not identify (`trace_in` with a zero payload;
//!   fprof seeds `[{undefined, TS}]` the same way).
//!
//! Access pseudo-function entries with [`FprofAnalysis::pseudo`] using
//! the names `"suspend"`, `"garbage_collect"`, and `"undefined"`.
//!
//! ## Scope
//!
//! Timing is computed only for `NowStyle` timestamps (the only kind
//! `fprof:trace/2` produces). Events carrying monotonic or
//! strict-monotonic timestamps still advance the call stack and
//! increment CNT, but contribute no time to OWN or ACC.
//!
//! [`FprofAnalysis::compute`] returns
//! [`FprofAnalysisError::InconsistentTrace`] when the event stream
//! reaches a state that OTP's `fprof` state machine rejects (for
//! example, a `call` arriving while the process is suspended or
//! garbage-collecting). Well-formed fprof trace files never trigger
//! this error; it surfaces for trace streams that mix fprof events
//! with shapes from another tracer.

use std::collections::{HashMap, HashSet};

use crate::events::Timestamp;
use erly_symbols::{Mfa, Pid};

use crate::fprof::error::FprofAnalysisError;
use crate::fprof::event::{FprofEvent, FprofMfaArgs};

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Per-MFA timing triple produced by [`FprofAnalysis::compute`].
///
/// Units: microseconds (same as OTP's internal representation).
/// Multiply by `0.001` to get the milliseconds that
/// `fprof:analyse/1` displays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MfaTiming {
    /// Number of times the function was called in the trace.
    pub cnt: u64,
    /// Accumulated time including callee time (microseconds).
    pub acc: i64,
    /// Own time excluding callee time (microseconds).
    pub own: i64,
}

/// Global per-MFA analysis, equivalent to `fprof:analyse/1` with
/// `{totals, true}`.
///
/// Keyed by [`Mfa`] for real functions and by a display name
/// for pseudo-functions (`"suspend"`, `"garbage_collect"`).
/// Access real-function entries with [`FprofAnalysis::mfa`] and
/// pseudo-function entries with [`FprofAnalysis::pseudo`].
#[derive(Debug, Clone, Default)]
pub struct FprofAnalysis {
    mfa: HashMap<Mfa, MfaTiming>,
    pseudo: HashMap<&'static str, MfaTiming>,
}

impl FprofAnalysis {
    /// Return the timing for the given MFA, if it appeared in the trace.
    pub fn mfa(&self, key: &Mfa) -> Option<&MfaTiming> {
        self.mfa.get(key)
    }

    /// Return the timing for a pseudo-function by name
    /// (`"suspend"`, `"garbage_collect"`, or `"undefined"`), if it
    /// appeared.
    pub fn pseudo(&self, name: &str) -> Option<&MfaTiming> {
        self.pseudo.get(name)
    }

    /// Iterate over all real-function entries.
    pub fn iter_mfa(&self) -> impl Iterator<Item = (&Mfa, &MfaTiming)> {
        self.mfa.iter()
    }

    /// Iterate over all pseudo-function entries.
    pub fn iter_pseudo(&self) -> impl Iterator<Item = (&&'static str, &MfaTiming)> {
        self.pseudo.iter()
    }

    /// Compute the global per-MFA analysis from an already-decoded event
    /// stream, replicating `fprof:analyse/1`'s `{totals, true}` output.
    ///
    /// Pure: takes the decoded events slice, allocates internal state,
    /// returns the aggregated result. No I/O.
    ///
    /// Events that cannot contribute timing (non-NowStyle timestamps,
    /// `Drop`) are skipped gracefully; CNT is still updated where
    /// appropriate. An `Unknown` event is skipped unless it is a
    /// recognized `trace_ts` metadata event (per fprof.erl's
    /// `trace_handler`), which still advances the global trace-end
    /// timestamp that closes open stacks. Intervals spanning a `Drop`
    /// are charged as if uninterrupted, so timing is approximate when
    /// the input contains [`FprofEvent::Drop`].
    ///
    /// # Errors
    ///
    /// Returns [`FprofAnalysisError::InconsistentTrace`] when the event
    /// stream reaches a state OTP's `fprof` state machine rejects (a
    /// `Call` arriving while the pid is suspended or garbage-collecting,
    /// or an `In` whose stack top is not `suspend`). Well-formed fprof
    /// trace files never trigger this; it fires only for non-fprof
    /// trace streams with inconsistent scheduling, GC, or call ordering.
    pub fn compute(events: &[FprofEvent]) -> Result<Self, FprofAnalysisError> {
        let mut state = AnalysisState::default();
        for ev in events {
            state.handle(ev)?;
        }
        Ok(state.into_analysis())
    }
}

// ---------------------------------------------------------------------------
// Internal state machine
// ---------------------------------------------------------------------------

/// A stack entry: either a real MFA, one of the two pseudo-functions, or
/// the unknown running function (`trace_in` with a zero payload).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum StackEntry {
    Mfa(Mfa),
    Suspend,
    GarbageCollect,
    /// OTP seeds `[{undefined, TS}]` when a process's first scheduling-in
    /// carries a zero payload (fprof.erl trace_handler maps `0` to
    /// `undefined` and trace_in seeds the stack with it). Clocks charged
    /// to it are published as the `"undefined"` pseudo-function.
    Undefined,
}

impl StackEntry {
    fn is_suspend(&self) -> bool {
        matches!(self, StackEntry::Suspend)
    }
    fn is_gc(&self) -> bool {
        matches!(self, StackEntry::GarbageCollect)
    }
}

type Level = Vec<(StackEntry, Timestamp)>;
type Stack = Vec<Level>;

struct StackSlot {
    key: Pid,
    stack: Stack,
    was_present: bool,
}

/// Mutable aggregation state for a single pass through the event stream.
#[derive(Default)]
struct AnalysisState {
    /// Per-Pid call stacks.
    stacks: HashMap<Pid, Stack>,
    /// Accumulated clock data (keyed by StackEntry).
    clocks: HashMap<StackEntry, RawClocks>,
    /// Single global last-seen timestamp (the ts of the last trace message),
    /// used to close all open stacks at end-of-trace. fprof maintains one
    /// global `last_ts` and calls `end_of_trace` with it for every stack.
    global_last_ts: Option<Timestamp>,
    /// Per-pid init_cnt, counting down from 2 on spawn (fprof.erl:1427).
    ///
    /// Initialised to 2 when a `Spawned` event is received.  Decremented
    /// by `init_log` (fprof.erl:3004-3005) on each `Call` event.  When
    /// `init_cnt == 2` and the stack is `[[{Func, FirstInTS}]]` with
    /// `Func == callee`, the `trace_call` init_cnt arm fires
    /// (fprof.erl:2617-2627): `FirstInTS` is used for `call_push` instead
    /// of the call event's own timestamp.
    proc_init_cnt: HashMap<Pid, u8>,
}

#[derive(Default, Debug, Clone)]
struct RawClocks {
    cnt: u64,
    own: i64,
    acc: i64,
}

/// The initial-call MFA of a spawn record, in arity form as OTP's
/// `trace_spawn` builds it (`{M, F, length(Args)}`).
fn init_mfa_of(init: &FprofMfaArgs) -> Mfa {
    match init {
        FprofMfaArgs::Arity(mfa) => mfa.clone(),
        FprofMfaArgs::Args {
            module,
            function,
            args,
        } => Mfa {
            module: module.clone(),
            function: function.clone(),
            arity: args.len() as u32,
        },
    }
}

/// Elapsed microseconds between two timestamps under the module's unit
/// policy: only `NowStyle` pairs carry microseconds (OTP fprof always
/// records with the `timestamp` flag), and a single interval saturates
/// at the `i64` bounds rather than overflowing.
fn timed_delta_us(from: &Timestamp, to: &Timestamp) -> i64 {
    match (from, to) {
        (Timestamp::NowStyle { .. }, Timestamp::NowStyle { .. }) => {
            from.delta_to(to).unwrap_or(0).max(0)
        }
        _ => 0,
    }
}

/// A stack entry name for typed error diagnostics.
fn stack_entry_name(entry: &StackEntry) -> &'static str {
    match entry {
        StackEntry::Suspend => "suspend",
        StackEntry::GarbageCollect => "garbage_collect",
        StackEntry::Undefined => "undefined",
        StackEntry::Mfa(_) => "mfa",
    }
}

/// Extract the timestamp from a recognized `fprof` metadata `trace_ts`
/// event that carries no per-frame stack change (`lib/tools/src/fprof.erl:2491-2542`).
fn recognized_metadata_timestamp(term: &erly_etf::Term) -> Option<Timestamp> {
    let erly_etf::Term::Tuple(els) = term else {
        return None;
    };
    if !matches!(els.first(), Some(erly_etf::Term::Atom(a)) if a.as_str() == "trace_ts") {
        return None;
    }
    if !matches!(els.get(1), Some(erly_etf::Term::Pid(_))) {
        return None;
    }
    let Some(erly_etf::Term::Atom(tag)) = els.get(2) else {
        return None;
    };
    let expected_len = match tag.as_str() {
        "link" | "unlink" | "getting_linked" | "getting_unlinked" | "register" | "unregister"
        | "receive" => 5,
        "send" | "send_to_non_existing_process" => 6,
        _ => return None,
    };
    if els.len() != expected_len {
        return None;
    }
    crate::fprof::parse::parse_timestamp(els.last()?, 0).ok()
}

impl AnalysisState {
    /// Record the global last-seen timestamp. Called for every timed event
    /// so `into_analysis` can close every open stack at the same trace-end
    /// timestamp, matching fprof's single `last_ts`.
    fn record_ts(&mut self, ts: &Timestamp) {
        // Trace messages are time-ordered, so the last one seen carries the
        // global trace-end timestamp (mirrors fprof's single global last_ts).
        // Only a NowStyle clock can close a NowStyle interval
        // (`timed_delta_us` pairs NowStyle timestamps only), so a trailing
        // event under another timestamp flag must not overwrite the valid
        // trace-end clock and collapse every open interval's OWN charge
        // to 0.
        if matches!(ts, Timestamp::NowStyle { .. }) {
            self.global_last_ts = Some(ts.clone());
        }
    }

    /// Temporarily own a process's map key and stack so event handlers can
    /// mutate the stack while also updating the other analysis tables. An
    /// existing key and every nested Vec allocation move out intact; a pid is
    /// cloned only when this is its first stack event.
    fn take_stack(&mut self, pid: &Pid) -> StackSlot {
        match self.stacks.remove_entry(pid) {
            Some((key, stack)) => StackSlot {
                key,
                stack,
                was_present: true,
            },
            None => StackSlot {
                key: pid.clone(),
                stack: Vec::new(),
                was_present: false,
            },
        }
    }

    fn put_stack(&mut self, slot: StackSlot) {
        self.stacks.insert(slot.key, slot.stack);
    }

    fn handle(&mut self, ev: &FprofEvent) -> Result<(), FprofAnalysisError> {
        match ev {
            FprofEvent::Call {
                pid,
                callee,
                caller,
                timestamp,
            } => {
                self.record_ts(timestamp);
                self.trace_call(pid, callee, caller.as_ref(), timestamp)?;
            }
            FprofEvent::ReturnTo {
                pid,
                target,
                timestamp,
            } => {
                self.record_ts(timestamp);
                self.trace_return_to(pid, target.as_ref(), timestamp)?;
            }
            FprofEvent::Out {
                pid,
                timestamp,
                mfa,
            } => {
                self.record_ts(timestamp);
                self.trace_out(pid, mfa.as_ref(), timestamp);
            }
            FprofEvent::In {
                pid,
                timestamp,
                mfa,
            } => {
                self.record_ts(timestamp);
                self.trace_in(pid, mfa.as_ref(), timestamp)?;
            }
            FprofEvent::GcStart { pid, timestamp, .. } => {
                self.record_ts(timestamp);
                self.trace_gc_start(pid, timestamp);
            }
            FprofEvent::GcEnd { pid, timestamp, .. } => {
                self.record_ts(timestamp);
                self.trace_gc_end(pid, timestamp)?;
            }
            FprofEvent::ExceptionFrom {
                pid,
                mfa,
                timestamp,
                ..
            } => {
                self.record_ts(timestamp);
                // `exception_from` has no handler in OTP's fprof.erl (the
                // catch-all at line 2547 throws {incorrect_trace_data} for any
                // unrecognised tag, including exception_from).  fprof's own
                // tracer never generates this tag because neither `normal` nor
                // `verbose` profile mode sets the `exception_trace` match-spec
                // action (fprof.erl:2140-2148).
                //
                // When such an event appears in a non-fprof trace file we apply
                // a heuristic: treat it as "return to whatever was below mfa on
                // the stack", mirroring how a ReturnTo would unwind the raising
                // function.  This is reasonable for the non-fprof-trace use-case
                // because an exception unwinds the stack the same way a tail
                // return does -- control leaves mfa and resumes in its caller.
                self.trace_exception(pid, mfa, timestamp)?;
            }
            FprofEvent::Exit { pid, timestamp, .. } => {
                self.record_ts(timestamp);
                self.trace_exit(pid, timestamp);
            }
            FprofEvent::Spawned {
                pid,
                init,
                timestamp,
                ..
            } => {
                // OTP's `trace_handler/4` returns `TS` for both `spawn` and
                // `spawned` notifications (fprof.erl:2395-2407), advancing the
                // global last timestamp even when a second notification for an
                // already-seeded child pid does not alter its stack.
                self.record_ts(timestamp);
                // OTP trace_spawn (fprof.erl:2864-2879): the first spawn
                // notification seeds the child's initial MFA stack
                // `[[{init, TS}]]` and pushes a counted suspend level on
                // top (trace_call_push), so the child's first
                // scheduling-in unwinds from suspension and charges the
                // initial elapsed interval. The proc record it inserts
                // carries init_cnt = 2 (fprof.erl:1427), consumed by the
                // spawned-first-call arm in trace_call. A second
                // spawn/spawned notification for a pid that already has a
                // stack is ignored ("we do not know the order so we just
                // ignore the second event that comes").
                if !self.stacks.contains_key(pid) {
                    self.proc_init_cnt.insert(pid.clone(), 2);
                    let init_mfa = init_mfa_of(init);
                    let mut stack = vec![vec![(StackEntry::Mfa(init_mfa), timestamp.clone())]];
                    self.call_push(StackEntry::Suspend, timestamp, &mut stack);
                    self.stacks.insert(pid.clone(), stack);
                }
            }
            FprofEvent::Unknown { term } => {
                // OTP `fprof:trace_handler/4` (fprof.erl:2491-2542) returns `TS`
                // on recognized process metadata events (`link`, `unlink`,
                // `getting_linked`, `getting_unlinked`, `register`,
                // `unregister`, `send`, `send_to_non_existing_process`,
                // `receive`) without modifying stacks, so end-of-trace closes
                // open stacks at their timestamp.
                if let Some(ts) = recognized_metadata_timestamp(term) {
                    self.record_ts(&ts);
                }
            }
            // Drop: no timing contribution.
            FprofEvent::Drop { .. } => {}
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Stack helpers
    // ------------------------------------------------------------------

    fn clock_own(&mut self, ts_now: &Timestamp, stack: &[Level]) {
        // OWN time: charged to the function at the stack front.
        // Mirrors trace_clock + trace_clock_1 in fprof.erl:3015-3044.
        // For our totals-only aggregation we key by StackEntry only (no Pid, no Caller).

        let Some(first_level) = stack.first() else {
            return;
        };
        let Some((entry, ts0)) = first_level.front_entry() else {
            return;
        };

        // [[{suspend,_},{suspend,_}|_]|_] -- nested suspends: no clock update
        // (fprof.erl:3016-3019).
        if entry.is_suspend() {
            if let Some(second_level) = stack.get(1)
                && second_level
                    .front_entry()
                    .map(|(e, _)| e.is_suspend())
                    .unwrap_or(false)
            {
                return;
            }
            // Single suspend: OWN = 0 (fprof.erl:3036-3037).
            // Ensure the entry exists but add nothing.
            self.clocks.entry(entry.clone()).or_default();
            return;
        }

        // For all other cases (normal function or gc), charge the elapsed delta
        // as OWN to the front entry. The gc-OWN=ACC finalization happens in
        // `into_analysis` by overwriting own with acc for GarbageCollect.
        let delta = timed_delta_us(ts0, ts_now);
        let clocks = self.clocks.entry(entry.clone()).or_default();
        clocks.own = clocks.own.saturating_add(delta);
    }

    // ------------------------------------------------------------------
    // trace_call: mirrors trace_call in fprof.erl:2596-2698
    // ------------------------------------------------------------------

    fn trace_call(
        &mut self,
        pid: &Pid,
        callee: &Mfa,
        caller: Option<&Mfa>,
        ts: &Timestamp,
    ) -> Result<(), FprofAnalysisError> {
        let cp = caller.cloned().map(StackEntry::Mfa);
        let new_entry = StackEntry::Mfa(callee.clone());

        // Own the current stack while updating clocks and init state. This
        // avoids cloning every nested level merely to satisfy disjoint field
        // borrows.
        let StackSlot {
            key: stack_key,
            stack: stack_snapshot,
            ..
        } = self.take_stack(pid);

        // OTP throws {inconsistent_trace_data} when a Call arrives while the
        // pid's stack top is `suspend` or `garbage_collect`
        // (fprof.erl:2628-2633).
        if let Some(top_level) = stack_snapshot.first()
            && let Some((top_entry, _)) = top_level.first()
        {
            if top_entry.is_suspend() {
                return Err(FprofAnalysisError::InconsistentTrace {
                    pid: pid.clone(),
                    context: "trace_call: stack top is suspend",
                    stack_top: "suspend".to_string(),
                });
            }
            if top_entry.is_gc() {
                return Err(FprofAnalysisError::InconsistentTrace {
                    pid: pid.clone(),
                    context: "trace_call: stack top is garbage_collect",
                    stack_top: "garbage_collect".to_string(),
                });
            }
        }

        // Decrement init_cnt for this pid on every call (mirrors init_log,
        // fprof.erl:3004-3005 for Func).  The init_cnt=2 arm below consumes
        // the first decrement; subsequent calls decrement toward 0.
        //
        // Note: the `[_ | _]` multi-level catch-all with CP defined calls
        // init_log TWICE (once for CP at fprof.erl:2689, once for Func at
        // fprof.erl:2691); the second decrement happens inline inside that arm.
        if let Some(n) = self.proc_init_cnt.get_mut(pid)
            && *n > 0
        {
            *n -= 1;
        }
        let init_cnt = self.proc_init_cnt.get(pid).copied().unwrap_or(0);

        let updated_stack = match &stack_snapshot[..] {
            // Empty stack: push CP as bottom, then push callee.
            [] => {
                let mut old_stack: Stack = match &cp {
                    None => vec![],
                    Some(cp_entry) => vec![vec![(cp_entry.clone(), ts.clone())]],
                };
                self.call_push(new_entry, ts, &mut old_stack);
                old_stack
            }

            // [[{Func, FirstInTS}]] when init_cnt == 2 (after decrement == 1):
            // first call on a spawned process (fprof.erl:2617-2627).
            //
            // OTP uses the timestamp stored in the stack entry (FirstInTS,
            // set by trace_in after the spawn) rather than the call event's
            // own timestamp TS.  This ensures the scheduling interval between
            // the first `in` event and the first `call` event is attributed
            // to the spawned function rather than silently dropped.
            //
            // OldStack is empty when CP == undefined, [[{CP, FirstInTS}]] otherwise.
            // fprof.erl:1427, 2596-2602, 2617-2627, 2864-2874, 3004-3005.
            [only_level]
                if init_cnt == 1 && only_level.len() == 1 && only_level[0].0 == new_entry =>
            {
                let first_in_ts = &only_level[0].1;
                let mut old_stack: Stack = match &cp {
                    None => vec![],
                    Some(cp_entry) => vec![vec![(cp_entry.clone(), first_in_ts.clone())]],
                };
                self.call_push(new_entry, first_in_ts, &mut old_stack);
                old_stack
            }

            // [[{CP,_}|_], [{CP,_}|_] | _] -- CP already at top AND second level:
            // collapse (tail-recursive shove).
            [first_level, second_level, ..]
                if cp
                    .as_ref()
                    .map(|c| {
                        first_level
                            .front_entry()
                            .map(|(e, _)| e == c)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
                    && cp
                        .as_ref()
                        .map(|c| {
                            second_level
                                .front_entry()
                                .map(|(e, _)| e == c)
                                .unwrap_or(false)
                        })
                        .unwrap_or(false) =>
            {
                let mut s = stack_snapshot;
                self.call_shove(new_entry, ts, &mut s);
                s
            }

            // [[{CP,_}|_] | _] -- CP at top of stack: normal push.
            [first_level, ..]
                if cp
                    .as_ref()
                    .map(|c| {
                        first_level
                            .front_entry()
                            .map(|(e, _)| e == c)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false) =>
            {
                let mut s = stack_snapshot;
                self.call_push(new_entry, ts, &mut s);
                s
            }

            // [_, [{CP,_}|_] | _] -- CP at second level: tail-recursive call.
            [_, second_level, ..]
                if cp
                    .as_ref()
                    .map(|c| {
                        second_level
                            .front_entry()
                            .map(|(e, _)| e == c)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false) =>
            {
                let mut s = stack_snapshot;
                self.call_shove(new_entry, ts, &mut s);
                s
            }

            // [[{Func0,_}|_], [{Func0,_}|_], [{CP,_}|_] | _]
            // Artificial case that only should happen when stack recursive
            // short cycle collapsing has been done, otherwise CP should
            // not occur so far from the stack front.
            //
            // It is a tail recursive call but fix the stack first.
            // fprof.erl:2654-2664.
            [first_level, second_level, third_level, ..]
                if {
                    let func0_opt = first_level.front_entry().map(|(e, _)| e);
                    let level1_front_opt = second_level.front_entry().map(|(e, _)| e);
                    let level2_front_opt = third_level.front_entry().map(|(e, _)| e);
                    func0_opt.is_some()
                        && func0_opt == level1_front_opt
                        && cp.as_ref() == level2_front_opt
                } =>
            {
                // trace_return_to_int(Pid, Func0, TS, Stack):
                // charges OWN for the stack top, then unwinds to Func0.
                let func0_entry = first_level
                    .front_entry()
                    .map(|(e, _)| e.clone())
                    .expect("front_entry checked in guard");
                let s = stack_snapshot;
                self.clock_own(ts, &s);
                let mut unwound = self.unwind_to(ts, s, Some(&func0_entry));
                self.call_shove(new_entry, ts, &mut unwound);
                unwound
            }

            // Any other case: mirrors fprof.erl:2665-2696.
            _ => {
                let mut s = stack_snapshot;

                // fprof.erl:2665-2675 -- `[[{_, TS0} | _] = Level0]`:
                // Stack has exactly one level, CP is not at the front (and not
                // undefined).  fprof treats this as a tail-recursive call and
                // inserts CP as a new second level with TS0 (the front
                // timestamp of the existing level) before shoving the callee.
                //
                // fprof.erl:2676-2696 -- catch-all `[_ | _]`:
                // Multi-level stack, CP not found at top or second level.
                // fprof shoves CP onto the current level first (to "introduce
                // CP so it at least gets charged for something"), then pushes
                // Func as a new stack top.
                if s.len() == 1 {
                    // Single-level case (fprof.erl:2665-2675).
                    if let Some(cp_entry) = &cp {
                        let ts0 = s[0]
                            .first()
                            .map(|(_, t)| t.clone())
                            .unwrap_or_else(|| ts.clone());
                        s.push(vec![(cp_entry.clone(), ts0)]);
                    }
                    self.call_shove(new_entry, ts, &mut s);
                    s
                } else {
                    // Multi-level case (fprof.erl:2676-2696). OTP's
                    // residual arm does not search the stack at all: a
                    // defined CP is introduced into the current level
                    // (trace_call_shove, charging CNT for the caller) and
                    // the callee is ALWAYS pushed as a new top level; an
                    // undefined CP means the whole call stack is invalid
                    // and is wasted before the callee push.
                    if let Some(cp_entry) = &cp {
                        // OTP calls init_log(Table, Proc, CP) at
                        // fprof.erl:2689 BEFORE init_log(Table, Func) at
                        // 2691 -- the only arm that decrements twice.
                        if let Some(n) = self.proc_init_cnt.get_mut(pid)
                            && *n > 0
                        {
                            *n -= 1;
                        }
                        self.call_shove(cp_entry.clone(), ts, &mut s);
                        self.call_push(new_entry, ts, &mut s);
                        s
                    } else {
                        // CP undefined in this weird multi-level state
                        // (fprof.erl:2680-2685 -- "Assume that CP is unknown
                        // because it is the stack bottom for the process,
                        // and that the whole call stack is invalid. Waste
                        // it.").  OTP runs
                        //   OldStack = trace_return_to_int(... undefined, TS, Stack)
                        // which (a) OWN-charges the current top, (b) walks
                        // rear-to-front through every frame charging ACC
                        // once each via the Charged set, and (c) returns
                        // the empty stack `[]` (the {[], []} base case in
                        // trace_return_to_1 at fprof.erl:2815-2816 -- target
                        // `undefined` does NOT prepend an `[[{undefined,TS}]
                        // | Stack]` marker; that branch fires at
                        // fprof.erl:2796-2797 only for a non-undefined
                        // target that was not located).  Func is then
                        // pushed on the empty stack.
                        //
                        // The pre-fix path called `call_push` directly,
                        // skipping both the rear-to-front ACC sweep and the
                        // stack discard.  Every frame on the original stack
                        // lost its ACC credit at this event; they were also
                        // left in place, so their ACC was later misattributed
                        // when the next ReturnTo / Exit unwound them at a
                        // later timestamp.  The drift per frame equals the
                        // delta between the catch-all event and the next
                        // event that would have unwound the frame.
                        self.clock_own(ts, &s);
                        let mut old_stack = self.unwind_to(ts, s, None);
                        self.call_push(new_entry, ts, &mut old_stack);
                        old_stack
                    }
                }
            }
        };
        self.stacks.insert(stack_key, updated_stack);
        Ok(())
    }

    /// Normal stack push (trace_call_push in fprof.erl:2701-2710).
    fn call_push(&mut self, entry: StackEntry, ts: &Timestamp, stack: &mut Stack) {
        // Clock OWN for the current stack top before pushing.
        if !stack.is_empty() {
            self.clock_own(ts, stack);
        }
        // Push new level.
        stack.insert(0, vec![(entry.clone(), ts.clone())]);
        // CNT += 1 for the new function.
        self.clocks.entry(entry).or_default().cnt += 1;
    }

    /// Tail-recursive shove (trace_call_shove in fprof.erl:2713-2724).
    ///
    /// Prepends `{entry, ts}` to the current level (keeping the old front
    /// as a sibling) and runs `call_collapse` to bound level growth.
    /// Mirrors the exact OTP idiom:
    ///   `[[_ | NewLevel0] | NewStack1] = [collapse([{Func,TS}|Level0])|Stack1]`
    ///   `NewStack = [[{Func,TS} | NewLevel0] | NewStack1]`
    fn call_shove(&mut self, entry: StackEntry, ts: &Timestamp, stack: &mut Stack) {
        // Clock OWN for current stack state.
        self.clock_own(ts, stack);

        if stack.is_empty() {
            // No current level: create one.
            stack.push(vec![(entry.clone(), ts.clone())]);
        } else {
            // Prepend new entry to the current level, then collapse.
            let level0 = stack[0].clone();
            let mut extended: Level = vec![(entry.clone(), ts.clone())];
            extended.extend(level0);
            let collapsed = Self::call_collapse(extended);
            // OTP: `[[_ | NewLevel0] | ...]` then `[[{Func,TS} | NewLevel0] | ...]`.
            // collapsed[0] == (entry, ts) (the new front, which we just prepended).
            // NewLevel0 = collapsed[1..].
            let new_level0: Level = collapsed.into_iter().skip(1).collect();
            stack[0] = {
                let mut l = vec![(entry.clone(), ts.clone())];
                l.extend(new_level0);
                l
            };
        }
        // CNT += 1.
        self.clocks.entry(entry).or_default().cnt += 1;
    }

    /// Collapse a tail-recursive level to prevent unbounded growth.
    ///
    /// Mirrors `trace_call_collapse` in fprof.erl:2726-2774.
    /// Detects cycles in the sequence of function names; when a cycle is
    /// found, the level is shortened to remove the redundant prefix.
    fn call_collapse(level: Level) -> Level {
        if level.len() <= 2 {
            return level;
        }
        Self::call_collapse_1(level)
    }

    fn call_collapse_1(level: Level) -> Level {
        // Look for another occurrence of the front function further in the level.
        if level.is_empty() {
            return level;
        }
        let front = &level[0].0;
        for n in 1..level.len() {
            if &level[n].0 == front {
                // Found a potential cycle at distance `n`.
                if Self::call_collapse_2(&level, n, n) {
                    // Cycle confirmed: return level[n..].
                    return level[n..].to_vec();
                } else {
                    // Not a cycle at this position; try further.
                    // (mirrors trace_call_collapse_1's tail recursion)
                    return Self::call_collapse_1_from(level, n + 1);
                }
            }
        }
        level
    }

    /// Continue scanning from position `start`, looking for a cycle starting
    /// at the front entry.
    fn call_collapse_1_from(level: Level, start: usize) -> Level {
        if start >= level.len() {
            return level;
        }
        let front = &level[0].0;
        for n in start..level.len() {
            if &level[n].0 == front && Self::call_collapse_2(&level, n, n) {
                return level[n..].to_vec();
            }
        }
        level
    }

    /// Verify that the N-entry prefix of `level` repeats starting at `offset`.
    ///
    /// Mirrors `trace_call_collapse_2` in fprof.erl:2759-2774.
    ///
    /// OTP's `trace_call_collapse_2` checks CONSECUTIVE PAIRS of entries
    /// (Func1, Func2) in `Stack[0..]` vs `S[0..]` where S = `Stack[offset..]`.
    /// If the PAIR `(Stack[i], Stack[i+1])` matches `(S[i], S[i+1])` for each
    /// step, then the cycle is confirmed. This is stricter than a simple
    /// element-wise prefix comparison: the second element of each pair must
    /// also match, catching cases like `[ip2, ip2, ip1]` where the pair
    /// at Stack pos 0 is `(ip2, ip2)` but at S pos 0 is `(ip2, ip1)`.
    fn call_collapse_2(level: &Level, offset: usize, remaining: usize) -> bool {
        if remaining == 0 {
            return true;
        }
        // Need at least (offset + remaining) entries in level.
        if offset + remaining > level.len() {
            return false;
        }
        // For each step i in 0..remaining, check:
        //   level[i].Func == level[offset + i].Func  (Func1 match)
        //   level[i+1].Func == level[offset + i + 1].Func  (Func2 match)
        // mirroring the pattern:
        //   [{Func1,_} | [{Func2,_}|_]=Stack2], [{Func1,_}|[{Func2,_}|_]=S2], N
        // i.e. both Func1 AND Func2 must appear at the same position in Stack and S.
        for i in 0..remaining {
            // Func1 check: level[i] vs level[offset + i]
            if level[i].0 != level[offset + i].0 {
                return false;
            }
            // Func2 check: level[i+1] vs level[offset + i + 1]
            // (OTP checks the NEXT element too before advancing)
            let j = i + 1;
            let oj = offset + i + 1;
            if j >= level.len() || oj >= level.len() {
                // Pattern has [_|_] next but we're at end: signals false per
                // trace_call_collapse_2's `[{Func1,_}|_],[{Func1,_}|_],_N -> false`.
                // This happens when level[j] or level[oj] doesn't exist, meaning
                // the "has-next" pattern fails -- OTP returns false here.
                return false;
            }
            if level[j].0 != level[oj].0 {
                // Func2 mismatch: not a cycle at this offset.
                return false;
            }
        }
        true
    }

    // ------------------------------------------------------------------
    // trace_return_to: mirrors trace_return_to in fprof.erl:2772-2801
    // ------------------------------------------------------------------

    fn trace_return_to(
        &mut self,
        pid: &Pid,
        target: Option<&Mfa>,
        ts: &Timestamp,
    ) -> Result<(), FprofAnalysisError> {
        let target_entry = target.cloned().map(StackEntry::Mfa);
        let mut slot = self.take_stack(pid);

        if slot.stack.is_empty() {
            // Nothing to do.
            if let Some(t) = target_entry {
                slot.stack = vec![vec![(t, ts.clone())]];
                self.put_stack(slot);
            } else if slot.was_present {
                self.put_stack(slot);
            }
            return Ok(());
        }

        // OTP throws {inconsistent_trace_data} when a ReturnTo arrives while
        // the pid's stack top is `suspend` or `garbage_collect`
        // (fprof.erl:2777-2781).
        if let Some(top_level) = slot.stack.first()
            && let Some((top_entry, _)) = top_level.first()
        {
            if top_entry.is_suspend() {
                return Err(FprofAnalysisError::InconsistentTrace {
                    pid: pid.clone(),
                    context: "trace_return_to: stack top is suspend",
                    stack_top: "suspend".to_string(),
                });
            }
            if top_entry.is_gc() {
                return Err(FprofAnalysisError::InconsistentTrace {
                    pid: pid.clone(),
                    context: "trace_return_to: stack top is garbage_collect",
                    stack_top: "garbage_collect".to_string(),
                });
            }
        }

        // Clock OWN for the current top (what we just returned FROM).
        self.clock_own(ts, &slot.stack);

        // Unwind the stack, charging ACC to each function we pass through,
        // until we find the target. Each function gets ACC at most once.
        slot.stack = self.unwind_to(ts, slot.stack, target_entry.as_ref());
        self.put_stack(slot);
        Ok(())
    }

    /// Unwind stack until `target` is found, charging ACC to each unwound
    /// function (each charged at most once). Returns the updated stack.
    ///
    /// Mirrors trace_return_to_int / trace_return_to_1 / trace_return_to_2
    /// in fprof.erl:2790-2860.
    ///
    /// Critical ordering (from OTP source): each level's entries are processed
    /// from REAR to FRONT by `trace_return_to_2`.
    /// For a multi-entry level `[(F, T_last), (F, T_start)]`, `(F, T_start)`
    /// is encountered and charged first; when the front `(F, T_last)` is then
    /// checked, F is already in the Charged set and skipped. The "highest
    /// duration wins" (outermost instance) rule is the result.
    ///
    /// **Only functions on the path to the target get ACC charged.** A missing
    /// target must not mutate clocks or the original stack before the target is
    /// prepended. This matches OTP's `{undefined, _}` short-circuit.
    fn unwind_to(
        &mut self,
        ts: &Timestamp,
        mut stack: Stack,
        target: Option<&StackEntry>,
    ) -> Stack {
        // Locate first without touching clocks or the owned stack. This makes
        // target-not-found rollback free: the original allocation is intact.
        let target_position = target.and_then(|target| {
            stack.iter().enumerate().find_map(|(level_index, level)| {
                level
                    .iter()
                    .position(|(entry, _)| entry == target)
                    .map(|entry_index| (level_index, entry_index))
            })
        });

        if let Some(target) = target
            && target_position.is_none()
        {
            stack.insert(0, vec![(target.clone(), ts.clone())]);
            return stack;
        }

        // OTP seeds Charged with every function deeper than the target, then
        // walks the removed prefix rear-to-front. Borrowed entries make
        // membership expected O(1) without cloning keys into the set.
        let mut charged = HashSet::new();
        if let Some((target_level, target_entry)) = target_position {
            for (entry, _) in &stack[target_level][target_entry + 1..] {
                charged.insert(entry);
            }
            for level in &stack[target_level + 1..] {
                for (entry, _) in level {
                    charged.insert(entry);
                }
            }

            let (entry, started_at) = &stack[target_level][target_entry];
            if charged.insert(entry) {
                let delta = timed_delta_us(started_at, ts);
                let clocks = self.clocks.entry(entry.clone()).or_default();
                clocks.acc = clocks.acc.saturating_add(delta);
            }

            for level_index in (0..=target_level).rev() {
                let end = if level_index == target_level {
                    target_entry
                } else {
                    stack[level_index].len()
                };
                for (entry, started_at) in stack[level_index][..end].iter().rev() {
                    if charged.insert(entry) {
                        let delta = timed_delta_us(started_at, ts);
                        let clocks = self.clocks.entry(entry.clone()).or_default();
                        clocks.acc = clocks.acc.saturating_add(delta);
                    }
                }
            }
        } else {
            // `undefined` is found only after the stack is exhausted.
            for level in stack.iter().rev() {
                for (entry, started_at) in level.iter().rev() {
                    if charged.insert(entry) {
                        let delta = timed_delta_us(started_at, ts);
                        let clocks = self.clocks.entry(entry.clone()).or_default();
                        clocks.acc = clocks.acc.saturating_add(delta);
                    }
                }
            }
            return Vec::new();
        }
        drop(charged);

        let (target_level, target_entry) =
            target_position.expect("target position exists after missing-target return");
        stack.drain(..target_level);
        stack[0].drain(..target_entry);
        stack[0][0].1 = ts.clone();
        stack
    }

    // ------------------------------------------------------------------
    // trace_out / trace_in
    // ------------------------------------------------------------------

    fn trace_out(&mut self, pid: &Pid, mfa: Option<&Mfa>, ts: &Timestamp) {
        // Mirrors `trace_out(Table, Pid, Func, TS)` in fprof.erl:2900-2916,
        // which has three cases keyed on the current stack.
        let mut slot = self.take_stack(pid);

        if slot.stack.is_empty() {
            // Empty stack (fprof.erl:2903-2910): a process already running when
            // tracing started, whose first event is `Out`. OTP seeds the stack
            // with the scheduled-out function `[[{Func,TS}]]` (when known) BELOW
            // the suspend marker, so the running function is tracked and the
            // subsequent `In` can return to it. When `Func` is undefined the
            // seed is `[]`. Previously this `mfa` was discarded, so a process
            // first seen as `Out` lost its running function entirely.
            slot.stack = match mfa {
                Some(m) => vec![vec![(StackEntry::Mfa(m.clone()), ts.clone())]],
                None => Vec::new(),
            };
            self.call_push(StackEntry::Suspend, ts, &mut slot.stack);
            self.put_stack(slot);
            return;
        }

        // Suspend-on-suspend (fprof.erl:2911-2913): the top level is already a
        // suspend marker. OTP prepends a fresh suspend level WITHOUT a stats
        // update (no `trace_call_push`), leaving the existing stack intact.
        let top_is_suspend = slot.stack[0]
            .first()
            .map(|(e, _)| e.is_suspend())
            .unwrap_or(false);
        if top_is_suspend {
            slot.stack
                .insert(0, vec![(StackEntry::Suspend, ts.clone())]);
            self.put_stack(slot);
            return;
        }

        // Otherwise (fprof.erl:2914-2915): push suspend onto the live stack.
        self.call_push(StackEntry::Suspend, ts, &mut slot.stack);
        self.put_stack(slot);
    }

    fn trace_in(
        &mut self,
        pid: &Pid,
        mfa: Option<&Mfa>,
        ts: &Timestamp,
    ) -> Result<(), FprofAnalysisError> {
        // Return from `suspend`. The function to return to is whatever
        // was below suspend on the stack.
        //
        // Special case (fprof.erl:2923-2929): if the stack is undefined or
        // empty, this is the first scheduling of a process that was already
        // running at trace-start time.  OTP initialises the stack to
        // `[[{Func, TS}]]` using the function from the `in` event.  Without
        // this step the subsequent `Call` event creates a CP-anchored entry
        // with the wrong (later) timestamp, losing the elapsed time between
        // the `In` and the first `Call`.
        let mut slot = self.take_stack(pid);
        if slot.stack.is_empty() {
            // OTP seeds the stack with the `in` payload function even when
            // it cannot identify one: fprof.erl trace_handler maps a zero
            // payload to `undefined` and trace_in seeds `[{undefined, TS}]`
            // (fprof.erl:2920-2929). Without a seed the scheduling-in
            // timestamp is lost and a later call takes the different
            // empty-stack branch, charging the interval to nothing.
            let entry = match mfa {
                Some(m) => StackEntry::Mfa(m.clone()),
                None => StackEntry::Undefined,
            };
            slot.stack = vec![vec![(entry, ts.clone())]];
            self.put_stack(slot);
            return Ok(());
        }

        // Check if top is suspend.
        let top_is_suspend = slot.stack[0]
            .first()
            .map(|(e, _)| e.is_suspend())
            .unwrap_or(false);

        // OTP throws {inconsistent_trace_data} for any stack state that is not
        // `undefined`, `[]`, or one of the recognised suspend patterns
        // (fprof.erl:2940-2942).  A non-empty stack whose top is not `suspend`
        // means an `In` event arrived without a prior matching `Out`.
        if !top_is_suspend {
            let top_name = slot.stack[0]
                .first()
                .map(|(e, _)| stack_entry_name(e))
                .unwrap_or("empty");
            return Err(FprofAnalysisError::InconsistentTrace {
                pid: pid.clone(),
                context: "trace_in: stack top is not suspend",
                stack_top: top_name.to_string(),
            });
        }

        // Double-suspend special case (fprof.erl:2932-2934):
        //   [[{suspend,_}] | [[{suspend,_}] | _]=NewStack] -> put(Pid, NewStack)
        //
        // When the stack is [[Suspend] | [[Suspend] | Rest]], OTP pops ONLY the
        // outer suspend level and retains [[Suspend] | Rest] -- it does NOT call
        // trace_return_to_int, so no ACC/OWN is charged.  The inner suspend
        // remains on the stack.
        //
        // The `[_ | _]=NewStack` binding means the second element is itself a
        // non-empty list, i.e. there is at least one more level after the outer
        // suspend, AND that second level's front entry is also a suspend.
        let second_is_suspend = slot
            .stack
            .get(1)
            .and_then(|level| level.first())
            .map(|(e, _)| e.is_suspend())
            .unwrap_or(false);

        if second_is_suspend {
            // Only pop the outer suspend; keep the inner suspend + the rest.
            slot.stack.remove(0);
            self.put_stack(slot);
            return Ok(());
        }

        // Single-suspend (common case): OWN for suspend = 0 (fprof.erl:3036-
        // 3037); pop and return to the function below.
        //
        // OTP calls trace_return_to_int (the internal variant, without the
        // suspend/gc guard) from trace_in (fprof.erl:2937-2939).  We replicate
        // that by calling clock_own + unwind_to directly, bypassing the guard
        // in our public trace_return_to which would incorrectly reject a
        // suspend-topped stack.
        let below_entry: Option<StackEntry> = if slot.stack.len() > 1 {
            slot.stack[1].first().map(|(e, _)| e.clone())
        } else {
            None
        };
        self.clock_own(ts, &slot.stack);
        slot.stack = self.unwind_to(ts, slot.stack, below_entry.as_ref());
        self.put_stack(slot);
        Ok(())
    }

    // ------------------------------------------------------------------
    // trace_gc_start / trace_gc_end
    // ------------------------------------------------------------------

    fn trace_gc_start(&mut self, pid: &Pid, ts: &Timestamp) {
        let mut slot = self.take_stack(pid);
        self.call_push(StackEntry::GarbageCollect, ts, &mut slot.stack);
        self.put_stack(slot);
    }

    fn trace_gc_end(&mut self, pid: &Pid, ts: &Timestamp) -> Result<(), FprofAnalysisError> {
        // Return from garbage_collect back to whatever was below.
        //
        // OTP's trace_gc_end (fprof.erl:2954-2969) has explicit clauses for:
        //   undefined  -> put(Pid, [])
        //   []         -> ok
        //   [[{garbage_collect,_}]]          -> trace_return_to_int(undefined)
        //   [[{garbage_collect,_}],[{F,_}|_]|_] -> trace_return_to_int(F)
        //   _          -> throw({inconsistent_trace_data,...})
        let mut slot = self.take_stack(pid);
        if slot.stack.is_empty() {
            // OTP's `undefined` clause runs `put(Pid, [])` -- it installs an
            // empty stack so the pid appears in the process dictionary.
            // Mirror it so `self.stacks` carries the pid even on an unseen
            // gc_end. Observationally identical (into_analysis filters
            // empty stacks out), but the pid-set parity matters for
            // OTP-fidelity (AGENTS.md "Model OTP faithfully; no hand-waved
            // shortcuts"). Re-inserting an existing empty slot is equivalent
            // to OTP's `[]` no-op.
            self.put_stack(slot);
            return Ok(());
        }

        let top_is_gc = slot.stack[0]
            .first()
            .map(|(e, _)| e.is_gc())
            .unwrap_or(false);

        // OTP throws {inconsistent_trace_data} for any stack state that is
        // non-empty and does not have garbage_collect at the top
        // (fprof.erl:2966-2968).
        if !top_is_gc {
            let top_name = slot.stack[0]
                .first()
                .map(|(e, _)| stack_entry_name(e))
                .unwrap_or("empty");
            return Err(FprofAnalysisError::InconsistentTrace {
                pid: pid.clone(),
                context: "trace_gc_end: stack top is not garbage_collect",
                stack_top: top_name.to_string(),
            });
        }

        let below_entry = if slot.stack.len() > 1 {
            slot.stack[1].first().map(|(e, _)| e.clone())
        } else {
            None
        };

        // OTP calls trace_return_to_int (the internal variant, without the
        // suspend/gc guard) from trace_gc_end. We replicate that by calling
        // clock_own + unwind_to directly, bypassing the guard in our public
        // trace_return_to. For gc, OWN == ACC; we handle that during
        // finalization in into_analysis.
        self.clock_own(ts, &slot.stack);
        slot.stack = self.unwind_to(ts, slot.stack, below_entry.as_ref());
        self.put_stack(slot);
        Ok(())
    }

    // ------------------------------------------------------------------
    // trace_exception / trace_exit
    // ------------------------------------------------------------------

    fn trace_exception(
        &mut self,
        pid: &Pid,
        mfa: &Mfa,
        ts: &Timestamp,
    ) -> Result<(), FprofAnalysisError> {
        // exception_from: equivalent to return_to the caller of `mfa`.
        // We simulate by popping `mfa` off the stack (return_to its caller).
        // The target is the function that called `mfa`, i.e. whatever is
        // below it on the stack.
        let Some(stack) = self.stacks.get(pid) else {
            return Ok(());
        };
        if stack.is_empty() {
            return Ok(());
        }

        // Find `mfa` in the stack and determine what's below it. When the
        // exception names a function that is not on the stack, leave the
        // stack untouched: unwinding "to nowhere" would clear an otherwise
        // active stack and charge every frame to the wrong interval. A
        // matched bottom frame (no lower function) still unwinds the whole
        // stack, mirroring "return to nowhere" for a frame that did run.
        let mfa_entry = StackEntry::Mfa(mfa.clone());
        let mut matched = false;
        let mut below: Option<Mfa> = None;
        'outer: for (level_idx, level) in stack.iter().enumerate() {
            for (entry, _) in level.iter() {
                if entry == &mfa_entry {
                    matched = true;
                    // Look for the function in the level below.
                    if let Some(next_level) = stack.get(level_idx + 1) {
                        below = next_level.first().and_then(|(e, _)| match e {
                            StackEntry::Mfa(m) => Some(m.clone()),
                            _ => None,
                        });
                    }
                    break 'outer;
                }
            }
        }
        if !matched {
            return Ok(());
        }

        // Return to whatever was below mfa (or to nowhere if mfa was the bottom).
        self.trace_return_to(pid, below.as_ref(), ts)
    }

    fn trace_exit(&mut self, pid: &Pid, ts: &Timestamp) {
        // The spawn-initialization counter is initialization-only state:
        // a missing entry and a zero entry behave identically in call
        // processing, so retire it with the process — unconditionally,
        // before the stack lookup, so an exit without a stack still
        // retires stale state and per-exit memory stays bounded by the
        // live population.
        self.proc_init_cnt.remove(pid);
        let Some((_key, stack)) = self.stacks.remove_entry(pid) else {
            return;
        };
        if stack.is_empty() {
            return;
        }
        // Unwind entire stack to undefined (fprof.erl:2884-2896).
        self.clock_own(ts, &stack);
        let new_stack = self.unwind_to(ts, stack, None);
        let _ = new_stack; // stack is discarded for this pid
    }

    // ------------------------------------------------------------------
    // Finalize
    // ------------------------------------------------------------------

    fn into_analysis(mut self) -> FprofAnalysis {
        // End-of-trace finalization: unwind any remaining open stacks.
        //
        // Mirrors `fprof:end_of_trace` (fprof.erl:2273-2284) which calls
        // `trace_exit(Table, Pid, LastTS)` for every open process stack.
        // Without this step, any function that was on the stack when the trace
        // ended (e.g. the top-level worker function, the foldl loop) would get
        // no ACC credit, producing zeros for outer functions even when the trace
        // clearly captured their entire execution.
        // fprof's end_of_trace uses a SINGLE global last timestamp (the ts of
        // the last trace message) for every open stack -- not each pid's own
        // last event. Using per-pid last-event ts leaves frames on a pid whose
        // last event preceded the global trace-end short by that tail gap.
        if let Some(end_ts) = self.global_last_ts.take() {
            let open_stacks = std::mem::take(&mut self.stacks);
            for (_pid, stack) in open_stacks {
                if stack.is_empty() {
                    continue;
                }
                self.clock_own(&end_ts, &stack);
                let discarded = self.unwind_to(&end_ts, stack, None);
                let _ = discarded;
            }
        }

        // Produce the FprofAnalysis by splitting real MFAs from pseudos.
        let mut out = FprofAnalysis::default();
        for (entry, clocks) in self.clocks {
            let timing = MfaTiming {
                cnt: clocks.cnt,
                acc: clocks.acc,
                own: clocks.own,
            };
            match entry {
                StackEntry::Mfa(mfa) => {
                    // Merge into existing (in case an MFA appeared on multiple
                    // pids and was accumulated separately -- they're already merged
                    // by StackEntry key, so this should just be an insert).
                    let e = out.mfa.entry(mfa).or_insert(MfaTiming {
                        cnt: 0,
                        acc: 0,
                        own: 0,
                    });
                    e.cnt += timing.cnt;
                    e.acc = e.acc.saturating_add(timing.acc);
                    e.own = e.own.saturating_add(timing.own);
                }
                StackEntry::Suspend => {
                    let e = out.pseudo.entry("suspend").or_insert(MfaTiming {
                        cnt: 0,
                        acc: 0,
                        own: 0,
                    });
                    e.cnt += timing.cnt;
                    e.acc = e.acc.saturating_add(timing.acc);
                    // suspend OWN = 0 (fprof.erl:3036-3037): already 0.
                    e.own += 0;
                }
                StackEntry::GarbageCollect => {
                    let e = out.pseudo.entry("garbage_collect").or_insert(MfaTiming {
                        cnt: 0,
                        acc: 0,
                        own: 0,
                    });
                    e.cnt += timing.cnt;
                    e.acc = e.acc.saturating_add(timing.acc);
                    // gc OWN = ACC (fprof.erl:302-304).
                    e.own = e.acc;
                }
                StackEntry::Undefined => {
                    // OTP's report carries the unknown running function as
                    // an `undefined` entry; publish its clocks the same way
                    // so reported time stays complete.
                    let e = out.pseudo.entry("undefined").or_insert(MfaTiming {
                        cnt: 0,
                        acc: 0,
                        own: 0,
                    });
                    e.cnt += timing.cnt;
                    e.acc = e.acc.saturating_add(timing.acc);
                    e.own = e.own.saturating_add(timing.own);
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Helper trait to access the front entry of a Level
// ---------------------------------------------------------------------------

trait LevelExt {
    fn front_entry(&self) -> Option<&(StackEntry, Timestamp)>;
}

impl LevelExt for Level {
    fn front_entry(&self) -> Option<&(StackEntry, Timestamp)> {
        self.first()
    }
}

#[cfg(test)]
mod tests {
    use erly_symbols::Atom;
    use proptest::prelude::*;

    use super::*;

    enum ReferenceResult {
        Found(Stack),
        NotFound,
    }

    fn timestamp(micro_seconds: u32) -> Timestamp {
        Timestamp::NowStyle {
            mega_seconds: 0,
            seconds: 0,
            micro_seconds,
        }
    }

    fn entry(kind: u8) -> StackEntry {
        match kind {
            0 => StackEntry::Suspend,
            1 => StackEntry::GarbageCollect,
            _ => StackEntry::Mfa(Mfa {
                module: Atom::known("generated"),
                function: format!("f{kind}")
                    .parse()
                    .expect("generated function atom is valid"),
                arity: 0,
            }),
        }
    }

    fn reference_unwind(
        ts: &Timestamp,
        stack: Stack,
        target: Option<&StackEntry>,
    ) -> (Stack, HashMap<StackEntry, i64>) {
        let original = stack.clone();
        let mut charged = Vec::new();
        let mut clocks = HashMap::new();
        let result = reference_rtt2(ts, stack, target, &mut charged, &mut clocks);
        let stack = match result {
            ReferenceResult::Found(stack) => stack,
            ReferenceResult::NotFound => match target {
                Some(target) => {
                    let mut stack = original;
                    stack.insert(0, vec![(target.clone(), ts.clone())]);
                    stack
                }
                None => original,
            },
        };
        (stack, clocks)
    }

    /// Direct transliteration of OTP's recursive trace_return_to_1/2.
    /// This intentionally retains Vec membership and reconstruction so
    /// generated tests compare the iterative implementation with a
    /// structurally independent reference.
    fn reference_rtt2(
        ts: &Timestamp,
        mut stack: Stack,
        target: Option<&StackEntry>,
        charged: &mut Vec<StackEntry>,
        clocks: &mut HashMap<StackEntry, i64>,
    ) -> ReferenceResult {
        while stack.first().is_some_and(Vec::is_empty) {
            stack.remove(0);
        }
        if stack.is_empty() {
            return if target.is_none() {
                ReferenceResult::Found(Vec::new())
            } else {
                ReferenceResult::NotFound
            };
        }

        let front_entry = stack[0][0].0.clone();
        let front_ts = stack[0][0].1.clone();
        if target == Some(&front_entry) {
            for level in std::iter::once(&stack[0][1..])
                .chain(stack[1..].iter().map(|level| level.as_slice()))
            {
                for (entry, _) in level {
                    if !charged.contains(entry) {
                        charged.push(entry.clone());
                    }
                }
            }
            if !charged.contains(&front_entry) {
                let delta = front_ts.delta_to(ts).unwrap_or(0).max(0);
                *clocks.entry(front_entry.clone()).or_default() += delta;
                charged.push(front_entry);
            }
            stack[0][0].1 = ts.clone();
            return ReferenceResult::Found(stack);
        }

        let mut rest = Vec::with_capacity(stack.len());
        rest.push(stack[0][1..].to_vec());
        rest.extend(stack[1..].iter().cloned());
        match reference_rtt2(ts, rest, target, charged, clocks) {
            ReferenceResult::NotFound => ReferenceResult::NotFound,
            ReferenceResult::Found(new_stack) => {
                if !charged.contains(&front_entry) {
                    let delta = front_ts.delta_to(ts).unwrap_or(0).max(0);
                    *clocks.entry(front_entry.clone()).or_default() += delta;
                    charged.push(front_entry);
                }
                ReferenceResult::Found(new_stack)
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn iterative_unwind_matches_recursive_otp_reference(
            raw_stack in prop::collection::vec(
                prop::collection::vec((0u8..8, 0u16..900), 0..12),
                0..8,
            ),
            raw_target in prop::option::of(0u8..10),
        ) {
            let stack: Stack = raw_stack
                .into_iter()
                .map(|level| {
                    level
                        .into_iter()
                        .map(|(kind, started_at)| (entry(kind), timestamp(u32::from(started_at))))
                        .collect()
                })
                .collect();
            let target = raw_target.map(entry);
            let end = timestamp(1_000);
            let (expected_stack, expected_clocks) =
                reference_unwind(&end, stack.clone(), target.as_ref());

            let mut state = AnalysisState::default();
            let actual_stack = state.unwind_to(&end, stack, target.as_ref());
            let actual_clocks: HashMap<_, _> = state
                .clocks
                .into_iter()
                .map(|(entry, clocks)| (entry, clocks.acc))
                .collect();

            prop_assert_eq!(actual_stack, expected_stack);
            prop_assert_eq!(actual_clocks, expected_clocks);
        }
    }

    #[test]
    fn undefined_target_unwinds_very_deep_stack_without_recursion() {
        let level: Level = (0..100_000)
            .map(|index| {
                let entry = if index % 2 == 0 {
                    StackEntry::Suspend
                } else {
                    StackEntry::GarbageCollect
                };
                (entry, timestamp(1))
            })
            .collect();
        let mut state = AnalysisState::default();

        let stack = state.unwind_to(&timestamp(10), vec![level], None);

        assert!(stack.is_empty());
        assert_eq!(state.clocks.len(), 2);
    }

    #[test]
    fn missing_target_reuses_original_stack_allocations_without_charging() {
        let mut level = Vec::with_capacity(8);
        level.push((entry(2), timestamp(1)));
        let level_ptr = level.as_ptr();
        let mut stack = Vec::with_capacity(4);
        stack.push(level);
        let stack_ptr = stack.as_ptr();
        let target = entry(9);
        let mut state = AnalysisState::default();

        let result = state.unwind_to(&timestamp(10), stack, Some(&target));

        assert!(state.clocks.is_empty());
        assert_eq!(result.as_ptr(), stack_ptr);
        assert_eq!(result[1].as_ptr(), level_ptr);
        assert_eq!(result[0][0].0, target);
    }

    #[test]
    fn stack_slot_moves_existing_nested_allocations_without_cloning() {
        let pid = Pid::new(Atom::known("nonode@nohost"), 1, 0, 1);
        let timestamp = Timestamp::NowStyle {
            mega_seconds: 0,
            seconds: 0,
            micro_seconds: 1,
        };
        let entry = StackEntry::Mfa(Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 0,
        });
        let mut stack = Vec::with_capacity(8);
        let mut first_level = Vec::with_capacity(16);
        first_level.push((entry.clone(), timestamp.clone()));
        let mut second_level = Vec::with_capacity(4);
        second_level.push((entry, timestamp));
        stack.push(first_level);
        stack.push(second_level);

        let outer_ptr = stack.as_ptr();
        let outer_capacity = stack.capacity();
        let level_ptrs: Vec<_> = stack.iter().map(|level| level.as_ptr()).collect();
        let level_capacities: Vec<_> = stack.iter().map(Vec::capacity).collect();

        let mut state = AnalysisState::default();
        state.stacks.insert(pid.clone(), stack);
        let slot = state.take_stack(&pid);

        assert!(slot.was_present);
        assert_eq!(slot.stack.as_ptr(), outer_ptr);
        assert_eq!(slot.stack.capacity(), outer_capacity);
        assert_eq!(
            slot.stack
                .iter()
                .map(|level| level.as_ptr())
                .collect::<Vec<_>>(),
            level_ptrs
        );
        assert_eq!(
            slot.stack.iter().map(Vec::capacity).collect::<Vec<_>>(),
            level_capacities
        );

        state.put_stack(slot);
        let stored = state.stacks.get(&pid).expect("slot was reinserted");
        assert_eq!(stored.as_ptr(), outer_ptr);
        assert_eq!(
            stored
                .iter()
                .map(|level| level.as_ptr())
                .collect::<Vec<_>>(),
            level_ptrs
        );
    }
}
