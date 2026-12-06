//! Public option flags, newline/BSR modes, limits, error types, and step outcomes.

use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, Not};

/// Bitflags controlling pattern compilation and default matching behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CompileOptions(u32);

impl CompileOptions {
    /// No compile options set.
    pub const EMPTY: Self = Self(0);
    /// Force pattern matching only at the first matching position (`anchored`).
    pub const ANCHORED: Self = Self(1 << 0);
    /// Match ASCII or Unicode characters case-insensitively (`caseless`, `(?i)`).
    pub const CASELESS: Self = Self(1 << 1);
    /// `$` matches only at the absolute end of the subject (`dollar_endonly`).
    pub const DOLLAR_ENDONLY: Self = Self(1 << 2);
    /// `.` matches newline characters as well (`dotall`, `(?s)`).
    pub const DOTALL: Self = Self(1 << 3);
    /// Allow duplicate names for capturing subpatterns (`dupnames`).
    pub const DUPNAMES: Self = Self(1 << 4);
    /// Ignore unescaped ASCII whitespace and `#` comments (`extended`, `(?x)`).
    pub const EXTENDED: Self = Self(1 << 5);
    /// Also ignore unescaped space and tab inside character classes (`(?xx)`).
    pub const EXTENDED_MORE: Self = Self(1 << 6);
    /// Unanchored matches must start at or before the first newline (`firstline`).
    pub const FIRSTLINE: Self = Self(1 << 7);
    /// `^` and `$` match at internal line boundaries (`multiline`, `(?m)`).
    pub const MULTILINE: Self = Self(1 << 8);
    /// Forbid enabling UTF mode via `CompileOptions::UTF` or `(*UTF)`/`(*UTF8)`.
    pub const NEVER_UTF: Self = Self(1 << 9);
    /// Unnamed parentheses `(...)` do not capture (`no_auto_capture`, `(?n)`).
    pub const NO_AUTO_CAPTURE: Self = Self(1 << 10);
    /// Disable start-of-match optimizations (`(*NO_START_OPT)`).
    pub const NO_START_OPTIMIZE: Self = Self(1 << 11);
    /// Use Unicode properties for `\d`, `\w`, `\s`, `\b`, and POSIX classes (`ucp`).
    pub const UCP: Self = Self(1 << 12);
    /// Invert quantifier greediness by default (`ungreedy`, `(?U)`).
    pub const UNGREEDY: Self = Self(1 << 13);
    /// Treat pattern and subject as UTF-8 (`unicode`, `(*UTF)`).
    pub const UTF: Self = Self(1 << 14);
    /// Allow matching invalid UTF-8 sequences in UTF mode (`match_invalid_utf`).
    pub const MATCH_INVALID_UTF: Self = Self(1 << 15);
    /// Disable automatic possessification (`(*NO_AUTO_POSSESS)`).
    pub const NO_AUTO_POSSESS: Self = Self(1 << 16);
    /// Disable implicit anchoring for leading `.*` (`(*NO_DOTSTAR_ANCHOR)`).
    pub const NO_DOTSTAR_ANCHOR: Self = Self(1 << 17);
    /// Restrict caseless matching from mixing ASCII and non-ASCII (`(*CASELESS_RESTRICT)`).
    pub const CASELESS_RESTRICT: Self = Self(1 << 18);
    /// Apply Turkish dotless-i / dotted-I case folding (`(*TURKISH_CASING)`).
    pub const TURKISH_CASING: Self = Self(1 << 19);

