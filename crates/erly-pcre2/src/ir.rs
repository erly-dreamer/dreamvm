//! Flat indexed VM bytecode, character-class tables, study metadata, and `Code`.

use crate::ast::{AnchorKind, RepeatMode};
use crate::options::{Bsr, CompileOptions, Newline};
use crate::ucd::{self, UnicodeProperty};

/// Hard cap on compiled instructions, slots, and table elements shared between
/// compilation and untrusted `ERLYRE01` binary decoding.
pub(crate) const MAX_COMPILED_INSNS: usize = 1_000_000;

/// 256-bit byte lookup table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BitSet {
    pub words: [u64; 4],
}

impl BitSet {
    #[inline]
    pub(crate) fn set(&mut self, b: u8) {
        self.words[(b >> 6) as usize] |= 1u64 << (b & 63);
    }

    #[inline]
    pub(crate) fn contains(&self, b: u8) -> bool {
        (self.words[(b >> 6) as usize] & (1u64 << (b & 63))) != 0
    }

    #[inline]
    pub(crate) fn invert(&mut self) {
        for w in &mut self.words {
            *w = !*w;
        }
    }

    #[inline]
    pub(crate) fn union_with(&mut self, other: &Self) {
        for i in 0..4 {
            self.words[i] |= other.words[i];
        }
    }

    #[inline]
    pub(crate) fn count_ones(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }

    /// If exactly one byte is set in the bitset, return it.
    pub(crate) fn single_byte(&self) -> Option<u8> {
        if self.count_ones() != 1 {
            return None;
        }
        for (wi, &w) in self.words.iter().enumerate() {
            if w != 0 {
                return Some((wi as u8) * 64 + (w.trailing_zeros() as u8));
            }
        }
        None
    }
}

/// Extended Unicode / general character class compiled into `Code::xclasses`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XClass {
    pub negated: bool,
    /// Fast-path bitmap for `cp < 256` (pre-negation, i.e., positive membership).
    pub low_bitmap: BitSet,
    /// Sorted, merged inclusive codepoint ranges for `cp >= 256` (positive membership).
    pub ranges: Vec<(u32, u32)>,
    /// Unicode property predicates (each `(prop, item_negated)`).
    pub props: Vec<(UnicodeProperty, bool)>,
    /// Whether caseless matching applies to `ranges` (low_bitmap is pre-expanded).
    pub caseless: bool,
    pub restrict: bool,
    pub turkish: bool,
    pub utf: bool,
}

impl XClass {
    #[inline]
    pub(crate) fn matches(&self, cp: u32) -> bool {
        let mut matched = if cp < 256 {
            self.low_bitmap.contains(cp as u8)
        } else {
            false
        };

        if !matched && !self.ranges.is_empty() {
            matched = self.matches_ranges(cp);
        }

        if !matched && !self.props.is_empty() {
            for &(prop, item_neg) in &self.props {
                let hit = prop.matches(cp, self.utf) ^ item_neg;
                if hit {
                    matched = true;
                    break;
                }
            }
        }

        matched ^ self.negated
    }

