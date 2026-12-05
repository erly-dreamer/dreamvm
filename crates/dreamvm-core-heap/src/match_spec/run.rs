//! Running a compiled spec: the semantics of `db_prog_match` in OTP's
//! `erl_db_util.c`.
//!
//! A clause runs in three steps. The head is matched against the subject (an
//! detached ETS object or detached trace argument list). Guards run
//! next: a guard that is not `true`, or whose function call fails, makes the
//! clause fail. The body runs last, where a failing function call yields the
//! atom `'EXIT'` for that call and evaluation goes on.
//!
//! Values the code builds live in a scratch area addressed as `SPACE_YOUNG`;
//! the subject and the program's constants keep their own spaces, so a value
//! can point into any of the three. Maps, and `binary_part/2,3` or
//! `{process_dump}` binaries too large for an on-heap binary, are built with the
//! heap's own builders in a private heap and copied into the scratch area;
//! smaller binaries are written to the scratch area directly.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, CLOSURE_FLAG_EXT_FUN,
    CLOSURE_FLAG_NATIVE_FUN, CLOSURE_FLAG_WIRE_FUN, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE,
    HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF,
    HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, HeaderWord, NodeSlot,
    RawWord, SPACE_DETACHED, SPACE_LITERAL, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_TUPLE,
};
use num_bigint::BigInt;
use num_traits::{FromPrimitive, Signed, ToPrimitive, Zero};

use super::compile::{
    Bif, Clause, Expr, FastBody, FastClausePlan, FastGuard, FastOperand, FastVarBinding, Form, Pat,
    Program, ProgramSimdReject, SimdHeadPrefix,
};
use super::lint::Dialect;
use super::{Host, SeqToken, TraceAnswer, TraceChange, TraceFlagItem};
use super::{list_items, list_length};
use crate::bigint::OwnedBigInt;
use crate::cold_resources::ColdRef;
use crate::compare::extract_bitstring;
use crate::ets_full::{
    CmpSrc, DetachedRow, EtsBinVec, EtsColdVec, EtsWordVec, TermSource, copy_heap_to_slab_iter,
    copy_term_source_to_heap, term_cmp_cross, term_eq_exact_cross,
};
use crate::origin_alloc::OriginAlloc;
use crate::region::{HeapErr, HeapMut, RegionOwner, TrackedBinBox, alloc_tracked_bin_box};

/// How much a spec may change the process it runs in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `erlang:match_spec_test/3`: OTP's `DCOMP_FAKE_DESTRUCTIVE` compile.
    Test,
    /// A spec run for ETS or a real trace event.
    Live,
}

/// Why a run stopped before a clause finished.
#[derive(Debug)]
pub(crate) enum Stop {
    /// A guard failed.
    Fail,
    /// The spec does something DREAM cannot do here.
    Unsupported(&'static str),
}

/// Why a function call did not produce a value.
enum Bad {
    Error,
    Unsupported(&'static str),
}

type Eval = Result<RawWord, Stop>;
type Call = Result<RawWord, Bad>;

/// Where a run's built values live.
pub(crate) struct Scratch {
    words: EtsWordVec,
    bins: EtsBinVec,
    /// Custody of the cold handles values copied in from a heap hold.
    cold: EtsColdVec,
}

impl Scratch {
    pub(crate) fn new() -> Self {
        Self {
            words: Vec::new_in(OriginAlloc::new()),
            bins: Vec::new_in(OriginAlloc::new()),
            cold: Vec::new_in(OriginAlloc::new()),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.words.clear();
        self.bins.clear();
        self.cold.clear();
    }

    /// The current extent of each area, for [`Self::truncate`].
    fn mark(&self) -> [usize; 3] {
        [self.words.len(), self.bins.len(), self.cold.len()]
    }

    /// Drops everything added since `mark`.
    fn truncate(&mut self, [words, bins, cold]: [usize; 3]) {
        self.words.truncate(words);
        self.bins.truncate(bins);
        self.cold.truncate(cold);
    }

    fn cons(&mut self, h: RawWord, t: RawWord) -> RawWord {
        let idx = self.words.len();
        self.words.push(h);
        self.words.push(t);
        RawWord::direct(TAG_CONS, SPACE_YOUNG, idx)
    }

    fn tuple(&mut self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        let idx = self.words.len();
        self.words.push(RawWord::tuple_header(elems.len()));
        self.words.extend_from_slice(elems);
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
    }

    fn float(&mut self, f: f64) -> RawWord {
        let idx = self.words.len();
        self.words.push(RawWord::float_header());
        self.words.push(RawWord(f.to_bits()));
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
    }

    /// A binary of at most `ON_HEAP_BIN_LIMIT` bytes, held in the scratch words.
    fn heap_bin(&mut self, bytes: &[u8]) -> RawWord {
        let idx = self.words.len();
        self.words.push(RawWord::heap_bin_header(bytes.len()));
        let start = self.words.len();
        self.words
            .resize(start + bytes.len().div_ceil(8), RawWord(0));
        crate::region::pack_bytes_le_into_slice(&mut self.words[start..], bytes);
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
    }

    fn int(&mut self, n: &OwnedBigInt) -> RawWord {
        n.alloc_in_words(&mut self.words, SPACE_YOUNG)
    }
}

/// The three spaces a run reads: the subject, the constants and the scratch area.
#[derive(Clone, Copy)]
pub(crate) struct EvalSource<'a> {
    pub(crate) row: &'a DetachedRow,
    pub(crate) consts: &'a DetachedRow,
    pub(crate) scratch: &'a Scratch,
}

impl<'a> EvalSource<'a> {
    fn bins(self, word: RawWord) -> Option<&'a EtsBinVec> {
        match word.ptr_space() {
            SPACE_DETACHED => Some(&self.row.shared_bins),
            SPACE_LITERAL => Some(&self.consts.shared_bins),
            SPACE_YOUNG => Some(&self.scratch.bins),
            _ => None,
        }
    }
}

impl<'a> TermSource<'a> for EvalSource<'a> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED).then_some(t)
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        if (raw.0 & TAG_MASK) != expected_ptr_tag {
            return None;
        }
        let idx = raw.ptr_index();
        match raw.ptr_space() {
            SPACE_DETACHED => self.row.words.get(idx..),
            SPACE_LITERAL => self.consts.words.get(idx..),
            SPACE_YOUNG => self.scratch.words.get(idx..),
            _ => None,
        }
    }

    #[inline(always)]
    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.bins(word)?.get(bin_id as usize)?.get(..byte_len)
    }

    fn each_cold_carrier(
        self,
        word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        let cold = match word.ptr_space() {
            SPACE_DETACHED => &self.row.cold_refs,
            SPACE_LITERAL => &self.consts.cold_refs,
            SPACE_YOUNG => &self.scratch.cold,
            _ => return,
        };
        cold.iter()
            .filter(|c| {
                let id = c.id();
                id.slot_idx == slot_idx && id.generation == generation
            })
            .for_each(f);
    }

    fn refc_arc_or_copy(
        self,
        word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let arc = self.bins(word)?.get(bin_id as usize)?;
        if byte_len == arc.len() {
            Some(Arc::clone(arc))
        } else {
            Some(Arc::new(alloc_tracked_bin_box(arc.get(..byte_len)?)))
        }
    }
}

/// What a clause that matched produced.
pub(crate) struct Matched {
    /// The table body's last value; for a trace spec, `true` or the last
    /// `{message, X}` value.
    pub value: RawWord,
    pub return_trace: bool,
    pub exception_trace: bool,
}

/// One run of `program` over `subject`, the root of `row`.
pub(crate) struct Run<'r> {
    pub program: &'r Program,
    pub dialect: Dialect,
    pub mode: Mode,
    pub row: &'r DetachedRow,
    pub atoms: Option<&'r AtomTable>,
    pub host: &'r dyn Host,
    /// The calling process's sequential trace token, its label in `scratch`.
    pub seq_token: Option<SeqToken>,
}

impl Run<'_> {
    /// Runs the clauses in order; `None` when none matched. Values the run
    /// builds are added to `scratch`, which the caller clears between runs.
    pub(crate) fn first_match(
        &self,
        bindings: &mut Vec<RawWord>,
        scratch: &mut Scratch,
    ) -> Result<Option<Matched>, Stop> {
        bindings.resize(self.program.slots, RawWord::NON_VALUE);
        for clause in &self.program.clauses {
            if let Some(prefix) = &clause.simd_prefix
                && !row_matches_simd_prefix(self.row, prefix)
            {
                continue;
            }
            bindings.fill(RawWord::NON_VALUE);
            if !match_pattern(
                &clause.head,
                self.row.root,
                self.row,
                &self.program.consts,
                bindings,
                self.atoms,
            ) {
                continue;
            }
            let mark = scratch.mark();
            let mut state = State {
                run: self,
                bindings,
                scratch,
                catch: false,
                ret: RawWord::atom(ATOM_TRUE),
                return_trace: false,
                exception_trace: false,
            };
            if state.clause(clause)? {
                return Ok(Some(Matched {
                    value: state.ret,
                    return_trace: state.return_trace,
                    exception_trace: state.exception_trace,
                }));
            }
            // Only guards ran, and nothing they built outlives the clause.
            scratch.truncate(mark);
        }
        Ok(None)
    }
}

