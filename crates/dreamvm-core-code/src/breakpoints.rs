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
///
/// One word holds the active flag and the count, so admitting a call and counting it
/// is a single atomic step: a call is counted wholly before a pause, or wholly in the
/// generation a restart begins, and never lands on a counter that was reset or paused
/// after the call checked it. A restart publishes the zeroed, active word with
/// `Release`, so a scheduler that sees the profile active sees it zeroed.
pub struct CallCount {
    state: AtomicU64,
}

impl CallCount {
    const ACTIVE: u64 = 1 << 63;

    pub fn count(&self) -> u64 {
        self.state.load(Ordering::Acquire) & !Self::ACTIVE
    }

    pub fn is_active(&self) -> bool {
        self.state.load(Ordering::Acquire) & Self::ACTIVE != 0
    }

    /// Counts one call while active.
    pub fn hit(&self) {
        let mut state = self.state.load(Ordering::Relaxed);
        while state & Self::ACTIVE != 0 {
            match self.state.compare_exchange_weak(
                state,
                state + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(seen) => state = seen,
            }
        }
    }
}

impl ProfileState for CallCount {
    fn new() -> Self {
        Self {
            state: AtomicU64::new(Self::ACTIVE),
        }
    }

    fn pause(&self) {
        self.state.fetch_and(!Self::ACTIVE, Ordering::AcqRel);
    }

    fn restart(&self) {
        self.state.store(Self::ACTIVE, Ordering::Release);
    }
}

/// The lifecycle `trace_pattern` drives on a profile class.
trait ProfileState {
    fn new() -> Self;
    /// Stops admitting calls, keeping what was counted.
    fn pause(&self);
    /// Clears what was counted, then resumes admitting calls.
    fn restart(&self);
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
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Adds `calls` and `total` to `pid`'s row (`bp_hash_accum`), creating it.
    pub fn accumulate(&self, pid: RawWord, calls: u64, total: u64) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        Self::add(&mut entries, pid, calls, total);
    }

    /// Counts one call of `pid` while the profile is active. The active check and
    /// the count are one step under the rows' lock, so a call is counted wholly
    /// before a pause, or wholly in the generation a restart begins, and never
    /// lands in rows a restart cleared after the call was admitted.
    pub fn admit_call(&self, pid: RawWord) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let active = self.active.load(Ordering::Relaxed);
        if active {
            Self::add(&mut entries, pid, 1, 0);
        }
        active
    }

    fn add(entries: &mut Vec<ProfileEntry>, pid: RawWord, calls: u64, total: u64) {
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
}

