//! `erts_code_purger` equivalent: soft/hard purge state management.
//!
//! # What this module is
//!
//! The Rust equivalent of OTP's `erts_code_purger` system process
//! (`erts/preloaded/src/erts_code_purger.erl`). In OTP, `erts_code_purger`
//! is a dedicated gen_server-like system process that serializes all purge
//! requests. DREAM implements the same protocol as a synchronous sub-module
//! within `dreamvm-code-server` at v0.3 (no separate process; the scheduler
//! calls purge operations directly).
//!
//! # Protocol (OTP source: `erts_code_purger.erl:91-176`)
//!
//! OTP's `erts_code_purger` handles three message types:
//!
//! 1. `{purge, Mod, From, Ref}` -- hard purge (line 109):
//!    calls `do_purge/2` which invokes `check_proc_code` with `Hard = true`.
//!    Kills processes with frames in old `Mod`.
//!
//! 2. `{soft_purge, Mod, From, Ref}` -- soft purge (line 136):
//!    calls `do_soft_purge/2` which invokes `check_proc_code` with `Hard = false`.
//!    Returns `false` (do not purge) if running consumers exist.
//!
//! 3. `{finish_after_on_load, {Mod, Keep}, From, Ref}` (line 154):
//!    finalizes an on_load transaction; if `Keep = false`, purges the
//!    on_load staging version.
//!
//! DREAM v0.3 implements all three protocol flows synchronously in
//! `PurgerState`. The process-communication layer (gen_server messaging)
//! is absent at v0.3 because the code server is single-threaded.
//!
//! # On_load finish semantics (OTP: `code_server.erl:1360`)
//!
//! `finish_after_on_load(Mod, Keep)`:
//! - `Keep = true`:  the on_load function returned `ok`; the module becomes
//!   visible as current. No purge needed.
//! - `Keep = false`: the on_load function returned something else; the module
//!   never became visible. The staging version is purged.
//!
//! DREAM maps this to `OnLoadResult::Ok` (Keep = true) and
//! `OnLoadResult::Fail(reason)` (Keep = false) in `CodeServer`.

use erly_symbols::Atom;

use crate::registry::CodeServer;
use dreamvm_process::ProcessTable;

// ---------------------------------------------------------------------------
// PurgeOutcome
// ---------------------------------------------------------------------------

/// Outcome of a `PurgerState` purge operation.
///
/// Maps to the OTP return tuple from `erts_code_purger`:
/// `{WasOld, DidKill}` for hard purge (line 107);
/// `true | false` for soft purge (line 132).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeOutcome {
    /// Whether there was an old generation to purge.
    pub was_old: bool,
    /// Whether any processes were killed (hard purge only; always false for
    /// soft purge).
    pub did_kill: bool,
}

impl PurgeOutcome {
    /// Outcome when there was nothing to purge.
    ///
    /// OTP: `{false, false}` -- no old module to purge.
    pub fn nothing() -> Self {
        Self {
            was_old: false,
            did_kill: false,
        }
    }

    /// Outcome when old was purged cleanly (no processes killed).
    ///
    /// OTP: `{true, false}` -- module purged, no process killed.
    pub fn purged_clean() -> Self {
        Self {
            was_old: true,
            did_kill: false,
        }
    }

    /// Outcome when old was purged and processes were killed.
    ///
    /// OTP: `{true, true}` -- module purged, at least one process killed.
    pub fn purged_with_kills() -> Self {
        Self {
            was_old: true,
            did_kill: true,
        }
    }
}

// ---------------------------------------------------------------------------
// OnLoadResult
// ---------------------------------------------------------------------------

/// The result of an on_load hook function call.
///
/// OTP: `code_server.erl:1360` -- `handle_loader({finish_on_load, ...})`:
/// if the on_load function returns anything other than `ok`, `Keep = false`
/// and the module is rejected.
///
/// The OTP quote: "if `OnLoadRes =:= ok` then `Keep = true` else `Keep = false`".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnLoadResult {
    /// The on_load function returned `ok`; the module is accepted.
    Ok,
    /// The on_load function returned a non-ok value; the module is rejected.
    ///
    /// The contained string is a debug representation of the non-ok return value.
    Fail(String),
}

