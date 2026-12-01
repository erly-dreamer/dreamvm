//! Public types for the `.relup` view.
//!
//! All structs and enums here are `Send + Sync + 'static`. No borrows
//! into the source `Term`; every value is owned.

use erly_etf::Term;
use erly_symbols::Atom;

pub use crate::appup::{
    CodeChangeMode, LoadLowInstruction, PurgeKind, RemoveLowInstruction, SuspendTarget,
    SuspendTimeout, SyncNodesSource,
};

// ---------------------------------------------------------------------------
// Top-level
// ---------------------------------------------------------------------------

/// A parsed `.relup` file: the current release version, the list of upgrade
/// scripts (one per earlier version), and the analogous downgrade scripts.
///
/// `upgrades` and `downgrades` preserve source order. OTP's
/// `release_handler` selects the script positionally; reordering would
/// change which script runs for a given `UpFromVsn`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relup {
    /// The current release version (OTP calls this `Vsn`).
    pub current_vsn: Version,
    /// Upgrade scripts, one per `{UpFromVsn, Descr, Instructions}` entry.
    pub upgrades: Vec<VersionedScript>,
    /// Downgrade scripts, one per `{DownToVsn, Descr, Instructions}` entry.
    pub downgrades: Vec<VersionedScript>,
}

/// A single `{FromOrToVsn, Descr, Instructions}` triple within a relup.
///
/// Note: this is a **3-tuple** (not a 2-tuple like appup). `Descr` is an
/// opaque term carried through unchanged; callers inspect it themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedScript {
    /// The version this script upgrades from (or downgrades to).
    pub from_or_to: Version,
    /// Opaque description term passed through by the release_handler on
    /// `install_release/1,2`. Not validated by this crate.
    pub descr: Term,
    /// The ordered list of low-level release upgrade instructions.
    pub instructions: Vec<LowLevelInstruction>,
}

/// A release version string (OTP `string()`).
///
/// Relup files do **not** support binary-regex version matching -- that
/// resolution happens at appup-translation time inside `systools:make_relup`.
/// A binary at this position is a parse error
/// ([`super::error::RelupError::MalformedVersion`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub String);

// ---------------------------------------------------------------------------
// LowLevelInstruction
// ---------------------------------------------------------------------------

/// Every low-level instruction variant that may appear in a `.relup` file.
///
/// This is a strict subset of `crate::appup::Instruction` -- the 14 low-level
/// forms only. High-level forms (`update`, `load_module`, etc.) cannot appear
/// in a relup (they are translated by `systools:make_relup`) and surface as
/// [`super::error::RelupError::HighLevelInstructionInRelup`].
///
/// Per-variant struct types are re-exported from `erly_release::appup` (via the
/// crate root) so the two crates share one definition of each shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LowLevelInstruction {
    /// `{load_object_code, {App, Vsn, [Mod]}}`.
    LoadObjectCode {
        /// Application name.
        application: Atom,
        /// Application version string.
        vsn: Version,
        /// Modules to read from disk.
        modules: Vec<Atom>,
    },

    /// `point_of_no_return` -- bare atom.
    PointOfNoReturn,

    /// `{load, {Mod, PrePurge, PostPurge}}`.
    Load(LoadLowInstruction),

    /// `{remove, {Mod, PrePurge, PostPurge}}`.
    Remove(RemoveLowInstruction),

    /// `{purge, [Mod]}`.
    Purge(Vec<Atom>),

    /// `{suspend, [Mod | {Mod, Timeout}]}`.
    Suspend(Vec<SuspendTarget>),

    /// `{resume, [Mod]}`.
    Resume(Vec<Atom>),

    /// `{code_change, [{Mod, Extra}]}` /
    /// `{code_change, Mode, [{Mod, Extra}]}`.
    CodeChange {
        /// `up` (default) or `down`.
        mode: CodeChangeMode,
        /// Per-module extra terms.
        targets: Vec<(Atom, Term)>,
    },

    /// `{stop, [Mod]}`.
    Stop(Vec<Atom>),

    /// `{start, [Mod]}`.
    Start(Vec<Atom>),

    /// `{sync_nodes, Id, [Node]}` / `{sync_nodes, Id, {M, F, A}}`.
    SyncNodes {
        /// Synchronisation identifier (any term).
        id: Term,
        /// Either an explicit node list or an MFA that returns one.
        nodes: SyncNodesSource,
    },

    /// `{apply, {M, F, A}}`.
    Apply {
        /// Module.
        module: Atom,
        /// Function.
        function: Atom,
        /// Arguments (any terms).
        args: Vec<Term>,
    },

    /// `restart_new_emulator` -- bare atom.
    RestartNewEmulator,

    /// `restart_emulator` -- bare atom.
    RestartEmulator,
}
