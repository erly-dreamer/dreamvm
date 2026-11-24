//! Compiling a linted spec from the process heap into the program the
//! evaluator in [`super::run`] executes: `db_match_compile`'s code generation.
//!
//! Constants are copied once into a `SPACE_LITERAL` slab owned by the program.
//! Variables are numbered densely per spec, in the order of their `$N` numbers,
//! so a spec's bindings buffer holds exactly the variables its heads bind.

use std::collections::{BTreeSet, HashMap};

use dreamvm_core_word::{
    ATOM_TRUE, AtomTable, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, RawWord, SPACE_LITERAL,
    TAG_BOXED, TAG_CONS, TAG_MASK, TAG_TUPLE,
};

use super::lint::{Dialect, variable_of};
use super::{list_items, tuple_elems};
use crate::ets_full::{
    DetachedRow, EtsBinVec, EtsColdVec, EtsWordVec, TermSource, copy_heap_to_slab_iter,
};
use crate::origin_alloc::OriginAlloc;
use crate::region::{HeapErr, HeapMut};

/// Largest map OTP keeps as a flatmap (`MAP_SMALL_MAP_LIMIT`).
const FLATMAP_LIMIT: usize = 32;

/// A head pattern.
#[derive(Clone, Debug)]
pub(crate) enum Pat {
    Wildcard,
    Var(u32),
    Nil,
    /// A constant in the program's literal slab, matched with `=:=`.
    Literal(RawWord),
    Tuple(Vec<Pat>),
    /// A list of these element patterns, ending in the tail pattern.
    List(Vec<Pat>, Box<Pat>),
    /// A map with at least these literal keys, whose values match these patterns.
    Map(Vec<(RawWord, Pat)>),
}

/// A guard or body expression.
#[derive(Clone, Debug)]
pub(crate) enum Expr {
    Var(u32),
    /// `'$_'`: the object, or a trace event's argument list.
    WholeRow,
    /// `'$$'`: the clause's bindings, in variable order.
    AllBindings,
    Const(RawWord),
    /// `{{E1, ...}}`: elements are evaluated last to first.
    Tuple(Vec<Expr>),
    /// A list of these elements, evaluated first to last, then the tail.
    List(Vec<Expr>, Box<Expr>),
    /// `#{K => V, ...}` in the source map's order. A flatmap evaluates its values
    /// and then its keys, each last to first; a larger map evaluates its pairs
    /// last to first, each key before its value.
    Map {
        flat: bool,
        pairs: Vec<(Expr, Expr)>,
    },
    /// `{'and', ...}` and `{'or', ...}`: every argument, last to first.
    And(Vec<Expr>),
    Or(Vec<Expr>),
    /// `andalso` (and its alias `andthen`) and `orelse`: first to last, stopping early.
    AndAlso(Vec<Expr>),
    OrElse(Vec<Expr>),
    /// A guard BIF; arguments are evaluated last to first.
    Call(Bif, Vec<Expr>),
    /// A special form; arguments are evaluated last to first.
    Form(Form, Vec<Expr>),
}

/// The guard BIFs (`guard_tab` in `erl_db_util.c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bif {
    IsAtom,
    IsFloat,
    IsInteger,
    IsIntegerRange,
    IsList,
    IsNumber,
    IsPid,
    IsPort,
    IsReference,
    IsTuple,
    IsMap,
    IsBinary,
    IsBitstring,
    IsBoolean,
    IsFunction,
    IsFunctionArity,
    IsRecord,
    Abs,
    Element,
    Hd,
    Tl,
    Length,
    Max,
    Min,
    Node,
    NodeOf,
    Round,
    Trunc,
    Floor,
    Ceil,
    Float,
    Size,
    TupleSize,
    ByteSize,
    BitSize,
    MapSize,
    MapGet,
    IsMapKey,
    BinaryPart,
    Plus,
    Negate,
    Add,
    Sub,
    Mul,
    FloatDiv,
    Div,
    Rem,
    Band,
    Bor,
    Bxor,
    Bnot,
    Bsl,
    Bsr,
    Gt,
    Ge,
    Lt,
    Le,
    ExactEq,
    Eq,
    ExactNe,
    Ne,
    Not,
    Xor,
    GetTcw,
    SetTcw,
}

