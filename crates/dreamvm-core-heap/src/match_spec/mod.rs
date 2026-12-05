//! Match specifications: OTP's compiler checks, the compiled program and its
//! evaluator, for ETS (`Table`) and tracing (`Trace`) alike.
//!
//! [`lint`] ports the compiler's checks and messages from OTP's
//! `erl_db_util.c` and reads the spec where it sits in the process heap.
//! [`CompiledMatchSpec`] and [`CompiledTraceMatchSpec`] compile a spec that
//! passed them. Table specs borrow detached ETS rows. Trace evaluation first
//! detaches the event's arguments. [`test()`] is `erlang:match_spec_test/3`.

mod bif;
mod compile;
pub mod lint;
mod run;

use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, HDR_FLOAT, HDR_SUBTAG_MASK, RawWord, SPACE_DETACHED,
    SPACE_LITERAL, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_TUPLE,
};

pub use lint::{Dialect, LintError, Permissions};

use crate::ets_full::{DetachedRow, TermSource, copy_term_source_to_heap};
use crate::region::{HeapErr, HeapMut};
use compile::{Bif, Clause, Expr, Pat, Program};
use run::{Matched, Mode, Run, Scratch, Stop};

/// Maximum number of distinct variable slots across all clauses of a native spec.
pub const MS_JIT_MAX_SLOTS: usize = 32;
/// Native `MatchSpec` return status: row did not match any clause.
pub const MS_JIT_NO_MATCH: u64 = 0;
/// Native `MatchSpec` return status: row matched and body evaluated to `true`.
pub const MS_JIT_MATCH_TRUE: u64 = 1;
/// Native `MatchSpec` return status: row matched and body evaluated to `'$_'` (`WholeRow`).
pub const MS_JIT_MATCH_WHOLE_ROW: u64 = 2;
/// Native `MatchSpec` return status: row matched and body wrote a single `RawWord` into `out_slots[0]`.
pub const MS_JIT_MATCH_WORD: u64 = 3;
/// Native `MatchSpec` return status low byte: `'$$'` (`AllBindings`), `(slot_count << 8) | 4`.
pub const MS_JIT_MATCH_ALL_BINDINGS: u64 = 4;
/// Native `MatchSpec` return status low byte: flat tuple `{{E1..Ek}}`, `(arity << 8) | 5`.
pub const MS_JIT_MATCH_TUPLE: u64 = 5;
/// Native `MatchSpec` return status: continue with the Rust evaluators.
pub const MS_JIT_FALLBACK_INTERP: u64 = u64::MAX;
/// Row-evaluation threshold at which ad-hoc `ets:select` / `ets:select_count` specs lazily JIT-compile.
pub const MATCH_SPEC_JIT_HOT_THRESHOLD: u64 = 64;
const MS_JIT_MAX_DEPTH: usize = 64;

/// Layer-clean native accelerator for a [`CompiledMatchSpec`], implemented in `dreamvm-core-jit`
/// behind `SafeArtifactLoader` (`SAFE_SIG_MATCH_SPEC`).
pub trait CompiledMatchSpecAccel: Send + Sync {
    /// Evaluates `(root, row_words)` and returns an `MS_JIT_*` status code, populating `out_slots`
    /// for projected word, binding or tuple bodies. Each projected term must be
    /// an immediate or a term borrowed from the detached row. Only an all-bindings
    /// projection may leave an unbound slot. Return [`MS_JIT_FALLBACK_INTERP`] to
    /// try the structured evaluator and then the general interpreter. A failed
    /// body projection must fall back so the interpreter can produce `'EXIT'`
    /// inside the matching clause.
    fn eval_row(
        &self,
        root: RawWord,
        row_words: &[RawWord],
        out_slots: &mut [RawWord; MS_JIT_MAX_SLOTS],
    ) -> u64;
}

/// Callback registered by `dreamvm-core-jit` to compile [`CompiledMatchSpec`] instances to native code.
pub type MatchSpecJitCompilerFn = fn(&CompiledMatchSpec) -> Option<Arc<dyn CompiledMatchSpecAccel>>;

static MATCH_SPEC_JIT_COMPILER: OnceLock<MatchSpecJitCompilerFn> = OnceLock::new();

/// Registers the first VM-wide `MatchSpec` native compiler hook.
pub fn register_match_spec_jit_compiler(f: MatchSpecJitCompilerFn) {
    let _ = MATCH_SPEC_JIT_COMPILER.set(f);
}

/// Read-only `CompiledMatchSpec` IR exported for Cranelift native compilation in `dreamvm-core-jit`.
#[derive(Clone, Debug)]
pub struct MsIrSpec {
    pub slots: usize,
    pub clauses: Vec<MsIrClause>,
}

/// One clause in [`MsIrSpec`].
#[derive(Clone, Debug)]
pub struct MsIrClause {
    pub head: MsIrPat,
    pub guards: Vec<MsIrGuard>,
    pub body: MsIrBody,
}

/// Head pattern IR for native `MatchSpec` lowering.
#[derive(Clone, Debug)]
pub enum MsIrPat {
    Wildcard,
    Var(u16),
    Nil,
    Imm(RawWord),
    BoxedFloat(u64),
    CompoundTagFallback(u64),
    Tuple(Vec<MsIrPat>),
    Cons(Box<MsIrPat>, Box<MsIrPat>),
}

