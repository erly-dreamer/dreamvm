//! The `erl_debugger` BIFs and `erts_internal:notify_breakpoint_hit/3`
//! (`erts/emulator/beam/erl_debugger.c`).
//!
//! Every BIF but `supported/0` raises `undef` before it looks at its arguments
//! unless debugger support is on (`BIF_UNDEF_IF_NO_DEBUGGER_SUPPORT`). The flags
//! and the registered debugger live on the code server
//! ([`dreamvm_core_code::debugger::DebuggerSupport`]).
//!
//! The inspection BIFs read another process only while it is suspended. The
//! target answers them between its turns, like `process_info` from another
//! process (`answer_inspection`), and reports its stop as OTP describes it:
//! the live argument registers (`rp->arity`) and one frame per activation,
//! oldest first from OTP's `<terminate process normally>` return address.

use core::ops::Range;

use dreamvm_core_actor::{DetachedTerm, SignalEnvelope, TurnOutcome};
use dreamvm_core_code::{CodeModule, Insn, Opcode, TypeTestKind};
use dreamvm_core_word::{
    ATOM_ERLANG, ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, RawWord, TAG_TUPLE,
};

use crate::beam_ops::{
    alloc_cons_gc, alloc_flatmap_gc, alloc_tuple_gc, eval_is_function2, eval_type_test,
    raise_bif_error_with_frame,
};
use crate::cluster::KernelTurnCtx;
use crate::interp::InterpTurnEnv;

type BifResult = Result<RawWord, Result<usize, TurnOutcome>>;

/// Evaluates an `erl_debugger` BIF or `erts_internal:notify_breakpoint_hit/3`.
pub fn try_eval_erl_debugger_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    module: &str,
    fname: &str,
    arity: u8,
) -> Option<BifResult> {
    let known = match module {
        "erl_debugger" => matches!(
            (fname, arity),
            ("supported", 0)
                | ("instrumentations", 0)
                | ("toggle_instrumentations", 1)
                | ("register", 1)
                | ("unregister", 2)
                | ("whereis", 0)
                | ("breakpoint", 3)
                | ("breakpoints", 1 | 3)
                | ("xregs_count", 1)
                | ("peek_xreg", 3)
                | ("stack_frames", 2)
                | ("peek_stack_frame_slot", 4)
        ),
        "erts_internal" => (fname, arity) == ("notify_breakpoint_hit", 3),
        _ => false,
    };
    if !known {
        return None;
    }
    let debugger = &env.code_server?.debugger;
    if (fname, arity) == ("supported", 0) {
        return Some(Ok(bool_word(debugger.enabled())));
    }
    let call = Call {
        pc,
        reds,
        module,
        fname,
        arity,
    };
    if !debugger.enabled() {
        return Some(Err(call.raise(env, "undef")));
    }
    Some(match (fname, arity) {
        ("instrumentations", 0) => {
            let atoms = env.atoms?;
            let key = RawWord::atom(atoms.intern("line_breakpoint"));
            let value = bool_word(debugger.line_breakpoints());
            Ok(crate::beam_ops::alloc_flatmap_gc(env, &[(key, value)]))
        }
        ("toggle_instrumentations", 1) => toggle_instrumentations(env, &call),
        ("register", 1) => register(env, kctx, &call),
        ("unregister", 2) => unregister(env, &call),
        ("whereis", 0) => Ok(match debugger.registered() {
            Some((pid, _)) if kctx.dir.is_alive(pid) => pid,
            _ => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
        }),
        ("breakpoint", 3) => breakpoint(env, &call),
        ("breakpoints", 1) => breakpoints_of_module(env, &call),
        ("breakpoints", 3) => breakpoints_of_function(env, &call),
        ("xregs_count", 1)
        | ("peek_xreg", 3)
        | ("stack_frames", 2)
        | ("peek_stack_frame_slot", 4) => inspect(env, kctx, &call),
        _ => notify_breakpoint_hit(env, kctx, &call),
    })
}

struct Call<'a> {
    pc: usize,
    reds: u32,
    module: &'a str,
    fname: &'a str,
    arity: u8,
}

impl Call<'_> {
    /// Raises `error:Reason` with this BIF and its arguments on top of the stack.
    fn raise(&self, env: &mut InterpTurnEnv<'_, '_>, reason: &str) -> Result<usize, TurnOutcome> {
        let atoms = env.atoms.expect("a BIF call has an atom table");
        let (m, f, r) = (
            atoms.intern(self.module),
            atoms.intern(self.fname),
            atoms.intern(reason),
        );
        let args: Vec<RawWord> = env.regs[..usize::from(self.arity)].to_vec();
        raise_bif_error_with_frame(env, self.pc, self.reds, RawWord::atom(r), m, f, &args, None)
    }

    fn badarg(&self, env: &mut InterpTurnEnv<'_, '_>) -> BifResult {
        Err(self.raise(env, "badarg"))
    }
}

fn bool_word(b: bool) -> RawWord {
    RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE })
}