impl Bif {
    fn lookup(name: &str, arity: usize) -> Option<Self> {
        Some(match (name, arity) {
            ("is_atom", 1) => Self::IsAtom,
            ("is_float", 1) => Self::IsFloat,
            ("is_integer", 1) => Self::IsInteger,
            ("is_integer", 3) => Self::IsIntegerRange,
            ("is_list", 1) => Self::IsList,
            ("is_number", 1) => Self::IsNumber,
            ("is_pid", 1) => Self::IsPid,
            ("is_port", 1) => Self::IsPort,
            ("is_reference", 1) => Self::IsReference,
            ("is_tuple", 1) => Self::IsTuple,
            ("is_map", 1) => Self::IsMap,
            ("is_binary", 1) => Self::IsBinary,
            ("is_bitstring", 1) => Self::IsBitstring,
            ("is_boolean", 1) => Self::IsBoolean,
            ("is_function", 1) => Self::IsFunction,
            ("is_function", 2) => Self::IsFunctionArity,
            ("is_record", 3) => Self::IsRecord,
            ("abs", 1) => Self::Abs,
            ("element", 2) => Self::Element,
            ("hd", 1) => Self::Hd,
            ("tl", 1) => Self::Tl,
            ("length", 1) => Self::Length,
            ("max", 2) => Self::Max,
            ("min", 2) => Self::Min,
            ("node", 0) => Self::Node,
            ("node", 1) => Self::NodeOf,
            ("round", 1) => Self::Round,
            ("trunc", 1) => Self::Trunc,
            ("floor", 1) => Self::Floor,
            ("ceil", 1) => Self::Ceil,
            ("float", 1) => Self::Float,
            ("size", 1) => Self::Size,
            ("tuple_size", 1) => Self::TupleSize,
            ("byte_size", 1) => Self::ByteSize,
            ("bit_size", 1) => Self::BitSize,
            ("map_size", 1) => Self::MapSize,
            ("map_get", 2) => Self::MapGet,
            ("is_map_key", 2) => Self::IsMapKey,
            ("binary_part", 2 | 3) => Self::BinaryPart,
            ("+", 1) => Self::Plus,
            ("-", 1) => Self::Negate,
            ("+", 2) => Self::Add,
            ("-", 2) => Self::Sub,
            ("*", 2) => Self::Mul,
            ("/", 2) => Self::FloatDiv,
            ("div", 2) => Self::Div,
            ("rem", 2) => Self::Rem,
            ("band", 2) => Self::Band,
            ("bor", 2) => Self::Bor,
            ("bxor", 2) => Self::Bxor,
            ("bnot", 1) => Self::Bnot,
            ("bsl", 2) => Self::Bsl,
            ("bsr", 2) => Self::Bsr,
            (">", 2) => Self::Gt,
            (">=", 2) => Self::Ge,
            ("<", 2) => Self::Lt,
            ("=<", 2) => Self::Le,
            ("=:=", 2) => Self::ExactEq,
            ("==", 2) => Self::Eq,
            ("=/=", 2) => Self::ExactNe,
            ("/=", 2) => Self::Ne,
            ("not", 1) => Self::Not,
            ("xor", 2) => Self::Xor,
            ("get_tcw", 0) => Self::GetTcw,
            ("set_tcw" | "set_tcw_fake", 1) => Self::SetTcw,
            _ => return None,
        })
    }
}

/// The special forms other than the boolean operators and `const`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    SelfPid,
    Message,
    ReturnTrace,
    ExceptionTrace,
    IsSeqTrace,
    GetSeqToken,
    SetSeqToken,
    Display,
    Silent,
    Caller,
    CallerLine,
    ProcessDump,
    CurrentStacktrace,
    EnableTrace,
    DisableTrace,
    Trace,
}

