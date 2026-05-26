//! Process BIFs: `spawn/3`, `send/2`, `self/0`.
//!
//! These BIFs require access to the `ProcessTable` and the calling process's
//! Pid, which the pure `BifFn = fn(&[Term]) -> Result<Term, Exception>` shape
//! cannot carry. They are therefore hand-written (not `#[bif]`-decorated) and
//! registered in a separate `ProcessBifTable` with the extended signature:
//!
//! ```text
//! fn(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception>
//! ```
//!
//! The `dispatch_loop` in `dreamvm-interp` checks this table as a fallback
//! when the main `BifTable` has no match. At v0.3+ the `#[bif]` macro will
//! gain a `wants_process = true` attribute that generates equivalent wiring
//! without hand-written shims; the hand-written form is documented as an open
//! question in the scope doc.
//!
//! ## BEAM-compat citations
//!
//! - `erlang:spawn/3`: `erts/emulator/beam/bif.c` `spawn_3` (line ~1580).
//!   Calls `erl_create_process` with MFA. Returns the child PID.
//!   At v0.2, `spawn/3` is a placeholder: it validates M/F/A, registers a
//!   fresh PID in the ProcessTable, and returns it. The M/F/A is discarded.
//!   The spawned process does not execute until C1 wires the spawn-intent
//!   handoff between this BIF and the scheduler's Pool.
//! - `erlang:send/2` (the `!` operator): `erts/emulator/beam/erl_message.c`
//!   `erl_send`. Returns the message (second arg) per BEAM semantics.
//!   On a dead PID, the message is silently dropped (not an error).
//! - `erlang:self/0`: `erts/emulator/beam/bif.c` `self_0`. Returns
//!   `BIF_P->common.id`, the calling process's PID.
//!
//! ## v0.2 spawn/3 limitation
//!
//! `erlang:spawn/3` is a v0.2 placeholder. The BIF surface exists so
//! `.beam` files referencing it parse and dispatch; the spawned process does
//! not execute. C1 will land the spawn-intent handoff design (either an
//! `entry: EntryPoint` extension to `SpawnOpts` or a `Spawner` callback
//! threaded through `ProcessBifCtx`) when ring.beam end-to-end is exercised.
//! The design choice is C1's because it depends on how ring.beam exercises
//! spawn. See `docs/crates/dreamvm-bif-erlang.md` v0.2 section.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_process::{ProcessTable, SpawnIntent, SpawnOpts};
use dreamvm_term::{Pid, Repr, Term};
use erly_symbols::Pid as ErlPid;