/// Scalar/projected operand IR for native `MatchSpec` guards and bodies.
#[derive(Clone, Debug)]
pub enum MsIrOperand {
    Var(u16),
    Imm(RawWord),
    ConstFloat(f64),
    WholeRow,
    TupleElem1Based {
        tuple: Box<MsIrOperand>,
        index_1based: usize,
    },
}

/// Relational comparison operator in [`MsIrGuard::Cmp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsIrCmpOp {
    Lt,
    Le,
    Gt,
    Ge,
    ExactEq,
    ExactNe,
    Eq,
    Ne,
}

/// Type-test operator in [`MsIrGuard::IsType`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsIrTypeOp {
    IsInteger,
    IsAtom,
    IsTuple,
    IsBinary,
    IsBitstring,
    IsMap,
    IsList,
    IsFloat,
    IsNumber,
    IsBoolean,
    IsPid,
    IsPort,
}

/// Guard expression IR for native `MatchSpec` lowering.
#[derive(Clone, Debug)]
pub enum MsIrGuard {
    BoolConst(bool),
    OperandBool(MsIrOperand),
    Cmp {
        op: MsIrCmpOp,
        lhs: MsIrOperand,
        rhs: MsIrOperand,
    },
    IsType {
        op: MsIrTypeOp,
        arg: MsIrOperand,
    },
    Not(Box<MsIrGuard>),
    AndAlso(Vec<MsIrGuard>),
    OrElse(Vec<MsIrGuard>),
    And(Vec<MsIrGuard>),
    Or(Vec<MsIrGuard>),
    FallbackInterp,
}

/// Body projection IR for native `MatchSpec` lowering.
#[derive(Clone, Debug)]
pub enum MsIrBody {
    True,
    WholeRow,
    Operand(MsIrOperand),
    AllBindings,
    FlatTuple(Vec<MsIrOperand>),
    FallbackInterp,
}

/// Process context and trace actions for a match spec.
pub trait Host {
    /// `self()`.
    fn self_pid(&self) -> RawWord;
    /// Atom of this node's name, as `node()` answers.
    fn node(&self) -> u32;
    /// Atom of the name of the node in `slot` of the node table, for `node/1`
    /// of an identifier that is not local. When omitted, evaluation uses the
    /// node table attached to its atom table, if available.
    fn remote_node(&self, _slot: u32) -> Option<u32> {
        None
    }
    /// Sequential trace token projection. The default exposes no active token.
    /// Test evaluation can query the projection without changing trace state.
    fn seq_token(&self) -> Option<SeqToken> {
        None
    }
    /// Receives a display line. Hosts may suppress
    /// output, as the default does. If rendering is refused, the evaluator
    /// supplies a blank line. Without atom names it skips rendering and output.
    /// All three paths return `true`.
    fn display(&self, _text: &[u8]) {}
    /// `{caller}`: module, function and arity of the traced call's caller.
    fn caller(&self) -> Option<(u32, u32, u32)> {
        None
    }
    /// `{process_dump}`: UTF-8 stack dump of the traced process (`db_prog_match`),
    /// or `None` when the host cannot render one (`match_spec_test/3` raises `notsup`).
    fn process_dump(&self) -> Option<&[u8]> {
        None
    }
    /// Makes a trace-flag change in the trace session the spec runs for, as
    /// `db_prog_match` does.
    fn change_trace(&self, _change: TraceChange<'_>) -> TraceAnswer {
        TraceAnswer::Unsupported
    }
}

/// A host's answer to a [`TraceChange`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceAnswer {
    /// The action's value: whether anything changed.
    Value(bool),
    /// OTP's `FAIL_TERM`, the atom `'EXIT'`.
    Fail,
    /// The host cannot change trace flags; `match_spec_test/3` raises `notsup`.
    Unsupported,
}

/// An item of a `{trace, Disable, Enable}` flag list, as `erts_trace_flags` reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceFlagItem {
    /// A flag name `erts_trace_flag2bit` knows.
    Flag(u32),
    /// `{tracer, PidOrPort}`, or `{tracer, erl_tracer, PidOrPort}`, which sends to that
    /// process or port the same way.
    Tracer(RawWord),
}

/// A trace-flag change a match specification makes.
#[derive(Clone, Copy, Debug)]
pub enum TraceChange<'a> {
    /// `{enable_trace, [Tracee,] Flag}` or `{disable_trace, [Tracee,] Flag}`.
    Flag {
        enable: bool,
        tracee: Option<RawWord>,
        flag: u32,
    },
    /// `{trace, [Tracee,] Disable, Enable}`.
    Trace {
        tracee: Option<RawWord>,
        disable: &'a [TraceFlagItem],
        enable: &'a [TraceFlagItem],
    },
    /// `{silent, true}` or `{silent, false}`.
    Silent(bool),
}

/// The parts of a sequential trace token a match spec reads.
#[derive(Clone, Debug)]
pub struct SeqToken {
    /// The label, a word of the heap the spec runs with.
    pub label: RawWord,
    pub last_count: i64,
    pub serial: i64,
    /// Names of the trace flags that are on.
    pub flags: Vec<&'static str>,
}

/// A process that only has an identity: enough for ETS specs.
pub struct LocalProcess {
    pub self_pid: RawWord,
    /// Atom of this node's name.
    pub node: u32,
}

impl Host for LocalProcess {
    fn self_pid(&self) -> RawWord {
        self.self_pid
    }

    fn node(&self) -> u32 {
        self.node
    }
}

