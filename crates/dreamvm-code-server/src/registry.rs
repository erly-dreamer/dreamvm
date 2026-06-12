//! Two-version module registry: `curr` + `old` generations per module.
//!
//! # Design
//!
//! Each registered module has at most two versions:
//! - `curr` (current): the version used for new calls.
//! - `old`:  the previous version, retained while any process has frames in it.
//!
//! When a new version is loaded:
//! 1. If there is no existing `curr`, install as `curr` directly.
//! 2. If there is a `curr` and no `old`, promote `curr` -> `old`, install new as `curr`.
//! 3. If there is both a `curr` and an `old`, the load fails with `not_purged`
//!    (the old version must be purged first).
//!
//! OTP source: `lib/kernel/src/code_server.erl` -- `load_code/4` and
//! `prepare_old/2`. The "not_purged" failure is returned by `code:load_file/1`
//! when the old generation is still occupied.
//!
//! # Process-stack scanning (KNOWN-INCORRECT proxy -- cross-crate fix needed)
//!
//! The `CodeServer` inspects `ProcessTable` to decide which processes have
//! frames in old code. The process table does not expose a per-frame "which
//! module am I in" query, so this uses the `spawn_intent` module atom on each
//! process as a stand-in for "is this process running code from module M?".
//!
//! This proxy is **not conservative** -- it produces FALSE NEGATIVES, the
//! dangerous direction. The scheduler `take()`s `spawn_intent` the moment it
//! materializes the spawned task (`dreamvm-sched::drain::drain_spawn_intents`
//! -> `spawn_intent.take()`), so any process that has actually *started*
//! running has `spawn_intent == None`. A long-running process executing old
//! code is therefore invisible to the scan: `soft_purge` returns `true` and
//! drops the old generation while live old-code frames still exist, and
//! `purge` can miss the kills it owes. OTP's contract (verified on OTP 29.0.1)
//! is `soft_purge -> false` while any process still refers to old code.
//!
//! The real fix is cross-crate and out of this crate's scope: `dreamvm-process`
//! / `dreamvm-interp` must track which modules each process holds live frames
//! in (the `check_proc_code` / `erlang:check_process_code/2,3` machinery), and
//! this scan must query that. OTP source: `erts_code_purger.erl::check_proc_code/4`
//! (`:186-245`). Until that lands, soft/hard purge are unsafe for processes
//! that outlive their spawn frame.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use dreamvm_ir::DreamModule;
use dreamvm_loader::ModuleRepr;
use dreamvm_process::{ExitReason, ProcessTable, Signal};
use erly_symbols::{Atom, Pid as ErlPid};
use thiserror::Error;

use crate::code_path::CodePath;

// ---------------------------------------------------------------------------
// ModuleGeneration
// ---------------------------------------------------------------------------

/// Which module generation: current (primary) or old (awaiting purge).
///
/// OTP represents this with two code indices (0 and 1); DREAM uses an
/// explicit enum for clarity. See `code_ix.c` in the OTP emulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleGeneration {
    /// The active (primary) code version used for new calls.
    Current,
    /// The previous version, retained until purged.
    Old,
}

// ---------------------------------------------------------------------------
// ModuleEntry
// ---------------------------------------------------------------------------

/// A single registered module entry: both generations.
///
/// At most one `curr` and one `old` may exist simultaneously.
/// The `Arc<DreamModule>` allows the code server and the interpreter
/// to share a reference without copying.
#[derive(Debug, Clone)]
pub struct ModuleEntry {
    /// The module name atom.
    pub name: Atom,
    /// Current (active) generation.
    pub curr: Option<Arc<DreamModule>>,
    /// Old generation awaiting purge.
    pub old: Option<Arc<DreamModule>>,
    /// Raw loader representation for `curr` (retained for `module_info` queries).
    ///
    /// Symmetric with `curr`: updated in step with `curr` on every load/upgrade.
    pub repr: Option<Arc<ModuleRepr>>,
    /// Raw loader representation for `old` (retained for `module_info` queries).
    ///
    /// Symmetric with `old`: set when `curr` is promoted to `old`, cleared when
    /// `old` is purged. Restored to `repr` on `on_load` rollback so that
    /// `module_info` queries against the restored version remain correct.
    ///
    /// Post-mortem #2: `repr` was a single slot that was always overwritten on
    /// load. When `on_load` fails and the old version is restored, `repr` now
    /// correctly reflects the old version's representation.
    pub repr_old: Option<Arc<ModuleRepr>>,
    /// The filesystem path from which the current generation was loaded.
    ///
    /// Used by `code:is_loaded/1` to return the OTP-faithful `{file, Filename}`
    /// shape (OTP: `lib/kernel/src/code.erl:745-756`). `None` for modules loaded
    /// from an in-memory binary (`code:load_binary/3`) where no filesystem path
    /// exists, or for preloaded modules.
    ///
    /// OTP: stored in the `?moddb` ETS table as `{Mod, File}` where `File` is
    /// the absolute path, `preloaded`, or `cover_compiled`.
    pub source_path: Option<PathBuf>,
    /// The filesystem path recorded for the `old` generation.
    ///
    /// Symmetric with `source_path` the way `repr_old` is symmetric with `repr`:
    /// set when `curr` is promoted to `old` (carrying that generation's recorded
    /// path), cleared when `old` is purged, and restored to `source_path` on a
    /// rollback (`on_load` Keep=false or `rollback_to_old`). Without this, a
    /// rolled-back module reports the *newer* file path through `code:is_loaded/1`
    /// while running the older code -- the active generation and the reported
    /// path diverge.
    pub source_path_old: Option<PathBuf>,
}

impl ModuleEntry {
    fn new(name: Atom) -> Self {
        Self {
            name,
            curr: None,
            old: None,
            repr: None,
            repr_old: None,
            source_path: None,
            source_path_old: None,
        }
    }
}

// ---------------------------------------------------------------------------
// LoadResult
// ---------------------------------------------------------------------------

