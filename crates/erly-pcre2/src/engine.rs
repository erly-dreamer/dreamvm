//! Resumable 4-phase PCRE2 backtracking engine (`ValidateUtf8` -> `ScanStart` -> `Backtrack` -> `Finished`).
//!
//! Every instruction, quantifier step, UTF-8 validation chunk, and start-scan
//! chunk consumes `work_budget`, so cooperative callers (such as BEAM BIF
//! schedulers) can slice arbitrarily large matches without blocking.

use crate::ast::AnchorKind;
use crate::ir::{Captures, Code, Insn};
use crate::options::{
    CompileOptions, DEFAULT_DEPTH_LIMIT, DEFAULT_HEAP_LIMIT_KIB, DEFAULT_MATCH_LIMIT, Limits,
    MatchError, MatchOptions, Newline, Step,
};
use crate::ucd;

/// Bytes validated per work unit in `Phase::ValidateUtf8`.
const UTF8_CHUNK_BYTES: usize = 64;
/// Bytes scanned per work unit during `memchr` fast-forwarding in `Phase::ScanStart`.
const SCAN_CHUNK_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    ValidateUtf8,
    ScanStart,
    Backtrack,
    Finished,
}

#[derive(Clone, Copy, Debug)]
enum MatchFrame {
    Choice {
        pc: u32,
        pos: usize,
        trail_len: u32,
    },
    AtomicMark,
    Lookaround {
        positive: bool,
        behind: bool,
        saved_pos: usize,
        yes_pc: u32,
        no_pc: Option<u32>,
        trail_len: u32,
    },
    StepBackChoice {
        next_k: u16,
        min_k: u16,
        saved_pos: usize,
        body_pc: u32,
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
    val_cursor: usize,
    // Phase::ScanStart state
    scan_initialized: bool,
    attempt_start: usize,
    scan_limit: usize,
    // Phase::Backtrack state
    pc: u32,
    pos: usize,
    keep_start: usize,
    match_calls: u32,
    frames: Vec<MatchFrame>,
    undo_trail: Vec<UndoEntry>,
    captures: Vec<Option<(usize, usize)>>,
    pending_starts: Vec<Option<usize>>,
    progress_slots: Vec<usize>,
    counter_slots: Vec<u32>,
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
            val_cursor: 0,
            scan_initialized: false,
            attempt_start: 0,
            scan_limit: 0,
            pc: 0,
            pos: 0,
            keep_start: 0,
            match_calls: 0,
            frames: Vec::new(),
            undo_trail: Vec::new(),
            captures: vec![None; cap_len],
            pending_starts: vec![None; cap_len],
            progress_slots: Vec::new(),
            counter_slots: Vec::new(),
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
        self.val_cursor = 0;
        self.scan_initialized = false;
        self.attempt_start = start_offset;
        self.scan_limit = 0;
        self.pc = 0;
        self.pos = start_offset;
        self.keep_start = start_offset;
        self.match_calls = 0;
        self.phase = Phase::ValidateUtf8;
    }

