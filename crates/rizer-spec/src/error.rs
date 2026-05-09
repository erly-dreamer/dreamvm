//! Errors returned by [`crate::from_forms`].
//!
//! Every place a malformed or surprising form term reaches the builder
//! surfaces here as a typed variant. No `panic!` on user input.

use std::fmt;

use rizer_erl_ast::Anno;
use rizer_symbols::{Atom, FunctionRef, TypeRef};

/// Errors returned while building a `SpecDb` from a form list.
///
/// `UnsupportedFormVariant` is the catch-all for forms whose shape this
/// crate does not yet understand (e.g. a future OTP attribute extension
/// or a malformed wild attribute payload). Returning a `Result::Err`
/// rather than panicking lets consumers choose to skip-and-continue.
///
/// `Duplicate*` cover the OTP compiler's own duplicate-attribute error
/// class -- in normal compilation these never reach us, but a manually
/// constructed form list can violate the constraint and typed errors
/// are better than panics.
///
/// `Anno` is heap-indirected (`Box<Anno>`) inside variants so the
/// `Result<SpecDb, SpecError>` return type stays comfortably under the
/// `clippy::result_large_err` threshold. Errors are uncommon and the
/// allocation cost is paid only on the failure path. Pattern-matching
/// callers can dereference the `Box` transparently (`anno.line`,
/// `&**anno`, etc.) thanks to `Deref<Target = Anno>`.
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
    /// A `-spec` / `-callback` declared an arity that does not fit in
    /// `u8` (OTP's documented arity bound is 255).
    InvalidArity {
        /// The offending arity value.
        actual: u32,
        /// Source position of the form.
        anno: Box<Anno>,
    },
    /// A `-type` body referenced a type variable that was not declared
    /// in the form's parameter list. OTP's compiler rejects this; we
    /// surface it because `rizer-spec-diff` cannot meaningfully diff a
    /// malformed type.
    UnboundTypeVar {
        /// The unbound variable name.
        name: Atom,
        /// Source position of the type declaration.
        anno: Box<Anno>,
    },
    /// An `-optional_callbacks` entry named a function with no matching
    /// `-callback` declaration.
    OptionalCallbackNotDeclared {
        /// The function reference whose `-callback` is missing.
        function: FunctionRef,
        /// Source position of the `-optional_callbacks` attribute.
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
            SpecError::UnboundTypeVar { name, anno } => write!(
                f,
                "type body references unbound variable {} (at {anno})",
                name.as_str()
            ),
            SpecError::OptionalCallbackNotDeclared { function, anno } => write!(
                f,
                "-optional_callbacks lists {function} but no -callback {function} is declared (at {anno})"
            ),
        }
    }
}

impl std::error::Error for SpecError {}