/// `#{line_breakpoint => Bool}`: every key must be known and every value a
/// boolean, or nothing changes and the call raises `badarg`.
fn toggle_instrumentations(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let toggles = env.regs[0];
    if !eval_type_test(env.heap, TypeTestKind::Map, toggles) {
        return call.badarg(env);
    }
    let Some(atoms) = env.atoms else {
        return call.badarg(env);
    };
    let key = RawWord::atom(atoms.intern("line_breakpoint"));
    let (size, value) = env
        .heap
        .with_turn_read(toggles, |read, _| {
            let size = dreamvm_core_heap::term_cmp::map_size(read, toggles)?;
            let value =
                dreamvm_core_heap::term_cmp::map_get_general(read, Some(atoms), toggles, key, None)
                    .ok()
                    .flatten();
            Some((size, value))
        })
        .flatten()
        .unwrap_or((usize::MAX, None));
    let set = match value {
        None => None,
        Some(v) if v == RawWord::atom(ATOM_TRUE) => Some(true),
        Some(v) if v == RawWord::atom(ATOM_FALSE) => Some(false),
        Some(_) => return call.badarg(env),
    };
    if size != usize::from(set.is_some()) {
        return call.badarg(env);
    }
    if let (Some(on), Some(cs)) = (set, env.code_server) {
        cs.debugger.set_line_breakpoints(on);
    }
    Ok(RawWord::atom(ATOM_OK))
}

/// `{ok, Session}`, or `{error, already_exists}` while a live debugger holds
/// the registration; a dead holder is replaced.
fn register(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    call: &Call<'_>,
) -> BifResult {
    let pid = env.regs[0];
    if pid.as_pid().is_none() {
        return call.badarg(env);
    }
    let Some(cs) = env.code_server else {
        return call.badarg(env);
    };
    let dir = kctx.dir;
    let result = cs
        .debugger
        .register(pid, session_id(), |holder| dir.is_alive(holder));
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let pair = match result {
        Ok(session) => [RawWord::atom(ATOM_OK), RawWord::small(i64::from(session))],
        Err(_) => [
            RawWord::atom(ATOM_ERROR),
            RawWord::atom(atoms.intern("already_exists")),
        ],
    };
    Ok(alloc_tuple_gc(env, &pair))
}

/// `ok`, or `badarg` when the registered debugger names another session.
fn unregister(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let (pid, session) = (env.regs[0], env.regs[1]);
    let (Some(_), Some(session)) = (pid.as_pid(), session.as_small()) else {
        return call.badarg(env);
    };
    let Some(cs) = env.code_server else {
        return call.badarg(env);
    };
    match cs.debugger.unregister(pid, session) {
        Ok(()) => Ok(RawWord::atom(ATOM_OK)),
        Err(_) => call.badarg(env),
    }
}

/// A fresh session number (`erts_sched_local_random`), a small integer.
fn session_id() -> u32 {
    let mut x = dreamvm_core_word::alloc_ref_id() ^ 0x9E37_79B9_7F4A_7C15;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x ^ (x >> 31)) as u32
}

/// `erl_debugger:breakpoint(Module, Line, Enable)`: arms or disarms the line
/// breakpoint on every instrumented `debug_line` of `Line`, or answers why it
/// cannot (`erl_debugger_breakpoint_3`).
fn breakpoint(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let (module, line_term, enable) = (env.regs[0], env.regs[1], env.regs[2]);
    let Some(module_atom) = module.as_atom() else {
        return call.badarg(env);
    };
    // OTP narrows the line to a C int for the search and reports the original term.
    let Some(line) = line_term.as_small().map(|l| l as i32).filter(|&l| l > 0) else {
        return call.badarg(env);
    };
    let line = line as u32;
    if enable != RawWord::atom(ATOM_TRUE) && enable != RawWord::atom(ATOM_FALSE) {
        return call.badarg(env);
    }
    let (Some(atoms), Some(cs)) = (env.atoms, env.code_server) else {
        return call.badarg(env);
    };
    let verdict = match cs.get_active(module_atom) {
        None => Err(("badkey", module)),
        Some(m) if !m.line_breakpoints_instrumented => Err(("unsupported", module)),
        Some(m) if m.has_debug_line(line) => Ok(()),
        Some(m) if m.has_line(line) => Err(("unsupported", line_term)),
        Some(_) => Err(("badkey", line_term)),
    };
    match verdict {
        Ok(()) => {
            cs.set_line_breakpoint(module_atom, line, enable == RawWord::atom(ATOM_TRUE));
            Ok(RawWord::atom(ATOM_OK))
        }
        Err((kind, source)) => {
            let kind = RawWord::atom(atoms.intern(kind));
            let reason = alloc_tuple_gc(env, &[kind, source]);
            Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), reason]))
        }
    }
}

/// `erl_debugger:breakpoints(Module)`: `{ok, #{{F, A} => #{Line => Armed}}}`
/// over every function, or `{error, badkey}` for a module that is not loaded.
fn breakpoints_of_module(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let Some(module_atom) = env.regs[0].as_atom() else {
        return call.badarg(env);
    };
    let (Some(atoms), Some(cs)) = (env.atoms, env.code_server) else {
        return call.badarg(env);
    };
    let Some(module) = cs.get_active(module_atom).cloned() else {
        let badkey = RawWord::atom(atoms.intern("badkey"));
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), badkey]));
    };
    // Every finished pair stays on `saved_words`, where a collection moves it.
    let base = env.saved_words.len();
    for idx in 0..module.functions.len() {
        let f = module.functions[idx];
        let lines = function_breakpoints(env, &module, idx);
        env.saved_words.push(lines);
        let key = alloc_tuple_gc(
            env,
            &[
                RawWord::atom(f.fun_atom),
                RawWord::small(i64::from(f.arity)),
            ],
        );
        let lines = env.saved_words.pop().unwrap_or(lines);
        env.saved_words.push(key);
        env.saved_words.push(lines);
    }
    let map = alloc_map_gc(env, base);
    Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), map]))
}

