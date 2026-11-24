//! Error type for the sans-io inet socket-option model.
//!
//! Decode fails loud: an unrecognised option name, a wrong-shaped
//! value, or an out-of-range integer surfaces as a typed
//! [`InetOptError`] rather than a coerced or fabricated value. This
//! follows the no-fabrication discipline in
//! `docs/stewardship/resilience.md` -- the argument "OTP never sends
//! this today" does not license silently keeping going.

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// InetOptError
// ---------------------------------------------------------------------------

/// Errors returned when decoding an [`InetOpt`](crate::inet_opts::InetOpt) or an
/// option list from an [`erly_etf::Term`].
///
/// Every variant carries enough diagnostic to name what was expected and
/// what arrived. Shape mismatches carry a [`TermDescription`]; range
/// violations carry the offending integer value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InetOptError {
    /// The term is not an option: a modeled inet option is a
    /// `{Name, Value}` 2-tuple, and this term is not one.
    #[error("not an inet option tuple: got {got}")]
    NotOptionTuple {
        /// Shape of the term that was not a 2-tuple.
        got: TermDescription,
    },

    /// The term is a 2-tuple but its first element (the option name) is
    /// not an atom.
    #[error("inet option name is not an atom: got {got}")]
    NonAtomName {
        /// Shape of the non-atom name element.
        got: TermDescription,
    },

    /// The option name is a valid atom but not one this crate models.
    /// Fails loud rather than dropping the unknown option silently.
    #[error("unknown inet option `{name}`")]
    UnknownOption {
        /// The unrecognised option-name atom.
        name: String,
    },

    /// A known option's value has the wrong shape (e.g. an integer where
    /// a boolean atom was expected, or a non-tuple `linger` value).
    #[error("bad value for inet option `{option}`: got {got}")]
    BadValue {
        /// The option whose value was malformed.
        option: &'static str,
        /// Shape of the malformed value term.
        got: TermDescription,
    },

    /// A known option's value is the right type but outside the valid
    /// range (e.g. an `active` count outside `-32768..=32767`, or a
    /// buffer size exceeding `u32::MAX`).
    #[error("value {value} out of range for inet option `{option}`")]
    ValueOutOfRange {
        /// The option whose value was out of range.
        option: &'static str,
        /// The offending integer value (clamped to `i64::MAX` if it did
        /// not fit `i64`).
        value: i64,
    },

    /// The option-list term is not a proper list.
    #[error("inet option list is not a proper list: got {got}")]
    NotOptionList {
        /// Shape of the term that was not a proper list.
        got: TermDescription,
    },
}
