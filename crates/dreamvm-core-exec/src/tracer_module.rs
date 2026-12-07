//! Tracer modules: `{tracer, Module, State}`, `{meta, Module, State}` and a
//! session created with `{Module, State}` (erl_trace.c).
//!
//! A tracer module is a NIF module with `enabled/3` and `trace/5`, and
//! optionally `enabled_<Family>/3` and `trace_<Family>/5` for a family of
//! events. Before an event OTP asks `enabled` with `trace_status`, whose
//! `remove` drops the tracer, and then with the event's tag, whose `trace`
//! lets the event through to `trace` with an options map of `extra`,
//! `match_spec_result`, `scheduler_id` and `timestamp`
//! (`call_enabled_tracer`, `send_to_tracer_nif_raw`). DREAM builds every
//! trace event as the message a process tracer would receive; a tracer
//! module's delivery takes that message apart into the callback's arguments.

use dreamvm_core_actor::trace_registry::ModuleTracer;
use dreamvm_core_actor::{
    DetachedTerm, PidSlotDirectory, actor_trace_flags, kernel::SignalEnvelope,
};
use dreamvm_core_bif::CoreBifRegistry;
use dreamvm_core_code::CodeServer;
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};

/// The callback families of `ErtsTracerOpt` (erl_trace.c), by the names their
/// optional callbacks carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    Send,
    Receive,
    Call,
    RunningProcs,
    RunningPorts,
    GarbageCollection,
    Procs,
    Ports,
}

impl Family {
    const ALL: [Self; 8] = [
        Self::Send,
        Self::Receive,
        Self::Call,
        Self::RunningProcs,
        Self::RunningPorts,
        Self::GarbageCollection,
        Self::Procs,
        Self::Ports,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Receive => "receive",
            Self::Call => "call",
            Self::RunningProcs => "running_procs",
            Self::RunningPorts => "running_ports",
            Self::GarbageCollection => "garbage_collection",
            Self::Procs => "procs",
            Self::Ports => "ports",
        }
    }

    /// The family of an event with `tag`, of a port tracee when `port`.
    pub(crate) fn of(tag: &str, port: bool) -> Self {
        match tag {
            "send" | "send_to_non_existing_process" => Self::Send,
            "receive" => Self::Receive,
            "call" | "return_from" | "exception_from" | "return_to" => Self::Call,
            "in" | "out" | "in_exiting" | "out_exiting" | "out_exited" if port => {
                Self::RunningPorts
            }
            "in" | "out" | "in_exiting" | "out_exiting" | "out_exited" => Self::RunningProcs,
            t if t.starts_with("gc_") => Self::GarbageCollection,
            _ if port => Self::Ports,
            _ => Self::Procs,
        }
    }
}

/// What an `enabled` callback answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Trace,
    Discard,
    Remove,
}

/// The NIF `module:name/arity`, when one is loaded in this VM's scope.
fn nif_slot(
    atoms: &AtomTable,
    include_dev: bool,
    module: u32,
    name: &str,
    arity: u8,
) -> Option<usize> {
    atoms
        .with_str(module, |m| {
            CoreBifRegistry::resolve_nif_stub_by_names_checked(m, name, arity, include_dev)
        })
        .flatten()
}

/// Returns `true` when `slot` currently resolves to a live, non-reentrant row.
#[inline]
fn slot_is_non_reentrant(slot: usize, include_dev: bool) -> bool {
    CoreBifRegistry::snapshot_slot(slot, include_dev).is_some_and(|snap| snap.reentrant.is_none())
}

/// Whether `module` is a tracer module: it has synchronous, non-reentrant NIFs
/// `enabled/3` and `trace/5` and no reentrant family override (`lookup_tracer_nif`,
/// erl_trace.c).
pub(crate) fn is_tracer_module(atoms: &AtomTable, include_dev: bool, module: u32) -> bool {
    let has_required = nif_slot(atoms, include_dev, module, "enabled", 3)
        .is_some_and(|slot| slot_is_non_reentrant(slot, include_dev))
        && nif_slot(atoms, include_dev, module, "trace", 5)
            .is_some_and(|slot| slot_is_non_reentrant(slot, include_dev));
    if !has_required {
        return false;
    }
    for fam in Family::ALL {
        let fam_name = fam.name();
        if let Some(slot) = nif_slot(
            atoms,
            include_dev,
            module,
            &format!("enabled_{fam_name}"),
            3,
        ) && !slot_is_non_reentrant(slot, include_dev)
        {
            return false;
        }
        if let Some(slot) = nif_slot(atoms, include_dev, module, &format!("trace_{fam_name}"), 5)
            && !slot_is_non_reentrant(slot, include_dev)
        {
            return false;
        }
    }
    true
}