struct State<'s, 'r> {
    run: &'s Run<'r>,
    bindings: &'s [RawWord],
    scratch: &'s mut Scratch,
    /// In a body, a failing call yields `'EXIT'` instead of failing the clause.
    catch: bool,
    /// What `matchReturn` last stored: the body's value, or a `message` term.
    ret: RawWord,
    return_trace: bool,
    exception_trace: bool,
}

fn boolean(b: bool) -> RawWord {
    RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE })
}

fn as_bool(w: RawWord) -> Option<bool> {
    if w == RawWord::atom(ATOM_TRUE) {
        Some(true)
    } else if w == RawWord::atom(ATOM_FALSE) {
        Some(false)
    } else {
        None
    }
}

/// `'EXIT'`, OTP's `FAIL_TERM`.
fn exit_atom() -> RawWord {
    RawWord::atom(dreamvm_core_word::ATOM_EXIT_UPPER)
}

impl State<'_, '_> {
    fn src(&self) -> EvalSource<'_> {
        EvalSource {
            row: self.run.row,
            consts: &self.run.program.consts,
            scratch: self.scratch,
        }
    }

    /// Guards and body of a clause whose head matched. `Ok(false)`: a guard failed.
    fn clause(&mut self, clause: &Clause) -> Result<bool, Stop> {
        for guard in &clause.guards {
            match self.eval(guard) {
                Ok(v) if v == RawWord::atom(ATOM_TRUE) => {}
                Ok(_) | Err(Stop::Fail) => return Ok(false),
                Err(unsupported) => return Err(unsupported),
            }
        }
        self.catch = true;
        for (i, expr) in clause.body.iter().enumerate() {
            let value = self.eval(expr)?;
            if self.run.dialect == Dialect::Table && i + 1 == clause.body.len() {
                self.ret = value;
            }
        }
        Ok(true)
    }

    /// What a failing function call stands for here.
    fn failed(&self) -> Eval {
        if self.catch {
            Ok(exit_atom())
        } else {
            Err(Stop::Fail)
        }
    }

    fn settle(&self, call: Call) -> Eval {
        match call {
            Ok(v) => Ok(v),
            Err(Bad::Error) => self.failed(),
            Err(Bad::Unsupported(what)) => Err(Stop::Unsupported(what)),
        }
    }

    /// Evaluates `exprs` last to first, as the compiled code does, and returns
    /// the values in their own order.
    fn eval_reversed(&mut self, exprs: &[Expr]) -> Result<Vec<RawWord>, Stop> {
        let mut values = vec![RawWord::nil(); exprs.len()];
        for (slot, e) in values.iter_mut().zip(exprs).rev() {
            *slot = self.eval(e)?;
        }
        Ok(values)
    }

    fn eval(&mut self, expr: &Expr) -> Eval {
        match expr {
            Expr::Var(slot) => match self.bindings.get(*slot as usize) {
                Some(&w) if !w.is_non_value() => Ok(w),
                _ => self.failed(),
            },
            Expr::WholeRow => Ok(self.run.row.root),
            Expr::AllBindings => {
                let mut list = RawWord::nil();
                for &word in self
                    .bindings
                    .iter()
                    .rev()
                    .filter(|word| !word.is_non_value())
                {
                    list = self.scratch.cons(word, list);
                }
                Ok(list)
            }
            Expr::Const(w) => Ok(*w),
            Expr::Tuple(elems) => {
                let values = self.eval_reversed(elems)?;
                Ok(self.scratch.tuple(&values))
            }
            Expr::List(items, tail) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    values.push(self.eval(item)?);
                }
                let mut list = self.eval(tail)?;
                for &v in values.iter().rev() {
                    list = self.scratch.cons(v, list);
                }
                Ok(list)
            }
            Expr::Map { flat, pairs } => self.map(*flat, pairs),
            Expr::And(args) | Expr::Or(args) => {
                let is_and = matches!(expr, Expr::And(_));
                let values = self.eval_reversed(args)?;
                let mut result = is_and;
                for v in values {
                    match as_bool(v) {
                        Some(true) if !is_and => result = true,
                        Some(false) if is_and => result = false,
                        Some(_) => {}
                        None => return self.failed(),
                    }
                }
                Ok(boolean(result))
            }
            Expr::AndAlso(args) | Expr::OrElse(args) => {
                let short_circuit = matches!(expr, Expr::OrElse(_));
                let Some((last, init)) = args.split_last() else {
                    return self.failed();
                };
                for e in init {
                    let v = self.eval(e)?;
                    match as_bool(v) {
                        Some(b) if b == short_circuit => return Ok(v),
                        Some(_) => {}
                        None => return self.failed(),
                    }
                }
                self.eval(last)
            }
            Expr::Call(bif, args) => {
                // `Bif::lookup` admits no guard BIF of more than three arguments.
                let mut values = [RawWord::nil(); 3];
                debug_assert!(args.len() <= values.len());
                for (slot, e) in values.iter_mut().zip(args).rev() {
                    *slot = self.eval(e)?;
                }
                let result = self.bif(*bif, &values[..args.len()]);
                self.settle(result)
            }
            Expr::Form(form, args) => {
                let result = self.form(*form, args);
                match result {
                    // A live run cannot stop on a form DREAM cannot perform: the
                    // form fails as a call would, and the rest of the body runs.
                    Err(Stop::Unsupported(_)) if self.run.mode == Mode::Live => self.failed(),
                    other => other,
                }
            }
        }
    }

    /// A map from evaluated keys and values; a later pair replaces an earlier one
    /// with the same key.
    fn map(&mut self, flat: bool, pairs: &[(Expr, Expr)]) -> Eval {
        let mut keys = vec![RawWord::nil(); pairs.len()];
        let mut values = vec![RawWord::nil(); pairs.len()];
        if flat {
            for (slot, (_, v)) in values.iter_mut().zip(pairs).rev() {
                *slot = self.eval(v)?;
            }
            for (slot, (k, _)) in keys.iter_mut().zip(pairs).rev() {
                *slot = self.eval(k)?;
            }
        } else {
            for (i, (k, v)) in pairs.iter().enumerate().rev() {
                keys[i] = self.eval(k)?;
                values[i] = self.eval(v)?;
            }
        }
        let operands: Vec<RawWord> = keys.into_iter().chain(values).collect();
        let n = pairs.len();
        let atoms = self.run.atoms;
        self.build(&operands, |heap, ops| {
            let mut map = crate::flatmap::alloc_flatmap_pairs_raw(heap, &[])?;
            for i in 0..n {
                map = crate::hamt::map_put_raw(heap, atoms, map, ops[i], ops[n + i])?;
            }
            Ok(map)
        })
        .map_err(|_| Stop::Unsupported("a map too large to build"))
    }

    /// Builds a value from `operands` with the heap's builders, in a private heap,
    /// and copies it into the scratch area.
    fn build(
        &mut self,
        operands: &[RawWord],
        f: impl FnOnce(&mut HeapMut<'_>, &[RawWord]) -> Result<RawWord, HeapErr>,
    ) -> Result<RawWord, HeapErr> {
        let mut heap = RegionOwner::with_capacity(1024, 0);
        let row = self.run.row;
        let consts = &self.run.program.consts;
        let scratch = &mut *self.scratch;
        let (result, _) = heap
            .with_heap_mut(|h| {
                let copied: Vec<RawWord> = {
                    let src = EvalSource {
                        row,
                        consts,
                        scratch: &*scratch,
                    };
                    operands
                        .iter()
                        .map(|&w| copy_term_source_to_heap(src, w, h))
                        .collect()
                };
                let built = f(h, &copied)?;
                // The memo is keyed by source word, so it belongs to this heap alone.
                copy_heap_to_slab_iter(
                    h,
                    built,
                    SPACE_YOUNG,
                    &mut scratch.words,
                    &mut scratch.bins,
                    &mut scratch.cold,
                    &mut HashMap::new(),
                )
            })
            .ok_or(HeapErr::SystemLimit)?;
        result
    }

    fn order(&self, a: RawWord, b: RawWord) -> Ordering {
        if ((a.0 | b.0) & TAG_MASK) == 0 {
            return (a.0 as i64).cmp(&(b.0 as i64));
        }
        let src = self.src();
        if a.0 == b.0 && src.ptr_tag(a).is_none() {
            return Ordering::Equal;
        }
        match self.run.atoms {
            Some(tbl) => tbl.with_read_slice(|slice| {
                let res = |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
                term_cmp_cross(src, a, src, b, false, Some(&res), Some(tbl))
            }),
            None => term_cmp_cross(src, a, src, b, false, None, None),
        }
    }

    fn exact_eq(&self, a: RawWord, b: RawWord) -> bool {
        let src = self.src();
        term_eq_exact_cross(src, a, src, b, self.run.atoms)
    }

    // --- Special forms -------------------------------------------------------

    fn form(&mut self, form: Form, args: &[Expr]) -> Eval {
        let live = self.run.mode == Mode::Live;
        match form {
            Form::SelfPid => Ok(self.run.host.self_pid()),
            Form::Message => {
                let v = self.eval(&args[0])?;
                self.ret = v;
                Ok(boolean(true))
            }
            Form::ReturnTrace => {
                self.return_trace = true;
                Ok(boolean(true))
            }
            Form::ExceptionTrace => {
                self.exception_trace = true;
                Ok(boolean(true))
            }
            Form::IsSeqTrace => Ok(boolean(self.run.seq_token.is_some())),
            Form::GetSeqToken => match self.run.seq_token {
                None => Ok(RawWord::nil()),
                Some(_) => Err(Stop::Unsupported("{get_seq_token} with an active token")),
            },
            Form::SetSeqToken => {
                let values = self.eval_reversed(args)?;
                if live {
                    return Err(Stop::Unsupported("{set_seq_token, _, _} in a trace event"));
                }
                let info = self.seq_trace_fake(values[0]);
                self.settle(info)
            }
            Form::Display => {
                let v = self.eval(&args[0])?;
                if let Some(atoms) = self.run.atoms {
                    let mut text = crate::term_printer::render_term(
                        self.src(),
                        atoms,
                        None,
                        v,
                        i64::from(i32::MAX),
                        Some(100_000),
                    )
                    .unwrap_or_default();
                    text.push(b'\n');
                    self.run.host.display(&text);
                }
                Ok(boolean(true))
            }
            // `matchSilent`: `true` or `false` asks the host to set the session's
            // silent flag; any other value changes nothing. The action is `true`
            // whatever the host answers, and the `match_spec_test/3` host ignores it.
            Form::Silent => {
                let v = self.eval(&args[0])?;
                let on = match v.as_atom() {
                    Some(ATOM_TRUE) => Some(true),
                    Some(ATOM_FALSE) => Some(false),
                    _ => None,
                };
                if let Some(on) = on {
                    let _ = self.run.host.change_trace(TraceChange::Silent(on));
                }
                Ok(boolean(true))
            }
            Form::Caller => Ok(match self.run.host.caller() {
                Some((module, function, arity)) => self.scratch.tuple(&[
                    RawWord::atom(module),
                    RawWord::atom(function),
                    RawWord::small(i64::from(arity)),
                ]),
                None => RawWord::atom(ATOM_UNDEFINED),
            }),
            Form::CallerLine => match self.run.host.caller() {
                None => Ok(RawWord::atom(ATOM_UNDEFINED)),
                Some(_) => Err(Stop::Unsupported("{caller_line}")),
            },
            Form::ProcessDump => {
                let bytes = self
                    .run
                    .host
                    .process_dump()
                    .ok_or(Stop::Unsupported("{process_dump}"))?;
                if bytes.len() <= crate::binary::ON_HEAP_BIN_LIMIT {
                    Ok(self.scratch.heap_bin(bytes))
                } else {
                    let bytes = bytes.to_vec();
                    let built = self
                        .build(&[], |heap, _| {
                            Ok(crate::binary::alloc_binary_raw(heap, &bytes))
                        })
                        .map_err(|_| Bad::Error);
                    self.settle(built)
                }
            }
            Form::CurrentStacktrace => Err(Stop::Unsupported("{current_stacktrace}")),
            // `matchEnableTrace` and friends: an unknown flag is `FAIL_TERM`, the
            // atom `'EXIT'`, before any process is looked up or changed.
            Form::EnableTrace | Form::DisableTrace => {
                let values = self.eval_reversed(args)?;
                let Some(flag) = values
                    .last()
                    .and_then(|w| w.as_atom())
                    .filter(|&id| self.is_trace_flag(id))
                else {
                    return Ok(exit_atom());
                };
                let tracee = (values.len() == 2).then(|| values[0]);
                self.trace_change(TraceChange::Flag {
                    enable: matches!(form, Form::EnableTrace),
                    tracee,
                    flag,
                })
            }
            // `matchTrace2` and `matchTrace3`: either flag list failing
            // `erts_trace_flags` is `FAIL_TERM`.
            Form::Trace => {
                let values = self.eval_reversed(args)?;
                let n = values.len();
                let (Some(disable), Some(enable)) = (
                    self.trace_flag_items(values[n - 2]),
                    self.trace_flag_items(values[n - 1]),
                ) else {
                    return Ok(exit_atom());
                };
                let tracee = (n == 3).then(|| values[0]);
                self.trace_change(TraceChange::Trace {
                    tracee,
                    disable: &disable,
                    enable: &enable,
                })
            }
        }
    }

    /// Asks the host for a trace-flag change and turns its answer into the action's
    /// value.
    fn trace_change(&mut self, change: TraceChange<'_>) -> Eval {
        match self.run.host.change_trace(change) {
            TraceAnswer::Value(changed) => Ok(boolean(changed)),
            TraceAnswer::Fail => Ok(exit_atom()),
            TraceAnswer::Unsupported => {
                Err(Stop::Unsupported("changing trace flags from a match spec"))
            }
        }
    }

    fn is_trace_flag(&self, atom: u32) -> bool {
        self.run
            .atoms
            .and_then(|atoms| atoms.resolve(atom))
            .is_some_and(|f| TRACE_FLAGS.contains(&f.as_str()))
    }

    /// `erts_trace_flags` over a flag list: flag names and tracer tuples, or `None`
    /// for anything else, `cpu_timestamp` included, which a match spec may not set.
    fn trace_flag_items(&self, list: RawWord) -> Option<Vec<TraceFlagItem>> {
        let (items, tail) = list_items(self.src(), list);
        if !tail.is_nil() {
            return None;
        }
        let atoms = self.run.atoms?;
        let tracer = atoms.lookup("tracer");
        let erl_tracer = atoms.lookup("erl_tracer");
        let target = |w: RawWord| (w.as_pid().is_some() || w.as_port().is_some()).then_some(w);
        items
            .into_iter()
            .map(|item| match item.as_atom() {
                Some(id) => self.is_trace_flag(id).then_some(TraceFlagItem::Flag(id)),
                None => match *self.tuple_elems(item)? {
                    [tag, to] if Some(tag) == tracer.map(RawWord::atom) => {
                        target(to).map(TraceFlagItem::Tracer)
                    }
                    [tag, module, to]
                        if Some(tag) == tracer.map(RawWord::atom)
                            && Some(module) == erl_tracer.map(RawWord::atom) =>
                    {
                        target(to).map(TraceFlagItem::Tracer)
                    }
                    _ => None,
                },
            })
            .collect()
    }

    /// `{set_seq_token, Item, _}` under `DCOMP_FAKE_DESTRUCTIVE`: `seq_trace_fake`
    /// returns `erl_seq_trace_info(Item)` whole. It means to unwrap the `{Item, Value}`
    /// pair, but compares the tuple's header word with 2, which never holds.
    fn seq_trace_fake(&mut self, item: RawWord) -> Call {
        let name = item
            .as_atom()
            .and_then(|id| self.run.atoms?.resolve(id))
            .ok_or(Bad::Error)?;
        const FLAGS: [&str; 6] = [
            "send",
            "receive",
            "print",
            "timestamp",
            "monotonic_timestamp",
            "strict_monotonic_timestamp",
        ];
        let value = match &self.run.seq_token {
            None => match name.as_str() {
                "spawn" => boolean(false),
                n if FLAGS.contains(&n) => boolean(false),
                "label" | "serial" => return Ok(RawWord::nil()),
                _ => return Err(Bad::Error),
            },
            Some(token) => match name.as_str() {
                n if FLAGS.contains(&n) => boolean(token.flags.contains(&n)),
                "label" => token.label,
                "serial" => {
                    let (last, serial) = (token.last_count, token.serial);
                    let last = self.scratch.int(&OwnedBigInt::from_i64(last));
                    let serial = self.scratch.int(&OwnedBigInt::from_i64(serial));
                    self.scratch.tuple(&[last, serial])
                }
                _ => return Err(Bad::Error),
            },
        };
        Ok(self.scratch.tuple(&[item, value]))
    }

    // --- Guard BIFs ----------------------------------------------------------

    fn int(&self, w: RawWord) -> Option<OwnedBigInt> {
        OwnedBigInt::from_compare_source(CmpSrc(self.src()), w)
    }

    fn float_of(&self, w: RawWord) -> Option<f64> {
        let tail = self.src().object_tail(w, TAG_BOXED)?;
        ((tail.first()?.0 & HDR_SUBTAG_MASK) == HDR_FLOAT).then(|| f64::from_bits(tail[1].0))
    }

    /// A number as a float, for the float arithmetic.
    fn as_float(&self, w: RawWord) -> Result<f64, Bad> {
        if let Some(f) = self.float_of(w) {
            return Ok(f);
        }
        self.int(w)
            .and_then(|n| n.to_f64())
            .filter(|f| f.is_finite())
            .ok_or(Bad::Error)
    }

    fn finite(&mut self, f: f64) -> Call {
        if f.is_finite() {
            Ok(self.scratch.float(f))
        } else {
            Err(Bad::Error)
        }
    }

    fn header(&self, w: RawWord) -> Option<u64> {
        Some(self.src().object_tail(w, TAG_BOXED)?.first()?.0)
    }

    /// The kind of an identifier: a pid, port or reference, local or not.
    fn id_kind(&self, w: RawWord) -> Option<IdKind> {
        if w.as_pid().is_some() {
            return Some(IdKind::Pid);
        }
        if w.as_port().is_some() {
            return Some(IdKind::Port);
        }
        let hdr = self.header(w)?;
        match hdr & HDR_SUBTAG_MASK {
            HDR_LOCAL_REF | HDR_COLD_HANDLE => Some(IdKind::Ref),
            HDR_EXTERNAL_ID => match HeaderWord(hdr).flags() & 0b11 {
                crate::etf_wire::EXT_KIND_PID => Some(IdKind::Pid),
                crate::etf_wire::EXT_KIND_PORT => Some(IdKind::Port),
                _ => Some(IdKind::Ref),
            },
            _ => None,
        }
    }

    /// `node/1`: this node, or the node of an identifier that is not local.
    fn node_of(&self, w: RawWord) -> Call {
        let kind = self.id_kind(w).ok_or(Bad::Error)?;
        let src = self.src();
        let Some(tail) = src.object_tail(w, TAG_BOXED).filter(|tail| {
            tail.first()
                .is_some_and(|hdr| hdr.0 & HDR_SUBTAG_MASK == HDR_EXTERNAL_ID)
        }) else {
            return Ok(RawWord::atom(self.run.host.node()));
        };
        let slot = if kind == IdKind::Ref {
            dreamvm_core_word::erly_bridge::external_ref_parts(tail)
                .ok_or(Bad::Error)?
                .0
        } else {
            NodeSlot(RawWord::header_payload(tail[0].0) as u32)
        };
        let node = self
            .run
            .host
            .remote_node(slot.0)
            .or_else(|| {
                let atoms = self.run.atoms?;
                let (name, _) = atoms.node_table()?.resolve(slot)?;
                atoms.lookup(&name)
            })
            .ok_or(Bad::Error)?;
        Ok(RawWord::atom(node))
    }

    /// The elements of the tuple `w`, read in place.
    fn tuple_elems(&self, w: RawWord) -> Option<&[RawWord]> {
        if w.0 == RawWord::EMPTY_TUPLE.0 {
            return Some(&[]);
        }
        let tail = self.src().object_tail(w, TAG_TUPLE)?;
        let hdr = tail.first()?.0;
        if hdr & HDR_SUBTAG_MASK != HDR_TUPLE {
            return None;
        }
        tail.get(1..=RawWord::header_payload(hdr))
    }

    fn is_integer(&self, w: RawWord) -> bool {
        w.as_small().is_some()
            || self
                .header(w)
                .is_some_and(|h| h & HDR_SUBTAG_MASK == HDR_BIG_INT)
    }

    fn is_map(&self, w: RawWord) -> bool {
        self.header(w)
            .is_some_and(|h| matches!(h & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
    }

    /// The length of a bitstring, in bits.
    fn bit_len(&self, w: RawWord) -> Option<usize> {
        let hdr = self.header(w)?;
        if !matches!(
            hdr & HDR_SUBTAG_MASK,
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN
        ) {
            return None;
        }
        Some(extract_bitstring(CmpSrc(self.src()), w)?.bit_len)
    }

    fn bif(&mut self, bif: Bif, args: &[RawWord]) -> Call {
        let x = args.first().copied().unwrap_or(RawWord::nil());
        let y = args.get(1).copied().unwrap_or(RawWord::nil());
        match bif {
            Bif::IsAtom => Ok(boolean(x.as_atom().is_some())),
            Bif::IsFloat => Ok(boolean(self.float_of(x).is_some())),
            Bif::IsInteger => Ok(boolean(self.is_integer(x))),
            Bif::IsIntegerRange => {
                let (Some(lo), Some(hi)) = (self.int(y), self.int(args[2])) else {
                    return Err(Bad::Error);
                };
                Ok(boolean(self.int(x).is_some_and(|n| {
                    lo.cmp_val(&n) != Ordering::Greater && n.cmp_val(&hi) != Ordering::Greater
                })))
            }
            Bif::IsList => Ok(boolean(
                x.is_nil() || self.src().ptr_tag(x) == Some(TAG_CONS),
            )),
            Bif::IsNumber => Ok(boolean(self.is_integer(x) || self.float_of(x).is_some())),
            Bif::IsPid => Ok(boolean(self.id_kind(x) == Some(IdKind::Pid))),
            Bif::IsPort => Ok(boolean(self.id_kind(x) == Some(IdKind::Port))),
            Bif::IsReference => Ok(boolean(self.id_kind(x) == Some(IdKind::Ref))),
            Bif::IsTuple => Ok(boolean(self.tuple_elems(x).is_some())),
            Bif::IsMap => Ok(boolean(self.is_map(x))),
            Bif::IsBinary => Ok(boolean(self.bit_len(x).is_some_and(|b| b % 8 == 0))),
            Bif::IsBitstring => Ok(boolean(self.bit_len(x).is_some())),
            Bif::IsBoolean => Ok(boolean(as_bool(x).is_some())),
            Bif::IsFunction => Ok(boolean(self.is_fun(x))),
            Bif::IsFunctionArity => {
                // The table guard is `erlang:is_function/2`: a non-integer or
                // negative arity fails the call at any size, a positive bignum
                // or out-of-range small arity is simply false, and a fun
                // decides by its own arity.
                if !self.int(y).is_some_and(|n| !n.neg) {
                    return Err(Bad::Error);
                }
                let Some(expected) = y.as_small() else {
                    // A bignum can never equal a fun's arity (0..=255).
                    return Ok(boolean(false));
                };
                if !(0..=255).contains(&expected) {
                    return Ok(boolean(false));
                }
                if !self.is_fun(x) {
                    return Ok(boolean(false));
                }
                let arity = self
                    .fun_arity(x)
                    .ok_or(Bad::Unsupported("is_function/2 without fun table"))?;
                Ok(boolean(arity == expected))
            }
            Bif::IsRecord => self.is_record(x, y, args[2]),
            Bif::Abs => {
                if let Some(n) = self.int(x) {
                    let abs = OwnedBigInt::normalized(false, n.limbs);
                    return Ok(self.scratch.int(&abs));
                }
                let f = self.float_of(x).ok_or(Bad::Error)?;
                Ok(self.scratch.float(if f <= 0.0 { f.abs() } else { f }))
            }
            Bif::Element => {
                let elems = self.tuple_elems(y).ok_or(Bad::Error)?;
                let index = x.as_small().ok_or(Bad::Error)?;
                usize::try_from(index)
                    .ok()
                    .filter(|i| (1..=elems.len()).contains(i))
                    .map(|i| elems[i - 1])
                    .ok_or(Bad::Error)
            }
            Bif::Hd | Bif::Tl => {
                let cell = self
                    .src()
                    .object_tail(x, TAG_CONS)
                    .and_then(|c| c.get(..2))
                    .ok_or(Bad::Error)?;
                Ok(if bif == Bif::Hd { cell[0] } else { cell[1] })
            }
            Bif::Length => {
                let (len, tail) = list_length(self.src(), x);
                if tail.is_nil() {
                    Ok(RawWord::small(len as i64))
                } else {
                    Err(Bad::Error)
                }
            }
            Bif::Max => Ok(if self.order(x, y) == Ordering::Less {
                y
            } else {
                x
            }),
            Bif::Min => Ok(if self.order(x, y) == Ordering::Greater {
                y
            } else {
                x
            }),
            Bif::Node => Ok(RawWord::atom(self.run.host.node())),
            Bif::NodeOf => self.node_of(x),
            Bif::Round | Bif::Trunc | Bif::Floor | Bif::Ceil => {
                if self.int(x).is_some() {
                    return Ok(x);
                }
                let f = self.float_of(x).ok_or(Bad::Error)?;
                let rounded = match bif {
                    Bif::Round => f.round(),
                    Bif::Trunc => f.trunc(),
                    Bif::Floor => f.floor(),
                    _ => f.ceil(),
                };
                let n = BigInt::from_f64(rounded).ok_or(Bad::Error)?;
                Ok(self.scratch.int(&OwnedBigInt::from_num(&n)))
            }
            Bif::Float => {
                if self.float_of(x).is_some() {
                    return Ok(x);
                }
                let n = self.int(x).ok_or(Bad::Error)?;
                let f = n.to_f64().filter(|f| f.is_finite()).ok_or(Bad::Error)?;
                Ok(self.scratch.float(f))
            }
            Bif::Size | Bif::TupleSize => {
                if let Some(elems) = self.tuple_elems(x) {
                    return Ok(RawWord::small(elems.len() as i64));
                }
                // Whole bytes only, unlike `byte_size/1`.
                match self.bit_len(x) {
                    Some(bits) if bif == Bif::Size => Ok(RawWord::small((bits / 8) as i64)),
                    _ => Err(Bad::Error),
                }
            }
            Bif::ByteSize => self
                .bit_len(x)
                .map(|bits| RawWord::small(bits.div_ceil(8) as i64))
                .ok_or(Bad::Error),
            Bif::BitSize => self
                .bit_len(x)
                .map(|bits| RawWord::small(bits as i64))
                .ok_or(Bad::Error),
            Bif::MapSize => {
                let Some(tail) = self.src().object_tail(x, TAG_BOXED) else {
                    return Err(Bad::Error);
                };
                let Some(&hdr) = tail.first() else {
                    return Err(Bad::Error);
                };
                let len = match hdr.0 & HDR_SUBTAG_MASK {
                    HDR_FLATMAP => RawWord::header_payload(hdr.0),
                    HDR_HAMT_NODE => crate::hamt::hamt_head_size(tail).ok_or(Bad::Error)?,
                    _ => return Err(Bad::Error),
                };
                Ok(RawWord::small(len as i64))
            }
            Bif::MapGet => {
                if !self.is_map(y) {
                    return Err(Bad::Error);
                }
                let src = self.src();
                crate::ets_full::map_lookup_exact(src, y, src, x, self.run.atoms).ok_or(Bad::Error)
            }
            Bif::IsMapKey => {
                if !self.is_map(y) {
                    return Err(Bad::Error);
                }
                let src = self.src();
                Ok(boolean(
                    crate::ets_full::map_lookup_exact(src, y, src, x, self.run.atoms).is_some(),
                ))
            }
            Bif::BinaryPart => {
                let (start, len) = if args.len() == 2 {
                    match self.tuple_elems(y) {
                        Some(&[start, len]) => (start, len),
                        _ => return Err(Bad::Error),
                    }
                } else {
                    (y, args[2])
                };
                self.binary_part(x, start, len)
            }
            Bif::Plus => {
                if self.int(x).is_some() || self.float_of(x).is_some() {
                    Ok(x)
                } else {
                    Err(Bad::Error)
                }
            }
            Bif::Negate => {
                if let Some(n) = self.int(x) {
                    return Ok(self.scratch.int(&n.neg_val()));
                }
                let f = self.float_of(x).ok_or(Bad::Error)?;
                Ok(self.scratch.float(-f))
            }
            Bif::Add | Bif::Sub | Bif::Mul => {
                if let (Some(a), Some(b)) = (self.int(x), self.int(y)) {
                    let n = match bif {
                        Bif::Add => a.add_signed(&b),
                        Bif::Sub => a.sub_signed(&b),
                        _ => a.mul_signed(&b),
                    }
                    .map_err(|_| Bad::Error)?;
                    return Ok(self.scratch.int(&n));
                }
                let (a, b) = (self.as_float(x)?, self.as_float(y)?);
                self.finite(match bif {
                    Bif::Add => a + b,
                    Bif::Sub => a - b,
                    _ => a * b,
                })
            }
            Bif::FloatDiv => {
                let (a, b) = (self.as_float(x)?, self.as_float(y)?);
                self.finite(if b == 0.0 { f64::NAN } else { a / b })
            }
            Bif::Div | Bif::Rem => {
                let (a, b) = (
                    self.int(x).ok_or(Bad::Error)?,
                    self.int(y).ok_or(Bad::Error)?,
                );
                let (q, r) = a.div_rem_signed(&b).ok_or(Bad::Error)?;
                Ok(self.scratch.int(if bif == Bif::Div { &q } else { &r }))
            }
            Bif::Band | Bif::Bor | Bif::Bxor => {
                let (a, b) = (
                    self.int(x).ok_or(Bad::Error)?,
                    self.int(y).ok_or(Bad::Error)?,
                );
                let op = match bif {
                    Bif::Band => crate::bigint::BitOp::And,
                    Bif::Bor => crate::bigint::BitOp::Or,
                    _ => crate::bigint::BitOp::Xor,
                };
                let n = a.bitwise_op(&b, op).map_err(|_| Bad::Error)?;
                Ok(self.scratch.int(&n))
            }
            Bif::Bnot => {
                let n = self.int(x).ok_or(Bad::Error)?;
                let n = n.bnot_val().map_err(|_| Bad::Error)?;
                Ok(self.scratch.int(&n))
            }
            Bif::Bsl | Bif::Bsr => {
                let (a, b) = (
                    self.int(x).ok_or(Bad::Error)?,
                    self.int(y).ok_or(Bad::Error)?,
                );
                let n = shift_int(bif == Bif::Bsl, &a.to_num(), &b.to_num())?;
                Ok(self.scratch.int(&OwnedBigInt::from_num(&n)))
            }
            Bif::Gt => Ok(boolean(self.order(x, y) == Ordering::Greater)),
            Bif::Ge => Ok(boolean(self.order(x, y) != Ordering::Less)),
            Bif::Lt => Ok(boolean(self.order(x, y) == Ordering::Less)),
            Bif::Le => Ok(boolean(self.order(x, y) != Ordering::Greater)),
            Bif::Eq => Ok(boolean(self.order(x, y) == Ordering::Equal)),
            Bif::Ne => Ok(boolean(self.order(x, y) != Ordering::Equal)),
            Bif::ExactEq => Ok(boolean(self.exact_eq(x, y))),
            Bif::ExactNe => Ok(boolean(!self.exact_eq(x, y))),
            Bif::Not => as_bool(x).map(|b| boolean(!b)).ok_or(Bad::Error),
            Bif::Xor => match (as_bool(x), as_bool(y)) {
                (Some(a), Some(b)) => Ok(boolean(a != b)),
                _ => Err(Bad::Error),
            },
            // The match-spec host does not reach the node's trace control word
            // (which `erlang:system_flag/2` and `erlang:system_info/1` keep), so
            // `get_tcw` reads `0` and `set_tcw` only validates its argument. This
            // is a recorded parity gap.
            Bif::GetTcw => Ok(RawWord::small(0)),
            Bif::SetTcw => match self.int(x).map(|n| n.to_num().to_u32()) {
                Some(Some(_)) => Ok(RawWord::small(0)),
                _ => Err(Bad::Error),
            },
        }
    }

    fn is_fun(&self, w: RawWord) -> bool {
        self.header(w)
            .is_some_and(|h| h & HDR_SUBTAG_MASK == HDR_CLOSURE)
    }

    /// The arity of a fun: external, native, and wire funs carry it directly;
    /// local funs resolve their arity through the attached [`FunIdentityTable`].
    fn fun_arity(&self, w: RawWord) -> Option<i64> {
        let hdr = self.header(w)?;
        if hdr & HDR_SUBTAG_MASK != HDR_CLOSURE {
            return None;
        }
        let flags = ((hdr >> 7) & 0xFF) as u8;
        let tail = self.src().object_tail(w, TAG_BOXED)?;
        if flags & CLOSURE_FLAG_EXT_FUN != 0 {
            tail.get(2)?.as_small()
        } else if flags & CLOSURE_FLAG_NATIVE_FUN != 0 {
            Some((tail.get(1)?.0 & 0xFF) as i64)
        } else if flags & CLOSURE_FLAG_WIRE_FUN != 0 {
            tail.get(2)?.as_small().map(|m0| (m0 >> 32) & 0xFF)
        } else {
            dreamvm_core_word::local_fun_entry(tail, self.run.atoms.and_then(AtomTable::fun_table))
                .and_then(|e| e.arity)
                .map(i64::from)
        }
    }

    fn is_record(&self, x: RawWord, tag: RawWord, size: RawWord) -> Call {
        let tag_atom = tag.as_atom().ok_or(Bad::Error)?;
        if let Some(name) = size.as_atom() {
            let descriptor = (u64::from(tag_atom) << 32) | u64::from(name);
            return Ok(boolean(matches!(
                self.src().object_tail(x, TAG_BOXED),
                Some([header, names, ..])
                    if header.0 & HDR_SUBTAG_MASK == HDR_NATIVE_REC && names.0 == descriptor
            )));
        }
        let size = size.as_small().ok_or(Bad::Error)?;
        Ok(boolean(self.tuple_elems(x).is_some_and(|elems| {
            elems.len() as i64 == size && elems.first() == Some(&tag)
        })))
    }

    /// `erts_binary_part`: `Start` is a non-negative position, `Len` may be negative
    /// to count backwards from `Start`.
    fn binary_part(&mut self, bin: RawWord, start: RawWord, len: RawWord) -> Call {
        let slice = extract_bitstring(CmpSrc(self.src()), bin)
            .filter(|slice| slice.bit_len % 8 == 0)
            .ok_or(Bad::Error)?;
        let start = self
            .int(start)
            .and_then(|n| n.to_num().to_u64())
            .ok_or(Bad::Error)?;
        let len = self
            .int(len)
            .and_then(|n| n.to_num().to_i64())
            .ok_or(Bad::Error)?;
        let (from, count) = if len < 0 {
            let back = len.unsigned_abs();
            (start.checked_sub(back).ok_or(Bad::Error)?, back)
        } else {
            (start, len.unsigned_abs())
        };
        let end = from.checked_add(count).ok_or(Bad::Error)?;
        if end > (slice.bit_len / 8) as u64 {
            return Err(Bad::Error);
        }
        let bytes: Vec<u8> = if slice.bit_offset % 8 == 0 {
            let base = slice.bit_offset / 8;
            (base + from as usize..base + end as usize)
                .map(|i| slice.byte_at(i))
                .collect()
        } else {
            (from as usize..end as usize)
                .map(|i| (slice.read_bits_msb(i * 8, 8) >> 56) as u8)
                .collect()
        };
        if bytes.len() <= crate::binary::ON_HEAP_BIN_LIMIT {
            return Ok(self.scratch.heap_bin(&bytes));
        }
        self.build(&[], |heap, _| {
            Ok(crate::binary::alloc_binary_raw(heap, &bytes))
        })
        .map_err(|_| Bad::Error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdKind {
    Pid,
    Port,
    Ref,
}

/// The flags `erts_trace_flag2bit` in `erl_bif_trace.c` knows.
const TRACE_FLAGS: &[&str] = &[
    "timestamp",
    "strict_monotonic_timestamp",
    "monotonic_timestamp",
    "all",
    "send",
    "receive",
    "set_on_spawn",
    "procs",
    "set_on_first_spawn",
    "set_on_link",
    "set_on_first_link",
    "running",
    "exiting",
    "garbage_collection",
    "call",
    "arity",
    "return_to",
    "silent",
    "scheduler_id",
    "running_ports",
    "running_procs",
    "ports",
];

/// Most bits a match-spec `bsl` produces. A larger result fails the call: the
/// guard fails, or a body expression yields `'EXIT'`.
const MAX_SHIFT_BITS: u64 = 1 << 26;

/// `bsl` and `bsr`: a negative shift goes the other way, and zero shifted any
/// distance is zero.
fn shift_int(left: bool, a: &BigInt, shift: &BigInt) -> Result<BigInt, Bad> {
    if a.is_zero() {
        return Ok(BigInt::zero());
    }
    let Some(mut n) = shift.to_i64() else {
        // Too large for a shift: a right shift of any size leaves only the sign.
        let right = shift.is_negative() == left;
        return if right {
            Ok(if a.is_negative() {
                BigInt::from(-1)
            } else {
                BigInt::zero()
            })
        } else {
            Err(Bad::Error)
        };
    };
    if !left {
        n = n.checked_neg().ok_or(Bad::Error)?;
    }
    if n >= 0 {
        let bits = a.bits().saturating_add(n.unsigned_abs());
        if bits > MAX_SHIFT_BITS {
            return Err(Bad::Error);
        }
        Ok(a << n.unsigned_abs())
    } else {
        Ok(a >> n.unsigned_abs())
    }
}

/// Matches `pat` against `val` in `row`, binding variables into `bindings`.
fn match_pattern(
    pat: &Pat,
    val: RawWord,
    row: &DetachedRow,
    consts: &DetachedRow,
    bindings: &mut [RawWord],
    atoms: Option<&AtomTable>,
) -> bool {
    let mut stack: Vec<(&Pat, RawWord)> = Vec::new();
    let mut cur_pat = pat;
    let mut cur_val = val;
    loop {
        let matched = match cur_pat {
            Pat::Wildcard => true,
            Pat::Nil => cur_val.is_nil(),
            Pat::Var(v) => {
                let slot = &mut bindings[*v as usize];
                if slot.is_non_value() {
                    *slot = cur_val;
                    true
                } else {
                    term_eq_exact_cross(row, *slot, row, cur_val, atoms)
                }
            }
            Pat::Literal(lit) => term_eq_exact_cross(consts, *lit, row, cur_val, atoms),
            Pat::Tuple(pats) => {
                if pats.is_empty() {
                    cur_val.0 == RawWord::EMPTY_TUPLE.0
                } else if (cur_val.0 & TAG_MASK) != TAG_TUPLE {
                    false
                } else {
                    let Some(tail) = row.words.get(cur_val.ptr_index()..) else {
                        return false;
                    };
                    let Some(&hdr) = tail.first() else {
                        return false;
                    };
                    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
                        || RawWord::header_payload(hdr.0) != pats.len()
                    {
                        return false;
                    }
                    let Some(elems) = tail.get(1..1 + pats.len()) else {
                        return false;
                    };
                    for (p, &v) in pats.iter().zip(elems.iter()).rev() {
                        stack.push((p, v));
                    }
                    true
                }
            }
            Pat::List(pats, tp) => {
                let mut heads = Vec::with_capacity(pats.len());
                let mut rest = cur_val;
                for _ in pats {
                    if (rest.0 & TAG_MASK) != TAG_CONS {
                        return false;
                    }
                    let idx = rest.ptr_index();
                    let Some(pair) = row.words.get(idx..idx + 2) else {
                        return false;
                    };
                    heads.push(pair[0]);
                    rest = pair[1];
                }
                stack.push((tp, rest));
                for (p, &v) in pats.iter().zip(&heads).rev() {
                    stack.push((p, v));
                }
                true
            }
            Pat::Map(pairs) => {
                let is_map = row
                    .object_tail(cur_val, TAG_BOXED)
                    .and_then(|t| t.first())
                    .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE));
                is_map
                    && pairs.iter().rev().all(|(key, p)| {
                        match crate::ets_full::map_lookup_exact(row, cur_val, consts, *key, atoms) {
                            Some(v) => {
                                stack.push((p, v));
                                true
                            }
                            None => false,
                        }
                    })
            }
        };
        if !matched {
            return false;
        }
        match stack.pop() {
            Some((np, nv)) => {
                cur_pat = np;
                cur_val = nv;
            }
            None => return true,
        }
    }
}

/// Copies `value` out of a run into `heap`.
pub(crate) fn copy_out(
    row: &DetachedRow,
    program: &Program,
    scratch: &Scratch,
    value: RawWord,
    heap: &mut HeapMut<'_>,
) -> RawWord {
    let src = EvalSource {
        row,
        consts: &program.consts,
        scratch,
    };
    copy_term_source_to_heap(src, value, heap)
}

/// Copies a tuple or binding list from the source that owns its projected terms.
pub(super) fn materialize_projection<'a>(
    src: impl TermSource<'a>,
    values: &mut [RawWord],
    tuple: bool,
    heap: &mut HeapMut<'_>,
) -> RawWord {
    if tuple {
        if values.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        for value in values.iter_mut() {
            *value = copy_term_source_to_heap(src, *value, heap);
        }
        heap.alloc_tuple(values)
    } else {
        let mut list = RawWord::nil();
        for &value in values.iter().rev().filter(|word| !word.is_non_value()) {
            let copied = copy_term_source_to_heap(src, value, heap);
            list = heap.alloc_cons(copied, list);
        }
        list
    }
}

/// Copies a heap word into the scratch area, for a value the host hands a run.
pub(crate) fn copy_in(
    heap: &mut HeapMut<'_>,
    scratch: &mut Scratch,
    w: RawWord,
) -> Result<RawWord, HeapErr> {
    if !w.is_direct_ptr() && w.as_overflow_ref().is_none() {
        return Ok(w);
    }
    copy_heap_to_slab_iter(
        heap,
        w,
        SPACE_YOUNG,
        &mut scratch.words,
        &mut scratch.bins,
        &mut scratch.cold,
        &mut HashMap::new(),
    )
}

// ============================================================================
// Structured / Safe-SIMD Fast Path (`select_count`, `select_delete`, `select`)
// ============================================================================

const FAST_MAX_SLOTS: usize = 16;

/// Tests masked tuple words in groups of four, then checks the remainder.
#[inline(always)]
fn tuple_head_matches_fast(words: &[RawWord], expected: &[u64], mask: &[u64]) -> bool {
    debug_assert_eq!(words.len(), expected.len());
    debug_assert_eq!(words.len(), mask.len());
    let (w_quads, w_rem4) = words.as_chunks::<4>();
    let (e_quads, e_rem4) = expected.as_chunks::<4>();
    let (m_quads, m_rem4) = mask.as_chunks::<4>();
    for ((&[w0, w1, w2, w3], &[e0, e1, e2, e3]), &[m0, m1, m2, m3]) in
        w_quads.iter().zip(e_quads.iter()).zip(m_quads.iter())
    {
        let d01 = ((w0.0 ^ e0) & m0) | ((w1.0 ^ e1) & m1);
        let d23 = ((w2.0 ^ e2) & m2) | ((w3.0 ^ e3) & m3);
        if (d01 | d23) != 0 {
            return false;
        }
    }
    let (w_pairs, w_rem) = w_rem4.as_chunks::<2>();
    let (e_pairs, e_rem) = e_rem4.as_chunks::<2>();
    let (m_pairs, m_rem) = m_rem4.as_chunks::<2>();
    for ((&[w0, w1], &[e0, e1]), &[m0, m1]) in
        w_pairs.iter().zip(e_pairs.iter()).zip(m_pairs.iter())
    {
        if (((w0.0 ^ e0) & m0) | ((w1.0 ^ e1) & m1)) != 0 {
            return false;
        }
    }
    if let ([w_last], [e_last], [m_last]) = (w_rem, e_rem, m_rem)
        && ((w_last.0 ^ *e_last) & *m_last) != 0
    {
        return false;
    }
    true
}

/// Fast `#![forbid(unsafe_code)]` `[RawWord]::as_chunks::<4>()` tuple-header, arity-bitmask, and
/// key/tag pre-filter rejecting non-matching ETS rows before per-clause `ScanState` setup.
#[inline(always)]
pub(crate) fn row_matches_simd_reject(row: &DetachedRow, rej: &ProgramSimdReject) -> bool {
    if (row.root.0 & TAG_MASK) != TAG_TUPLE || row.root.ptr_space() != SPACE_DETACHED {
        return false;
    }
    let idx = row.root.ptr_index();
    let Some(words) = row.words.get(idx..) else {
        return false;
    };
    if words.len() < rej.min_words {
        return false;
    }
    let hdr = words[0].0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return false;
    }
    let arity = RawWord::header_payload(hdr);
    if arity == 0 || arity >= 64 || ((rej.arity_bits >> arity) & 1) == 0 {
        return false;
    }
    if let ([[w0, w1, w2, w3], ..], _) = words.as_chunks::<4>() {
        let ce = rej.common_expected4;
        let cm = rej.common_mask4;
        let d01 = ((w0.0 ^ ce[0]) & cm[0]) | ((w1.0 ^ ce[1]) & cm[1]);
        let d23 = ((w2.0 ^ ce[2]) & cm[2]) | ((w3.0 ^ ce[3]) & cm[3]);
        return (d01 | d23) == 0;
    }
    let n = rej.min_words.min(3);
    for i in 0..n {
        if ((words[i].0 ^ rej.common_expected4[i]) & rej.common_mask4[i]) != 0 {
            return false;
        }
    }
    true
}

/// Per-clause `#![forbid(unsafe_code)]` `[RawWord]::as_chunks::<4>()` tuple prefix check.
#[inline(always)]
pub(crate) fn row_matches_simd_prefix(row: &DetachedRow, prefix: &SimdHeadPrefix) -> bool {
    if (row.root.0 & TAG_MASK) != TAG_TUPLE || row.root.ptr_space() != SPACE_DETACHED {
        return false;
    }
    let idx = row.root.ptr_index();
    let need = prefix.expected.len();
    let Some(words) = row.words.get(idx..idx + need) else {
        return false;
    };
    tuple_head_matches_fast(words, &prefix.expected, &prefix.mask)
}

#[inline(always)]
fn match_fast_tuple_head(
    prefix: &SimdHeadPrefix,
    vars: &[FastVarBinding],
    row: &DetachedRow,
    bindings: &mut [RawWord; FAST_MAX_SLOTS],
    atoms: Option<&AtomTable>,
) -> bool {
    if (row.root.0 & TAG_MASK) != TAG_TUPLE || row.root.ptr_space() != SPACE_DETACHED {
        return false;
    }
    let idx = row.root.ptr_index();
    let need = prefix.expected.len();
    let Some(words) = row.words.get(idx..idx + need) else {
        return false;
    };
    if !tuple_head_matches_fast(words, &prefix.expected, &prefix.mask) {
        return false;
    }
    for b in vars {
        let Some(&val) = words.get(b.elem_offset as usize) else {
            return false;
        };
        let Some(slot) = bindings.get_mut(b.slot as usize) else {
            return false;
        };
        if !b.repeat {
            *slot = val;
        } else if (*slot != val || val.is_direct_ptr())
            && !term_eq_exact_cross(row, *slot, row, val, atoms)
        {
            return false;
        }
    }
    true
}

/// The plan builder numbers fast variables below the program's slot count, which
/// [`match_fast_clause`] keeps within `FAST_MAX_SLOTS`.
#[inline(always)]
fn resolve_fast_op(op: FastOperand, bindings: &[RawWord; FAST_MAX_SLOTS]) -> RawWord {
    match op {
        FastOperand::Var(s) => bindings[s as usize],
        FastOperand::Const(w) => w,
    }
}

#[derive(Clone, Copy)]
struct RowAndConsts<'a> {
    row: &'a DetachedRow,
    consts: &'a DetachedRow,
}