/// Outcome of loading a module into the code server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadResult {
    /// Module loaded as `curr`; no previous generation existed.
    Loaded,
    /// Module upgraded: previous `curr` promoted to `old`.
    ///
    /// The caller should consider running `soft_purge` on the old version
    /// when the old generation is no longer needed.
    Upgraded,
    /// Load rejected: an `old` generation already exists and must be purged
    /// before another load is accepted.
    ///
    /// OTP: `code_server.erl` returns `{error, not_purged}` in this case.
    NotPurged,
}

// ---------------------------------------------------------------------------
// RollbackResult
// ---------------------------------------------------------------------------

/// Outcome of [`CodeServer::rollback_to_old`] -- re-promoting the prior
/// generation after a hot reload must be undone (the D3 reverse 2PC).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackResult {
    /// An `old` generation existed and was re-promoted to `curr`. The current
    /// (rolled-back) version was discarded.
    RolledBack,
    /// No `old` generation existed to roll back to (fresh first load, or the
    /// old generation was already purged). Nothing was changed; the caller MUST
    /// treat this as a failed rollback rather than silently proceeding.
    NoPriorGeneration,
}

// ---------------------------------------------------------------------------
// EnsureLoaded
// ---------------------------------------------------------------------------

/// Outcome of [`CodeServer::ensure_loaded`].
///
/// OTP: `code:ensure_loaded/1` returns `{module, Module}` whether the module
/// was already loaded or freshly loaded; we distinguish the two for
/// observability while preserving the BEAM-faithful "module is now loaded"
/// post-condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnsureLoaded {
    /// The module was already loaded; no disk resolution was performed.
    ///
    /// OTP: `code:ensure_loaded/1` short-circuits when `is_loaded/1` is true
    /// (`code.erl::ensure_loaded/1`, line 581).
    AlreadyLoaded,
    /// The module was resolved on the code path and lazily loaded from disk.
    Loaded,
}

// ---------------------------------------------------------------------------
// CodeServerError
// ---------------------------------------------------------------------------

/// Errors produced by `CodeServer` operations.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum CodeServerError {
    /// No module with this name is registered.
    #[error("module not found: {0}")]
    ModuleNotFound(String),

    /// Attempted to soft_purge a module that has running consumers.
    ///
    /// OTP: `code:soft_purge/1` returns `false` in this case (not an error;
    /// we surface it here for result-type symmetry in the internal API).
    #[error("soft purge failed: processes are still running old code for module {0}")]
    SoftPurgeFailed(String),

    /// The on_load hook returned a non-ok value.
    #[error("on_load hook for module {module} returned: {reason}")]
    OnLoadFailed {
        /// Module name.
        module: String,
        /// The non-ok reason returned by the hook.
        reason: String,
    },

    /// Boot script parse or interpretation error.
    #[error("boot script error: {0}")]
    BootScript(String),

    /// `code:ensure_loaded/1` could not find `<module>.beam` on the code path.
    ///
    /// OTP: `code:ensure_loaded/1` returns `{error, nofile}` when `which/1`
    /// resolves to `non_existing` (`code.erl::ensure_loaded/1`, line 581;
    /// `code_server.erl::try_load_module_*`).
    #[error("no .beam file for module {0} on the code path")]
    NoFile(String),

    /// Reading the resolved `.beam` file from disk failed.
    #[error("I/O error reading .beam for module {module}: {detail}")]
    Io {
        /// Module name being resolved.
        module: String,
        /// The underlying I/O error rendered as a string.
        detail: String,
    },

    /// The resolved `.beam` bytes failed loader parsing.
    #[error("BEAM parse error for module {module}: {detail}")]
    Parse {
        /// Module name being resolved.
        module: String,
        /// The loader's diagnostic.
        detail: String,
    },

    /// IR lowering of the parsed module failed (unsupported opcode etc.).
    #[error("IR lowering error for module {module}: {detail}")]
    Lower {
        /// Module name being resolved.
        module: String,
        /// The caller-supplied lowerer's diagnostic.
        detail: String,
    },
}

// ---------------------------------------------------------------------------
// ModuleSnapshot -- plain-data crashdump snapshot of one module
// ---------------------------------------------------------------------------

/// A plain-data snapshot of a single loaded module for crashdump capture.
///
/// Produced by [`CodeServer::module_snapshot`] and converted to
/// `dreamvm_logging::crashdump::ModuleInfo` at the capture site.
/// Kept here at layer 7 (code-server), separate from `dreamvm-logging`
/// (also layer 7 but no cross-dep between them per the layer DAG rule).
///
/// OTP: mirrors the `=mod:<name>` section in an OTP `erl_crash.dump` (written
/// by `erts/emulator/beam/erl_crash_dump.c::print_loaded_modules`).
#[derive(Debug, Clone)]
pub struct ModuleSnapshot {
    /// Module name atom string.
    pub name: String,
    /// Approximate current-generation code size in bytes, if loaded.
    ///
    /// Estimated as `instruction_count * size_of::<usize>()` (each IR
    /// instruction is one machine word on the 64-bit host).  An exact
    /// byte count would require retaining the raw `.beam` chunk length
    /// through the loader; this approximation gives operators a meaningful
    /// relative-size signal.
    pub current_size_bytes: Option<u64>,
    /// Approximate old-generation code size in bytes, if an old generation
    /// is present (awaiting purge).
    pub old_size_bytes: Option<u64>,
}

// ---------------------------------------------------------------------------
// CodeServer
// ---------------------------------------------------------------------------

/// The DREAM code server: runtime module registry with two-version model.
///
/// # Concurrency
///
/// At v0.3 the code server is single-threaded (no interior mutability or
/// locking). The scheduler owns a `CodeServer` exclusively; concurrent access
/// is a v0.4+ concern alongside multi-queue scheduling.
pub struct CodeServer {
    /// Map from module name atom to entry (curr + old).
    ///
    /// O(1) lookup per the performance budget in the scope doc.
    modules: HashMap<Atom, ModuleEntry>,
}

