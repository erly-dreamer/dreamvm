//! Typed reply shapes for the `code` module's RPC API.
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
//! - [`PathCache`] -- the `cache | nocache` flag accepted by the cache-aware
//!   path-management functions.
//! - [`PathNameOrDir`] -- the `atom() | file:filename()` union `del_path/1`
//!   accepts.
//! - [`AddPathOutcome`] -- result of `add_path/1`, `add_patha/1`,
//!   `add_pathz/1`.
//! - [`SetPathOutcome`] -- result of `set_path/1`.
//! - [`DelPathOutcome`] -- result of `del_path/1`.
//! - [`ReplacePathOutcome`] -- result of `replace_path/2,3`.
//! - [`LoadErrorReason`] names the shared error-atom family for the
//!   code-loading functions (`load_file/1`, `load_abs/1,2`, `load_binary/3`,
//!   `ensure_loaded/1`, `ensure_modules_loaded/1`).
//! - [`LoadOutcome`] -- `{module, Module} | {error, Reason}` result for the
//!   single-module load functions.
//! - [`EnsureModulesLoadedOutcome`] -- `ok | {error, [{Module, What}]}`
//!   result of `ensure_modules_loaded/1`.
//! - [`DeleteResult`] -- wraps the `delete/1` boolean as `deleted`.
//!
//! Reference: `lib/kernel/src/code.erl`.

use erly_etf::Term;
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
/// `load_binary/3` accepts any atom as its `Filename` argument, though,
/// and the code server stores and reports such a label verbatim, so a
/// loaded module's origin can be an atom outside that documented family.
///
/// Reference: `lib/kernel/src/code.erl:466-467`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleSource {
    /// The file path recorded for the module. Not guaranteed absolute:
    /// `load_binary/3` records its `Filename` argument verbatim, so a
    /// relative name can surface here.
    File(String),
    /// The module is preloaded (embedded in the VM boot image).
    /// OTP returns the atom `preloaded`.
    Preloaded,
    /// The module is Cover-compiled (see `m:cover`).
    /// OTP returns the atom `cover_compiled`.
    CoverCompiled,
    /// The module was loaded under this atom label. `load_binary/3`
    /// accepts any atom as its `Filename` argument, and the code server
    /// reports such a label back verbatim from `which/1`, `is_loaded/1`,
    /// and `all_loaded/0` even though it is outside the documented
    /// `loaded_filename()` family. Observed on pinned OTP 29.1.2.
    Label(Atom),
}

// ---------------------------------------------------------------------------
// ModuleEntry
// ---------------------------------------------------------------------------

/// One entry from the `code:all_loaded/0` list.
///
/// OTP returns `[{Module, Loaded}]` where `Module` is an atom and `Loaded`
/// is the module's recorded origin: a path string, one of the sentinel
/// atoms `'cover_compiled'` / `'preloaded'`, or (via `load_binary/3`'s
/// atom-accepting `Filename`) any other atom label.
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
/// - `loaded` is the loaded state. For file-backed modules the on-disk
///   file also matches what was loaded; preloaded and generated-code
///   modules report `loaded` without any on-disk comparison.
/// - `modified` is the mismatch state: the loaded code's MD5 differs from
///   the BEAM file the code path yields (a file changed since it was
///   loaded, or memory-loaded bytes that differ from the on-disk file).
/// - `removed` -- the module is loaded but the on-disk file no longer exists.
///
/// Reference: `lib/kernel/src/code.erl:2049`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleStatus {
    /// `not_loaded` -- the module is not currently loaded.
    NotLoaded,
    /// `loaded` names the loaded state. For file-backed modules the
    /// on-disk file matches what was loaded; preloaded and generated-code
    /// modules report `loaded` without an on-disk comparison.
    Loaded,
    /// `modified` is the mismatch state: the loaded code's MD5 differs
    /// from the BEAM file the code path yields (a file changed since it
    /// was loaded, or memory-loaded bytes that differ from the on-disk
    /// file).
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
/// whether processes holding a direct reference to the old code were
/// terminated.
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
    /// `true` when at least one process lingering in old code (holding a
    /// direct reference to it) was killed during the purge; `false` when no
    /// processes needed to be killed (either no old code existed, or no
    /// processes were holding references to it).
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
/// - `Purged`: OTP returned `true`; the purge was not blocked (old code
///   was removed, or no old code existed).
/// - `BlockedByProcess` -- OTP returned `false`; at least one process
///   still lingers in the old version (holds a direct reference to it) and
///   the purge was declined. This is
///   NOT an error -- it is a meaningful signal that the caller may need to
///   retry, wait, or take corrective action. Coercing it to an error would
///   hide information the caller needs.
///
/// Reference: `lib/kernel/src/code.erl:724-740` (soft_purge/1 -doc).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoftPurgeResult {
    /// `true` from OTP: the purge was not blocked. OTP returns `true` both
    /// when old code was purged and when there was no old code to purge,
    /// so this variant does not by itself establish that old code existed.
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
/// - `Embedded`: demand loading is disabled; modules must already be
///   loaded (e.g. by boot-time loading or an explicit load call) before
///   they are used.
///
/// Reference: `lib/kernel/src/code.erl:1278-1279`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeMode {
    /// `interactive` -- modules are loaded on demand from the code path.
    Interactive,
    /// `embedded` -- modules must be pre-loaded; demand loading is disabled.
    Embedded,
}