// ---------------------------------------------------------------------------
// PurgerState
// ---------------------------------------------------------------------------

/// The `erts_code_purger` equivalent: serialized purge state.
///
/// At v0.3 this is a zero-field unit struct because all purge state is
/// managed by `CodeServer` directly. `PurgerState` exists as a named
/// abstraction to match the OTP protocol shape and to house the
/// `finish_after_on_load` operation. Future versions (v0.4+, when the
/// purger may become a dedicated process) will add state here.
///
/// OTP source: `erts_code_purger.erl:36` -- `loop/1` entry point for the
/// system process. DREAM v0.3 implements the same protocol synchronously.
#[derive(Debug, Default)]
pub struct PurgerState;

impl PurgerState {
    /// Create a new purger state.
    pub fn new() -> Self {
        Self
    }

    /// Hard purge: kill processes running old code, then remove old generation.
    ///
    /// This is the `{purge, Mod, From, Ref}` protocol handler from
    /// `erts_code_purger.erl:109` -- `do_purge/2`.
    ///
    /// OTP return: `{WasOld, DidKill}` where:
    /// - `{false, false}`: no old module.
    /// - `{true, false}`:  old purged, no processes killed.
    /// - `{true, true}`:   old purged, at least one process killed.
    pub fn purge(
        &self,
        module_name: &Atom,
        code_server: &mut CodeServer,
        processes: &mut ProcessTable,
    ) -> PurgeOutcome {
        let entry = code_server.entry(module_name);
        let has_old = entry.map(|e| e.old.is_some()).unwrap_or(false);
        if !has_old {
            return PurgeOutcome::nothing();
        }

        let did_kill = code_server.hard_purge(module_name, processes);
        if did_kill {
            PurgeOutcome::purged_with_kills()
        } else {
            PurgeOutcome::purged_clean()
        }
    }

    /// Soft purge: remove old generation only if no process is running it.
    ///
    /// This is the `{soft_purge, Mod, From, Ref}` protocol handler from
    /// `erts_code_purger.erl:136` -- `do_soft_purge/2`.
    ///
    /// OTP return: `true` if purged; `false` if consumers exist.
    pub fn soft_purge(
        &self,
        module_name: &Atom,
        code_server: &mut CodeServer,
        processes: &ProcessTable,
    ) -> bool {
        code_server.soft_purge(module_name, processes)
    }

    /// Finish an on_load transaction.
    ///
    /// If `result == OnLoadResult::Ok`, the module stays as current (already
    /// installed during load). If `result == OnLoadResult::Fail(_)`, the
    /// current generation is removed (the module was never visible externally).
    ///
    /// OTP source: `erts_code_purger.erl:166` -- `do_finish_after_on_load/3`:
    /// calls `erlang:finish_after_on_load(Mod, Keep)` and conditionally purges
    /// the staging version.
    ///
    /// Returns the `OnLoadResult` for the caller to propagate errors.
    pub fn finish_after_on_load(
        &self,
        module_name: &Atom,
        result: OnLoadResult,
        code_server: &mut CodeServer,
    ) -> OnLoadResult {
        match &result {
            OnLoadResult::Ok => {
                // Module is kept; nothing to do here.
            }
            OnLoadResult::Fail(_) => {
                // Remove the curr generation -- module is rejected.
                // OTP: Keep = false triggers purge of the staging version.
                if let Some(entry) = code_server.entry_mut(module_name) {
                    entry.curr = None;
                    entry.repr = None;
                }
            }
        }
        result
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{CodeServer, LoadResult};
    use std::collections::HashMap;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Label};
    use dreamvm_loader::ModuleRepr;
    use dreamvm_process::{ProcessTable, SpawnIntent, SpawnOpts};
    use erly_symbols::Atom;