/// A compiled `ets`/`dets` match specification.
pub struct CompiledMatchSpec {
    program: Program,
    eval_count: AtomicU64,
    accel: OnceLock<Option<Arc<dyn CompiledMatchSpecAccel>>>,
}

/// Per-scan evaluation state of a [`CompiledMatchSpec`]: one bindings buffer,
/// reset for each clause, and the scratch area for built values.
pub struct ScanState {
    bindings: Vec<RawWord>,
    scratch: Scratch,
}

impl ScanState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            bindings: Vec::new(),
            scratch: Scratch::new(),
        }
    }
}

impl Default for ScanState {
    fn default() -> Self {
        Self::new()
    }
}

/// A row a table spec matched: the value its body produced, in the scan's
/// scratch area until the next row runs.
pub struct RowMatch {
    value: RawWord,
}

impl CompiledMatchSpec {
    fn from_program(program: Program) -> Self {
        Self {
            program,
            eval_count: AtomicU64::new(0),
            accel: OnceLock::new(),
        }
    }

    /// Compiles an OTP match spec `[{Head, [Guard...], [Body...]}]` from `heap`.
    ///
    /// # Errors
    /// `BadArg` for rejected syntax or duplicate normalized map keys.
    /// `SystemLimit` when the input term nests too deep or atom admission fails.
    pub fn compile_from_heap(
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        spec: RawWord,
    ) -> Result<Self, HeapErr> {
        let spec =
            lint::lint(heap, atoms, spec, Dialect::Table, Permissions::CALL).map_err(lint_error)?;
        Ok(Self::from_program(compile::compile(
            heap,
            atoms,
            spec,
            Dialect::Table,
        )?))
    }

    /// Compiles `ets:match_object(Tab, Pattern)` as `[{Pattern, [], ['$_']}]`.
    ///
    /// # Errors
    /// `BadArg` when the pattern cannot be compiled, and `SystemLimit` when it
    /// nests deeper than 4,096 levels (the bound table specs have too).
    pub fn compile_match_object_from_heap(
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        pattern: RawWord,
    ) -> Result<Self, HeapErr> {
        Ok(Self::from_program(compile::compile_match_object(
            heap, atoms, pattern,
        )?))
    }

    /// Returns `false` if the common tuple tests rule out every clause.
    #[inline(always)]
    #[must_use]
    pub fn might_match_row(&self, row: &DetachedRow) -> bool {
        match &self.program.simd_reject {
            Some(rej) => run::row_matches_simd_reject(row, rej),
            None => true,
        }
    }

    /// Attaches a pre-built accelerator if no compilation outcome is installed.
    pub fn set_accel(&self, accel: Arc<dyn CompiledMatchSpecAccel>) {
        let _ = self.accel.set(Some(accel));
    }

    /// Tries the registered native compiler and returns whether an accelerator
    /// is installed. First publication wins, including a declined compilation.
    /// Concurrent first attempts may run the hook more than once.
    pub fn ensure_jit_compiled(&self) -> bool {
        if let Some(opt) = self.accel.get() {
            return opt.is_some();
        }
        let Some(&compile_fn) = MATCH_SPEC_JIT_COMPILER.get() else {
            return false;
        };
        let _ = self.accel.set(compile_fn(self));
        self.has_jit_accel()
    }

    /// Returns `true` when a native [`CompiledMatchSpecAccel`] is attached to this specification.
    #[inline]
    #[must_use]
    pub fn has_jit_accel(&self) -> bool {
        self.accel.get().and_then(Option::as_ref).is_some()
    }

    #[inline(always)]
    fn active_or_tierup_accel(&self) -> Option<&Arc<dyn CompiledMatchSpecAccel>> {
        if let Some(opt) = self.accel.get() {
            return opt.as_ref();
        }
        if MATCH_SPEC_JIT_COMPILER.get().is_some() {
            let prev = self.eval_count.fetch_add(1, Ordering::Relaxed);
            if prev + 1 >= MATCH_SPEC_JIT_HOT_THRESHOLD {
                let _ = self.ensure_jit_compiled();
                return self.accel.get().and_then(Option::as_ref);
            }
        }
        None
    }

    /// Exports supported table clauses for native lowering. Eligibility is
    /// bounded by dense slot count, clause count, node width and IR depth.
    /// Unsupported guards and projections can delegate to Rust evaluation.
    #[must_use]
    pub fn export_jit_ir(&self) -> Option<MsIrSpec> {
        const { assert!(MS_JIT_MAX_SLOTS <= u32::BITS as usize) };
        if self.program.slots > MS_JIT_MAX_SLOTS
            || self.program.clauses.is_empty()
            || self.program.clauses.len() > 32
        {
            return None;
        }
        let consts = &self.program.consts;
        let mut clauses = Vec::with_capacity(self.program.clauses.len());
        for cl in &self.program.clauses {
            let mut head_vars = 0u32;
            let head = lower_ir_pat(&cl.head, consts, &mut head_vars, MS_JIT_MAX_DEPTH)?;
            let mut guards = Vec::with_capacity(cl.guards.len());
            for g in &cl.guards {
                guards.push(lower_ir_guard(g, consts, head_vars, MS_JIT_MAX_DEPTH));
            }
            let body = match &cl.body[..] {
                [single] => lower_ir_body(single, consts, head_vars),
                _ => MsIrBody::FallbackInterp,
            };
            clauses.push(MsIrClause { head, guards, body });
        }
        Some(MsIrSpec {
            slots: self.program.slots,
            clauses,
        })
    }

