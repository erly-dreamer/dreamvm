//! Typed errors for the `format` entry point.
//!
//! OTP's `io_lib:format/2` crashes with a `badarg`-style failure on a
//! malformed format string or an argument mismatch (the `{Scanned, []} =
//! scan(...)` match in `io_lib_format:fwrite/2` fails when arguments are
//! left over, and `collect_cc` fails when an argument is missing or the
//! wrong type). This crate surfaces those as typed errors rather than
//! panicking: errors are values at a rendering boundary, and malformed
//! input is never coerced into a rendered string.

use crate::Term;
use crate::{TermDescription, describe_term};

/// Error rendering a format string against its arguments.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum IoLibError {
    /// A `~` control sequence ran off the end of the format string before a
    /// control character was reached.
    ///
    /// `offset` is the byte offset of the opening `~` in the format string.
    #[error("unterminated control sequence at byte offset {offset}")]
    UnterminatedControl {
        /// Byte offset of the opening `~` in the format string.
        offset: usize,
    },

    /// The byte following `~` (after any field width, precision, pad char,
    /// and modifiers) is not a recognised control character.
    ///
    /// `offset` is the byte offset of the opening `~`, not of the control
    /// character -- the same anchor [`IoLibError::UnterminatedControl`] uses,
    /// so `&format[offset..]` starts at the whole offending sequence in both
    /// cases. For `"~5z"` the offset is 0 and the control character is `z`.
    #[error("unknown control character `~{control}` at byte offset {offset}")]
    UnknownControl {
        /// The unrecognised control character.
        control: char,
        /// Byte offset of the opening `~` in the format string.
        offset: usize,
    },

    /// The format string referenced more arguments than were supplied.
    /// `control` is the directive that needed the next argument.
    #[error(
        "not enough arguments for `~{control}`: format needs more than the {supplied} supplied"
    )]
    NotEnoughArguments {
        /// The directive character that needed an argument.
        control: char,
        /// Total argument count supplied.
        supplied: usize,
    },

    /// More arguments were supplied than the format string consumed.
    #[error("too many arguments: {extra} left unused after the format string")]
    TooManyArguments {
        /// Number of unused arguments remaining.
        extra: usize,
    },

    /// A directive received an argument of the wrong type (e.g. `~f` on a
    /// non-float, `~b` on a non-integer). `got` describes the offending
    /// term for diagnostics.
    #[error("`~{control}` requires {expected}, got {got}")]
    WrongArgumentType {
        /// The directive character.
        control: char,
        /// Human-readable description of the expected argument type.
        expected: &'static str,
        /// Description of the actual offending term.
        got: TermDescription,
    },

    /// The owned-`String` convenience surface encountered an integer emitted
    /// by unicode `~tc` that is not a Unicode scalar value.
    ///
    /// OTP's `io_lib:format/2` itself preserves the integer in its returned
    /// chardata; the later unicode io-device conversion rejects it. Use
    /// `format_chardata` when that separation matters. A Rust `String` cannot
    /// represent the value, so `format` fails instead of fabricating U+FFFD.
    #[error("unicode `~tc` emitted non-scalar codepoint {value:?}")]
    InvalidUnicodeCodepoint {
        /// The exact integer term `io_lib_format:char/5` emitted.
        value: Term,
    },

    /// The owned-`String` convenience surface encountered non-chardata that
    /// OTP preserved in its raw io-list result (for example an atom used as a
    /// field pad). [`super::format_chardata`] retains that exact non-list leaf
    /// for the downstream io device after applying OTP's `lists:flatten`
    /// contract; a Rust `String` cannot represent it.
    #[error("formatter emitted invalid output chardata {value:?}")]
    InvalidOutputChardata {
        /// The exact pad/output term that could not be converted.
        value: Term,
    },

    /// Runtime-aware identity rendering could not resolve a node to its
    /// dist-table channel.
    ///
    /// ETF carries the canonical node name but not the rendering runtime's
    /// channel number. The context-bearing formatting APIs reject the render
    /// when their resolver does not know that node instead of substituting a
    /// plausible but incorrect channel.
    #[error("identity node `{node}` has no runtime channel")]
    MissingIdentityNodeChannel {
        /// The canonical node name that the resolver did not recognize.
        node: String,
    },

    /// A dynamic field-width or precision value (the `*` modifier)
    /// required an integer argument but got another type. Literal
    /// counts spelled out in the format string (`~5c`) are not
    /// arguments and never surface here.
    #[error("modifier `*` requires an integer argument, got {got}")]
    BadModifierArgument {
        /// Description of the non-integer argument.
        got: TermDescription,
    },

    /// A directive's precision (radix for `~b`/`~B`/`~x`/`~X`/`~#`/`~+`, or
    /// the `*` precision) was outside the legal range.
    #[error("`~{control}` precision/base {value} out of range (expected {expected})")]
    BadPrecision {
        /// The directive character.
        control: char,
        /// The out-of-range value.
        value: i64,
        /// Expected range description.
        expected: &'static str,
    },

    /// A field value, `*`-supplied integer, or field padding difference
    /// overflowed `i32`. OTP uses arbitrary-precision integers for
    /// fields; we surface an error rather than wrapping or truncating.
    /// A digit-run literal too large for `i64` has no representable
    /// value at all and reports [`IoLibError::FieldValueUnrepresentable`]
    /// instead of this variant with a placeholder number.
    #[error("field value {value} overflows i32 in control sequence `~{control}`")]
    FieldValueOverflow {
        /// The directive character.
        control: char,
        /// The overflowing value.
        value: i64,
    },

    /// A digit-run field literal was too large to represent, so its
    /// value is unavailable and the field is rejected rather than
    /// reported with a placeholder number.
    #[error("field literal overflowed before its value could be represented")]
    FieldValueUnrepresentable,

    /// Rendering would exceed the cumulative budget for retained output.
    ///
    /// The renderer permits at most 16,777,216 output units per call. A
    /// scalar text element is one unit; an exact term retained in chardata is
    /// charged for its complete recursively cloned term shape and byte
    /// payload. Repeated arbitrary pad terms are charged before cloning.
    #[error("rendered output requires {attempted} output units, exceeding the {limit}-unit limit")]
    RenderedOutputLimitExceeded {
        /// The first cumulative size that crossed the bound.
        attempted: usize,
        /// The fixed per-render output budget.
        limit: usize,
    },

    /// A `~s`, `~c` or `~~` directive carried a field width smaller than its
    /// precision. OTP's `io_lib_format:string/6` and `char/5` guard their
    /// last clause on `F >= P` and offer no clause below it, so the call
    /// raises `badarg` rather than rendering something.
    #[error("`~{control}` field width {width} is smaller than precision {precision}")]
    FieldWidthBelowPrecision {
        /// The directive character.
        control: char,
        /// The supplied field width.
        width: i32,
        /// The supplied precision.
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
