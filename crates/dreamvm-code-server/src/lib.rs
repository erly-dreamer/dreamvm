//! `dreamvm-code-server`: two-version module model, soft/hard purge,
//! on_load hook, boot-script interpreter, erts_code_purger equivalent.
//!
//! # What this crate is
//!
//! DREAM's equivalent of OTP's `code_server` (`lib/kernel/src/code_server.erl`)
//! and `erts_code_purger` (`erts/preloaded/src/erts_code_purger.erl`). Manages
//! the runtime module registry with a two-version model (current + old), purge
//! semantics with process-stack scanning, the `on_load` hook protocol, and
//! boot-script interpretation for OTP `.boot` files.
//!
//! ## Two-version module model
//!
//! OTP maintains up to two module versions at any time:
//! - *current*: the active version, used for new calls.
//! - *old*: the previous version, retained until no process is executing it.
//!
//! When a new module version is loaded, the previous current becomes old.
//! If there was already an old version (and it had running processes), the
//! load fails with `not_purged`. Loading always succeeds if old is absent
//! or if old has no running processes.
//!
//! OTP source: `code_server.erl::load_code` -- the "prepare_old" path.
//!
//! ## Soft purge (code:soft_purge/1)
//!
//! Removes old if no process has a frame in old code. Returns `true` on
//! success; `false` if old code has running consumers.
//!
//! OTP source: `erts_code_purger.erl:144` -- `do_soft_purge/2`.
//!
//! ## Hard purge (code:purge/1)
//!
//! Kills processes running old code (via Exit signal), then removes old.
//! Always succeeds (returns whether any processes were killed).
//!
//! OTP source: `erts_code_purger.erl:120` -- `do_purge/2`.
//!
//! ## on_load hook
//!
//! This crate *detects* the `on_load` function in a loaded module
//! ([`registry::CodeServer::on_load_function`]) and finalizes the
//! commit-or-rollback decision after the hook runs
//! ([`purger::PurgerState::finish_after_on_load`]). The hook is staged before
//! the module becomes callable; if it returns `ok` the new generation is kept,
//! otherwise the previous generation is restored (or the module is left
//! `undef` on a fresh load). The side-effecting *execution* of the hook
//! (spawning the process that calls the `on_load` function and awaiting its
//! result) lives in the scheduler run loop (`dreamvm-sched`), which drives the
//! detection + finalization seam this crate exposes.
//!
//! OTP source: `code_server.erl:1351` -- `schedule_on_load/4`.
//!
//! ## Boot-script interpreter
//!
//! Parses OTP `.boot` files (ETF-encoded `.script` terms) and interprets
//! instructions: `preLoaded`, `progress`, `path`, `primLoad`,
//! `kernelProcess`, `apply`, `kernel_load_completed` (the OTP `init.erl`
//! `eval_script/2` instruction set; there is no `stop` instruction).
//!
//! OTP source: `init.erl:1317` -- `eval_script/2`.
//!
//! ## Layer
//!
//! Layer 7. Depends on layer 6 crates (`dreamvm-loader`, `dreamvm-ir`,
//! `dreamvm-process`, `dreamvm-persistent-term`) and layer 4/5 crates
//! (`dreamvm-term`, `dreamvm-error`). The sync core (registry, two-version
//! tracking, purge) carries no async. The one async seam is
//! [`async_loader::load_beam_file`], which wraps the file read in `tokio::fs`
//! so the scheduler hot path is not blocked during hot-reload I/O; ADR 0002's
//! sans-io discipline binds the foundation layers (4-6), not this layer-7
//! crate.
//!
//! See `docs/crates/dreamvm-code-server.md` for the canonical scope doc.

pub mod application_bundle;
pub mod artifacts;
pub mod async_loader;
pub mod boot;
pub mod code_path;
pub mod embedded;
pub mod ez_archive;
pub mod nif_interception;
#[doc(hidden)]
pub use inventory;
pub mod purger;
pub mod registry;
pub mod runtime_bundle;

pub use application_bundle::{
    APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER, ApplicationBundle, ApplicationBundleError,
    EmbeddedApplication, MAX_APP_RESOURCE_BYTES, MAX_APPLICATION_FILE_BYTES, MAX_APPLICATION_FILES,
    MAX_APPLICATION_TOTAL_BYTES, validate_application_archive, validate_application_identity,
};
pub use artifacts::{
    App, AppResourceError, SysConfig, SysConfigError, VmArgs, VmArgsError, parse_app_resource,
    parse_sys_config, parse_vm_args, vm_args_code_dirs,
};
pub use async_loader::{AsyncLoaderError, load_beam_file};
pub use boot::{
    ApplyEntry, BootContext, BootInstruction, BootScript, BootScriptError, KernelProcessEntry,
    ResolveError, interpret_boot_script, parse_boot_script,
};
pub use code_path::{CodePath, CodePathSources, OBJFILE_EXTENSION};
pub use embedded::{
    EMBEDDED_ELIXIR_ROOT, EMBEDDED_OTP_ROOT, EmbeddedArchive, EmbeddedFileMetadata,
    EmbeddedFileType,
};
pub use purger::{OnLoadResult, PurgerState};
pub use registry::{
    CodeServer, CodeServerError, EnsureLoaded, LoadResult, LoadedFilename, ModuleEntry,
    ModuleGeneration, ModuleSnapshot, RollbackResult, kill_pids_in_old,
};
pub use runtime_bundle::{
    RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeProfile,
    RuntimeProfileParseError,
};