/// `erl_debugger:breakpoints(Module, Function, Arity)`: `{ok, #{Line => Armed}}`,
/// or `{error, {badkey, Module | {Function, Arity}}}`.
fn breakpoints_of_function(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let (module, fun, arity) = (env.regs[0], env.regs[1], env.regs[2]);
    let (Some(module_atom), Some(fun_atom), Some(arity_val)) =
        (module.as_atom(), fun.as_atom(), arity.as_small())
    else {
        return call.badarg(env);
    };
    let (Some(atoms), Some(cs)) = (env.atoms, env.code_server) else {
        return call.badarg(env);
    };
    let badkey = RawWord::atom(atoms.intern("badkey"));
    let Some(m) = cs.get_active(module_atom).cloned() else {
        let reason = alloc_tuple_gc(env, &[badkey, module]);
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), reason]));
    };
    let found = m
        .functions
        .iter()
        .position(|f| f.fun_atom == fun_atom && i64::from(f.arity) == arity_val);
    match found {
        Some(idx) => {
            let lines = function_breakpoints(env, &m, idx);
            Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), lines]))
        }
        None => {
            let fa = alloc_tuple_gc(env, &[fun, arity]);
            let reason = alloc_tuple_gc(env, &[badkey, fa]);
            Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), reason]))
        }
    }
}

/// `#{Line => Armed}` over the instrumented `debug_line`s of function `idx`
/// (`build_breakpoints_info_for_fun`).
fn function_breakpoints(
    env: &mut InterpTurnEnv<'_, '_>,
    module: &dreamvm_core_code::CodeModule,
    idx: usize,
) -> RawWord {
    let start = module.functions[idx].func_info_pc;
    let end = module
        .functions
        .get(idx + 1)
        .map_or(u32::MAX, |next| next.func_info_pc);
    // The loader records sites in code order, so a function's sites are one slice.
    let sites = &module.debug_line_sites;
    let first = sites.partition_point(|site| site.pc < start);
    let last = sites.partition_point(|site| site.pc < end);
    let mut lines: Vec<u32> = sites[first..last]
        .iter()
        .filter(|site| site.line > 0)
        .map(|site| site.line)
        .collect();
    lines.sort_unstable();
    lines.dedup();
    let armed = |line: u32| {
        env.code_server
            .is_some_and(|cs| cs.line_breakpoint_armed(module.name_atom, line))
    };
    let base = env.saved_words.len();
    for line in lines {
        let status = bool_word(armed(line));
        env.saved_words.push(RawWord::small(i64::from(line)));
        env.saved_words.push(status);
    }
    alloc_map_gc(env, base)
}

/// A map of the `(key, value)` pairs parked in `env.saved_words[base..]`, which
/// it pops; a flatmap up to 32 keys, a trie beyond.
fn alloc_map_gc(env: &mut InterpTurnEnv<'_, '_>, base: usize) -> RawWord {
    let flat: Vec<RawWord> = env.saved_words[base..].to_vec();
    env.saved_words.truncate(base);
    let mut pairs: Vec<(RawWord, RawWord)> = flat
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[k, v]| (k, v))
        .collect();
    if pairs.len() <= 32 {
        return crate::beam_ops::alloc_flatmap_gc(env, &pairs);
    }
    let atoms = env.atoms;
    let built = env.heap.with_heap_mut(|h| {
        pairs
            .sort_by(|a, b| dreamvm_core_heap::compare::beam_cmp_in_heap(h, atoms, a.0, b.0, true));
        dreamvm_core_heap::hamt::alloc_hamt_from_pairs(h, atoms, &pairs)
    });
    let Some((mut map, overflow)) = built else {
        return RawWord::nil();
    };
    if let Some(ov) = overflow {
        env.saved_words.push(map);
        crate::interp::gc_turn_roots(env, Some(&ov), 0);
        map = env.saved_words.pop().unwrap_or(map);
    }
    map
}

/// `erts_internal:notify_breakpoint_hit({M, F, A}, Line, Resume)`: sends
/// `{debugger_event, Session, {breakpoint, self(), MFA, Line, Resume}}` to the
/// registered debugger and answers `ok`, `noproc` when there is none, or `abort`
/// when the caller is the debugger.
fn notify_breakpoint_hit(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    call: &Call<'_>,
) -> BifResult {
    let (mfa, line, resume) = (env.regs[0], env.regs[1], env.regs[2]);
    let mfa_ok = tuple3_elements(env.heap, mfa).is_some_and(|[m, f, a]| {
        m.as_atom().is_some() && f.as_atom().is_some() && a.as_small().is_some()
    });
    if !mfa_ok
        || line.as_small().is_none()
        || !eval_is_function2(
            env.heap,
            resume,
            RawWord::small(0),
            env.module,
            env.code_server,
        )
    {
        return call.badarg(env);
    }
    let Some(cs) = env.code_server else {
        return call.badarg(env);
    };
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let registered = cs.debugger.registered();
    let Some((debugger, session)) = registered else {
        return Ok(RawWord::atom(atoms.intern("noproc")));
    };
    if debugger == env.self_pid {
        return Ok(RawWord::atom(atoms.intern("abort")));
    }
    if !kctx.dir.is_alive(debugger) {
        return Ok(RawWord::atom(atoms.intern("noproc")));
    }
    let event = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(atoms.intern("breakpoint")),
            env.self_pid,
            mfa,
            line,
            resume,
        ],
    );
    let msg = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(atoms.intern("debugger_event")),
            RawWord::small(i64::from(session)),
            event,
        ],
    );
    // Like OTP, enqueue directly and answer `ok` only once the debugger's queue took the
    // message: the caller waits for a resume only a delivered notification can produce.
    let payload = DetachedTerm::from_owner(env.heap, msg);
    let admitted = kctx.dir.send_signal(
        debugger,
        SignalEnvelope::Message {
            from: env.self_pid,
            payload,
        },
    );
    Ok(RawWord::atom(if admitted {
        ATOM_OK
    } else {
        atoms.intern("noproc")
    }))
}