impl CodeServer {
    /// Create an empty code server.
    pub fn new() -> Self {
        Self {
            modules: HashMap::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Module loading
    // -----------------------------------------------------------------------

    /// Load a `DreamModule` + `ModuleRepr` pair into the code server.
    ///
    /// Implements the OTP two-version protocol:
    /// - No existing entry:   install as `curr`. Returns `Loaded`.
    /// - `curr` exists, no `old`: promote `curr` -> `old`, install new `curr`.
    ///   Returns `Upgraded`.
    /// - Both `curr` and `old` exist: old must be purged first.
    ///   Returns `NotPurged`.
    ///
    /// OTP source: `code_server.erl::load_code/4` -- the prepare-old path
    /// and the `not_purged` return when the old slot is occupied.
    pub fn load_module(&mut self, module: Arc<DreamModule>, repr: Arc<ModuleRepr>) -> LoadResult {
        let name = repr.name.clone();
        let entry = self
            .modules
            .entry(name.clone())
            .or_insert_with(|| ModuleEntry::new(name));

        match (&entry.curr, &entry.old) {
            (None, _) => {
                // No current version -- install directly.
                entry.curr = Some(module);
                entry.repr = Some(repr);
                LoadResult::Loaded
            }
            (Some(_), None) => {
                // curr exists, old slot is free -- promote curr -> old.
                // Mirror repr into repr_old so module_info queries against
                // the old generation work after rollback (post-mortem #2), and
                // mirror source_path into source_path_old so is_loaded reports
                // the right path after a rollback (no path/generation skew).
                entry.old = entry.curr.take();
                entry.repr_old = entry.repr.clone();
                entry.source_path_old = entry.source_path.take();
                entry.curr = Some(module);
                entry.repr = Some(repr);
                LoadResult::Upgraded
            }
            (Some(_), Some(_)) => {
                // Both slots occupied -- old must be purged first.
                LoadResult::NotPurged
            }
        }
    }

    /// Whether a [`CodeServer::load_module`] of `name` would succeed without a
    /// preceding purge -- i.e. the `old` slot is free.
    ///
    /// This is the purge-state probe the cluster-reload coordinator needs at
    /// *prepare* time so that a `prepared` vote actually implies the per-node
    /// commit can install (closing the D2 commit-time `NotPurged` partial-commit
    /// hole). A module that is unregistered or holds only a `curr` (no `old`) can
    /// load; a module holding BOTH `curr` and `old` would return
    /// [`LoadResult::NotPurged`] at commit, so it cannot.
    ///
    /// OTP analogue: `code_server.erl::load_code/4`'s prepare-old path returns
    /// `{error, not_purged}` only when the old slot is occupied; this is the
    /// pure predicate version of that branch.
    pub fn can_load(&self, name: &Atom) -> bool {
        match self.modules.get(name) {
            None => true,
            Some(entry) => entry.old.is_none(),
        }
    }

    /// Reverse the most recent [`LoadResult::Upgraded`] swap: re-promote `old`
    /// back to `curr`, discarding the current generation.
    ///
    /// This is the registry leg of a cluster-reload *rollback* (the D3 reverse
    /// 2PC). After a hot reload installs v2 as `curr` (v1 demoted to `old`), an
    /// operator- or failure-driven rollback re-promotes v1: `curr` is dropped and
    /// `old` becomes `curr` again. The two-version model already retains the prior
    /// generation until it is purged, so rollback is a swap, not a reload.
    ///
    /// Returns:
    /// - [`RollbackResult::RolledBack`] when an `old` generation existed and was
    ///   re-promoted (the common case: rolling back a still-unpurged upgrade).
    /// - [`RollbackResult::NoPriorGeneration`] when there is no `old` to roll back
    ///   to (a fresh first-ever load, or the old generation was already purged).
    ///   The caller must treat this as a failed rollback -- there is nothing to
    ///   restore, and silently leaving the broken `curr` in place is the hazard
    ///   the resilience doc says to fail loud on.
    ///
    /// OTP analogue: there is no single `code:rollback/1` BIF; this mirrors the
    /// `finish_after_on_load` Keep=false restore path (`code_server.erl:1360`,
    /// `erts_code_purger.erl:166`) which re-promotes the previous current version
    /// when a load is rejected. DREAM reuses that restore mechanic for a
    /// post-commit cluster rollback.
    pub fn rollback_to_old(&mut self, name: &Atom) -> RollbackResult {
        let entry = match self.modules.get_mut(name) {
            Some(e) => e,
            None => return RollbackResult::NoPriorGeneration,
        };
        if entry.old.is_none() {
            return RollbackResult::NoPriorGeneration;
        }
        // Re-promote old -> curr, discarding the current (rolled-back) version.
        // Symmetric with the on_load Keep=false restore: repr and source_path
        // both follow curr so is_loaded reports the restored generation's path.
        entry.curr = entry.old.take();
        entry.repr = entry.repr_old.take();
        entry.source_path = entry.source_path_old.take();
        RollbackResult::RolledBack
    }

    // -----------------------------------------------------------------------
    // Lazy on-disk loading (the code search path)
    // -----------------------------------------------------------------------

    /// Ensure `module` is loaded, resolving it lazily from the code path if
    /// not already registered.
    ///
    /// This is DREAM's `code:ensure_loaded/1`. If the module already has a
    /// `curr` generation, it returns [`EnsureLoaded::AlreadyLoaded`] without
    /// touching the filesystem (OTP short-circuits on `is_loaded/1`,
    /// `code.erl:581`). Otherwise it:
    ///
    /// 1. Resolves `<module>.beam` on `path` ([`CodePath::which`]). A miss is
    ///    [`CodeServerError::NoFile`] (OTP `{error, nofile}`).
    /// 2. Reads the file (synchronous `std::fs::read`).
    /// 3. Parses it with `dreamvm_loader::parse_beam`.
    /// 4. Lowers the `ModuleRepr` to a [`DreamModule`] via the caller-supplied
    ///    `lower` closure. Lowering needs the VM's atom table and BIF resolver,
    ///    which live above this crate; the closure threads them in without this
    ///    crate depending on them.
    /// 5. Registers both via [`CodeServer::load_module`].
    ///
    /// # Sync vs async I/O
    ///
    /// This path uses a synchronous file read. It is the eager-resolution
    /// entry point (boot-time `primLoad`, `code:ensure_loaded/1` from a BIF).
    /// The async, scheduler-friendly read for hot reload lives in
    /// [`crate::async_loader::load_beam_file`]; callers on the scheduler hot
    /// path use that and then call [`CodeServer::load_module`] directly.
    ///
    /// # The lowering closure error type
    ///
    /// `lower` returns `Result<DreamModule, E>` where `E: Display`. The
    /// concrete error (typically `dreamvm_ir::IrError`) is rendered into
    /// [`CodeServerError::Lower`] so this crate need not name the IR error
    /// type in its public surface.
    pub fn ensure_loaded<F, E>(
        &mut self,
        module: &Atom,
        path: &CodePath,
        lower: F,
    ) -> Result<EnsureLoaded, CodeServerError>
    where
        F: FnOnce(&ModuleRepr) -> Result<DreamModule, E>,
        E: std::fmt::Display,
    {
        if self.is_loaded(module) {
            return Ok(EnsureLoaded::AlreadyLoaded);
        }

        // Resolve the module on the code path. `which` returns the path (real
        // for regular directories, virtual for .ez archives). We then use
        // `read_module_bytes` which handles both transparently.
        let resolved_path = path.which(module);
        let bytes = path
            .read_module_bytes(module)
            .ok_or_else(|| CodeServerError::NoFile(module.as_str().to_string()))?;

        // Phase 6.3 instrumentation: time each phase of the load.
        // Timings are gated behind a tracing::enabled! check so the
        // Instant::now() calls compile away when no subscriber is active at
        // target "dreamvm_code_server::load" / TRACE. Enable with:
        //   DREAM_LOG=dreamvm_code_server=trace
        let timed = tracing::enabled!(
            target: "dreamvm_code_server::load",
            tracing::Level::TRACE
        );

        let t_parse = timed.then(std::time::Instant::now);
        let repr = dreamvm_loader::parse_beam(&bytes).map_err(|e| CodeServerError::Parse {
            module: module.as_str().to_string(),
            detail: e.to_string(),
        })?;
        let parse_elapsed = t_parse.map(|t| t.elapsed());

        let t_lower = timed.then(std::time::Instant::now);
        let dream_module = lower(&repr).map_err(|e| CodeServerError::Lower {
            module: module.as_str().to_string(),
            detail: e.to_string(),
        })?;
        let lower_elapsed = t_lower.map(|t| t.elapsed());

        if timed {
            tracing::trace!(
                target: "dreamvm_code_server::load",
                module = module.as_str(),
                bytes = bytes.len(),
                parse_us = parse_elapsed.map(|d| d.as_micros()),
                lower_us = lower_elapsed.map(|d| d.as_micros()),
                "load"
            );
        }

        self.load_module(Arc::new(dream_module), Arc::new(repr));
        // Record the resolved path so `code:is_loaded/1` can return it.
        // For .ez archive entries the path is the virtual path (archive + in-archive
        // sub-path); for regular files it is the absolute on-disk path.
        if let Some(p) = resolved_path {
            self.set_source_path(module, p);
        }
        Ok(EnsureLoaded::Loaded)
    }

    // -----------------------------------------------------------------------
    // Lookup
    // -----------------------------------------------------------------------

    /// Look up the current (active) module by name.
    ///
    /// Returns `None` if the module is not loaded (either not registered or
    /// only the old generation remains).
    pub fn lookup_current(&self, name: &Atom) -> Option<Arc<DreamModule>> {
        self.modules.get(name)?.curr.clone()
    }

    /// Look up the module entry (both generations) by name.
    pub fn entry(&self, name: &Atom) -> Option<&ModuleEntry> {
        self.modules.get(name)
    }

    /// Whether a module name is registered (any generation).
    pub fn is_registered(&self, name: &Atom) -> bool {
        self.modules.contains_key(name)
    }

    /// Whether a module is currently loaded (has a `curr` generation).
    ///
    /// OTP: `code:is_loaded/1` returns `{file, Filename}` or `false`.
    /// DREAM returns a bool; callers reconstruct the OTP tuple above this layer.
    pub fn is_loaded(&self, name: &Atom) -> bool {
        self.modules
            .get(name)
            .map(|e| e.curr.is_some())
            .unwrap_or(false)
    }

    /// Whether the named module has an `old` generation (a prior version of
    /// the module is still resident, e.g. after a hot reload).
    ///
    /// OTP: `erlang:check_old_code/1` returns `true` when the module table
    /// has an old code index slot for `Module`.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_code.c::check_old_code_1`.
    pub fn has_old_code(&self, name: &Atom) -> bool {
        self.modules
            .get(name)
            .map(|e| e.old.is_some())
            .unwrap_or(false)
    }

    /// Return the recorded source path for the current generation of `name`, if
    /// any.
    ///
    /// Used by `code:is_loaded/1` to return the OTP-faithful `{file, Filename}`
    /// response. Returns `None` if the module is not loaded or if no path was
    /// recorded (e.g. loaded via `code:load_binary/3`).
    pub fn source_path(&self, name: &Atom) -> Option<&PathBuf> {
        self.modules
            .get(name)
            .filter(|e| e.curr.is_some())
            .and_then(|e| e.source_path.as_ref())
    }

    /// Record the source path for the current generation of `name`.
    ///
    /// Called by `ensure_loaded` after a successful on-disk load so that
    /// `code:is_loaded/1` can return the absolute path.
    pub fn set_source_path(&mut self, name: &Atom, path: PathBuf) {
        if let Some(entry) = self.modules.get_mut(name) {
            entry.source_path = Some(path);
        }
    }

    /// Mutable access to a module entry by name.
    ///
    /// Used by `PurgerState::finish_after_on_load` to clear a rejected module.
    pub fn entry_mut(&mut self, name: &Atom) -> Option<&mut ModuleEntry> {
        self.modules.get_mut(name)
    }

    /// Iterator over all registered module entries.
    pub fn iter(&self) -> impl Iterator<Item = (&Atom, &ModuleEntry)> {
        self.modules.iter()
    }

    /// Number of registered modules (any generation).
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    /// True if no modules are registered.
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Snapshot the loaded module table for crashdump capture.
    ///
    /// Returns one [`ModuleSnapshot`] per registered module. Both `curr` and
    /// `old` generations are included when present (as separate entries so the
    /// dump mirrors OTP's "Current size" / "Old size" distinction in its
    /// `=mod:<name>` section).
    ///
    /// The instruction count is used to approximate the code size in bytes:
    /// each IR instruction is 1 word (8 bytes on 64-bit). This is a rough
    /// upper bound (IR instructions are larger than BEAM's compact format) but
    /// it gives operators a meaningful relative size signal rather than `null`.
    ///
    /// OTP: "Loaded Module Information" in `erl_crash.dump` is written by
    /// `erl_crash_dump.c::print_loaded_modules` which iterates the code index
    /// and emits `=mod:<name>` sections with "Current size" and "Old size" in
    /// bytes.
    pub fn module_snapshot(&self) -> Vec<ModuleSnapshot> {
        let mut out = Vec::with_capacity(self.modules.len());
        for entry in self.modules.values() {
            let name = entry.name.as_str().to_owned();
            // Approximate current code size in bytes: each IR instruction is
            // one machine word (8 bytes on the target 64-bit host).
            let current_size_bytes = entry
                .curr
                .as_ref()
                .map(|dm| (dm.instructions.len() * std::mem::size_of::<usize>()) as u64);
            let old_size_bytes = entry
                .old
                .as_ref()
                .map(|dm| (dm.instructions.len() * std::mem::size_of::<usize>()) as u64);
            out.push(ModuleSnapshot {
                name,
                current_size_bytes,
                old_size_bytes,
            });
        }
        out
    }

    // -----------------------------------------------------------------------
    // Purge operations (delegate to PurgerState)
    // -----------------------------------------------------------------------

    /// Soft purge: remove the old generation if no process has frames in it.
    ///
    /// Returns `true` if the old generation was removed (or was absent);
    /// `false` if running processes prevent purge.
    ///
    /// OTP source: `erts_code_purger.erl:144` -- `do_soft_purge/2`:
    /// calls `check_proc_code` with `Hard = false`.
    pub fn soft_purge(&mut self, name: &Atom, processes: &ProcessTable) -> bool {
        let entry = match self.modules.get_mut(name) {
            Some(e) => e,
            None => return true, // nothing to purge
        };
        if entry.old.is_none() {
            return true; // no old generation
        }

        let old_name = name.clone();
        if has_processes_in_old(processes, &old_name) {
            // At least one process is still in old code -- cannot purge.
            return false;
        }

        entry.old = None;
        entry.repr_old = None;
        entry.source_path_old = None;
        true
    }

    /// Hard purge: kill processes running old code, then remove old generation.
    ///
    /// Returns `true` if any processes were killed; `false` if old was absent
    /// or no processes needed killing.
    ///
    /// OTP source: `erts_code_purger.erl:120` -- `do_purge/2`:
    /// calls `check_proc_code` with `Hard = true`, which sends kill signals.
    pub fn hard_purge(&mut self, name: &Atom, processes: &mut ProcessTable) -> bool {
        let entry = match self.modules.get_mut(name) {
            Some(e) => e,
            None => return false,
        };
        if entry.old.is_none() {
            return false;
        }

        let old_name = name.clone();
        let killed = kill_processes_in_old(processes, &old_name);
        // After signaling, remove old generation and its repr.
        if let Some(e) = self.modules.get_mut(name) {
            e.old = None;
            e.repr_old = None;
            e.source_path_old = None;
        }
        killed
    }

    // -----------------------------------------------------------------------
    // on_load support
    // -----------------------------------------------------------------------

    /// Find the module's `on_load` function, if it declares one.
    ///
    /// OTP's compiler does NOT leave `on_load` in the `Attr` chunk. In
    /// `beam_asm.erl:on_load/2` the `on_load` key is deleted from the
    /// attribute proplist (`proplists:delete(on_load, Attr0)`, line 113)
    /// and an `on_load` instruction is inserted into the Code chunk,
    /// immediately after the on_load function's entry label
    /// (`insert_on_load_instruction/2`, lines 117-122). The C loader detects
    /// it from that instruction, not from Attr (`emu_load.c:1474-1478`).
    ///
    /// So scanning the Attr chunk never succeeds for any `erlc`-produced
    /// `.beam`. We mirror C BEAM: walk the decoded function bodies and return
    /// the name of the function whose body carries the `on_load` instruction.
    /// `-on_load(F/0)` is always arity 0, and the instruction lives inside that
    /// function, so the enclosing function's name IS the on_load function name.
    ///
    /// Returns `None` if no function carries the `on_load` instruction.
    pub fn on_load_function(repr: &ModuleRepr) -> Option<Atom> {
        repr.functions
            .iter()
            .find(|f| f.instructions.iter().any(|ins| ins.op.name == "on_load"))
            .map(|f| f.name.clone())
    }
}

impl Default for CodeServer {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Internal helpers: process scanning
// ---------------------------------------------------------------------------

/// Returns `true` if any process in the table has its `spawn_intent` pointing
/// at module `name`.
///
/// KNOWN-INCORRECT proxy (see the module-level "Process-stack scanning" note):
/// `spawn_intent` is cleared by the scheduler once a process starts running,
/// so a process executing old code past its spawn frame is invisible here.
/// This yields FALSE NEGATIVES -- the dangerous direction for soft_purge -- not
/// the false positives a conservative proxy would. The correct fix is real
/// frame-level tracking in `dreamvm-process` / `dreamvm-interp`; this scan is a
/// placeholder until that cross-crate work lands.
///
/// The comparison uses `AtomIndex::atom().as_str()` against `module_name.as_str()`.
/// `AtomIndex` identity delegates to its wrapped `erly_symbols::Atom`, so
/// this comparison is equivalent to an atom equality check without threading
/// an `AtomTable` reference (ADR 0004).
///
/// OTP source: `erts_code_purger.erl:186-245` -- `check_proc_code/4` iterates
/// all processes asking each whether it directly refers to `Mod`, returning
/// `abort` (soft) when any still does.
fn has_processes_in_old(processes: &ProcessTable, module_name: &Atom) -> bool {
    let target = module_name.as_str();
    for pid in processes.iter_pids() {
        if let Some(proc) = processes.get(&pid)
            && let Some(intent) = &proc.spawn_intent
            && intent
                .module_atom()
                .is_some_and(|m| m.atom().as_str() == target)
        {
            return true;
        }
    }
    false
}

/// Kill all processes in the table that have a `spawn_intent` pointing at
/// `module_name`.
///
/// Sends `Signal::Exit { reason: ExitReason::Kill, link_exit: false }` into
/// each matching process's signal queue via `Process::push_signal`. Only
/// processes whose `spawn_intent.module` names the target module are
/// signalled; bystander processes in other modules are unaffected.
///
/// The comparison uses `AtomIndex::atom().as_str()` against `module_name.as_str()`
/// per the same approach as `has_processes_in_old` (no AtomTable threading
/// required; identity delegates to the wrapped `erly_symbols::Atom`).
///
/// OTP source: `erts_code_purger.erl:120` -- `do_purge/2` iterates processes
/// with `Hard = true`, causing processes with old frames to be killed.
/// The kill signal maps to `ExitReason::Kill` (reason `kill`), which the
/// interpreter converts to reason `killed` when draining the signal queue.
///
/// Returns `true` if at least one signal was sent.
fn kill_processes_in_old(processes: &mut ProcessTable, module_name: &Atom) -> bool {
    let target = module_name.as_str().to_string();
    let pids: Vec<ErlPid> = processes.iter_pids().collect();
    let mut killed = false;

    for pid in &pids {
        let targets_module = processes
            .get(pid)
            .and_then(|p| p.spawn_intent.as_ref())
            .and_then(|intent| intent.module_atom())
            .map(|m| m.atom().as_str() == target)
            .unwrap_or(false);

        if targets_module {
            // Build a synthetic "killed" pid. We use a local nonode pid for the
            // signal `from` field; hard purge originates from the code server,
            // not from a user process.
            use dreamvm_term::Pid;
            let from_atom =
                erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("static atom is valid");
            let from_erl = ErlPid::new(from_atom, 0, 0, 0);
            let from_pid = Pid::new(from_erl);

            let signal = Signal::Exit {
                from: from_pid,
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
            };

            if let Some(proc) = processes.get_mut(pid) {
                proc.push_signal(signal);
                killed = true;
            }
        }
    }

    killed
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Label};
    use dreamvm_loader::ModuleRepr;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use erly_symbols::Atom;

    fn make_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    fn make_module(name: &str) -> (Arc<DreamModule>, Arc<ModuleRepr>) {
        let atom = make_atom(name);
        // Build a minimal DreamModule so the registry has something to store.
        let at = AtomTable::default();
        let idx = at.intern(name).expect("intern");
        let dm = Arc::new(DreamModule::with_defaults(
            idx.clone(),
            vec![FunctionIr {
                name: idx,
                arity: 0,
                entry: Label(1),
            }],
            vec![],
            HashMap::new(),
        ));
        // Build a minimal ModuleRepr. We only need `name`; other fields are
        // unused by the registry at v0.3.
        let repr = Arc::new(ModuleRepr {
            name: atom,
            atoms: vec![],
            exports: vec![],
            imports: vec![],
            locals: vec![],
            functions: vec![],
            literals: vec![],
            line_table: None,
            attributes: None,
            compile_info: None,
            md5: [0u8; 16],
        });
        (dm, repr)
    }

    // -----------------------------------------------------------------------
    // Two-version model: basic load paths
    // -----------------------------------------------------------------------

    #[test]
    fn load_into_empty_server_gives_loaded() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("mymod");
        let result = cs.load_module(dm, repr);
        assert_eq!(result, LoadResult::Loaded);
    }

    #[test]
    fn second_load_promotes_curr_to_old() {
        let mut cs = CodeServer::new();
        let (dm1, repr1) = make_module("mymod");
        let (dm2, repr2) = make_module("mymod");
        cs.load_module(dm1, repr1);
        let result = cs.load_module(dm2, repr2);
        assert_eq!(result, LoadResult::Upgraded);
        let entry = cs.entry(&make_atom("mymod")).unwrap();
        assert!(entry.curr.is_some(), "curr must be set after upgrade");
        assert!(entry.old.is_some(), "old must be set after upgrade");
    }

    #[test]
    fn third_load_fails_with_not_purged() {
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("mymod");
            cs.load_module(dm, repr);
        }
        let (dm3, repr3) = make_module("mymod");
        let result = cs.load_module(dm3, repr3);
        assert_eq!(result, LoadResult::NotPurged);
    }

