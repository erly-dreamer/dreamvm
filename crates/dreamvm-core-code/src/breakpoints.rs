//! Function breakpoints of the trace sessions: call traces, meta traces and the
//! `call_count`, `call_time` and `call_memory` profiles.
//!
//! OTP keeps one `GenericBp` per session on each function (`beam_bp.c`); a
//! [`SessionBreakpoint`] is that record. A `global` call trace sits on the
//! function's export entry in OTP, so it does not count as the function's
//! breakpoint when `pause` or `restart` decide whether to install a profile
//! (`set_function_break`).

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use dreamvm_core_heap::ets_full::DetachedRow;
use dreamvm_core_heap::match_spec::CompiledTraceMatchSpec;
use dreamvm_core_word::RawWord;

/// `(module, function, arity)` atoms of a function.
pub type Mfa = (u32, u32, u8);

/// A call or meta trace's match specification.
#[derive(Clone)]
pub struct TraceMatch {
    pub compiled: Arc<CompiledTraceMatchSpec>,
    /// The match specification as given, which `trace_info/2` reads back
    /// (`MatchSetGetSource`, erl_bif_trace.c); `None` for the unconditional
    /// pattern of `true`, `[]`, `pause` and `restart`, which reads back as `[]`.
    pub source: Option<Arc<DetachedRow>>,
}

impl TraceMatch {
    /// The unconditional pattern (`match_prog_set == NULL` in OTP).
    pub fn always() -> Self {
        static ALWAYS: OnceLock<Arc<CompiledTraceMatchSpec>> = OnceLock::new();
        Self {
            compiled: Arc::clone(
                ALWAYS.get_or_init(|| Arc::new(CompiledTraceMatchSpec::compile_all_true())),
            ),
            source: None,
        }
    }
}

/// A `meta` trace: its match specification and the tracer that takes its
/// events. The tracer goes when it reports `remove` (`BpMetaTracer`).
pub struct MetaTrace {
    pub spec: TraceMatch,
    tracer: AtomicU64,
}

impl MetaTrace {
    fn new(spec: TraceMatch, tracer: RawWord) -> Self {
        Self {
            spec,
            tracer: AtomicU64::new(tracer.0),
        }
    }

    /// The meta tracer, or `None` once it has been removed.
    pub fn tracer(&self) -> Option<RawWord> {
        let word = RawWord(self.tracer.load(Ordering::Relaxed));
        (!word.is_nil()).then_some(word)
    }

    /// Drops the tracer after it answered `remove` (`do_session_breakpoint`).
    pub fn remove_tracer(&self) {
        self.tracer.store(RawWord::nil().0, Ordering::Relaxed);
    }
}

/// A `call_count` profile (`BpCount`).
pub struct CallCount {
    count: AtomicU64,
    active: AtomicBool,
}