fn tuple3_elements(
    heap: &dreamvm_core_heap::region::RegionOwner,
    w: RawWord,
) -> Option<[RawWord; 3]> {
    if w.tag() != TAG_TUPLE {
        return None;
    }
    heap.with_turn_read(w, |read, bw| {
        if read.tuple_arity(bw)? != 3 {
            return None;
        }
        Some([
            read.tuple_element_1based(bw, 1)?.raw(),
            read.tuple_element_1based(bw, 2)?.raw(),
            read.tuple_element_1based(bw, 3)?.raw(),
        ])
    })
    .flatten()
}

/// One inspection of another process's suspended state.
#[derive(Clone, Copy)]
enum Inspection {
    XregsCount,
    PeekXreg {
        index: usize,
        max_size: usize,
    },
    StackFrames {
        max_size: usize,
    },
    PeekSlot {
        frame: usize,
        slot: usize,
        max_size: usize,
    },
}

impl Inspection {
    /// The query `call` makes with `args` (its registers), or `None` for an index or
    /// size OTP rejects with `badarg`.
    fn parse(call: &Call<'_>, args: &[RawWord]) -> Option<Self> {
        let arg = |i: usize| args.get(i).copied().and_then(c_int);
        Some(match call.fname {
            "xregs_count" => Self::XregsCount,
            "peek_xreg" => Self::PeekXreg {
                index: arg(1)?,
                max_size: arg(2)?,
            },
            "stack_frames" => Self::StackFrames { max_size: arg(1)? },
            "peek_stack_frame_slot" => Self::PeekSlot {
                frame: arg(1)?,
                slot: arg(2)?,
                max_size: arg(3)?,
            },
            _ => return None,
        })
    }

    /// The query as the `{Kind, A, B, C}` term its request carries.
    fn to_term(self, env: &mut InterpTurnEnv<'_, '_>) -> RawWord {
        let (kind, a, b, c) = match self {
            Self::XregsCount => (0, 0, 0, 0),
            Self::PeekXreg { index, max_size } => (1, index, max_size, 0),
            Self::StackFrames { max_size } => (2, max_size, 0, 0),
            Self::PeekSlot {
                frame,
                slot,
                max_size,
            } => (3, frame, slot, max_size),
        };
        let small = |n: usize| RawWord::small(n as i64);
        alloc_tuple_gc(env, &[small(kind), small(a), small(b), small(c)])
    }

    fn from_term(heap: &dreamvm_core_heap::region::RegionOwner, w: RawWord) -> Option<Self> {
        let [kind, a, b, c] = heap
            .with_turn_read(w, |read, bw| {
                if read.tuple_arity(bw)? != 4 {
                    return None;
                }
                let n = |i: usize| {
                    let v = read.tuple_element_1based(bw, i)?.raw().as_small()?;
                    usize::try_from(v).ok()
                };
                Some([n(1)?, n(2)?, n(3)?, n(4)?])
            })
            .flatten()?;
        Some(match kind {
            0 => Self::XregsCount,
            1 => Self::PeekXreg {
                index: a,
                max_size: b,
            },
            2 => Self::StackFrames { max_size: a },
            3 => Self::PeekSlot {
                frame: a,
                slot: b,
                max_size: c,
            },
            _ => return None,
        })
    }
}

/// An index or size argument as the inspection BIFs read it: a small integer
/// (60 bits in OTP) narrowed to a C `int`, which must not be negative.
fn c_int(w: RawWord) -> Option<usize> {
    let n = w.as_small()?;
    usize::try_from(n as i32).ok()
}

/// `xregs_count/1`, `peek_xreg/3`, `stack_frames/2` and `peek_stack_frame_slot/4`:
/// `badarg` unless the first argument is another local process and every index and
/// size is valid, `running` unless that process is suspended, otherwise its answer.
fn inspect(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    call: &Call<'_>,
) -> BifResult {
    let target = env.regs[0];
    let args = &env.regs[..usize::from(call.arity)];
    let query = (target.as_pid().is_some() && target != env.self_pid)
        .then(|| Inspection::parse(call, args))
        .flatten();
    let Some(query) = query else {
        return call.badarg(env);
    };
    let running = RawWord::atom(
        env.atoms
            .expect("a BIF call has an atom table")
            .intern("running"),
    );
    // The re-run call takes the reply its request produced.
    if let Some(reply) = env
        .cold_suspended
        .as_mut()
        .and_then(|c| c.process_info_reply.take())
    {
        let reply = reply.materialize_into(env.heap);
        return Ok(match crate::cluster::tuple2_elements(env.heap, reply) {
            Some([_, answer]) => answer,
            // The target exited first.
            None => running,
        });
    }
    let beam_target = kctx.dir.is_alive(target)
        && kctx
            .dir
            .slot_for_pid(target)
            .is_some_and(|slot| slot.native_state().is_none());
    if !beam_target {
        return Ok(running);
    }
    let ask = query.to_term(env);
    let items = DetachedTerm::from_owner(env.heap, ask);
    Err(crate::cluster::park_on_target_answer(
        env,
        kctx,
        call.pc,
        call.reds,
        target,
        items,
        crate::cluster::DEBUGGER_INSPECT_ASK,
    ))
}

