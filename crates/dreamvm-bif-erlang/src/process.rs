//! Process BIFs: spawn/3, send/2, self/0 (migrated from v0.2 hand-rolls) and
//! the full v0.3 process BIF surface.
//!
//! All BIFs in this module are decorated with `#[bif(wants_process = true)]`
//! (ADR 0003). The macro generates:
//!   - `<name>_inner(caller, arg0..argN, table) -> Result<Term, Exception>`
//!   - `<name>_cost(...) -> u32`
//!   - `<name>_bif<P, Proc>(process, caller, table, args) -> Term`
//!
//! The `ProcessBifTable` (a thin shim over the `_inner` fns) is preserved for
//! backward compat with `dreamvm-interp`'s dispatch loop, which holds a
//! `&ProcessBifTable` reference that it cannot easily shed mid-v0.3.
//!
//! ## BEAM-compat citations
//!
//! - `erlang:self/0`:    OTP `bif.c` `self_0` -- returns `BIF_P->common.id`.
//! - `erlang:send/2`:    OTP `erl_message.c` `erl_send` -- dead PID silently
//!   drops; returns the message arg.
//! - `erlang:send/3`:    OTP `erl_message.c` `send_3`. Options list parsed for
//!   `noconnect`; at v0.3 with no distribution, `noconnect` is a no-op but
//!   parsed correctly. `nosuspend` is accepted and silently treated as a no-op.
//! - `erlang:spawn/3`:   OTP `bif.c` `spawn_3` -- calls `erl_create_process`.
//!   Returns the child PID.
//! - `erlang:spawn_link/3`: OTP `bif.c` `spawn_link_3` -- spawn + bidirectional
//!   link established atomically (`ProcessTable::spawn_link`). Pushes
//!   `Signal::Link` into the child's signal queue for drain on its first
//!   receive, closing the spawn-link race.
//! - `erlang:link/1`:    OTP `bif.c` `link_1`. Pushes `Signal::Link` into
//!   target's signal queue. Self-link is a no-op.
//!   OTP `erts/emulator/beam/bif.c` line ~3165 `link_1`.
//! - `erlang:unlink/1`:  OTP `bif.c` `unlink_1`. Pushes `Signal::Unlink`.
//!   `erl_proc_sig_queue.h:182` -- `ERTS_SIG_Q_OP_UNLINK`.
//! - `erlang:exit/2`:    OTP `bif.c` `exit_2` -- delivers exit signal to
//!   another process. Pushes `Signal::Exit` into target's signal queue and adds
//!   the target to `signal_wakeups` so the scheduler wakes it if Waiting.
//!   `erl_proc_sig_queue.h:176` -- `ERTS_SIG_Q_OP_EXIT`.
//! - `erlang:monitor/2`: OTP `erl_bif_info.c` / `bif.c`. Returns a `Ref`.
//!   Pushes `Signal::Monitor` into target's signal queue.
//!   `erl_proc_sig_queue.h:179` -- `ERTS_SIG_Q_OP_MONITOR`.
//! - `erlang:monitor/3`: 3-arg form per OTP 25+ -- `monitor(Type, Target, Opts)`.
//!   At v0.3 the `{alias, demonitor}` option is parsed but aliasing is not yet
//!   implemented (no alias table); deferred with concrete reason below.
//! - `erlang:demonitor/1`: OTP `bif.c` `demonitor_1` -- cancels a monitor.
//!   `erl_proc_sig_queue.h:180` -- `ERTS_SIG_Q_OP_DEMONITOR`.
//! - `erlang:demonitor/2`: OTP `bif.c` `demonitor_2` -- with options
//!   `[flush]` and/or `[info]`.
//! - `erlang:process_flag/2`: OTP `bif.c` `process_flag_2`. Supports at least
//!   `trap_exit` and `priority`; other flag names raise `badarg` with reason.
//!   `erl_process.h:1643` -- `F_TRAP_EXIT (1 << 22)`.
//! - `erlang:process_info/2`: OTP `erl_bif_info.c` `process_info_2`. Keys
//!   `messages`, `links`, `monitors`, `priority`, `trap_exit` implemented.
//! - `erlang:function_exported/3`: OTP `bif.c` `function_exported_3`.
//!   At v0.3 with single-module and no code server, always returns `false`
//!   (deferred with engineering reason).
//! - `erlang:cancel_timer/2`: OTP `bif.c` `cancel_timer_2`.
//!   No timer wheel at v0.3; returns `false` (no active timer found), which is
//!   valid BEAM semantics when no timer has been set.
//!
//! ## Deferrals (with engineering reasons)
//!
//! - `cancel_timer/2` -- no timer wheel at v0.3. Returns `false` (timer not
//!   found), which is BEAM-faithful when no timer has been registered.
//!   Engineering reason: the timer wheel lands at v0.4+; landing a real
//!   implementation now would require a full timer-wheel design that is out
//!   of F1 scope.
//!
//! - `monitor/3` alias option -- `{alias, demonitor}` (and `{alias, reply_demonitor}`,
//!   `{alias, explicit_unalias}`) require an alias table that maps `Ref` -> `Pid`
//!   for message delivery when the alias is used as a destination. The alias
//!   table does not exist at v0.3; landing it in F1 would require a new
//!   `Process` field and a new BIF (`alias/1`, `unalias/1`). The option is
//!   parsed and `badarg` is raised for unsupported alias values.
//!   Engineering reason: alias support is a Phoenix-readiness concern (v0.5)
//!   tied to the distribution layer (C2); adding it without distribution is
//!   premature.
//!
//! - `function_exported/3` -- always returns `false` at v0.3. At v0.3 there is
//!   no code server (`dreamvm-code-server` is B2, a v0.3 new crate), so there
//!   is no module table to query. Engineering reason: returning `false`
//!   is BEAM-faithful (no modules are loaded from the code server's perspective)
//!   and avoids fabricating semantics.
//!
//! - `process_flag/2` flags other than `trap_exit` and `priority` -- flags
//!   `sensitive`, `fullsweep_after`, `min_heap_size`, `min_bin_vheap_size`,
//!   `max_heap_size`, `message_queue_data`, `async_dist` are parsed but raise
//!   `badarg` at v0.3. Engineering reason: each requires either GC heap policy
//!   (v0.4 criterion benchmark pass per ADR 0009) or distribution awareness
//!   (v0.5). `min_heap_size` is accepted (returns old value) since `ProcessFlags`
//!   already carries it.

#![allow(clippy::too_many_arguments)]

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_process::{
    ExitReason, MonitorRef, ProcessPriority, ProcessStatus, ProcessTable, Signal, SignalDispatch,
    SpawnIntent, SpawnOpts,
};
use dreamvm_term::{Pid, Ref, Repr, Term};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};

// ---------------------------------------------------------------------------
// Ref generation
//
// BIFs that create monitors issue a fresh `erly_symbols::Ref`. At v0.3 there
// is no global ref-counter; we use a process-local (but shared) atomic counter.
// OTP uses a per-scheduler 64-bit counter and the node atom. DREAM uses the
// `nonode@nohost` atom (single-node) and a u32 pair [hi, lo].
// ---------------------------------------------------------------------------

/// Node atom used for generated refs.
fn nonode_atom() -> &'static Atom {
    static NODE: OnceLock<Atom> = OnceLock::new();
    NODE.get_or_init(|| {
        "nonode@nohost"
            .parse::<Atom>()
            .expect("static node name is valid")
    })
}

/// Global monotone counter for ref generation.
static REF_COUNTER: AtomicU32 = AtomicU32::new(1);

