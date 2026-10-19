//! Native code coverage mode, level, and value representations.
//!
//! Mirrors OTP 27+ native coverage substrate types defined in
//! `erts/emulator/beam/erl_bif_coverage.c` and `erts/emulator/beam/global.h`.

use erly_symbols::Atom;

/// Native code coverage instrumentation mode.
///
/// Matches OTP's `ERTS_COV_*` mode enum:
/// - `none`: No coverage instrumentation.
/// - `function`: Records whether functions have been called (boolean).
/// - `function_counters`: Counts how many times functions have been called.
/// - `line`: Records whether lines have been executed (boolean).
/// - `line_counters`: Counts how many times lines have been executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum CoverageMode {
    /// No coverage collection.
    #[default]
    None = 0,
    /// Function boolean coverage.
    Function = 1,
    /// Function invocation counter coverage.
    FunctionCounters = 2,
    /// Line boolean execution coverage.
    Line = 3,
    /// Line execution counter coverage.
    LineCounters = 4,
}

impl CoverageMode {
    /// Convert an arbitrary `u8` into `Option<CoverageMode>`.
    #[must_use]
    pub const fn from_u8(val: u8) -> Option<Self> {
        match val {
            0 => Some(Self::None),
            1 => Some(Self::Function),
            2 => Some(Self::FunctionCounters),
            3 => Some(Self::Line),
            4 => Some(Self::LineCounters),
            _ => None,
        }
    }

    /// Convert mode to OTP's canonical atom string representation.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Function => "function",
            Self::FunctionCounters => "function_counters",
            Self::Line => "line",
            Self::LineCounters => "line_counters",
        }
    }

    /// Parse mode from OTP's atom string representation.
    #[inline]
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::from_atom_str(s)
    }

    /// Parse mode from OTP's atom string representation.
    #[must_use]
    pub fn from_atom_str(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "function" => Some(Self::Function),
            "function_counters" => Some(Self::FunctionCounters),
            "line" => Some(Self::Line),
            "line_counters" => Some(Self::LineCounters),
            _ => None,
        }
    }

    /// Whether this mode enables any coverage collection.
    #[inline]
    #[must_use]
    pub const fn is_instrumented(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether this mode is a function-level coverage mode.
    #[inline]
    #[must_use]
    pub const fn is_function_level(&self) -> bool {
        matches!(self, Self::Function | Self::FunctionCounters)
    }

    /// Whether this mode is a line-level coverage mode.
    #[inline]
    #[must_use]
    pub const fn is_line_level(&self) -> bool {
        matches!(self, Self::Line | Self::LineCounters)
    }

    /// Whether this mode maintains execution counts rather than boolean flags.
    #[inline]
    #[must_use]
    pub const fn is_counters(&self) -> bool {
        matches!(self, Self::FunctionCounters | Self::LineCounters)
    }
}

/// The inspection level requested in `code:get_coverage(Level, Module)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoverageLevel {
    /// Query function coverage (`{Function, Arity}`).
    Function,
    /// Query source line coverage (`LineNumber`).
    Line,
    /// Query cover ID line coverage (`CoverId`).
    CoverIdLine,
}

impl CoverageLevel {
    /// Parse level from an atom string.
    #[inline]
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::from_atom_str(s)
    }

    /// Parse level from an atom string.
    #[must_use]
    pub fn from_atom_str(s: &str) -> Option<Self> {
        match s {
            "function" => Some(Self::Function),
            "line" => Some(Self::Line),
            "cover_id_line" => Some(Self::CoverIdLine),
            _ => None,
        }
    }
}

/// The value associated with an inspected coverage point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverageValue {
    /// Boolean coverage flag indicating whether the site was executed.
    Bool(bool),
    /// Counter recording execution frequency.
    Count(u64),
}

/// An inspected coverage key naming a function, line number, or cover ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoverageKey {
    /// Function name and arity.
    Function(Atom, u32),
    /// 1-based source line number.
    Line(u32),
    /// Compiler-generated cover ID.
    CoverId(u32),
}

/// One complete coverage observation record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverageEntry {
    /// Inspected coverage key naming a function, line number, or cover ID.
    pub key: CoverageKey,
    /// Inspected coverage boolean or execution count.
    pub value: CoverageValue,
}