/// Answers an inspection request `items` in the target, between its turns:
/// `running` unless it is `suspended`, otherwise the query read from its own
/// registers and stack. Values are built in the target's heap; the reply copies
/// them to the requester.
pub(crate) fn answer_inspection(
    env: &mut InterpTurnEnv<'_, '_>,
    items: RawWord,
    suspended: bool,
    active_native_mfa: Option<(u32, u32, u8)>,
) -> Option<RawWord> {
    let query = Inspection::from_term(env.heap, items)?;
    let atoms = env.atoms?;
    if !suspended {
        return Some(RawWord::atom(atoms.intern("running")));
    }
    let stop = Stop::of(
        env,
        !matches!(query, Inspection::XregsCount | Inspection::PeekXreg { .. }),
        active_native_mfa,
    );
    let undefined = RawWord::atom(ATOM_UNDEFINED);
    Some(match query {
        Inspection::XregsCount => RawWord::small(stop.registers.count() as i64),
        Inspection::PeekXreg { index, max_size } => {
            if index < stop.registers.count() {
                let value = stop.registers.get(env, index);
                value_or_too_large(env, value, max_size)
            } else {
                undefined
            }
        }
        Inspection::StackFrames { max_size } => stack_frames(env, &stop, max_size),
        Inspection::PeekSlot {
            frame,
            slot,
            max_size,
        } => match stop.frames.get(frame) {
            Some(f) if slot < f.slots.len() => {
                slot_term(env, &stop, f.slots.end - 1 - slot, max_size)
            }
            _ => undefined,
        },
    })
}

/// The BIF another process stopped before entering, which OTP reports as its
/// current function: a light BIF call whose reduction ended the slice, or a call
/// re-run after a trap. A stop at a function's entry is in that function.
pub(crate) fn stopped_before_bif(env: &InterpTurnEnv<'_, '_>) -> Option<(u32, u32, u8)> {
    let pc = *env.pc;
    if env.module.find_function_by_entry_pc(pc).is_some() {
        return None;
    }
    crate::beam_ops::bif_call_at(env.module, pc, env.atoms, env.code_server)
}

/// Where a suspended BEAM process stopped, as OTP holds it.
struct Stop {
    registers: Registers,
    /// Every activation, oldest first, from the `<terminate process normally>`
    /// return address at the bottom of OTP's stack to the current code.
    frames: Vec<Frame>,
    /// Flattened `saved_words` across parked `BeamHome`s and the active `BeamHome`.
    words: Vec<RawWord>,
    /// The `words` index of each active catch's tag slot, with the module and
    /// handler it names.
    catches: Vec<(usize, u32, u32)>,
    /// Fallback `CodeModule`s retained by parked `BeamHome`s when not registered in `CodeServer`.
    fallback_mods: Vec<(u32, std::sync::Arc<CodeModule>)>,
}

/// The argument registers OTP holds for a stopped process (`rp->arg_reg`).
enum Registers {
    /// `x0..` of the live window, as the process holds them.
    Live(usize),
    /// A process hibernated in `erlang:hibernate/3` that wakes in `M:F/Arity`: OTP
    /// keeps `M`, `F` and the argument list, where DREAM has already spread them.
    Hibernated {
        module: u32,
        function: u32,
        arity: usize,
    },
}

impl Registers {
    fn count(&self) -> usize {
        match *self {
            Self::Live(n) => n,
            Self::Hibernated { .. } => 3,
        }
    }

    fn get(&self, env: &mut InterpTurnEnv<'_, '_>, index: usize) -> RawWord {
        match *self {
            Self::Live(_) => env.regs[index],
            Self::Hibernated { module, .. } if index == 0 => RawWord::atom(module),
            Self::Hibernated { function, .. } if index == 1 => RawWord::atom(function),
            Self::Hibernated { arity, .. } => {
                let mut args = RawWord::nil();
                for i in (0..arity).rev() {
                    args = alloc_cons_gc(env, env.regs[i], args);
                }
                args
            }
        }
    }
}

/// One activation: where its code is and the `saved_words` its `y` registers
/// occupy, `y0` last.
struct Frame {
    site: Site,
    slots: Range<usize>,
}

#[derive(Clone, Copy)]
enum Site {
    /// The return address every process starts with (`beam_normal_exit`).
    NormalExit,
    /// A process hibernated in `erlang:hibernate/3` (`beam_run_process`).
    Hibernate,
    /// Code at `pc` of module `mod_id`; a return address names its call.
    Code {
        mod_id: u32,
        pc: u32,
        return_address: bool,
    },
    /// Same-pid native Rust frame (`fun_async` or reentrant `#[bif]`).
    Native {
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    },
}

