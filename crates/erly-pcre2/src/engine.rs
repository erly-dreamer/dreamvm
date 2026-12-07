//! Resumable 4-phase PCRE2 backtracking engine (`ValidateUtf8` -> `ScanStart` -> `Backtrack` -> `Finished`).
//!
//! Every instruction, quantifier step, UTF-8 validation chunk, and start-scan
//! chunk consumes `work_budget`, so cooperative callers (such as BEAM BIF
//! schedulers) can slice arbitrarily large matches without blocking.

use crate::ast::{AnchorKind, RepeatMode};
use crate::ir::{Captures, Code, Insn, VerbOp};
use crate::options::{
    CompileOptions, DEFAULT_DEPTH_LIMIT, DEFAULT_HEAP_LIMIT_KIB, DEFAULT_MATCH_LIMIT, Limits,
    MatchError, MatchOptions, Newline, Step,
};
use crate::ucd;

/// Maximum bytes validated per `std::str::from_utf8` SIMD chunk in `Phase::ValidateUtf8`.
const UTF8_MAX_CHUNK_BYTES: usize = 4096;
/// Bytes scanned per work unit during `memchr` fast-forwarding in `Phase::ScanStart`.
const SCAN_CHUNK_BYTES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    ValidateUtf8,
    ScanStart,
    Backtrack,
    Finished,
}

#[derive(Clone, Copy, Debug)]
enum VerbFrameOp {
    Prune,
    Skip(usize),
    Then,
    Commit,
}

#[derive(Clone, Copy, Debug)]
struct ActiveCall {
    group: u32,
    entry_pos: usize,
}

#[derive(Clone, Copy, Debug)]
struct ActiveRepeat {
    start_pos: usize,
    count: u32,
}

#[derive(Clone, Copy, Debug)]
enum MatchFrame {
    Choice {
        pc: u32,
        pos: usize,
        trail_len: u32,
    },
    AltChoice {
        pc: u32,
        pos: usize,
        trail_len: u32,
    },
    AltEnd,
    AtomicMark,
    Lookaround {
        positive: bool,
        behind: bool,
        atomic: bool,
        exited: bool,
        saved_pos: usize,
        yes_pc: u32,
        no_pc: Option<u32>,
        trail_len: u32,
    },
    ReenterLookaround {
        frame_idx: usize,
    },
    StepBackChoice {
        next_k: u16,
        min_k: u16,
        saved_pos: usize,
        body_pc: u32,
        trail_len: u32,
    },
    Call {
        group: u32,
        entry_pos: usize,
        ret_pc: u32,
        trail_len: u32,
        exited: bool,
    },
    ReenterCall {
        frame_idx: usize,
        return_trail_len: u32,
    },
    Verb {
        op: VerbFrameOp,
    },
    MarkPos {
        mark_id: u32,
        pos: usize,
    },
    ScanSub {
        saved_pos: usize,
        saved_sub_start: usize,
        saved_sub_end: usize,
        after: u32,
        trail_len: u32,
    },
    RepeatGreedy {
        pc: u32,
        min_pos: usize,
        cur_pos: usize,
        step: usize,
        trail_len: u32,
    },
    RepeatLazy {
        repeat_pc: u32,
        next_pos: usize,
        next_count: u32,
        max: Option<u32>,
        trail_len: u32,
    },
}

#[derive(Clone, Copy, Debug)]
enum UndoEntry {
    Capture {
        group: u32,
        prev: Option<(usize, usize)>,
    },
    PendingStart {
        group: u32,
        prev: Option<usize>,
    },
    KeepStart(usize),
    Progress {
        slot: u32,
        prev: usize,
    },
    Counter {
        slot: u32,
        prev: u32,
    },
    Mark(Option<u32>),
    CaptureDepth(usize),
}

/// Reusable, resumable match execution state.
///
/// Allocate once with [`MatchState::new`] and call [`MatchState::reset`] before
/// driving [`MatchState::step`] to completion.
#[derive(Debug)]
pub struct MatchState {
    phase: Phase,
    // Match configuration snapshot set in `reset`.
    initial_start_offset: usize,
    options: MatchOptions,
    effective_notempty: bool,
    effective_notempty_atstart: bool,
    effective_match_limit: u32,
    effective_depth_limit: usize,
    effective_heap_limit_bytes: usize,
    // Phase::ValidateUtf8 state
    val_initialized: bool,
    val_start: usize,
    val_cursor: usize,
    verified_utf8: Option<std::ops::Range<usize>>,
    // Phase::ScanStart state
    scan_initialized: bool,
    attempt_start: usize,
    scan_limit: usize,
    req_byte_found_pos: Option<usize>,
    req_byte_scan_cursor: usize,
    commit_abort: bool,
    skip_to_pos: Option<usize>,
    // Active subject window (full subject normally; narrowed inside `(*scan_substring:...)`)
    subject_start: usize,
    subject_end: usize,
    // Phase::Backtrack state
    pc: u32,
    pos: usize,
    keep_start: usize,
    match_calls: u32,
    capture_depth: usize,
    active_repeat: Option<ActiveRepeat>,
    frames: Vec<MatchFrame>,
    undo_trail: Vec<UndoEntry>,
    active_calls: Vec<ActiveCall>,
    captures: Vec<Option<(usize, usize)>>,
    pending_starts: Vec<Option<usize>>,
    progress_slots: Vec<usize>,
    counter_slots: Vec<u32>,
    // `(*MARK:name)` tracking
    mark: Option<u32>,
    nomatch_mark: Option<u32>,
    final_mark: Option<Vec<u8>>,
}

impl MatchState {
    /// Allocate a new match state sized for `pairs` capture slots (including group 0).
    pub fn new(pairs: u32) -> Self {
        let cap_len = (pairs as usize).max(1);
        Self {
            phase: Phase::Finished,
            initial_start_offset: 0,
            options: MatchOptions::EMPTY,
            effective_notempty: false,
            effective_notempty_atstart: false,
            effective_match_limit: DEFAULT_MATCH_LIMIT,
            effective_depth_limit: DEFAULT_DEPTH_LIMIT as usize,
            effective_heap_limit_bytes: (DEFAULT_HEAP_LIMIT_KIB as usize) * 1024,
            val_initialized: false,
            val_start: 0,
            val_cursor: 0,
            verified_utf8: None,
            scan_initialized: false,
            attempt_start: 0,
            scan_limit: 0,
            req_byte_found_pos: None,
            req_byte_scan_cursor: 0,
            commit_abort: false,
            skip_to_pos: None,
            subject_start: 0,
            subject_end: 0,
            pc: 0,
            pos: 0,
            keep_start: 0,
            match_calls: 0,
            capture_depth: 0,
            active_repeat: None,
            frames: Vec::new(),
            undo_trail: Vec::new(),
            active_calls: Vec::new(),
            captures: vec![None; cap_len],
            pending_starts: vec![None; cap_len],
            progress_slots: Vec::new(),
            counter_slots: Vec::new(),
            mark: None,
            nomatch_mark: None,
            final_mark: None,
        }
    }

    /// Reset the state machine to start a new match of `code` from `start_offset`.
    pub fn reset(
        &mut self,
        code: &Code,
        start_offset: usize,
        options: MatchOptions,
        limits: Limits,
    ) {
        let needed_caps = (code.capture_count as usize) + 1;
        if self.captures.len() < needed_caps {
            self.captures.resize(needed_caps, None);
        }
        self.captures.fill(None);
        if self.pending_starts.len() < needed_caps {
            self.pending_starts.resize(needed_caps, None);
        }
        self.pending_starts.fill(None);

        let prog_len = code.progress_slot_count as usize;
        self.progress_slots.clear();
        self.progress_slots.resize(prog_len, usize::MAX);

        let ctr_len = code.counter_slot_count as usize;
        self.counter_slots.clear();
        self.counter_slots.resize(ctr_len, 0);

        self.frames.clear();
        self.undo_trail.clear();
        self.active_calls.clear();
        self.mark = None;
        self.nomatch_mark = None;
        self.final_mark = None;

        self.initial_start_offset = start_offset;
        self.options = options;
        self.effective_notempty = options.contains(MatchOptions::NOTEMPTY) || code.default_notempty;
        self.effective_notempty_atstart =
            options.contains(MatchOptions::NOTEMPTY_ATSTART) || code.default_notempty_atstart;

        let ml = limits.match_limit.unwrap_or(DEFAULT_MATCH_LIMIT);
        self.effective_match_limit = code.limit_match.map_or(ml, |pl| ml.min(pl));

        let dl = limits.depth_limit.unwrap_or(DEFAULT_DEPTH_LIMIT);
        self.effective_depth_limit = code.limit_depth.map_or(dl, |pl| dl.min(pl)) as usize;

        let hl_kib = limits.heap_limit_kib.unwrap_or(DEFAULT_HEAP_LIMIT_KIB);
        let eff_hl_kib = code.limit_heap.map_or(hl_kib, |pl| hl_kib.min(pl));
        self.effective_heap_limit_bytes = (eff_hl_kib as usize).saturating_mul(1024);

        self.val_initialized = false;
        self.val_start = 0;
        self.val_cursor = 0;
        self.verified_utf8 = None;
        self.scan_initialized = false;
        self.attempt_start = start_offset;
        self.scan_limit = 0;
        self.req_byte_found_pos = None;
        self.req_byte_scan_cursor = start_offset;
        self.commit_abort = false;
        self.skip_to_pos = None;
        self.subject_start = 0;
        self.subject_end = 0;
        self.pc = 0;
        self.pos = start_offset;
        self.keep_start = start_offset;
        self.match_calls = 0;
        self.active_repeat = None;
        self.phase = Phase::ValidateUtf8;
    }