    /// Return an empty option set.
    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Return the raw bit representation.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Construct from raw bits, returning `None` if any unknown bits are set.
    #[inline]
    pub const fn from_bits(bits: u32) -> Option<Self> {
        if (bits & !((1 << 20) - 1)) == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// Construct from raw bits, ignoring unknown bits.
    #[inline]
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & ((1 << 20) - 1))
    }

    /// Return `true` if no flags are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Return `true` if all flags in `other` are set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Return `true` if any flag in `other` is set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Return the union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Set all flags in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clear all flags in `other`.
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl BitOr for CompileOptions {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for CompileOptions {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for CompileOptions {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for CompileOptions {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl Not for CompileOptions {
    type Output = Self;
    #[inline]
    fn not(self) -> Self {
        Self::from_bits_truncate(!self.0)
    }
}

/// Bitflags controlling a single match execution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MatchOptions(u32);

impl MatchOptions {
    /// No match options set.
    pub const EMPTY: Self = Self(0);
    /// Match only at the starting offset.
    pub const ANCHORED: Self = Self(1 << 0);
    /// The start of the subject is not the beginning of a line (`notbol`).
    pub const NOTBOL: Self = Self(1 << 1);
    /// The end of the subject is not the end of a line (`noteol`).
    pub const NOTEOL: Self = Self(1 << 2);
    /// Reject empty matches and continue searching for a non-empty match (`notempty`).
    pub const NOTEMPTY: Self = Self(1 << 3);
    /// Reject an empty match only at the initial starting offset (`notempty_atstart`).
    pub const NOTEMPTY_ATSTART: Self = Self(1 << 4);
    /// Skip full UTF-8 validation because the caller guarantees valid UTF-8.
    /// The start offset is still checked to be a valid UTF-8 character boundary.
    pub const TRUST_UTF8: Self = Self(1 << 5);

    /// Return an empty match-option set.
    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Return the raw bit representation.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Return `true` if all flags in `other` are set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Return the union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Set all flags in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl BitOr for MatchOptions {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for MatchOptions {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Line-terminator convention controlling `.`, `^`, `$`, `\N`, `\Z`, and `FIRSTLINE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Newline {
    /// Carriage return (`\r`, U+000D) only.
    Cr,
    /// Line feed (`\n`, U+000A) only (default).
    #[default]
    Lf,
    /// Carriage return followed by line feed (`\r\n`) only.
    CrLf,
    /// Any Unicode newline (`\r\n`, `\r`, `\n`, `\x0B`, `\x0C`, U+0085, U+2028, U+2029).
    Any,
    /// Any of `\r\n`, `\r`, or `\n`.
    AnyCrLf,
    /// NUL byte (`\0`).
    Nul,
}

impl Newline {
    /// If a newline sequence begins at `subject[pos]`, return its byte length.
    #[inline]
    pub(crate) fn match_at(self, subject: &[u8], pos: usize, utf: bool) -> Option<usize> {
        let &b = subject.get(pos)?;
        match self {
            Self::Lf => (b == b'\n').then_some(1),
            Self::Cr => (b == b'\r').then_some(1),
            Self::Nul => (b == 0).then_some(1),
            Self::CrLf => (b == b'\r' && subject.get(pos + 1) == Some(&b'\n')).then_some(2),
            Self::AnyCrLf => {
                if b == b'\r' {
                    if subject.get(pos + 1) == Some(&b'\n') {
                        Some(2)
                    } else {
                        Some(1)
                    }
                } else if b == b'\n' {
                    Some(1)
                } else {
                    None
                }
            }
            Self::Any => match_any_newline(subject, pos, utf),
        }
    }

    /// Return `true` if a newline sequence ends immediately before `subject[pos]`.
    #[inline]
    pub(crate) fn ends_before(self, subject: &[u8], pos: usize, utf: bool) -> bool {
        if pos == 0 {
            return false;
        }
        let prev = subject[pos - 1];
        match self {
            Self::Lf => prev == b'\n',
            Self::Cr => prev == b'\r',
            Self::Nul => prev == 0,
            Self::CrLf => prev == b'\n' && pos >= 2 && subject[pos - 2] == b'\r',
            Self::AnyCrLf => {
                if prev == b'\n' {
                    true
                } else if prev == b'\r' {
                    // Never break between `\r` and `\n`.
                    subject.get(pos) != Some(&b'\n')
                } else {
                    false
                }
            }
            Self::Any => {
                if prev == b'\n' || prev == 0x0B || prev == 0x0C {
                    return true;
                }
                if prev == b'\r' {
                    return subject.get(pos) != Some(&b'\n');
                }
                if !utf {
                    return prev == 0x85;
                }
                // Check U+0085 (C2 85), U+2028 (E2 80 A8), U+2029 (E2 80 A9).
                if pos >= 2 && subject[pos - 2] == 0xC2 && prev == 0x85 {
                    return true;
                }
                if pos >= 3
                    && subject[pos - 3] == 0xE2
                    && subject[pos - 2] == 0x80
                    && (prev == 0xA8 || prev == 0xA9)
                {
                    return true;
                }
                false
            }
        }
    }
}

/// Match a Unicode newline sequence (`\r\n`, `\r`, `\n`, VT, FF, NEL, LS, PS) at `subject[pos]`.
#[inline]
pub(crate) fn match_any_newline(subject: &[u8], pos: usize, utf: bool) -> Option<usize> {
    let &b = subject.get(pos)?;
    match b {
        b'\r' => {
            if subject.get(pos + 1) == Some(&b'\n') {
                Some(2)
            } else {
                Some(1)
            }
        }
        b'\n' | 0x0B | 0x0C => Some(1),
        0x85 if !utf => Some(1),
        0xC2 if utf && subject.get(pos + 1) == Some(&0x85) => Some(2),
        0xE2 if utf
            && subject.get(pos + 1) == Some(&0x80)
            && matches!(subject.get(pos + 2), Some(0xA8 | 0xA9)) =>
        {
            Some(3)
        }
        _ => None,
    }
}

/// Convention for what `\R` matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Bsr {
    /// Any Unicode newline sequence (`\r\n`, `\r`, `\n`, VT, FF, NEL, LS, PS).
    #[default]
    Unicode,
    /// Only `\r\n`, `\r`, or `\n`.
    AnyCrLf,
}

impl Bsr {
    /// If `\R` matches at `subject[pos]`, return its byte length.
    #[inline]
    pub(crate) fn match_at(self, subject: &[u8], pos: usize, utf: bool) -> Option<usize> {
        match self {
            Self::AnyCrLf => Newline::AnyCrLf.match_at(subject, pos, utf),
            Self::Unicode => match_any_newline(subject, pos, utf),
        }
    }
}

/// Default PCRE2 match-call limit when unspecified.
pub const DEFAULT_MATCH_LIMIT: u32 = 10_000_000;
/// Default PCRE2 backtracking depth limit when unspecified.
pub const DEFAULT_DEPTH_LIMIT: u32 = 10_000_000;
/// Default PCRE2 heap limit in KiB when unspecified.
pub const DEFAULT_HEAP_LIMIT_KIB: u32 = 20_000;

/// Resource bounds enforced during matching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Limits {
    /// Maximum backtracking steps/calls before returning [`MatchError::MatchLimit`].
    pub match_limit: Option<u32>,
    /// Maximum backtracking stack depth before returning [`MatchError::DepthLimit`].
    pub depth_limit: Option<u32>,
    /// Maximum matcher heap memory in KiB before returning [`MatchError::HeapLimit`].
    pub heap_limit_kib: Option<u32>,
}

/// Error returned when a pattern fails to parse or compile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    /// Numeric diagnostic code.
    pub code: i32,
    /// Byte offset in the pattern where the error was detected.
    pub offset: usize,
    /// Human-readable error message.
    pub message: String,
}

impl CompileError {
    pub(crate) fn new(code: i32, offset: usize, message: impl Into<String>) -> Self {
        Self {
            code,
            offset,
            message: message.into(),
        }
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at offset {}", self.message, self.offset)
    }
}

impl std::error::Error for CompileError {}

/// Runtime error returned by [`MatchState::step`](crate::MatchState::step).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MatchError {
    /// Match-call limit exceeded.
    MatchLimit,
    /// Backtracking depth limit exceeded.
    DepthLimit,
    /// Matcher heap limit exceeded.
    HeapLimit,
    /// Infinite recursion loop detected.
    RecurseLoop,
    /// Subject contains invalid UTF-8 in UTF mode.
    InvalidUtf,
    /// Start offset is out of bounds or not on a UTF-8 character boundary.
    BadOffset,
}

impl fmt::Display for MatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MatchLimit => write!(f, "match limit exceeded"),
            Self::DepthLimit => write!(f, "depth limit exceeded"),
            Self::HeapLimit => write!(f, "heap limit exceeded"),
            Self::RecurseLoop => write!(f, "recursive call could loop indefinitely"),
            Self::InvalidUtf => write!(f, "invalid UTF-8 in subject"),
            Self::BadOffset => write!(f, "invalid match start offset"),
        }
    }
}

impl std::error::Error for MatchError {}

/// Error returned when decoding a serialized [`Code`](crate::Code) fails validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError {
    /// Human-readable reason the binary IR was rejected.
    pub message: String,
}

impl DecodeError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid ERLYRE01 bytecode: {}", self.message)
    }
}

impl std::error::Error for DecodeError {}

/// Outcome of one bounded execution slice of [`MatchState::step`](crate::MatchState::step).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A match was found; inspect [`MatchState::captures`](crate::MatchState::captures).
    Match {
        /// Number of work units consumed during this step.
        units_spent: u32,
    },
    /// No match exists in the subject.
    NoMatch {
        /// Number of work units consumed during this step.
        units_spent: u32,
    },
    /// The work budget was exhausted; call `step` again to resume.
    Yielded {
        /// Number of work units consumed during this step.
        units_spent: u32,
    },
    /// Matching terminated with an error alongside work units spent.
    Error(MatchError, u32),
}