impl Form {
    fn lookup(name: &str) -> Option<Self> {
        Some(match name {
            "self" => Self::SelfPid,
            "message" => Self::Message,
            "return_trace" => Self::ReturnTrace,
            "exception_trace" => Self::ExceptionTrace,
            "is_seq_trace" => Self::IsSeqTrace,
            "get_seq_token" => Self::GetSeqToken,
            "set_seq_token" => Self::SetSeqToken,
            "display" => Self::Display,
            "silent" => Self::Silent,
            "caller" => Self::Caller,
            "caller_line" => Self::CallerLine,
            "process_dump" => Self::ProcessDump,
            "current_stacktrace" => Self::CurrentStacktrace,
            "enable_trace" => Self::EnableTrace,
            "disable_trace" => Self::DisableTrace,
            "trace" => Self::Trace,
            _ => return None,
        })
    }
}

/// Variable binding extracted from a flat tuple head at `elem_offset` (`1..=arity`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct FastVarBinding {
    pub elem_offset: u16,
    pub slot: u16,
    pub repeat: bool,
}

/// Precompiled safe-SIMD (`[RawWord]::as_chunks::<4>()`) prefix filter for any `Pat::Tuple`
/// clause head, rejecting mismatched arities, immediate literals, and element pointer tags before
/// per-clause binding initialization or recursive pattern matching.
#[derive(Clone, Debug)]
pub(crate) struct SimdHeadPrefix {
    pub expected: Vec<u64>,
    pub mask: Vec<u64>,
}

/// Whole-program safe-SIMD tuple rejection summary across all clauses of a [`Program`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProgramSimdReject {
    /// Bit `k` (`1..=63`) is `1` when at least one clause accepts a `k`-tuple.
    pub arity_bits: u64,
    /// Minimum `1 + arity` word length across all clauses (`>= 2`).
    pub min_words: usize,
    /// Common bitwise expected values for the first `min(4, min_words)` tuple words.
    pub common_expected4: [u64; 4],
    /// Common bitwise mask across all clauses for the first `min(4, min_words)` tuple words.
    pub common_mask4: [u64; 4],
}

/// Precompiled SIMD-friendly mask & expected words for a flat `Pat::Tuple` head.
#[derive(Clone, Debug)]
pub(crate) struct FastTupleHead {
    /// `1 + arity` words: `[tuple_header(arity), expected_1, ..., expected_arity]`.
    pub expected: Vec<u64>,
    /// `u64::MAX` at index `0` and fixed immediate literals, `0` at wildcards/vars.
    pub mask: Vec<u64>,
    pub bindings: Vec<FastVarBinding>,
}

/// Scalar/constant operand in a fast guard or body.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FastOperand {
    Var(u16),
    Const(RawWord),
}

/// Zero-allocation structured guard expression.
#[derive(Clone, Debug)]
pub(crate) enum FastGuard {
    Cmp {
        op: Bif,
        lhs: FastOperand,
        rhs: FastOperand,
    },
    IsType {
        op: Bif,
        arg: FastOperand,
    },
    Not(Box<FastGuard>),
    AndAlso(Vec<FastGuard>),
    OrElse(Vec<FastGuard>),
}

/// Zero-`Scratch` structured table body expression.
#[derive(Clone, Debug)]
pub(crate) enum FastBody {
    True,
    WholeRow,
    Const(RawWord),
    Var(u16),
    AllBindings,
    FlatTuple(Vec<FastOperand>),
}

/// Pre-analyzed fast execution plan for common structured ETS clauses.
#[derive(Clone, Debug)]
pub(crate) struct FastClausePlan {
    pub head: FastTupleHead,
    pub guards: Vec<FastGuard>,
    pub body: FastBody,
}

/// One compiled clause.
#[derive(Clone, Debug)]
pub(crate) struct Clause {
    pub head: Pat,
    pub guards: Vec<Expr>,
    pub body: Vec<Expr>,
    pub simd_prefix: Option<SimdHeadPrefix>,
    pub fast: Option<FastClausePlan>,
}

impl Clause {
    pub(crate) fn new(head: Pat, guards: Vec<Expr>, body: Vec<Expr>, dialect: Dialect) -> Self {
        let simd_prefix = if dialect == Dialect::Table {
            build_simd_head_prefix(&head)
        } else {
            None
        };
        let fast = if dialect == Dialect::Table {
            build_fast_clause_plan(&head, &guards, &body)
        } else {
            None
        };
        Self {
            head,
            guards,
            body,
            simd_prefix,
            fast,
        }
    }
}

