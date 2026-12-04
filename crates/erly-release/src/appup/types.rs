//! Public types for the `.appup` view.
//!
//! All structs and enums here are `Send + Sync + 'static`. No borrows
//! into the source `Term`; every value is owned.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Top-level
// ---------------------------------------------------------------------------

/// A parsed `.appup` file: the current version, the list of upgrade
/// instruction sequences (one per source version pattern), and the
/// analogous downgrade sequences.
///
/// `upgrades` and `downgrades` preserve source order. OTP's
/// `appup_search_for_version/2` walks these lists linearly and stops at
/// the first match; reordering changes matcher behaviour for overlapping
/// regex entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appup {
    /// The current application version (OTP calls this `Vsn`).
    pub current_vsn: Version,
    /// Upgrade instruction sequences, one per `UpFromVsn` entry.
    pub upgrades: Vec<VersionedInstructions>,
    /// Downgrade instruction sequences, one per `DownToVsn` entry.
    pub downgrades: Vec<VersionedInstructions>,
}

/// A single `{FromOrToVsn, Instructions}` pair within an appup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedInstructions {
    /// The version (or regex pattern) this instruction sequence applies to.
    pub from_or_to: VersionMatch,
    /// The ordered list of release upgrade instructions.
    pub instructions: Vec<Instruction>,
}

/// A version specifier in the appup: either an exact string or a regex
/// binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionMatch {
    /// An exact version string (OTP `string()`).
    Exact(Version),
    /// A PCRE regex binary (OTP `binary()`). erly_release::appup surfaces the
    /// raw bytes; it does not execute the regex.
    Regex(VersionRegex),
}

/// A version string (OTP `string()`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub String);

/// A regex version pattern (OTP `binary()`), carried as raw bytes.
///
/// OTP encodes these as ETF binaries (e.g. `<<"^10\\.0$">>`). The
/// canonical interpretation is OTP `re` PCRE syntax. erly_release::appup does
/// not execute the regex; tool builders pick their own engine.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VersionRegex(pub Vec<u8>);

// ---------------------------------------------------------------------------
// Instruction
// ---------------------------------------------------------------------------

/// Every documented `.appup` instruction variant.
///
/// The OTP doc groups these into high-level (the ones developers write)
/// and low-level (the post-`systools` forms that `release_handler` drives
/// directly). Both groups appear in practice; erly_release::appup surfaces all of
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instruction {
    // ---- High-level instructions ----------------------------------------
    /// `{update, Mod, ...}`: synchronized code replacement.
    ///
    /// OTP documents eight wire forms across six tuple arities (2, 3, 4, 6,
    /// 7, 8). The 3-tuple arity covers three semantic forms: the supervisor
    /// flag form, change-only, and dep-modules-only. All eight are normalised
    /// into a single [`UpdateInstruction`] with defaults filled in during
    /// parsing.
    Update(UpdateInstruction),

    /// `{load_module, Mod}` / `{load_module, Mod, DepMods}` /
    /// `{load_module, Mod, PrePurge, PostPurge, DepMods}`.
    LoadModule(LoadModuleInstruction),

    /// `{add_module, Mod}` / `{add_module, Mod, DepMods}`.
    AddModule(AddModuleInstruction),

    /// `{delete_module, Mod}` / `{delete_module, Mod, DepMods}`.
    DeleteModule(DeleteModuleInstruction),

    /// `{add_application, Application}` /
    /// `{add_application, Application, Type}`.
    AddApplication(AddApplicationInstruction),

    /// `{remove_application, Application}`.
    RemoveApplication {
        /// The application atom.
        application: Atom,
    },

    /// `{restart_application, Application}`.
    RestartApplication {
        /// The application atom.
        application: Atom,
    },

    /// `restart`, a bare action-level atom accepted by `systools_rc`.
    Restart,

    /// `reboot`, a bare action-level atom accepted by `systools_rc`.
    Reboot,

    // ---- Low-level instructions -----------------------------------------
    /// `{load_object_code, {App, Vsn, [Mod]}}`.
    LoadObjectCode {
        /// Application name.
        application: Atom,
        /// Application version string.
        vsn: Version,
        /// Modules to read from disk.
        modules: Vec<Atom>,
    },

    /// `point_of_no_return`, a bare atom.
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

    /// `restart_new_emulator`, a bare atom.
    RestartNewEmulator,

    /// `restart_emulator`, a bare atom.
    RestartEmulator,
}

// ---------------------------------------------------------------------------
// UpdateInstruction and its sub-types
// ---------------------------------------------------------------------------

/// A fully-materialised `update` instruction with all defaults filled in.
///
/// OTP documents eight wire forms across six tuple arities (2, 3, 4, 6,
/// 7, 8). The 3-tuple arity covers three semantic forms: the supervisor
/// flag form `{update, Mod, supervisor}`, the change form
/// `{update, Mod, Change}`, and the dep-modules form
/// `{update, Mod, DepMods}`. `from_term` normalises all eight forms into
/// this struct so callers always see one concrete shape. The supervisor
/// shorthand uses OTP's `systools_rc` expansion, so it materialises as
/// `static`, `default`, `{advanced, []}`, brutal purges, and no dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInstruction {
    /// The module being updated.
    pub module: Atom,
    /// `static` or `dynamic` (default: `dynamic`; supervisor shorthand:
    /// `static`).
    pub mod_type: ModType,
    /// Suspend timeout (default: `Default`).
    pub timeout: SuspendTimeout,
    /// Code change kind (default: `Soft`; supervisor shorthand:
    /// `Advanced([])`).
    pub change: Change,
    /// Pre-purge policy (default: `BrutalPurge`).
    pub pre_purge: PurgeKind,
    /// Post-purge policy (default: `BrutalPurge`).
    pub post_purge: PurgeKind,
    /// Dependent modules (default: `[]`).
    pub dep_modules: Vec<Atom>,
}

