//! Scheduler-facing requests for explicit `code:*` operations.
//!
//! The interpreter validates BEAM arguments and hands normalized requests to
//! the scheduler. The scheduler owns blocking workers, generation changes,
//! `on_load` processes, and publication. Keeping the interface here avoids a
//! dependency from the interpreter back to `dreamvm-sched`.

use std::path::PathBuf;
use std::sync::Arc;

use dreamvm_code_server::LoadedFilename;
use dreamvm_process::TrapFuture;
use dreamvm_term::{OffHeapTerm, Pid};
use erly_symbols::Atom;

/// Private result tag for an off-thread release-registry check.
#[doc(hidden)]
pub const RELEASE_INSTALL_CHECK_MARKER: &str = "$dreamvm_release_install_check";

/// Decision atoms carried by a release-registry check result.
#[doc(hidden)]
pub const RELEASE_INSTALL_MISMATCH: &str = "mismatch";
#[doc(hidden)]
pub const RELEASE_INSTALL_CONTINUE: &str = "continue";

/// A prepared input for `code:atomic_load/1`.
#[doc(hidden)]
pub enum AtomicLoadInput {
    /// Resolve this module through the VM code path.
    Module(Atom),
    /// Load the supplied BEAM bytes and retain the advisory filename.
    Binary {
        /// Module name the bytes are expected to declare.
        module: Atom,
        /// Advisory filename reported by `code:which/1` after publication.
        filename: LoadedFilename,
        /// Raw `.beam` container bytes.
        bytes: Vec<u8>,
    },
}

/// Which module-status result shape the caller requested.
#[doc(hidden)]
pub enum ModuleStatusRequest {
    /// `code:module_status/0`: report every loaded module.
    All,
    /// `code:module_status/1` with a single module argument.
    One(Atom),
    /// `code:module_status/1` with a list of modules.
    Many(Vec<Atom>),
}

/// Normalized work accepted by the scheduler-owned code service.
///
/// Each variant is one `code:*` call the interpreter has already validated:
/// argument shapes are checked at the BIF boundary, so the scheduler receives
/// typed values rather than raw terms.
#[doc(hidden)]
pub enum CodeServiceOperation {
    /// `code:ensure_loaded/1`.
    EnsureLoaded(Atom),
    /// `code:ensure_modules_loaded/1`.
    EnsureModulesLoaded(Vec<Atom>),
    /// `code:load_file/1`: resolve the module through the code path.
    LoadFile(Atom),
    /// `code:load_abs/1`: load from an explicit path with no `.beam` suffix.
    LoadAbs {
        /// Module name derived from the path's basename.
        module: Atom,
        /// Absolute path, suffix already appended.
        path: PathBuf,
    },
    /// `code:load_binary/3`.
    LoadBinary {
        /// Module name the binary is expected to declare.
        module: Atom,
        /// Advisory filename reported by `code:which/1` after publication.
        filename: LoadedFilename,
        /// Container bytes, held off-heap so the load does not copy them.
        binary: OffHeapTerm,
    },
    /// `code:atomic_load/1`: prepare and commit a set of modules as one unit.
    AtomicLoad(Vec<AtomicLoadInput>),
    /// `code:finish_loading/1`: commit modules already prepared.
    FinishLoading(Vec<AtomicLoadInput>),
    /// `code:all_available/0`.
    AllAvailable,
    /// `code:module_status/0,1`.
    ModuleStatus(ModuleStatusRequest),
    /// `code:modified_modules/0`.
    ModifiedModules,
    /// `code:stick_dir/1` (`stick` true) and `code:unstick_dir/1` (false).
    StickDir {
        /// Directory to mark sticky or clear.
        path: PathBuf,
        /// `true` for `stick_dir/1`, `false` for `unstick_dir/1`.
        stick: bool,
    },
    /// `code:add_path/1` family.
    AddPath {
        /// Directory to insert into the code path.
        path: PathBuf,
        /// `true` for `code:add_patha/1,2`, which inserts at the head.
        prepend: bool,
    },
    /// `code:replace_path/2`.
    ReplacePath {
        /// Application name whose path entry is replaced.
        application: String,
        /// Replacement directory.
        path: PathBuf,
    },
    /// `code:which/1`.
    Which(Atom),
    /// `code:where_is_file/1`.
    WhereIsFile(String),
    /// Off-thread release-registry check behind `release_handler` installs.
    ReleaseInstallCheck {
        /// Release root directory to inspect.
        root: PathBuf,
        /// Release version being installed.
        vsn: String,
    },
}

/// Per-scheduler submission handle installed in [`crate::ProcessBifCtx`].
///
/// Implementations must return a future that resolves only after scheduler
/// publication (or rollback) is complete. Dropping the future cancels the
/// caller's interest; the service remains responsible for releasing any
/// staged candidate or hook process.
pub trait CodeService: Send + Sync {
    /// Submit one normalized operation on behalf of `caller`.
    fn submit(&self, caller: Pid, operation: CodeServiceOperation) -> TrapFuture;
}

/// Shared trait-object handle used by a process slot.
pub type CodeServiceHandle = Arc<dyn CodeService>;