    /// The constants the spec's code refers to.
    pub(crate) fn consts(&self) -> &DetachedRow {
        &self.program.consts
    }

    /// The key a single-clause spec's tuple head fixes at `keypos_1based`.
    pub(crate) fn single_literal_key_at(&self, keypos_1based: usize) -> Option<RawWord> {
        let [
            Clause {
                head: Pat::Tuple(elems),
                ..
            },
        ] = &self.program.clauses[..]
        else {
            return None;
        };
        match elems.get(keypos_1based.checked_sub(1)?)? {
            Pat::Literal(w) => Some(*w),
            Pat::Nil => Some(RawWord::nil()),
            _ => None,
        }
    }

    /// Runs the spec over `row`. A spec that does something DREAM cannot do in a
    /// table scan does not match.
    pub(crate) fn run_row(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
    ) -> Option<RowMatch> {
        state.scratch.clear();
        let run = Run {
            program: &self.program,
            dialect: Dialect::Table,
            mode: Mode::Live,
            row,
            atoms,
            host,
            seq_token: None,
        };
        let matched = run
            .first_match(&mut state.bindings, &mut state.scratch)
            .ok()??;
        Some(RowMatch {
            value: matched.value,
        })
    }

    /// Whether the body of a matched row produced `true` (`select_count`, `select_delete`).
    pub(crate) fn is_true(m: &RowMatch) -> bool {
        m.value == RawWord::atom(ATOM_TRUE)
    }

    /// Public entry evaluating whether `row` matches and produces `true` (using JIT/SIMD when active).
    #[inline]
    pub fn matches_true_row(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
    ) -> bool {
        self.matches_true(row, state, atoms, host)
    }

    /// Evaluates whether `row` matches and produces `true` strictly through the reference interpreter
    /// (bypassing native `CompiledMatchSpecAccel`, for 3-way differential verification).
    pub fn matches_true_interp_only(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
    ) -> bool {
        self.run_row(row, state, atoms, host)
            .is_some_and(|m| Self::is_true(&m))
    }

    /// Evaluates whether `row` matches and produces `true` (`0` heap/scratch words on structured specs).
    #[inline]
    pub(crate) fn matches_true(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
    ) -> bool {
        if !self.might_match_row(row) {
            return false;
        }
        if let Some(accel) = self.active_or_tierup_accel() {
            let mut out_slots = [RawWord::NON_VALUE; MS_JIT_MAX_SLOTS];
            match accel.eval_row(row.root, &row.words, &mut out_slots) {
                MS_JIT_NO_MATCH => return false,
                MS_JIT_MATCH_TRUE => return true,
                MS_JIT_MATCH_WORD => return out_slots[0] == RawWord::atom(ATOM_TRUE),
                MS_JIT_MATCH_WHOLE_ROW => return row.root == RawWord::atom(ATOM_TRUE),
                code if (code & 0xFF) == MS_JIT_MATCH_ALL_BINDINGS
                    || (code & 0xFF) == MS_JIT_MATCH_TUPLE =>
                {
                    return false;
                }
                _ => {}
            }
        }
        if let Some(res) = run::try_fast_matches_true(&self.program, row, atoms) {
            return res;
        }
        self.run_row(row, state, atoms, host)
            .is_some_and(|m| Self::is_true(&m))
    }

    /// Public entry evaluating `row` and materializing a matched body onto `heap`.
    #[inline]
    pub fn eval_row_to_heap(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
        heap: &mut HeapMut<'_>,
    ) -> Option<RawWord> {
        self.eval_to_heap(row, state, atoms, host, heap)
    }

    /// Evaluates `row` strictly through the reference interpreter (bypassing `CompiledMatchSpecAccel`,
    /// for 3-way differential verification).
    pub fn eval_to_heap_interp_only(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
        heap: &mut HeapMut<'_>,
    ) -> Option<RawWord> {
        let m = self.run_row(row, state, atoms, host)?;
        Some(self.value_to_heap(row, state, &m, heap))
    }

    /// Evaluates `row` and materializes a matched body onto `heap`.
    #[inline]
    pub(crate) fn eval_to_heap(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
        heap: &mut HeapMut<'_>,
    ) -> Option<RawWord> {
        if !self.might_match_row(row) {
            return None;
        }
        if let Some(accel) = self.active_or_tierup_accel() {
            let mut out_slots = [RawWord::NON_VALUE; MS_JIT_MAX_SLOTS];
            match accel.eval_row(row.root, &row.words, &mut out_slots) {
                MS_JIT_NO_MATCH => return None,
                MS_JIT_MATCH_TRUE => return Some(RawWord::atom(ATOM_TRUE)),
                MS_JIT_MATCH_WHOLE_ROW => {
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
                                return Some(RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top));
                            }
                        }
                    }
                    return Some(copy_term_source_to_heap(row, row.root, heap));
                }
                MS_JIT_MATCH_WORD => {
                    return Some(copy_term_source_to_heap(row, out_slots[0], heap));
                }
                code if matches!(code & 0xFF, MS_JIT_MATCH_ALL_BINDINGS | MS_JIT_MATCH_TUPLE) => {
                    let count = ((code >> 8) as usize).min(MS_JIT_MAX_SLOTS);
                    return Some(run::materialize_projection(
                        row,
                        &mut out_slots[..count],
                        (code & 0xFF) == MS_JIT_MATCH_TUPLE,
                        heap,
                    ));
                }
                _ => {}
            }
        }
        if let Some(res) = run::try_fast_eval_to_heap(&self.program, row, atoms, heap) {
            return res;
        }
        let m = self.run_row(row, state, atoms, host)?;
        Some(self.value_to_heap(row, state, &m, heap))
    }

    /// Copies a matched row's body value into `heap`.
    pub(crate) fn value_to_heap(
        &self,
        row: &DetachedRow,
        state: &ScanState,
        m: &RowMatch,
        heap: &mut HeapMut<'_>,
    ) -> RawWord {
        run::copy_out(row, &self.program, &state.scratch, m.value, heap)
    }
}