/// The callback of `kind` (`enabled` or `trace`) for `family`, falling back to
/// the generic one when the module has no family callback. Returns `None` if a
/// matching callback was reloaded as reentrant (never silently bypassing a
/// reentrant family override).
fn callback(
    atoms: &AtomTable,
    include_dev: bool,
    module: u32,
    kind: &str,
    family: Family,
    arity: u8,
) -> Option<usize> {
    if let Some(slot) = nif_slot(
        atoms,
        include_dev,
        module,
        &format!("{kind}_{}", family.name()),
        arity,
    ) {
        return slot_is_non_reentrant(slot, include_dev).then_some(slot);
    }
    nif_slot(atoms, include_dev, module, kind, arity)
        .filter(|&slot| slot_is_non_reentrant(slot, include_dev))
}

/// Runs the NIF at `slot` on a scratch heap with the arguments `args` puts
/// there, for `tracee` (`erts_nif_call_function`). `None` when it fails or when
/// the resolved generation is reentrant.
fn call(
    cs: &CodeServer,
    atoms: &AtomTable,
    tracee: RawWord,
    slot: usize,
    args: impl FnOnce(&mut RegionOwner) -> Vec<RawWord>,
) -> Option<RawWord> {
    let include_dev = cs.is_dev_reload_enabled();
    let snap = CoreBifRegistry::snapshot_slot(slot, include_dev)?;
    if snap.reentrant.is_some() {
        return None;
    }
    let mut scratch = RegionOwner::with_capacity(256, 0);
    let argv = args(&mut scratch);
    let outcome = crate::beam_ops::try_eval_core_bif_snapshot_fast(
        &mut scratch,
        tracee,
        atoms,
        Some(cs),
        slot,
        &snap,
        &argv,
    );
    // A tracer module's sends are not the tracee's signals; they leave at once.
    crate::beam_ops::take_turn_signals(None);
    // Nor is its work the tracee's: a charge left pending would bill the next BIF call.
    let _ = crate::beam_ops::take_bif_extra_reductions();
    match outcome {
        crate::beam_ops::FastJitBifOutcome::Ok(word) => Some(word),
        crate::beam_ops::FastJitBifOutcome::Collect(mut word, heap_start, ov) => {
            if let Some(ov) = ov {
                scratch.absorb_overflow(ov, heap_start, core::slice::from_mut(&mut word));
            }
            Some(word)
        }
        _ => None,
    }
}

/// `call_enabled_tracer`: the tracer's verdict on `tag` for `tracee`. Any answer
/// to `trace_status` but `remove` means the tracer is in use; a failing call
/// removes it.
pub(crate) fn enabled(
    cs: &CodeServer,
    atoms: &AtomTable,
    tracer: &ModuleTracer,
    family: Family,
    tag: &str,
    tracee: RawWord,
) -> Verdict {
    let status = tag == "trace_status";
    let include_dev = cs.is_dev_reload_enabled();
    let answer =
        callback(atoms, include_dev, tracer.module, "enabled", family, 3).and_then(|slot| {
            call(cs, atoms, tracee, slot, |heap| {
                vec![
                    RawWord::atom(atoms.intern(tag)),
                    tracer.state.materialize_into(heap),
                    tracee,
                ]
            })
        });
    let name = answer
        .and_then(|w| w.as_atom())
        .and_then(|a| atoms.resolve(a));
    match (name.as_deref(), status) {
        (Some("remove"), _) | (None, true) => Verdict::Remove,
        (_, true) | (Some("trace"), false) => Verdict::Trace,
        _ => Verdict::Discard,
    }
}

