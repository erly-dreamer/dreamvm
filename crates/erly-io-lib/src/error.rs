//! Typed errors for the `format` entry point.
//!
//! OTP's `io_lib:format/2` crashes with a `badarg`-style failure on a
//! malformed format string or an argument mismatch (the `{Scanned, []} =
//! scan(...)` match in `io_lib_format:fwrite/2` fails when arguments are
//! left over, and `collect_cc` fails when an argument is missing or the
//! wrong type). This crate surfaces those as typed errors rather than
//! panicking: errors are values at a rendering boundary, and malformed
//! input is never coerced into a rendered string.

use erly_etf::Term;
use erly_etf::{TermDescription, describe_term};

/// Error rendering a format string against its arguments.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum IoLibError {
    /// A `~` control sequence ran off the end of the format string before a
    /// control character was reached.
    ///
    /// `offset` is the byte offset of the opening `~` in the format string.
    #[error("unterminated control sequence at byte offset {offset}")]
    UnterminatedControl { offset: usize },

    /// The byte following `~` (after any field width, precision, pad char,
    /// and modifiers) is not a recognised control character.
    ///
    /// `offset` is the byte offset of the opening `~`, not of the control
    /// character -- the same anchor [`IoLibError::UnterminatedControl`] uses,
    /// so `&format[offset..]` starts at the whole offending sequence in both
    /// cases. For `"~5z"` the offset is 0 and the control character is `z`.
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

    /// A digit-run field value or `*`-supplied integer overflowed `i32`. OTP
    /// uses arbitrary-precision integers for field widths; we surface an error
    /// rather than silently wrapping or truncating.
    #[error("field value {value} overflows i32 in control sequence `~{control}`")]
    FieldValueOverflow { control: char, value: i64 },

    /// The pad character argument (from `~*.*X` or a literal byte) is outside
    /// the u8 range (0..=255). OTP's latin1 pad-char handling only accepts
    /// single-byte values.
    #[error("pad character value {value} is out of range (expected 0..=255)")]
    PadCharOutOfRange { value: i64 },

    /// `flatten_chardata` recursion exceeded the hard cap. Deeply nested
    /// iolist arguments are rejected to prevent stack overflows.
    #[error("chardata list nesting depth {depth} exceeded the hard cap of {cap}")]
    ChardataDepthExceeded { depth: usize, cap: usize },

    /// A `~s`, `~c` or `~~` directive carried a field width smaller than its
    /// precision. OTP's `io_lib_format:string/6` and `char/5` guard their
    /// last clause on `F >= P` and offer no clause below it, so the call
    /// raises `badarg` rather than rendering something.
    #[error("`~{control}` field width {width} is smaller than precision {precision}")]
    FieldWidthBelowPrecision {
        control: char,
        width: i32,
        precision: i32,
    },

    /// `~n` carried a left-adjusting (negative) field width. OTP's
    /// `io_lib_format:newline/4` has a `right` clause only, and
    /// `field_width/3` has already turned the leading `-` into `left` by the
    /// time it is reached, so `~-5n` raises `badarg`.
    #[error("`~n` does not accept a left-adjusted field width")]
    LeftAdjustedNewline,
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
