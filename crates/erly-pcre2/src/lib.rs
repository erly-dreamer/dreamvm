//! Pure-Rust, resumable PCRE2 10.47 regular expression engine.
//!
//! `erly-pcre2` compiles PCRE2 regular expressions into an immutable, `Send + Sync`
//! [`Code`] program and executes matches through a cooperative, budget-bounded
//! [`MatchState`]. Callers can run a match to completion in one step or slice
//! long-running searches across fixed work budgets so scheduler threads never
//! block on backtracking or large subjects.
//!
//! # Quick start
//!
//! ```rust
//! use erly_pcre2::{Bsr, Code, CompileOptions, Limits, MatchOptions, MatchState, Newline, Step};
//!
//! let code = Code::compile(
//!     br"(?<word>\w+)\s+\k<word>",
//!     CompileOptions::UTF | CompileOptions::UCP,
//!     Newline::Lf,
//!     Bsr::Unicode,
//! )
//! .expect("valid pattern");
//!
//! let subject = "hello hello".as_bytes();
//! let mut state = MatchState::new(code.capture_count() + 1);
//! state.reset(&code, 0, MatchOptions::EMPTY, Limits::default());
//!
//! loop {
//!     match state.step(&code, subject, 1024) {
//!         Step::Match { .. } => {
//!             assert_eq!(state.captures().get(0), Some((0, 11)));
//!             assert_eq!(state.captures().get_by_name(&code, "word"), Some((0, 5)));
//!             break;
//!         }
//!         Step::Yielded { .. } => continue,
//!         Step::NoMatch { .. } => panic!("expected a match"),
//!         Step::Error(err, _) => panic!("unexpected error: {err}"),
//!     }
//! }
//! ```
//!
//! # Architecture and guarantees
//!
//! - **Safe Rust (`#![forbid(unsafe_code)]`)**: zero `unsafe` blocks and zero C
//!   FFI dependencies.
//! - **Heap-stack parser and matcher**: neither compilation nor execution uses
//!   OS-stack recursion; parenthesis nesting is bounded at compile time and
//!   backtracking depth, match calls, and matcher heap bytes are enforced via
//!   [`Limits`].
//! - **Unicode 16.0.0 UCD**: embedded 2-stage lookup tables cover General
//!   Category, Script (`sc`), Script Extensions (`scx`), Bidi Class (`bc`),
//!   binary Unicode properties, C+S case folding (with `CASELESS_RESTRICT` and
//!   `TURKISH_CASING`), and UAX #29 extended grapheme clusters (`\X`).
//! - **Raw-byte non-UTF mode**: when [`CompileOptions::UTF`] is unset, patterns
//!   and subjects are matched as raw bytes without Latin-1 expansion.

#![forbid(unsafe_code)]

mod ast;
mod codec;
mod compiler;
mod engine;
mod ir;
mod options;
mod parser;
mod study;
mod ucd;

pub use engine::MatchState;
pub use ir::{Captures, Code, Names};
pub use options::{
    Bsr, CompileError, CompileOptions, DEFAULT_DEPTH_LIMIT, DEFAULT_HEAP_LIMIT_KIB,
    DEFAULT_MATCH_LIMIT, DecodeError, Limits, MatchError, MatchOptions, Newline, Step,
};

/// Return the PCRE2 specification compatibility version string.
///
/// Matches Erlang/OTP 29.1.2's `re:version/0` output (`"10.47 2025-10-21"`).
#[inline]
pub fn version() -> &'static str {
    "10.47 2025-10-21"
}

impl Code {
    /// Compile `pattern` with the given compile options, newline convention, and BSR mode.
    ///
    /// # Errors
    ///
    /// Returns [`CompileError`] with the byte offset and diagnostic message if the
    /// pattern has invalid syntax, violates [`CompileOptions::NEVER_UTF`], contains
    /// invalid UTF-8 in UTF mode, exceeds nesting or lookbehind bounds, or uses an
    /// unsupported construct.
    pub fn compile(
        pattern: &[u8],
        options: CompileOptions,
        newline: Newline,
        bsr: Bsr,
    ) -> Result<Self, CompileError> {
        let parsed = parser::parse_pattern(pattern, options, newline, bsr)?;
        compiler::compile_pattern(parsed, pattern.len())
    }
}