fn build_simd_head_prefix(head: &Pat) -> Option<SimdHeadPrefix> {
    let Pat::Tuple(pats) = head else {
        return None;
    };
    if pats.is_empty() || pats.len() >= 64 {
        return None;
    }
    let mut expected = Vec::with_capacity(1 + pats.len());
    let mut mask = Vec::with_capacity(1 + pats.len());
    expected.push(RawWord::tuple_header(pats.len()).0);
    mask.push(u64::MAX);
    for p in pats {
        let (exp, msk) = match p {
            Pat::Wildcard | Pat::Var(_) => (0, 0),
            Pat::Nil => (RawWord::nil().0, u64::MAX),
            Pat::Literal(w) if !w.is_direct_ptr() && w.as_overflow_ref().is_none() => {
                (w.0, u64::MAX)
            }
            Pat::Literal(w) if w.is_direct_ptr() => (w.0 & TAG_MASK, TAG_MASK),
            Pat::Tuple(sub) if sub.is_empty() => (RawWord::EMPTY_TUPLE.0, u64::MAX),
            Pat::Tuple(_) => (TAG_TUPLE, TAG_MASK),
            Pat::List(items, _) if !items.is_empty() => (TAG_CONS, TAG_MASK),
            Pat::Map(_) => (TAG_BOXED, TAG_MASK),
            _ => (0, 0),
        };
        expected.push(exp);
        mask.push(msk);
    }
    Some(SimdHeadPrefix { expected, mask })
}

fn build_program_simd_reject(clauses: &[Clause]) -> Option<ProgramSimdReject> {
    if clauses.is_empty() {
        return None;
    }
    let mut arity_bits = 0u64;
    let mut min_words = usize::MAX;
    for c in clauses {
        let prefix = c.simd_prefix.as_ref()?;
        let words_len = prefix.expected.len();
        let arity = words_len.checked_sub(1)?;
        if arity == 0 || arity >= 64 {
            return None;
        }
        arity_bits |= 1u64 << arity;
        min_words = min_words.min(words_len);
    }
    let mut common_expected4 = [0u64; 4];
    let mut common_mask4 = [0u64; 4];
    let first = clauses[0].simd_prefix.as_ref()?;
    for k in 0..min_words.min(4) {
        let mut m_and = first.mask[k];
        for c in &clauses[1..] {
            let p = c.simd_prefix.as_ref()?;
            m_and &= p.mask[k];
        }
        let e0 = first.expected[k] & m_and;
        let mut diff_or = 0u64;
        for c in &clauses[1..] {
            let p = c.simd_prefix.as_ref()?;
            diff_or |= (p.expected[k] & m_and) ^ e0;
        }
        let m_common = m_and & !diff_or;
        common_mask4[k] = m_common;
        common_expected4[k] = e0 & m_common;
    }
    Some(ProgramSimdReject {
        arity_bits,
        min_words,
        common_expected4,
        common_mask4,
    })
}

fn build_fast_operand(expr: &Expr) -> Option<FastOperand> {
    match expr {
        Expr::Var(s) => u16::try_from(*s).ok().map(FastOperand::Var),
        Expr::Const(w) => Some(FastOperand::Const(*w)),
        _ => None,
    }
}