    fn matches_ranges(&self, cp: u32) -> bool {
        if cp >= 256 && binary_search_ranges(&self.ranges, cp) {
            return true;
        }
        if self.caseless && self.utf {
            let mut eqs = Vec::with_capacity(4);
            ucd::caseless_equivalents(cp, true, self.restrict, self.turkish, &mut eqs);
            for eq_cp in eqs {
                if eq_cp != cp
                    && ((eq_cp < 256 && self.low_bitmap.contains(eq_cp as u8))
                        || (eq_cp >= 256 && binary_search_ranges(&self.ranges, eq_cp)))
                {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.ranges.len() * std::mem::size_of::<(u32, u32)>()
            + self.props.len() * std::mem::size_of::<(UnicodeProperty, bool)>()
    }
}

#[inline]
fn binary_search_ranges(ranges: &[(u32, u32)], cp: u32) -> bool {
    let idx = ranges.partition_point(|&(_, end)| end < cp);
    idx < ranges.len() && ranges[idx].0 <= cp
}

/// Postfix operation in an extended character class `(?[...])`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtClassOp {
    AtomXClass(u32),
    Not,
    And,
    Or,
    Sub,
    Xor,
}

/// Compiled extended character class (`(?[...])`) stored in `Code::ext_classes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExtClass {
    pub ops: Vec<ExtClassOp>,
}

impl ExtClass {
    /// Evaluate the RPN boolean expression for `cp`.
    pub(crate) fn matches(&self, cp: u32, xclasses: &[XClass]) -> bool {
        let mut stack: Vec<bool> = Vec::with_capacity(8);
        for &op in &self.ops {
            match op {
                ExtClassOp::AtomXClass(idx) => {
                    stack.push(xclasses[idx as usize].matches(cp));
                }
                ExtClassOp::Not => {
                    if let Some(top) = stack.last_mut() {
                        *top = !*top;
                    }
                }
                ExtClassOp::And => {
                    if let (Some(b), Some(a)) = (stack.pop(), stack.pop()) {
                        stack.push(a && b);
                    }
                }
                ExtClassOp::Or => {
                    if let (Some(b), Some(a)) = (stack.pop(), stack.pop()) {
                        stack.push(a || b);
                    }
                }
                ExtClassOp::Sub => {
                    if let (Some(b), Some(a)) = (stack.pop(), stack.pop()) {
                        stack.push(a && !b);
                    }
                }
                ExtClassOp::Xor => {
                    if let (Some(b), Some(a)) = (stack.pop(), stack.pop()) {
                        stack.push(a ^ b);
                    }
                }
            }
        }
        stack.pop().unwrap_or(false)
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.ops.len() * std::mem::size_of::<ExtClassOp>()
    }
}

/// Backtracking control verb instruction payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VerbOp {
    Accept,
    Fail,
    Mark(u32),
    Prune,
    Skip,
    SkipMark(u32),
    Then,
    Commit,
}