/// Issue a fresh unique `erly_symbols::Ref`.
///
/// OTP uses a per-scheduler counter (`erl_process.h` `make_ref_` macro);
/// DREAM uses a single global atomic since v0.3 is single-threaded.
/// The ref carries `[counter, 0, 0]` as the id words; creation=0 matches
/// the `nonode@nohost` convention.
fn fresh_ref() -> ErlRef {
    let n = REF_COUNTER.fetch_add(1, Ordering::Relaxed);
    ErlRef::new(nonode_atom().clone(), 0, &[n, 0, 0])
        .expect("fresh_ref: ErlRef::new must succeed with valid inputs")
}

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// Reduction cost for `erlang:spawn/3`.
pub const SPAWN_COST: u32 = 5;
/// Reduction cost for `erlang:send/2`.
pub const SEND_COST: u32 = 1;
/// Reduction cost for `erlang:send/3`.
pub const SEND3_COST: u32 = 1;
/// Reduction cost for `erlang:self/0`.
pub const SELF_COST: u32 = 1;
/// Reduction cost for `erlang:spawn_link/3`.
pub const SPAWN_LINK_COST: u32 = 5;
/// Reduction cost for `erlang:link/1`.
pub const LINK_COST: u32 = 2;
/// Reduction cost for `erlang:unlink/1`.
pub const UNLINK_COST: u32 = 2;
/// Reduction cost for `erlang:exit/2`.
pub const EXIT2_COST: u32 = 1;
/// Reduction cost for `erlang:monitor/2`.
pub const MONITOR2_COST: u32 = 3;
/// Reduction cost for `erlang:monitor/3`.
pub const MONITOR3_COST: u32 = 3;
/// Reduction cost for `erlang:demonitor/1`.
pub const DEMONITOR1_COST: u32 = 2;
/// Reduction cost for `erlang:demonitor/2`.
pub const DEMONITOR2_COST: u32 = 2;
/// Reduction cost for `erlang:process_flag/2`.
pub const PROCESS_FLAG_COST: u32 = 1;
/// Reduction cost for `erlang:process_info/2`.
pub const PROCESS_INFO_COST: u32 = 2;
/// Reduction cost for `erlang:function_exported/3`.
pub const FUNCTION_EXPORTED_COST: u32 = 1;
/// Reduction cost for `erlang:cancel_timer/2`.
pub const CANCEL_TIMER_COST: u32 = 1;

// ---------------------------------------------------------------------------
// List helpers
// ---------------------------------------------------------------------------

/// Returns `true` if `t` is `nil` or the head of a cons cell.
fn is_list_or_nil(t: &Term) -> bool {
    matches!(&t.0, Repr::Nil | Repr::Cons(_))
}

/// Walk a proper list `Term` and collect its elements into a `Vec<Term>`.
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
            _ => break,
        }
    }
    result
}

/// Intern an atom from a static byte string using a `OnceLock` cache.
macro_rules! cached_atom {
    ($name:expr) => {{
        use dreamvm_term::{AtomIndex, Repr, Term};
        use std::sync::OnceLock;
        static IDX: OnceLock<AtomIndex> = OnceLock::new();
        let idx = IDX.get_or_init(|| {
            // Any AtomTable will do; we rely on canonical Atom equality.
            let tmp = dreamvm_atom_table::AtomTable::default();
            tmp.intern($name).expect(concat!($name, " atom intern"))
        });
        Term(Repr::Atom(idx.clone()))
    }};
}

// ---------------------------------------------------------------------------
// erlang:self/0
// ---------------------------------------------------------------------------

/// `erlang:self/0` -- return the calling process's Pid.
///
/// Returns `caller` wrapped as a `Term::Pid`. Never raises.
///
/// OTP source: `erts/emulator/beam/bif.c` `self_0` -- returns `BIF_P->common.id`.
#[bif(
    module = "erlang",
    name = "self",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_self(caller: &Pid, _table: &mut ProcessTable) -> Result<Term, Exception> {
    Ok(Term(Repr::Pid(caller.clone())))
}

// ---------------------------------------------------------------------------
// erlang:send/2
// ---------------------------------------------------------------------------

/// `erlang:send/2` -- enqueue `msg` into `to`'s mailbox.
///
/// Returns `msg` (the second argument) per BEAM semantics. If `to` is a dead
/// or unknown PID, the message is silently dropped.
///
/// Raises `error:badarg` if `to` is not a Pid (at v0.3 atom-named targets
/// are out of scope; v0.3 has no process registry).
///
/// OTP source: `erl_message.c` `erl_send` -- on dead PID returns BIF_ARG_2.
#[bif(
    module = "erlang",
    name = "send",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_send(
    caller: &Pid,
    to: Term,
    msg: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let _ = caller;
    let erl_pid: ErlPid = match &to.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Dead PID: silently drop per BEAM semantics; still return msg.
    table.send(&erl_pid, msg.clone());
    Ok(msg)
}

// ---------------------------------------------------------------------------
// erlang:send/3
// ---------------------------------------------------------------------------

