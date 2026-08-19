//! Module-level helper functions for the scheduler run loop.
//!
//! These helpers support slot execution without owning scheduler state.

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::DreamModule;
use dreamvm_process::{
    DistMonitorTarget, ExitReason, MonitorNodesOpts, MonitorObject, ProcessTable,
};
use dreamvm_resources::{DistMonitorObject, DistMonitorRecipient};
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term};

// ---------------------------------------------------------------------------
// SchedAtomLowerer: AtomTable -> dreamvm_ir::AtomLowerer adapter (D1b)
// ---------------------------------------------------------------------------

/// Adapter that lets the scheduler lower a freshly-loaded `ModuleRepr` to a
/// `DreamModule` using its own atom table when an on-demand code load resolves
/// a `.beam` off the code path. The IR-lowering trait lives in `dreamvm-ir`;
/// each crate that lowers code supplies the adapter for its own atom-table
/// owner.
pub(crate) struct SchedAtomLowerer<'a>(pub(crate) &'a AtomTable);

impl dreamvm_ir::AtomLowerer for SchedAtomLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("atom table cap exceeded in on-demand IR lowering")
    }

    // On-demand code load is the loader / user-bytecode path: a malformed
    // `.beam` whose atoms overflow the table cap (or whose names exceed OTP's
    // 255-codepoint limit) must degrade to a typed error rather than crash
    // the scheduler thread (see `docs/stewardship/resilience.md`).
    fn try_lower_atom(&self, atom: &erly_symbols::Atom) -> Result<AtomIndex, dreamvm_ir::IrError> {
        self.0
            .intern(atom.as_str())
            .map_err(|e| dreamvm_ir::IrError::AtomLowering {
                atom: atom.as_str().to_string(),
                reason: e.to_string(),
            })
    }
}

// ---------------------------------------------------------------------------
// Chain B: emit exit trace event before ProcessTable::exit_process
// ---------------------------------------------------------------------------

/// Read trace state from `pid` and emit `{trace, Pid, exit, Reason}` if
/// `TRACE_PROCS` is set.  Must be called BEFORE `exit_process` removes the
/// process from the table.
///
/// OTP: `trace_proc(p, ..., am_exit, reason)` in `erl_process.c:14216`.
pub(super) fn maybe_emit_exit_trace(kernel: &mut crate::process_kernel::ProcessKernel, pid: &DreamPid, reason: Term) {
    use dreamvm_bif_erlang::trace::{emit_exit_event, process_trace_pair};
    use dreamvm_trace::flags::TRACE_PROCS;

    kernel.with_resident_ops(|residents| {
        let (tf, tracer) = process_trace_pair(residents, pid);
        if tf & TRACE_PROCS == 0 {
            return;
        }
        let Some(tracer_pid) = tracer else { return };
        emit_exit_event(&mut *residents, pid, &tracer_pid, reason);
    });
}

// ---------------------------------------------------------------------------
// Scheduler `running` / `exiting` trace hook (observability O2)
// ---------------------------------------------------------------------------

/// Compute the scheduler-trace decision for `pid` at a slot boundary.
///
/// Returns `Some((tracer, is_exiting, mfa))` when the process has the
/// `running` (`TRACE_SCHED`) or `exiting` (`TRACE_SCHED_EXIT`) flag set and a
/// tracer resolved, where:
///   - `tracer` is the PCB tracer pid,
///   - `is_exiting` is `true` when only the `exiting` flag governs (selecting
///     the `in_exiting` / `out_exiting` event atoms over `in` / `out`),
///   - `mfa` is the `{M, F, Arity}` tuple of the function at `ip` in `module`,
///     or the small integer `0` when no function covers `ip` (OTP's
///     `make_small(0)` fallback, `erl_trace.c:754`).
///
/// Returns `None` when neither flag is set or no tracer is resolved -- the
/// common no-trace fast path. The caller (the run loop's schedule-in /
/// schedule-out edges) picks the `in*` vs `out*` atom.
///
/// `running` takes precedence: when both flags are set the non-exiting atoms
/// are used (OTP fires `in`/`out` for the running scheduler and the `*_exiting`
/// variants only on the dedicated exit-scheduling path; DREAM does not run a
/// separate exit slot, so `running` is the governing flag whenever set).
///
/// OTP: `trace_sched` / `trace_sched_session` in `erl_trace.c:703`.
pub(super) fn sched_trace_hook(
    kernel: &mut crate::process_kernel::ProcessKernel,
    pid: &DreamPid,
    module: &DreamModule,
    ip: usize,
) -> Option<(DreamPid, bool, Term)> {
    use dreamvm_bif_erlang::trace::process_trace_pair;
    use dreamvm_trace::flags::{TRACE_SCHED, TRACE_SCHED_EXIT};

    let (tf, tracer) = kernel.with_resident_ops(|residents| process_trace_pair(residents, pid));
    let running = tf & TRACE_SCHED != 0;
    let exiting = tf & TRACE_SCHED_EXIT != 0;
    if !running && !exiting {
        return None;
    }
    let tracer = tracer?;
    // The MFA the process is currently at, or `0` when unknown.
    let mfa = match module.function_at_ip(ip) {
        Some(fi) => Term::tuple(vec![
            Term::atom(module.name.atom().clone()),
            Term::atom(fi.name.atom().clone()),
            Term::int(fi.arity as i64),
        ]),
        None => Term::int(0),
    };
    // `running` wins over `exiting` when both are set.
    Some((tracer, exiting && !running, mfa))
}

// ---------------------------------------------------------------------------
// max_heap_size enforcement helpers
// ---------------------------------------------------------------------------

/// Kill a process for exceeding its `max_heap_size` limit.
///
/// Transitions the process to `ProcessStatus::Exiting(is_normal=false)` and
/// returns `true` to signal that the kill fired. The caller must follow up by
/// calling `ProcessTable::exit_process` with `ExitReason::Abnormal(killed_atom)`
/// so that monitor DOWN messages and linked-process EXIT signals carry the
/// correct `killed` reason.
///
/// OTP: `erl_gc.c::reached_max_heap_size` line 3771 -- when `MAX_HEAP_SIZE_KILL`
/// is set, returns non-zero so the GC caller invokes
/// `erts_set_self_exiting(c_p, am_killed)` (erl_gc.c:1177). The reason term is
/// the atom `killed`, NOT `{max_heap_size, N}` and NOT the `kill` signal.
/// Unlike `exit(Pid, kill)`, a max_heap_size kill IS trappable by observers
/// (the reason atom `killed` is delivered, not the bypass-trap_exit sentinel).
/// OTP gc_SUITE.erl:230 asserts: `{'DOWN', Ref, process, Pid, killed}`.
pub(super) fn max_heap_size_do_kill(
    proc: &mut dreamvm_process::Process,
    _limit: usize,
    _atom_table: &AtomTable,
) -> bool {
    // Transition immediately to Exiting. The caller (run_one) is responsible
    // for driving the exit cascade via ProcessTable::exit_process once the
    // `proc` borrow is released.
    proc.transition_to_exiting(dreamvm_process::ExitStatusReason { is_normal: false });
    // Cancel any blocking-I/O trap so the driver task is not left dangling.
    proc.pending_trap = None;

    true
}

