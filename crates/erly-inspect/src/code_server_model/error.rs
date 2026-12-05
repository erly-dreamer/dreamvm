//! Error type for snapshot validation.

use std::collections::BTreeSet;
use std::fmt;

use erly_symbols::{Atom, Pid};

/// Errors returned by [`Snapshot::validate`](crate::code_server_model::Snapshot::validate).
///
/// The variant represents a construction-time inconsistency that the
/// `would_*` operations assume can never occur. Validation is a caller
/// precondition: the operations accept snapshots as-is, so hand-built
/// snapshots must call
/// [`Snapshot::validate`](crate::code_server_model::Snapshot::validate)
/// before use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeServerModelError {
    /// `holders_of_old` is non-empty but `old` is `None`. A process cannot
    /// hold a reference to an old version that does not exist.
    HoldersWithoutOld {
        /// The module whose state is inconsistent.
        module: Atom,
        /// The non-empty set of holders that claim old-code references.
        holders: BTreeSet<Pid>,
    },
}

impl fmt::Display for CodeServerModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HoldersWithoutOld { module, holders } => write!(
                f,
                "module `{module}` has {n} holder(s) of old code but old is None",
                n = holders.len(),
            ),
        }
    }
}

impl std::error::Error for CodeServerModelError {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn holders_without_old_display_no_stray_quotes() {
        let err = CodeServerModelError::HoldersWithoutOld {
            module: Atom::from_str("my_module").unwrap(),
            holders: [Pid::new(Atom::from_str("n@h").unwrap(), 1, 0, 1)]
                .into_iter()
                .collect(),
        };
        let rendered = err.to_string();
        assert!(
            !rendered.contains('"'),
            "rendered string contains stray quotes: {rendered:?}",
        );
        assert!(
            rendered.contains("1 holder"),
            "holder count missing from: {rendered:?}"
        );
    }
}