/// The v0.2 process BIF function pointer type.
///
/// Takes the calling process's Pid, the argument slice, and a mutable
/// reference to the `ProcessTable`. Returns the BIF's result term or an
/// `Exception`.
///
/// This is a separate type from `BifFn` (the pure `fn(&[Term]) -> ...` shape)
/// because these BIFs need side effects on the process table. They are
/// registered in `ProcessBifTable`, not in `BIF_REGISTRY`.
pub type ProcessBifFn =
    fn(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception>;

/// Reduction cost for `erlang:spawn/3`.
pub const SPAWN_COST: u32 = 5;
/// Reduction cost for `erlang:send/2`.
pub const SEND_COST: u32 = 1;
/// Reduction cost for `erlang:self/0`.
pub const SELF_COST: u32 = 1;

// ---------------------------------------------------------------------------
// erlang:spawn/3
// ---------------------------------------------------------------------------

/// `erlang:spawn/3` -- spawn a new process with the given MFA.
///
/// Validates the arguments (M and F must be atoms; Args must be a list),
/// registers a fresh Pid in `ProcessTable`, records the MFA as a
/// `SpawnIntent` on the new process, and returns the Pid.
///
/// The scheduler picks up the `SpawnIntent` after the current slot and
/// creates a `Task<P>` so the spawned process executes. This is the C1
/// spawn-intent handoff (option A from the design doc): `SpawnIntent`
/// lives on the `Process` struct; the scheduler polls after each slot.
///
/// v0.2 single-module limitation: the module atom is recorded but the
/// scheduler dispatches by function atom only (single loaded module).
/// Cross-module spawn is a v0.3 code-server concern.
///
/// Raises `error:badarg` if:
/// - `module` is not an atom
/// - `function` is not an atom
/// - `args` is not a proper list
///
/// OTP source: `bif.c` `spawn_3` -- calls `erl_create_process` after
/// validating that BIF_ARG_1 is an atom, BIF_ARG_2 is an atom, and
/// BIF_ARG_3 is a list.
pub fn bif_spawn_3(
    _caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let (module_term, func_term, args_term) = (&args[0], &args[1], &args[2]);

    // Validate module is an atom.
    if !matches!(&module_term.0, Repr::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }

    // Validate function is an atom.
    if !matches!(&func_term.0, Repr::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }

    // Validate args is a list (nil or cons). We don't need to walk it fully;
    // the top-level tag check is enough for OTP compatibility at this level.
    if !is_list_or_nil(args_term) {
        return Err(Exception::badarg_no_interner());
    }

    // Extract the module and function AtomIndex values.
    // We validated above that both are Atom variants.
    let module_idx = match &module_term.0 {
        Repr::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let func_idx = match &func_term.0 {
        Repr::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };

    // Convert the args list Term to a Vec<Term>.
    // v0.2: the Args list passed to spawn/3 is typically [] (empty) since
    // ring.erl spawns workers with no initial arguments (they receive via
    // the mailbox). Full list unpacking deferred to v0.3.
    let spawn_args = collect_list(args_term);

    // Register the process in the table.
    let erl_pid = table.spawn(SpawnOpts::default());

    // Record the spawn intent so the scheduler can create a Task<P> for it.
    //
    // v0.2 single-module limitation: `module_idx` is recorded but not
    // dispatched by name -- the scheduler finds the function by atom in the
    // single loaded module. Cross-module spawn is a v0.3 code-server concern.
    if let Some(proc) = table.get_mut(&erl_pid) {
        proc.spawn_intent = Some(SpawnIntent {
            module: module_idx,
            function: func_idx,
            args: spawn_args,
        });
    }

    // Wrap the canonical PID in a Term::Pid.
    let term_pid = Pid::new(erl_pid);
    Ok(Term(Repr::Pid(term_pid)))
}

// ---------------------------------------------------------------------------
// erlang:send/2
// ---------------------------------------------------------------------------

/// `erlang:send/2` -- enqueue `msg` into `to`'s mailbox.
///
/// Returns `msg` (the second argument) per BEAM semantics. If `to` is a dead
/// or unknown PID, the message is silently dropped (not an error).
///
/// Raises `error:badarg` if `to` is not a Pid.
///
/// OTP source: `erl_message.c` `erl_send` -- calls `erl_proc_lookup`; on
/// failure (dead PID) returns `BIF_ARG_2` unchanged. On success, calls
/// `erts_send_message`.
pub fn bif_send_2(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let (to_term, msg_term) = (&args[0], &args[1]);

    let erl_pid: ErlPid = match &to_term.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Dead PID: silently drop; still return msg per BEAM.
    // (The `_caller` is not needed for basic send; named for future use.)
    let _ = caller;
    table.send(&erl_pid, msg_term.clone());

    Ok(msg_term.clone())
}

// ---------------------------------------------------------------------------
// erlang:self/0
// ---------------------------------------------------------------------------

/// `erlang:self/0` -- return the calling process's Pid.
///
/// Returns `caller` wrapped as a `Term::Pid`. Never raises.
///
/// OTP source: `bif.c` `self_0` -- returns `BIF_P->common.id`.
pub fn bif_self_0(
    caller: &Pid,
    args: &[Term],
    _table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    Ok(Term(Repr::Pid(caller.clone())))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Returns `true` if `t` is `nil` or the head of a cons cell (i.e., a list).
///
/// This is a shallow check -- sufficient for BIF argument validation where the
/// full list walk would require allocation checks beyond v0.2 scope.
fn is_list_or_nil(t: &Term) -> bool {
    matches!(&t.0, Repr::Nil | Repr::Cons(_))
}

/// Walk a proper list `Term` and collect its elements into a `Vec<Term>`.
///
/// Stops at nil (proper list tail). Improper lists are treated as ending at
/// the non-nil tail (which is not collected); v0.2 spawn args are always
/// proper lists or nil.
fn collect_list(t: &Term) -> Vec<Term> {
    let mut result = Vec::new();
    let mut current = t;
    loop {
        match &current.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                result.push(cell.0.clone());
                current = &cell.1;
            }
            _ => break, // improper list; stop
        }
    }
    result
}

// ---------------------------------------------------------------------------
// ProcessBifEntry
// ---------------------------------------------------------------------------

/// A single process-BIF registration entry.
pub struct ProcessBifEntry {
    /// Erlang module name (e.g. `"erlang"`).
    pub module: &'static str,
    /// Erlang function name (e.g. `"spawn"`).
    pub function: &'static str,
    /// Arity.
    pub arity: u32,
    /// Reduction cost.
    pub cost: u32,
    /// The BIF body with process-table access.
    pub func: ProcessBifFn,
}

/// The static process-BIF registry.
pub static PROCESS_BIF_REGISTRY: &[ProcessBifEntry] = &[
    ProcessBifEntry {
        module: "erlang",
        function: "spawn",
        arity: 3,
        cost: SPAWN_COST,
        func: bif_spawn_3,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "send",
        arity: 2,
        cost: SEND_COST,
        func: bif_send_2,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "self",
        arity: 0,
        cost: SELF_COST,
        func: bif_self_0,
    },
];

// ---------------------------------------------------------------------------
// ProcessBifTable
// ---------------------------------------------------------------------------

/// Runtime dispatch table for process-aware BIFs.
///
/// Built once at VM startup alongside `BifTable`. Callers that need process-
/// table access use this table; the `dispatch_loop` falls back to it when the
/// main `BifTable` has no match for an MFA.
pub struct ProcessBifTable {
    by_mfa: HashMap<(String, String, u32), usize>,
}

impl ProcessBifTable {
    /// Build the table from [`PROCESS_BIF_REGISTRY`].
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(PROCESS_BIF_REGISTRY.len());
        for (idx, entry) in PROCESS_BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            by_mfa.insert(key, idx);
        }
        Self { by_mfa }
    }

    /// Look up a process BIF by MFA. Returns `Some(index)` on match.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<usize> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `ProcessBifEntry` at `idx`.
    pub fn entry(&self, idx: usize) -> Option<&'static ProcessBifEntry> {
        PROCESS_BIF_REGISTRY.get(idx)
    }

    /// Dispatch a process BIF by index.
    pub fn dispatch(
        &self,
        idx: usize,
        caller: &Pid,
        args: &[Term],
        table: &mut ProcessTable,
    ) -> Result<Term, Exception> {
        let entry = PROCESS_BIF_REGISTRY.get(idx).unwrap_or_else(|| {
            panic!(
                "ProcessBifTable index {} out of range (len {})",
                idx,
                PROCESS_BIF_REGISTRY.len()
            )
        });
        (entry.func)(caller, args, table)
    }
}

