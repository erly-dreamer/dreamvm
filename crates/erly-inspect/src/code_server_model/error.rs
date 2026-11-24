//! Error type for snapshot validation.

use std::collections::BTreeSet;
use std::fmt;

use erly_symbols::{Atom, Pid};

use crate::code_server_model::ModuleVersion;

/// Errors returned by [`Snapshot::validate`](crate::code_server_model::Snapshot::validate).
///
/// Both variants represent construction-time inconsistencies that the
/// `would_*` operations assume can never occur. Hand-built snapshots
/// should validate before use.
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

    /// `current` and `old` carry the same version label. The two live slots
    /// must be distinguishable; equal labels indicate a constructor error.
    CurrentEqualsOld {
        /// The module whose state is inconsistent.
        module: Atom,
        /// The version label shared by both slots.
        version: ModuleVersion,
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
            Self::CurrentEqualsOld { module, version } => write!(
                f,
                "module `{module}` has current == old == {version}; versions must differ",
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
    fn current_equals_old_display_no_stray_quotes() {
        let err = CodeServerModelError::CurrentEqualsOld {
            module: Atom::from_str("my_module").unwrap(),
            version: ModuleVersion(std::borrow::Cow::Borrowed("1.2.3")),
        };
        let rendered = err.to_string();
        assert!(
            !rendered.contains('"'),
            "rendered string contains stray quotes: {rendered:?}",
        );
        assert!(
            rendered.contains("1.2.3"),
            "version missing from: {rendered:?}"
        );
    }
}
