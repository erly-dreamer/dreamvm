//! Typed errors for the `format` entry point.
//!
//! OTP's `io_lib:format/2` crashes with a `badarg`-style failure on a
//! malformed format string or an argument mismatch (the `{Scanned, []} =
//! scan(...)` match in `io_lib_format:fwrite/2` fails when arguments are
//! left over, and `collect_cc` fails when an argument is missing or the
//! wrong type). A sans-io renderer surfaces those as typed errors rather
//! than panicking, per the resilience discipline (errors are values at a
//! rendering boundary; no coercion of malformed input).

use erly_etf::Term;
use erly_etf::{TermDescription, describe_term};

/// Error rendering a format string against its arguments.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum IoLibError {
    /// A `~` control sequence ran off the end of the format string before a
    /// control character was reached.
    #[error("unterminated control sequence at byte offset {offset}")]
    UnterminatedControl { offset: usize },

    /// The byte following `~` (after any modifiers) is not a recognised
    /// control character.
    #[error("unknown control character `~{control}` at byte offset {offset}")]
    UnknownControl { control: char, offset: usize },

    /// The format string referenced more arguments than were supplied.
    /// `control` is the directive that needed the next argument.
    #[error(
        "not enough arguments for `~{control}`: format needs more than the {supplied} supplied"
    )]
    NotEnoughArguments { control: char, supplied: usize },

    /// More arguments were supplied than the format string consumed.
    #[error("too many arguments: {extra} left unused after the format string")]
    TooManyArguments { extra: usize },

    /// A directive received an argument of the wrong type (e.g. `~f` on a
    /// non-float, `~b` on a non-integer). `got` describes the offending
    /// term for diagnostics.
    #[error("`~{control}` requires {expected}, got {got}")]
    WrongArgumentType {
        control: char,
        expected: &'static str,
        got: TermDescription,
    },

    /// A numeric modifier (field width / precision via `*`, or an explicit
    /// `~Nc` repeat count) required an integer argument but got another type.
    #[error("modifier `*` requires an integer argument, got {got}")]
    BadModifierArgument { got: TermDescription },

    /// A directive's precision (radix for `~b`/`~B`/`~x`/`~X`/`~#`/`~+`, or
    /// the `*` precision) was outside the legal range.
    #[error("`~{control}` precision/base {value} out of range (expected {expected})")]
    BadPrecision {
        control: char,
        value: i64,
        expected: &'static str,
    },
}

impl IoLibError {
    pub(crate) fn wrong_type(control: char, expected: &'static str, got: &Term) -> Self {
        IoLibError::WrongArgumentType {
            control,
            expected,
            got: describe_term(got),
        }
    }
}