/// One bytecode instruction executed by the resumable backtracking VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Insn {
    /// Pattern matched; subject to `NOTEMPTY` / `NOTEMPTY_ATSTART` validation.
    Match,
    /// Unconditional branch to `pc`.
    Jump(u32),
    /// Push backtrack choice `second`, continue at `first`.
    Split { first: u32, second: u32 },
    /// Alternation split: same as `Split`, but tagged as an alternation boundary for `(*THEN)`.
    AltSplit { first: u32, second: u32 },
    /// Marks completion of a non-final alternation branch so outer `(*THEN)` skips closed inner alternations.
    AltEnd,
    /// Match an exact byte slice `code.literals[offset..offset + len]`.
    LiteralBytes { offset: u32, len: u32 },
    /// Match a single code point (UTF mode) or raw byte (non-UTF mode).
    LiteralChar {
        cp: u32,
        caseless: bool,
        restrict: bool,
        turkish: bool,
    },
    /// Match `.` respecting `Newline` and `dotall`.
    Dot { dotall: bool },
    /// Match `\N` (any character except a newline).
    NotNewline,
    /// Match `\C` (one raw byte regardless of UTF mode).
    AnyByte,
    /// Match `\R` respecting `Bsr`.
    AnyNewline,
    /// Match `\X` (one UAX #29 extended grapheme cluster).
    ExtGrapheme,
    /// Match one byte (or ASCII UTF-8 byte) against `code.bitsets[idx]`.
    Bitset { idx: u32 },
    /// Match one character (or byte in non-UTF mode) against `code.xclasses[idx]`.
    XClass { idx: u32 },
    /// Match one character (or byte in non-UTF mode) against `code.ext_classes[idx]`.
    ExtClass { idx: u32 },
    /// Zero-width assertion (`^`, `$`, `\A`, `\z`, `\Z`, `\G`, `\b`, `\B`).
    Anchor(AnchorKind),
    /// `\K`: reset match start (`cap[0].start`) to current `pos`.
    KeepStart,
    /// Record pending capture start for 1-based `group`.
    SaveStart(u32),
    /// Commit capture `(pending_start, pos)` for 1-based `group`.
    SaveEnd(u32),
    /// Return from a subroutine call to `group` if currently executing a call to `group`.
    GroupReturn(u32),
    /// Invoke whole-pattern recursion (`group == 0`) or subroutine call (`group >= 1`).
    Call { group: u32 },
    /// Match backreference to 1-based `group`.
    Backref {
        group: u32,
        caseless: bool,
        restrict: bool,
        turkish: bool,
    },
    /// Match named backreference to first participating group in `named_groups[name_id]`.
    BackrefNamed {
        name_id: u32,
        caseless: bool,
        restrict: bool,
        turkish: bool,
    },
    /// Enter atomic group `(?>...)`.
    AtomicStart,
    /// Leave atomic group, discarding choice frames back to matching `AtomicStart`.
    AtomicEnd,
    /// Enter lookahead or lookbehind assertion (`atomic = false` for `(?*...)` / `(?<*...)`).
    LookaroundStart {
        positive: bool,
        behind: bool,
        atomic: bool,
        after: u32,
    },
    /// Step backward `min_chars..=max_chars` characters at the start of a lookbehind branch.
    StepBack { min_chars: u16, max_chars: u16 },
    /// Succeed out of an active lookaround or conditional assertion.
    LookaroundEnd,
    /// Branch on whether 1-based `group` participated.
    CondGroup { group: u32, yes_pc: u32, no_pc: u32 },
    /// Branch on whether any group with `name_id` participated.
    CondNamed {
        name_id: u32,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Branch on whether currently inside recursion (`group == 0`: any; `group >= 1`: specific group).
    CondInRecursion { group: u32, yes_pc: u32, no_pc: u32 },
    /// Branch on whether currently inside recursion of any group with `name_id`.
    CondInRecursionNamed {
        name_id: u32,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Conditional assertion `(?(?=...)yes|no)` / `(?(?<=...)yes|no)`.
    CondAssertStart {
        positive: bool,
        behind: bool,
        atomic: bool,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Backtracking control verb (`(*ACCEPT)`, `(*FAIL)`, `(*PRUNE)`, `(*SKIP)`, `(*THEN)`, `(*COMMIT)`, `(*MARK)`).
    Verb { op: VerbOp, mark: Option<u32> },
    /// Validate that `subject[progress_slots[start_slot]..pos]` is a valid Unicode script run.
    CheckScriptRun { start_slot: u32 },
    /// Enter `(*scan_substring:(...)...)` targeting `code.scan_lists[list_id]`.
    ScanSubStart { list_id: u32, after: u32 },
    /// Leave `(*scan_substring:...)`, restoring outer subject slice and position.
    ScanSubEnd,
    /// Save current `pos` in nullable-loop or script-run progress slot `slot`.
    SaveProgress { slot: u32 },
    /// If `pos == progress_slots[slot]`, jump to `exit_pc` to prevent empty-match infinite loops.
    CheckProgressOrExit { slot: u32, exit_pc: u32 },
    /// Initialize loop counter `slot` to 0.
    CounterInit { slot: u32 },
    /// Unified counted repeat tail (`child{min, max}` with `min >= 1`), compiling `child` once.
    ///
    /// Increments `counter[slot]` after an iteration of `body_pc`:
    /// - if `next < min`, jumps unconditionally back to `body_pc` (mandatory iteration);
    /// - if `max == Some(mx) && next >= mx`, exits by falling through to `pc + 1`;
    /// - if `progress_slot == Some(pslot)` and `pos == progress_slots[pslot]`, exits to `pc + 1`;
    /// - otherwise branches between `body_pc` and `pc + 1` according to `greedy`.
    CounterLoopTail {
        slot: u32,
        min: u32,
        max: Option<u32>,
        body_pc: u32,
        greedy: bool,
        progress_slot: Option<u32>,
    },
    /// Optional bounded repeat step: if `counter[slot] < max_extra`, increment and `Split`
    /// between `body_pc` and `after_pc` (order depends on `greedy`).
    CounterOptSplit {
        slot: u32,
        max_extra: u32,
        body_pc: u32,
        after_pc: u32,
        greedy: bool,
    },
    /// Fast single-byte repeat (`a+`, `a*`, `a++`, `a*?`, `a{m,n}`), O(1) backtrack frames.
    RepeatByte {
        byte: u8,
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
    },
    /// Fast 256-bit byte-bitset repeat (`\w+`, `\d+`, `[a-z]+`, etc.), O(1) backtrack frames.
    RepeatBitset {
        idx: u32,
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
    },
    /// Fast exact-byte backreference repeat (`\1+`, `\1*`, `\1{m,n}`), O(1) backtrack frames.
    RepeatBackRef {
        group: u32,
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
    },
}

/// Precomputed start-of-match study metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StudyInfo {
    /// Pattern can only match at the start of the subject (or start offset if `ANCHORED`).
    pub anchored: bool,
    /// Every branch begins with a multiline `^`, so unanchored scans can jump line by line.
    pub startline: bool,
    /// Implicit `.*` (without `DOTALL`) line-start optimization: always tries `start_offset`
    /// even under `NOTBOL`, then jumps line by line.
    pub dotstar_startline: bool,
    /// Bitmap of possible first bytes of a match, if constrained.
    pub start_bitmap: Option<BitSet>,
    /// Single required first byte for `memchr` fast-forward.
    pub first_byte: Option<u8>,
    /// A literal byte required to exist at or after `attempt_start` for any match (`memchr` prefilter).
    pub req_byte: Option<u8>,
    /// Guaranteed minimum number of bytes required for any match.
    pub min_len_bytes: usize,
}

/// Immutable compiled PCRE2 pattern.
///
/// `Code` is `Send + Sync` and can be shared freely across threads while each
/// caller drives its own [`MatchState`](crate::MatchState).
#[derive(Debug, PartialEq, Eq)]
pub struct Code {
    pub(crate) insns: Vec<Insn>,
    pub(crate) literals: Vec<u8>,
    pub(crate) bitsets: Vec<BitSet>,
    pub(crate) xclasses: Vec<XClass>,
    pub(crate) ext_classes: Vec<ExtClass>,
    pub(crate) marks: Vec<Vec<u8>>,
    pub(crate) group_entry_pcs: Vec<u32>,
    pub(crate) scan_lists: Vec<Vec<u32>>,
    pub(crate) capture_count: u32,
    pub(crate) progress_slot_count: u32,
    pub(crate) counter_slot_count: u32,
    pub(crate) options: CompileOptions,
    pub(crate) newline: Newline,
    pub(crate) bsr: Bsr,
    pub(crate) default_notempty: bool,
    pub(crate) default_notempty_atstart: bool,
    pub(crate) has_cr_or_lf: bool,
    pub(crate) limit_match: Option<u32>,
    pub(crate) limit_depth: Option<u32>,
    pub(crate) limit_heap: Option<u32>,
    pub(crate) names: Vec<(String, u32)>,
    pub(crate) named_groups: Vec<Vec<u32>>,
    pub(crate) max_lookbehind: u32,
    pub(crate) study: StudyInfo,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Code>();
};

impl Code {
    /// Return the number of capturing subpatterns (excluding group 0).
    #[inline]
    pub fn capture_count(&self) -> u32 {
        self.capture_count
    }

    /// Return the effective compile options.
    ///
    /// Inline `(?J)` does not set [`CompileOptions::DUPNAMES`], matching PCRE2
    /// and OTP's `re:inspect/2` semantics.
    #[inline]
    pub fn options(&self) -> CompileOptions {
        self.options
    }

    /// Return the effective newline convention.
    #[inline]
    pub fn newline(&self) -> Newline {
        self.newline
    }

    /// Return the effective `\R` (BSR) convention.
    #[inline]
    pub fn bsr(&self) -> Bsr {
        self.bsr
    }

    /// Return the approximate compiled program size in bytes.
    pub fn byte_size(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.insns.len() * std::mem::size_of::<Insn>()
            + self.literals.len()
            + self.bitsets.len() * std::mem::size_of::<BitSet>()
            + self
                .xclasses
                .iter()
                .map(|x| std::mem::size_of::<XClass>() + x.heap_bytes())
                .sum::<usize>()
            + self
                .ext_classes
                .iter()
                .map(|x| std::mem::size_of::<ExtClass>() + x.heap_bytes())
                .sum::<usize>()
            + self
                .marks
                .iter()
                .map(|m| std::mem::size_of::<Vec<u8>>() + m.len())
                .sum::<usize>()
            + self.group_entry_pcs.len() * std::mem::size_of::<u32>()
            + self
                .scan_lists
                .iter()
                .map(|l| std::mem::size_of::<Vec<u32>>() + l.len() * std::mem::size_of::<u32>())
                .sum::<usize>()
            + self
                .names
                .iter()
                .map(|(s, _)| std::mem::size_of::<(String, u32)>() + s.len())
                .sum::<usize>()
            + self
                .named_groups
                .iter()
                .map(|g| std::mem::size_of::<Vec<u32>>() + g.len() * std::mem::size_of::<u32>())
                .sum::<usize>()
    }

    /// Return the maximum lookbehind length in characters across the pattern.
    #[inline]
    pub fn max_lookbehind(&self) -> u32 {
        self.max_lookbehind
    }

    /// Return the sorted named-subpattern table.
    #[inline]
    pub fn names(&self) -> Names<'_> {
        Names {
            entries: &self.names,
        }
    }

    #[inline]
    pub(crate) fn is_utf(&self) -> bool {
        self.options.contains(CompileOptions::UTF)
    }
}

