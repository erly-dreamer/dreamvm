//! Arena-allocated HIR produced by the iterative parser.
//!
//! Storing nodes in a flat `Vec<HirNode>` indexed by `HirId` guarantees zero
//! OS-stack recursion during parsing, analysis, compilation, and `Drop`.

use crate::options::{Bsr, CompileOptions, Newline};
use crate::ucd::UnicodeProperty;

/// Index into [`HirArena::nodes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct HirId(pub u32);

/// Shorthand character class (`\d`, `\w`, `\s`, `\h`, `\v`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shorthand {
    Digit,
    Word,
    Space,
    HorizSpace,
    VertSpace,
}

/// POSIX character class inside `[...]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PosixClass {
    Alnum,
    Alpha,
    Ascii,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Word,
    Xdigit,
}

/// Single item inside a `[...]` character class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClassItem {
    Single(u32),
    Range(u32, u32),
    Shorthand {
        kind: Shorthand,
        negated: bool,
    },
    Posix {
        kind: PosixClass,
        negated: bool,
    },
    Property {
        prop: UnicodeProperty,
        negated: bool,
    },
}

/// Parsed `[...]` character class.
#[derive(Clone, Debug)]
pub(crate) struct CharClass {
    pub negated: bool,
    pub caseless: bool,
    pub ucp: bool,
    pub utf: bool,
    pub restrict: bool,
    pub turkish: bool,
    pub items: Vec<ClassItem>,
}

/// RPN token for an extended character class `(?[...])`.
#[derive(Clone, Debug)]
pub(crate) enum ExtClassAstOp {
    Atom(CharClass),
    Not,
    And,
    Or,
    Sub,
    Xor,
}

/// Zero-width anchor / assertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnchorKind {
    StartOfSubject,
    EndOfSubject,
    EndOfSubjectBeforeNewline,
    StartOfMatch,
    Bol {
        multiline: bool,
    },
    Eol {
        multiline: bool,
        dollar_endonly: bool,
    },
    WordBoundary {
        negated: bool,
        ucp: bool,
    },
}

/// Quantifier mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepeatMode {
    Greedy,
    Lazy,
    Possessive,
}

/// Target inside `(*scan_substring:(...)...)`.
#[derive(Clone, Debug)]
pub(crate) enum ScanTarget {
    Group { group: u32, offset: usize },
    Named { name: String, offset: usize },
}

/// Parenthesized group kind.
#[derive(Clone, Debug)]
pub(crate) enum GroupKind {
    Capture(u32),
    NonCapture,
    Atomic,
    BranchReset,
    Lookahead {
        positive: bool,
        atomic: bool,
    },
    Lookbehind {
        positive: bool,
        atomic: bool,
    },
    ScriptRun {
        atomic: bool,
    },
    Define,
    ScanSubstring {
        targets: Vec<ScanTarget>,
        resolved: Vec<u32>,
    },
}

/// Target of a recursion or subroutine call (`(?R)`, `(?N)`, `(?&name)`).
#[derive(Clone, Debug)]
pub(crate) enum RecurseTarget {
    Whole,
    Group(u32),
    Named(String),
}

/// Backtracking control verb kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VerbKind {
    Accept,
    Fail,
    Mark,
    Prune,
    Skip,
    Then,
    Commit,
}

/// Condition for `(?(cond)yes|no)`.
#[derive(Clone, Debug)]
pub(crate) enum CondKind {
    GroupSet(u32),
    NamedGroupSet { name: String, offset: usize },
    NamedGroupId(u32),
    Assertion(HirId),
    InRecursion(u32),
    InRecursionNamed { name: String, offset: usize },
    InRecursionNameId(u32),
    Always(bool),
}

/// One node in the HIR arena.
#[derive(Clone, Debug)]
pub(crate) enum HirNode {
    Empty,
    Char {
        cp: u32,
        caseless: bool,
        restrict: bool,
        turkish: bool,
    },
    Dot {
        dotall: bool,
    },
    NotNewline,
    AnyByte,
    AnyNewline,
    ExtGrapheme,
    KeepStart,
    Class(CharClass),
    ExtClass(Vec<ExtClassAstOp>),
    Anchor(AnchorKind),
    BackrefNum {
        group: u32,
        offset: usize,
        caseless: bool,
        restrict: bool,
        turkish: bool,
    },
    BackrefName {
        name: String,
        offset: usize,
        caseless: bool,
        restrict: bool,
        turkish: bool,
    },
    BackrefNameId {
        name_id: u32,
        caseless: bool,
        restrict: bool,
        turkish: bool,
    },
    Recurse {
        target: RecurseTarget,
        offset: usize,
    },
    Verb {
        kind: VerbKind,
        arg: Option<Vec<u8>>,
    },
    Concat(Vec<HirId>),
    Alt(Vec<HirId>),
    Group {
        kind: GroupKind,
        body: HirId,
        /// Populated for `Lookbehind`: `(min_chars, max_chars)`.
        lookbehind_bounds: Option<(u16, u16)>,
    },
    Repeat {
        child: HirId,
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
    },
    Conditional {
        cond: CondKind,
        yes_branch: HirId,
        no_branch: Option<HirId>,
    },
}

/// Flat arena owning all HIR nodes for a compiled pattern.
#[derive(Debug)]
pub(crate) struct HirArena {
    pub nodes: Vec<HirNode>,
}

impl HirArena {
    pub(crate) fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    pub(crate) fn push(&mut self, node: HirNode) -> HirId {
        let id = HirId(self.nodes.len() as u32);
        self.nodes.push(node);
        id
    }

    #[inline]
    pub(crate) fn get(&self, id: HirId) -> &HirNode {
        &self.nodes[id.0 as usize]
    }
}

/// Optional `(min_chars, max_chars)` character-length bounds for an HIR node.
pub(crate) type CharBounds = Option<(u16, u16)>;

/// Complete parser output passed to the compiler and study analyzer.
#[derive(Debug)]
pub(crate) struct ParsedPattern {
    pub arena: HirArena,
    pub root: HirId,
    pub capture_count: u32,
    /// Public compile options (effective options; inline `(?J)` does NOT set `DUPNAMES`).
    pub options: CompileOptions,
    pub newline: Newline,
    pub bsr: Bsr,
    /// Pattern-embedded `(*NOTEMPTY)` / `(*NOTEMPTY_ATSTART)`.
    pub default_notempty: bool,
    pub default_notempty_atstart: bool,
    /// Pattern-embedded limits (`(*LIMIT_MATCH=N)` etc.).
    pub limit_match: Option<u32>,
    pub limit_depth: Option<u32>,
    pub limit_heap: Option<u32>,
    /// Sorted `(name, group_number)` entries.
    pub names: Vec<(String, u32)>,
    /// Distinct name -> list of group numbers (indexed by `name_id`).
    pub named_groups: Vec<Vec<u32>>,
    /// Maximum lookbehind length in characters across the entire pattern.
    pub max_lookbehind: u32,
    /// Per-node `(min_chars, max_chars)` bounds computed once during lookbehind
    /// validation and reused by the compiler for per-branch lookbehind stepping.
    pub char_bounds: Vec<CharBounds>,
}