impl Stop {
    /// `with_frames` builds the activations and catches; a register-only query skips them.
    fn of(
        env: &InterpTurnEnv<'_, '_>,
        with_frames: bool,
        active_native_mfa: Option<(u32, u32, u8)>,
    ) -> Self {
        let pc = *env.pc;
        let registers = if active_native_mfa.is_some() {
            Registers::Live(0)
        } else {
            Registers::Live(live_registers(env.module, pc))
        };
        let entered = env.module.find_function_by_entry_pc(pc);
        // `hibernate/3` empties the stack and leaves the process at the entry it wakes in.
        let hibernated = active_native_mfa.is_none()
            && env.cold_suspended.as_ref().is_some_and(|c| {
                c.hibernated == Some(dreamvm_core_actor::Hibernation::DiscardStack)
            });
        let normal_exit = Frame {
            site: Site::NormalExit,
            slots: 0..0,
        };
        if let Some(f) = entered.filter(|_| hibernated) {
            let frames = vec![
                normal_exit,
                Frame {
                    site: Site::Hibernate,
                    slots: 0..0,
                },
            ];
            // Waking in `erlang:apply/3` (a BIF or missing function) keeps `M, F, Args`.
            let applies = env.module.name_atom == ATOM_ERLANG
                && f.arity == 3
                && env.atoms.is_some_and(|a| a.eq_str(f.fun_atom, "apply"));
            let registers = if applies {
                Registers::Live(3)
            } else {
                Registers::Hibernated {
                    module: env.module.name_atom,
                    function: f.fun_atom,
                    arity: usize::from(f.arity),
                }
            };
            return Self {
                registers,
                frames,
                words: Vec::new(),
                catches: Vec::new(),
                fallback_mods: Vec::new(),
            };
        }
        if !with_frames {
            return Self {
                registers,
                frames: Vec::new(),
                words: Vec::new(),
                catches: Vec::new(),
                fallback_mods: Vec::new(),
            };
        }
        let mut frames = vec![normal_exit];
        let mut words = Vec::new();
        let mut catches = Vec::new();
        let mut fallback_mods: Vec<(u32, std::sync::Arc<CodeModule>)> = Vec::new();
        if let Some(cold) = env.cold_suspended.as_deref() {
            for act in cold.caller_frames.iter() {
                match act {
                    dreamvm_core_actor::ParkedActivation::Beam(b) => {
                        let chunk_start = words.len();
                        words.extend_from_slice(&b.beam.saved_words);
                        let chunk_end = words.len();
                        if !fallback_mods
                            .iter()
                            .any(|(id, _)| *id == b.beam.active_mod_id)
                        {
                            fallback_mods.push((
                                b.beam.active_mod_id,
                                std::sync::Arc::clone(&b.beam.module),
                            ));
                        }
                        append_catch_slots(
                            env,
                            &b.beam.catch_frames,
                            b.beam.active_mod_id,
                            Some(&b.beam.module),
                            chunk_start,
                            &mut catches,
                        );
                        let top = b.beam.saved_words.len();
                        let mut base = 0;
                        for cf in b.beam.call_frames.iter() {
                            let end = (cf.saved_base as usize).clamp(base, top);
                            frames.push(Frame {
                                site: Site::Code {
                                    mod_id: cf.caller_mod_id,
                                    pc: cf.ret_pc,
                                    return_address: true,
                                },
                                slots: (chunk_start + base)..(chunk_start + end),
                            });
                            base = end;
                        }
                        if let dreamvm_core_actor::CallSiteCompletion::NextInsn { ret_pc } =
                            b.call_site.completion
                        {
                            frames.push(Frame {
                                site: Site::Code {
                                    mod_id: b.call_site.caller_mod_id,
                                    pc: ret_pc,
                                    return_address: true,
                                },
                                slots: (chunk_start + base)..chunk_end,
                            });
                        }
                        let (m, f, a) = b.call_site.callee_mfa;
                        frames.push(Frame {
                            site: Site::Native {
                                mod_atom: m,
                                fun_atom: f,
                                arity: a,
                            },
                            slots: 0..0,
                        });
                    }
                    dreamvm_core_actor::ParkedActivation::Native(n) => {
                        // Avoid duplicating the native frame if an immediately preceding
                        // `ParkedActivation::Beam` already recorded its callee `Site::Native`.
                        let already_pushed = matches!(
                            frames.last().map(|fr| fr.site),
                            Some(Site::Native { mod_atom, fun_atom, arity })
                                if (mod_atom, fun_atom, arity) == n.mfa
                        );
                        if !already_pushed {
                            frames.push(Frame {
                                site: Site::Native {
                                    mod_atom: n.mfa.0,
                                    fun_atom: n.mfa.1,
                                    arity: n.mfa.2,
                                },
                                slots: 0..0,
                            });
                        }
                    }
                }
            }
        }
        if let Some((m, f, a)) = active_native_mfa {
            let already_pushed = matches!(
                frames.last().map(|fr| fr.site),
                Some(Site::Native { mod_atom, fun_atom, arity })
                    if (mod_atom, fun_atom, arity) == (m, f, a)
            );
            if !already_pushed {
                frames.push(Frame {
                    site: Site::Native {
                        mod_atom: m,
                        fun_atom: f,
                        arity: a,
                    },
                    slots: 0..0,
                });
            }
        } else {
            let chunk_start = words.len();
            words.extend_from_slice(env.saved_words);
            let chunk_end = words.len();
            append_catch_slots(
                env,
                env.catch_frames,
                *env.active_mod_id,
                Some(env.module),
                chunk_start,
                &mut catches,
            );
            let top = env.saved_words.len();
            let mut base = 0;
            for cf in env.call_frames.iter() {
                let end = (cf.saved_base as usize).clamp(base, top);
                frames.push(Frame {
                    site: Site::Code {
                        mod_id: cf.caller_mod_id,
                        pc: cf.ret_pc,
                        return_address: true,
                    },
                    slots: (chunk_start + base)..(chunk_start + end),
                });
                base = end;
            }
            frames.push(Frame {
                site: Site::Code {
                    mod_id: *env.active_mod_id,
                    pc,
                    return_address: false,
                },
                slots: (chunk_start + base)..chunk_end,
            });
        }
        Self {
            registers,
            frames,
            words,
            catches,
            fallback_mods,
        }
    }
}