    fn make_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    fn make_module(name: &str) -> (Arc<DreamModule>, Arc<ModuleRepr>) {
        let at = AtomTable::default();
        let idx = at.intern(name).expect("intern");
        let dm = Arc::new(DreamModule {
            name: idx.clone(),
            functions: vec![FunctionIr {
                name: idx,
                arity: 0,
                entry: Label(1),
            }],
            instructions: vec![],
            label_offsets: HashMap::new(),
        });
        let repr = Arc::new(ModuleRepr {
            name: make_atom(name),
            atoms: vec![],
            exports: vec![],
            imports: vec![],
            locals: vec![],
            functions: vec![],
            literals: vec![],
            line_table: None,
            attributes: None,
            md5: [0u8; 16],
        });
        (dm, repr)
    }

    // -----------------------------------------------------------------------
    // PurgeOutcome constructors
    // -----------------------------------------------------------------------

    #[test]
    fn purge_outcome_nothing() {
        let o = PurgeOutcome::nothing();
        assert!(!o.was_old && !o.did_kill);
    }

    #[test]
    fn purge_outcome_purged_clean() {
        let o = PurgeOutcome::purged_clean();
        assert!(o.was_old && !o.did_kill);
    }

    #[test]
    fn purge_outcome_purged_with_kills() {
        let o = PurgeOutcome::purged_with_kills();
        assert!(o.was_old && o.did_kill);
    }

    // -----------------------------------------------------------------------
    // PurgerState::purge (hard purge)
    // -----------------------------------------------------------------------

    #[test]
    fn purger_purge_nothing_when_no_old() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let outcome = purger.purge(&make_atom("m"), &mut cs, &mut pt);
        assert_eq!(outcome, PurgeOutcome::nothing());
    }

    #[test]
    fn purger_purge_with_old_no_processes_returns_purged_clean() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let outcome = purger.purge(&make_atom("m"), &mut cs, &mut pt);
        assert_eq!(outcome, PurgeOutcome::purged_clean());
        assert!(cs.entry(&make_atom("m")).unwrap().old.is_none());
    }

    #[test]
    fn purger_purge_with_old_and_process_returns_purged_with_kills() {
        let purger = PurgerState::new();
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
        let fn_idx = at2.intern("f").expect("intern");
        pt.get_mut(&pid).unwrap().spawn_intent = Some(SpawnIntent {
            module: idx,
            function: fn_idx,
            args: vec![],
        });
        let outcome = purger.purge(&make_atom("m"), &mut cs, &mut pt);
        assert_eq!(outcome, PurgeOutcome::purged_with_kills());
    }

    // -----------------------------------------------------------------------
    // PurgerState::soft_purge
    // -----------------------------------------------------------------------

    #[test]
    fn purger_soft_purge_returns_true_on_empty_table() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        let at = Arc::new(AtomTable::default());
        let pt = ProcessTable::new(at);
        let result = purger.soft_purge(&make_atom("m"), &mut cs, &pt);
        assert!(result);
    }

    // -----------------------------------------------------------------------
    // finish_after_on_load
    // -----------------------------------------------------------------------

    #[test]
    fn finish_after_on_load_ok_keeps_module() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        let load_result = cs.load_module(dm, repr);
        assert_eq!(load_result, LoadResult::Loaded);
        let r = purger.finish_after_on_load(&make_atom("m"), OnLoadResult::Ok, &mut cs);
        assert_eq!(r, OnLoadResult::Ok);
        assert!(cs.is_loaded(&make_atom("m")));
    }

    #[test]
    fn finish_after_on_load_fail_removes_module() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        let r = purger.finish_after_on_load(
            &make_atom("m"),
            OnLoadResult::Fail("bad_return".to_string()),
            &mut cs,
        );
        assert!(matches!(r, OnLoadResult::Fail(_)));
        assert!(!cs.is_loaded(&make_atom("m")));
    }
}