fn extract_const_float(consts: &DetachedRow, w: RawWord) -> Option<f64> {
    if (w.0 & TAG_MASK) != TAG_BOXED || w.ptr_space() != SPACE_LITERAL {
        return None;
    }
    let idx = w.ptr_index();
    let pair = consts.words.get(idx..idx + 2)?;
    if (pair[0].0 & HDR_SUBTAG_MASK) == HDR_FLOAT {
        Some(f64::from_bits(pair[1].0))
    } else {
        None
    }
}

fn lower_ir_pat(
    pat: &Pat,
    consts: &DetachedRow,
    bound_mask: &mut u32,
    depth: usize,
) -> Option<MsIrPat> {
    let depth = depth.checked_sub(1)?;
    match pat {
        Pat::Wildcard => Some(MsIrPat::Wildcard),
        Pat::Nil => Some(MsIrPat::Nil),
        Pat::Var(s) => {
            let slot = u16::try_from(*s).ok()?;
            if usize::from(slot) >= MS_JIT_MAX_SLOTS {
                return None;
            }
            *bound_mask |= 1u32 << slot;
            Some(MsIrPat::Var(slot))
        }
        Pat::Literal(w) => {
            if !w.is_direct_ptr() && w.as_overflow_ref().is_none() {
                Some(MsIrPat::Imm(*w))
            } else if let Some(f) = extract_const_float(consts, *w) {
                Some(MsIrPat::BoxedFloat(f.to_bits()))
            } else {
                Some(MsIrPat::CompoundTagFallback(w.0 & TAG_MASK))
            }
        }
        Pat::Tuple(elems) => {
            if elems.len() > 32 {
                return None;
            }
            let mut out = Vec::with_capacity(elems.len());
            for e in elems {
                out.push(lower_ir_pat(e, consts, bound_mask, depth)?);
            }
            Some(MsIrPat::Tuple(out))
        }
        Pat::List(items, tail) => {
            if items.len() > 32 {
                return None;
            }
            // The native form expands each list item into a nested cons node.
            let tail_depth = depth.checked_sub(items.len().saturating_sub(1))?;
            let mut cur = lower_ir_pat(tail, consts, bound_mask, tail_depth)?;
            for (index, item) in items.iter().enumerate().rev() {
                let hd = lower_ir_pat(item, consts, bound_mask, depth - index)?;
                cur = MsIrPat::Cons(Box::new(hd), Box::new(cur));
            }
            Some(cur)
        }
        Pat::Map(_) => Some(MsIrPat::CompoundTagFallback(TAG_BOXED)),
    }
}

fn lower_ir_operand(
    expr: &Expr,
    consts: &DetachedRow,
    bound_mask: u32,
    depth: usize,
) -> Option<MsIrOperand> {
    let depth = depth.checked_sub(1)?;
    match expr {
        Expr::Var(s) => {
            let slot = u16::try_from(*s).ok()?;
            if usize::from(slot) >= MS_JIT_MAX_SLOTS || (bound_mask & (1u32 << slot)) == 0 {
                return None;
            }
            Some(MsIrOperand::Var(slot))
        }
        Expr::WholeRow => Some(MsIrOperand::WholeRow),
        Expr::Const(w) => {
            if !w.is_direct_ptr() && w.as_overflow_ref().is_none() {
                Some(MsIrOperand::Imm(*w))
            } else {
                extract_const_float(consts, *w).map(MsIrOperand::ConstFloat)
            }
        }
        Expr::Call(Bif::Element, args) if args.len() == 2 => {
            let Expr::Const(idx_w) = &args[0] else {
                return None;
            };
            let idx = idx_w.as_small()?;
            if !(1..=64).contains(&idx) {
                return None;
            }
            let tup = lower_ir_operand(&args[1], consts, bound_mask, depth)?;
            Some(MsIrOperand::TupleElem1Based {
                tuple: Box::new(tup),
                index_1based: idx as usize,
            })
        }
        _ => None,
    }
}

