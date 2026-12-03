//! Errors returned by [`crate::spec::from_forms`].
//!
//! Every place a malformed or surprising form term reaches the builder
//! surfaces here as a typed variant. No `panic!` on user input.

use std::fmt;

use crate::erl_ast::Anno;
use erly_symbols::{FunctionRef, TypeRef};

/// Errors returned while building a `SpecDb` from a form list.
///
/// `UnsupportedFormVariant` is the catch-all for forms whose shape this
/// crate does not understand (a future OTP attribute extension or a
/// malformed wild-attribute payload). Returning `Result::Err` rather
/// than panicking lets callers choose to skip-and-continue.
///
/// The `Duplicate*` variants cover the OTP compiler's own
/// duplicate-attribute error class. In normal compilation these never
/// reach this crate from compiler-blessed source, but a manually
/// constructed form list can violate the constraint, and typed errors
/// beat panics.
///
/// `Anno` is heap-indirected (`Box<Anno>`) inside each variant so the
/// `Result<SpecDb, SpecError>` return type stays small. Errors are
/// uncommon and the allocation cost is paid only on the failure path.
/// Pattern-matching callers can dereference the `Box` transparently
/// (`anno.line`, `&**anno`, etc.) thanks to `Deref<Target = Anno>`.
#[derive(Debug, Clone, PartialEq)]
pub enum SpecError {
    /// A form (or attribute payload) in a recognised position had a
    /// shape this crate does not handle. `kind` names the form variant
    /// (e.g. `"export_type"`, `"optional_callbacks"`).
    UnsupportedFormVariant {
        /// Identifies the form / attribute whose payload was malformed.
        kind: &'static str,
        /// Source position of the offending form.
        anno: Box<Anno>,
    },
    /// Two `-spec` forms cover the same `M:F/A`.
    DuplicateSpec {
        /// The duplicated function reference.
        function: FunctionRef,
        /// Anno of the first occurrence.
        first: Box<Anno>,
        /// Anno of the duplicate occurrence.
        second: Box<Anno>,
    },
    /// Two `-type` / `-opaque` / `-nominal` forms cover the same type.
    DuplicateType {
        /// The duplicated type reference.
        type_ref: TypeRef,
        /// Anno of the first occurrence.
        first: Box<Anno>,
        /// Anno of the duplicate occurrence.
        second: Box<Anno>,
    },
    /// Two `-callback` forms cover the same callback.
    DuplicateCallback {
        /// The duplicated function reference.
        function: FunctionRef,
        /// Anno of the first occurrence.
        first: Box<Anno>,
        /// Anno of the duplicate occurrence.
        second: Box<Anno>,
    },
    /// A `-spec` / `-callback` or type declaration declared an arity
    /// that does not fit in `u8`. Function arities are bounded at 255 by
    /// OTP; the same bound applies to DREAM's type-declaration identity
    /// (see `spec::from_forms`), although OTP's own tables do not bound
    /// type arity.
    InvalidArity {
        /// The offending arity value.
        actual: u32,
        /// Source position of the form.
        anno: Box<Anno>,
    },
}

impl fmt::Display for SpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpecError::UnsupportedFormVariant { kind, anno } => {
                write!(f, "unsupported {kind} form at {anno}")
            }
            SpecError::DuplicateSpec {
                function,
                first,
                second,
            } => write!(
                f,
                "duplicate -spec for {function} (first at {first}, again at {second})"
            ),
            SpecError::DuplicateType {
                type_ref,
                first,
                second,
            } => write!(
                f,
                "duplicate -type / -opaque / -nominal for {type_ref} (first at {first}, again at {second})"
            ),
            SpecError::DuplicateCallback {
                function,
                first,
                second,
            } => write!(
                f,
                "duplicate -callback for {function} (first at {first}, again at {second})"
            ),
            SpecError::InvalidArity { actual, anno } => {
                write!(f, "arity {actual} exceeds OTP bound of 255 (at {anno})")
            }
        }
    }
}

impl std::error::Error for SpecError {}