// Distribution-event helpers.

/// Convert a DREAM `Term` carrying an exit reason to `ExitReason`.
///
/// Mirrors `dreamvm_distribution::router::etf_term_to_exit_reason` but
/// operates on an already-decoded DREAM `Term`. Keeping a raw `Term` in
/// `DistEvent` avoids pulling `dreamvm-process` into the resources layer.
/// Used by `Scheduler::apply_dist_events` when processing `DistEvent::Exit`.
///
/// Delegates to [`ExitReason::from_exit_term`] so the kill/normal-sentinel
/// mapping lives once, on the type that owns the sentinels (the cross-scheduler
/// `Exit` reroute derives the same conversion sender-side through it).
pub(super) fn term_to_exit_reason_sched(reason: Term) -> ExitReason {
    ExitReason::from_exit_term(reason)
}

// ---------------------------------------------------------------------------
// system_monitor message helpers (sm-1: large_heap, sm-2: long_gc,
//                                  sm-3: long_schedule)
// ---------------------------------------------------------------------------

/// Return the `undefined` atom term via the atom table.
#[inline]
pub(super) fn atom_undefined_from_table(atom_table: &AtomTable) -> Term {
    Term::atom_indexed(atom_table.intern("undefined").expect("atom table cap"))
}

/// Build a `{M, F, A}` tuple from the function at `ip` in `module`, or
/// return `undefined` when the lookup fails.
///
/// OTP: `in_fp` / `out_fp` in `monitor_long_schedule_proc_session`
/// (`erl_trace.c:1499-1507`).
pub(super) fn mfa_term_at_ip(module: &DreamModule, ip: usize, atom_table: &AtomTable) -> Term {
    let Some(func_ir) = module.function_at_ip(ip) else {
        return Term::atom_indexed(atom_table.intern("undefined").expect("atom table cap"));
    };
    let arity_term = Term::int(func_ir.arity as i64);
    Term::tuple(vec![
        Term::atom_indexed(module.name.clone()),
        Term::atom_indexed(func_ir.name.clone()),
        arity_term,
    ])
}

/// Build a `{timeout, T}` 2-tuple.
pub(super) fn timeout_pair(ms: u64, atom_table: &AtomTable) -> Term {
    let tmo_atom = atom_table.intern("timeout").expect("atom table cap");
    Term::tuple(vec![Term::atom_indexed(tmo_atom), Term::int(ms as i64)])
}

/// Build a `{Key, Value}` 2-tuple with an atom key from the atom table.
pub(super) fn kv_pair(key: &str, value: Term, atom_table: &AtomTable) -> Term {
    let key_atom = atom_table.intern(key).expect("atom table cap");
    Term::tuple(vec![Term::atom_indexed(key_atom), value])
}

/// Build a proplist term from a slice of `(key, value)` pairs.
pub(super) fn make_proplist(pairs: &[(&str, Term)], atom_table: &AtomTable) -> Term {
    let mut list = Term::nil();
    for (key, val) in pairs.iter().rev() {
        let pair = kv_pair(key, val.clone(), atom_table);
        list = Term::cons(pair, list);
    }
    list
}

/// Emit `{monitor, Pid, large_heap, Props}` and/or `{monitor, Pid, long_gc, Props}`
/// to the system monitor process.
///
/// Called from the GC trigger site in `run_one` after `gc_minor` returns.
///
/// OTP: `monitor_large_heap_session` + `monitor_long_gc_session` in
/// `erts/emulator/beam/erl_trace.c:1676-1673`.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_gc_monitor_messages(
    kernel: &mut crate::ProcessKernel,
    subject_pid: &DreamPid,
    atom_table: &AtomTable,
    snap: &dreamvm_trace::message::SystemMonitorSnapshot,
    young_words: usize,
    old_words: usize,
    gc_elapsed: std::time::Duration,
) {
    let gc_elapsed_ms = gc_elapsed.as_millis() as u64;
    let mon_pid = match &snap.pid {
        Some(p) => p,
        None => return,
    };

    let Some(subject_pid) = kernel.resident_pid(subject_pid) else {
        return;
    };
    let pid_term = Term::pid(subject_pid);

    // Heap stat pairs shared by large_heap and long_gc messages.
    //
    // OTP field order: old_heap_block_size, heap_block_size, mbuf_size,
    // stack_size, old_heap_size, heap_size  (`erl_trace.c:1611-1618`).
    //
    // DREAM approximations:
    //   - `heap_block_size` / `old_heap_block_size` = allocated block size.
    //     DREAM's ProcessHeap does not track the allocated block size
    //     separately from live size; young_words / old_words are the live
    //     sizes after the sweep (equivalent to OTP's HEAP_TOP - HEAP_START
    //     and OLD_HTOP - OLD_HEAP), so we report them for both the "block"
    //     and "used" keys.  This is a conservative under-report (the real
    //     block size includes free space) but correct for the triggering
    //     comparison OTP does: `size >= erts_system_monitor_large_heap`
    //     where `size = OLD_HEAP(p) ? HEAP_TOP(p)-HEAP_START(p) + ... : ...`.
    //     See `erl_gc.c:884-888`.
    //   - `mbuf_size` = 0 (DREAM does not use off-heap message buffers; this
    //     field is exact, not an approximation).
    //   - `stack_size` = 0. OTP reports the Y-stack word count
    //     (`STACK_START(p) - p->stop`). DREAM's ProcessHeap exposes no Y-stack
    //     depth accessor here, so this is under-reported pending a
    //     `dreamvm-process`/`dreamvm-gc` accessor (cross-crate). The trigger
    //     comparison OTP does ignores stack_size, so the monitor still fires
    //     correctly; only the reported payload field is approximate.
    // Documented as a BEAM-compat deviation in docs/crates/dreamvm-sched.md.
    let heap_stat_pairs: &[(&str, Term)] = &[
        ("old_heap_block_size", Term::int(old_words as i64)),
        ("heap_block_size", Term::int(young_words as i64)),
        ("mbuf_size", Term::int(0)),
        ("stack_size", Term::int(0)),
        ("old_heap_size", Term::int(old_words as i64)),
        ("heap_size", Term::int(young_words as i64)),
    ];

    // large_heap check.
    //
    // OTP: `erl_gc.c:884-888` -- fires when
    //   `young + old >= erts_system_monitor_large_heap`.
    if snap.large_heap > 0 {
        let total = young_words + old_words;
        if total >= snap.large_heap {
            let props = make_proplist(heap_stat_pairs, atom_table);
            let lh_atom = atom_table.intern("large_heap").expect("atom table cap");
            let mon_atom = atom_table.intern("monitor").expect("atom table cap");
            let msg = Term::tuple(vec![
                Term::atom_indexed(mon_atom),
                pid_term.clone(),
                Term::atom_indexed(lh_atom),
                props,
            ]);
            deliver_monitor_msg(kernel, mon_pid, msg);
        }
    }

    // long_gc check.
    //
    // OTP: `erl_gc.c:873-882` -- fires when `gc_time > erts_system_monitor_long_gc`.
    // Sub-ms precision: compare Duration to avoid the threshold=0 edge case where
    // any measurable GC should fire but gc_elapsed_ms rounds to 0.
    let long_gc_fires = snap.long_gc_ms == 0 && !gc_elapsed.is_zero()
        || snap.long_gc_ms > 0 && gc_elapsed > std::time::Duration::from_millis(snap.long_gc_ms);
    if long_gc_fires {
        // long_gc prepends {timeout, T} to the heap stat pairs.
        let tmo_pair = timeout_pair(gc_elapsed_ms, atom_table);
        // Build list with timeout first, then heap stat pairs.
        let mut props = make_proplist(heap_stat_pairs, atom_table);
        props = Term::cons(tmo_pair, props);

        let lg_atom = atom_table.intern("long_gc").expect("atom table cap");
        let mon_atom = atom_table.intern("monitor").expect("atom table cap");
        let msg = Term::tuple(vec![
            Term::atom_indexed(mon_atom),
            pid_term,
            Term::atom_indexed(lg_atom),
            props,
        ]);
        deliver_monitor_msg(kernel, mon_pid, msg);
    }
}