/// Whether a module uses dynamic or static code replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModType {
    /// The module spontaneously switches to new code. Default.
    Dynamic,
    /// The new version is always loaded before the process changes code.
    Static,
}

/// Timeout for `sys:suspend` during an `update`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuspendTimeout {
    /// Use the system default (the atom `default`, or omitted).
    Default,
    /// Wait indefinitely (the atom `infinity`).
    Infinity,
    /// Explicit milliseconds. OTP says `int() > 0`; we use [`NonZeroU64`]
    /// which makes the constraint structurally enforced. Erlang bignums that
    /// overflow `u64` surface as [`AppupError::BadInstructionField`](super::AppupError::BadInstructionField).
    ///
    /// [`NonZeroU64`]: std::num::NonZeroU64
    Millis(std::num::NonZeroU64),
}

/// Code-change mode for an `update` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Simple module swap with no `code_change/3` callback needed. Default.
    Soft,
    /// Advanced change: pass `Extra` to the `code_change/3` callback.
    Advanced(Term),
}

/// What to do with processes running the old code, both before the new
/// code loads (`pre_purge`) and after it has loaded (`post_purge`). The
/// same policy plays a different role in each slot (OTP
/// `release_handler_1` and `release_handler`):
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeKind {
    /// Kill processes running old code. As a pre-purge this always
    /// succeeds (any old-code process is killed before the load). As a
    /// post-purge the load itself only attempts a soft purge and records
    /// busy modules; once the release is made permanent, whatever still
    /// runs the old code is killed.
    BrutalPurge,
    /// As a pre-purge: fail the script evaluation with
    /// `{error, {old_processes, Mod}}` when any process still runs the
    /// module's old code, instead of killing them. As a post-purge: after
    /// the load the handler retries a soft purge on a timer; processes
    /// that still run the old code stay alive and the old code is kept
    /// until they leave it.
    SoftPurge,
}

// ---------------------------------------------------------------------------
// LoadModule / AddModule / DeleteModule
// ---------------------------------------------------------------------------

/// A `load_module` instruction with defaults materialised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadModuleInstruction {
    /// The module being loaded.
    pub module: Atom,
    /// Pre-purge policy (default: `BrutalPurge`).
    pub pre_purge: PurgeKind,
    /// Post-purge policy (default: `BrutalPurge`).
    pub post_purge: PurgeKind,
    /// Dependent modules (default: `[]`).
    pub dep_modules: Vec<Atom>,
}

/// An `add_module` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddModuleInstruction {
    /// The new module.
    pub module: Atom,
    /// Dependent modules (default: `[]`).
    pub dep_modules: Vec<Atom>,
}

/// A `delete_module` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteModuleInstruction {
    /// The module to remove.
    pub module: Atom,
    /// Dependent modules (default: `[]`).
    pub dep_modules: Vec<Atom>,
}

// ---------------------------------------------------------------------------
// AddApplication
// ---------------------------------------------------------------------------

/// An `add_application` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddApplicationInstruction {
    /// The application to add.
    pub application: Atom,
    /// Start type (default: `Permanent`).
    pub start_type: ApplicationStartType,
}

/// How an added application should be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplicationStartType {
    /// Load and start as a permanent application. Default.
    Permanent,
    /// Load and start as transient.
    Transient,
    /// Load and start as temporary.
    Temporary,
    /// Load only; do not start.
    Load,
    /// Neither load nor start (but load module code).
    None,
}

// ---------------------------------------------------------------------------
// Low-level instruction types
// ---------------------------------------------------------------------------

/// `{load, {Mod, PrePurge, PostPurge}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadLowInstruction {
    /// The module to load.
    pub module: Atom,
    /// Pre-purge policy.
    pub pre_purge: PurgeKind,
    /// Post-purge policy.
    pub post_purge: PurgeKind,
}

/// `{remove, {Mod, PrePurge, PostPurge}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveLowInstruction {
    /// The module to make old.
    pub module: Atom,
    /// Pre-purge policy.
    pub pre_purge: PurgeKind,
    /// Post-purge policy.
    pub post_purge: PurgeKind,
}

/// One element of a `suspend` target list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuspendTarget {
    /// Bare module atom; uses the default timeout.
    Module(Atom),
    /// `{Mod, Timeout}` tuple with an explicit timeout.
    WithTimeout {
        /// The module.
        module: Atom,
        /// The suspend timeout.
        timeout: SuspendTimeout,
    },
}

/// Direction for a `code_change` instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeChangeMode {
    /// Upgrading (the default when `Mode` is omitted).
    Up,
    /// Downgrading.
    Down,
}

/// Source of nodes for a `sync_nodes` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncNodesSource {
    /// An explicit list of node atoms.
    Explicit(Vec<Atom>),
    /// An MFA that returns a node list at runtime.
    Mfa {
        /// Module.
        module: Atom,
        /// Function.
        function: Atom,
        /// Arguments.
        args: Vec<Term>,
    },
}