impl CallCount {
    fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            active: AtomicBool::new(true),
        }
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// Counts one call while active.
    pub fn hit(&self) {
        if self.is_active() {
            self.count.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// One process's row of a `call_time` or `call_memory` profile: its calls and
/// the time (nanoseconds) or heap words spent in the function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileEntry {
    pub pid: RawWord,
    pub calls: u64,
    pub total: u64,
}

/// A `call_time` or `call_memory` profile (`BpTimemTrace`).
pub struct CallProfile {
    active: AtomicBool,
    entries: Mutex<Vec<ProfileEntry>>,
}

impl CallProfile {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(true),
            entries: Mutex::new(Vec::new()),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// Adds `calls` and `total` to `pid`'s row (`bp_hash_accum`), creating it.
    pub fn accumulate(&self, pid: RawWord, calls: u64, total: u64) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match entries.iter_mut().find(|e| e.pid == pid) {
            Some(e) => {
                e.calls += calls;
                e.total = e.total.saturating_add(total);
            }
            None => entries.push(ProfileEntry { pid, calls, total }),
        }
    }

    /// Every process's row.
    pub fn entries(&self) -> Vec<ProfileEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn reset(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

/// One session's breakpoints on one function (OTP's per-session `GenericBp`).
#[derive(Clone)]
pub struct SessionBreakpoint {
    /// `None` for the legacy session, else the dynamic session's weak id.
    pub session: Option<i64>,
    /// The `global` call trace, hit by external calls only.
    pub global: Option<TraceMatch>,
    pub local: Option<TraceMatch>,
    pub meta: Option<Arc<MetaTrace>>,
    pub call_count: Option<Arc<CallCount>>,
    pub call_time: Option<Arc<CallProfile>>,
    pub call_memory: Option<Arc<CallProfile>>,
}

impl SessionBreakpoint {
    fn empty(session: Option<i64>) -> Self {
        Self {
            session,
            global: None,
            local: None,
            meta: None,
            call_count: None,
            call_time: None,
            call_memory: None,
        }
    }

    /// Whether the function's own breakpoint record exists: any class but the
    /// export entry's `global` trace.
    fn has_function_breakpoint(&self) -> bool {
        self.local.is_some()
            || self.meta.is_some()
            || self.call_count.is_some()
            || self.call_time.is_some()
            || self.call_memory.is_some()
    }

    fn is_empty(&self) -> bool {
        self.global.is_none() && !self.has_function_breakpoint()
    }

    /// Whether this breakpoint acts on calls of any process, traced or not.
    fn hits_every_process(&self) -> bool {
        self.meta.is_some() || self.call_count.is_some()
    }

    fn clear_function_breakpoint(&mut self) {
        self.local = None;
        self.meta = None;
        self.call_count = None;
        self.call_time = None;
        self.call_memory = None;
    }
}

/// The `on` of `erlang:trace_pattern/3`: what the match specification argument
/// asks for (`enum erts_break_op`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakOp {
    /// `false`.
    Clear,
    /// `true`, `[]` or a match specification.
    Set,
    /// `restart`.
    Restart,
    /// `pause`.
    Pause,
}

/// The breakpoint classes a `trace_pattern` flag list selects; none selects the
/// `global` call trace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BreakClasses {
    pub local: bool,
    pub meta: bool,
    pub call_count: bool,
    pub call_time: bool,
    pub call_memory: bool,
}

impl BreakClasses {
    /// OTP's `flags.breakpoint`.
    pub fn any(&self) -> bool {
        self.local || self.meta || self.call_count || self.call_time || self.call_memory
    }
}

/// One `trace_pattern` call's change to each matched function.
#[derive(Clone)]
pub struct BreakpointChange {
    pub session: Option<i64>,
    pub op: BreakOp,
    pub classes: BreakClasses,
    /// The call or meta trace's pattern for [`BreakOp::Set`], `Restart` and
    /// `Pause`.
    pub spec: TraceMatch,
    /// The `meta` class's tracer.
    pub meta_tracer: RawWord,
}

/// `set_function_break` for a `call_count`, `call_time` or `call_memory`
/// class: `pause` and `restart` install nothing on a function without a
/// breakpoint, but an absent class on a function with one is installed active
/// whatever the operation; an installed one is paused, or restarted from zero.
fn set_profile<T>(
    slot: &mut Option<Arc<T>>,
    op: BreakOp,
    has_breakpoint: bool,
    new: fn() -> T,
    active: impl Fn(&T) -> &AtomicBool,
    reset: impl Fn(&T),
) {
    match slot {
        Some(profile) if op == BreakOp::Pause => active(profile).store(false, Ordering::Relaxed),
        Some(profile) => {
            active(profile).store(true, Ordering::Relaxed);
            reset(profile);
        }
        None if !has_breakpoint && matches!(op, BreakOp::Restart | BreakOp::Pause) => {}
        None => *slot = Some(Arc::new(new())),
    }
}