/// `erts_is_tracer_enabled`: whether `tracer` is still in use for `tracee`, so
/// a different tracer cannot take the tracee over (`start_trace`).
pub(crate) fn in_use(
    dir: &PidSlotDirectory,
    cs: &CodeServer,
    atoms: &AtomTable,
    tracer: RawWord,
    tracee: RawWord,
) -> bool {
    if !dreamvm_core_actor::trace_registry::is_module_tracer(tracer) {
        // `erl_tracer:enabled/3`: a live local process or port is in use.
        return dir.is_alive_or_open(tracer);
    }
    let Some(entry) = dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .module_tracer(tracer)
        .cloned()
    else {
        return false;
    };
    // `erts_is_tracer_enabled` asks the generic `enabled/3`.
    let include_dev = cs.is_dev_reload_enabled();
    let answer = nif_slot(atoms, include_dev, entry.module, "enabled", 3).and_then(|slot| {
        call(cs, atoms, tracee, slot, |heap| {
            vec![
                RawWord::atom(atoms.intern("trace_status")),
                entry.state.materialize_into(heap),
                tracee,
            ]
        })
    });
    !matches!(
        answer
            .and_then(|w| w.as_atom())
            .and_then(|a| atoms.resolve(a))
            .as_deref(),
        Some("remove") | None
    )
}

/// `{Module, State}` of the tracer-module `handle`, on `heap`, as `trace_info`
/// reads a tracer back (`erts_tracer_to_term`).
pub(crate) fn tracer_term(
    dir: &PidSlotDirectory,
    heap: &mut RegionOwner,
    handle: RawWord,
) -> Option<(u32, RawWord)> {
    let entry = dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .module_tracer(handle)
        .cloned()?;
    Some((entry.module, entry.state.materialize_into(heap)))
}

/// The OTP timestamp option of a trace message's timestamp: `{Mega, Secs,
/// Micro}`, a monotonic integer, or `{Monotonic, Unique}`.
fn timestamp_kind(heap: &RegionOwner, ts: RawWord) -> &'static str {
    if ts.as_small().is_some() {
        return "monotonic";
    }
    match heap
        .with_turn_read(ts, |read, bw| read.tuple_arity(bw))
        .flatten()
    {
        Some(2) => "strict_monotonic",
        _ => "timestamp",
    }
}