/// Sorted view of named capturing groups on a compiled [`Code`].
///
/// Entries are sorted alphabetically by name and then by group number,
/// matching PCRE2's `PCRE2_INFO_NAMETABLE`.
#[derive(Clone, Copy, Debug)]
pub struct Names<'a> {
    entries: &'a [(String, u32)],
}

impl<'a> Names<'a> {
    /// Return the number of `(name, group_number)` entries.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` if the pattern defines no named capturing groups.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterate over `(name, group_number)` pairs in sorted order.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (&'a str, u32)> + 'a {
        self.entries.iter().map(|(s, n)| (s.as_str(), *n))
    }

    /// Iterate over all 1-based group numbers assigned to `name`.
    pub fn groups_for<'b>(&self, name: &'b str) -> impl Iterator<Item = u32> + 'a
    where
        'b: 'a,
    {
        let start = self.entries.partition_point(|(n, _)| n.as_str() < name);
        self.entries[start..]
            .iter()
            .take_while(move |(n, _)| n.as_str() == name)
            .map(|&(_, num)| num)
    }
}

impl<'a> IntoIterator for Names<'a> {
    type Item = (&'a str, u32);
    type IntoIter = std::iter::Map<
        std::slice::Iter<'a, (String, u32)>,
        fn(&'a (String, u32)) -> (&'a str, u32),
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter().map(|(s, n)| (s.as_str(), *n))
    }
}