/// Applies `change` to one session's breakpoint on a function, following
/// `erts_set_trace_pattern` (erl_bif_trace.c): local classes first, in the
/// order `local`, `meta`, `call_count`, `call_time`, `call_memory`, then the
/// export entry of an exported function.
fn apply_change(bp: &mut SessionBreakpoint, change: &BreakpointChange, exported: bool) {
    let classes = change.classes;
    let breakpoint = classes.any();
    if change.op == BreakOp::Clear {
        if classes.local {
            bp.local = None;
        }
        if classes.meta {
            bp.meta = None;
        }
        if classes.call_count {
            bp.call_count = None;
        }
        if classes.call_time {
            bp.call_time = None;
        }
        if classes.call_memory {
            bp.call_memory = None;
        }
    } else if !breakpoint {
        bp.clear_function_breakpoint();
    } else {
        if classes.local {
            bp.local = Some(change.spec.clone());
        }
        if classes.meta {
            bp.meta = Some(Arc::new(MetaTrace::new(
                change.spec.clone(),
                change.meta_tracer,
            )));
        }
        if classes.call_count {
            let has = bp.has_function_breakpoint();
            set_profile(
                &mut bp.call_count,
                change.op,
                has,
                CallCount::new,
                |c| &c.active,
                |c| c.count.store(0, Ordering::Relaxed),
            );
        }
        if classes.call_time {
            let has = bp.has_function_breakpoint();
            set_profile(
                &mut bp.call_time,
                change.op,
                has,
                CallProfile::new,
                |p| &p.active,
                CallProfile::reset,
            );
        }
        if classes.call_memory {
            let has = bp.has_function_breakpoint();
            set_profile(
                &mut bp.call_memory,
                change.op,
                has,
                CallProfile::new,
                |p| &p.active,
                CallProfile::reset,
            );
        }
    }
    if exported {
        if change.op != BreakOp::Clear && !breakpoint {
            bp.global = Some(change.spec.clone());
        } else if !(change.op == BreakOp::Clear && breakpoint) {
            // Turned off explicitly, or before a breakpoint goes on.
            bp.global = None;
        }
    }
}

/// Every function's breakpoints, one per session.
#[derive(Default)]
pub(crate) struct BreakpointTable {
    table: std::sync::RwLock<std::collections::HashMap<Mfa, Vec<Arc<SessionBreakpoint>>>>,
    any: AtomicBool,
    every_process: AtomicBool,
}

impl BreakpointTable {
    #[inline(always)]
    pub(crate) fn has_any(&self) -> bool {
        self.any.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub(crate) fn has_every_process(&self) -> bool {
        self.every_process.load(Ordering::Acquire)
    }

    /// Applies `change` to each function in `functions` (`(mfa, exported)`),
    /// returning how many it matched: every function for a breakpoint class,
    /// the exported ones for a `global` call trace.
    pub(crate) fn apply(
        &self,
        change: &BreakpointChange,
        functions: impl Iterator<Item = (Mfa, bool)>,
    ) -> usize {
        let breakpoint = change.classes.any();
        let mut table = self.table.write().unwrap_or_else(|e| e.into_inner());
        let mut matched = 0;
        for (mfa, exported) in functions {
            if breakpoint || exported {
                matched += 1;
            }
            let entries = table.entry(mfa).or_default();
            let at = entries.iter().position(|b| b.session == change.session);
            let mut bp = at.map_or_else(
                || SessionBreakpoint::empty(change.session),
                |i| (*entries[i]).clone(),
            );
            apply_change(&mut bp, change, exported);
            match (at, bp.is_empty()) {
                (Some(i), true) => {
                    entries.remove(i);
                }
                (Some(i), false) => entries[i] = Arc::new(bp),
                (None, true) => {}
                // OTP links a session's new `GenericBp` first (`set_function_break`).
                (None, false) => entries.insert(0, Arc::new(bp)),
            }
            if entries.is_empty() {
                table.remove(&mfa);
            }
        }
        self.publish(&table);
        matched
    }

    /// Drops the breakpoints `keep` rejects.
    pub(crate) fn retain(&self, mut keep: impl FnMut(&Mfa, &SessionBreakpoint) -> bool) {
        let mut table = self.table.write().unwrap_or_else(|e| e.into_inner());
        table.retain(|mfa, entries| {
            entries.retain(|b| keep(mfa, b));
            !entries.is_empty()
        });
        self.publish(&table);
    }

    fn publish(&self, table: &std::collections::HashMap<Mfa, Vec<Arc<SessionBreakpoint>>>) {
        self.any.store(!table.is_empty(), Ordering::Release);
        let every = table.values().flatten().any(|b| b.hits_every_process());
        self.every_process.store(every, Ordering::Release);
    }

    /// Every session's breakpoint on `mfa`.
    pub(crate) fn of(&self, mfa: Mfa) -> Vec<Arc<SessionBreakpoint>> {
        if !self.has_any() {
            return Vec::new();
        }
        self.table
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&mfa)
            .cloned()
            .unwrap_or_default()
    }