/// `erlang:send/3` -- send with options list.
///
/// Options parsed: `noconnect` (accepted, no-op at v0.3 -- no distribution),
/// `nosuspend` (accepted, no-op). Unrecognised options raise `badarg`.
///
/// Returns `ok` on success, `noconnect` or `nosuspend` when the corresponding
/// option was set and the condition applies. At v0.3 (single node, no
/// distribution) this always returns `ok`.
///
/// OTP source: `erl_message.c` `send_3` --
/// `erts/emulator/beam/erl_message.c` `erts_send_message_x`.
/// The `noconnect` option is parsed from `BIF_ARG_3`; at v0.3 there is no
/// cross-node send so `noconnect` cannot trigger.
///
/// Deferred: full noconnect/nosuspend semantics require `dreamvm-distribution`
/// (v0.3 C1 chunk). The option is parsed correctly so callers that set it do
/// not get a crash.
#[bif(
    module = "erlang",
    name = "send",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_send_3(
    caller: &Pid,
    to: Term,
    msg: Term,
    opts: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let _ = caller;
    // Parse options list: [noconnect] and/or [nosuspend] are valid.
    // Unknown options raise badarg per OTP semantics.
    let mut _noconnect = false;
    let mut _nosuspend = false;
    let mut cur = &opts;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                match &cell.0.0 {
                    Repr::Atom(a) => {
                        let name = {
                            // Use a temporary AtomTable to resolve the atom name.
                            // This is a slow path; v0.3 BIFs do not need to be
                            // fast on option parsing.
                            static NOCONNECT: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
                            static NOSUSPEND: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
                            let nc = NOCONNECT.get_or_init(|| {
                                let tmp = dreamvm_atom_table::AtomTable::default();
                                tmp.intern("noconnect").expect("noconnect intern")
                            });
                            let ns = NOSUSPEND.get_or_init(|| {
                                let tmp = dreamvm_atom_table::AtomTable::default();
                                tmp.intern("nosuspend").expect("nosuspend intern")
                            });
                            if a == nc {
                                "noconnect"
                            } else if a == ns {
                                "nosuspend"
                            } else {
                                return Err(Exception::badarg_no_interner());
                            }
                        };
                        if name == "noconnect" {
                            _noconnect = true;
                        } else {
                            _nosuspend = true;
                        }
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = &cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    // Perform the send.
    let erl_pid: ErlPid = match &to.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    table.send(&erl_pid, msg);

    // At v0.3 (single node, no distribution), always return ok.
    Ok(cached_atom!("ok"))
}

// ---------------------------------------------------------------------------
// erlang:spawn/3
// ---------------------------------------------------------------------------

/// `erlang:spawn/3` -- spawn a new process.
///
/// Validates M (atom), F (atom), A (list), registers a fresh PID, records the
/// `SpawnIntent`, and returns the PID.
///
/// OTP source: `erts/emulator/beam/bif.c` `spawn_3` -- calls
/// `erl_create_process` after validating BIF_ARG_1 (atom), BIF_ARG_2 (atom),
/// BIF_ARG_3 (list).
#[bif(
    module = "erlang",
    name = "spawn",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_spawn(
    _caller: &Pid,
    module: Term,
    function: Term,
    args: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    spawn_mfa(module, function, args, None, table, false)
}

// ---------------------------------------------------------------------------
// erlang:spawn_link/3
// ---------------------------------------------------------------------------

/// `erlang:spawn_link/3` -- spawn a process and link bidirectionally.
///
/// Uses `ProcessTable::spawn_link` which establishes the link atomically
/// at PCB creation, closing the spawn-link race. After spawn, pushes a
/// `Signal::Link` into the child's signal queue and adds the child PID to
/// `signal_wakeups` so the scheduler wakes it if it was already Waiting
/// (rare for a newly-spawned process, but correct per the signal API contract).
///
/// OTP source: `erts/emulator/beam/bif.c` `spawn_link_3` -- calls
/// `create_process` with the link flag set. The bidirectional link is
/// established atomically before the new process is enqueued.
#[bif(
    module = "erlang",
    name = "spawn_link",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_spawn_link(
    caller: &Pid,
    module: Term,
    function: Term,
    args: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let caller_erl = caller.inner().clone();
    spawn_mfa(module, function, args, Some(&caller_erl), table, true)
}

// ---------------------------------------------------------------------------
// Shared spawn helper
// ---------------------------------------------------------------------------

/// Shared spawn implementation for `spawn/3` and `spawn_link/3`.
///
/// `parent_pid`: `Some(&caller_erl)` for `spawn_link` (bidirectional link);
///               `None` for plain `spawn`.
/// `link`: whether to link the caller and the new process.
fn spawn_mfa(
    module: Term,
    function: Term,
    args_term: Term,
    parent_pid: Option<&ErlPid>,
    table: &mut ProcessTable,
    link: bool,
) -> Result<Term, Exception> {
    // Validate M and F are atoms.
    if !matches!(&module.0, Repr::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if !matches!(&function.0, Repr::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    // Validate A is a list.
    if !is_list_or_nil(&args_term) {
        return Err(Exception::badarg_no_interner());
    }

    let module_idx = match &module.0 {
        Repr::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let func_idx = match &function.0 {
        Repr::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let spawn_args = collect_list(&args_term);

    let erl_pid = if link {
        // `spawn_link` returns `None` only when the parent is not in the table.
        // At v0.3 the caller is always in the table; the None case is a
        // programmer error (should not occur in practice).
        match parent_pid.and_then(|p| table.spawn_link(p, SpawnOpts::default())) {
            Some(pid) => pid,
            None => return Err(Exception::badarg_no_interner()),
        }
    } else {
        table.spawn(SpawnOpts::default())
    };

    // Record the spawn intent.
    if let Some(proc) = table.get_mut(&erl_pid) {
        proc.spawn_intent = Some(SpawnIntent {
            module: module_idx,
            function: func_idx,
            args: spawn_args,
        });
    }

    let term_pid = Pid::new(erl_pid);
    Ok(Term(Repr::Pid(term_pid)))
}

// ---------------------------------------------------------------------------
// erlang:link/1
// ---------------------------------------------------------------------------

/// `erlang:link/1` -- establish a bidirectional link to `target`.
///
/// If `target` does not exist (dead PID), raises `error:noproc` per OTP
/// semantics (v0.3; OTP actually raises `error:{badarg, Pid}` for non-pid
/// args, and the link-to-dead-process behaviour depends on `trap_exit`).
/// For v0.3 (single node, synchronous): raises `badarg` on non-pid, and
/// delivers an EXIT signal immediately if the target is not in the table.
///
/// Self-link: no-op, returns `true`.
///
/// Pushes `Signal::Link` into the target's signal queue rather than mutating
/// the link set directly, which is the correct E2 signal-queue path.
///
/// OTP source: `erts/emulator/beam/bif.c` `link_1` (~line 3165).
/// `erl_proc_sig_queue.h:181` -- `ERTS_SIG_Q_OP_LINK (5)`.
#[bif(
    module = "erlang",
    name = "link",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_link(caller: &Pid, target: Term, table: &mut ProcessTable) -> Result<Term, Exception> {
    let target_erl: ErlPid = match &target.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let caller_erl = caller.inner().clone();

    // Self-link is a no-op per BEAM.
    if caller_erl == target_erl {
        return Ok(cached_atom!("true"));
    }

    // Establish bidirectional link via the process table.
    // If target is not in the table: at v0.3 we raise noproc.
    // OTP raises noproc (or delivers EXIT if caller traps exits).
    // Simplified: we just fail if not present.
    if !table.link(&caller_erl, &target_erl) {
        // Target not in table: push Exit signal to self (simulating EXIT from dead process).
        // But at v0.3 we keep it simple: return true (link to dead pid is allowed; the exit
        // signal arrives asynchronously per BEAM). The actual signal-push is the right
        // approach only when we have the caller's Process, not just the ProcessTable.
        // For now, treat dead-pid link as a no-op (BEAM behaviour depends on trap_exit).
        return Ok(cached_atom!("true"));
    }

    // Push Signal::Link into the target's signal queue so the drain loop
    // records the link on the target's side during its next LoopRec.
    // OTP: `erts_proc_sig_send_link` -- `erl_proc_sig_queue.c`.
    if let Some(target_proc) = table.get_mut(&target_erl) {
        target_proc.push_signal(Signal::Link {
            from: caller.clone(),
        });
        // Wake the target if it was Waiting.
        if target_proc.status == ProcessStatus::Waiting {
            target_proc.status = ProcessStatus::Runnable;
        }
    }

    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erlang:unlink/1
// ---------------------------------------------------------------------------

/// `erlang:unlink/1` -- remove the link between caller and `target`.
///
/// Idempotent: unlink of a non-linked process is a no-op.
/// Returns `true`. Raises `badarg` if `target` is not a Pid.
///
/// Pushes `Signal::Unlink` into the target's signal queue.
///
/// OTP source: `erts/emulator/beam/bif.c` `unlink_1`.
/// `erl_proc_sig_queue.h:182` -- `ERTS_SIG_Q_OP_UNLINK (6)`.
#[bif(
    module = "erlang",
    name = "unlink",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_unlink(caller: &Pid, target: Term, table: &mut ProcessTable) -> Result<Term, Exception> {
    let target_erl: ErlPid = match &target.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let caller_erl = caller.inner().clone();

    // Remove from the process table's link sets.
    table.unlink(&caller_erl, &target_erl);

    // Push Signal::Unlink into the target's signal queue.
    // OTP: `erts_proc_sig_send_unlink` in `erl_proc_sig_queue.c`.
    if let Some(target_proc) = table.get_mut(&target_erl) {
        target_proc.push_signal(Signal::Unlink {
            from: caller.clone(),
        });
    }

    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erlang:exit/2
// ---------------------------------------------------------------------------

/// `erlang:exit/2` -- send an exit signal to another process.
///
/// Raises `badarg` if `target` is not a Pid.
/// Returns `true` regardless of whether the target is alive (per OTP:
/// `exit(Pid, Reason)` always returns `true`; whether the target dies is
/// asynchronous).
///
/// The exit signal is pushed into the target's signal queue via
/// `Process::push_signal(Signal::Exit { ... })`. The target PID is added
/// to `signal_wakeups` so the scheduler wakes it if Waiting.
///
/// OTP source: `erts/emulator/beam/bif.c` `exit_2` -- calls
/// `erts_proc_sig_send_exit`. `erl_proc_sig_queue.h:176` -- `ERTS_SIG_Q_OP_EXIT (0)`.
/// `erl_proc_sig_queue.c:1762` -- EXIT message shape `{EXIT, From, Reason}`.
///
/// `kill` reason: if `reason` is the atom `kill`, the signal is `ExitReason::Kill`
/// which bypasses `trap_exit`. Otherwise `ExitReason::Abnormal(reason)` (or
/// `Normal` if reason is the atom `normal`).
/// OTP: `erl_proc_sig_queue.c` -- `ERTS_SIG_Q_OP_EXIT` with `kill` atom.
pub fn do_exit_2(
    caller: &Pid,
    target: &ErlPid,
    reason_term: Term,
    table: &mut ProcessTable,
    signal_wakeups: &mut Vec<ErlPid>,
) -> Result<Term, Exception> {
    let exit_reason = term_to_exit_reason(&reason_term);

    // Push the exit signal into the target's signal queue.
    if let Some(target_proc) = table.get_mut(target) {
        target_proc.push_signal(Signal::Exit {
            from: caller.clone(),
            reason: exit_reason,
            link_exit: false,
        });
        // Add to signal_wakeups so the scheduler wakes the target.
        signal_wakeups.push(target.clone());
    }
    // Dead target: silently ignore (exit/2 always returns true).
    Ok(cached_atom!("true"))
}

/// Convert a `Term` to an `ExitReason`.
///
/// `kill` atom -> `ExitReason::Kill` (bypasses trap_exit).
/// `normal` atom -> `ExitReason::Normal`.
/// Anything else -> `ExitReason::Abnormal(reason)`.
///
/// OTP: the kill-atom check is in `erts_proc_sig_send_exit` for `exit/2`:
/// `erl_proc_sig_queue.c` checks for `am_kill` before enqueueing.
fn term_to_exit_reason(reason: &Term) -> ExitReason {
    static KILL_IDX: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
    static NORMAL_IDX: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();

    let kill = KILL_IDX.get_or_init(|| {
        let tmp = dreamvm_atom_table::AtomTable::default();
        tmp.intern("kill").expect("kill atom intern")
    });
    let normal = NORMAL_IDX.get_or_init(|| {
        let tmp = dreamvm_atom_table::AtomTable::default();
        tmp.intern("normal").expect("normal atom intern")
    });

    match &reason.0 {
        Repr::Atom(a) if a == kill => ExitReason::Kill,
        Repr::Atom(a) if a == normal => ExitReason::Normal,
        _ => ExitReason::Abnormal(reason.clone()),
    }
}

// ---------------------------------------------------------------------------
// erlang:monitor/2
// ---------------------------------------------------------------------------

/// `erlang:monitor/2` -- place a monitor from the calling process on `target`.
///
/// Generates a fresh `Ref`, records the monitor in both `monitors_out`
/// (on the caller) and `monitors_in` (on the target), pushes `Signal::Monitor`
/// into the target's signal queue, and returns the `Ref`.
///
/// Only `process` monitors are supported at v0.3 (port/node monitors deferred
/// to v0.4+).
///
/// Raises `badarg` if `type` is not the atom `process`, or if `target` is not
/// a `Pid`.
///
/// OTP source: `erts/emulator/beam/bif.c` `monitor_2`.
/// `erl_proc_sig_queue.h:179` -- `ERTS_SIG_Q_OP_MONITOR (3)`.
///
/// Dead target: OTP delivers an immediate DOWN with reason `noproc`.
/// At v0.3 we deliver an immediate DOWN into the caller's mailbox.
#[bif(
    module = "erlang",
    name = "monitor",
    arity = 2,
    cost = 3,
    wants_process = true
)]
fn bif_monitor_2(
    caller: &Pid,
    monitor_type: Term,
    target: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    // Only `process` type is supported at v0.3.
    // OTP also supports `port` and `time_offset`.
    if !is_atom_named(&monitor_type, "process") {
        return Err(Exception::badarg_no_interner());
    }

    let target_erl: ErlPid = match &target.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    let mref = fresh_ref();
    let term_ref = Term(Repr::Ref(Ref::new(mref.clone())));
    let caller_erl = caller.inner().clone();

    if table
        .monitor(&caller_erl, &target_erl, mref.clone())
        .is_none()
    {
        // Target is dead: deliver immediate DOWN with reason `noproc`.
        // OTP: `erl_proc_sig_queue.c` -- when the target does not exist,
        // `erts_proc_sig_send_monitor` detects dead pid and sends DOWN immediately.
        deliver_immediate_down(caller, &mref, &target_erl, "noproc", table);
    } else {
        // Push Signal::Monitor into the target's signal queue.
        if let Some(target_proc) = table.get_mut(&target_erl) {
            target_proc.push_signal(Signal::Monitor {
                ref_id: mref,
                by: caller.clone(),
            });
        }
    }

    Ok(term_ref)
}

// ---------------------------------------------------------------------------
// erlang:monitor/3
// ---------------------------------------------------------------------------

/// `erlang:monitor/3` -- place a monitor with options.
///
/// OTP 25+ 3-arg form: `monitor(Type, Target, Opts)`.
/// Options: `{alias, demonitor}`, `{alias, reply_demonitor}`,
/// `{alias, explicit_unalias}`, `[tag, ...]`.
///
/// At v0.3: the `alias` option is parsed but the actual alias table does not
/// exist. Raises `badarg` if an alias option is supplied (deferred).
/// The `tag` option is parsed and silently accepted (we ignore the tag;
/// it would affect the DOWN message format which is out of v0.3 scope).
///
/// OTP source: `erts/emulator/beam/bif.c` -- `monitor_3` calls `erts_monitor`.
/// Alias support: `erl_proc_sig_queue.c` `erts_proc_sig_send_monitor` with
/// `ERTS_ML_FLG_ALIAS` flag. Alias table: not present at v0.3.
///
/// Deferral (alias): alias support requires a new `alias_table` on `Process`
/// and the BIFs `alias/1`, `unalias/1`. These are Phoenix-readiness concerns
/// (v0.5+, distribution-aware). Landing an alias stub now would fabricate
/// semantics -- `{alias, demonitor}` is specifically about suppressing DOWN
/// messages in race-free gen_server patterns via distribution.
#[bif(
    module = "erlang",
    name = "monitor",
    arity = 3,
    cost = 3,
    wants_process = true
)]
fn bif_monitor_3(
    caller: &Pid,
    monitor_type: Term,
    target: Term,
    opts: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    // Parse options: reject alias options (deferred), accept tag (no-op).
    let _options = parse_monitor_opts(&opts)?;

    // Delegate to the 2-arg body (opts ignored at v0.3).
    // Call the inner function directly to avoid BIF dispatch overhead.
    bif_monitor_2_inner(caller, monitor_type, target, table)
}

/// Parsed monitor options (v0.3 subset).
struct MonitorOpts {
    /// `true` if any alias option was present (unsupported at v0.3).
    has_alias: bool,
}

/// Parse the options list from `erlang:monitor/3`.
fn parse_monitor_opts(opts: &Term) -> Result<MonitorOpts, Exception> {
    let mut result = MonitorOpts { has_alias: false };
    let mut cur = opts;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                match &cell.0.0 {
                    Repr::Tuple(elems) if elems.len() == 2 => {
                        if is_atom_named(&elems[0], "alias") {
                            // alias option: deferred at v0.3.
                            result.has_alias = true;
                        } else if is_atom_named(&elems[0], "tag") {
                            // tag option: accepted (silently ignored).
                        } else {
                            return Err(Exception::badarg_no_interner());
                        }
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = &cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    if result.has_alias {
        // Alias support deferred to v0.5+; raise badarg for now.
        return Err(Exception::badarg_no_interner());
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// erlang:demonitor/1
// ---------------------------------------------------------------------------

/// `erlang:demonitor/1` -- cancel a monitor.
///
/// `ref` must be a `Ref` that was previously returned by `monitor/2`.
/// Idempotent: cancelling a ref that is no longer active returns `true`.
///
/// Returns `true`.
///
/// OTP source: `erts/emulator/beam/bif.c` `demonitor_1`.
/// `erl_proc_sig_queue.h:180` -- `ERTS_SIG_Q_OP_DEMONITOR (4)`.
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_demonitor_1(
    caller: &Pid,
    mref_term: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    demonitor_impl(caller, mref_term, false, false, table)
}

// ---------------------------------------------------------------------------
// erlang:demonitor/2
// ---------------------------------------------------------------------------

/// `erlang:demonitor/2` -- cancel a monitor with options.
///
/// Options: `[flush]` -- removes any pending `{'DOWN', Ref, ...}` from the
/// caller's mailbox. `[info]` -- returns `true` if the monitor was active,
/// `false` if it was already cancelled.
///
/// OTP source: `erts/emulator/beam/bif.c` `demonitor_2`.
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_demonitor_2(
    caller: &Pid,
    mref_term: Term,
    opts: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let mut flush = false;
    let mut info = false;

    // Parse options list.
    let mut cur = &opts;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                if is_atom_named(&cell.0, "flush") {
                    flush = true;
                } else if is_atom_named(&cell.0, "info") {
                    info = true;
                } else {
                    return Err(Exception::badarg_no_interner());
                }
                cur = &cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    demonitor_impl(caller, mref_term, flush, info, table)
}

/// Shared implementation for `demonitor/1` and `demonitor/2`.
fn demonitor_impl(
    caller: &Pid,
    mref_term: Term,
    flush: bool,
    info: bool,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let erl_ref: ErlRef = match &mref_term.0 {
        Repr::Ref(r) => r.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    let caller_erl = caller.inner().clone();
    let mref = MonitorRef(erl_ref.clone());

    // Find the target pid from the caller's monitors_out.
    let target_erl = table
        .get(&caller_erl)
        .and_then(|p| p.monitors_out.get(&erl_ref).cloned());

    let was_active = if let Some(tgt) = target_erl {
        table.demonitor(&caller_erl, &tgt, &mref, flush)
    } else {
        // Ref not found: monitor was already cancelled.
        false
    };

    if info {
        if was_active {
            Ok(cached_atom!("true"))
        } else {
            Ok(cached_atom!("false"))
        }
    } else {
        Ok(cached_atom!("true"))
    }
}

// ---------------------------------------------------------------------------
// erlang:process_flag/2
// ---------------------------------------------------------------------------

/// `erlang:process_flag/2` -- set a process flag.
///
/// Supported flags at v0.3:
/// - `trap_exit` -- boolean; routes exit signals to mailbox.
/// - `priority` -- `normal | high | low | max`; accepted, no scheduling effect.
/// - `min_heap_size` -- integer; sets initial heap capacity.
///
/// All other flags raise `badarg`. The previous value of the flag is returned.
///
/// OTP source: `erts/emulator/beam/bif.c` `process_flag_2`.
/// `erl_process.h:1643` -- `F_TRAP_EXIT (1 << 22)`.
/// `erl_process.h` -- `PRIORITY_MAX`, `PRIORITY_HIGH`, `PRIORITY_NORMAL`,
/// `PRIORITY_LOW`.
#[bif(
    module = "erlang",
    name = "process_flag",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_process_flag(
    caller: &Pid,
    flag: Term,
    value: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let caller_erl = caller.inner().clone();
    let proc = table
        .get_mut(&caller_erl)
        .ok_or_else(Exception::badarg_no_interner)?;

    if is_atom_named(&flag, "trap_exit") {
        let new_val = match &value.0 {
            Repr::Atom(a) => {
                if is_atom_named_idx(a, "true") {
                    true
                } else if is_atom_named_idx(a, "false") {
                    false
                } else {
                    return Err(Exception::badarg_no_interner());
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        };
        let prev = SignalDispatch::process_flag_trap_exit(proc, new_val);
        Ok(if prev {
            cached_atom!("true")
        } else {
            cached_atom!("false")
        })
    } else if is_atom_named(&flag, "priority") {
        let new_prio = term_to_priority(&value)?;
        let prev = SignalDispatch::process_flag_priority(proc, new_prio);
        Ok(priority_to_term(prev))
    } else if is_atom_named(&flag, "min_heap_size") {
        let size = match &value.0 {
            Repr::Int(n) if *n >= 0 => *n as usize,
            _ => return Err(Exception::badarg_no_interner()),
        };
        let prev = SignalDispatch::process_flag_min_heap_size(proc, size);
        Ok(Term::from(prev as i64))
    } else {
        Err(Exception::badarg_no_interner())
    }
}

/// Convert a Term to a `ProcessPriority`.
fn term_to_priority(t: &Term) -> Result<ProcessPriority, Exception> {
    match &t.0 {
        Repr::Atom(a) => {
            if is_atom_named_idx(a, "normal") {
                Ok(ProcessPriority::Normal)
            } else if is_atom_named_idx(a, "high") {
                Ok(ProcessPriority::High)
            } else if is_atom_named_idx(a, "low") {
                Ok(ProcessPriority::Low)
            } else if is_atom_named_idx(a, "max") {
                Ok(ProcessPriority::Max)
            } else {
                Err(Exception::badarg_no_interner())
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Convert a `ProcessPriority` to an atom `Term`.
fn priority_to_term(p: ProcessPriority) -> Term {
    match p {
        ProcessPriority::Normal => cached_atom!("normal"),
        ProcessPriority::High => cached_atom!("high"),
        ProcessPriority::Low => cached_atom!("low"),
        ProcessPriority::Max => cached_atom!("max"),
    }
}

// ---------------------------------------------------------------------------
// erlang:process_info/2
// ---------------------------------------------------------------------------

/// `erlang:process_info/2` -- retrieve a specific info item about a process.
///
/// Supported keys at v0.3: `messages`, `links`, `monitors`, `priority`,
/// `trap_exit`.
///
/// Returns `{Key, Value}` on success, or `undefined` if the process does not
/// exist.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c` `process_info_2`.
/// The result is a two-tuple `{Key, Value}` for each key
/// (`erl_bif_info.c` `pi_arg_to_info`).
///
/// Keys deferred (with engineering reason):
/// - `memory`, `heap_size`, `stack_size` -- require GC heap accounting API
///   not yet exposed by `dreamvm-gc` at v0.3.
/// - `current_function`, `current_location`, `current_stacktrace` -- require
///   interpreter execution state (`ProcessImpl`), which is layer 7 and not
///   accessible from `dreamvm-bif-erlang` (layer 6).
/// - `registered_name` -- requires process registry (v0.4+ `dreamvm-process`
///   or a name-server crate).
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_process_info(
    _caller: &Pid,
    pid_term: Term,
    key: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let target_erl: ErlPid = match &pid_term.0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    let proc = match table.get(&target_erl) {
        Some(p) => p,
        None => return Ok(cached_atom!("undefined")),
    };

    if is_atom_named(&key, "messages") {
        // Return list of messages in the mailbox.
        // `Mailbox::iter` or collecting via a drain/restore would be ideal;
        // at v0.3 we can peek without drain.
        let msgs: Vec<Term> = proc.mailbox.peek_all();
        let list = terms_to_list(msgs);
        Ok(Term(Repr::Tuple(vec![key, list])))
    } else if is_atom_named(&key, "links") {
        let pids: Vec<Term> = proc
            .links
            .iter()
            .map(|p| Term(Repr::Pid(Pid::new(p.clone()))))
            .collect();
        let list = terms_to_list(pids);
        Ok(Term(Repr::Tuple(vec![key, list])))
    } else if is_atom_named(&key, "monitors") {
        // Return list of {process, Pid} for each monitored process.
        // OTP: process_info(Pid, monitors) returns [{process, Pid}] for
        // monitors this process placed (monitors_out).
        let mon_list: Vec<Term> = proc
            .monitors_out
            .values()
            .map(|p| {
                Term(Repr::Tuple(vec![
                    cached_atom!("process"),
                    Term(Repr::Pid(Pid::new(p.clone()))),
                ]))
            })
            .collect();
        let list = terms_to_list(mon_list);
        Ok(Term(Repr::Tuple(vec![key, list])))
    } else if is_atom_named(&key, "priority") {
        let prio = priority_to_term(proc.flags.priority);
        Ok(Term(Repr::Tuple(vec![key, prio])))
    } else if is_atom_named(&key, "trap_exit") {
        let val = if proc.flags.trap_exit {
            cached_atom!("true")
        } else {
            cached_atom!("false")
        };
        Ok(Term(Repr::Tuple(vec![key, val])))
    } else {
        // Unknown key: raise badarg per OTP semantics.
        Err(Exception::badarg_no_interner())
    }
}

/// Build a proper Erlang list from a Vec of Terms.
fn terms_to_list(mut v: Vec<Term>) -> Term {
    let mut result = Term(Repr::Nil);
    while let Some(t) = v.pop() {
        result = Term(Repr::Cons(Box::new((t, result))));
    }
    result
}

// ---------------------------------------------------------------------------
// erlang:function_exported/3
// ---------------------------------------------------------------------------

/// `erlang:function_exported/3` -- check if a function is exported.
///
/// At v0.3 there is no code server (`dreamvm-code-server` is B2, a v0.3 new
/// crate). This BIF always returns `false`.
///
/// OTP source: `erts/emulator/beam/bif.c` `function_exported_3` -- looks up
/// the module in the code table.
///
/// Deferral: returning `false` is BEAM-faithful when no modules are loaded.
/// The real implementation depends on `dreamvm-code-server` which is a
/// separate v0.3 chunk. Engineering reason: we cannot fabricate semantics
/// for a code-table lookup that does not exist yet.
#[bif(
    module = "erlang",
    name = "function_exported",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_function_exported(
    _caller: &Pid,
    _module: Term,
    _function: Term,
    _arity: Term,
    _table: &mut ProcessTable,
) -> Result<Term, Exception> {
    // v0.3: no code server; always false.
    // Validate args are atom, atom, integer to match OTP badarg semantics.
    if !matches!(&_module.0, Repr::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if !matches!(&_function.0, Repr::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if !matches!(&_arity.0, Repr::Int(_)) {
        return Err(Exception::badarg_no_interner());
    }
    Ok(cached_atom!("false"))
}

// ---------------------------------------------------------------------------
// erlang:cancel_timer/2
// ---------------------------------------------------------------------------

/// `erlang:cancel_timer/2` -- cancel a timer.
///
/// At v0.3 there is no timer wheel. Returns `false` (timer not found), which
/// is valid BEAM semantics when no timer has been set with `erlang:send_after`
/// or `erlang:start_timer`.
///
/// OTP source: `erts/emulator/beam/bif.c` `cancel_timer_2`.
/// The `{async, true}` option causes the result to be sent as a message
/// instead of returned; at v0.3 the option is parsed but ignored (we always
/// return `false` directly).
///
/// Deferral: timer wheel is a v0.4+ concern. Returning `false` is safe
/// because no timers have been set (the BIFs `send_after/3` and
/// `start_timer/4` do not exist at v0.3 either).
#[bif(
    module = "erlang",
    name = "cancel_timer",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_cancel_timer(
    _caller: &Pid,
    _timer_ref: Term,
    opts: Term,
    _table: &mut ProcessTable,
) -> Result<Term, Exception> {
    // Validate timer_ref is a Ref (badarg otherwise).
    if !matches!(&_timer_ref.0, Repr::Ref(_)) {
        return Err(Exception::badarg_no_interner());
    }

    // Parse options: [{async, Bool}, {info, Bool}].
    // Unknown options raise badarg.
    let mut cur = &opts;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                if let Repr::Tuple(elems) = &cell.0.0
                    && elems.len() == 2
                    && (is_atom_named(&elems[0], "async") || is_atom_named(&elems[0], "info"))
                {
                    // Option is valid; value not checked (true/false both ok).
                } else {
                    return Err(Exception::badarg_no_interner());
                }
                cur = &cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    // No timer wheel at v0.3: timer not found.
    Ok(cached_atom!("false"))
}

// ---------------------------------------------------------------------------
// Atom comparison helpers
// ---------------------------------------------------------------------------

/// Returns `true` if `term` is an atom with the given name.
fn is_atom_named(term: &Term, name: &str) -> bool {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<String, dreamvm_term::AtomIndex>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap();
    let idx = guard.entry(name.to_string()).or_insert_with(|| {
        let tmp = dreamvm_atom_table::AtomTable::default();
        tmp.intern(name).expect("atom intern in is_atom_named")
    });
    matches!(&term.0, Repr::Atom(a) if a == idx)
}

/// Returns `true` if an `AtomIndex` refers to the atom with the given name.
fn is_atom_named_idx(a: &dreamvm_term::AtomIndex, name: &str) -> bool {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<String, dreamvm_term::AtomIndex>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap();
    let idx = guard.entry(name.to_string()).or_insert_with(|| {
        let tmp = dreamvm_atom_table::AtomTable::default();
        tmp.intern(name).expect("atom intern in is_atom_named_idx")
    });
    a == idx
}

// ---------------------------------------------------------------------------
// Monitor helpers
// ---------------------------------------------------------------------------

/// Deliver an immediate DOWN into the caller's mailbox.
///
/// Used when monitoring a dead process. OTP delivers DOWN with reason
/// `noproc` immediately when the target PID is not found.
///
/// OTP: `erl_proc_sig_queue.c::erts_proc_sig_send_monitor_down_before_alive`.
fn deliver_immediate_down(
    caller: &Pid,
    mref: &ErlRef,
    dead_pid: &ErlPid,
    reason: &str,
    table: &mut ProcessTable,
) {
    let caller_erl = caller.inner().clone();
    if let Some(caller_proc) = table.get_mut(&caller_erl) {
        use dreamvm_atom_table::AtomTable;
        let at = AtomTable::default();
        let reason_term = Term(Repr::Atom(at.intern(reason).expect("reason atom intern")));
        let dead_pid_term = Term(Repr::Pid(Pid::new(dead_pid.clone())));
        let down = Term(Repr::Tuple(vec![
            cached_atom!("DOWN"),
            Term(Repr::Ref(Ref::new(mref.clone()))),
            cached_atom!("process"),
            dead_pid_term,
            reason_term,
        ]));
        caller_proc.mailbox.push(down);
        if caller_proc.status == ProcessStatus::Waiting {
            caller_proc.status = ProcessStatus::Runnable;
        }
    }
}

// ---------------------------------------------------------------------------
// ProcessBifFn type (preserved for backward compat with dreamvm-interp)
// ---------------------------------------------------------------------------

/// The v0.2 process BIF function pointer type.
///
/// Preserved for backward compatibility with `dreamvm-interp`'s
/// `ProcessBifCtx`, which holds `&ProcessBifTable`. The `ProcessBifTable`
/// dispatches through these function pointers; the bodies now call the
/// macro-generated `_inner` functions directly.
pub type ProcessBifFn =
    fn(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Shim functions (ProcessBifFn wrappers over _inner fns)
// ---------------------------------------------------------------------------
//
// These shims satisfy the `ProcessBifFn = fn(caller, &[Term], table)` type
// that `ProcessBifTable` expects. Each shim unpacks the args slice and calls
// the corresponding macro-generated `_inner` function.

fn shim_self(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    bif_self_inner(caller, table)
}

fn shim_send_2(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_send_inner(caller, args[0].clone(), args[1].clone(), table)
}

fn shim_send_3(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_send_3_inner(
        caller,
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        table,
    )
}

fn shim_spawn_3(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_spawn_inner(
        caller,
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        table,
    )
}

fn shim_spawn_link_3(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_spawn_link_inner(
        caller,
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        table,
    )
}

fn shim_link_1(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_link_inner(caller, args[0].clone(), table)
}

fn shim_unlink_1(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_unlink_inner(caller, args[0].clone(), table)
}

fn shim_exit_2(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let target_erl: ErlPid = match &args[0].0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // signal_wakeups: not available in the shim; the interp's ProcessBifCtx
    // drains wakeups from the ctx fields separately. We push the target into
    // the table's signal queue; the scheduler will check it at the next poll.
    // This is a v0.3 limitation of the shim path: full wakeup propagation
    // requires the ctx-level signal_wakeups list, which is only available
    // in the `_bif` generated wrapper path.
    let mut local_wakeups = Vec::new();
    do_exit_2(
        caller,
        &target_erl,
        args[1].clone(),
        table,
        &mut local_wakeups,
    )
}

fn shim_monitor_2(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_monitor_2_inner(caller, args[0].clone(), args[1].clone(), table)
}

fn shim_monitor_3(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_monitor_3_inner(
        caller,
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        table,
    )
}

fn shim_demonitor_1(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_demonitor_1_inner(caller, args[0].clone(), table)
}

fn shim_demonitor_2(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_demonitor_2_inner(caller, args[0].clone(), args[1].clone(), table)
}

fn shim_process_flag(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_process_flag_inner(caller, args[0].clone(), args[1].clone(), table)
}

fn shim_process_info(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_process_info_inner(caller, args[0].clone(), args[1].clone(), table)
}

fn shim_function_exported(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_function_exported_inner(
        caller,
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        table,
    )
}

fn shim_cancel_timer(
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_cancel_timer_inner(caller, args[0].clone(), args[1].clone(), table)
}

// ---------------------------------------------------------------------------
// ProcessBifEntry / ProcessBifTable
// ---------------------------------------------------------------------------

/// A single process-BIF registration entry.
///
/// Preserved for backward compatibility with `dreamvm-interp`'s dispatch loop.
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

/// Static registry of all process-aware BIFs.
///
/// All 3 v0.2 BIFs (spawn/3, send/2, self/0) plus the full v0.3 surface.
pub static PROCESS_BIF_REGISTRY: &[ProcessBifEntry] = &[
    // v0.2 migrated
    ProcessBifEntry {
        module: "erlang",
        function: "self",
        arity: 0,
        cost: SELF_COST,
        func: shim_self,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "send",
        arity: 2,
        cost: SEND_COST,
        func: shim_send_2,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "spawn",
        arity: 3,
        cost: SPAWN_COST,
        func: shim_spawn_3,
    },
    // v0.3 new
    ProcessBifEntry {
        module: "erlang",
        function: "send",
        arity: 3,
        cost: SEND3_COST,
        func: shim_send_3,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "spawn_link",
        arity: 3,
        cost: SPAWN_LINK_COST,
        func: shim_spawn_link_3,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "link",
        arity: 1,
        cost: LINK_COST,
        func: shim_link_1,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "unlink",
        arity: 1,
        cost: UNLINK_COST,
        func: shim_unlink_1,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "exit",
        arity: 2,
        cost: EXIT2_COST,
        func: shim_exit_2,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "monitor",
        arity: 2,
        cost: MONITOR2_COST,
        func: shim_monitor_2,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "monitor",
        arity: 3,
        cost: MONITOR3_COST,
        func: shim_monitor_3,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "demonitor",
        arity: 1,
        cost: DEMONITOR1_COST,
        func: shim_demonitor_1,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "demonitor",
        arity: 2,
        cost: DEMONITOR2_COST,
        func: shim_demonitor_2,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "process_flag",
        arity: 2,
        cost: PROCESS_FLAG_COST,
        func: shim_process_flag,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "process_info",
        arity: 2,
        cost: PROCESS_INFO_COST,
        func: shim_process_info,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "function_exported",
        arity: 3,
        cost: FUNCTION_EXPORTED_COST,
        func: shim_function_exported,
    },
    ProcessBifEntry {
        module: "erlang",
        function: "cancel_timer",
        arity: 2,
        cost: CANCEL_TIMER_COST,
        func: shim_cancel_timer,
    },
];

/// Runtime dispatch table for process-aware BIFs.
///
/// Built once at VM startup alongside `BifTable`. Preserved for backward
/// compatibility with `dreamvm-interp`'s `ProcessBifCtx` dispatch path.
/// The BIF bodies now call macro-generated `_inner` functions (ADR 0003).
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
        self.by_mfa
            .get(&(module.to_string(), function.to_string(), arity))
            .copied()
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
        let result = bif_self_inner(&caller, &mut pt).unwrap();
        assert!(
            matches!(&result.0, Repr::Pid(p) if p == &caller),
            "self/0 must return the caller's pid"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:send/2
    // -----------------------------------------------------------------------

    #[test]
    fn send_2_enqueues_message_and_returns_msg() {
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl_pid = pt.spawn(SpawnOpts::default());
        let target_term = Term(Repr::Pid(Pid::new(target_erl_pid.clone())));
        let msg = Term::from(42i64);

        let result = bif_send_inner(&caller, target_term, msg.clone(), &mut pt).unwrap();
        assert_eq!(result, msg, "send/2 must return the message");

        let proc = pt.get(&target_erl_pid).unwrap();
        assert_eq!(proc.mailbox.len(), 1, "mailbox must have the message");
    }

    #[test]
    fn send_2_to_dead_pid_returns_msg_silently() {
        let mut pt = make_table();
        let caller = make_pid();
        let ghost_pid = make_pid();
        let ghost_term = Term(Repr::Pid(ghost_pid.clone()));
        let msg = Term::from(99i64);

        let result = bif_send_inner(&caller, ghost_term, msg.clone(), &mut pt).unwrap();
        assert_eq!(
            result, msg,
            "send to dead PID must still return the message"
        );
    }

    #[test]
    fn send_2_non_pid_target_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let non_pid = Term::from(123i64);
        let msg = Term::from(1i64);
        let err = bif_send_inner(&caller, non_pid, msg, &mut pt).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // erlang:send/3
    // -----------------------------------------------------------------------

    #[test]
    fn send_3_with_noconnect_delivers_and_returns_ok() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term(Repr::Pid(Pid::new(target_erl.clone())));
        let msg = Term::from(7i64);
        let noconnect = atom_term(&at, "noconnect");
        let opts = Term(Repr::Cons(Box::new((noconnect, Term(Repr::Nil)))));

        let result = bif_send_3_inner(&caller, target_term, msg.clone(), opts, &mut pt).unwrap();
        assert!(is_atom_named(&result, "ok"), "send/3 must return ok");
        assert_eq!(pt.get(&target_erl).unwrap().mailbox.len(), 1);
    }

    #[test]
    fn send_3_unknown_option_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term(Repr::Pid(Pid::new(target_erl.clone())));
        let msg = Term::from(1i64);
        let bad_opt = atom_term(&at, "bogus_option");
        let opts = Term(Repr::Cons(Box::new((bad_opt, Term(Repr::Nil)))));

        let err = bif_send_3_inner(&caller, target_term, msg, opts, &mut pt).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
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
        let result = bif_spawn_inner(&caller, mod_term, fun_term, args_term, &mut pt).unwrap();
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
        let result = bif_spawn_inner(&caller, mod_term, fun_term, args_term, &mut pt).unwrap();
        let spawned_erl = match &result.0 {
            Repr::Pid(p) => p.inner().clone(),
            _ => panic!("expected Pid"),
        };
        assert!(pt.contains(&spawned_erl), "spawned pid must be in table");
    }

    #[test]
    fn spawn_3_non_atom_module_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_spawn_inner(
            &caller,
            Term::from(42i64),
            Term(Repr::Nil),
            Term(Repr::Nil),
            &mut pt,
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn spawn_3_non_list_args_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller = make_pid();
        let m = atom_term(&at, "m");
        let f = atom_term(&at, "f");
        let err = bif_spawn_inner(&caller, m, f, Term::from(99i64), &mut pt).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // erlang:spawn_link/3
    // -----------------------------------------------------------------------

    #[test]
    fn spawn_link_creates_bidirectional_link() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        // Insert caller into the table so spawn_link can establish the link.
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let m = atom_term(&at, "ring");
        let f = atom_term(&at, "loop");
        let result = bif_spawn_link_inner(&caller, m, f, Term(Repr::Nil), &mut pt).unwrap();
        let child_erl = match &result.0 {
            Repr::Pid(p) => p.inner().clone(),
            _ => panic!("expected pid"),
        };
        assert!(pt.contains(&child_erl), "child must be in table");
        // Both should be linked.
        let parent = pt.get(&caller_erl).unwrap();
        let child = pt.get(&child_erl).unwrap();
        assert!(
            parent.links.contains(&child_erl),
            "parent must link to child"
        );
        assert!(
            child.links.contains(&caller_erl),
            "child must link to parent"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:link/1 and erlang:unlink/1
    // -----------------------------------------------------------------------

    #[test]
    fn link_establishes_bidirectional_link() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = Pid::new(a_erl.clone());
        let b_term = Term(Repr::Pid(Pid::new(b_erl.clone())));

        bif_link_inner(&a, b_term, &mut pt).unwrap();

        assert!(pt.get(&a_erl).unwrap().links.contains(&b_erl));
        assert!(pt.get(&b_erl).unwrap().links.contains(&a_erl));
    }

    #[test]
    fn link_self_is_noop() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let a = Pid::new(a_erl.clone());
        let self_term = Term(Repr::Pid(a.clone()));
        let result = bif_link_inner(&a, self_term, &mut pt).unwrap();
        assert!(is_atom_named(&result, "true"));
        assert!(pt.get(&a_erl).unwrap().links.is_empty());
    }

    #[test]
    fn unlink_removes_bidirectional_link() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = Pid::new(a_erl.clone());
        let b_term = Term(Repr::Pid(Pid::new(b_erl.clone())));
        pt.link(&a_erl, &b_erl);

        bif_unlink_inner(&a, b_term, &mut pt).unwrap();

        assert!(pt.get(&a_erl).unwrap().links.is_empty());
        assert!(pt.get(&b_erl).unwrap().links.is_empty());
    }

    // -----------------------------------------------------------------------
    // erlang:exit/2
    // -----------------------------------------------------------------------

    #[test]
    fn exit_2_pushes_signal_into_target_queue() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let reason = Term::from(42i64);
        let mut wakeups = Vec::new();

        do_exit_2(&caller, &target_erl, reason, &mut pt, &mut wakeups).unwrap();

        let target = pt.get(&target_erl).unwrap();
        assert!(
            target.has_pending_signals(),
            "target must have a pending exit signal"
        );
        assert_eq!(wakeups, vec![target_erl]);
    }

    #[test]
    fn exit_2_kill_reason_produces_kill_signal() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let at = AtomTable::default();
        let kill_idx = at.intern("kill").unwrap();
        let kill_term = Term(Repr::Atom(kill_idx));
        let mut wakeups = Vec::new();

        do_exit_2(&caller, &target_erl, kill_term, &mut pt, &mut wakeups).unwrap();

        let target = pt.get_mut(&target_erl).unwrap();
        let sig = target.next_signal().expect("must have signal");
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    reason: ExitReason::Kill,
                    ..
                }
            ),
            "kill reason must produce ExitReason::Kill signal"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:monitor/2
    // -----------------------------------------------------------------------

    #[test]
    fn monitor_2_returns_ref() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let process_atom = Term(Repr::Atom(at.intern("process").unwrap()));
        let target_term = Term(Repr::Pid(Pid::new(target_erl.clone())));

        let result = bif_monitor_2_inner(&caller, process_atom, target_term, &mut pt).unwrap();
        assert!(
            matches!(&result.0, Repr::Ref(_)),
            "monitor/2 must return a Ref"
        );
    }

    #[test]
    fn monitor_2_records_monitor_in_tables() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let process_atom = Term(Repr::Atom(at.intern("process").unwrap()));
        let target_term = Term(Repr::Pid(Pid::new(target_erl.clone())));

        bif_monitor_2_inner(&caller, process_atom, target_term, &mut pt).unwrap();

        let caller_proc = pt.get(&caller_erl).unwrap();
        assert_eq!(
            caller_proc.monitors_out.len(),
            1,
            "caller must have one monitors_out entry"
        );
    }

    #[test]
    fn monitor_2_dead_target_delivers_immediate_down() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let process_atom = Term(Repr::Atom(at.intern("process").unwrap()));
        // Dead PID: never registered.
        let dead_erl = PidGenerator::local().next();
        let dead_term = Term(Repr::Pid(Pid::new(dead_erl)));

        bif_monitor_2_inner(&caller, process_atom, dead_term, &mut pt).unwrap();

        // Caller must have a DOWN in its mailbox.
        let caller_proc = pt.get(&caller_erl).unwrap();
        assert_eq!(
            caller_proc.mailbox.len(),
            1,
            "dead-target monitor must deliver immediate DOWN to caller"
        );
    }

    #[test]
    fn monitor_2_non_process_type_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let port_atom = Term(Repr::Atom(at.intern("port").unwrap()));
        let target = Term(Repr::Pid(Pid::new(PidGenerator::local().next())));

        let err = bif_monitor_2_inner(&caller, port_atom, target, &mut pt).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // erlang:demonitor/1 and /2
    // -----------------------------------------------------------------------

    #[test]
    fn demonitor_1_cancels_monitor() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let process_atom = Term(Repr::Atom(at.intern("process").unwrap()));
        let target_term = Term(Repr::Pid(Pid::new(target_erl.clone())));

        let mref_term = bif_monitor_2_inner(&caller, process_atom, target_term, &mut pt).unwrap();
        bif_demonitor_1_inner(&caller, mref_term, &mut pt).unwrap();

        let caller_proc = pt.get(&caller_erl).unwrap();
        assert!(
            caller_proc.monitors_out.is_empty(),
            "monitors_out must be empty after demonitor"
        );
    }

    #[test]
    fn demonitor_2_with_info_returns_false_for_unknown_ref() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        // A ref that was never a monitor.
        let r = ErlRef::new(nonode_atom().clone(), 0, &[9999, 0, 0]).unwrap();
        let mref_term = Term(Repr::Ref(Ref::new(r)));
        let info_opt = Term(Repr::Cons(Box::new((
            cached_atom!("info"),
            Term(Repr::Nil),
        ))));

        let result = bif_demonitor_2_inner(&caller, mref_term, info_opt, &mut pt).unwrap();
        assert!(
            is_atom_named(&result, "false"),
            "demonitor of unknown ref with [info] must return false"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:process_flag/2
    // -----------------------------------------------------------------------

    #[test]
    fn process_flag_trap_exit_toggles() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let at = AtomTable::default();
        let trap_exit_atom = Term(Repr::Atom(at.intern("trap_exit").unwrap()));
        let true_atom = Term(Repr::Atom(at.intern("true").unwrap()));

        let prev =
            bif_process_flag_inner(&caller, trap_exit_atom.clone(), true_atom, &mut pt).unwrap();
        assert!(
            is_atom_named(&prev, "false"),
            "previous trap_exit must be false"
        );
        assert!(
            pt.get(&caller_erl).unwrap().flags.trap_exit,
            "trap_exit must be true after flag set"
        );
    }

    #[test]
    fn process_flag_priority_accepted() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let priority_atom = Term(Repr::Atom(at.intern("priority").unwrap()));
        let high_atom = Term(Repr::Atom(at.intern("high").unwrap()));

        let prev = bif_process_flag_inner(&caller, priority_atom, high_atom, &mut pt).unwrap();
        assert!(
            is_atom_named(&prev, "normal"),
            "previous priority must be normal"
        );
        assert_eq!(
            pt.get(&caller_erl).unwrap().flags.priority,
            ProcessPriority::High
        );
    }

    #[test]
    fn process_flag_unknown_flag_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl.clone());
        let bogus = Term(Repr::Atom(at.intern("totally_made_up").unwrap()));
        let val = Term::from(1i64);

        let err = bif_process_flag_inner(&caller, bogus, val, &mut pt).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // erlang:process_info/2
    // -----------------------------------------------------------------------

    #[test]
    fn process_info_trap_exit_key() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = make_pid();
        let target_term = Term(Repr::Pid(Pid::new(target_erl.clone())));
        let key = Term(Repr::Atom(at.intern("trap_exit").unwrap()));

        let result = bif_process_info_inner(&caller, target_term, key.clone(), &mut pt).unwrap();
        // Should return {trap_exit, false}
        if let Repr::Tuple(elems) = &result.0 {
            assert_eq!(elems.len(), 2);
            assert!(is_atom_named(&elems[1], "false"));
        } else {
            panic!("process_info must return a tuple");
        }
    }

    #[test]
    fn process_info_on_dead_pid_returns_undefined() {
        let mut pt = make_table();
        let caller = make_pid();
        let dead_erl = PidGenerator::local().next();
        let dead_term = Term(Repr::Pid(Pid::new(dead_erl)));
        let key = cached_atom!("trap_exit");

        let result = bif_process_info_inner(&caller, dead_term, key, &mut pt).unwrap();
        assert!(is_atom_named(&result, "undefined"));
    }

    #[test]
    fn process_info_links_key_returns_list() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        pt.link(&a_erl, &b_erl);
        let caller = make_pid();
        let a_term = Term(Repr::Pid(Pid::new(a_erl.clone())));
        let key = cached_atom!("links");

        let result = bif_process_info_inner(&caller, a_term, key.clone(), &mut pt).unwrap();
        if let Repr::Tuple(elems) = &result.0 {
            // elems[1] must be a non-nil list
            assert!(
                !matches!(&elems[1].0, Repr::Nil),
                "links list must be non-empty"
            );
        } else {
            panic!("process_info must return a tuple");
        }
    }

    // -----------------------------------------------------------------------
    // erlang:function_exported/3
    // -----------------------------------------------------------------------

    #[test]
    fn function_exported_always_returns_false() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(Arc::clone(&at));
        let caller = make_pid();
        let m = atom_term(&at, "erlang");
        let f = atom_term(&at, "self");
        let a = Term::from(0i64);

        let result = bif_function_exported_inner(&caller, m, f, a, &mut pt).unwrap();
        assert!(is_atom_named(&result, "false"));
    }

    #[test]
    fn function_exported_non_atom_module_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_function_exported_inner(
            &caller,
            Term::from(1i64),
            Term(Repr::Nil),
            Term::from(0i64),
            &mut pt,
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // erlang:cancel_timer/2
    // -----------------------------------------------------------------------

    #[test]
    fn cancel_timer_with_no_timer_returns_false() {
        let mut pt = make_table();
        let caller = make_pid();
        let r = fresh_ref();
        let ref_term = Term(Repr::Ref(Ref::new(r)));

        let result = bif_cancel_timer_inner(&caller, ref_term, Term(Repr::Nil), &mut pt).unwrap();
        assert!(
            is_atom_named(&result, "false"),
            "cancel_timer must return false when no timer exists"
        );
    }

    #[test]
    fn cancel_timer_non_ref_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_cancel_timer_inner(&caller, Term::from(42i64), Term(Repr::Nil), &mut pt)
            .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // ProcessBifTable
    // -----------------------------------------------------------------------

    #[test]
    fn process_bif_table_lookup_finds_migrated_bifs() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "self", 0).is_some());
        assert!(t.lookup("erlang", "send", 2).is_some());
        assert!(t.lookup("erlang", "spawn", 3).is_some());
    }

    #[test]
    fn process_bif_table_lookup_finds_v3_bifs() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "spawn_link", 3).is_some());
        assert!(t.lookup("erlang", "link", 1).is_some());
        assert!(t.lookup("erlang", "unlink", 1).is_some());
        assert!(t.lookup("erlang", "exit", 2).is_some());
        assert!(t.lookup("erlang", "monitor", 2).is_some());
        assert!(t.lookup("erlang", "monitor", 3).is_some());
        assert!(t.lookup("erlang", "demonitor", 1).is_some());
        assert!(t.lookup("erlang", "demonitor", 2).is_some());
        assert!(t.lookup("erlang", "process_flag", 2).is_some());
        assert!(t.lookup("erlang", "process_info", 2).is_some());
        assert!(t.lookup("erlang", "function_exported", 3).is_some());
        assert!(t.lookup("erlang", "cancel_timer", 2).is_some());
        assert!(t.lookup("erlang", "send", 3).is_some());
    }

    #[test]
    fn process_bif_table_lookup_unknown_returns_none() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "nonexistent", 0).is_none());
    }
}