impl ProfileState for CallProfile {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(true),
            entries: Mutex::new(Vec::new()),
        }
    }

    fn pause(&self) {
        let _rows = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        self.active.store(false, Ordering::Release);
    }

    /// Clears the rows and publishes the profile as active in one step under the
    /// rows' lock, so no admitted call is counted into the cleared rows and a
    /// scheduler that sees it active sees the rows cleared.
    fn restart(&self) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.clear();
        self.active.store(true, Ordering::Release);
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
    /// `erts_debug:breakpoint/2`'s mark (`ERTS_BPF_DEBUG`), which only the legacy
    /// session's `GenericBp` carries: once the session's other classes have acted,
    /// the call goes to the process's `error_handler:breakpoint/3` instead.
    pub debug: bool,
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
            debug: false,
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
            || self.debug
    }

    fn is_empty(&self) -> bool {
        self.global.is_none() && !self.has_function_breakpoint()
    }

    /// Whether this breakpoint acts on calls of any process, traced or not.
    fn hits_every_process(&self) -> bool {
        self.meta.is_some() || self.call_count.is_some() || self.debug
    }

    /// `erts_clear_all_breaks` (`ERTS_BPF_ALL`), which also drops the debug mark.
    fn clear_function_breakpoint(&mut self) {
        self.local = None;
        self.meta = None;
        self.call_count = None;
        self.call_time = None;
        self.call_memory = None;
        self.debug = false;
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

/// Applies a `call_count`, `call_time` or `call_memory` profile operation:
/// `pause` pauses an existing profile, `restart` resets and resumes an existing
/// profile (clearing first, so a paused profile admits no call until its
/// accumulator is empty), `set` installs or resets the profile, and when the function already
/// carries another function breakpoint (`has_breakpoint`), `pause` or `restart`
/// on an absent profile class materializes it active (`beam_bp.c::set_function_break`).
fn set_profile<T: ProfileState>(slot: &mut Option<Arc<T>>, op: BreakOp, has_breakpoint: bool) {
    match slot {
        Some(profile) if op == BreakOp::Pause => profile.pause(),
        Some(profile) => profile.restart(),
        None if !has_breakpoint && matches!(op, BreakOp::Restart | BreakOp::Pause) => {}
        None => *slot = Some(Arc::new(T::new())),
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
            set_profile(&mut bp.call_count, change.op, has);
        }
        if classes.call_time {
            let has = bp.has_function_breakpoint();
            set_profile(&mut bp.call_time, change.op, has);
        }
        if classes.call_memory {
            let has = bp.has_function_breakpoint();
            set_profile(&mut bp.call_memory, change.op, has);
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
        self.update(change.session, functions, |bp, exported| {
            apply_change(bp, change, exported);
            breakpoint || exported
        })
    }

    /// Sets or clears the legacy session's debug mark on each of `functions`
    /// (`erts_set_debug_break`, `erts_clear_debug_break`), returning how many.
    pub(crate) fn set_debug(
        &self,
        functions: impl Iterator<Item = (Mfa, bool)>,
        on: bool,
    ) -> usize {
        self.update(None, functions, |bp, _| {
            bp.debug = on;
            true
        })
    }

    /// Edits `session`'s breakpoint on each of `functions` with `edit`, which
    /// answers whether the function counts as matched.
    fn update(
        &self,
        session: Option<i64>,
        functions: impl Iterator<Item = (Mfa, bool)>,
        mut edit: impl FnMut(&mut SessionBreakpoint, bool) -> bool,
    ) -> usize {
        let mut table = self.table.write().unwrap_or_else(|e| e.into_inner());
        let mut matched = 0;
        for (mfa, exported) in functions {
            let entries = table.entry(mfa).or_default();
            let at = entries.iter().position(|b| b.session == session);
            let mut bp = at.map_or_else(
                || SessionBreakpoint::empty(session),
                |i| (*entries[i]).clone(),
            );
            if edit(&mut bp, exported) {
                matched += 1;
            }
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
        self.of_function(mfa)
    }

    /// Every session's breakpoint on `mfa`, newest first.
    pub(crate) fn of_function(&self, mfa: Mfa) -> Vec<Arc<SessionBreakpoint>> {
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

/// A session's `trace_pattern(on_load, ...)` request, which every module that
/// becomes current later receives with module scope (the `on_load_*` fields of
/// `ErtsTraceSession`, erl_bif_trace.c). A session starts with it off.
#[derive(Clone)]
pub struct OnLoadRequest {
    pub session: Option<i64>,
    pub is_on: bool,
    /// No class means a `global` call trace.
    pub classes: BreakClasses,
    /// The call trace's match specification; `None` for the unconditional one.
    pub spec: Option<TraceMatch>,
    pub meta_spec: Option<TraceMatch>,
    /// Nil without a meta tracer.
    pub meta_tracer: RawWord,
}

impl OnLoadRequest {
    fn off(session: Option<i64>) -> Self {
        Self {
            session,
            is_on: false,
            classes: BreakClasses::default(),
            spec: None,
            meta_spec: None,
            meta_tracer: RawWord::nil(),
        }
    }

    /// Merges one request into the stored one (`change_on_load_trace_pattern`,
    /// erl_bif_trace.c): breakpoint classes add or drop one by one, `pause` and
    /// `restart` add no profile, and moving between a `global` trace and
    /// breakpoints replaces the classes when the request turns something on.
    fn change(
        &mut self,
        op: BreakOp,
        mut classes: BreakClasses,
        spec: Option<TraceMatch>,
        meta_tracer: RawWord,
    ) {
        let on = op != BreakOp::Clear;
        let breakpoint = classes.any();
        if classes.local || !breakpoint {
            self.spec = spec.clone();
        }
        if classes.meta {
            self.meta_spec = spec;
            self.meta_tracer = meta_tracer;
        } else if !breakpoint {
            self.meta_spec = None;
            self.meta_tracer = RawWord::nil();
        }
        let stored = &mut self.classes;
        match (stored.any(), breakpoint) {
            (true, true) if on => {
                let profiles = op == BreakOp::Set;
                stored.local |= classes.local;
                stored.meta |= classes.meta;
                stored.call_count |= profiles && classes.call_count;
                stored.call_time |= profiles && classes.call_time;
                stored.call_memory |= profiles && classes.call_memory;
            }
            (true, true) => {
                stored.local &= !classes.local;
                stored.meta &= !classes.meta;
                stored.call_count &= !classes.call_count;
                stored.call_time &= !classes.call_time;
                stored.call_memory &= !classes.call_memory;
                if !stored.any() {
                    self.is_on = false;
                }
            }
            (false, false) => self.is_on = on,
            (true, false) => {
                if on {
                    *stored = classes;
                    self.is_on = true;
                }
            }
            (false, true) => {
                if on {
                    if op != BreakOp::Set {
                        classes.call_count = false;
                        classes.call_time = false;
                        classes.call_memory = false;
                    }
                    *stored = classes;
                    self.is_on = classes.any();
                }
            }
        }
    }

    /// The changes that arm a newly current module (`set_on_load_trace_pattern`,
    /// beam_bif_load.c, which sets with `on` true): the call trace and profiles
    /// with the call trace's pattern, the meta trace with its own.
    pub(crate) fn changes(&self) -> Vec<BreakpointChange> {
        if !self.is_on {
            return Vec::new();
        }
        let change = |classes, spec: &Option<TraceMatch>| BreakpointChange {
            session: self.session,
            op: BreakOp::Set,
            classes,
            spec: spec.clone().unwrap_or_else(TraceMatch::always),
            meta_tracer: self.meta_tracer,
        };
        let others = BreakClasses {
            meta: false,
            ..self.classes
        };
        let mut out = Vec::new();
        if others.any() || !self.classes.meta {
            out.push(change(others, &self.spec));
        }
        if self.classes.meta {
            let meta = BreakClasses {
                meta: true,
                ..BreakClasses::default()
            };
            out.push(change(meta, &self.meta_spec));
        }
        out
    }
}

/// Every session's on-load request.
#[derive(Default)]
pub(crate) struct OnLoadRequests(Mutex<Vec<OnLoadRequest>>);

impl OnLoadRequests {
    pub(crate) fn change(
        &self,
        session: Option<i64>,
        op: BreakOp,
        classes: BreakClasses,
        spec: Option<TraceMatch>,
        meta_tracer: RawWord,
    ) {
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let at = match all.iter().position(|r| r.session == session) {
            Some(i) => i,
            None => {
                all.push(OnLoadRequest::off(session));
                all.len() - 1
            }
        };
        all[at].change(op, classes, spec, meta_tracer);
    }

    pub(crate) fn of(&self, session: Option<i64>) -> OnLoadRequest {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|r| r.session == session)
            .cloned()
            .unwrap_or_else(|| OnLoadRequest::off(session))
    }

    /// The changes every session's request makes to a newly current module.
    pub(crate) fn changes(&self) -> Vec<BreakpointChange> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .flat_map(OnLoadRequest::changes)
            .collect()
    }

    pub(crate) fn forget(&self, session: i64) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r| r.session != Some(session));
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

    #[test]
    fn paused_call_count_admits_no_call_even_while_hits_race_the_pause() {
        let count = Arc::new(CallCount::new());
        let hitters: Vec<_> = (0..4)
            .map(|_| {
                let count = Arc::clone(&count);
                std::thread::spawn(move || (0..200_000).for_each(|_| count.hit()))
            })
            .collect();
        while count.count() == 0 {
            std::hint::spin_loop();
        }
        count.pause();
        let paused_at = count.count();
        hitters.into_iter().for_each(|h| h.join().unwrap());
        assert!(!count.is_active());
        assert_eq!(count.count(), paused_at);
    }

    #[test]
    fn a_scheduler_that_sees_a_restarted_counter_active_sees_it_zeroed() {
        let count = Arc::new(CallCount::new());
        (0..5).for_each(|_| count.hit());
        count.pause();
        assert_eq!(count.count(), 5);
        let paused = Arc::new(std::sync::Barrier::new(2));
        let scheduler = {
            // A handle cloned before the restart, as a scheduler's dispatch holds.
            let count = Arc::clone(&count);
            let paused = Arc::clone(&paused);
            std::thread::spawn(move || {
                paused.wait();
                while !count.is_active() {
                    std::hint::spin_loop();
                }
                assert_eq!(count.count(), 0, "activation published stale counts");
                count.hit();
                count.count()
            })
        };
        paused.wait();
        let mut slot = Some(count);
        set_profile(&mut slot, BreakOp::Restart, true);
        assert_eq!(scheduler.join().unwrap(), 1);
    }

    #[test]
    fn a_restart_starts_a_fresh_counter_generation() {
        let mut slot = Some(Arc::new(CallCount::new()));
        let before = Arc::clone(slot.as_ref().unwrap());
        before.hit();
        set_profile(&mut slot, BreakOp::Pause, true);
        before.hit();
        assert_eq!(before.count(), 1, "a paused counter refuses the call");
        set_profile(&mut slot, BreakOp::Restart, true);
        assert!(before.is_active());
        assert_eq!(before.count(), 0, "restart clears the paused count");
        before.hit();
        assert_eq!(slot.unwrap().count(), 1);
    }

    #[test]
    fn table_lookups_share_one_view_and_dispatch_skips_an_empty_table() {
        let table = BreakpointTable::default();
        let mfa: Mfa = (1, 2, 0);
        assert!(table.of(mfa).is_empty() && table.of_function(mfa).is_empty());
        table.apply(&change(BreakOp::Set, COUNT), std::iter::once((mfa, true)));
        assert_eq!(table.of(mfa).len(), 1);
        assert_eq!(table.of_function(mfa).len(), 1);
        assert!(Arc::ptr_eq(&table.of(mfa)[0], &table.of_function(mfa)[0]));
    }

    #[test]
    fn on_load_requests_merge_like_otp() {
        let mut r = OnLoadRequest::off(None);
        r.change(BreakOp::Set, BreakClasses::default(), None, RawWord::nil());
        assert!(r.is_on && !r.classes.any());
        let local = BreakClasses {
            local: true,
            ..BreakClasses::default()
        };
        r.change(BreakOp::Set, local, None, RawWord::nil());
        assert!(r.classes.local);
        r.change(BreakOp::Pause, COUNT, None, RawWord::nil());
        assert!(!r.classes.call_count, "pause adds no profile");
        r.change(BreakOp::Set, COUNT, None, RawWord::nil());
        r.change(BreakOp::Clear, local, None, RawWord::nil());
        assert!(r.is_on && r.classes.call_count && !r.classes.local);
        r.change(BreakOp::Clear, COUNT, None, RawWord::nil());
        assert!(!r.is_on);
    }
}