impl<'a> TermSource<'a> for RowAndConsts<'a> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED).then_some(t)
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        if (raw.0 & TAG_MASK) != expected_ptr_tag {
            return None;
        }
        let idx = raw.ptr_index();
        match raw.ptr_space() {
            SPACE_DETACHED => self.row.words.get(idx..),
            SPACE_LITERAL => self.consts.words.get(idx..),
            _ => None,
        }
    }

    #[inline(always)]
    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        let bins = match word.ptr_space() {
            SPACE_DETACHED => &self.row.shared_bins,
            SPACE_LITERAL => &self.consts.shared_bins,
            _ => return None,
        };
        bins.get(bin_id as usize)?.get(..byte_len)
    }

    fn each_cold_carrier(
        self,
        word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        let cold = match word.ptr_space() {
            SPACE_DETACHED => &self.row.cold_refs,
            SPACE_LITERAL => &self.consts.cold_refs,
            _ => return,
        };
        cold.iter()
            .filter(|c| {
                let id = c.id();
                id.slot_idx == slot_idx && id.generation == generation
            })
            .for_each(f);
    }

    fn refc_arc_or_copy(
        self,
        word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let bins = match word.ptr_space() {
            SPACE_DETACHED => &self.row.shared_bins,
            SPACE_LITERAL => &self.consts.shared_bins,
            _ => return None,
        };
        let arc = bins.get(bin_id as usize)?;
        if byte_len == arc.len() {
            Some(Arc::clone(arc))
        } else {
            Some(Arc::new(alloc_tracked_bin_box(arc.get(..byte_len)?)))
        }
    }
}