impl Default for ProcessBifTable {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::PidGenerator;
    use std::sync::Arc;

    fn make_table() -> ProcessTable {
        ProcessTable::new(Arc::new(AtomTable::default()))
    }

    fn make_pid() -> Pid {
        let pid_gen = PidGenerator::local();
        Pid::new(pid_gen.next())
    }

    fn atom_term(table: &Arc<AtomTable>, s: &str) -> Term {
        let idx = table.intern(s).unwrap();
        Term(Repr::Atom(idx))
    }

    // -----------------------------------------------------------------------
    // erlang:self/0
    // -----------------------------------------------------------------------

    #[test]
    fn self_returns_caller_pid() {
        let mut pt = make_table();
        let caller = make_pid();
        let result = bif_self_0(&caller, &[], &mut pt).unwrap();
        assert!(
            matches!(&result.0, Repr::Pid(p) if p == &caller),
            "self/0 must return the caller's pid"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:send/2
    // -----------------------------------------------------------------------

    #[test]
    fn send_enqueues_message_and_returns_msg() {
        let mut pt = make_table();
        let caller = make_pid();

        // Spawn a target process into the table.
        let target_erl_pid = pt.spawn(SpawnOpts::default());
        let target_term = Term(Repr::Pid(Pid::new(target_erl_pid.clone())));
        let msg = Term::from(42i64);

        let result = bif_send_2(&caller, &[target_term, msg.clone()], &mut pt).unwrap();
        assert_eq!(result, msg, "send/2 must return the message");

        let proc = pt.get(&target_erl_pid).unwrap();
        assert_eq!(proc.mailbox.len(), 1, "mailbox must have the message");
    }

    #[test]
    fn send_to_dead_pid_returns_msg_silently() {
        let mut pt = make_table();
        let caller = make_pid();

        // A PID that was never registered.
        let ghost_pid = make_pid();
        let ghost_term = Term(Repr::Pid(ghost_pid.clone()));
        let msg = Term::from(99i64);

        let result = bif_send_2(&caller, &[ghost_term, msg.clone()], &mut pt).unwrap();
        assert_eq!(
            result, msg,
            "send to dead PID must still return the message"
        );
    }

    #[test]
    fn send_non_pid_target_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let non_pid = Term::from(123i64);
        let msg = Term::from(1i64);

        let err = bif_send_2(&caller, &[non_pid, msg], &mut pt).unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "non-pid target must raise error:badarg"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:spawn/3
    // -----------------------------------------------------------------------

    #[test]
    fn spawn_3_returns_a_pid_term() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller = make_pid();

        let mod_term = atom_term(&at, "ring");
        let fun_term = atom_term(&at, "loop");
        let args_term = Term(Repr::Nil);

        let result = bif_spawn_3(&caller, &[mod_term, fun_term, args_term], &mut pt).unwrap();
        assert!(
            matches!(&result.0, Repr::Pid(_)),
            "spawn/3 must return a pid"
        );
    }

    #[test]
    fn spawn_3_registers_pid_in_table() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller = make_pid();

        let mod_term = atom_term(&at, "ring");
        let fun_term = atom_term(&at, "loop");
        let args_term = Term(Repr::Nil);

        let result = bif_spawn_3(&caller, &[mod_term, fun_term, args_term], &mut pt).unwrap();
        let spawned_erl_pid = match &result.0 {
            Repr::Pid(p) => p.inner().clone(),
            _ => panic!("expected Pid"),
        };
        assert!(
            pt.contains(&spawned_erl_pid),
            "spawned pid must be in the process table"
        );
    }