fn lower_ir_guard(expr: &Expr, consts: &DetachedRow, bound_mask: u32, depth: usize) -> MsIrGuard {
    let Some(depth) = depth.checked_sub(1) else {
        return MsIrGuard::FallbackInterp;
    };
    match expr {
        Expr::Const(w) if *w == RawWord::atom(ATOM_TRUE) => MsIrGuard::BoolConst(true),
        Expr::Const(w) if *w == RawWord::atom(ATOM_FALSE) => MsIrGuard::BoolConst(false),
        Expr::Const(_) => MsIrGuard::BoolConst(false),
        Expr::Var(_) => match lower_ir_operand(expr, consts, bound_mask, depth) {
            Some(op) => MsIrGuard::OperandBool(op),
            None => MsIrGuard::FallbackInterp,
        },
        Expr::Call(bif, args) if args.len() == 2 => {
            let cmp_op = match bif {
                Bif::Lt => Some(MsIrCmpOp::Lt),
                Bif::Le => Some(MsIrCmpOp::Le),
                Bif::Gt => Some(MsIrCmpOp::Gt),
                Bif::Ge => Some(MsIrCmpOp::Ge),
                Bif::ExactEq => Some(MsIrCmpOp::ExactEq),
                Bif::ExactNe => Some(MsIrCmpOp::ExactNe),
                Bif::Eq => Some(MsIrCmpOp::Eq),
                Bif::Ne => Some(MsIrCmpOp::Ne),
                _ => None,
            };
            if let Some(op) = cmp_op
                && let Some(lhs) = lower_ir_operand(&args[0], consts, bound_mask, depth)
                && let Some(rhs) = lower_ir_operand(&args[1], consts, bound_mask, depth)
            {
                MsIrGuard::Cmp { op, lhs, rhs }
            } else if *bif == Bif::Element
                && let Some(op) = lower_ir_operand(expr, consts, bound_mask, depth)
            {
                MsIrGuard::OperandBool(op)
            } else {
                MsIrGuard::FallbackInterp
            }
        }
        Expr::Call(bif, args) if args.len() == 1 => {
            if *bif == Bif::Not {
                let inner = lower_ir_guard_strict(&args[0], consts, bound_mask, depth);
                return match inner {
                    Some(g) => MsIrGuard::Not(Box::new(g)),
                    None => MsIrGuard::FallbackInterp,
                };
            }
            let ty_op = match bif {
                Bif::IsInteger => Some(MsIrTypeOp::IsInteger),
                Bif::IsAtom => Some(MsIrTypeOp::IsAtom),
                Bif::IsTuple => Some(MsIrTypeOp::IsTuple),
                Bif::IsBinary => Some(MsIrTypeOp::IsBinary),
                Bif::IsBitstring => Some(MsIrTypeOp::IsBitstring),
                Bif::IsMap => Some(MsIrTypeOp::IsMap),
                Bif::IsList => Some(MsIrTypeOp::IsList),
                Bif::IsFloat => Some(MsIrTypeOp::IsFloat),
                Bif::IsNumber => Some(MsIrTypeOp::IsNumber),
                Bif::IsBoolean => Some(MsIrTypeOp::IsBoolean),
                Bif::IsPid => Some(MsIrTypeOp::IsPid),
                Bif::IsPort => Some(MsIrTypeOp::IsPort),
                _ => None,
            };
            if let Some(op) = ty_op
                && let Some(arg) = lower_ir_operand(&args[0], consts, bound_mask, depth)
            {
                MsIrGuard::IsType { op, arg }
            } else {
                MsIrGuard::FallbackInterp
            }
        }
        Expr::AndAlso(items) if !items.is_empty() => {
            lower_ir_group(items, consts, bound_mask, depth, MsIrGuard::AndAlso)
        }
        Expr::OrElse(items) if !items.is_empty() => {
            lower_ir_group(items, consts, bound_mask, depth, MsIrGuard::OrElse)
        }
        Expr::And(items) if !items.is_empty() => {
            lower_ir_group(items, consts, bound_mask, depth, MsIrGuard::And)
        }
        Expr::Or(items) if !items.is_empty() => {
            lower_ir_group(items, consts, bound_mask, depth, MsIrGuard::Or)
        }
        _ => MsIrGuard::FallbackInterp,
    }
}

/// A boolean group whose every operand lowers natively, or the interpreter fallback.
fn lower_ir_group(
    items: &[Expr],
    consts: &DetachedRow,
    bound_mask: u32,
    depth: usize,
    group: fn(Vec<MsIrGuard>) -> MsIrGuard,
) -> MsIrGuard {
    items
        .iter()
        .map(|e| lower_ir_guard_strict(e, consts, bound_mask, depth))
        .collect::<Option<Vec<_>>>()
        .map_or(MsIrGuard::FallbackInterp, group)
}

fn lower_ir_guard_strict(
    expr: &Expr,
    consts: &DetachedRow,
    bound_mask: u32,
    depth: usize,
) -> Option<MsIrGuard> {
    if depth == 0 {
        return None;
    }
    if let Expr::Const(w) = expr
        && *w != RawWord::atom(ATOM_TRUE)
        && *w != RawWord::atom(ATOM_FALSE)
    {
        // A non-boolean literal operand fails the guard. Any non-boolean word does
        // that under `OperandBool`, so the literal lowers to a fixed one.
        return Some(MsIrGuard::OperandBool(MsIrOperand::Imm(
            RawWord::EMPTY_TUPLE,
        )));
    }
    let g = lower_ir_guard(expr, consts, bound_mask, depth);
    (!matches!(g, MsIrGuard::FallbackInterp)).then_some(g)
}