/// Delivers a trace event built as `payload`, `{trace | trace_ts, Tracee, Tag,
/// Message, [Extra], [Timestamp]}`, to the tracer module `handle`. A meta
/// trace has asked `enabled` already; a return or exception event asks
/// nothing (`erts_trace_return`, `erts_trace_exception`).
pub(crate) fn deliver(
    dir: &PidSlotDirectory,
    cs: &CodeServer,
    atoms: &AtomTable,
    handle: RawWord,
    tracee: RawWord,
    payload: &DetachedTerm,
    has_scheduler_id: Option<bool>,
) {
    let Some(tracer) = dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .module_tracer(handle)
        .cloned()
    else {
        return;
    };
    let mut scratch = RegionOwner::with_capacity(256, 0);
    let message = payload.materialize_into(&mut scratch);
    let Some(elements) = scratch
        .with_turn_read(message, |read, bw| {
            let n = read.tuple_arity(bw)?;
            (1..=n)
                .map(|i| read.tuple_element_1based(bw, i).map(|e| e.raw()))
                .collect::<Option<Vec<_>>>()
        })
        .flatten()
    else {
        return;
    };
    let name = |w: RawWord| w.as_atom().and_then(|a| atoms.resolve(a));
    let (Some(kind), Some(&event_tracee), Some(tag_word)) = (
        elements.first().and_then(|&w| name(w)),
        elements.get(1),
        elements.get(2),
    ) else {
        return;
    };
    let Some(tag) = name(*tag_word) else {
        return;
    };
    let with_ts = kind.as_str() == "trace_ts";
    // A `scheduler_id` tracee's message carries its scheduler before the
    // timestamp; a tracer module gets it in the options map instead. Prefer the
    // flag captured when the trace tuple was staged over the mutable registry.
    let with_sched = !tracer.meta
        && match has_scheduler_id {
            Some(flag) => flag,
            None => dir
                .trace_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tracee(tracer.session, event_tracee)
                .is_some_and(|t| t.flags & actor_trace_flags::TF_SCHED_NO != 0),
        };
    let end = elements.len() - usize::from(with_ts) - usize::from(with_sched);
    let scheduler = with_sched.then(|| elements[end]);
    let rest = elements.get(3..end).unwrap_or(&[]);
    if rest.is_empty() {
        return;
    }
    let family = Family::of(&tag, event_tracee.as_port().is_some());
    let terminal = matches!(tag.as_str(), "return_from" | "exception_from" | "return_to");
    if !tracer.meta {
        if enabled(cs, atoms, &tracer, family, "trace_status", tracee) == Verdict::Remove {
            remove(dir, &tracer, handle, tracee);
            return;
        }
        if !terminal && enabled(cs, atoms, &tracer, family, &tag, tracee) != Verdict::Trace {
            return;
        }
    }
    let mut options: Vec<(&str, RawWord)> = Vec::new();
    if let Some(&extra) = rest.get(1) {
        let key = if tag.as_str() == "call" {
            "match_spec_result"
        } else {
            "extra"
        };
        options.push((key, extra));
    }
    if let Some(id) = scheduler {
        options.push(("scheduler_id", id));
    }
    if with_ts && let Some(&ts) = elements.last() {
        options.push((
            "timestamp",
            RawWord::atom(atoms.intern(timestamp_kind(&scratch, ts))),
        ));
    }
    let include_dev = cs.is_dev_reload_enabled();
    let Some(slot) = callback(atoms, include_dev, tracer.module, "trace", family, 5) else {
        return;
    };
    let pairs: Vec<(RawWord, RawWord)> = options
        .iter()
        .map(|&(k, v)| (RawWord::atom(atoms.intern(k)), v))
        .collect();
    let Some((opts, _)) = scratch
        .with_heap_mut(|h| dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(h, &pairs).ok())
    else {
        return;
    };
    let Some(opts) = opts else {
        return;
    };
    // The callback runs on its own heap; the event's terms go with it.
    let event = DetachedTerm::from_owner(&mut scratch, message);
    let opts = DetachedTerm::from_owner(&mut scratch, opts);
    let index = 3;
    let _ = call(cs, atoms, tracee, slot, |heap| {
        let message = event.materialize_into(heap);
        let msg = heap
            .with_turn_read(message, |read, bw| {
                read.tuple_element_1based(bw, index + 1).map(|e| e.raw())
            })
            .flatten()
            .unwrap_or(RawWord::nil());
        vec![
            *tag_word,
            tracer.state.materialize_into(heap),
            event_tracee,
            msg,
            opts.materialize_into(heap),
        ]
    });
}

/// A tracer that answered `remove` to `trace_status` stops tracing `tracee`
/// (`is_tracer_ref_enabled`).
fn remove(dir: &PidSlotDirectory, tracer: &ModuleTracer, handle: RawWord, tracee: RawWord) {
    let mut registry = dir.trace_registry.lock().unwrap_or_else(|e| e.into_inner());
    if registry
        .tracee(tracer.session, tracee)
        .is_some_and(|t| t.tracer == handle)
    {
        registry.note_tracee(tracer.session, tracee, false, u32::MAX, handle);
    }
    drop(registry);
    let _ = dir.send_signal(
        tracee,
        SignalEnvelope::SetTrace {
            caller: tracee,
            session: tracer.session,
            how: false,
            // Every flag goes, modifiers included, or they would keep the
            // removed tracer on the process.
            mask: actor_trace_flags::TF_SESSION_MASK,
            explicit_tracer: None,
            acknowledge: false,
        },
    );
}

/// The handle of the tracer `{module, state}` of `session`, a meta trace's when
/// `meta`; an equal one in use already keeps its handle. `None` when `session`
/// was destroyed meanwhile. The liveness check and the entry share one
/// registry lock with `trace_session_destroy`, so a destroyed session never
/// keeps a tracer; `state` is dropped after the lock is released.
pub(crate) fn intern(
    dir: &PidSlotDirectory,
    session: Option<i64>,
    meta: bool,
    module: u32,
    state: DetachedTerm,
) -> Option<RawWord> {
    let same = |existing: &DetachedTerm| {
        let mut heap = RegionOwner::with_capacity(64, 0);
        let a = existing.materialize_into(&mut heap);
        let b = state.materialize_into(&mut heap);
        crate::beam_ops::eq_exact(&heap, None, a, b)
    };
    let handle = dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .intern_module_tracer(session, meta, module, &state, same);
    drop(state);
    handle
}