fn build_fast_guard(expr: &Expr) -> Option<FastGuard> {
    match expr {
        Expr::Call(
            op @ (Bif::Gt
            | Bif::Ge
            | Bif::Lt
            | Bif::Le
            | Bif::ExactEq
            | Bif::Eq
            | Bif::ExactNe
            | Bif::Ne),
            args,
        ) if args.len() == 2 => Some(FastGuard::Cmp {
            op: *op,
            lhs: build_fast_operand(&args[0])?,
            rhs: build_fast_operand(&args[1])?,
        }),
        Expr::Call(
            op @ (Bif::IsAtom
            | Bif::IsInteger
            | Bif::IsFloat
            | Bif::IsNumber
            | Bif::IsList
            | Bif::IsPid
            | Bif::IsPort
            | Bif::IsTuple
            | Bif::IsMap
            | Bif::IsBinary
            | Bif::IsBoolean),
            args,
        ) if args.len() == 1 => Some(FastGuard::IsType {
            op: *op,
            arg: build_fast_operand(&args[0])?,
        }),
        Expr::Call(Bif::Not, args) if args.len() == 1 => {
            Some(FastGuard::Not(Box::new(build_fast_guard(&args[0])?)))
        }
        Expr::AndAlso(items) if !items.is_empty() => Some(FastGuard::AndAlso(
            items
                .iter()
                .map(build_fast_guard)
                .collect::<Option<Vec<_>>>()?,
        )),
        Expr::OrElse(items) if !items.is_empty() => Some(FastGuard::OrElse(
            items
                .iter()
                .map(build_fast_guard)
                .collect::<Option<Vec<_>>>()?,
        )),
        _ => None,
    }
}

fn build_fast_clause_plan(head: &Pat, guards: &[Expr], body: &[Expr]) -> Option<FastClausePlan> {
    let Pat::Tuple(pats) = head else {
        return None;
    };
    if pats.is_empty() || pats.len() > 32 {
        return None;
    }
    let mut expected = Vec::with_capacity(1 + pats.len());
    let mut mask = Vec::with_capacity(1 + pats.len());
    let mut bindings = Vec::new();
    expected.push(RawWord::tuple_header(pats.len()).0);
    mask.push(u64::MAX);
    let mut seen_vars = 0u64;
    for (idx, p) in pats.iter().enumerate() {
        match p {
            Pat::Wildcard => {
                expected.push(0);
                mask.push(0);
            }
            Pat::Nil => {
                expected.push(RawWord::nil().0);
                mask.push(u64::MAX);
            }
            Pat::Literal(w) if !w.is_direct_ptr() && w.as_overflow_ref().is_none() => {
                expected.push(w.0);
                mask.push(u64::MAX);
            }
            Pat::Var(s) if (*s as usize) < 64 => {
                expected.push(0);
                mask.push(0);
                let bit = 1u64 << *s;
                let repeat = (seen_vars & bit) != 0;
                seen_vars |= bit;
                bindings.push(FastVarBinding {
                    elem_offset: (idx + 1) as u16,
                    slot: *s as u16,
                    repeat,
                });
            }
            _ => return None,
        }
    }

    let mut fast_guards = Vec::with_capacity(guards.len());
    for g in guards {
        if let Expr::Const(w) = g
            && *w == RawWord::atom(ATOM_TRUE)
        {
            continue;
        }
        fast_guards.push(build_fast_guard(g)?);
    }

    let [single_body] = body else {
        return None;
    };
    let fast_body = match single_body {
        Expr::Const(w) if *w == RawWord::atom(ATOM_TRUE) => FastBody::True,
        Expr::Const(w) if !w.is_direct_ptr() && w.as_overflow_ref().is_none() => {
            FastBody::Const(*w)
        }
        Expr::WholeRow => FastBody::WholeRow,
        Expr::Var(s) => FastBody::Var(u16::try_from(*s).ok()?),
        Expr::AllBindings => FastBody::AllBindings,
        Expr::Tuple(elems) if elems.len() <= 16 => FastBody::FlatTuple(
            elems
                .iter()
                .map(build_fast_operand)
                .collect::<Option<Vec<_>>>()?,
        ),
        _ => return None,
    };

    Some(FastClausePlan {
        head: FastTupleHead {
            expected,
            mask,
            bindings,
        },
        guards: fast_guards,
        body: fast_body,
    })
}

/// A compiled spec: its clauses, the number of variable slots its bindings
/// buffer needs, and the constants its code refers to.
pub(crate) struct Program {
    pub clauses: Vec<Clause>,
    pub slots: usize,
    pub consts: DetachedRow,
    pub simd_reject: Option<ProgramSimdReject>,
}