// ---------------------------------------------------------------------------
// PathCache
// ---------------------------------------------------------------------------

/// The `cache | nocache` flag accepted by the explicit-cache arities of the
/// code-path functions. This codec exposes encoders for all of them:
/// `add_path/2`, `add_patha/2`, `add_pathz/2`, the bulk `add_paths/2`,
/// `add_pathsa/2`, `add_pathsz/2`, `set_path/2`, and `replace_path/3`.
///
/// Controls whether the code server caches the directory's contents on
/// first traversal. Does not affect the reply shape.
///
/// Reference: `lib/kernel/src/code.erl:457-458` (`-define(is_cache(T), ...)`,
/// `-type cache() :: cache | nocache`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathCache {
    /// `cache` -- cache the directory's contents on first traversal.
    Cache,
    /// `nocache` -- do not cache; re-scan the directory on each lookup.
    NoCache,
}

// ---------------------------------------------------------------------------
// PathNameOrDir
// ---------------------------------------------------------------------------

/// The `Name :: atom() | Dir :: file:filename()` union `del_path/1` accepts.
///
/// OTP's `del_path/1` deletes a directory from the code path either by
/// application name (an atom; matches `.../Name[-Vsn]/ebin`) or by full
/// directory path (a string).
///
/// Reference: `lib/kernel/src/code.erl:1189-1209`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathNameOrDir {
    /// An application name atom, e.g. `mnesia`. OTP matches this against
    /// `.../mnesia[-Vsn]/ebin` on the code path.
    Name(Atom),
    /// A full directory path, e.g. `/usr/lib/erlang/lib/mnesia-4.21/ebin`.
    Dir(String),
}

// ---------------------------------------------------------------------------
// AddPathOutcome
// ---------------------------------------------------------------------------

/// Result of `code:add_path/1`, `code:add_patha/1`, or `code:add_pathz/1`.
///
/// All three share the identical `true | {error, bad_directory}` reply
/// shape; they differ only in where the directory lands in the code path
/// (last for `add_path`/`add_pathz`, first for `add_patha`).
///
/// Reference: `lib/kernel/src/code.erl:1018` (`add_path_ret()`),
/// `:1071` (`add_path/1`), `:1082` (`add_pathz/1`), `:1106` (`add_patha/1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddPathOutcome {
    /// `true` -- the directory was added (or already present).
    Added,
    /// `{error, bad_directory}` -- the argument is not the name of a
    /// directory.
    BadDirectory,
}

// ---------------------------------------------------------------------------
// SetPathOutcome
// ---------------------------------------------------------------------------

/// Result of `code:set_path/1`.
///
/// Reference: `lib/kernel/src/code.erl:1018-1022` (`set_path_ret()`,
/// `set_path/1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetPathOutcome {
    /// `true` -- the code path was replaced.
    Set,
    /// `{error, bad_directory}` -- at least one entry in the given path
    /// list is not a directory name.
    BadDirectory,
}