/// Build `{monitor, Pid, long_schedule, [{timeout, T}, {in, InMfa}, {out, OutMfa}]}`.
///
/// OTP: `monitor_long_schedule_proc_session` in `erl_trace.c:1509-1521`.
pub(super) fn build_long_schedule_msg(
    pid_term: &Term,
    elapsed_ms: u64,
    in_mfa: &Term,
    out_mfa: &Term,
    atom_table: &AtomTable,
) -> Term {
    let tmo_atom = atom_table.intern("timeout").expect("atom table cap");
    let in_atom = atom_table.intern("in").expect("atom table cap");
    let out_atom = atom_table.intern("out").expect("atom table cap");

    let tmo_pair = Term::tuple(vec![
        Term::atom_indexed(tmo_atom),
        Term::int(elapsed_ms as i64),
    ]);
    let in_pair = Term::tuple(vec![Term::atom_indexed(in_atom), in_mfa.clone()]);
    let out_pair = Term::tuple(vec![Term::atom_indexed(out_atom), out_mfa.clone()]);

    // Build list: [{timeout,T},{in,InMfa},{out,OutMfa}]
    let nil = Term::nil();
    let l3 = Term::cons(out_pair, nil);
    let l2 = Term::cons(in_pair, l3);
    let l1 = Term::cons(tmo_pair, l2);

    let ls_atom = atom_table.intern("long_schedule").expect("atom table cap");
    let mon_atom = atom_table.intern("monitor").expect("atom table cap");
    Term::tuple(vec![
        Term::atom_indexed(mon_atom),
        pid_term.clone(),
        Term::atom_indexed(ls_atom),
        l1,
    ])
}

/// Edge-triggered `long_message_queue` watermark check for a single process.
///
/// Reads `proc`'s mailbox length and its armed HIGH/LOW edge flags and, when a
/// watermark is crossed, builds `{monitor, Pid, long_message_queue, Bool}` and
/// toggles the armed flags so each edge fires exactly once per crossing:
///
///   - armed-HIGH and `mq_len >= on`  -> emit `true`,  flip to armed-LOW.
///   - armed-LOW  and `mq_len <= off` -> emit `false`, flip to armed-HIGH.
///
/// When `long_message_queue` is configured (`on > 0`) but the process is armed
/// neither HIGH nor LOW (freshly observed since the option was set), it is armed
/// HIGH so the next up-crossing fires. This mirrors OTP, which arms
/// `FS_MON_MSGQ_LEN_HIGH` when the global limit is live
/// (`erl_process.c:10195-10203`) and then toggles HIGH<->LOW in
/// `monitor_long_msgq_on` / `monitor_long_msgq_off` (`erl_trace.c:1865-1925`).
///
/// Returns `Some((mon_pid, msg))` when a message should be delivered (the caller
/// delivers + wakes the monitor), or `None` when no edge was crossed.
///
/// OTP: the `mq_len >= on` / `mq_len <= off` comparisons are
/// `erts_chk_sys_mon_long_msgq_on` / `_off` (`erl_proc_sig_queue.h:1979-1993`);
/// the message is `monitor_generic(p, am_long_message_queue, am_true|am_false)`
/// -> `TUPLE4(am_monitor, p->common.id, am_long_message_queue, spec)`
/// (`erl_trace.c:1747-1761`, `:1889`, `:1914`).
pub(super) fn check_long_msgq(
    proc: &mut dreamvm_process::Process,
    pid: &DreamPid,
    on: usize,
    off: usize,
    atom_table: &AtomTable,
) -> Option<(DreamPid, Term)> {
    if on == 0 {
        // long_message_queue disabled: clear any armed state and bail.
        proc.flags.msgq_mon_high = false;
        proc.flags.msgq_mon_low = false;
        return None;
    }

    // Arm HIGH on first observation after the option went live.
    if !proc.flags.msgq_mon_high && !proc.flags.msgq_mon_low {
        proc.flags.msgq_mon_high = true;
    }

    let mq_len = proc.inbox.message_len();
    let bool_atom_name = if proc.flags.msgq_mon_high && mq_len >= on {
        proc.flags.msgq_mon_high = false;
        proc.flags.msgq_mon_low = true;
        "true"
    } else if proc.flags.msgq_mon_low && mq_len <= off {
        proc.flags.msgq_mon_low = false;
        proc.flags.msgq_mon_high = true;
        "false"
    } else {
        return None;
    };

    let pid_term = Term::pid(proc.pid.clone());
    let lmq_atom = atom_table
        .intern("long_message_queue")
        .expect("atom table cap");
    let mon_atom = atom_table.intern("monitor").expect("atom table cap");
    let bool_atom = atom_table.intern(bool_atom_name).expect("atom table cap");
    let msg = Term::tuple(vec![
        Term::atom_indexed(mon_atom),
        pid_term,
        Term::atom_indexed(lmq_atom),
        Term::atom_indexed(bool_atom),
    ]);
    Some((pid.clone(), msg))
}