impl Program {
    /// A program of `clauses` that uses no constants.
    pub(crate) fn without_constants(clauses: Vec<Clause>, slots: usize) -> Self {
        let mut words: EtsWordVec = Vec::with_capacity_in(1, OriginAlloc::new());
        words.push(RawWord::nil());
        let simd_reject = build_program_simd_reject(&clauses);
        Self {
            clauses,
            slots,
            consts: DetachedRow::from_parts(
                words,
                Vec::new_in(OriginAlloc::new()),
                Vec::new_in(OriginAlloc::new()),
                RawWord::nil(),
            ),
            simd_reject,
        }
    }
}

/// Compiles the linted spec at `spec`.
pub(crate) fn compile(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    spec: RawWord,
    dialect: Dialect,
) -> Result<Program, HeapErr> {
    let (items, _) = list_items(&*heap, spec);
    let mut parts = Vec::with_capacity(items.len());
    let mut numbers = BTreeSet::new();
    for item in items {
        let [head, guards, body] = tuple_elems(&*heap, item).ok_or(HeapErr::BadArg)?[..] else {
            return Err(HeapErr::BadArg);
        };
        head_variables(heap, atoms, head, &mut numbers);
        parts.push((head, guards, body));
    }
    let slots: HashMap<u32, u32> = numbers
        .into_iter()
        .enumerate()
        .map(|(slot, n)| (n, slot as u32))
        .collect();
    let mut compiler = Compiler {
        atoms,
        dialect,
        slots: &slots,
        words: Vec::with_capacity_in(16, OriginAlloc::new()),
        bins: Vec::new_in(OriginAlloc::new()),
        cold: Vec::new_in(OriginAlloc::new()),
        memo: HashMap::new(),
    };
    compiler.words.push(RawWord::nil());
    let mut clauses = Vec::with_capacity(parts.len());
    for (head, guards, body) in parts {
        let head = match tuple_elems(&*heap, head) {
            // A trace head written as a tuple matches the arguments one by one.
            Some(args) if dialect == Dialect::Trace => {
                let pats = args
                    .into_iter()
                    .map(|a| compiler.pattern(heap, a))
                    .collect::<Result<Vec<_>, _>>()?;
                Pat::List(pats, Box::new(Pat::Nil))
            }
            _ => compiler.pattern(heap, head)?,
        };
        let guards = compiler.expr_list(heap, guards)?;
        let body = compiler.expr_list(heap, body)?;
        clauses.push(Clause::new(head, guards, body, dialect));
    }
    let Compiler {
        mut words,
        mut bins,
        cold,
        ..
    } = compiler;
    words.shrink_to_fit();
    bins.shrink_to_fit();
    let simd_reject = build_program_simd_reject(&clauses);
    Ok(Program {
        clauses,
        slots: slots.len(),
        consts: DetachedRow::from_parts(words, bins, cold, RawWord::nil()),
        simd_reject,
    })
}

/// Compiles `ets:match_object(Tab, Pattern)` as `[{Pattern, [], ['$_']}]`. The
/// pattern is not linted, as OTP's `db_match_object` compiles it directly.
pub(crate) fn compile_match_object(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    pattern: RawWord,
) -> Result<Program, HeapErr> {
    let mut numbers = BTreeSet::new();
    head_variables(heap, atoms, pattern, &mut numbers);
    let slots: HashMap<u32, u32> = numbers
        .into_iter()
        .enumerate()
        .map(|(slot, n)| (n, slot as u32))
        .collect();
    let mut compiler = Compiler {
        atoms,
        dialect: Dialect::Table,
        slots: &slots,
        words: Vec::with_capacity_in(16, OriginAlloc::new()),
        bins: Vec::new_in(OriginAlloc::new()),
        cold: Vec::new_in(OriginAlloc::new()),
        memo: HashMap::new(),
    };
    compiler.words.push(RawWord::nil());
    let head = compiler.pattern(heap, pattern)?;
    let Compiler {
        words, bins, cold, ..
    } = compiler;
    let clauses = vec![Clause::new(
        head,
        Vec::new(),
        vec![Expr::WholeRow],
        Dialect::Table,
    )];
    let simd_reject = build_program_simd_reject(&clauses);
    Ok(Program {
        clauses,
        slots: slots.len(),
        consts: DetachedRow::from_parts(words, bins, cold, RawWord::nil()),
        simd_reject,
    })
}

