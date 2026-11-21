//! Compiling a linted spec from the process heap into the program the
//! evaluator in [`super::run`] executes: `db_match_compile`'s code generation.
//!
//! Constants are copied once into a `SPACE_LITERAL` slab owned by the program.
//! Variables are numbered densely per spec, in the order of their `$N` numbers,
//! so a spec's bindings buffer holds exactly the variables its heads bind.

use std::collections::{BTreeSet, HashMap};

use dreamvm_core_word::{
    AtomTable, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, RawWord, SPACE_LITERAL, TAG_BOXED,
    TAG_CONS, TAG_TUPLE,
};

use super::lint::{Dialect, variable_of};
use super::print::{list_items, tuple_elems};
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

/// One compiled clause.
#[derive(Clone, Debug)]
pub(crate) struct Clause {
    pub head: Pat,
    pub guards: Vec<Expr>,
    pub body: Vec<Expr>,
}

/// A compiled spec: its clauses, the number of variable slots its bindings
/// buffer needs, and the constants its code refers to.
pub(crate) struct Program {
    pub clauses: Vec<Clause>,
    pub slots: usize,
    pub consts: DetachedRow,
}

impl Program {
    /// A program of `clauses` that uses no constants.
    pub(crate) fn without_constants(clauses: Vec<Clause>, slots: usize) -> Self {
        let mut words: EtsWordVec = Vec::with_capacity_in(1, OriginAlloc::new());
        words.push(RawWord::nil());
        Self {
            clauses,
            slots,
            consts: DetachedRow {
                words,
                shared_bins: Vec::new_in(OriginAlloc::new()),
                cold_refs: Vec::new_in(OriginAlloc::new()),
                root: RawWord::nil(),
            },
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
        clauses.push(Clause { head, guards, body });
    }
    let Compiler {
        mut words,
        mut bins,
        cold,
        ..
    } = compiler;
    words.shrink_to_fit();
    bins.shrink_to_fit();
    Ok(Program {
        clauses,
        slots: slots.len(),
        consts: DetachedRow {
            words,
            shared_bins: bins,
            cold_refs: cold,
            root: RawWord::nil(),
        },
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
    Ok(Program {
        clauses: vec![Clause {
            head,
            guards: Vec::new(),
            body: vec![Expr::WholeRow],
        }],
        slots: slots.len(),
        consts: DetachedRow {
            words,
            shared_bins: bins,
            cold_refs: cold,
            root: RawWord::nil(),
        },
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