/// Build `{monitor, SusPid, busy_port|busy_dist_port, Port}` for the busy-port
/// back-pressure signals.
///
/// The `busy_port` arm is live: `run_one` drains
/// `PortTable::take_busy_suspends()` each slot and, when `system_monitor` has
/// the `busy_port` flag, calls this helper to build the message for every
/// sender that suspended on a busy port and delivers it to the monitor process
/// -- matching OTP's `erts_suspend` -> `monitor_busy_port` trigger
/// (`erl_process.c:9396`). The `busy_dist_port` arm (`dist = true`) is not yet
/// wired: DREAM has no distribution-port output-queue back-pressure,
/// so nothing fires it. The option (`busy_port` / `busy_dist_port`) is parsed
/// and round-tripped by `system_monitor/2` so a `.beam` that sets it does not
/// badarg; the snapshot flags (`busy_port` / `busy_dist_port`) gate this helper.
///
/// `dist` selects the tag: `false` -> `busy_port`, `true` -> `busy_dist_port`.
///
/// OTP: `monitor_busy_port` / `monitor_busy_dist_port`
/// (`erl_trace.c:1928-1953`) -> `monitor_generic(p, am_busy_port|
/// am_busy_dist_port, spec)` -> `TUPLE4(am_monitor, p->common.id, tag, Port)`.
///
/// # Panics
///
/// Panics if interning `tag` (`"busy_port"`/`"busy_dist_port"`) or
/// `"monitor"` fails. Both are short fixed ASCII literals well under the
/// 255-character cap, so the only reachable cause is `atom_table` already
/// sitting at its configured cap; `"monitor"` in particular backs every
/// `system_monitor` message this module builds (see
/// `check_long_msgq`), so it is ordinarily resident long before a
/// `busy_port` suspend can fire.
pub fn build_busy_port_monitor_msg(
    sus_pid: &DreamPid,
    port: Term,
    dist: bool,
    atom_table: &AtomTable,
) -> Term {
    let tag = if dist { "busy_dist_port" } else { "busy_port" };
    let tag_atom = atom_table.intern(tag).expect("atom table cap");
    let mon_atom = atom_table.intern("monitor").expect("atom table cap");
    let pid_term = Term::pid(sus_pid.clone());
    Term::tuple(vec![
        Term::atom_indexed(mon_atom),
        pid_term,
        Term::atom_indexed(tag_atom),
        port,
    ])
}

/// Build `{'DOWN', Ref, port, Object, Reason}` for a `port` monitor whose
/// monitored port terminated.
///
/// `Object` is the port handle for a by-handle monitor, or `{Name, node()}`
/// for a by-name one (mirroring a by-name process monitor).
///
/// `Reason` is recorded by the port-death path that queued the DOWN, not
/// synthesized here. It is `normal` for the two deaths that are clean by
/// construction -- an explicit `port_close/1` and a natural child EOF -- and the
/// owner's own exit reason when the port dies with its owner (`boom` for
/// `exit(boom)`, `killed` for `exit(Pid, kill)`). A child's nonzero exit status
/// is NOT the monitor reason: it rides a separate `{Port, {exit_status, N}}`
/// message to the owner (verified against OTP 29.0.5).
pub(super) fn build_port_monitor_down_msg(
    down: dreamvm_port::PortMonitorDown,
    local_node: &erly_symbols::Atom,
    atom_table: &AtomTable,
) -> Term {
    let object = match down.object {
        dreamvm_port::PortDownObject::Handle(port) => Term::port(port),
        dreamvm_port::PortDownObject::Name(name) => Term::tuple(vec![
            Term::atom_indexed(name),
            Term::atom(local_node.clone()),
        ]),
    };
    Term::tuple(vec![
        Term::atom_indexed(atom_table.intern("DOWN").expect("atom table cap")),
        Term::reference(down.mref),
        Term::atom_indexed(atom_table.intern("port").expect("atom table cap")),
        object,
        down.reason.into_term(),
    ])
}

/// Queue a system monitor message to `mon_pid`'s mailbox.
///
/// Uses `table.send` (not `deliver_external`): the message is appended
/// to the mailbox but the process status is NOT changed here.  The
/// caller is responsible for enqueuing a wakeup so the monitor process
/// runs at its next slot.  Both current callers follow this pattern
/// immediately after calling this function.
///
/// **Caller contract**: every call site must follow this with a wakeup
/// enqueue (e.g., push to `pending_wakeups`) or use
/// `table.deliver_external` instead.  A future caller that omits the
/// wake step will silently leave the monitor process blocked even
/// though it has mail -- the `send`-without-status-flip pattern does
/// not self-document its precondition.
pub(super) fn deliver_monitor_msg(
    kernel: &mut crate::ProcessKernel,
    mon_pid: &DreamPid,
    msg: Term,
) {
    if mon_pid
        .local_parts(kernel.state().identity_domain())
        .is_none()
    {
        return;
    }
    // Enqueue message only; caller must trigger the wakeup separately.
    kernel.with_resident_ops(|residents| residents.send(mon_pid, msg));
}

/// Collect the elements of a proper list `Term` into a `Vec<Term>`.
///
/// Used by `apply_dist_events` SpawnRequest arm to extract the arg list
/// from the `DistEvent::SpawnRequest::args` field.
pub(super) fn collect_list_terms(term: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                out.push(pair_h.clone());
                cur = pair_t;
            }
            _ => break,
        }
    }
    out
}