/// The numbers of the variables `head` binds.
fn head_variables(heap: &HeapMut<'_>, atoms: &AtomTable, head: RawWord, out: &mut BTreeSet<u32>) {
    let mut pending = vec![head];
    while let Some(w) = pending.pop() {
        if let Some(n) = variable_of(atoms, w) {
            out.insert(n);
        } else if heap.ptr_tag(w) == Some(TAG_CONS) {
            let (items, tail) = list_items(heap, w);
            pending.extend(items);
            pending.push(tail);
        } else if let Some(elems) = (heap.ptr_tag(w) == Some(TAG_TUPLE))
            .then(|| tuple_elems(heap, w))
            .flatten()
        {
            pending.extend(elems);
        } else if is_map(heap, w) {
            let pairs = crate::etf_wire::collect_map_pairs_iter(heap, w).unwrap_or_default();
            pending.extend(pairs.into_iter().map(|(_, v)| v));
        }
    }
}

fn is_map(heap: &HeapMut<'_>, w: RawWord) -> bool {
    heap.object_tail(w, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
}

struct Compiler<'a> {
    atoms: &'a AtomTable,
    dialect: Dialect,
    slots: &'a HashMap<u32, u32>,
    words: EtsWordVec,
    bins: EtsBinVec,
    cold: EtsColdVec,
    memo: HashMap<u64, RawWord>,
}