    /// Return a borrowed view of capture slots from the most recent match.
    #[inline]
    pub fn captures(&self) -> Captures<'_> {
        Captures::new(&self.captures)
    }

    /// Return the current heap memory reserved by internal matcher frames and trails in bytes.
    pub fn frame_bytes(&self) -> usize {
        self.frames.capacity() * std::mem::size_of::<MatchFrame>()
            + self.undo_trail.capacity() * std::mem::size_of::<UndoEntry>()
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

            self.val_cursor = val_start;
            self.val_initialized = true;
        }

        while self.val_cursor < subject.len() {
            if *remaining == 0 {
                return PhaseOut::Done(Step::Yielded {
                    units_spent: *units_spent,
                });
            }
            *remaining -= 1;
            *units_spent += 1;

            let target = (self.val_cursor + UTF8_CHUNK_BYTES).min(subject.len());
            while self.val_cursor < target {
                if let Some((_, next)) = ucd::decode_utf8(subject, self.val_cursor) {
                    self.val_cursor = next;
                } else {
                    self.phase = Phase::Finished;
                    return PhaseOut::Done(Step::Error(MatchError::InvalidUtf, *units_spent));
                }
            }
        }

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
            if self.attempt_start > self.scan_limit {
                self.phase = Phase::Finished;
                return PhaseOut::Done(Step::NoMatch {
                    units_spent: *units_spent,
                });
            }

            if !no_opt
                && self.attempt_start.saturating_add(code.study.min_len_bytes) > subject.len()
            {
                self.phase = Phase::Finished;
                return PhaseOut::Done(Step::NoMatch {
                    units_spent: *units_spent,
                });
            }

            if *remaining == 0 {
                return PhaseOut::Done(Step::Yielded {
                    units_spent: *units_spent,
                });
            }

            if !anchored && !no_opt {
                if let Some(fb) = code.study.first_byte {
                    let scan_end = self.scan_limit.min(subject.len());
                    if self.attempt_start >= scan_end {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::NoMatch {
                            units_spent: *units_spent,
                        });
                    }
                    let chunk_end = (self.attempt_start + SCAN_CHUNK_BYTES).min(scan_end);
                    *remaining -= 1;
                    *units_spent += 1;
                    if let Some(rel) = memchr::memchr(fb, &subject[self.attempt_start..chunk_end]) {
                        let cand = self.attempt_start + rel;
                        // Under `Newline::CrLf`, never start an unanchored match between `\r` and `\n`.
                        if code.newline == Newline::CrLf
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
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::NoMatch {
                                units_spent: *units_spent,
                            });
                        }
                        continue;
                    }
                } else if code.study.startline {
                    let at_line_start = if self.attempt_start == 0 {
                        !self.options.contains(MatchOptions::NOTBOL)
                    } else {
                        self.attempt_start < subject.len()
                            && code.newline.ends_before(subject, self.attempt_start, utf)
                    };
                    if !at_line_start {
                        *remaining -= 1;
                        *units_spent += 1;
                        if !self.advance_attempt_start(code, subject, utf) {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::NoMatch {
                                units_spent: *units_spent,
                            });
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
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::NoMatch {
                            units_spent: *units_spent,
                        });
                    }
                    continue;
                }
            }

            // Prepare VM state for an attempt at `self.attempt_start`.
            // Note: `Phase::Backtrack` checks `remaining == 0` before its first instruction,
            // so we only charge a unit here if we didn't already spend one scanning in this iteration.
            if *remaining > 0 {
                *remaining -= 1;
                *units_spent += 1;
            }
            self.pc = 0;
            self.pos = self.attempt_start;
            self.keep_start = self.attempt_start;
            self.frames.clear();
            self.undo_trail.clear();
            self.captures.fill(None);
            self.pending_starts.fill(None);
            self.progress_slots.fill(usize::MAX);
            self.counter_slots.fill(0);
            self.phase = Phase::Backtrack;
            return PhaseOut::Continue;
        }
    }

    /// Advance `self.attempt_start` by one bump-along character/byte.
    /// Returns `false` if already at or past `self.scan_limit`.
    #[inline]
    fn advance_attempt_start(&mut self, code: &Code, subject: &[u8], utf: bool) -> bool {
        if self.attempt_start >= self.scan_limit || self.attempt_start >= subject.len() {
            return false;
        }
        // Under `Newline::CrLf`, bump-along steps over `\r\n` as a single unit.
        if code.newline == Newline::CrLf
            && subject[self.attempt_start] == b'\r'
            && subject.get(self.attempt_start + 1) == Some(&b'\n')
        {
            self.attempt_start += 2;
            return self.attempt_start <= self.scan_limit;
        }
        if utf {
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

            let insn = code.insns[self.pc as usize];
            let mut failed = false;

            match insn {
                Insn::Match => {
                    let is_empty = self.pos == self.keep_start;
                    let reject = is_empty
                        && (self.effective_notempty
                            || (self.effective_notempty_atstart
                                && self.attempt_start == self.initial_start_offset));
                    if reject {
                        failed = true;
                    } else {
                        self.captures[0] = Some((self.keep_start, self.pos));
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Match {
                            units_spent: *units_spent,
                        });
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
                Insn::LiteralBytes { offset, len } => {
                    let lit = &code.literals[offset as usize..(offset + len) as usize];
                    if subject.get(self.pos..self.pos + lit.len()) == Some(lit) {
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
                    if let Some((subj_cp, next)) = read_char(subject, self.pos, utf) {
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
                    if self.pos >= subject.len()
                        || (!dotall && code.newline.match_at(subject, self.pos, utf).is_some())
                    {
                        failed = true;
                    } else if let Some((_, next)) = read_char(subject, self.pos, utf) {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::NotNewline => {
                    if self.pos >= subject.len()
                        || code.newline.match_at(subject, self.pos, utf).is_some()
                    {
                        failed = true;
                    } else if let Some((_, next)) = read_char(subject, self.pos, utf) {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::AnyByte => {
                    if self.pos < subject.len() {
                        self.pos += 1;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::AnyNewline => {
                    if let Some(len) = code.bsr.match_at(subject, self.pos, utf) {
                        self.pos += len;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::ExtGrapheme => {
                    if let Some(next) = ucd::match_grapheme_cluster(subject, self.pos, utf) {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::Bitset { idx } => {
                    if let Some(&b) = subject.get(self.pos)
                        && code.bitsets[idx as usize].contains(b)
                    {
                        self.pos += 1;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::XClass { idx } => {
                    if let Some((cp, next)) = read_char(subject, self.pos, utf)
                        && code.xclasses[idx as usize].matches(cp)
                    {
                        self.pos = next;
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::Anchor(kind) => {
                    if self.eval_anchor(kind, code, subject, utf) {
                        self.pc += 1;
                    } else {
                        failed = true;
                    }
                }
                Insn::KeepStart => {
                    let prev = self.keep_start;
                    if prev != self.pos {
                        self.undo_trail.push(UndoEntry::KeepStart(prev));
                        self.keep_start = self.pos;
                    }
                    self.pc += 1;
                }
                Insn::SaveStart(group) => {
                    let idx = group as usize;
                    let prev = self.pending_starts[idx];
                    self.undo_trail
                        .push(UndoEntry::PendingStart { group, prev });
                    self.pending_starts[idx] = Some(self.pos);
                    self.pc += 1;
                }
                Insn::SaveEnd(group) => {
                    let idx = group as usize;
                    let start = self.pending_starts[idx].unwrap_or(self.pos);
                    let prev = self.captures[idx];
                    self.undo_trail.push(UndoEntry::Capture { group, prev });
                    self.captures[idx] = Some((start, self.pos));
                    self.pc += 1;
                }
                Insn::Backref {
                    group,
                    caseless,
                    restrict,
                    turkish,
                } => {
                    if let Some((s, e)) = self.captures[group as usize] {
                        if let Some(next) = match_backref_slice(
                            subject,
                            self.pos,
                            &subject[s..e],
                            utf,
                            caseless,
                            restrict,
                            turkish,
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
                    if let Some((s, e)) = cap {
                        if let Some(next) = match_backref_slice(
                            subject,
                            self.pos,
                            &subject[s..e],
                            utf,
                            caseless,
                            restrict,
                            turkish,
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
                    while let Some(frame) = self.frames.pop() {
                        if matches!(frame, MatchFrame::AtomicMark) {
                            break;
                        }
                    }
                    self.pc += 1;
                }
                Insn::LookaroundStart {
                    positive,
                    behind,
                    after,
                } => {
                    if let Err(err) = self.push_frame_checked(MatchFrame::Lookaround {
                        positive,
                        behind,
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
                    yes_pc,
                    no_pc,
                } => {
                    if let Err(err) = self.push_frame_checked(MatchFrame::Lookaround {
                        positive,
                        behind,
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
                    // PCRE2 variable-length lookbehind tries longest/leftmost first (`max_chars` down to `min_chars`).
                    let saved_pos = self.pos;
                    let mut chosen: Option<(u16, usize)> = None;
                    let mut k = max_chars;
                    loop {
                        if let Some(stepped) =
                            ucd::step_back_chars(subject, saved_pos, k as usize, utf)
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
                    // Locate innermost active `Lookaround` frame.
                    let lb_idx = self
                        .frames
                        .iter()
                        .rposition(|f| matches!(f, MatchFrame::Lookaround { .. }))
                        .expect("LookaroundEnd must match an active Lookaround frame");
                    let MatchFrame::Lookaround {
                        positive,
                        behind,
                        saved_pos,
                        yes_pc,
                        no_pc,
                        trail_len,
                    } = self.frames[lb_idx]
                    else {
                        unreachable!()
                    };

                    if behind && self.pos != saved_pos {
                        // Lookbehind body did not terminate at the assertion position: backtrack!
                        failed = true;
                    } else {
                        // Body succeeded: commit atomically by popping down to `lb_idx`.
                        self.frames.truncate(lb_idx);
                        self.pos = saved_pos;
                        if positive {
                            self.pc = yes_pc;
                        } else {
                            self.unwind_trail(trail_len as usize);
                            if let Some(npc) = no_pc {
                                self.pc = npc;
                            } else {
                                failed = true;
                            }
                        }
                    }
                }
                Insn::CondGroup {
                    group,
                    yes_pc,
                    no_pc,
                } => {
                    if self.captures[group as usize].is_some() {
                        self.pc = yes_pc;
                    } else {
                        self.pc = no_pc;
                    }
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
                Insn::SaveProgress { slot } => {
                    let prev = self.progress_slots[slot as usize];
                    self.undo_trail.push(UndoEntry::Progress { slot, prev });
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
                    self.undo_trail.push(UndoEntry::Counter { slot, prev });
                    self.counter_slots[slot as usize] = 0;
                    self.pc += 1;
                }
                Insn::CounterIncLtJump {
                    slot,
                    target_count,
                    loop_pc,
                } => {
                    let prev = self.counter_slots[slot as usize];
                    self.undo_trail.push(UndoEntry::Counter { slot, prev });
                    let next = prev + 1;
                    self.counter_slots[slot as usize] = next;
                    if next < target_count {
                        self.pc = loop_pc;
                    } else {
                        self.pc += 1;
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
                        // Greedy: push fallback `after_pc` with current counter, then increment and enter `body_pc`.
                        if let Err(err) = self.push_frame_checked(MatchFrame::Choice {
                            pc: after_pc,
                            pos: self.pos,
                            trail_len: self.undo_trail.len() as u32,
                        }) {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::Error(err, *units_spent));
                        }
                        self.undo_trail.push(UndoEntry::Counter { slot, prev: cur });
                        self.counter_slots[slot as usize] = cur + 1;
                        self.pc = body_pc;
                    } else {
                        // Lazy: increment counter for the body fallback, push `body_pc`, and jump to `after_pc`.
                        // Wait: if we push `body_pc` AFTER incrementing, `after_pc` doesn't depend on this counter
                        // (each loop gets its own unique counter slot), and if `after_pc` backtracks to `body_pc`,
                        // `counter_slots[slot]` has `cur + 1`!
                        self.undo_trail.push(UndoEntry::Counter { slot, prev: cur });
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
            }

            if failed {
                match self.backtrack(subject, utf) {
                    BacktrackOutcome::Resumed => {}
                    BacktrackOutcome::Error(err) => {
                        self.phase = Phase::Finished;
                        return PhaseOut::Done(Step::Error(err, *units_spent));
                    }
                    BacktrackOutcome::Exhausted => {
                        if anchored {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::NoMatch {
                                units_spent: *units_spent,
                            });
                        }
                        if !self.advance_attempt_start(code, subject, utf) {
                            self.phase = Phase::Finished;
                            return PhaseOut::Done(Step::NoMatch {
                                units_spent: *units_spent,
                            });
                        }
                        self.phase = Phase::ScanStart;
                        return PhaseOut::Continue;
                    }
                }
            }
        }
    }

    fn push_frame_checked(&mut self, frame: MatchFrame) -> Result<(), MatchError> {
        self.match_calls = self.match_calls.saturating_add(1);
        if self.match_calls > self.effective_match_limit {
            return Err(MatchError::MatchLimit);
        }
        if self.frames.len() >= self.effective_depth_limit {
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
            match self.undo_trail.pop().expect("len > target_len") {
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
            }
        }
    }

    fn backtrack(&mut self, subject: &[u8], utf: bool) -> BacktrackOutcome {
        while let Some(frame) = self.frames.pop() {
            self.match_calls = self.match_calls.saturating_add(1);
            if self.match_calls > self.effective_match_limit {
                return BacktrackOutcome::Error(MatchError::MatchLimit);
            }
            match frame {
                MatchFrame::Choice { pc, pos, trail_len } => {
                    self.unwind_trail(trail_len as usize);
                    self.pc = pc;
                    self.pos = pos;
                    return BacktrackOutcome::Resumed;
                }
                MatchFrame::AtomicMark => {
                    // Backtracking out of an already-failed atomic group: keep unwinding.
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
                        // Standalone positive lookaround failed: continue backtracking.
                    } else {
                        // Negative lookaround succeeded because its body failed!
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
                    if let Some(stepped) =
                        ucd::step_back_chars(subject, saved_pos, next_k as usize, utf)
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
            }
        }
        BacktrackOutcome::Exhausted
    }

    fn eval_anchor(&self, kind: AnchorKind, code: &Code, subject: &[u8], utf: bool) -> bool {
        let pos = self.pos;
        match kind {
            AnchorKind::StartOfSubject => pos == 0,
            AnchorKind::EndOfSubject => pos == subject.len(),
            AnchorKind::EndOfSubjectBeforeNewline => {
                pos == subject.len()
                    || matches!(code.newline.match_at(subject, pos, utf), Some(len) if pos + len == subject.len())
            }
            AnchorKind::StartOfMatch => pos == self.initial_start_offset,
            AnchorKind::Bol { multiline } => {
                if pos == 0 {
                    !self.options.contains(MatchOptions::NOTBOL)
                } else if multiline {
                    pos < subject.len() && code.newline.ends_before(subject, pos, utf)
                } else {
                    false
                }
            }
            AnchorKind::Eol {
                multiline,
                dollar_endonly,
            } => {
                if pos == subject.len() {
                    !self.options.contains(MatchOptions::NOTEOL)
                } else if multiline {
                    code.newline.match_at(subject, pos, utf).is_some()
                } else if !dollar_endonly {
                    !self.options.contains(MatchOptions::NOTEOL)
                        && matches!(code.newline.match_at(subject, pos, utf), Some(len) if pos + len == subject.len())
                } else {
                    false
                }
            }
            AnchorKind::WordBoundary { negated, ucp } => {
                let use_ucp = ucp && utf;
                let before = if pos == 0 {
                    false
                } else if utf {
                    ucd::decode_utf8_before(subject, pos)
                        .is_some_and(|(cp, _)| is_word_cp(cp, use_ucp))
                } else {
                    is_word_cp(subject[pos - 1] as u32, false)
                };
                let after = if pos >= subject.len() {
                    false
                } else if utf {
                    ucd::decode_utf8(subject, pos).is_some_and(|(cp, _)| is_word_cp(cp, use_ucp))
                } else {
                    is_word_cp(subject[pos] as u32, false)
                };
                (before != after) ^ negated
            }
        }
    }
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
