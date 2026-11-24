//! Core data types: Snapshot, ModuleState, ModuleVersion.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use erly_symbols::{Atom, Pid};

use crate::code_server_model::CodeServerModelError;

/// A point-in-time snapshot of the BEAM code server's loaded-module table.
///
/// Each entry maps a module name ([`Atom`]) to its [`ModuleState`]: which
/// version is current, which (if any) is old, and which processes are holding
/// references to the old version.
///
/// Snapshots are immutable values. The four `would_*` operations each return a
/// new `Snapshot` describing the state after the operation; the original is
/// unchanged. This lets analyzers explore hypothetical sequences of operations
/// without defensive cloning at each branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The loaded-module table. Modules absent from this map are not loaded.
    pub modules: BTreeMap<Atom, ModuleState>,
}

impl Default for Snapshot {
    /// Returns an empty snapshot: no modules loaded. This is the starting
    /// state from which any sequence of `would_*` operations can be applied.
    fn default() -> Self {
        Self {
            modules: BTreeMap::new(),
        }
    }
}

impl Snapshot {
    /// Validate the snapshot's internal invariants.
    ///
    /// Two invariants are checked across all modules:
    ///
    /// - `holders_of_old` non-empty implies `old` is `Some`. A process cannot
    ///   hold a reference to an old version that does not exist.
    /// - `current` and `old` (when both are `Some`) must differ. A module
    ///   cannot have two live versions with the same label.
    ///
    /// Hand-constructed snapshots should call this before passing them to
    /// operations. Snapshots derived from a live node via `erly-cluster`
    /// satisfy both invariants by construction.
    ///
    /// # Errors
    ///
    /// Returns the first [`CodeServerModelError`] encountered while walking
    /// the modules.
    pub fn validate(&self) -> Result<(), CodeServerModelError> {
        for (module, state) in &self.modules {
            if !state.holders_of_old.is_empty() && state.old.is_none() {
                return Err(CodeServerModelError::HoldersWithoutOld {
                    module: module.clone(),
                    holders: state.holders_of_old.clone(),
                });
            }
            if let (Some(current), Some(old)) = (&state.current, &state.old)
                && current == old
            {
                return Err(CodeServerModelError::CurrentEqualsOld {
                    module: module.clone(),
                    version: current.clone(),
                });
            }
        }
        Ok(())
    }
}

/// The code server's state for one module.
///
/// OTP allows at most two live versions of any module simultaneously: a
/// `current` version (reached by fully-qualified calls) and an `old` version
/// (still executing in processes that have not yet made an FQ call). Loading
/// a third version triggers an automatic purge of the existing old.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleState {
    /// The current loaded version. `None` if the module is not loaded.
    ///
    /// The version value is whatever label the caller assigns -- typically
    /// the `-vsn` attribute value or a synthetic MD5-based identifier for
    /// modules that do not declare one. This crate treats versions as opaque
    /// labels.
    pub current: Option<ModuleVersion>,

    /// The previous version, kept alive while processes are still executing it.
    /// `None` if nothing was previously loaded or if the previous version has
    /// been purged.
    pub old: Option<ModuleVersion>,

    /// Processes holding a reference to the `old` version. Empty when `old`
    /// is `None`. Populated by `erly-cluster` snapshotting a live node, or
    /// by hand-construction in tests.
    pub holders_of_old: BTreeSet<Pid>,
}

/// An opaque version label for a loaded module.
///
/// The strategy for deriving a label from BEAM bytes (vsn attribute, MD5 of
/// the `Code` chunk, etc.) is a higher-layer HCR-safety policy decision, not
/// this crate's concern. This crate treats versions as opaque strings:
/// equality means "the same version", inequality means "different versions".
#[derive(Debug, Clone, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub struct ModuleVersion(pub Cow<'static, str>);

impl std::fmt::Display for ModuleVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