impl Compiler<'_> {
    fn literal(&mut self, heap: &mut HeapMut<'_>, w: RawWord) -> Result<RawWord, HeapErr> {
        copy_heap_to_slab_iter(
            heap,
            w,
            SPACE_LITERAL,
            &mut self.words,
            &mut self.bins,
            &mut self.cold,
            &mut self.memo,
        )
    }

    fn slot(&self, w: RawWord) -> Option<u32> {
        self.slots.get(&variable_of(self.atoms, w)?).copied()
    }

    fn atom_is(&self, w: RawWord, name: &str) -> bool {
        w.as_atom()
            .and_then(|id| self.atoms.resolve(id))
            .is_some_and(|n| n == name)
    }

    fn pattern(&mut self, heap: &mut HeapMut<'_>, w: RawWord) -> Result<Pat, HeapErr> {
        if w.is_nil() {
            return Ok(Pat::Nil);
        }
        if w.as_atom().is_some() {
            if self.atom_is(w, "_") {
                return Ok(Pat::Wildcard);
            }
            if let Some(slot) = self.slot(w) {
                return Ok(Pat::Var(slot));
            }
            return Ok(Pat::Literal(w));
        }
        match heap.ptr_tag(w) {
            Some(TAG_CONS) => {
                let (items, tail) = list_items(&*heap, w);
                let pats = items
                    .into_iter()
                    .map(|e| self.pattern(heap, e))
                    .collect::<Result<_, _>>()?;
                Ok(Pat::List(pats, Box::new(self.pattern(heap, tail)?)))
            }
            Some(TAG_TUPLE) => {
                let elems = tuple_elems(&*heap, w).ok_or(HeapErr::BadArg)?;
                let pats = elems
                    .into_iter()
                    .map(|e| self.pattern(heap, e))
                    .collect::<Result<_, _>>()?;
                Ok(Pat::Tuple(pats))
            }
            _ if w.0 == RawWord::EMPTY_TUPLE.0 => Ok(Pat::Tuple(Vec::new())),
            _ if is_map(heap, w) => {
                let pairs =
                    crate::etf_wire::collect_map_pairs_iter(heap, w).ok_or(HeapErr::BadArg)?;
                let mut out = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let key = self.literal(heap, k)?;
                    out.push((key, self.pattern(heap, v)?));
                }
                Ok(Pat::Map(out))
            }
            _ => Ok(Pat::Literal(self.literal(heap, w)?)),
        }
    }

    fn expr_list(&mut self, heap: &mut HeapMut<'_>, list: RawWord) -> Result<Vec<Expr>, HeapErr> {
        let (items, _) = list_items(&*heap, list);
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            // A trace body discards each action's value, and these two only build one.
            if self.dialect == Dialect::Trace && self.is_discarded_action(heap, item) {
                continue;
            }
            out.push(self.expr(heap, item)?);
        }
        Ok(out)
    }

    fn is_discarded_action(&self, heap: &HeapMut<'_>, w: RawWord) -> bool {
        tuple_elems(heap, w)
            .and_then(|e| e.first().copied())
            .is_some_and(|f| {
                self.atom_is(f, "process_dump") || self.atom_is(f, "current_stacktrace")
            })
    }

    fn exprs(&mut self, heap: &mut HeapMut<'_>, ws: &[RawWord]) -> Result<Vec<Expr>, HeapErr> {
        ws.iter().map(|&w| self.expr(heap, w)).collect()
    }

    fn expr(&mut self, heap: &mut HeapMut<'_>, w: RawWord) -> Result<Expr, HeapErr> {
        if w.as_atom().is_some() {
            if self.atom_is(w, "$_") {
                return Ok(Expr::WholeRow);
            }
            if self.atom_is(w, "$$") {
                return Ok(Expr::AllBindings);
            }
            if let Some(slot) = self.slot(w) {
                return Ok(Expr::Var(slot));
            }
            return Ok(Expr::Const(w));
        }
        match heap.ptr_tag(w) {
            Some(TAG_CONS) => {
                let (items, tail) = list_items(&*heap, w);
                let exprs = self.exprs(heap, &items)?;
                Ok(Expr::List(exprs, Box::new(self.expr(heap, tail)?)))
            }
            Some(TAG_TUPLE) => {
                let elems = tuple_elems(&*heap, w).ok_or(HeapErr::BadArg)?;
                self.tuple_expr(heap, &elems)
            }
            _ if is_map(heap, w) => {
                let pairs =
                    crate::etf_wire::collect_map_pairs_iter(heap, w).ok_or(HeapErr::BadArg)?;
                let flat = pairs.len() <= FLATMAP_LIMIT;
                let mut out = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let key = self.expr(heap, k)?;
                    out.push((key, self.expr(heap, v)?));
                }
                Ok(Expr::Map { flat, pairs: out })
            }
            _ if w.is_nil() || w.as_small().is_some() || w.0 == RawWord::EMPTY_TUPLE.0 => {
                Ok(Expr::Const(w))
            }
            _ => Ok(Expr::Const(self.literal(heap, w)?)),
        }
    }

    /// `{{...}}`, `{const, X}`, a boolean operator, a special form or a guard BIF.
    fn tuple_expr(&mut self, heap: &mut HeapMut<'_>, elems: &[RawWord]) -> Result<Expr, HeapErr> {
        if let [inner] = elems
            && let Some(inner) = tuple_elems(&*heap, *inner)
        {
            return Ok(Expr::Tuple(self.exprs(heap, &inner)?));
        }
        let (&first, args) = elems.split_first().ok_or(HeapErr::BadArg)?;
        let name = first
            .as_atom()
            .and_then(|id| self.atoms.resolve(id))
            .ok_or(HeapErr::BadArg)?;
        Ok(match name.as_str() {
            "const" => {
                let [value] = args else {
                    return Err(HeapErr::BadArg);
                };
                if value.as_atom().is_some() || value.is_nil() || value.as_small().is_some() {
                    Expr::Const(*value)
                } else {
                    Expr::Const(self.literal(heap, *value)?)
                }
            }
            "and" => Expr::And(self.exprs(heap, args)?),
            "or" => Expr::Or(self.exprs(heap, args)?),
            "andalso" | "andthen" => Expr::AndAlso(self.exprs(heap, args)?),
            "orelse" => Expr::OrElse(self.exprs(heap, args)?),
            other => match Form::lookup(other) {
                Some(form) => Expr::Form(form, self.exprs(heap, args)?),
                None => Expr::Call(
                    Bif::lookup(other, args.len()).ok_or(HeapErr::BadArg)?,
                    self.exprs(heap, args)?,
                ),
            },
        })
    }
}