#[inline]
fn eval_fast_guard(
    g: &FastGuard,
    row: &DetachedRow,
    consts: &DetachedRow,
    bindings: &[RawWord; FAST_MAX_SLOTS],
    atoms: Option<&AtomTable>,
) -> bool {
    match g {
        FastGuard::Cmp { op, lhs, rhs } => {
            let a = resolve_fast_op(*lhs, bindings);
            let b = resolve_fast_op(*rhs, bindings);
            if ((a.0 | b.0) & TAG_MASK) == 0 {
                let ia = a.0 as i64;
                let ib = b.0 as i64;
                return match op {
                    Bif::Gt => ia > ib,
                    Bif::Ge => ia >= ib,
                    Bif::Lt => ia < ib,
                    Bif::Le => ia <= ib,
                    Bif::ExactEq | Bif::Eq => ia == ib,
                    Bif::ExactNe | Bif::Ne => ia != ib,
                    _ => false,
                };
            }
            if matches!(op, Bif::ExactEq | Bif::ExactNe) {
                let eq = if !a.is_direct_ptr() && !b.is_direct_ptr() {
                    a.0 == b.0
                } else {
                    let src = RowAndConsts { row, consts };
                    term_eq_exact_cross(src, a, src, b, atoms)
                };
                return if *op == Bif::ExactEq { eq } else { !eq };
            }
            let src = RowAndConsts { row, consts };
            let ord = match atoms {
                Some(tbl) => tbl.with_read_slice(|slice| {
                    let res = |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
                    term_cmp_cross(src, a, src, b, false, Some(&res), Some(tbl))
                }),
                None => term_cmp_cross(src, a, src, b, false, None, None),
            };
            match op {
                Bif::Gt => ord == Ordering::Greater,
                Bif::Ge => ord != Ordering::Less,
                Bif::Lt => ord == Ordering::Less,
                Bif::Le => ord != Ordering::Greater,
                Bif::Eq => ord == Ordering::Equal,
                Bif::Ne => ord != Ordering::Equal,
                _ => false,
            }
        }
        FastGuard::IsType { op, arg } => {
            let x = resolve_fast_op(*arg, bindings);
            let src = RowAndConsts { row, consts };
            match op {
                Bif::IsAtom => x.as_atom().is_some(),
                Bif::IsBoolean => x == RawWord::atom(ATOM_TRUE) || x == RawWord::atom(ATOM_FALSE),
                Bif::IsInteger => {
                    x.as_small().is_some()
                        || src
                            .object_tail(x, TAG_BOXED)
                            .and_then(|t| t.first())
                            .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_BIG_INT)
                }
                Bif::IsFloat => src
                    .object_tail(x, TAG_BOXED)
                    .and_then(|t| t.first())
                    .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_FLOAT),
                Bif::IsNumber => {
                    x.as_small().is_some()
                        || src
                            .object_tail(x, TAG_BOXED)
                            .and_then(|t| t.first())
                            .is_some_and(|h| {
                                matches!(h.0 & HDR_SUBTAG_MASK, HDR_BIG_INT | HDR_FLOAT)
                            })
                }
                Bif::IsList => x.is_nil() || (x.0 & TAG_MASK) == TAG_CONS,
                Bif::IsPid => {
                    x.as_pid().is_some()
                        || src
                            .object_tail(x, TAG_BOXED)
                            .and_then(|t| t.first())
                            .is_some_and(|h| {
                                (h.0 & HDR_SUBTAG_MASK) == HDR_EXTERNAL_ID
                                    && (HeaderWord(h.0).flags() & 0b11)
                                        == crate::etf_wire::EXT_KIND_PID
                            })
                }
                Bif::IsPort => {
                    x.as_port().is_some()
                        || src
                            .object_tail(x, TAG_BOXED)
                            .and_then(|t| t.first())
                            .is_some_and(|h| {
                                (h.0 & HDR_SUBTAG_MASK) == HDR_EXTERNAL_ID
                                    && (HeaderWord(h.0).flags() & 0b11)
                                        == crate::etf_wire::EXT_KIND_PORT
                            })
                }
                Bif::IsTuple => {
                    x.0 == RawWord::EMPTY_TUPLE.0
                        || src
                            .object_tail(x, TAG_TUPLE)
                            .and_then(|t| t.first())
                            .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_TUPLE)
                }
                Bif::IsMap => src
                    .object_tail(x, TAG_BOXED)
                    .and_then(|t| t.first())
                    .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE)),
                Bif::IsBinary => src
                    .object_tail(x, TAG_BOXED)
                    .and_then(|t| t.first())
                    .is_some_and(|h| {
                        matches!(
                            h.0 & HDR_SUBTAG_MASK,
                            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN
                        ) && extract_bitstring(CmpSrc(src), x).is_some_and(|bs| bs.bit_len % 8 == 0)
                    }),
                _ => false,
            }
        }
        FastGuard::Not(inner) => !eval_fast_guard(inner, row, consts, bindings, atoms),
        FastGuard::AndAlso(items) => items
            .iter()
            .all(|item| eval_fast_guard(item, row, consts, bindings, atoms)),
        FastGuard::OrElse(items) => items
            .iter()
            .any(|item| eval_fast_guard(item, row, consts, bindings, atoms)),
    }
}

