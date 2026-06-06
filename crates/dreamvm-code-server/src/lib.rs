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
//! When a module exports an `on_load` function and has an `on_load`
//! attribute, DREAM spawns a process to run the function before the
//! module becomes callable. If the hook returns `ok`, the module is
//! registered; otherwise the load is aborted.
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
//! (`dreamvm-term`, `dreamvm-error`). Per ADR 0001 and ADR 0002: no async.
//!
//! See `docs/crates/dreamvm-code-server.md` for the canonical scope doc.

pub mod artifacts;
pub mod async_loader;
pub mod boot;
pub mod code_path;
pub mod ez_archive;
pub mod purger;
pub mod registry;

pub use artifacts::{
    App, AppResourceError, SysConfig, SysConfigError, VmArgs, VmArgsError, parse_app_resource,
    parse_sys_config, parse_vm_args, vm_args_code_dirs,
};
pub use async_loader::{AsyncLoaderError, load_beam_file};
pub use boot::{
    ApplyEntry, BootContext, BootInstruction, BootScript, BootScriptError, KernelProcessEntry,
    interpret_boot_script, parse_boot_script,
};
pub use code_path::{CodePath, CodePathSources, OBJFILE_EXTENSION};
pub use purger::{OnLoadResult, PurgerState};
pub use registry::{
    CodeServer, CodeServerError, EnsureLoaded, LoadResult, ModuleEntry, ModuleGeneration,
    ModuleSnapshot, RollbackResult,
};
