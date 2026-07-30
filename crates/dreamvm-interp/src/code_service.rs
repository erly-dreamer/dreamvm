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
        module: Atom,
        filename: LoadedFilename,
        bytes: Vec<u8>,
    },
}

/// Which module-status result shape the caller requested.
#[doc(hidden)]
pub enum ModuleStatusRequest {
    All,
    One(Atom),
    Many(Vec<Atom>),
}

/// Normalized work accepted by the scheduler-owned code service.
#[doc(hidden)]
pub enum CodeServiceOperation {
    EnsureLoaded(Atom),
    EnsureModulesLoaded(Vec<Atom>),
    LoadFile(Atom),
    LoadAbs {
        module: Atom,
        path: PathBuf,
    },
    LoadBinary {
        module: Atom,
        filename: LoadedFilename,
        binary: OffHeapTerm,
    },
    AtomicLoad(Vec<AtomicLoadInput>),
    FinishLoading(Vec<AtomicLoadInput>),
    AllAvailable,
    ModuleStatus(ModuleStatusRequest),
    ModifiedModules,
    StickDir {
        path: PathBuf,
        stick: bool,
    },
    AddPath {
        path: PathBuf,
        prepend: bool,
    },
    ReplacePath {
        application: String,
        path: PathBuf,
    },
    Which(Atom),
    WhereIsFile(String),
    ReleaseInstallCheck {
        root: PathBuf,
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