fn lower_ir_body(expr: &Expr, consts: &DetachedRow, bound_mask: u32) -> MsIrBody {
    match expr {
        Expr::Const(w) if *w == RawWord::atom(ATOM_TRUE) => MsIrBody::True,
        Expr::WholeRow => MsIrBody::WholeRow,
        Expr::AllBindings => MsIrBody::AllBindings,
        Expr::Tuple(elems) if elems.len() <= 16 => {
            let mut ops = Vec::with_capacity(elems.len());
            for e in elems {
                let Some(op) = lower_ir_operand(e, consts, bound_mask, MS_JIT_MAX_DEPTH - 1) else {
                    return MsIrBody::FallbackInterp;
                };
                if matches!(op, MsIrOperand::ConstFloat(_)) {
                    return MsIrBody::FallbackInterp;
                }
                ops.push(op);
            }
            MsIrBody::FlatTuple(ops)
        }
        _ => match lower_ir_operand(expr, consts, bound_mask, MS_JIT_MAX_DEPTH) {
            Some(MsIrOperand::ConstFloat(_)) | None => MsIrBody::FallbackInterp,
            Some(op) => MsIrBody::Operand(op),
        },
    }
}

/// What a trace event's spec decided.
#[derive(Clone, Copy, Debug, Default)]
pub struct TraceMatchOutcome {
    pub matched: bool,
    /// The last `{message, false}`: the event is not reported.
    pub suppress_call: bool,
    /// `{return_trace}`, or `{exception_trace}`, which implies it.
    pub return_trace: bool,
    pub exception_trace: bool,
    /// The last `{message, X}` other than `true` and `false`, in the event's heap.
    pub message: Option<RawWord>,
}

/// A compiled `erlang:trace_pattern/2,3` match specification.
pub struct CompiledTraceMatchSpec {
    program: Program,
}

impl CompiledTraceMatchSpec {
    /// Unconditional `[{'_', [], []}]` trace pattern (`MatchSpec = true`).
    #[must_use]
    pub fn compile_all_true() -> Self {
        Self {
            program: Program::without_constants(
                vec![Clause::new(
                    Pat::Wildcard,
                    Vec::new(),
                    Vec::new(),
                    Dialect::Trace,
                )],
                0,
            ),
        }
    }

    /// Compiles a trace match spec for an event that allows `permissions`.
    ///
    /// # Errors
    /// `BadArg` for rejected syntax or duplicate normalized map keys.
    /// `SystemLimit` when the input term nests too deep or atom admission fails.
    pub fn compile_from_heap(
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        spec: RawWord,
        permissions: Permissions,
    ) -> Result<Self, HeapErr> {
        let spec =
            lint::lint(heap, atoms, spec, Dialect::Trace, permissions).map_err(lint_error)?;
        Ok(Self {
            program: compile::compile(heap, atoms, spec, Dialect::Trace)?,
        })
    }

    /// Whether any non-discarded expression in this trace spec evaluates `{process_dump}`.
    #[inline]
    #[must_use]
    pub const fn uses_process_dump(&self) -> bool {
        self.program.uses_process_dump
    }

    /// Detaches the event's argument list and stages any token label supplied
    /// by the host before scanning clauses. Failure to detach arguments yields
    /// no match. An error propagated by evaluation lets the event through as
    /// a plain match.
    ///
    /// Top-level `process_dump` and `current_stacktrace` actions discard their
    /// diagnostic values; `{process_dump}` used inside an expression evaluates
    /// [`Host::process_dump`].
    pub fn evaluate(
        &self,
        args: RawWord,
        heap: &mut HeapMut<'_>,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
    ) -> TraceMatchOutcome {
        let Ok(row) = DetachedRow::from_heap_mut(heap, args) else {
            return TraceMatchOutcome::default();
        };
        let mut scratch = Scratch::new();
        let matched = match run_trace(
            &self.program,
            Mode::Live,
            &row,
            heap,
            atoms,
            host,
            &mut scratch,
        ) {
            Ok(Some(m)) => m,
            Ok(None) => return TraceMatchOutcome::default(),
            Err(_) => {
                return TraceMatchOutcome {
                    matched: true,
                    ..TraceMatchOutcome::default()
                };
            }
        };
        let mut out = TraceMatchOutcome {
            matched: true,
            return_trace: matched.return_trace || matched.exception_trace,
            exception_trace: matched.exception_trace,
            ..TraceMatchOutcome::default()
        };
        if matched.value == RawWord::atom(ATOM_FALSE) {
            out.suppress_call = true;
        } else if matched.value != RawWord::atom(ATOM_TRUE) {
            out.message = Some(run::copy_out(
                &row,
                &self.program,
                &scratch,
                matched.value,
                heap,
            ));
        }
        out
    }
}

fn run_trace(
    program: &Program,
    mode: Mode,
    row: &DetachedRow,
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    host: &dyn Host,
    scratch: &mut Scratch,
) -> Result<Option<Matched>, Stop> {
    let seq_token = match host.seq_token() {
        Some(mut token) => {
            token.label = run::copy_in(heap, scratch, token.label)
                .map_err(|_| Stop::Unsupported("a sequential trace label"))?;
            Some(token)
        }
        None => None,
    };
    let run = Run {
        program,
        dialect: Dialect::Trace,
        mode,
        row,
        atoms,
        host,
        seq_token,
    };
    run.first_match(&mut Vec::new(), scratch)
}

fn lint_error(error: LintError) -> HeapErr {
    match error {
        LintError::Diagnostics(_) => HeapErr::BadArg,
        LintError::SystemLimit => HeapErr::SystemLimit,
    }
}