/// How many argument registers a process stopped at `pc` holds live (`rp->arity`).
fn live_registers(module: &CodeModule, pc: u32) -> usize {
    if let Some(f) = module.find_function_by_entry_pc(pc) {
        return usize::from(f.arity);
    }
    let insn_at = |at: usize| module.insns.get(at).copied();
    let Some(insn) = insn_at(pc as usize) else {
        return 0;
    };
    let op = insn.op_byte();
    if op == Opcode::BLoopRec as u8 || op == Opcode::BWait as u8 || op == Opcode::BWaitTimeout as u8
    {
        // Waiting in a receive.
        return 0;
    }
    if let Some(n) = call_arguments(module, insn) {
        // About to run this call, or re-run it.
        return n;
    }
    // Returned to after a call: its result.
    let returned = (pc as usize)
        .checked_sub(1)
        .and_then(insn_at)
        .is_some_and(|prev| call_arguments(module, prev).is_some());
    usize::from(returned)
}

/// The registers a call instruction (or `send`) passes, or `None` for any other
/// instruction.
fn call_arguments(module: &CodeModule, insn: Insn) -> Option<usize> {
    let op = insn.op_byte();
    let arity = usize::from(insn.flags_u8());
    if op == Opcode::BCall as u8 || op == Opcode::BCallOnly as u8 {
        Some(arity)
    } else if op == Opcode::BCallExt as u8 || op == Opcode::BCallExtOnly as u8 {
        let ext = module.ext_calls.get(insn.imm_u32() as usize)?;
        Some(usize::from(ext.arity))
    } else if op == Opcode::BCallFun as u8 {
        Some(arity + 1)
    } else if op == Opcode::BApply as u8 {
        Some(arity + 2)
    } else if op == Opcode::BBeamSend as u8 {
        Some(2)
    } else {
        None
    }
}

/// The `words` slot each active catch's tag occupies. DREAM keeps the catch
/// in a frame record; its slot is the `y` register its handler's `catch_end` or
/// `try_case` names, in the frame that was on top when the catch began.
fn append_catch_slots(
    env: &InterpTurnEnv<'_, '_>,
    catch_frames: &[dreamvm_core_code::CatchFrame],
    fallback_mod_id: u32,
    fallback_mod: Option<&CodeModule>,
    chunk_start: usize,
    slots: &mut Vec<(usize, u32, u32)>,
) {
    for cf in catch_frames.iter() {
        let code = module_by_id(env, cf.mod_id).or_else(|| {
            (cf.mod_id == fallback_mod_id)
                .then_some(fallback_mod)
                .flatten()
        });
        let Some(insn) = code.and_then(|m| m.insns.get(cf.handler_pc as usize).copied()) else {
            continue;
        };
        let op = insn.op_byte();
        if op != Opcode::BCatchEnd as u8 && op != Opcode::BTryCase as u8 {
            continue;
        }
        let y = usize::from(insn.a16());
        if let Some(slot) = (cf.y_stack_depth as usize).checked_sub(1 + y) {
            slots.push((chunk_start + slot, cf.mod_id, cf.handler_pc));
        }
    }
}

fn module_by_id<'code>(env: &InterpTurnEnv<'_, 'code>, mod_id: u32) -> Option<&'code CodeModule> {
    if mod_id == *env.active_mod_id {
        return Some(env.module);
    }
    env.code_server.and_then(|cs| cs.get_by_id(mod_id))
}

/// `[{FrameNo, FunInfo, #{code => Address, slots => [Slot]}}]`, the newest frame
/// first (`erl_debugger_stack_frames_2`).
fn stack_frames(env: &mut InterpTurnEnv<'_, '_>, stop: &Stop, max_size: usize) -> RawWord {
    let atoms = env.atoms.expect("an inspection has an atom table");
    let (code_key, slots_key) = (
        RawWord::atom(atoms.intern("code")),
        RawWord::atom(atoms.intern("slots")),
    );
    // The list, then each frame's parts, stay on `saved_words`, where a collection
    // moves them.
    let base = env.saved_words.len();
    env.saved_words.push(RawWord::nil());
    for (no, frame) in stop.frames.iter().enumerate() {
        let slots = slot_list(env, stop, frame.slots.clone(), max_size);
        env.saved_words.push(slots);
        let info = fun_info(env, stop, frame.site);
        env.saved_words.push(info);
        let code = RawWord::small(code_address(frame.site));
        let slots = env.saved_words[base + 1];
        let map = alloc_flatmap_gc(env, &[(code_key, code), (slots_key, slots)]);
        let info = env.saved_words[base + 2];
        let entry = alloc_tuple_gc(env, &[RawWord::small(no as i64), info, map]);
        env.saved_words.truncate(base + 1);
        let tail = env.saved_words[base];
        env.saved_words[base] = alloc_cons_gc(env, entry, tail);
    }
    let list = env.saved_words[base];
    env.saved_words.truncate(base);
    list
}