// ---------------------------------------------------------------------------
// DelPathOutcome
// ---------------------------------------------------------------------------

/// Result of `code:del_path/1`.
///
/// Reference: `lib/kernel/src/code.erl:1189-1209`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelPathOutcome {
    /// `true` -- the directory was found and removed from the code path.
    Deleted,
    /// `false` -- the directory was not found on the code path.
    NotFound,
    /// `{error, bad_name}` -- the argument is not a valid name or
    /// directory.
    BadName,
}

// ---------------------------------------------------------------------------
// ReplacePathOutcome
// ---------------------------------------------------------------------------

/// Result of `code:replace_path/2` or `code:replace_path/3`.
///
/// `BadArg` omits OTP's documented `{badarg, [Name, Dir]}` payload, whose
/// list echoes the two arguments the caller passed, and keeps only the
/// outcome.
///
/// Reference: `lib/kernel/src/code.erl:1228-1266`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacePathOutcome {
    /// `true` -- the directory named `Name` was replaced by `Dir`, or (if
    /// `Name` did not already exist in the code path) `Dir` was appended.
    Replaced,
    /// `{error, bad_name}` -- `Name` was not found and could not be
    /// resolved to a code-path entry.
    BadName,
    /// `{error, bad_directory}` -- `Dir` does not exist.
    BadDirectory,
    /// `{error, {badarg, [Name, Dir]}}` -- `Name` or `Dir` is invalid.
    BadArg,
}

// ---------------------------------------------------------------------------
// LoadErrorReason
// ---------------------------------------------------------------------------

/// The shared `Reason` / `What` atom family for the code-loading functions.
///
/// OTP's `load_error_rsn()` covers `badfile | nofile | not_purged |
/// on_load_failure | sticky_directory` (`lib/kernel/src/code.erl:459-463`).
/// `load_binary/3` additionally reaches `badarg` (its own `modp/1` filename
/// guard; `What :: badarg | load_error_rsn()`, line 666).
/// `ensure_loaded/1` additionally reaches `embedded` (its own spec,
/// line 580: `What :: embedded | badfile | nofile | on_load_failure`) --
/// `not_purged`, `sticky_directory`, and `badarg` are not reachable from
/// `ensure_loaded/1`, but the decoder does not enforce that restriction
/// per-call; an unexpected variant from a given call is still a real OTP
/// atom, just not one that call's own doc lists.
///
/// Reference: `lib/kernel/src/code.erl:459-463`, `:580`, `:666`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadErrorReason {
    /// `badfile` -- the object code has an incorrect format, or the module
    /// name inside it does not match the requested module name.
    BadFile,
    /// `nofile` -- no file with object code was found.
    NoFile,
    /// `not_purged` -- an old version of the code already exists and has
    /// not been purged.
    NotPurged,
    /// `on_load_failure` -- the module's `-on_load` function raised or
    /// returned anything other than `ok`.
    OnLoadFailure,
    /// `sticky_directory` -- the object code resides in a sticky directory.
    StickyDirectory,
    /// `embedded` -- `ensure_loaded/1` only: the code server is in
    /// `embedded` mode, which does not load modules on demand.
    Embedded,
    /// `badarg` -- `load_binary/3` only: the `Filename` argument failed the
    /// `modp/1` guard (not a valid atom or printable-character list).
    BadArg,
}

// ---------------------------------------------------------------------------
// LoadOutcome
// ---------------------------------------------------------------------------

/// Result of a single-module code-loading function: `load_file/1`,
/// `load_abs/1,2`, `load_binary/3`, or `ensure_loaded/1`.
///
/// OTP type: `load_ret() :: {error, load_error_rsn()} | {module, module()}`
/// (`lib/kernel/src/code.erl:464-465`), widened per-call as documented on
/// [`LoadErrorReason`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    /// `{module, Module}` -- the module loaded successfully.
    Loaded(Atom),
    /// `{error, Reason}` -- the load failed.
    Failed(LoadErrorReason),
}

// ---------------------------------------------------------------------------
// EnsureModulesLoadedOutcome
// ---------------------------------------------------------------------------