/// What a failed `erlang:match_spec_test/3` call raises.
#[derive(Debug, PartialEq, Eq)]
pub enum TestError {
    /// `error:badarg`.
    BadArg,
    /// `error:system_limit`.
    SystemLimit,
    /// `error:notsup`: the spec does something DREAM cannot do here.
    Unsupported(&'static str),
}

/// `erlang:match_spec_test(Against, Spec, Type)` for the process `host`: lints
/// `spec`, runs it against `against` (an object, or a trace event's argument
/// list) and allocates `{ok, Result, Flags, Warnings}` or `{error, Errors}` in
/// `heap`.
///
/// # Errors
/// [`TestError`] for what OTP raises, and for what DREAM cannot run.
pub fn test(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    host: &dyn Host,
    against: RawWord,
    spec: RawWord,
    kind: RawWord,
) -> Result<RawWord, TestError> {
    let dialect = match kind.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
        Some("trace") => Dialect::Trace,
        Some("table") => Dialect::Table,
        _ => return Err(TestError::BadArg),
    };
    // A trace event's arguments are a list; whatever ends an improper one is ignored.
    let subject = if dialect == Dialect::Trace {
        if !against.is_nil() && heap.ptr_tag(against) != Some(TAG_CONS) {
            return Err(TestError::BadArg);
        }
        if list_length(&*heap, against).1.is_nil() {
            against
        } else {
            let (items, _) = list_items(&*heap, against);
            let mut list = RawWord::nil();
            for &item in items.iter().rev() {
                list = heap.alloc_cons(item, list);
            }
            list
        }
    } else {
        against
    };
    let spec = match lint::lint(heap, atoms, spec, dialect, Permissions::CALL) {
        Ok(spec) => spec,
        Err(LintError::SystemLimit) => return Err(TestError::SystemLimit),
        Err(LintError::Diagnostics(messages)) => return Ok(error_tuple(heap, atoms, &messages)),
    };
    let program = compile::compile(heap, atoms, spec, dialect).map_err(|e| match e {
        HeapErr::SystemLimit => TestError::SystemLimit,
        _ => TestError::BadArg,
    })?;
    let row = DetachedRow::from_heap_mut(heap, subject).map_err(|_| TestError::BadArg)?;
    let mut scratch = Scratch::new();
    let matched = match dialect {
        Dialect::Trace => run_trace(
            &program,
            Mode::Test,
            &row,
            heap,
            Some(atoms),
            host,
            &mut scratch,
        ),
        Dialect::Table => Run {
            program: &program,
            dialect,
            mode: Mode::Test,
            row: &row,
            atoms: Some(atoms),
            host,
            seq_token: None,
        }
        .first_match(&mut Vec::new(), &mut scratch),
    }
    .map_err(|stop| match stop {
        Stop::Unsupported(what) => TestError::Unsupported(what),
        Stop::Fail => TestError::BadArg,
    })?;
    let mut flag_list = RawWord::nil();
    let value = match &matched {
        Some(m) => {
            // Built last to first: `return_trace` leads when both are set.
            if m.exception_trace {
                let flag = RawWord::atom(atoms.intern("exception_trace"));
                flag_list = heap.alloc_cons(flag, flag_list);
            }
            if m.return_trace {
                let flag = RawWord::atom(atoms.intern("return_trace"));
                flag_list = heap.alloc_cons(flag, flag_list);
            }
            run::copy_out(&row, &program, &scratch, m.value, heap)
        }
        None => RawWord::atom(ATOM_FALSE),
    };
    // OTP 29 raises no warnings.
    Ok(heap.alloc_tuple(&[
        RawWord::atom(atoms.intern("ok")),
        value,
        flag_list,
        RawWord::nil(),
    ]))
}

/// `{error, [{error, Message}, ...]}`.
fn error_tuple(heap: &mut HeapMut<'_>, atoms: &AtomTable, messages: &[Vec<u8>]) -> RawWord {
    let error = RawWord::atom(atoms.intern("error"));
    let mut list = RawWord::nil();
    for message in messages.iter().rev() {
        let mut text = RawWord::nil();
        for &b in message.iter().rev() {
            text = heap.alloc_cons(RawWord::small(i64::from(b)), text);
        }
        let entry = heap.alloc_tuple(&[error, text]);
        list = heap.alloc_cons(entry, list);
    }
    heap.alloc_tuple(&[error, list])
}

/// The elements of the tuple at `w`.
pub(crate) fn tuple_elems<'a, S: TermSource<'a>>(src: S, w: RawWord) -> Option<Vec<RawWord>> {
    if w.0 == RawWord::EMPTY_TUPLE.0 {
        return Some(Vec::new());
    }
    let tail = src.object_tail(w, TAG_TUPLE)?;
    let arity = RawWord::header_payload(tail.first()?.0);
    tail.get(1..=arity).map(<[RawWord]>::to_vec)
}

/// The number of cells in the list at `w`, and whatever ends it.
pub(crate) fn list_length<'a, S: TermSource<'a>>(src: S, w: RawWord) -> (usize, RawWord) {
    let mut len = 0;
    let mut cur = w;
    while let Some(cell) = src.object_tail(cur, TAG_CONS).and_then(|c| c.get(..2)) {
        len += 1;
        cur = cell[1];
    }
    (len, cur)
}

/// The elements of the list at `w`, and whatever ends it.
pub(crate) fn list_items<'a, S: TermSource<'a>>(src: S, w: RawWord) -> (Vec<RawWord>, RawWord) {
    let mut items = Vec::new();
    let mut cur = w;
    while let Some(cell) = src.object_tail(cur, TAG_CONS).and_then(|c| c.get(..2)) {
        items.push(cell[0]);
        cur = cell[1];
    }
    (items, cur)
}

#[cfg(test)]
mod tests;
