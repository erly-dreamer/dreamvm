//! Typed reply shapes for the `code` BIF family.
//!
//! - [`ModuleEntry`] -- one element of the `all_loaded/0` list.
//! - [`ModuleSource`] -- the file-or-special-atom where a module lives.
//! - [`ModuleStatus`] -- the four states `module_status/1` returns.
//! - [`CodeMode`] -- the two `get_mode/0` values (`interactive`, `embedded`).
//! - [`PurgeResult`] -- wraps the `purge/1` boolean as `did_kill`.
//! - [`SoftPurgeResult`] -- the two-variant sum for `soft_purge/1`. The
//!   caller must distinguish "purge succeeded" from "purge was blocked
//!   because a process is still using the old version"; that is why this
//!   is a sum type rather than a boolean.
//!
//! Reference: `lib/kernel/src/code.erl` and
//! `lib/kernel/doc/references/code.md`.

use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// ModuleSource
// ---------------------------------------------------------------------------

/// Where a module's object code lives.
///
/// Returned by `code:all_loaded/0` (as the `Loaded` field per module) and
/// by `code:which/1`.
///
/// OTP declares this as `loaded_filename() | non_existing` where
/// `loaded_filename() = file:filename() | 'cover_compiled' | 'preloaded'`.
///
/// Reference: `lib/kernel/src/code.erl:466-467`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleSource {
    /// The module was loaded from this absolute file path.
    File(String),
    /// The module is preloaded (embedded in the VM boot image).
    /// OTP returns the atom `preloaded`.
    Preloaded,
    /// The module is Cover-compiled (see `m:cover`).
    /// OTP returns the atom `cover_compiled`.
    CoverCompiled,
}

// ---------------------------------------------------------------------------
// ModuleEntry
// ---------------------------------------------------------------------------

/// One entry from the `code:all_loaded/0` list.
///
/// OTP returns `[{Module, Loaded}]` where `Module` is an atom and `Loaded`
/// is a `loaded_filename()` (`file:filename() | 'cover_compiled' |
/// 'preloaded'`).
///
/// Reference: `lib/kernel/src/code.erl:794-797`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleEntry {
    /// The module atom.
    pub module: Atom,
    /// Where the module's object code lives.
    pub source: ModuleSource,
}

// ---------------------------------------------------------------------------
// ModuleStatus
// ---------------------------------------------------------------------------

/// The four states `code:module_status/1` returns.
///
/// OTP type: `-type module_status() :: not_loaded | loaded | modified | removed`.
///
/// - `not_loaded` -- the module is not currently loaded.
/// - `loaded` -- the module is loaded and the on-disk file matches.
/// - `modified` -- the module is loaded but the on-disk file has changed
///   since it was loaded.
/// - `removed` -- the module is loaded but the on-disk file no longer exists.
///
/// Reference: `lib/kernel/src/code.erl:2049`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleStatus {
    /// `not_loaded` -- the module is not currently loaded.
    NotLoaded,
    /// `loaded` -- the module is loaded and the on-disk file matches.
    Loaded,
    /// `modified` -- the module is loaded but the on-disk file changed
    /// since it was loaded.
    Modified,
    /// `removed` -- the module is loaded but the on-disk file no longer
    /// exists.
    Removed,
}

// ---------------------------------------------------------------------------
// PurgeResult
// ---------------------------------------------------------------------------

/// Result of `code:purge/1`.
///
/// OTP returns `true` if any process needed to be killed during the purge,
/// `false` otherwise. Both branches are success; `did_kill` tells the caller
/// whether processes running old code were terminated.
///
/// The canonical pair `{WasOld, DidKill}` is produced by
/// `erts_code_purger:purge/1` (see `erts/preloaded/src/erts_code_purger.erl:105-110`),
/// but `code_server:do_purge/1` discards `WasOld` and surfaces only `DidKill`
/// to callers (`lib/kernel/src/code_server.erl:1202-1204`). The `code:purge/1`
/// docstring describes this as: "Returns `true` if successful and any process
/// is needed to be killed, otherwise `false`."
///
/// Reference: `lib/kernel/src/code.erl` `purge/1` -doc;
/// `lib/kernel/src/code_server.erl:1202-1204`;
/// `erts/preloaded/src/erts_code_purger.erl:105-110`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeResult {
    /// `true` when at least one process executing old code was killed during
    /// the purge; `false` when no processes needed to be killed (either no
    /// old code existed, or no processes were holding references to it).
    pub did_kill: bool,
}

// ---------------------------------------------------------------------------
// SoftPurgeResult
// ---------------------------------------------------------------------------

/// Result of `code:soft_purge/1`.
///
/// This is a semantic sum, not a boolean: the two outcomes have different
/// meanings to the caller and must NOT be collapsed into a single `Ok(bool)`.
///
/// - `Purged` -- OTP returned `true`; the old code has been removed.
/// - `BlockedByProcess` -- OTP returned `false`; at least one process is
///   still executing the old version and the purge was declined. This is
///   NOT an error -- it is a meaningful signal that the caller may need to
///   retry, wait, or take corrective action. Coercing it to an error would
///   hide information the caller needs.
///
/// Reference: `lib/kernel/src/code.erl:738-740`;
/// `lib/kernel/doc/references/code.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoftPurgeResult {
    /// `true` from OTP: the old code has been purged.
    Purged,
    /// `false` from OTP: the purge was declined because at least one
    /// process is still using the old version. Not an error; the caller
    /// decides how to handle it.
    BlockedByProcess,
}

// ---------------------------------------------------------------------------
// CodeMode
// ---------------------------------------------------------------------------

/// The two operating modes of the BEAM code server.
///
/// OTP type: `-spec get_mode() -> 'embedded' | 'interactive'`.
///
/// - `Interactive` -- the code server loads modules from the code path
///   on demand. This is the normal boot-time mode.
/// - `Embedded` -- the code server requires modules to be pre-loaded via
///   `code:load_binary/3`; demand loading is disabled.
///
/// Reference: `lib/kernel/src/code.erl:1278-1279`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeMode {
    /// `interactive` -- modules are loaded on demand from the code path.
    Interactive,
    /// `embedded` -- modules must be pre-loaded; demand loading is disabled.
    Embedded,
}