#[inline]
fn match_fast_clause<'a>(
    program: &'a Program,
    row: &DetachedRow,
    bindings: &mut [RawWord; FAST_MAX_SLOTS],
    atoms: Option<&AtomTable>,
) -> Option<Option<&'a FastClausePlan>> {
    if program.slots > FAST_MAX_SLOTS {
        return None;
    }
    for clause in &program.clauses {
        let plan = clause.fast.as_ref()?;
        bindings[..program.slots].fill(RawWord::NON_VALUE);
        if !match_fast_tuple_head(
            clause.simd_prefix.as_ref()?,
            &plan.bindings,
            row,
            bindings,
            atoms,
        ) {
            continue;
        }
        if plan
            .guards
            .iter()
            .all(|g| eval_fast_guard(g, row, &program.consts, bindings, atoms))
        {
            return Some(Some(plan));
        }
    }
    Some(None)
}

/// Structured predicate for `ets:select_count/2` and `ets:select_delete/2`.
#[inline]
pub(crate) fn try_fast_matches_true(
    program: &Program,
    row: &DetachedRow,
    atoms: Option<&AtomTable>,
) -> Option<bool> {
    let mut bindings = [RawWord::NON_VALUE; FAST_MAX_SLOTS];
    let Some(plan) = match_fast_clause(program, row, &mut bindings, atoms)? else {
        return Some(false);
    };
    let is_true = match &plan.body {
        FastBody::True => true,
        FastBody::Const(w) => *w == RawWord::atom(ATOM_TRUE),
        FastBody::Var(s) => bindings[*s as usize] == RawWord::atom(ATOM_TRUE),
        FastBody::WholeRow | FastBody::AllBindings | FastBody::FlatTuple(_) => false,
    };
    Some(is_true)
}