    /// `session`'s breakpoint on `mfa`.
    pub(crate) fn of_session(
        &self,
        session: Option<i64>,
        mfa: Mfa,
    ) -> Option<Arc<SessionBreakpoint>> {
        self.table
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&mfa)?
            .iter()
            .find(|b| b.session == session)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(op: BreakOp, classes: BreakClasses) -> BreakpointChange {
        BreakpointChange {
            session: None,
            op,
            classes,
            spec: TraceMatch::always(),
            meta_tracer: RawWord::nil(),
        }
    }

    const COUNT: BreakClasses = BreakClasses {
        local: false,
        meta: false,
        call_count: true,
        call_time: false,
        call_memory: false,
    };
    const TIME: BreakClasses = BreakClasses {
        local: false,
        meta: false,
        call_count: false,
        call_time: true,
        call_memory: false,
    };

    #[test]
    fn pause_installs_nothing_without_a_breakpoint() {
        let mut bp = SessionBreakpoint::empty(None);
        apply_change(&mut bp, &change(BreakOp::Pause, TIME), true);
        assert!(bp.is_empty());
    }

    #[test]
    fn pause_installs_an_absent_class_active_beside_another() {
        let mut bp = SessionBreakpoint::empty(None);
        apply_change(&mut bp, &change(BreakOp::Set, COUNT), true);
        apply_change(&mut bp, &change(BreakOp::Pause, TIME), true);
        assert!(bp.call_time.as_ref().is_some_and(|t| t.is_active()));
    }

    #[test]
    fn global_trace_clears_the_function_breakpoint() {
        let mut bp = SessionBreakpoint::empty(None);
        apply_change(&mut bp, &change(BreakOp::Set, COUNT), true);
        apply_change(
            &mut bp,
            &change(BreakOp::Set, BreakClasses::default()),
            true,
        );
        assert!(bp.call_count.is_none() && bp.global.is_some());
        apply_change(&mut bp, &change(BreakOp::Clear, COUNT), true);
        assert!(
            bp.global.is_some(),
            "clearing a profile keeps the global trace"
        );
    }

    #[test]
    fn restart_zeroes_and_resumes_a_counter() {
        let mut bp = SessionBreakpoint::empty(None);
        apply_change(&mut bp, &change(BreakOp::Set, COUNT), true);
        let count = Arc::clone(bp.call_count.as_ref().unwrap());
        count.hit();
        apply_change(&mut bp, &change(BreakOp::Pause, COUNT), true);
        count.hit();
        assert_eq!(count.count(), 1);
        apply_change(&mut bp, &change(BreakOp::Restart, COUNT), true);
        count.hit();
        assert_eq!(count.count(), 1);
    }
}