/// A frame's slots, `y0` first.
fn slot_list(
    env: &mut InterpTurnEnv<'_, '_>,
    stop: &Stop,
    slots: Range<usize>,
    max_size: usize,
) -> RawWord {
    let base = env.saved_words.len();
    env.saved_words.push(RawWord::nil());
    for slot in slots {
        let term = slot_term(env, stop, slot, max_size);
        let tail = env.saved_words[base];
        env.saved_words[base] = alloc_cons_gc(env, term, tail);
    }
    let list = env.saved_words[base];
    env.saved_words.truncate(base);
    list
}

/// `{catch, FunInfo}` for a catch tag, otherwise the slot's value or its size.
fn slot_term(
    env: &mut InterpTurnEnv<'_, '_>,
    stop: &Stop,
    slot: usize,
    max_size: usize,
) -> RawWord {
    let atoms = env.atoms.expect("an inspection has an atom table");
    if let Some(&(_, mod_id, handler_pc)) = stop.catches.iter().find(|c| c.0 == slot) {
        let info = fun_info(
            env,
            stop,
            Site::Code {
                mod_id,
                pc: handler_pc,
                return_address: false,
            },
        );
        return alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("catch")), info]);
    }
    let value = stop.words[slot];
    value_or_too_large(env, value, max_size)
}

/// `{value, Term}`, or `{too_large, Size}` when `Term` is larger than `max_size`
/// words as OTP lays it out (`make_value_or_too_large_tuple`).
fn value_or_too_large(env: &mut InterpTurnEnv<'_, '_>, value: RawWord, max_size: usize) -> RawWord {
    let atoms = env.atoms.expect("an inspection has an atom table");
    let size = env
        .heap
        .with_heap_mut(|h| {
            dreamvm_core_heap::term_size::dream_term_words(
                h,
                value,
                dreamvm_core_heap::term_size::TermWords::Flat,
                usize::MAX,
            )
        })
        .map_or(0, |(words, _)| words);
    if size <= max_size {
        alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("value")), value])
    } else {
        alloc_tuple_gc(
            env,
            &[
                RawWord::atom(atoms.intern("too_large")),
                RawWord::small(size as i64),
            ],
        )
    }
}

/// `#{function => {M, F, A}, line => Line | undefined}`, or a description of code
/// outside any function (`stack_frame_fun_info`). A return address names its call.
fn fun_info(env: &mut InterpTurnEnv<'_, '_>, stop: &Stop, site: Site) -> RawWord {
    let atoms = env.atoms.expect("an inspection has an atom table");
    let (module, function, arity, line) = match site {
        Site::NormalExit => return RawWord::atom(atoms.intern("<terminate process normally>")),
        Site::Hibernate => (ATOM_ERLANG, atoms.intern("hibernate"), 3, None),
        Site::Native {
            mod_atom,
            fun_atom,
            arity,
        } => (mod_atom, fun_atom, arity, None),
        Site::Code {
            mod_id,
            pc,
            return_address,
        } => {
            let at = if return_address {
                pc.saturating_sub(1)
            } else {
                pc
            };
            let code = module_by_id(env, mod_id).or_else(|| {
                stop.fallback_mods
                    .iter()
                    .find(|(id, _)| *id == mod_id)
                    .map(|(_, m)| m.as_ref())
            });
            let Some(code) = code else {
                return RawWord::atom(atoms.intern("unknown function"));
            };
            let Some(f) = code.function_containing_pc(at) else {
                return RawWord::atom(atoms.intern("unknown function"));
            };
            let line = crate::beam_ops::frame_location(Some(atoms), code, at, f.func_info_pc)
                .map(|(_, line)| line);
            (code.name_atom, f.fun_atom, f.arity, line)
        }
    };
    let mfa = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(module),
            RawWord::atom(function),
            RawWord::small(i64::from(arity)),
        ],
    );
    let line = line.map_or(RawWord::atom(ATOM_UNDEFINED), |l| {
        RawWord::small(i64::from(l))
    });
    alloc_flatmap_gc(
        env,
        &[
            (RawWord::atom(atoms.intern("function")), mfa),
            (RawWord::atom(atoms.intern("line")), line),
        ],
    )
}

/// A frame's `code`: an opaque positive coordinate for its code, distinct for
/// distinct code, where OTP reports the machine address.
fn code_address(site: Site) -> i64 {
    match site {
        Site::NormalExit => 1,
        Site::Hibernate => 2,
        Site::Native {
            mod_atom,
            fun_atom,
            arity,
        } => {
            3 + (((i64::from(mod_atom) << 28) ^ (i64::from(fun_atom) << 8) ^ i64::from(arity))
                & 0x7fff_ffff)
        }
        Site::Code { mod_id, pc, .. } => ((i64::from(mod_id) + 1) << 32) | i64::from(pc),
    }
}