    #[test]
    fn spawn_3_non_atom_module_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let bad_mod = Term::from(42i64);
        let fun_term = Term(Repr::Nil);
        let args_term = Term(Repr::Nil);

        let err = bif_spawn_3(&caller, &[bad_mod, fun_term, args_term], &mut pt).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn spawn_3_non_atom_function_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller = make_pid();

        let mod_term = atom_term(&at, "ring");
        let bad_fun = Term::from(42i64); // integer, not an atom
        let args_term = Term(Repr::Nil);

        let err = bif_spawn_3(&caller, &[mod_term, bad_fun, args_term], &mut pt).unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "non-atom function arg must raise error:badarg"
        );
    }

    #[test]
    fn spawn_3_non_list_args_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller = make_pid();

        let mod_term = atom_term(&at, "ring");
        let fun_term = atom_term(&at, "loop");
        let bad_args = Term::from(99i64); // integer, not a list

        let err = bif_spawn_3(&caller, &[mod_term, fun_term, bad_args], &mut pt).unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "non-list args arg must raise error:badarg"
        );
    }

    // -----------------------------------------------------------------------
    // ProcessBifTable
    // -----------------------------------------------------------------------

    #[test]
    fn process_bif_table_lookup_finds_self() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "self", 0).is_some());
    }

    #[test]
    fn process_bif_table_lookup_finds_spawn() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "spawn", 3).is_some());
    }

    #[test]
    fn process_bif_table_lookup_finds_send() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "send", 2).is_some());
    }

    #[test]
    fn process_bif_table_lookup_unknown_returns_none() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "nonexistent", 0).is_none());
    }
}