/// Deliver node-up messages to every `monitor_nodes` subscriber in `table`.
///
/// The node coordinator pushes `DistEvent::NodeUp` when a peer joins, and the
/// scheduler delivers either `{nodeup, Node}` or `{nodeup, Node, Info}` at slot
/// entry according to each subscription's options.
///
/// Subscriber shapes are honoured per OTP's emitter
/// (`dist.c::send_nodes_mon_msgs`):
///
///   * bare subscribers (`monitor_nodes(true)`) get `{nodeup, Node}`;
///   * info-style subscribers get `{nodeup, Node, Info}`, where the `Info`
///     term (a map for the map-option form, a proplist for the legacy
///     list form) carries ONLY the keys the subscriber requested:
///     `connection_id` iff it passed `connection_id => true`, and
///     `node_type` iff it passed a `node_type` option. So
///     `monitor_nodes(true, #{connection_id => true})` (the global shape)
///     gets `{nodeup, Node, #{connection_id => CId}}` -- with NO `node_type`
///     key -- while `monitor_nodes(true, #{node_type => all})` gets
///     `{nodeup, Node, #{node_type => visible}}` and `monitor_nodes(true,
///     #{})` gets the empty `{nodeup, Node, #{}}`.
///
/// The map shape matters: `global.erl:1433` matches
/// `{nodeup, Node, #{connection_id := CId}}`, so without the `connection_id`
/// key the cross-node `global` name registry never converges. The
/// `connection_id` value is the node coordinator's per-peer id; `None`
/// degrades to OTP's `undefined` atom (the emulator emits `am_undefined` when
/// `dep->connection_id == ~0`).
///
/// OTP citation: `lib/kernel/src/net_kernel.erl::monitor_nodes/2`;
/// `erts/emulator/beam/dist.c::send_nodes_mon_msgs`
/// (`ERTS_NODES_MON_OPT_INFO_MAP` / `ERTS_NODES_MON_OPT_CONN_ID` / the
/// `ERTS_NODES_MON_OPT_TYPE_*` key-inclusion conditions).
pub(super) fn apply_nodeup_to_subscribers(
    node: &erly_symbols::NodeName,
    connection_id: Option<u64>,
    is_hidden: bool,
    table: &mut ProcessTable,
    atom_table: &AtomTable,
) {
    let trace = tracing::enabled!(target: "dreamvm_node::nodeup", tracing::Level::TRACE);
    let Ok(nodeup_atom_idx) = atom_table.intern("nodeup") else {
        return;
    };
    let Ok(node_type_atom_idx) = atom_table.intern("node_type") else {
        return;
    };
    // The node's actual type atom: `hidden` for a peer that did not negotiate
    // DFLAG_PUBLISHED, else `visible`. OTP reports the real type
    // (`dist.c::send_nodes_mon_msgs`, the `type` arg), not a hardcoded value.
    let Ok(node_type_value_idx) = atom_table.intern(if is_hidden { "hidden" } else { "visible" })
    else {
        return;
    };
    let Ok(connection_id_atom_idx) = atom_table.intern("connection_id") else {
        return;
    };
    let Ok(undefined_atom_idx) = atom_table.intern("undefined") else {
        return;
    };
    let Ok(node_atom_idx) = atom_table.intern(node.as_str()) else {
        return;
    };

    // The `connection_id` map value: a small integer when known, else
    // OTP's `undefined` atom (the emulator's `~0 -> am_undefined` rule).
    let conn_id_term = match connection_id {
        Some(id) => Term::from(id as i64),
        None => Term::atom_indexed(undefined_atom_idx.clone()),
    };

    let subscribers: Vec<(DreamPid, Vec<MonitorNodesOpts>)> = table
        .iter_pids()
        .filter_map(|pid| {
            table.get(&pid).and_then(|p| {
                if p.flags.monitor_nodes.is_empty() {
                    None
                } else {
                    Some((pid, p.flags.monitor_nodes.clone()))
                }
            })
        })
        .collect();

    if trace {
        tracing::trace!(
            target: "dreamvm_node::nodeup",
            node = node.as_str(),
            connection_id,
            subscriber_count = subscribers.len(),
            "nodeup (scheduler-drain)",
        );
    }

    // One message per live subscription (`MonitorNodesOpts`), in subscription
    // order. Mirrors OTP's per-monitor `send_nodes_mon_msgs` loop: a process
    // holding several distinct subscriptions gets several distinct Info shapes.
    // OTP gates 2-tuple vs 3-tuple on `!opts` (`dist.c::send_nodes_mon_msgs`).
    for (pid, subs) in subscribers {
        for opts in subs {
            // OTP per-subscription `node_type` filter: a `visible`-only (or
            // default) subscriber does not see a hidden node's nodeup, and a
            // `hidden`-only subscriber does not see a visible node's. `all`
            // admits both. OTP source: `dist.c::send_nodes_mon_msgs` 6961-6979.
            if !opts.node_type.admits(is_hidden) {
                continue;
            }
            let msg = if opts.is_bare() {
                Term::tuple(vec![
                    Term::atom_indexed(nodeup_atom_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                ])
            } else if opts.info_map {
                // Flat-map Info. Key order matches OTP: connection_id, node_type.
                let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(2);
                if opts.conn_id {
                    pairs.push((
                        Term::atom_indexed(connection_id_atom_idx.clone()),
                        conn_id_term.clone(),
                    ));
                }
                if opts.node_type.include_key() {
                    pairs.push((
                        Term::atom_indexed(node_type_atom_idx.clone()),
                        Term::atom_indexed(node_type_value_idx.clone()),
                    ));
                }
                Term::tuple(vec![
                    Term::atom_indexed(nodeup_atom_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                    Term::map_from_pairs(pairs),
                ])
            } else {
                // Legacy proplist Info. OTP conses node_type innermost then
                // connection_id outermost, so the list reads `[{connection_id,
                // CId}, {node_type, visible|hidden}]` (`dist.c` lines 7041-7074).
                let mut info_list = Term::nil();
                if opts.node_type.include_key() {
                    info_list = Term::cons(
                        Term::tuple(vec![
                            Term::atom_indexed(node_type_atom_idx.clone()),
                            Term::atom_indexed(node_type_value_idx.clone()),
                        ]),
                        info_list,
                    );
                }
                if opts.conn_id {
                    info_list = Term::cons(
                        Term::tuple(vec![
                            Term::atom_indexed(connection_id_atom_idx.clone()),
                            conn_id_term.clone(),
                        ]),
                        info_list,
                    );
                }
                Term::tuple(vec![
                    Term::atom_indexed(nodeup_atom_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                    info_list,
                ])
            };
            table.deliver_external(&pid, msg);
        }
    }
}

/// Deliver EXIT signals (links), DOWN signals (local-origin monitors), and
/// `{nodedown, Node}` messages (monitor_nodes subscribers) to the local
/// `ProcessTable` when a remote node goes down.
///
/// The node coordinator pushes `DistEvent::NodeDown` when a peer drops. The
/// primary scheduler routes connection-owned relationships by pid, while this
/// helper handles each scheduler's table-local backstops, pending state, and
/// subscribers at slot entry.
///
/// OTP citation: `erts/emulator/beam/dist.c::erts_do_net_exits`;
/// `lib/kernel/src/net_kernel.erl` nodedown subscriber fan-out.
// This is the scheduler-side application of every NodeDown event field.
// Keeping the observer-notification axis explicit is clearer than hiding it in
// a tuple merely to shorten this internal compatibility signature.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_nodedown_to_table(
    node: &erly_symbols::NodeName,
    cause: dreamvm_resources::DistInboxNodeDownCause,
    is_hidden: bool,
    notify_node_observers: bool,
    connection_link_pairs: &[(dreamvm_term::Pid, dreamvm_term::Pid)],
    local_monitors: Vec<(DistMonitorRecipient, dreamvm_term::Ref, DistMonitorObject)>,
    table: &mut ProcessTable,
    atom_table: &AtomTable,
) {
    use dreamvm_process::signal_queue::Signal;

    // The connection cannot produce a later reply. Retire this home's live
    // request ownership before acknowledging its node-down shard to the shared
    // cleanup registry; the last acknowledgement may release the reconnect
    // fence immediately on another scheduler thread.
    table.resolve_dist_spawn_nodedown(node);
    table.drop_dist_spawn_cleanup_for_node(node);

    // Build the exit-reason term for link/monitor signals.
    let reason_atom_name = cause.exit_reason_atom();
    let Ok(reason_idx) = atom_table.intern(reason_atom_name) else {
        return;
    };
    let reason_atom = Term::atom_indexed(reason_idx);

    // 1. Process-owned link backstops not present in the connection snapshot.
    //
    // The primary scheduler routes every snapshot entry as a pid-targeted Exit
    // before invoking this helper. Keep only links confirmed process-side (for
    // example by a spawn reply) before coordinator bookkeeping observed them.
    // Passing the shared snapshot to every shard prevents a duplicate linked
    // exit while preserving that narrow race backstop.
    let identity_domain = table.identity_domain().clone();
    let mut connection_links: Vec<((u32, u32), dreamvm_term::Pid)> = connection_link_pairs
        .iter()
        .filter_map(|(local, remote)| {
            local
                .local_parts(&identity_domain)
                .map(|key| (key, remote.clone()))
        })
        .collect();
    connection_links.sort_by(|(local_a, remote_a), (local_b, remote_b)| {
        local_a.cmp(local_b).then_with(|| remote_a.cmp(remote_b))
    });
    connection_links.dedup();
    for (key, remote_pid) in
        table
            .remote_link_pairs(node.as_str())
            .into_iter()
            .filter(|(local, remote)| {
                let local_key = local
                    .local_parts(&identity_domain)
                    .expect("a recorded local distribution link belongs to this VM");
                connection_links
                    .binary_search_by(|(candidate_local, candidate_remote)| {
                        candidate_local
                            .cmp(&local_key)
                            .then_with(|| candidate_remote.cmp(remote))
                    })
                    .is_err()
            })
    {
        let Some(key_id) = table.local_pid_key(&key) else {
            continue;
        };
        let Some(wakeup) = table.resident_pid_by_local_key(&key_id) else {
            continue;
        };
        let signal = Signal::Exit {
            // The process-side relationship table retains the exact remote
            // identity wrapper; node matching selected this teardown set.
            from: remote_pid,
            reason: ExitReason::Abnormal(reason_atom.clone()),
            link_exit: true,
            normal_kills: false,
            trace_token: None,
            // Link-exit priority is re-derived at the receiver from its own
            // priority_links, not carried on the nodedown teardown signal.
            priority: false,
        };
        if let Some(proc) = table.get_mut_by_local_key(&key_id) {
            proc.push_signal(signal);
            table.pending_wakeups.push(wakeup);
        }
    }

    // 2. Local-origin monitors -> Signal::Down { reason: noconnection }
    for (recipient, ref_, remote_target) in local_monitors {
        let DistMonitorRecipient::Process(watcher) = recipient else {
            if ref_.local_parts(table.identity_domain()).is_some() {
                table.complete_channel_alias_server_down(&ref_, reason_atom.clone());
            }
            continue;
        };
        if watcher.local_parts(table.identity_domain()).is_none()
            || ref_.local_parts(table.identity_domain()).is_none()
        {
            continue;
        }
        let object = match remote_target {
            DistMonitorObject::Pid(pid) => MonitorObject::Pid(pid),
            DistMonitorObject::Name(name) => {
                let (Ok(name), Ok(node)) =
                    (atom_table.intern(&name), atom_table.intern(node.as_str()))
                else {
                    continue;
                };
                MonitorObject::Name { name, node }
            }
        };
        let signal = Signal::Down {
            ref_id: ref_,
            object,
            reason: reason_atom.clone(),
        };
        if let Some(proc) = table.get_mut(&watcher) {
            proc.push_signal(signal);
            table.pending_wakeups.push(watcher);
        }
    }

    // 2.5. Stale PendingDistMonitor entries for the dead node.
    //
    // `bif_monitor_2` pushes a `PendingDistMonitor` when the target pid lives
    // on a remote node; the distribution runtime drains it one loop iteration
    // later and calls `send_monitor_p` on the current
    // connection. If the target node dropped AND reconnected between queue-time
    // and drain-time, `flush_pending_dist_monitors` would call `send_monitor_p`
    // on the NEW (fresh) connection. The new connection has no `monitors_in`
    // entry for the ref on the remote side (fresh incarnation), so the phantom
    // `local_monitors` entry on the new connection can never fire a real DOWN;
    // only a future nodedown of the new connection would eventually synthesise
    // one, far too late and for the wrong incarnation.
    //
    // Fix: at nodedown time, drain any `PendingDistMonitor` entries whose
    // typed target belongs to the dead peer. Each stale entry is resolved as an
    // immediate `noconnection` DOWN via the signal queue -- the same path
    // committed local-origin monitors take in step 2 above. The entry is never
    // forwarded to the new connection, so no phantom is created.
    //
    // The watcher's `monitors_out[ref]` cleanup happens naturally when the
    // interpreter drains the queued `Signal::Down` at the next `LoopRec`
    // boundary (the same post-commit path), so no explicit removal is needed here.
    //
    // OTP analogue: `erts_do_net_exits` walks the connection's monitor set; this
    // is the DREAM equivalent for monitors that were queued but not yet committed
    // to a wire connection.
    // 2.4. Stale PendingDistSpawnMonitor entries for the dead node.
    //
    // The monitor confirmed by a distributed-spawn reply reaches its
    // connection through `pending_dist_spawn_monitors` rather than
    // `pending_dist_monitors`, and it carries the same reconnect hazard: if
    // the peer dropped AND reconnected between the reply and the drain,
    // `bind_spawn_reply_monitor` would happily record the monitor on the NEW
    // connection, where the remote half does not exist and no DOWN can ever
    // fire. Draining it here resolves it as `noconnection` against the
    // incarnation it actually belonged to.
    //
    // A drain that finds the peer simply gone is already handled where the
    // queue is flushed; this covers only the reconnect case, which the flush
    // cannot distinguish from a healthy connection.
    let (stale_spawn_monitors, keep_spawn_monitors): (Vec<_>, Vec<_>) =
        std::mem::take(&mut table.pending_dist_spawn_monitors)
            .into_iter()
            .partition(|e| e.peer_node.as_str() == node.as_str());
    table.pending_dist_spawn_monitors = keep_spawn_monitors;
    for entry in stale_spawn_monitors {
        let signal = Signal::Down {
            ref_id: entry.ref_,
            object: MonitorObject::Pid(entry.child),
            reason: reason_atom.clone(),
        };
        if let Some(proc) = table.get_mut(&entry.watcher) {
            proc.push_signal(signal);
            table.pending_wakeups.push(entry.watcher);
        }
    }

    let (stale_pending, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut table.pending_dist_monitors)
        .into_iter()
        .partition(|e| e.target.node_atom().as_str() == node.as_str());
    table.pending_dist_monitors = keep;
    for entry in stale_pending {
        let object = match entry.target {
            DistMonitorTarget::Name { name, node } => {
                let (Ok(name), Ok(node)) = (
                    atom_table.intern(name.as_str()),
                    atom_table.intern(node.as_str()),
                ) else {
                    continue;
                };
                MonitorObject::Name { name, node }
            }
            DistMonitorTarget::Pid(pid) => MonitorObject::Pid(pid),
        };
        let signal = Signal::Down {
            ref_id: entry.ref_,
            object,
            reason: reason_atom.clone(),
        };
        if let Some(proc) = table.get_mut(&entry.watcher) {
            proc.push_signal(signal);
            table.pending_wakeups.push(entry.watcher);
        }
    }

    // 2.6. Channel monitors that had not yet reached establishment belong to the
    // dropped connection attempt too. Never let them cross an incarnation
    // boundary and attach to a replacement peer with the same node name.
    let (stale_monitors, keep): (Vec<_>, Vec<_>) =
        std::mem::take(&mut table.pending_off_vm_remote_channel_monitors)
            .into_iter()
            .partition(|monitor| monitor.target.node_atom().as_str() == node.as_str());
    table.pending_off_vm_remote_channel_monitors = keep;
    for monitor in stale_monitors {
        table.complete_channel_alias_server_down(&monitor.ref_, reason_atom.clone());
    }

    // 3. monitor_nodes subscribers -> {nodedown, Node[, Info]}. A physical
    // connection replacement retires old connection state without making the
    // node observably absent.
    if notify_node_observers {
        apply_nodedown_subscriber_messages(node, cause, is_hidden, table, atom_table);
        // Per-node `erlang:monitor_node/{2,3}` watches fire here too: no Info
        // term, one bare `{nodedown, Node}` per outstanding watch, and the
        // watch is consumed. Same gate as the subscribers above.
        if let Ok(node_atom) = erly_symbols::Atom::from_utf8(node.as_str().as_bytes()) {
            table.fire_node_monitors(&node_atom);
        }
    }
}

/// Deliver `{nodedown, Node}` / `{nodedown, Node, Info}` to every
/// `monitor_nodes` subscriber in `table`.
///
/// Symmetric with [`apply_nodeup_to_subscribers`]: MAP-info subscribers get a
/// flat-map Info `#{connection_id => CId, node_type => visible[,
/// nodedown_reason => Reason]}`, legacy LIST-info subscribers get the proplist
/// `[{nodedown_reason, Reason} | ...]`, and bare subscribers get
/// `{nodedown, Node}`. The `connection_id` for nodedown is `undefined`: the
/// `DistEvent::NodeDown` does not carry the per-peer id (the connection is
/// already gone), matching the emulator's whole-VM-down path which passes
/// `~0 -> am_undefined`. `global.erl`'s nodedown clause matches any Info
/// (`{nodedown, Node, _Info}`), so the undefined connection_id does not break
/// convergence.
///
/// OTP citation: `lib/kernel/src/net_kernel.erl::monitor_nodes/2`;
/// `erts/emulator/beam/dist.c::send_nodes_mon_msgs` (the nodedown arm).
pub(super) fn apply_nodedown_subscriber_messages(
    node: &erly_symbols::NodeName,
    cause: dreamvm_resources::DistInboxNodeDownCause,
    is_hidden: bool,
    table: &mut ProcessTable,
    atom_table: &AtomTable,
) {
    let Ok(nodedown_atom_idx) = atom_table.intern("nodedown") else {
        return;
    };
    let Ok(node_atom_idx) = atom_table.intern(node.as_str()) else {
        return;
    };
    let Ok(nodedown_reason_atom_idx) = atom_table.intern("nodedown_reason") else {
        return;
    };
    let Ok(node_type_atom_idx) = atom_table.intern("node_type") else {
        return;
    };
    // The node's actual type atom: `hidden` for a peer that did not negotiate
    // DFLAG_PUBLISHED, else `visible` (OTP reports the real type, not a
    // hardcoded value -- `dist.c::send_nodes_mon_msgs` `type` arg).
    let Ok(node_type_value_idx) = atom_table.intern(if is_hidden { "hidden" } else { "visible" })
    else {
        return;
    };
    let Ok(connection_id_atom_idx) = atom_table.intern("connection_id") else {
        return;
    };
    let Ok(undefined_atom_idx) = atom_table.intern("undefined") else {
        return;
    };
    // OTP `nodedown_reason` atom: distinct per cause (net_kernel.erl
    // `m:net_kernel#nodedown_reasons`; dist.c). The link/monitor EXIT reason
    // is always `noconnection` regardless of cause -- only this
    // subscriber-facing `nodedown_reason` carries the wire-level cause, and
    // it is the ONE place a forced `disconnect` (`erlang:disconnect_node/1`)
    // is distinguished from a passive `connection_closed` drop.
    let reason_name = cause.nodedown_reason_atom();
    let Ok(reason_atom_idx) = atom_table.intern(reason_name) else {
        return;
    };

    let subscribers: Vec<(DreamPid, Vec<MonitorNodesOpts>)> = table
        .iter_pids()
        .filter_map(|pid| {
            table.get(&pid).and_then(|p| {
                if p.flags.monitor_nodes.is_empty() {
                    None
                } else {
                    Some((pid, p.flags.monitor_nodes.clone()))
                }
            })
        })
        .collect();

    // Builders for the legacy proplist Info and the flat-map Info. Each key
    // (`connection_id`, `node_type`, `nodedown_reason`) is included only when
    // the subscriber requested it -- matching OTP's per-monitor option bits
    // (`dist.c::send_nodes_mon_msgs`). The `connection_id` value for nodedown
    // is `undefined`: the peer connection is already gone and
    // `DistEvent::NodeDown` does not carry the per-peer id (the emulator's
    // `~0 -> am_undefined` whole-VM-down path).
    let build_list_info = |conn_id: bool, node_type: bool, reason: bool| -> Term {
        // OTP conses node_type innermost, then nodedown_reason, then
        // connection_id outermost (`dist.c` lines 7041-7074), so the list
        // reads `[{connection_id, undefined}, {nodedown_reason, R},
        // {node_type, visible|hidden}]`.
        let mut info = Term::nil();
        if node_type {
            info = Term::cons(
                Term::tuple(vec![
                    Term::atom_indexed(node_type_atom_idx.clone()),
                    Term::atom_indexed(node_type_value_idx.clone()),
                ]),
                info,
            );
        }
        if reason {
            info = Term::cons(
                Term::tuple(vec![
                    Term::atom_indexed(nodedown_reason_atom_idx.clone()),
                    Term::atom_indexed(reason_atom_idx.clone()),
                ]),
                info,
            );
        }
        if conn_id {
            info = Term::cons(
                Term::tuple(vec![
                    Term::atom_indexed(connection_id_atom_idx.clone()),
                    Term::atom_indexed(undefined_atom_idx.clone()),
                ]),
                info,
            );
        }
        info
    };
    let build_map_info = |conn_id: bool, node_type: bool, reason: bool| -> Term {
        // Key order matches OTP: connection_id, node_type, nodedown_reason.
        let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(3);
        if conn_id {
            pairs.push((
                Term::atom_indexed(connection_id_atom_idx.clone()),
                Term::atom_indexed(undefined_atom_idx.clone()),
            ));
        }
        if node_type {
            pairs.push((
                Term::atom_indexed(node_type_atom_idx.clone()),
                Term::atom_indexed(node_type_value_idx.clone()),
            ));
        }
        if reason {
            pairs.push((
                Term::atom_indexed(nodedown_reason_atom_idx.clone()),
                Term::atom_indexed(reason_atom_idx.clone()),
            ));
        }
        Term::map_from_pairs(pairs)
    };

    // One message per live subscription, in subscription order. OTP source:
    // `dist.c::send_nodes_mon_msgs`.
    for (pid, subs) in subscribers {
        for opts in subs {
            // Per-subscription `node_type` filter (symmetric with the nodeup
            // fan-out): a `visible`-only/default subscriber does not see a
            // hidden node's nodedown, and vice versa. OTP source:
            // `dist.c::send_nodes_mon_msgs` 6961-6979.
            if !opts.node_type.admits(is_hidden) {
                continue;
            }
            let msg = if opts.is_bare() {
                Term::tuple(vec![
                    Term::atom_indexed(nodedown_atom_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                ])
            } else {
                let include_node_type = opts.node_type.include_key();
                let info = if opts.info_map {
                    build_map_info(opts.conn_id, include_node_type, opts.reason)
                } else {
                    build_list_info(opts.conn_id, include_node_type, opts.reason)
                };
                Term::tuple(vec![
                    Term::atom_indexed(nodedown_atom_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                    info,
                ])
            };
            table.deliver_external(&pid, msg);
        }
    }
}

/// Forward a dist node-up/down event into the `net_kernel` host's mailbox as a
/// substrate-event sentinel.
///
/// The net_kernel host (a `NodeSubstrate` host, `dreamvm-host-runtime`) consumes
/// the inbound `SubstrateEvent::NodeUp` / `NodeDown` surface. DREAM's dist layer
/// detects node up/down at the connection / handshake / disconnect path and
/// surfaces it as a `DistEvent::NodeUp` / `NodeDown`; the scheduler's
/// slot-boundary drain already fans `{nodeup, Node}` / `{nodedown, Node}` to the
/// emulator `monitor_nodes` subscribers (the authoritative path, untouched).
/// This forwards the same event the other direction: into the registered
/// `net_kernel` process's mailbox as a `{'$nodeup', Node}` /
/// `{'$nodedown', Node, Reason}` sentinel, so the host lifts it to a
/// `SubstrateEvent` and serves its own substrate-side subscribers.
///
/// The sentinel tags are the shared contract on the seam crate
/// (`dreamvm_node_substrate::NODEUP_FORWARD_SENTINEL` /
/// `NODEDOWN_FORWARD_SENTINEL`) so producer and consumer cannot drift. A no-op
/// when no `net_kernel` host is registered (the common single-process / no-host
/// case): the host is optional, the emulator fan-out is the floor.
///
/// `up` selects nodeup (`true`) vs nodedown (`false`); `reason` is the nodedown
/// cause atom name (ignored for nodeup), matching the `nodedown_reason` the
/// emulator subscriber fan-out uses.
pub(super) fn forward_node_event_to_net_kernel(
    node: &erly_symbols::NodeName,
    up: bool,
    reason: &str,
    kernel: &mut crate::ProcessKernel,
    atom_table: &AtomTable,
) {
    use dreamvm_node_substrate::{NODEDOWN_FORWARD_SENTINEL, NODEUP_FORWARD_SENTINEL};
    use dreamvm_process::RegName;

    let net_kernel_idx = match atom_table.intern("net_kernel") {
        Ok(idx) => idx,
        Err(_) => return,
    };
    let Some(RegName::Pid(host_pid)) =
        kernel.with_resident_ops(|residents| residents.whereis_name(&net_kernel_idx))
    else {
        // No net_kernel host registered: the emulator fan-out already ran; the
        // host forward is purely additive, so a missing host is a silent no-op.
        return;
    };

    let Ok(node_atom_idx) = atom_table.intern(node.as_str()) else {
        return;
    };

    let sentinel = if up {
        let Ok(tag_idx) = atom_table.intern(NODEUP_FORWARD_SENTINEL) else {
            return;
        };
        Term::tuple(vec![
            Term::atom_indexed(tag_idx),
            Term::atom_indexed(node_atom_idx),
        ])
    } else {
        let Ok(tag_idx) = atom_table.intern(NODEDOWN_FORWARD_SENTINEL) else {
            return;
        };
        let Ok(reason_idx) = atom_table.intern(reason) else {
            return;
        };
        Term::tuple(vec![
            Term::atom_indexed(tag_idx),
            Term::atom_indexed(node_atom_idx),
            Term::atom_indexed(reason_idx),
        ])
    };

    kernel.with_resident_owner(|owner| owner.deliver_external(&host_pid, sentinel));
}