    // -----------------------------------------------------------------------
    // can_load: the prepare-time purge-state probe (D3 closes D2's NotPurged hole)
    // -----------------------------------------------------------------------

    #[test]
    fn can_load_is_true_for_unregistered_module() {
        let cs = CodeServer::new();
        assert!(cs.can_load(&make_atom("ghost")));
    }

    #[test]
    fn can_load_is_true_when_only_curr_present() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        assert!(cs.can_load(&make_atom("m")), "free old slot can load");
    }

    #[test]
    fn can_load_is_false_when_both_slots_occupied() {
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        assert!(
            !cs.can_load(&make_atom("m")),
            "occupied old slot would NotPurged at commit; can_load must say no"
        );
        // And it agrees with what a real load would actually return.
        let (dm3, repr3) = make_module("m");
        assert_eq!(cs.load_module(dm3, repr3), LoadResult::NotPurged);
    }

    // -----------------------------------------------------------------------
    // rollback_to_old: the registry leg of the D3 reverse 2PC
    // -----------------------------------------------------------------------

    #[test]
    fn rollback_re_promotes_old_to_curr() {
        let mut cs = CodeServer::new();
        let (dm1, repr1) = make_module("m");
        let dm1_ptr = Arc::clone(&dm1);
        cs.load_module(dm1, repr1);
        let (dm2, repr2) = make_module("m");
        assert_eq!(cs.load_module(dm2, repr2), LoadResult::Upgraded);

        // Roll back: v1 (old) must become curr again, v2 discarded.
        assert_eq!(
            cs.rollback_to_old(&make_atom("m")),
            RollbackResult::RolledBack
        );
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(
            Arc::ptr_eq(entry.curr.as_ref().unwrap(), &dm1_ptr),
            "curr must be v1 again after rollback"
        );
        assert!(entry.old.is_none(), "old slot empty after re-promotion");
    }

    #[test]
    fn rollback_restores_old_generations_source_path() {
        // v1 loaded from /old/m.beam, upgraded to v2 from /new/m.beam.
        // After a rollback to v1, is_loaded must report /old/m.beam, not /new.
        let mut cs = CodeServer::new();
        let m = make_atom("m");
        let old_path = PathBuf::from("/old/m.beam");
        let new_path = PathBuf::from("/new/m.beam");

        let (dm1, repr1) = make_module("m");
        cs.load_module(dm1, repr1);
        cs.set_source_path(&m, old_path.clone());

        let (dm2, repr2) = make_module("m");
        assert_eq!(cs.load_module(dm2, repr2), LoadResult::Upgraded);
        cs.set_source_path(&m, new_path.clone());
        assert_eq!(
            cs.source_path(&m),
            Some(&new_path),
            "v2 path before rollback"
        );

        assert_eq!(cs.rollback_to_old(&m), RollbackResult::RolledBack);
        assert_eq!(
            cs.source_path(&m),
            Some(&old_path),
            "after rollback, is_loaded must report v1's recorded path, not v2's"
        );
    }

    #[test]
    fn rollback_with_no_old_reports_no_prior_generation() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr); // fresh load, no old
        assert_eq!(
            cs.rollback_to_old(&make_atom("m")),
            RollbackResult::NoPriorGeneration,
            "a fresh load has nothing to roll back to"
        );
        // curr is left intact (we do not blow away the only version).
        assert!(cs.is_loaded(&make_atom("m")));
    }

    #[test]
    fn rollback_of_unregistered_module_reports_no_prior_generation() {
        let mut cs = CodeServer::new();
        assert_eq!(
            cs.rollback_to_old(&make_atom("ghost")),
            RollbackResult::NoPriorGeneration
        );
    }

    #[test]
    fn lookup_current_returns_none_for_unknown_module() {
        let cs = CodeServer::new();
        assert!(cs.lookup_current(&make_atom("ghost")).is_none());
    }

    #[test]
    fn lookup_current_returns_module_after_load() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("mymod");
        cs.load_module(dm, repr);
        assert!(cs.lookup_current(&make_atom("mymod")).is_some());
    }

    #[test]
    fn is_loaded_is_false_before_load() {
        let cs = CodeServer::new();
        assert!(!cs.is_loaded(&make_atom("x")));
    }

    #[test]
    fn is_loaded_is_true_after_load() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("x");
        cs.load_module(dm, repr);
        assert!(cs.is_loaded(&make_atom("x")));
    }

    #[test]
    fn len_tracks_distinct_modules() {
        let mut cs = CodeServer::new();
        assert_eq!(cs.len(), 0);
        let (dm, repr) = make_module("a");
        cs.load_module(dm, repr);
        assert_eq!(cs.len(), 1);
        let (dm2, repr2) = make_module("b");
        cs.load_module(dm2, repr2);
        assert_eq!(cs.len(), 2);
    }

    // -----------------------------------------------------------------------
    // Soft purge
    // -----------------------------------------------------------------------

    #[test]
    fn soft_purge_on_absent_module_returns_true() {
        let mut cs = CodeServer::new();
        let at = Arc::new(AtomTable::default());
        let pt = ProcessTable::new(at);
        let result = cs.soft_purge(&make_atom("ghost"), &pt);
        assert!(result, "soft_purge on unknown module must return true");
    }

    #[test]
    fn soft_purge_when_no_old_returns_true() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        let at = Arc::new(AtomTable::default());
        let pt = ProcessTable::new(at);
        let result = cs.soft_purge(&make_atom("m"), &pt);
        assert!(result, "soft_purge with no old generation must return true");
    }

    #[test]
    fn soft_purge_with_old_and_no_processes_removes_old() {
        let mut cs = CodeServer::new();
        // Load twice to create curr + old.
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        let at = Arc::new(AtomTable::default());
        // Empty process table -- no processes running old code.
        let pt = ProcessTable::new(at);
        let result = cs.soft_purge(&make_atom("m"), &pt);
        assert!(result, "soft_purge must succeed with empty process table");
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(
            entry.old.is_none(),
            "old must be cleared after successful soft_purge"
        );
    }

    #[test]
    fn soft_purge_with_old_and_running_process_returns_false() {
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        // Manually set spawn_intent to exercise the proxy's positive branch.
        // NOTE: this asserts the proxy logic, NOT real runtime correctness --
        // at runtime the scheduler clears spawn_intent once the process starts,
        // so this branch does not fire for a process running old code. The real
        // false-negative bug needs the cross-crate live-frame fix (see the
        // module-level Process-stack scanning note).
        let pid = pt.spawn(SpawnOpts::default());
        let at2 = AtomTable::default();
        let idx = at2.intern("m").expect("intern");
        let fn_idx = at2.intern("start").expect("intern");
        pt.get_mut(&pid).unwrap().spawn_intent = Some(dreamvm_process::SpawnIntent::Mfa {
            module: idx,
            function: fn_idx,
            args: vec![],
        });
        let result = cs.soft_purge(&make_atom("m"), &pt);
        assert!(
            !result,
            "soft_purge must return false when processes are present"
        );
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(
            entry.old.is_some(),
            "old must be retained on failed soft_purge"
        );
    }

    // -----------------------------------------------------------------------
    // Hard purge
    // -----------------------------------------------------------------------

    #[test]
    fn hard_purge_on_absent_module_returns_false() {
        let mut cs = CodeServer::new();
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let result = cs.hard_purge(&make_atom("ghost"), &mut pt);
        assert!(!result);
    }

    #[test]
    fn hard_purge_removes_old_generation() {
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        cs.hard_purge(&make_atom("m"), &mut pt);
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(entry.old.is_none(), "old must be cleared after hard_purge");
    }

    #[test]
    fn hard_purge_sends_kill_signal_to_running_processes() {
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let pid = pt.spawn(SpawnOpts::default());
        let at2 = AtomTable::default();
        let idx = at2.intern("m").expect("intern");
        let fn_idx = at2.intern("start").expect("intern");
        pt.get_mut(&pid).unwrap().spawn_intent = Some(dreamvm_process::SpawnIntent::Mfa {
            module: idx,
            function: fn_idx,
            args: vec![],
        });

        let killed = cs.hard_purge(&make_atom("m"), &mut pt);
        assert!(
            killed,
            "hard_purge must return true when it killed processes"
        );

        // Verify the signal queue has an Exit(Kill) signal.
        let proc = pt.get(&pid).expect("process still in table");
        assert!(
            proc.has_pending_signals(),
            "killed process must have a pending signal"
        );
    }

    /// OTP hard_purge contract: only processes running code from the *target*
    /// module are killed. Bystander processes in other modules must not receive
    /// an exit signal.
    ///
    /// OTP source: `erts_code_purger.erl:120` -- `do_purge/2` passes the
    /// module name to `check_proc_code` which filters by module.
    #[test]
    fn hard_purge_of_module_a_does_not_signal_process_in_module_b() {
        let mut cs = CodeServer::new();
        // Load module_a twice so it has an old generation.
        for _ in 0..2 {
            let (dm, repr) = make_module("module_a");
            cs.load_module(dm, repr);
        }
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);

        // Spawn a bystander process with spawn_intent pointing at module_b.
        let bystander_pid = pt.spawn(SpawnOpts::default());
        let at2 = AtomTable::default();
        let mod_b_idx = at2.intern("module_b").expect("intern");
        let fn_idx = at2.intern("start").expect("intern");
        pt.get_mut(&bystander_pid).unwrap().spawn_intent =
            Some(dreamvm_process::SpawnIntent::Mfa {
                module: mod_b_idx,
                function: fn_idx,
                args: vec![],
            });

        // Hard purge module_a -- bystander in module_b must NOT be signalled.
        let killed = cs.hard_purge(&make_atom("module_a"), &mut pt);
        assert!(
            !killed,
            "hard_purge of module_a must not kill bystander in module_b"
        );
        let bystander = pt.get(&bystander_pid).expect("bystander still in table");
        assert!(
            !bystander.has_pending_signals(),
            "bystander in module_b must have no signals after purge of module_a"
        );
    }

    // -----------------------------------------------------------------------
    // on_load detection (real OTP-compiled fixtures, ADR 0008)
    //
    // OTP strips the `on_load` key from the Attr chunk and encodes an `on_load`
    // instruction in the Code chunk (`beam_asm.erl:101-122`). Detection must
    // therefore read the Code chunk, not the attributes. These tests use real
    // `.beam` bytes produced by the pinned OTP `erlc` (29.0.1); a constructed
    // Attr term would never reproduce what `erlc` actually emits and would let
    // the Attr-scan bug pass undetected.
    // -----------------------------------------------------------------------

    /// `tests/fixtures/on_load_test.beam` -- `-on_load(init/0)`, compiled
    /// against the pinned OTP. The `on_load` instruction lives in `init/0`'s
    /// body; the Attr chunk carries only `vsn` (no `on_load` key).
    static ON_LOAD_TEST_BEAM: &[u8] = include_bytes!("../tests/fixtures/on_load_test.beam");

    /// `factorial.beam` -- a module with no `-on_load` directive, used as the
    /// negative case.
    fn factorial_repr() -> ModuleRepr {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        dreamvm_loader::parse_beam(bytes).expect("factorial fixture parses")
    }

    #[test]
    fn on_load_detected_from_code_chunk_not_attr() {
        let repr = dreamvm_loader::parse_beam(ON_LOAD_TEST_BEAM).expect("on_load fixture parses");

        // The Attr chunk must NOT carry the on_load key (OTP deletes it);
        // detection has to come from the Code-chunk instruction.
        if let Some(attrs) = &repr.attributes {
            let has_on_load_attr = match attrs {
                erly_etf::Term::List { elements, .. } => elements.iter().any(|item| {
                    matches!(item, erly_etf::Term::Tuple(t)
                        if matches!(&t.first(), Some(erly_etf::Term::Atom(a)) if a.as_str() == "on_load"))
                }),
                _ => false,
            };
            assert!(
                !has_on_load_attr,
                "OTP strips on_load from Attr; fixture must not carry it"
            );
        }

        let fn_name = CodeServer::on_load_function(&repr);
        assert_eq!(
            fn_name.map(|a| a.as_str().to_string()),
            Some("init".to_string()),
            "on_load function must be detected from the Code-chunk instruction"
        );
    }

    #[test]
    fn on_load_function_absent_when_no_directive() {
        let repr = factorial_repr();
        assert!(
            CodeServer::on_load_function(&repr).is_none(),
            "a module without -on_load must report no on_load function"
        );
    }
}