/// Structured result materializer for `ets:select/2` and `ets:match_object/2`.
#[inline]
pub(crate) fn try_fast_eval_to_heap(
    program: &Program,
    row: &DetachedRow,
    atoms: Option<&AtomTable>,
    heap: &mut HeapMut<'_>,
) -> Option<Option<RawWord>> {
    let mut bindings = [RawWord::NON_VALUE; FAST_MAX_SLOTS];
    let Some(plan) = match_fast_clause(program, row, &mut bindings, atoms)? else {
        return Some(None);
    };
    let src = RowAndConsts {
        row,
        consts: &program.consts,
    };
    let out = match &plan.body {
        FastBody::True => RawWord::atom(ATOM_TRUE),
        FastBody::Const(w) => *w,
        FastBody::WholeRow => {
            if row.root.0 == RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0).0
                && row.shared_bins.is_empty()
                && row.cold_refs.is_empty()
            {
                let words = row.words.as_slice();
                if words
                    .get(1..)
                    .is_some_and(|elems| elems.iter().all(|w| !w.is_direct_ptr()))
                {
                    let top = heap.young_top;
                    if let Some(end) = top.checked_add(words.len())
                        && let Some(dst) = heap.young.get_mut(top..end)
                    {
                        dst.copy_from_slice(words);
                        heap.young_top = end;
                        return Some(Some(RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)));
                    }
                }
            }
            copy_term_source_to_heap(row, row.root, heap)
        }
        FastBody::Var(s) => copy_term_source_to_heap(src, bindings[*s as usize], heap),
        FastBody::AllBindings => {
            materialize_projection(src, &mut bindings[..program.slots], false, heap)
        }
        FastBody::FlatTuple(elems) => {
            let mut values = [RawWord::nil(); 16];
            for (slot, op) in values.iter_mut().zip(elems) {
                *slot = resolve_fast_op(*op, &bindings);
            }
            materialize_projection(src, &mut values[..elems.len()], true, heap)
        }
    };
    Some(Some(out))
}