/// Borrowed view of capture slots and the active `(*MARK:...)` from a [`MatchState`](crate::MatchState).
#[derive(Clone, Copy, Debug)]
pub struct Captures<'a> {
    slots: &'a [Option<(usize, usize)>],
    mark: Option<&'a [u8]>,
}

impl<'a> Captures<'a> {
    #[inline]
    pub(crate) fn new(slots: &'a [Option<(usize, usize)>], mark: Option<&'a [u8]>) -> Self {
        Self { slots, mark }
    }

    /// Return the total number of capture slots (including group 0).
    #[inline]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Return `true` if there are no capture slots.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Return `(start, end)` byte offsets for `group`, or `None` if unset or out of range.
    #[inline]
    pub fn get(&self, group: usize) -> Option<(usize, usize)> {
        self.slots.get(group).copied().flatten()
    }

    /// Return `(start, end)` byte offsets for the first participating group with `name`.
    pub fn get_by_name(&self, code: &Code, name: &str) -> Option<(usize, usize)> {
        for group in code.names().groups_for(name) {
            if let Some(span) = self.get(group as usize) {
                return Some(span);
            }
        }
        None
    }

    /// Return the last `(*MARK:name)` / `(*:name)` passed on the winning or failing path, if any.
    #[inline]
    pub fn mark(&self) -> Option<&'a [u8]> {
        self.mark
    }

    /// Return the raw slice of capture slots.
    #[inline]
    pub fn as_slice(&self) -> &'a [Option<(usize, usize)>] {
        self.slots
    }
}