    /// Return a borrowed view of capture slots and the active mark from the most recent match.
    #[inline]
    pub fn captures(&self) -> Captures<'_> {
        Captures::new(&self.captures, self.final_mark.as_deref())
    }

    /// Return the last `(*MARK:name)` / `(*:name)` encountered on match or no-match, if any.
    #[inline]
    pub fn mark(&self) -> Option<&[u8]> {
        self.final_mark.as_deref()
    }

    /// Return the subject byte range that was verified as valid UTF-8 during this match,
    /// if UTF-8 validation ran to completion (i.e. UTF mode without `TRUST_UTF8` or
    /// `MATCH_INVALID_UTF`).
    #[inline]
    pub fn verified_utf8_range(&self) -> Option<std::ops::Range<usize>> {
        self.verified_utf8.clone()
    }

    /// Return the current heap memory reserved by internal matcher frames and trails in bytes.
    pub fn frame_bytes(&self) -> usize {
        self.frames.capacity() * std::mem::size_of::<MatchFrame>()
            + self.undo_trail.capacity() * std::mem::size_of::<UndoEntry>()
            + self.active_calls.capacity() * std::mem::size_of::<ActiveCall>()
            + self.captures.capacity() * std::mem::size_of::<Option<(usize, usize)>>()
            + self.pending_starts.capacity() * std::mem::size_of::<Option<usize>>()
            + self.progress_slots.capacity() * std::mem::size_of::<usize>()
            + self.counter_slots.capacity() * std::mem::size_of::<u32>()
    }

    /// Advance matching by at most `work_budget` work units.
    ///
    /// A `work_budget` of `0` immediately returns [`Step::Yielded`] with `0` units
    /// spent unless the matcher has already finished.
    pub fn step(&mut self, code: &Code, subject: &[u8], work_budget: u32) -> Step {
        if self.phase == Phase::Finished {
            return Step::NoMatch { units_spent: 0 };
        }
        if work_budget == 0 {
            return Step::Yielded { units_spent: 0 };
        }

        let mut remaining = work_budget;
        let mut units_spent = 0u32;

        loop {
            match self.phase {
                Phase::ValidateUtf8 => {
                    match self.step_validate_utf8(code, subject, &mut remaining, &mut units_spent) {
                        PhaseOut::Continue => continue,
                        PhaseOut::Done(step) => return step,
                    }
                }
                Phase::ScanStart => {
                    match self.step_scan_start(code, subject, &mut remaining, &mut units_spent) {
                        PhaseOut::Continue => continue,
                        PhaseOut::Done(step) => return step,
                    }
                }
                Phase::Backtrack => {
                    match self.step_backtrack(code, subject, &mut remaining, &mut units_spent) {
                        PhaseOut::Continue => continue,
                        PhaseOut::Done(step) => return step,
                    }
                }
                Phase::Finished => {
                    return Step::NoMatch { units_spent };
                }
            }
        }
    }

    fn finish_match(&mut self, code: &Code, units_spent: u32) -> Step {
        self.final_mark = self.mark.map(|id| code.marks[id as usize].clone());
        self.phase = Phase::Finished;
        Step::Match { units_spent }
    }

    fn finish_nomatch(&mut self, code: &Code, units_spent: u32) -> Step {
        self.final_mark = self.nomatch_mark.map(|id| code.marks[id as usize].clone());
        self.phase = Phase::Finished;
        Step::NoMatch { units_spent }
    }

    fn step_validate_utf8(
        &mut self,
        code: &Code,
        subject: &[u8],
        remaining: &mut u32,
        units_spent: &mut u32,
    ) -> PhaseOut {
        if !self.val_initialized {
            if self.initial_start_offset > subject.len() {
                self.phase = Phase::Finished;
                return PhaseOut::Done(Step::Error(MatchError::BadOffset, *units_spent));
            }
            let utf = code.is_utf();
            if !utf {
                self.phase = Phase::ScanStart;
                return PhaseOut::Continue;
            }

            // Even with `TRUST_UTF8`, `start_offset` must lie on a UTF-8 char boundary.
            if self.initial_start_offset < subject.len()
                && (subject[self.initial_start_offset] & 0xC0) == 0x80
            {
                self.phase = Phase::Finished;
                return PhaseOut::Done(Step::Error(MatchError::BadOffset, *units_spent));
            }

            if self.options.contains(MatchOptions::TRUST_UTF8)
                || code.options.contains(CompileOptions::MATCH_INVALID_UTF)
            {
                self.phase = Phase::ScanStart;
                return PhaseOut::Continue;
            }

            // Compute validation start: up to `max_lookbehind` UTF-8 chars before `start_offset`.
            let mut val_start = self.initial_start_offset;
            let mut chars_back = 0u32;
            while chars_back < code.max_lookbehind && val_start > 0 {
                let mut prev = val_start - 1;
                let mut cont = 0u8;
                while prev > 0 && (subject[prev] & 0xC0) == 0x80 && cont < 3 {
                    prev -= 1;
                    cont += 1;
                }
                val_start = prev;
                chars_back += 1;
            }

            self.val_start = val_start;
            self.val_cursor = val_start;
            self.val_initialized = true;
        }

        while self.val_cursor < subject.len() {
            if *remaining == 0 {
                return PhaseOut::Done(Step::Yielded {
                    units_spent: *units_spent,
                });
            }

            let max_bytes = (*remaining as usize).min(UTF8_MAX_CHUNK_BYTES);
            let end = (self.val_cursor + max_bytes).min(subject.len());
            let chunk = &subject[self.val_cursor..end];
            match std::str::from_utf8(chunk) {
                Ok(_) => {
                    let consumed = chunk.len() as u32;
                    self.val_cursor = end;
                    let cost = consumed.min(*remaining);
                    *remaining -= cost;
                    *units_spent += cost;
                }
                Err(err) => {
                    let valid = err.valid_up_to();
                    if valid > 0 {
                        self.val_cursor += valid;
                        let cost = (valid as u32).min(*remaining);
                        *remaining -= cost;
                        *units_spent += cost;
                    }
                    if err.error_len().is_some() || self.val_cursor >= subject.len() {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(MatchError::InvalidUtf, *units_spent));
                    }
                    // Incomplete multi-byte sequence at the end of `chunk`, with more bytes
                    // available in `subject`: validate that single codepoint now.
                    if let Some((_, next)) = ucd::decode_utf8(subject, self.val_cursor) {
                        let char_len = (next - self.val_cursor) as u32;
                        self.val_cursor = next;
                        let cost = char_len.min(*remaining).max(1);
                        *remaining = remaining.saturating_sub(cost);
                        *units_spent += cost;
                    } else {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(MatchError::InvalidUtf, *units_spent));
                    }
                }
            }
        }

        self.verified_utf8 = Some(self.val_start..subject.len());
        self.phase = Phase::ScanStart;
        PhaseOut::Continue
    }

    fn step_scan_start(
        &mut self,
        code: &Code,
        subject: &[u8],
        remaining: &mut u32,
        units_spent: &mut u32,
    ) -> PhaseOut {
        let utf = code.is_utf();

        if !self.scan_initialized {
            self.attempt_start = self.initial_start_offset;
            self.req_byte_found_pos = None;
            self.req_byte_scan_cursor = self.initial_start_offset;
            self.scan_limit = if code.options.contains(CompileOptions::FIRSTLINE) {
                find_first_newline(subject, self.initial_start_offset, code.newline, utf)
            } else {
                subject.len()
            };
            self.scan_initialized = true;
        }

        let anchored = code.study.anchored || self.options.contains(MatchOptions::ANCHORED);
        let no_opt = code.options.contains(CompileOptions::NO_START_OPTIMIZE);

        loop {
            if self.commit_abort || self.attempt_start > self.scan_limit {
                return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
            }

            if !no_opt
                && self.attempt_start.saturating_add(code.study.min_len_bytes) > subject.len()
            {
                return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
            }

            if *remaining == 0 {
                return PhaseOut::Done(Step::Yielded {
                    units_spent: *units_spent,
                });
            }

            // `req_byte` prefilter: verify required literal byte exists at or after `attempt_start`.
            if !no_opt
                && let Some(rb) = code.study.req_byte
                && self
                    .req_byte_found_pos
                    .is_none_or(|p| p < self.attempt_start)
            {
                let scan_from = self.req_byte_scan_cursor.max(self.attempt_start);
                if scan_from >= subject.len() {
                    return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                }
                let chunk_end = (scan_from + SCAN_CHUNK_BYTES).min(subject.len());
                *remaining -= 1;
                *units_spent += 1;
                if let Some(rel) = memchr::memchr(rb, &subject[scan_from..chunk_end]) {
                    self.req_byte_found_pos = Some(scan_from + rel);
                    self.req_byte_scan_cursor = scan_from + rel + 1;
                } else {
                    self.req_byte_scan_cursor = chunk_end;
                    if chunk_end >= subject.len() {
                        return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                    }
                    continue;
                }
                if *remaining == 0 {
                    return PhaseOut::Done(Step::Yielded {
                        units_spent: *units_spent,
                    });
                }
            }

            if !anchored && !no_opt {
                if let Some(fb) = code.study.first_byte {
                    let scan_end = self.scan_limit.saturating_add(1).min(subject.len());
                    if self.attempt_start >= scan_end {
                        return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                    }
                    let chunk_end = (self.attempt_start + SCAN_CHUNK_BYTES).min(scan_end);
                    *remaining -= 1;
                    *units_spent += 1;
                    if let Some(rel) = memchr::memchr(fb, &subject[self.attempt_start..chunk_end]) {
                        let cand = self.attempt_start + rel;
                        if !code.has_cr_or_lf
                            && matches!(
                                code.newline,
                                Newline::CrLf | Newline::AnyCrLf | Newline::Any
                            )
                            && cand > self.initial_start_offset
                            && subject[cand] == b'\n'
                            && subject[cand - 1] == b'\r'
                        {
                            self.attempt_start = cand + 1;
                            continue;
                        }
                        self.attempt_start = cand;
                    } else {
                        self.attempt_start = chunk_end;
                        if self.attempt_start >= scan_end {
                            return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                        }
                        continue;
                    }
                } else if code.study.startline || code.study.dotstar_startline {
                    let at_line_start = if self.attempt_start == self.initial_start_offset
                        && code.study.dotstar_startline
                    {
                        true
                    } else if self.attempt_start == 0 {
                        !self.options.contains(MatchOptions::NOTBOL)
                    } else {
                        self.attempt_start < subject.len()
                            && code.newline.ends_before(subject, self.attempt_start, utf)
                    };
                    if !at_line_start {
                        *remaining -= 1;
                        *units_spent += 1;
                        if !self.advance_attempt_start(code, subject, utf) {
                            return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                        }
                        continue;
                    }
                } else if let Some(bm) = code.study.start_bitmap
                    && self.attempt_start < subject.len()
                    && !bm.contains(subject[self.attempt_start])
                {
                    *remaining -= 1;
                    *units_spent += 1;
                    if !self.advance_attempt_start(code, subject, utf) {
                        return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                    }
                    continue;
                }
            }

            // Reset `match_calls` per top-level attempt (PCRE2 10.47 resets the
            // match_limit counter for each starting offset while `work_budget` stays
            // cumulative). Starting an attempt counts 1, and PCRE2 rejects `<= 1`.
            self.match_calls = 1;
            if self.match_calls >= self.effective_match_limit {
                self.phase = Phase::Finished;
                return PhaseOut::Done(Step::Error(MatchError::MatchLimit, *units_spent));
            }
            if self.effective_depth_limit == 0 {
                self.phase = Phase::Finished;
                return PhaseOut::Done(Step::Error(MatchError::DepthLimit, *units_spent));
            }
            if *remaining > 0 {
                *remaining -= 1;
                *units_spent += 1;
            }
            self.pc = 0;
            self.pos = self.attempt_start;
            self.keep_start = self.attempt_start;
            self.subject_start = 0;
            self.subject_end = subject.len();
            self.capture_depth = 0;
            self.active_repeat = None;
            self.frames.clear();
            self.undo_trail.clear();
            self.active_calls.clear();
            self.captures.fill(None);
            self.pending_starts.fill(None);
            self.progress_slots.fill(usize::MAX);
            self.counter_slots.fill(0);
            self.mark = None;
            self.skip_to_pos = None;
            self.phase = Phase::Backtrack;
            return PhaseOut::Continue;
        }
    }

    #[inline]
    fn advance_attempt_start(&mut self, code: &Code, subject: &[u8], utf: bool) -> bool {
        if self.attempt_start >= self.scan_limit || self.attempt_start >= subject.len() {
            return false;
        }
        // PCRE2 skips CRLF as an atomic 2-byte newline during bumpalong when CRLF is a
        // valid newline convention, unless the pattern contains an explicit CR or LF.
        if !code.has_cr_or_lf
            && matches!(
                code.newline,
                Newline::CrLf | Newline::AnyCrLf | Newline::Any
            )
            && subject[self.attempt_start] == b'\r'
            && subject.get(self.attempt_start + 1) == Some(&b'\n')
        {
            self.attempt_start += 2;
        } else if utf {
            if let Some((_, next)) = ucd::decode_utf8(subject, self.attempt_start) {
                self.attempt_start = next;
            } else {
                self.attempt_start += 1;
            }
        } else {
            self.attempt_start += 1;
        }
        self.attempt_start <= self.scan_limit
    }

    fn return_from_call(&mut self, call_frame_idx: usize, atomic: bool) -> Result<(), MatchError> {
        let Some(MatchFrame::Call {
            ret_pc, trail_len, ..
        }) = self.frames.get(call_frame_idx).copied()
        else {
            return Ok(());
        };

        if atomic || call_frame_idx + 1 == self.frames.len() {
            let cur_keep = self.keep_start;
            let cur_mark = self.mark;

            self.frames.truncate(call_frame_idx);
            self.active_calls.pop();
            // Unwinding the trail back to `call.trail_len` restores all captures, pending starts,
            // counters, and progress slots to their exact pre-call values in O(delta).
            self.unwind_trail(trail_len as usize);

            // Preserve `\K` and `(*MARK)` effects from the successful subroutine.
            if cur_keep != self.keep_start {
                self.push_undo_checked(UndoEntry::KeepStart(self.keep_start))?;
                self.keep_start = cur_keep;
            }
            if cur_mark != self.mark {
                self.push_undo_checked(UndoEntry::Mark(self.mark))?;
                self.mark = cur_mark;
            }
            self.pc = ret_pc;
            return Ok(());
        }

        // Non-atomic subroutine return (PCRE2 10.30+): preserve the subroutine's internal
        // backtrack choices so later failure in the caller can re-enter the subroutine,
        // while restoring pre-call captures/counters/progress via reversible undo entries.
        let return_trail_len = self.undo_trail.len();
        for i in (trail_len as usize..return_trail_len).rev() {
            match self.undo_trail[i] {
                UndoEntry::Capture { group, prev } => {
                    let g = group as usize;
                    let cur = self.captures[g];
                    self.push_undo_checked(UndoEntry::Capture { group, prev: cur })?;
                    self.captures[g] = prev;
                }
                UndoEntry::PendingStart { group, prev } => {
                    let g = group as usize;
                    let cur = self.pending_starts[g];
                    self.push_undo_checked(UndoEntry::PendingStart { group, prev: cur })?;
                    self.pending_starts[g] = prev;
                }
                UndoEntry::Progress { slot, prev } => {
                    let s = slot as usize;
                    let cur = self.progress_slots[s];
                    self.push_undo_checked(UndoEntry::Progress { slot, prev: cur })?;
                    self.progress_slots[s] = prev;
                }
                UndoEntry::Counter { slot, prev } => {
                    let s = slot as usize;
                    let cur = self.counter_slots[s];
                    self.push_undo_checked(UndoEntry::Counter { slot, prev: cur })?;
                    self.counter_slots[s] = prev;
                }
                UndoEntry::KeepStart(_) | UndoEntry::Mark(_) => {}
                UndoEntry::CaptureDepth(prev) => {
                    let cur = self.capture_depth;
                    self.push_undo_checked(UndoEntry::CaptureDepth(cur))?;
                    self.capture_depth = prev;
                }
            }
        }
        self.active_calls.pop();
        if let MatchFrame::Call { ref mut exited, .. } = self.frames[call_frame_idx] {
            *exited = true;
        }
        self.push_frame_checked(MatchFrame::ReenterCall {
            frame_idx: call_frame_idx,
            return_trail_len: return_trail_len as u32,
        })?;
        self.pc = ret_pc;
        Ok(())
    }

    fn step_backtrack(
        &mut self,
        code: &Code,
        subject: &[u8],
        remaining: &mut u32,
        units_spent: &mut u32,
    ) -> PhaseOut {
        let utf = code.is_utf();
        let anchored = code.study.anchored || self.options.contains(MatchOptions::ANCHORED);

        loop {
            if *remaining == 0 {
                return PhaseOut::Done(Step::Yielded {
                    units_spent: *units_spent,
                });
            }
            *remaining -= 1;
            *units_spent += 1;

            let sub = &subject[..self.subject_end.min(subject.len())];
            let Some(&insn) = code.insns.get(self.pc as usize) else {
                self.phase = Phase::Finished;
                return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
            };
            let mut failed = false;

            match insn {
                Insn::Match => {
                    // If inside a whole-pattern recursion `(?R)` / `(?0)`, return from that call.
                    if self.active_calls.last().is_some_and(|c| c.group == 0) {
                        if let Some(call_idx) = self.frames.iter().rposition(|f| {
                            matches!(
                                f,
                                MatchFrame::Call {
                                    group: 0,
                                    exited: false,
                                    ..
                                }
                            )
                        }) {
                            if let Err(err) = self.return_from_call(call_idx, false) {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                        } else {
                            self.active_calls.pop();
                            failed = true;
                        }
                    } else {
                        let is_empty = self.pos <= self.keep_start;
                        let reject = is_empty
                            && (self.effective_notempty
                                || (self.effective_notempty_atstart
                                    && self.attempt_start == self.initial_start_offset));
                        if reject {
                            failed = true;
                        } else {
                            let end = self.pos.max(self.keep_start);
                            self.captures[0] = Some((self.keep_start, end));
                            return PhaseOut::Done(self.finish_match(code, *units_spent));
                        }
                    }
                }
                Insn::Jump(target) => {
                    self.pc = target;
                }
                Insn::Split { first, second } => {
                    if let Err(err) = self.push_frame_checked(MatchFrame::Choice {
                        pc: second,
                        pos: self.pos,
                        trail_len: self.undo_trail.len() as u32,
                    }) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.pc = first;
                }
                Insn::AltSplit { first, second } => {
                    if let Err(err) = self.push_frame_checked(MatchFrame::AltChoice {
                        pc: second,
                        pos: self.pos,
                        trail_len: self.undo_trail.len() as u32,
                    }) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.pc = first;
                }
                Insn::AltEnd => {
                    if let Err(err) = self.push_frame_checked(MatchFrame::AltEnd) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.pc += 1;
                }
                Insn::LiteralBytes { offset, len } => {
                    let lit = &code.literals[offset as usize..(offset + len) as usize];
                    if sub.get(self.pos..self.pos + lit.len()) == Some(lit) {
                        self.pos += lit.len();
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::LiteralChar {
                    cp,
                    caseless,
                    restrict,
                    turkish,
                } => {
                    if let Some((subj_cp, next)) = read_char(sub, self.pos, utf) {
                        let ok = if caseless {
                            ucd::caseless_eq(subj_cp, cp, utf, restrict, turkish)
                        } else {
                            subj_cp == cp
                        };
                        if ok {
                            self.pos = next;
                            self.pc += 1;
                        } else {
                            failed = true;
                        }
                    } else {
                        failed = true;
                    }
                }
                Insn::Dot { dotall } => {
                    if self.pos >= self.subject_end
                        || (!dotall && code.newline.match_at(sub, self.pos, utf).is_some())
                    {
                        failed = true;
                    } else if let Some((_, next)) = read_char(sub, self.pos, utf) {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::NotNewline => {
                    if self.pos >= self.subject_end
                        || code.newline.match_at(sub, self.pos, utf).is_some()
                    {
                        failed = true;
                    } else if let Some((_, next)) = read_char(sub, self.pos, utf) {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::AnyByte => {
                    if self.pos < self.subject_end {
                        self.pos += 1;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::AnyNewline => {
                    if let Some(len) = code.bsr.match_at(sub, self.pos, utf) {
                        self.pos += len;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::ExtGrapheme => {
                    if let Some(next) = ucd::match_grapheme_cluster(sub, self.pos, utf) {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::Bitset { idx } => {
                    if let Some(&b) = sub.get(self.pos)
                        && code.bitsets[idx as usize].contains(b)
                    {
                        self.pos += 1;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::XClass { idx } => {
                    if let Some((cp, next)) = read_char(sub, self.pos, utf)
                        && code.xclasses[idx as usize].matches(cp)
                    {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::ExtClass { idx } => {
                    if let Some((cp, next)) = read_char(sub, self.pos, utf)
                        && code.ext_classes[idx as usize].matches(cp, &code.xclasses)
                    {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::Anchor(kind) => {
                    if self.eval_anchor(kind, code, sub, utf) {
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::KeepStart => {
                    let prev = self.keep_start;
                    if prev != self.pos {
                        if let Err(err) = self.push_undo_checked(UndoEntry::KeepStart(prev)) {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.keep_start = self.pos;
                    }
                    self.pc += 1;
                }
                Insn::SaveStart(group) => {
                    let idx = group as usize;
                    if group > 0 {
                        let prev_depth = self.capture_depth;
                        let next_depth = prev_depth.saturating_add(1);
                        if 1usize
                            .saturating_add(self.frames.len())
                            .saturating_add(next_depth)
                            >= self.effective_depth_limit
                        {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(
                                MatchError::DepthLimit,
                                *units_spent,
                            ));
                        }
                        if let Err(err) =
                            self.push_undo_checked(UndoEntry::CaptureDepth(prev_depth))
                        {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.capture_depth = next_depth;
                    }
                    let prev = self.pending_starts[idx];
                    if let Err(err) =
                        self.push_undo_checked(UndoEntry::PendingStart { group, prev })
                    {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.pending_starts[idx] = Some(self.pos);
                    self.pc += 1;
                }
                Insn::SaveEnd(group) => {
                    let idx = group as usize;
                    if group > 0 {
                        let prev_depth = self.capture_depth;
                        if prev_depth > 0 {
                            if let Err(err) =
                                self.push_undo_checked(UndoEntry::CaptureDepth(prev_depth))
                            {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.capture_depth = prev_depth - 1;
                        }
                    }
                    let start = self.pending_starts[idx].unwrap_or(self.pos);
                    let prev = self.captures[idx];
                    if let Err(err) = self.push_undo_checked(UndoEntry::Capture { group, prev }) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.captures[idx] = Some((start, self.pos.max(start)));
                    self.pc += 1;
                }
                Insn::GroupReturn(group) => {
                    if self.active_calls.last().is_some_and(|c| c.group == group) {
                        if let Some(call_idx) = self.frames.iter().rposition(|f| {
                            matches!(
                                f,
                                MatchFrame::Call {
                                    group: g,
                                    exited: false,
                                    ..
                                } if *g == group
                            )
                        }) {
                            if let Err(err) = self.return_from_call(call_idx, false) {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                        } else {
                            self.active_calls.pop();
                            failed = true;
                        }
                    } else {
                        self.pc += 1;
                    }
                }
                Insn::Call { group } => {
                    // Zero-consumption recursion cycle detection: allow entering a
                    // subroutine once at the same position (e.g. `(?(R)a+|(?R)b)`),
                    // and reject a second entry to the same group without consuming input.
                    let is_zero_loop = self
                        .active_calls
                        .iter()
                        .any(|c| c.group == group && c.entry_pos == self.pos);
                    if is_zero_loop {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(MatchError::RecurseLoop, *units_spent));
                    }
                    let ret_pc = self.pc + 1;
                    if let Err(err) = self.push_frame_checked(MatchFrame::Call {
                        group,
                        entry_pos: self.pos,
                        ret_pc,
                        trail_len: self.undo_trail.len() as u32,
                        exited: false,
                    }) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.active_calls.push(ActiveCall {
                        group,
                        entry_pos: self.pos,
                    });
                    self.pc = code.group_entry_pcs[group as usize];
                }
                Insn::Backref {
                    group,
                    caseless,
                    restrict,
                    turkish,
                } => {
                    if let Some((s, e)) = self.captures[group as usize]
                        && let Some(needle) = subject.get(s..e)
                    {
                        if let Some(next) = match_backref_slice(
                            sub, self.pos, needle, utf, caseless, restrict, turkish,
                        ) {
                            self.pos = next;
                            self.pc += 1;
                        } else {
                            failed = true;
                        }
                    } else {
                        failed = true;
                    }
                }
                Insn::BackrefNamed {
                    name_id,
                    caseless,
                    restrict,
                    turkish,
                } => {
                    let cap = code.named_groups[name_id as usize]
                        .iter()
                        .find_map(|&g| self.captures[g as usize]);
                    if let Some((s, e)) = cap
                        && let Some(needle) = subject.get(s..e)
                    {
                        if let Some(next) = match_backref_slice(
                            sub, self.pos, needle, utf, caseless, restrict, turkish,
                        ) {
                            self.pos = next;
                            self.pc += 1;
                        } else {
                            failed = true;
                        }
                    } else {
                        failed = true;
                    }
                }
                Insn::AtomicStart => {
                    if let Err(err) = self.push_frame_checked(MatchFrame::AtomicMark) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.pc += 1;
                }
                Insn::AtomicEnd => {
                    // Only pop up to an `AtomicMark` in the current Call/Lookaround/ScanSub
                    // scope so unmatched `AtomicEnd` in untrusted IR cannot desync frames.
                    let mut mark_idx = None;
                    for (i, frame) in self.frames.iter().enumerate().rev() {
                        match frame {
                            MatchFrame::AtomicMark => {
                                mark_idx = Some(i);
                                break;
                            }
                            MatchFrame::Call { exited: false, .. }
                            | MatchFrame::Lookaround { exited: false, .. }
                            | MatchFrame::ScanSub { .. } => break,
                            _ => {}
                        }
                    }
                    if let Some(idx) = mark_idx {
                        self.frames.truncate(idx);
                    }
                    self.pc += 1;
                }
                Insn::LookaroundStart {
                    positive,
                    behind,
                    atomic,
                    after,
                } => {
                    if let Err(err) = self.push_frame_checked(MatchFrame::Lookaround {
                        positive,
                        behind,
                        atomic,
                        exited: false,
                        saved_pos: self.pos,
                        yes_pc: after,
                        no_pc: None,
                        trail_len: self.undo_trail.len() as u32,
                    }) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.pc += 1;
                }
                Insn::CondAssertStart {
                    positive,
                    behind,
                    atomic,
                    yes_pc,
                    no_pc,
                } => {
                    if let Err(err) = self.push_frame_checked(MatchFrame::Lookaround {
                        positive,
                        behind,
                        atomic,
                        exited: false,
                        saved_pos: self.pos,
                        yes_pc,
                        no_pc: Some(no_pc),
                        trail_len: self.undo_trail.len() as u32,
                    }) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.pc += 1;
                }
                Insn::StepBack {
                    min_chars,
                    max_chars,
                } => {
                    let saved_pos = self.pos;
                    let mut chosen: Option<(u16, usize)> = None;
                    let mut k = max_chars;
                    loop {
                        if let Some(stepped) = ucd::step_back_chars(sub, saved_pos, k as usize, utf)
                            && stepped >= self.subject_start
                        {
                            chosen = Some((k, stepped));
                            break;
                        }
                        if k == min_chars {
                            break;
                        }
                        k -= 1;
                    }
                    if let Some((used_k, stepped)) = chosen {
                        if used_k > min_chars
                            && let Err(err) = self.push_frame_checked(MatchFrame::StepBackChoice {
                                next_k: used_k - 1,
                                min_k: min_chars,
                                saved_pos,
                                body_pc: self.pc + 1,
                                trail_len: self.undo_trail.len() as u32,
                            })
                        {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.pos = stepped;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::LookaroundEnd => {
                    if let Some(lb_idx) = self
                        .frames
                        .iter()
                        .rposition(|f| matches!(f, MatchFrame::Lookaround { exited: false, .. }))
                        && let MatchFrame::Lookaround {
                            positive,
                            behind,
                            atomic,
                            saved_pos,
                            yes_pc,
                            no_pc,
                            trail_len,
                            ..
                        } = self.frames[lb_idx]
                    {
                        if behind && self.pos != saved_pos {
                            failed = true;
                        } else if positive && !atomic {
                            if let MatchFrame::Lookaround { ref mut exited, .. } =
                                self.frames[lb_idx]
                            {
                                *exited = true;
                            }
                            if let Err(err) =
                                self.push_frame_checked(MatchFrame::ReenterLookaround {
                                    frame_idx: lb_idx,
                                })
                            {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.pos = saved_pos;
                            self.pc = yes_pc;
                        } else {
                            self.frames.truncate(lb_idx);
                            self.pos = saved_pos;
                            if positive {
                                self.pc = yes_pc;
                            } else if let Some(npc) = no_pc {
                                // Negative conditional assertion `(?(?!...)yes|no)` whose body
                                // matched: preserve captures made inside the condition body when
                                // taking the `no` branch (matches PCRE2 10.47).
                                self.pc = npc;
                            } else {
                                self.unwind_trail(trail_len as usize);
                                failed = true;
                            }
                        }
                    } else {
                        failed = true;
                    }
                }
                Insn::CondGroup {
                    group,
                    yes_pc,
                    no_pc,
                } => {
                    self.pc = if self.captures[group as usize].is_some() {
                        yes_pc
                    } else {
                        no_pc
                    };
                }
                Insn::CondNamed {
                    name_id,
                    yes_pc,
                    no_pc,
                } => {
                    let any_set = code.named_groups[name_id as usize]
                        .iter()
                        .any(|&g| self.captures[g as usize].is_some());
                    self.pc = if any_set { yes_pc } else { no_pc };
                }
                Insn::CondInRecursion {
                    group,
                    yes_pc,
                    no_pc,
                } => {
                    let hit = if group == 0 {
                        !self.active_calls.is_empty()
                    } else {
                        self.active_calls.last().is_some_and(|c| c.group == group)
                    };
                    self.pc = if hit { yes_pc } else { no_pc };
                }
                Insn::CondInRecursionNamed {
                    name_id,
                    yes_pc,
                    no_pc,
                } => {
                    let hit = self
                        .active_calls
                        .last()
                        .is_some_and(|c| code.named_groups[name_id as usize].contains(&c.group));
                    self.pc = if hit { yes_pc } else { no_pc };
                }
                Insn::Verb { op, mark } => {
                    if let Some(mid) = mark {
                        let prev = self.mark;
                        if let Err(err) = self.push_undo_checked(UndoEntry::Mark(prev)) {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.mark = Some(mid);
                        self.nomatch_mark = Some(mid);
                    }
                    match op {
                        VerbOp::Mark(mid) => {
                            if let Err(err) = self.push_frame_checked(MatchFrame::MarkPos {
                                mark_id: mid,
                                pos: self.pos,
                            }) {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.pc += 1;
                        }
                        VerbOp::Fail => {
                            failed = true;
                        }
                        VerbOp::Accept => {
                            // Find innermost enclosing boundary: Call, active Lookaround, or ScanSub.
                            let boundary = self.frames.iter().rposition(|f| {
                                matches!(
                                    f,
                                    MatchFrame::Call { exited: false, .. }
                                        | MatchFrame::Lookaround { exited: false, .. }
                                        | MatchFrame::ScanSub { .. }
                                )
                            });
                            match boundary {
                                Some(idx) => match self.frames[idx] {
                                    MatchFrame::Call { .. } => {
                                        if let Err(err) = self.return_from_call(idx, true) {
                                            self.phase = Phase::Finished;
                                            return PhaseOut::Done(Step::Error(err, *units_spent));
                                        }
                                    }
                                    MatchFrame::Lookaround {
                                        positive,
                                        saved_pos,
                                        yes_pc,
                                        no_pc,
                                        trail_len,
                                        ..
                                    } => {
                                        self.frames.truncate(idx);
                                        if positive || no_pc.is_some() {
                                            // Close capturing groups opened inside the lookaround
                                            // (since `trail_len`) before exiting via `(*ACCEPT)`,
                                            // leaving outer open groups intact.
                                            let inner_groups: Vec<usize> = self.undo_trail
                                                [trail_len as usize..]
                                                .iter()
                                                .filter_map(|e| match *e {
                                                    UndoEntry::PendingStart { group, .. } => {
                                                        Some(group as usize)
                                                    }
                                                    _ => None,
                                                })
                                                .collect();
                                            for g in inner_groups {
                                                if let Some(start) = self.pending_starts[g].take() {
                                                    if g > 0 && self.capture_depth > 0 {
                                                        let prev_depth = self.capture_depth;
                                                        if let Err(err) = self.push_undo_checked(
                                                            UndoEntry::CaptureDepth(prev_depth),
                                                        ) {
                                                            self.phase = Phase::Finished;
                                                            return PhaseOut::Done(Step::Error(
                                                                err,
                                                                *units_spent,
                                                            ));
                                                        }
                                                        self.capture_depth = prev_depth - 1;
                                                    }
                                                    if let Err(err) = self.push_undo_checked(
                                                        UndoEntry::PendingStart {
                                                            group: g as u32,
                                                            prev: Some(start),
                                                        },
                                                    ) {
                                                        self.phase = Phase::Finished;
                                                        return PhaseOut::Done(Step::Error(
                                                            err,
                                                            *units_spent,
                                                        ));
                                                    }
                                                    let prev_cap = self.captures[g];
                                                    if let Err(err) =
                                                        self.push_undo_checked(UndoEntry::Capture {
                                                            group: g as u32,
                                                            prev: prev_cap,
                                                        })
                                                    {
                                                        self.phase = Phase::Finished;
                                                        return PhaseOut::Done(Step::Error(
                                                            err,
                                                            *units_spent,
                                                        ));
                                                    }
                                                    self.captures[g] =
                                                        Some((start, self.pos.max(start)));
                                                }
                                            }
                                            self.pos = saved_pos;
                                            if positive {
                                                self.pc = yes_pc;
                                            } else if let Some(npc) = no_pc {
                                                self.pc = npc;
                                            } else {
                                                failed = true;
                                            }
                                        } else {
                                            self.pos = saved_pos;
                                            self.unwind_trail(trail_len as usize);
                                            failed = true;
                                        }
                                    }
                                    MatchFrame::ScanSub {
                                        saved_pos,
                                        saved_sub_start,
                                        saved_sub_end,
                                        after,
                                        ..
                                    } => {
                                        self.frames.truncate(idx);
                                        self.pos = saved_pos;
                                        self.subject_start = saved_sub_start;
                                        self.subject_end = saved_sub_end;
                                        self.pc = after;
                                    }
                                    _ => {
                                        failed = true;
                                    }
                                },
                                None => {
                                    let is_empty = self.pos <= self.keep_start;
                                    let reject = is_empty
                                        && (self.effective_notempty
                                            || (self.effective_notempty_atstart
                                                && self.attempt_start
                                                    == self.initial_start_offset));
                                    if reject {
                                        failed = true;
                                    } else {
                                        // In PCRE2, `(*ACCEPT)` closes all currently open
                                        // capturing groups at the current subject position.
                                        for g in 1..self.pending_starts.len() {
                                            if let Some(start) = self.pending_starts[g].take() {
                                                self.captures[g] =
                                                    Some((start, self.pos.max(start)));
                                            }
                                        }
                                        self.captures[0] =
                                            Some((self.keep_start, self.pos.max(self.keep_start)));
                                        return PhaseOut::Done(
                                            self.finish_match(code, *units_spent),
                                        );
                                    }
                                }
                            }
                        }
                        VerbOp::Prune => {
                            if let Err(err) = self.push_frame_checked(MatchFrame::Verb {
                                op: VerbFrameOp::Prune,
                            }) {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.pc += 1;
                        }
                        VerbOp::Skip => {
                            if let Err(err) = self.push_frame_checked(MatchFrame::Verb {
                                op: VerbFrameOp::Skip(self.pos),
                            }) {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.pc += 1;
                        }
                        VerbOp::SkipMark(target_mid) => {
                            let mut found_pos = None;
                            let mut idx = self.frames.len();
                            while idx > 0 {
                                idx -= 1;
                                match self.frames[idx] {
                                    MatchFrame::MarkPos { mark_id, pos }
                                        if mark_id == target_mid =>
                                    {
                                        found_pos = Some(pos);
                                        break;
                                    }
                                    MatchFrame::ReenterCall { frame_idx, .. }
                                    | MatchFrame::ReenterLookaround { frame_idx } => {
                                        idx = frame_idx;
                                    }
                                    MatchFrame::Call { exited: false, .. }
                                    | MatchFrame::Lookaround { exited: false, .. }
                                    | MatchFrame::ScanSub { .. } => {
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(mpos) = found_pos
                                && let Err(err) = self.push_frame_checked(MatchFrame::Verb {
                                    op: VerbFrameOp::Skip(mpos),
                                })
                            {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.pc += 1;
                        }
                        VerbOp::Then => {
                            if let Err(err) = self.push_frame_checked(MatchFrame::Verb {
                                op: VerbFrameOp::Then,
                            }) {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.pc += 1;
                        }
                        VerbOp::Commit => {
                            if let Err(err) = self.push_frame_checked(MatchFrame::Verb {
                                op: VerbFrameOp::Commit,
                            }) {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.pc += 1;
                        }
                    }
                }
                Insn::CheckScriptRun { start_slot } => {
                    let start_pos = self.progress_slots[start_slot as usize];
                    if start_pos <= self.pos
                        && ucd::is_valid_script_run(sub, start_pos, self.pos, utf)
                    {
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::ScanSubStart { list_id, after } => {
                    let found = code.scan_lists[list_id as usize]
                        .iter()
                        .find_map(|&g| self.captures[g as usize]);
                    if let Some((cap_s, cap_e)) = found {
                        if let Err(err) = self.push_frame_checked(MatchFrame::ScanSub {
                            saved_pos: self.pos,
                            saved_sub_start: self.subject_start,
                            saved_sub_end: self.subject_end,
                            after,
                            trail_len: self.undo_trail.len() as u32,
                        }) {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.subject_start = cap_s;
                        self.subject_end = cap_e;
                        self.pos = cap_s;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::ScanSubEnd => {
                    if let Some(idx) = self
                        .frames
                        .iter()
                        .rposition(|f| matches!(f, MatchFrame::ScanSub { .. }))
                        && let MatchFrame::ScanSub {
                            saved_pos,
                            saved_sub_start,
                            saved_sub_end,
                            after,
                            ..
                        } = self.frames[idx]
                    {
                        self.frames.truncate(idx);
                        self.pos = saved_pos;
                        self.subject_start = saved_sub_start;
                        self.subject_end = saved_sub_end;
                        self.pc = after;
                    } else {
                        failed = true;
                    }
                }
                Insn::SaveProgress { slot } => {
                    let prev = self.progress_slots[slot as usize];
                    if let Err(err) = self.push_undo_checked(UndoEntry::Progress { slot, prev }) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.progress_slots[slot as usize] = self.pos;
                    self.pc += 1;
                }
                Insn::CheckProgressOrExit { slot, exit_pc } => {
                    if self.pos == self.progress_slots[slot as usize] {
                        self.pc = exit_pc;
                    } else {
                        self.pc += 1;
                    }
                }
                Insn::CounterInit { slot } => {
                    let prev = self.counter_slots[slot as usize];
                    if let Err(err) = self.push_undo_checked(UndoEntry::Counter { slot, prev }) {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    self.counter_slots[slot as usize] = 0;
                    self.pc += 1;
                }
                Insn::CounterLoopTail {
                    slot,
                    min,
                    max,
                    body_pc,
                    greedy,
                    progress_slot,
                } => {
                    let prev = self.counter_slots[slot as usize];
                    if let Some(next) = prev.checked_add(1) {
                        if next < min {
                            if let Err(err) =
                                self.push_undo_checked(UndoEntry::Counter { slot, prev })
                            {
                                self.phase = Phase::Finished;
                                return PhaseOut::Done(Step::Error(err, *units_spent));
                            }
                            self.counter_slots[slot as usize] = next;
                            if body_pc <= self.pc {
                                self.match_calls = self.match_calls.saturating_add(1);
                                if self.match_calls > self.effective_match_limit {
                                    self.phase = Phase::Finished;
                                    return PhaseOut::Done(Step::Error(
                                        MatchError::MatchLimit,
                                        *units_spent,
                                    ));
                                }
                            }
                            self.pc = body_pc;
                        } else if max.is_some_and(|mx| next >= mx)
                            || progress_slot
                                .is_some_and(|ps| self.pos == self.progress_slots[ps as usize])
                        {
                            self.pc += 1;
                        } else {
                            let after_pc = self.pc + 1;
                            // For unbounded `{min,}`, cap the stored counter at `min` so long
                            // subjects never overflow `u32` or record redundant counter undos.
                            let stored = if max.is_none() { next.min(min) } else { next };
                            if greedy {
                                if let Err(err) = self.push_frame_checked(MatchFrame::Choice {
                                    pc: after_pc,
                                    pos: self.pos,
                                    trail_len: self.undo_trail.len() as u32,
                                }) {
                                    self.phase = Phase::Finished;
                                    return PhaseOut::Done(Step::Error(err, *units_spent));
                                }
                                if stored != prev {
                                    if let Err(err) =
                                        self.push_undo_checked(UndoEntry::Counter { slot, prev })
                                    {
                                        self.phase = Phase::Finished;
                                        return PhaseOut::Done(Step::Error(err, *units_spent));
                                    }
                                    self.counter_slots[slot as usize] = stored;
                                }
                                self.pc = body_pc;
                            } else {
                                if stored != prev {
                                    if let Err(err) =
                                        self.push_undo_checked(UndoEntry::Counter { slot, prev })
                                    {
                                        self.phase = Phase::Finished;
                                        return PhaseOut::Done(Step::Error(err, *units_spent));
                                    }
                                    self.counter_slots[slot as usize] = stored;
                                }
                                if let Err(err) = self.push_frame_checked(MatchFrame::Choice {
                                    pc: body_pc,
                                    pos: self.pos,
                                    trail_len: self.undo_trail.len() as u32,
                                }) {
                                    self.phase = Phase::Finished;
                                    return PhaseOut::Done(Step::Error(err, *units_spent));
                                }
                                self.pc = after_pc;
                            }
                        }
                    } else {
                        failed = true;
                    }
                }
                Insn::CounterOptSplit {
                    slot,
                    max_extra,
                    body_pc,
                    after_pc,
                    greedy,
                } => {
                    let cur = self.counter_slots[slot as usize];
                    if cur >= max_extra {
                        self.pc = after_pc;
                    } else if greedy {
                        if let Err(err) = self.push_frame_checked(MatchFrame::Choice {
                            pc: after_pc,
                            pos: self.pos,
                            trail_len: self.undo_trail.len() as u32,
                        }) {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        if let Err(err) =
                            self.push_undo_checked(UndoEntry::Counter { slot, prev: cur })
                        {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.counter_slots[slot as usize] = cur + 1;
                        self.pc = body_pc;
                    } else {
                        if let Err(err) =
                            self.push_undo_checked(UndoEntry::Counter { slot, prev: cur })
                        {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.counter_slots[slot as usize] = cur + 1;
                        if let Err(err) = self.push_frame_checked(MatchFrame::Choice {
                            pc: body_pc,
                            pos: self.pos,
                            trail_len: self.undo_trail.len() as u32,
                        }) {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.pc = after_pc;
                    }
                }
                Insn::RepeatByte {
                    byte,
                    min,
                    max,
                    mode,
                } => {
                    match self.exec_fast_repeat(sub, min, max, mode, remaining, units_spent, |b| {
                        b == byte
                    }) {
                        FastRepeatOut::Done => self.pc += 1,
                        FastRepeatOut::Failed => failed = true,
                        FastRepeatOut::Yielded => {
                            return PhaseOut::Done(Step::Yielded {
                                units_spent: *units_spent,
                            });
                        }
                        FastRepeatOut::Error(err) => {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                    }
                }
                Insn::RepeatBitset {
                    idx,
                    min,
                    max,
                    mode,
                } => {
                    let bs = code.bitsets[idx as usize];
                    match self.exec_fast_repeat(sub, min, max, mode, remaining, units_spent, |b| {
                        bs.contains(b)
                    }) {
                        FastRepeatOut::Done => self.pc += 1,
                        FastRepeatOut::Failed => failed = true,
                        FastRepeatOut::Yielded => {
                            return PhaseOut::Done(Step::Yielded {
                                units_spent: *units_spent,
                            });
                        }
                        FastRepeatOut::Error(err) => {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                    }
                }
                Insn::RepeatBackRef {
                    group,
                    min,
                    max,
                    mode,
                } => {
                    match self.exec_repeat_backref(
                        subject,
                        sub,
                        group,
                        min,
                        max,
                        mode,
                        remaining,
                        units_spent,
                    ) {
                        FastRepeatOut::Done => self.pc += 1,
                        FastRepeatOut::Failed => failed = true,
                        FastRepeatOut::Yielded => {
                            return PhaseOut::Done(Step::Yielded {
                                units_spent: *units_spent,
                            });
                        }
                        FastRepeatOut::Error(err) => {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                    }
                }
            }

            if failed {
                match self.backtrack(code, subject, utf) {
                    BacktrackOutcome::Resumed => {}
                    BacktrackOutcome::Error(err) => {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    BacktrackOutcome::Exhausted => {
                        if anchored || self.commit_abort {
                            return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                        }
                        if let Some(skip_pos) = self.skip_to_pos.take()
                            && skip_pos > self.attempt_start
                        {
                            self.attempt_start = skip_pos;
                            if self.attempt_start > self.scan_limit {
                                return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                            }
                        } else if !self.advance_attempt_start(code, subject, utf) {
                            return PhaseOut::Done(self.finish_nomatch(code, *units_spent));
                        }
                        self.phase = Phase::ScanStart;
                        return PhaseOut::Continue;
                    }
                }
            }
        }
    }

    #[inline]
    fn push_undo_checked(&mut self, entry: UndoEntry) -> Result<(), MatchError> {
        let prev_cap = self.undo_trail.capacity();
        self.undo_trail.push(entry);
        if self.undo_trail.capacity() != prev_cap
            && self.frame_bytes() > self.effective_heap_limit_bytes
        {
            return Err(MatchError::HeapLimit);
        }
        Ok(())
    }

    fn push_frame_checked(&mut self, frame: MatchFrame) -> Result<(), MatchError> {
        self.match_calls = self.match_calls.saturating_add(1);
        if self.match_calls > self.effective_match_limit {
            return Err(MatchError::MatchLimit);
        }
        if self.frames.len().saturating_add(self.capture_depth) >= self.effective_depth_limit {
            return Err(MatchError::DepthLimit);
        }
        self.frames.push(frame);
        if self.frame_bytes() > self.effective_heap_limit_bytes {
            return Err(MatchError::HeapLimit);
        }
        Ok(())
    }

    fn unwind_trail(&mut self, target_len: usize) {
        while self.undo_trail.len() > target_len {
            let Some(entry) = self.undo_trail.pop() else {
                break;
            };
            match entry {
                UndoEntry::Capture { group, prev } => {
                    self.captures[group as usize] = prev;
                }
                UndoEntry::PendingStart { group, prev } => {
                    self.pending_starts[group as usize] = prev;
                }
                UndoEntry::KeepStart(prev) => {
                    self.keep_start = prev;
                }
                UndoEntry::Progress { slot, prev } => {
                    self.progress_slots[slot as usize] = prev;
                }
                UndoEntry::Counter { slot, prev } => {
                    self.counter_slots[slot as usize] = prev;
                }
                UndoEntry::Mark(prev) => {
                    self.mark = prev;
                }
                UndoEntry::CaptureDepth(prev) => {
                    self.capture_depth = prev;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_fast_repeat(
        &mut self,
        sub: &[u8],
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
        remaining: &mut u32,
        units_spent: &mut u32,
        pred: impl Fn(u8) -> bool,
    ) -> FastRepeatOut {
        let mut ar = self.active_repeat.unwrap_or(ActiveRepeat {
            start_pos: self.pos,
            count: 0,
        });
        let mut first_step_paid = true;

        // Phase 1: mandatory `min` matches.
        while ar.count < min {
            if !first_step_paid {
                if *remaining == 0 {
                    self.active_repeat = Some(ar);
                    return FastRepeatOut::Yielded;
                }
                *remaining -= 1;
                *units_spent += 1;
            }
            first_step_paid = false;
            if let Some(&b) = sub.get(self.pos)
                && pred(b)
            {
                self.pos += 1;
                ar.count += 1;
            } else {
                self.active_repeat = None;
                return FastRepeatOut::Failed;
            }
        }

        // Phase 2: optional matches according to `mode`.
        match mode {
            RepeatMode::Possessive => {
                while max.is_none_or(|m| ar.count < m) {
                    if !first_step_paid {
                        if *remaining == 0 {
                            self.active_repeat = Some(ar);
                            return FastRepeatOut::Yielded;
                        }
                        *remaining -= 1;
                        *units_spent += 1;
                    }
                    first_step_paid = false;
                    if let Some(&b) = sub.get(self.pos)
                        && pred(b)
                    {
                        self.pos += 1;
                        ar.count += 1;
                    } else {
                        break;
                    }
                }
                self.active_repeat = None;
                FastRepeatOut::Done
            }
            RepeatMode::Greedy => {
                while max.is_none_or(|m| ar.count < m) {
                    if !first_step_paid {
                        if *remaining == 0 {
                            self.active_repeat = Some(ar);
                            return FastRepeatOut::Yielded;
                        }
                        *remaining -= 1;
                        *units_spent += 1;
                    }
                    first_step_paid = false;
                    if let Some(&b) = sub.get(self.pos)
                        && pred(b)
                    {
                        self.pos += 1;
                        ar.count += 1;
                    } else {
                        break;
                    }
                }
                let min_pos = ar.start_pos + min as usize;
                self.active_repeat = None;
                if self.pos > min_pos
                    && let Err(err) = self.push_frame_checked(MatchFrame::RepeatGreedy {
                        pc: self.pc + 1,
                        min_pos,
                        cur_pos: self.pos,
                        step: 1,
                        trail_len: self.undo_trail.len() as u32,
                    })
                {
                    return FastRepeatOut::Error(err);
                }
                FastRepeatOut::Done
            }
            RepeatMode::Lazy => {
                self.active_repeat = None;
                if max.is_none_or(|m| ar.count < m)
                    && let Some(&b) = sub.get(self.pos)
                    && pred(b)
                    && let Err(err) = self.push_frame_checked(MatchFrame::RepeatLazy {
                        repeat_pc: self.pc,
                        next_pos: self.pos + 1,
                        next_count: ar.count + 1,
                        max,
                        trail_len: self.undo_trail.len() as u32,
                    })
                {
                    return FastRepeatOut::Error(err);
                }
                FastRepeatOut::Done
            }
        }
    }

    /// Execute an exact-byte backreference repeat (`\1+`, `\1*`, `\1{m,n}`) with O(1)
    /// backtrack frames while respecting `remaining` work budget per repetition.
    #[allow(clippy::too_many_arguments)]
    fn exec_repeat_backref(
        &mut self,
        subject: &[u8],
        sub: &[u8],
        group: u32,
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
        remaining: &mut u32,
        units_spent: &mut u32,
    ) -> FastRepeatOut {
        let Some((cap_start, cap_end)) = self.captures.get(group as usize).copied().flatten()
        else {
            self.active_repeat = None;
            return if min == 0 {
                FastRepeatOut::Done
            } else {
                FastRepeatOut::Failed
            };
        };
        let Some(needle) = subject.get(cap_start..cap_end) else {
            self.active_repeat = None;
            return FastRepeatOut::Failed;
        };
        let step = needle.len();
        if step == 0 {
            self.active_repeat = None;
            return FastRepeatOut::Done;
        }

        let ar = self.active_repeat.get_or_insert(ActiveRepeat {
            start_pos: self.pos,
            count: 0,
        });
        // `step_backtrack` already consumed 1 work unit for this instruction;
        // credit it to the first iteration so `work_budget == 1` always progresses.
        let mut first_step_paid = true;

        while ar.count < min {
            if !first_step_paid {
                if *remaining == 0 {
                    return FastRepeatOut::Yielded;
                }
                *remaining -= 1;
                *units_spent += 1;
            }
            first_step_paid = false;
            if sub.get(self.pos..self.pos + step) == Some(needle) {
                self.pos += step;
                ar.count += 1;
            } else {
                self.active_repeat = None;
                return FastRepeatOut::Failed;
            }
        }

        while max.is_none_or(|m| ar.count < m) {
            if !first_step_paid {
                if *remaining == 0 {
                    return FastRepeatOut::Yielded;
                }
                *remaining -= 1;
                *units_spent += 1;
            }
            first_step_paid = false;
            if sub.get(self.pos..self.pos + step) == Some(needle) {
                self.pos += step;
                ar.count += 1;
            } else {
                break;
            }
        }

        let min_pos = ar.start_pos + (min as usize).saturating_mul(step);
        self.active_repeat = None;
        if mode == RepeatMode::Greedy
            && self.pos > min_pos
            && let Err(err) = self.push_frame_checked(MatchFrame::RepeatGreedy {
                pc: self.pc + 1,
                min_pos,
                cur_pos: self.pos,
                step,
                trail_len: self.undo_trail.len() as u32,
            })
        {
            return FastRepeatOut::Error(err);
        }
        FastRepeatOut::Done
    }

    fn backtrack(&mut self, code: &Code, subject: &[u8], utf: bool) -> BacktrackOutcome {
        'backtrack: while let Some(frame) = self.frames.pop() {
            self.match_calls = self.match_calls.saturating_add(1);
            if self.match_calls > self.effective_match_limit {
                return BacktrackOutcome::Error(MatchError::MatchLimit);
            }
            match frame {
                MatchFrame::Choice { pc, pos, trail_len }
                | MatchFrame::AltChoice { pc, pos, trail_len } => {
                    self.unwind_trail(trail_len as usize);
                    self.pc = pc;
                    self.pos = pos;
                    return BacktrackOutcome::Resumed;
                }
                MatchFrame::AtomicMark | MatchFrame::AltEnd | MatchFrame::MarkPos { .. } => {}
                MatchFrame::ReenterLookaround { frame_idx } => {
                    if let Some(MatchFrame::Lookaround { exited, .. }) =
                        self.frames.get_mut(frame_idx)
                    {
                        *exited = false;
                    }
                }
                MatchFrame::Call {
                    exited: false,
                    trail_len,
                    ..
                } => {
                    self.active_calls.pop();
                    self.unwind_trail(trail_len as usize);
                }
                MatchFrame::Call { exited: true, .. } => {}
                MatchFrame::ReenterCall {
                    frame_idx,
                    return_trail_len,
                } => {
                    self.unwind_trail(return_trail_len as usize);
                    if let Some(MatchFrame::Call {
                        group,
                        entry_pos,
                        exited,
                        ..
                    }) = self.frames.get_mut(frame_idx)
                    {
                        *exited = false;
                        self.active_calls.push(ActiveCall {
                            group: *group,
                            entry_pos: *entry_pos,
                        });
                    }
                }
                MatchFrame::ScanSub {
                    saved_pos,
                    saved_sub_start,
                    saved_sub_end,
                    trail_len,
                    ..
                } => {
                    self.unwind_trail(trail_len as usize);
                    self.pos = saved_pos;
                    self.subject_start = saved_sub_start;
                    self.subject_end = saved_sub_end;
                }
                MatchFrame::Lookaround {
                    positive,
                    saved_pos,
                    yes_pc,
                    no_pc,
                    trail_len,
                    ..
                } => {
                    self.unwind_trail(trail_len as usize);
                    self.pos = saved_pos;
                    if positive {
                        if let Some(npc) = no_pc {
                            self.pc = npc;
                            return BacktrackOutcome::Resumed;
                        }
                    } else {
                        self.pc = yes_pc;
                        return BacktrackOutcome::Resumed;
                    }
                }
                MatchFrame::StepBackChoice {
                    next_k,
                    min_k,
                    saved_pos,
                    body_pc,
                    trail_len,
                } => {
                    self.unwind_trail(trail_len as usize);
                    let sub = &subject[..self.subject_end];
                    if let Some(stepped) =
                        ucd::step_back_chars(sub, saved_pos, next_k as usize, utf)
                        && stepped >= self.subject_start
                    {
                        if next_k > min_k
                            && let Err(err) = self.push_frame_checked(MatchFrame::StepBackChoice {
                                next_k: next_k - 1,
                                min_k,
                                saved_pos,
                                body_pc,
                                trail_len,
                            })
                        {
                            return BacktrackOutcome::Error(err);
                        }
                        self.pos = stepped;
                        self.pc = body_pc;
                        return BacktrackOutcome::Resumed;
                    }
                }
                MatchFrame::RepeatGreedy {
                    pc,
                    min_pos,
                    cur_pos,
                    step,
                    trail_len,
                } => {
                    self.unwind_trail(trail_len as usize);
                    let next_pos = cur_pos - step;
                    if next_pos > min_pos
                        && let Err(err) = self.push_frame_checked(MatchFrame::RepeatGreedy {
                            pc,
                            min_pos,
                            cur_pos: next_pos,
                            step,
                            trail_len,
                        })
                    {
                        return BacktrackOutcome::Error(err);
                    }
                    self.pos = next_pos;
                    self.pc = pc;
                    return BacktrackOutcome::Resumed;
                }
                MatchFrame::RepeatLazy {
                    repeat_pc,
                    next_pos,
                    next_count,
                    max,
                    trail_len,
                } => {
                    self.unwind_trail(trail_len as usize);
                    let sub = &subject[..self.subject_end];
                    if max.is_none_or(|m| next_count < m)
                        && let Some(&b) = sub.get(next_pos)
                    {
                        let matches_next = match code.insns[repeat_pc as usize] {
                            Insn::RepeatByte { byte, .. } => b == byte,
                            Insn::RepeatBitset { idx, .. } => {
                                code.bitsets[idx as usize].contains(b)
                            }
                            _ => false,
                        };
                        if matches_next
                            && let Err(err) = self.push_frame_checked(MatchFrame::RepeatLazy {
                                repeat_pc,
                                next_pos: next_pos + 1,
                                next_count: next_count + 1,
                                max,
                                trail_len,
                            })
                        {
                            return BacktrackOutcome::Error(err);
                        }
                    }
                    self.pos = next_pos;
                    self.pc = repeat_pc + 1;
                    return BacktrackOutcome::Resumed;
                }
                MatchFrame::Verb { op } => match op {
                    VerbFrameOp::Prune => {
                        if self.unwind_prune_or_skip() {
                            return BacktrackOutcome::Resumed;
                        }
                    }
                    VerbFrameOp::Skip(target_pos) => {
                        if self.unwind_prune_or_skip() {
                            return BacktrackOutcome::Resumed;
                        }
                        if self.frames.is_empty() {
                            self.skip_to_pos = Some(target_pos);
                            return BacktrackOutcome::Exhausted;
                        }
                    }
                    VerbFrameOp::Then => {
                        let mut closed_alts = 0u32;
                        while let Some(top) = self.frames.last().copied() {
                            match top {
                                MatchFrame::AltEnd => {
                                    self.frames.pop();
                                    closed_alts = closed_alts.saturating_add(1);
                                }
                                MatchFrame::AltChoice { pc, pos, trail_len } => {
                                    self.frames.pop();
                                    if closed_alts > 0 {
                                        closed_alts -= 1;
                                        continue;
                                    }
                                    self.unwind_trail(trail_len as usize);
                                    self.pc = pc;
                                    self.pos = pos;
                                    return BacktrackOutcome::Resumed;
                                }
                                MatchFrame::Lookaround { exited: false, .. }
                                | MatchFrame::Call { exited: false, .. }
                                | MatchFrame::ScanSub { .. } => {
                                    break;
                                }
                                MatchFrame::ReenterCall { frame_idx, .. } => {
                                    self.frames.truncate(frame_idx);
                                }
                                MatchFrame::ReenterLookaround { frame_idx } => {
                                    self.frames.truncate(frame_idx);
                                }
                                _ => {
                                    self.frames.pop();
                                }
                            }
                        }
                    }
                    VerbFrameOp::Commit => {
                        while let Some(top) = self.frames.pop() {
                            match top {
                                MatchFrame::Lookaround {
                                    exited: false,
                                    positive: false,
                                    saved_pos,
                                    yes_pc,
                                    trail_len,
                                    ..
                                } => {
                                    // Inside negative lookaround: cancel assertion without aborting ScanStart.
                                    self.unwind_trail(trail_len as usize);
                                    self.pos = saved_pos;
                                    self.pc = yes_pc;
                                    return BacktrackOutcome::Resumed;
                                }
                                MatchFrame::Lookaround {
                                    exited: false,
                                    positive: true,
                                    trail_len,
                                    ..
                                } => {
                                    // Inside positive lookaround: propagate COMMIT outward!
                                    self.unwind_trail(trail_len as usize);
                                }
                                MatchFrame::Call {
                                    exited: false,
                                    trail_len,
                                    ..
                                } => {
                                    self.active_calls.pop();
                                    self.unwind_trail(trail_len as usize);
                                    // `(*COMMIT)` does not escape a subroutine call: the call
                                    // fails cleanly and backtracking continues in the caller.
                                    continue 'backtrack;
                                }
                                MatchFrame::ReenterCall { frame_idx, .. }
                                | MatchFrame::ReenterLookaround { frame_idx } => {
                                    self.frames.truncate(frame_idx);
                                }
                                MatchFrame::ScanSub {
                                    saved_sub_start,
                                    saved_sub_end,
                                    trail_len,
                                    ..
                                } => {
                                    self.unwind_trail(trail_len as usize);
                                    self.subject_start = saved_sub_start;
                                    self.subject_end = saved_sub_end;
                                }
                                _ => {}
                            }
                        }
                        self.commit_abort = true;
                        return BacktrackOutcome::Exhausted;
                    }
                },
            }
        }
        BacktrackOutcome::Exhausted
    }

    /// Unwind frames for `(*PRUNE)` / `(*SKIP)` following PCRE2 10.47 scoping:
    /// - Propagates out of positive lookarounds (unwinding their trail).
    /// - Cancels negative lookarounds (causing the negative assertion to succeed) and returns `true`.
    /// - Does not escape subroutine calls (`Call`) or `(*scan_substring:...)`.
    fn unwind_prune_or_skip(&mut self) -> bool {
        while let Some(top) = self.frames.last().copied() {
            match top {
                MatchFrame::Call { exited: false, .. } | MatchFrame::ScanSub { .. } => {
                    return false;
                }
                MatchFrame::ReenterCall { frame_idx, .. }
                | MatchFrame::ReenterLookaround { frame_idx } => {
                    self.frames.truncate(frame_idx);
                }
                MatchFrame::Lookaround {
                    exited: false,
                    positive: false,
                    saved_pos,
                    yes_pc,
                    trail_len,
                    ..
                } => {
                    self.frames.pop();
                    self.unwind_trail(trail_len as usize);
                    self.pos = saved_pos;
                    self.pc = yes_pc;
                    return true;
                }
                MatchFrame::Lookaround {
                    exited: false,
                    positive: true,
                    trail_len,
                    ..
                } => {
                    self.frames.pop();
                    self.unwind_trail(trail_len as usize);
                }
                _ => {
                    self.frames.pop();
                }
            }
        }
        false
    }

    fn eval_anchor(&self, kind: AnchorKind, code: &Code, sub: &[u8], utf: bool) -> bool {
        let pos = self.pos;
        let start = self.subject_start;
        let end = self.subject_end;
        match kind {
            AnchorKind::StartOfSubject => pos == start,
            AnchorKind::EndOfSubject => pos == end,
            AnchorKind::EndOfSubjectBeforeNewline => {
                pos == end
                    || matches!(code.newline.match_at(sub, pos, utf), Some(len) if pos + len == end)
            }
            AnchorKind::StartOfMatch => pos == self.initial_start_offset,
            AnchorKind::Bol { multiline } => {
                if pos == start {
                    !self.options.contains(MatchOptions::NOTBOL)
                } else if multiline {
                    pos < end && code.newline.ends_before(sub, pos, utf)
                } else {
                    false
                }
            }
            AnchorKind::Eol {
                multiline,
                dollar_endonly,
            } => {
                if pos == end {
                    !self.options.contains(MatchOptions::NOTEOL)
                } else if multiline {
                    code.newline.match_at(sub, pos, utf).is_some()
                } else if !dollar_endonly {
                    !self.options.contains(MatchOptions::NOTEOL)
                        && matches!(code.newline.match_at(sub, pos, utf), Some(len) if pos + len == end)
                } else {
                    false
                }
            }
            AnchorKind::WordBoundary { negated, ucp } => {
                let use_ucp = ucp && utf;
                let before = if pos <= start {
                    false
                } else if utf {
                    ucd::decode_utf8_before(sub, pos)
                        .is_some_and(|(cp, p)| p >= start && is_word_cp(cp, use_ucp))
                } else {
                    sub.get(pos - 1)
                        .is_some_and(|&b| is_word_cp(b as u32, false))
                };
                let after = if pos >= end {
                    false
                } else if utf {
                    ucd::decode_utf8(sub, pos).is_some_and(|(cp, _)| is_word_cp(cp, use_ucp))
                } else {
                    sub.get(pos).is_some_and(|&b| is_word_cp(b as u32, false))
                };
                (before != after) ^ negated
            }
        }
    }
}

enum FastRepeatOut {
    Done,
    Failed,
    Yielded,
    Error(MatchError),
}

enum PhaseOut {
    Continue,
    Done(Step),
}

enum BacktrackOutcome {
    Resumed,
    Exhausted,
    Error(MatchError),
}

#[inline]
fn is_word_cp(cp: u32, use_ucp: bool) -> bool {
    if use_ucp {
        ucd::is_word_ucp(cp)
    } else {
        ucd::is_word_ascii(cp)
    }
}

#[inline]
fn read_char(subject: &[u8], pos: usize, utf: bool) -> Option<(u32, usize)> {
    if pos >= subject.len() {
        return None;
    }
    if utf {
        ucd::decode_utf8(subject, pos)
    } else {
        Some((subject[pos] as u32, pos + 1))
    }
}

fn match_backref_slice(
    subject: &[u8],
    mut pos: usize,
    captured: &[u8],
    utf: bool,
    caseless: bool,
    restrict: bool,
    turkish: bool,
) -> Option<usize> {
    if !caseless {
        if subject.get(pos..pos + captured.len()) == Some(captured) {
            return Some(pos + captured.len());
        }
        return None;
    }
    if !utf {
        let slice = subject.get(pos..pos + captured.len())?;
        if slice.eq_ignore_ascii_case(captured) {
            return Some(pos + captured.len());
        }
        return None;
    }
    let mut cap_pos = 0usize;
    while cap_pos < captured.len() {
        let (cap_cp, next_cap) = ucd::decode_utf8(captured, cap_pos)?;
        let (subj_cp, next_subj) = ucd::decode_utf8(subject, pos)?;
        if !ucd::caseless_eq(subj_cp, cap_cp, true, restrict, turkish) {
            return None;
        }
        cap_pos = next_cap;
        pos = next_subj;
    }
    Some(pos)
}

fn find_first_newline(subject: &[u8], start: usize, newline: Newline, utf: bool) -> usize {
    let mut pos = start;
    while pos < subject.len() {
        if newline.match_at(subject, pos, utf).is_some() {
            return pos;
        }
        if utf {
            if let Some((_, next)) = ucd::decode_utf8(subject, pos) {
                pos = next;
            } else {
                pos += 1;
            }
        } else {
            pos += 1;
        }
    }
    subject.len()
}
