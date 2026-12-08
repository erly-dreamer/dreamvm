//! Find matches using the PCRE2 10.47 pattern syntax familiar from Erlang's
//! `re` module. This safe Rust engine compiles a pattern once and lets each
//! search keep its own state, so a long match can yield and pick up where it
//! left off.
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! erly-pcre2 = "0.1"
//! ```
//!
//! Capture a word and use a backreference to find a second copy.
//!
//! ```rust
//! use erly_pcre2::{Bsr, Code, CompileOptions, Limits, MatchOptions, MatchState, Newline, Step};
//!
//! let pattern = Code::compile(
//!     br"(?<word>\w+)\s+\k<word>",
//!     CompileOptions::EMPTY,
//!     Newline::Lf,
//!     Bsr::Unicode,
//! )?;
//! let subject = b"hello hello";
//! let mut state = MatchState::new(pattern.capture_count() + 1);
//! state.reset(&pattern, 0, MatchOptions::EMPTY, Limits::default());
//!
//! loop {
//!     match state.step(&pattern, subject, 64) {
//!         Step::Yielded { .. } => continue,
//!         Step::Match { .. } => break,
//!         other => panic!("expected a repeated word, got {other:?}"),
//!     }
//! }
//! assert_eq!(state.captures().get(0), Some((0, 11)));
//! assert_eq!(state.captures().get_by_name(&pattern, "word"), Some((0, 5)));
//! # Ok::<(), erly_pcre2::CompileError>(())
//! ```
//!
//! Capture zero spans both words and the space between them. The named capture
//! holds just the first `hello`. The backreference consumes the second one.
//!
//! # Controlling a search
//!
//! - [`Code`] can be shared across threads. Set [`CompileOptions::UTF`] for
//!   UTF-8 matching and [`CompileOptions::UCP`] for Unicode character classes
//!   such as `\w`. The default operates on bytes.
//! - [`MatchState::step`] accepts a work budget for one call. When it returns
//!   [`Step::Yielded`], another task can run before you resume with the same
//!   pattern, subject, and state.
//! - [`Limits`] bounds backtracking work, stack depth, and matcher heap usage
//!   across the search. [`Captures`] gives byte offsets into the original subject.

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