#[cfg(test)]
mod tests {
    use super::super::{CompiledMatchSpec, LocalProcess, ScanState};
    use super::*;
    use crate::region::RegionOwner;

    #[test]
    fn a_clause_whose_guard_fails_releases_what_the_guard_built() {
        let atoms = AtomTable::new();
        let var = RawWord::atom(atoms.intern("$1"));
        let host = LocalProcess {
            self_pid: RawWord::NIL,
            node: 0,
        };
        RegionOwner::with_capacity(256, 0)
            .with_heap_mut(|heap| {
                // [{'$1', [{'==', {{'$1'}}, x}], [x]}, {'$1', [], [true]}]
                let x = RawWord::atom(atoms.intern("x"));
                let built = heap.alloc_tuple(&[var]);
                let escaped = heap.alloc_tuple(&[built]);
                let eq = heap.alloc_tuple(&[RawWord::atom(atoms.intern("==")), escaped, x]);
                let guards = heap.alloc_cons(eq, RawWord::NIL);
                let body = heap.alloc_cons(x, RawWord::NIL);
                let first = heap.alloc_tuple(&[var, guards, body]);
                let body = heap.alloc_cons(RawWord::atom(ATOM_TRUE), RawWord::NIL);
                let second = heap.alloc_tuple(&[var, RawWord::NIL, body]);
                let tail = heap.alloc_cons(second, RawWord::NIL);
                let source = heap.alloc_cons(first, tail);
                let spec = CompiledMatchSpec::compile_from_heap(heap, &atoms, source).unwrap();
                let row = DetachedRow::from_heap_mut(heap, RawWord::small(5)).unwrap();
                let mut state = ScanState::new();
                let matched = spec.run_row(&row, &mut state, Some(&atoms), &host).unwrap();
                assert_eq!(matched.value, RawWord::atom(ATOM_TRUE));
                assert_eq!(state.scratch.mark(), [0, 0, 0]);
            })
            .unwrap();
    }
}