/// Result of `code:ensure_modules_loaded/1`.
///
/// Unlike the single-module load functions, this call reports a list of
/// per-module failures rather than stopping at the first one.
///
/// OTP type: `'ok' | {'error', [{Module, What}]}` where
/// `What :: badfile | nofile | on_load_failure`
/// (`lib/kernel/src/code.erl:1314-1317`).
///
/// Reference: `lib/kernel/src/code.erl:1302-1347`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureModulesLoadedOutcome {
    /// `ok` -- every module in the input list is now loaded.
    AllLoaded,
    /// `{error, [{Module, What}]}` -- one or more modules failed to load;
    /// modules that loaded successfully are not listed.
    Failed(Vec<(Atom, LoadErrorReason)>),
}

// ---------------------------------------------------------------------------
// DeleteResult
// ---------------------------------------------------------------------------

/// Result of `code:delete/1`.
///
/// OTP returns `true` if the current version of `Module` became old
/// (the delete succeeded), `false` if `Module` has old code that must be
/// purged first, or if `Module` is not a loaded module. Both are success;
/// `deleted` tells the caller which happened. Mirrors [`PurgeResult`]'s
/// "informational bool on a struct" shape.
///
/// Reference: `lib/kernel/src/code.erl:690-702`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteResult {
    /// `true` when the current code became old; `false` when old code
    /// already existed and needed to be purged first, or `Module` was not
    /// loaded.
    pub deleted: bool,
}

/// Object code returned by `code:get_object_code/1`.
///
/// Move `binary` directly into `code:load_binary/3` on another node without
/// copying the BEAM bytes. `filename` is the object-code file the code
/// server located on its code path, which need not match any source path
/// recorded for a previously loaded module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectCode {
    /// Module named by the returned BEAM file.
    pub module: Atom,
    /// Complete BEAM object-code bytes.
    pub binary: Vec<u8>,
    /// Path to the located object-code file. The code server builds it by
    /// appending the object-file extension during code-path lookup.
    pub filename: String,
}

/// One input to `code:atomic_load/1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomicLoadItem {
    /// Find and load this module from the peer's code path.
    Module(Atom),
    /// Load the supplied BEAM bytes under `module`.
    Binary {
        /// Expected module name.
        module: Atom,
        /// Filename recorded for the loaded module.
        filename: String,
        /// Complete BEAM object-code bytes.
        binary: Vec<u8>,
    },
}

/// Per-module failure reason returned by `code:atomic_load/1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomicLoadErrorReason {
    /// The object code is malformed or names another module.
    BadFile,
    /// No object-code file exists on the code path.
    NoFile,
    /// The module contains an `-on_load` function.
    OnLoadNotAllowed,
    /// The same module occurs more than once in the request.
    Duplicated,
    /// An old version still exists and has not been purged.
    NotPurged,
    /// The object code resides in a sticky directory.
    StickyDirectory,
    /// A previous `-on_load` function has not completed.
    PendingOnLoad,
}

/// Result of `code:atomic_load/1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomicLoadOutcome {
    /// Every requested module was loaded at the same instant.
    Loaded,
    /// No module was loaded; these modules failed either the preparation
    /// step or the final atomic load step (OTP's `finish_loading`).
    Failed(Vec<(Atom, AtomicLoadErrorReason)>),
}

/// Documentation source consulted by `code:get_doc/2`.
///
/// Sources are attempted in slice order. OTP's default is EEP-48 first,
/// followed by debug information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocSource {
    /// Read the EEP-48 `Docs` chunk.
    Eep48,
    /// Generate EEP-48 documentation from abstract debug information.
    DebugInfo,
}

/// Result of `code:get_doc/1,2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocOutcome {
    /// An EEP-48 `docs_v1` record, preserved as an ETF term.
    Found(Term),
    /// OTP's reason atom, including `non_existing`, `missing`, or a POSIX
    /// file error such as `enoent`.
    Failed(Atom),
}

/// Result of `code:get_debug_info/1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugInfo {
    /// OTP returned `none`; the loaded module has no debug-line metadata.
    None,
    /// The debug-line entries, preserved as ETF terms.
    ///
    /// Each OTP 29 entry is `{Line, Map}` where the map contains
    /// `frame_size`, `vars`, and `calls`.
    Lines(Vec<Term>),
}
