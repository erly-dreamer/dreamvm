//! The match-specification compiler's checks, as `db_match_set_lint` and
//! `db_match_compile` in OTP's `erl_db_util.c` run them with an error list.
//!
//! The checks read the spec where it sits in the process heap. The diagnostics
//! follow OTP's strings and traversal order. Map diagnostics follow the map's
//! own storage order. The order of checks follows the C control flow: the
//! checks over the whole spec come first, then each clause is compiled in turn
//! (head, guards, body) and the first clause with an error stops the
//! compilation, so only that clause reports. OTP 29 has no call site that raises
//! a warning; every diagnostic is an error.

use std::collections::BTreeSet;

use dreamvm_core_word::{
    AtomTable, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use super::{list_items, tuple_elems};
use crate::ets_full::TermSource;
use crate::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw, flatmap_or_hamt_get_in_heap_with_atoms,
};
use crate::hamt::map_put_raw_with_atoms;
use crate::region::{HeapErr, HeapMut};

/// `DMC_ERR_STR_LEN - 1`: the longest message the formatter keeps.
const MAX_MESSAGE: usize = 99;

/// Initial size of the variable table (`DMC_DEFAULT_SIZE`).
const DEFAULT_VARIABLES: u32 = 25;

/// Logical nesting limit for the input term. Includes the head and literals
/// under `{const, Value}`. Siblings and the length of a list spine add no depth.
pub(super) const MAX_DEPTH: usize = 4096;

/// Which match-spec dialect a spec is compiled for. `erlang:match_spec_test/3`
/// compiles a trace spec as a call-trace spec with trace operations allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// `ets` and `dets`: the body returns a value.
    Table,
    /// Call tracing: the head is matched against an argument list.
    Trace,
}

/// The trace special forms a trace event's spec may use: the `DCOMP_CALL_TRACE`
/// and `DCOMP_ALLOW_TRACE_OPS` compile flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    /// `caller`, `caller_line` and `current_stacktrace`: call tracing only.
    pub call_trace: bool,
    /// The forms that read or change trace state: everything but `receive`.
    pub trace_ops: bool,
}

impl Permissions {
    /// Call tracing, and `erlang:match_spec_test/3`.
    pub const CALL: Self = Self {
        call_trace: true,
        trace_ops: true,
    };
    /// `erlang:trace_pattern(send, ...)`.
    pub const SEND: Self = Self {
        call_trace: false,
        trace_ops: true,
    };
    /// `erlang:trace_pattern('receive', ...)`.
    pub const RECEIVE: Self = Self {
        call_trace: false,
        trace_ops: false,
    };
}

/// Why a spec does not compile.
#[derive(Debug, PartialEq, Eq)]
pub enum LintError {
    /// Compile diagnostics, including a refusal to build a map with duplicate keys.
    Diagnostics(Vec<Vec<u8>>),
    /// The spec exceeds the compiler's nesting or atom admission limits.
    SystemLimit,
}

/// `db_match_set_lint`: runs OTP's compile-time checks on the spec at `spec`.
/// Returns the spec to compile: `spec` itself or, when OTP's compiler renumbers
/// the variables, the renumbered copy, which is allocated in `heap`.
///
/// # Errors
/// [`LintError::Diagnostics`] when a check fails, [`LintError::SystemLimit`] when
/// the spec nests too deep or atom admission fails during variable renumbering.
pub fn lint(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    spec: RawWord,
    dialect: Dialect,
    permissions: Permissions,
) -> Result<RawWord, LintError> {
    if nests_deeper_than(heap, spec, MAX_DEPTH) {
        return Err(LintError::SystemLimit);
    }
    let mut spec = spec;
    let mut translation: Option<Vec<u32>> = None;
    loop {
        let mut linter = Linter {
            heap: &*heap,
            atoms,
            dialect,
            permissions,
            size: translation.as_ref().map_or(DEFAULT_VARIABLES, |t| {
                u32::try_from(t.len()).unwrap_or(u32::MAX)
            }),
            translation: translation.as_deref(),
            bound: Vec::new(),
            is_guard: false,
            diagnostics: Vec::new(),
        };
        match linter.run(spec) {
            Run::Clean => return Ok(spec),
            Run::Failed => return Err(LintError::Diagnostics(linter.diagnostics)),
            Run::Renumber => {
                // `match_compact`: number the variables used anywhere in the spec
                // 0, 1, 2, ... in increasing order of their numbers, and compile
                // the renamed spec from the start.
                let mut used = BTreeSet::new();
                collect_variables(&*heap, atoms, spec, &mut used);
                let sorted: Vec<u32> = used.into_iter().collect();
                spec = rename_variables(heap, atoms, spec, &sorted)?;
                translation = Some(sorted);
            }
        }
    }
}

/// `db_is_variable`: `$` followed by `0`, or by a number with no leading zero.
/// The value is accumulated in a C `int`, so it wraps and can come out negative,
/// which is "not a variable".
#[must_use]
pub fn variable_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('$')?;
    let bytes = digits.as_bytes();
    let first = *bytes.first()?;
    if first == b'0' {
        return (bytes.len() == 1).then_some(0);
    }
    if !first.is_ascii_digit() {
        return None;
    }
    let mut n: i32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n.wrapping_mul(10).wrapping_add(i32::from(b - b'0'));
    }
    u32::try_from(n).ok()
}

/// The variable number of the atom `w`, if it is a variable.
pub(crate) fn variable_of(atoms: &AtomTable, w: RawWord) -> Option<u32> {
    let name = atoms.resolve(w.as_atom()?)?;
    variable_number(&name)
}

/// What the checks see of a term.
enum Shape {
    Nil,
    Atom,
    /// An integer with its value when represented as a small.
    Int(Option<i64>),
    Tuple(Vec<RawWord>),
    /// A non-empty list: its elements and whatever ends it.
    List(Vec<RawWord>, RawWord),
    Map(Vec<(RawWord, RawWord)>),
    Other,
}

fn shape(heap: &HeapMut<'_>, w: RawWord) -> Shape {
    if w.is_nil() {
        return Shape::Nil;
    }
    if w.as_atom().is_some() {
        return Shape::Atom;
    }
    if let Some(n) = w.as_small() {
        return Shape::Int(Some(n));
    }
    if crate::bigint::is_integer_in_heap(heap, w) {
        return Shape::Int(None);
    }
    match heap.ptr_tag(w) {
        Some(TAG_CONS) => {
            let (items, tail) = list_items(heap, w);
            Shape::List(items, tail)
        }
        _ if w.0 == RawWord::EMPTY_TUPLE.0 => Shape::Tuple(Vec::new()),
        Some(TAG_TUPLE) => Shape::Tuple(tuple_elems(heap, w).unwrap_or_default()),
        Some(TAG_BOXED) if is_map(heap, w) => {
            Shape::Map(crate::etf_wire::collect_map_pairs_iter(heap, w).unwrap_or_default())
        }
        _ => Shape::Other,
    }
}

fn is_map(heap: &HeapMut<'_>, w: RawWord) -> bool {
    heap.object_tail(w, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
}

/// Whether `w` nests deeper than `limit`: each element of a tuple, list or map
/// sits one level below its container.
pub(super) fn nests_deeper_than(heap: &HeapMut<'_>, w: RawWord, limit: usize) -> bool {
    let mut pending = vec![(w, 0_usize)];
    while let Some((w, depth)) = pending.pop() {
        if depth > limit {
            return true;
        }
        match shape(heap, w) {
            Shape::List(items, tail) => {
                pending.extend(items.into_iter().map(|e| (e, depth + 1)));
                pending.push((tail, depth + 1));
            }
            Shape::Tuple(elems) => pending.extend(elems.into_iter().map(|e| (e, depth + 1))),
            Shape::Map(pairs) => {
                for (k, v) in pairs {
                    pending.push((k, depth + 1));
                    pending.push((v, depth + 1));
                }
            }
            _ => {}
        }
    }
    false
}

fn collect_variables(heap: &HeapMut<'_>, atoms: &AtomTable, w: RawWord, used: &mut BTreeSet<u32>) {
    let mut pending = vec![w];
    while let Some(w) = pending.pop() {
        match shape(heap, w) {
            Shape::Atom => used.extend(variable_of(atoms, w)),
            Shape::List(items, tail) => {
                pending.extend(items);
                pending.push(tail);
            }
            Shape::Tuple(elems) => pending.extend(elems),
            Shape::Map(pairs) => pairs.into_iter().for_each(|(k, v)| pending.extend([k, v])),
            _ => {}
        }
    }
}

/// A copy of `w` with each variable renamed to its index in `sorted`, as
/// `match_compact` renames the whole spec, constants included. A part with no
/// variable in it is shared, not copied.
fn rename_variables(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    w: RawWord,
    sorted: &[u32],
) -> Result<RawWord, LintError> {
    Ok(match shape(heap, w) {
        Shape::Atom => match variable_of(atoms, w).and_then(|n| sorted.binary_search(&n).ok()) {
            Some(index) => RawWord::atom(
                atoms
                    .try_intern(&format!("${index}"))
                    .map_err(|_| LintError::SystemLimit)?,
            ),
            None => w,
        },
        Shape::Tuple(elems) if !elems.is_empty() => {
            let renamed = elems
                .iter()
                .map(|&e| rename_variables(heap, atoms, e, sorted))
                .collect::<Result<Vec<_>, _>>()?;
            if renamed == elems {
                w
            } else {
                heap.alloc_tuple(&renamed)
            }
        }
        Shape::List(items, tail) => {
            let mut list = rename_variables(heap, atoms, tail, sorted)?;
            let mut changed = list != tail;
            let mut renamed = Vec::with_capacity(items.len());
            for &item in &items {
                let r = rename_variables(heap, atoms, item, sorted)?;
                changed |= r != item;
                renamed.push(r);
            }
            if !changed {
                return Ok(w);
            }
            for &item in renamed.iter().rev() {
                list = heap.alloc_cons(item, list);
            }
            list
        }
        Shape::Map(pairs) => {
            let mut renamed = Vec::with_capacity(pairs.len());
            for &(k, v) in &pairs {
                renamed.push((
                    rename_variables(heap, atoms, k, sorted)?,
                    rename_variables(heap, atoms, v, sorted)?,
                ));
            }
            if renamed == pairs {
                return Ok(w);
            }
            let mut map = alloc_flatmap_pairs_raw(heap, &[]).map_err(|_| LintError::SystemLimit)?;
            for (k, v) in renamed {
                match flatmap_or_hamt_get_in_heap_with_atoms(heap, Some(atoms), map, k) {
                    Err(HeapErr::BadKey) => {}
                    Ok(_) => {
                        return Err(LintError::Diagnostics(vec![
                            b"Variable renumbering produces duplicate map keys.".to_vec(),
                        ]));
                    }
                    Err(_) => return Err(LintError::SystemLimit),
                }
                map = map_put_raw_with_atoms(heap, Some(atoms), map, k, v)
                    .map_err(|_| LintError::SystemLimit)?;
            }
            map
        }
        _ => w,
    })
}

/// Which compile flags a trace special form needs (`check_trace`'s `need_cflags`).
#[derive(Clone, Copy)]
enum Need {
    Nothing,
    TraceOps,
    CallTrace,
}

/// A clause's head as the compiler walks it.
enum Head {
    /// A trace clause's argument list, as the elements of a tuple.
    Arguments(Vec<RawWord>),
    Term(RawWord),
}

struct Clause {
    head: Head,
    guard: RawWord,
    body: RawWord,
}

enum Run {
    Clean,
    /// A variable number the table cannot hold: renumber and start over.
    Renumber,
    Failed,
}

enum HeadWalk {
    Done,
    Renumber,
    /// An error ended the compilation.
    Abort,
}

struct Linter<'h, 'b, 'a> {
    heap: &'h HeapMut<'b>,
    atoms: &'a AtomTable,
    dialect: Dialect,
    permissions: Permissions,
    /// `heap->size`: variable numbers at or above it make the compiler renumber.
    size: u32,
    /// `var_trans`: the original number of each renumbered variable.
    translation: Option<&'a [u32]>,
    bound: Vec<bool>,
    is_guard: bool,
    diagnostics: Vec<Vec<u8>>,
}

impl Linter<'_, '_, '_> {
    fn shape(&self, w: RawWord) -> Shape {
        shape(self.heap, w)
    }

    fn atom_name(&self, w: RawWord) -> Option<String> {
        self.atoms.resolve(w.as_atom()?)
    }

    fn is_atom(&self, w: RawWord, name: &str) -> bool {
        self.atom_name(w).is_some_and(|n| n == name)
    }

    fn variable(&self, w: RawWord) -> Option<u32> {
        variable_of(self.atoms, w)
    }

    fn error(&mut self, text: &str) {
        self.diagnostics.push(text.as_bytes().to_vec());
    }

    /// An error whose text holds a printed term: `before`, `term`, `after`.
    fn term_error(&mut self, before: &str, term: RawWord, after: &str) {
        let mut text = before.as_bytes().to_vec();
        // OTP formats the message into a fixed buffer; the term printer stops at its size.
        text.extend(
            crate::term_printer::render_term(
                self.heap,
                self.atoms,
                None,
                term,
                i64::from(i32::MAX),
                Some(MAX_MESSAGE),
            )
            .unwrap_or_default(),
        );
        text.extend_from_slice(after.as_bytes());
        text.truncate(MAX_MESSAGE);
        self.diagnostics.push(text);
    }

    fn run(&mut self, spec: RawWord) -> Run {
        let Some(clauses) = self.split(spec) else {
            return Run::Failed;
        };
        for clause in &clauses {
            match self.clause(clause) {
                Run::Clean => {}
                other => return other,
            }
        }
        Run::Clean
    }

    /// `db_match_set_lint` up to the compiler: the checks on the spec's shape.
    fn split(&mut self, spec: RawWord) -> Option<Vec<Clause>> {
        let Shape::List(items, tail) = self.shape(spec) else {
            self.error("Match programs are not in a list.");
            return None;
        };
        if !tail.is_nil() {
            self.error("Match programs are not in a proper list.");
            return None;
        }
        let mut clauses = Vec::with_capacity(items.len());
        for item in items {
            let Shape::Tuple(parts) = self.shape(item) else {
                self.error("Match program part is not a tuple of arity 3.");
                return None;
            };
            let [head, guard, body] = parts[..] else {
                self.error("Match program part is not a tuple of arity 3.");
                return None;
            };
            let head = match (self.dialect, self.shape(head)) {
                (Dialect::Trace, Shape::Nil) => Head::Arguments(Vec::new()),
                (Dialect::Trace, Shape::List(args, tail)) => {
                    if !tail.is_nil() && !self.is_atom(tail, "_") {
                        self.term_error("Match expression part ", head, " is not a proper list.");
                        return None;
                    }
                    Head::Arguments(args)
                }
                _ => Head::Term(head),
            };
            clauses.push(Clause { head, guard, body });
        }
        Some(clauses)
    }

    /// One clause of `db_match_compile`.
    fn clause(&mut self, clause: &Clause) -> Run {
        self.bound = vec![false; self.size as usize];
        let walk = match &clause.head {
            Head::Arguments(args) => self.head_elements(args),
            Head::Term(head) => self.head(*head),
        };
        match walk {
            HeadWalk::Done => {}
            HeadWalk::Abort => return Run::Failed,
            HeadWalk::Renumber => return Run::Renumber,
        }
        if self.dialect == Dialect::Trace
            && let Head::Term(head) = clause.head
            && !matches!(self.shape(head), Shape::Tuple(_))
            && self.variable(head).is_none()
            && !self.is_atom(head, "_")
        {
            self.error("Match head is invalid in this context.");
            return Run::Failed;
        }
        self.is_guard = true;
        self.guard_list(clause.guard);
        self.is_guard = false;
        if self.dialect == Dialect::Table && !matches!(self.shape(clause.body), Shape::List(..)) {
            self.error("Body clause does not return anything.");
            return Run::Failed;
        }
        self.guard_list(clause.body);
        if self.diagnostics.is_empty() {
            Run::Clean
        } else {
            Run::Failed
        }
    }

    /// Visits a head the way `db_match_compile` does: a term's own elements first,
    /// its nested structures afterwards.
    fn head(&mut self, head: RawWord) -> HeadWalk {
        let mut pending = vec![head];
        while let Some(t) = pending.pop() {
            match self.shape(t) {
                Shape::Map(pairs) => {
                    for (key, value) in pairs {
                        if self.variable(key).is_some() {
                            self.error("Variable found in map key.");
                            return HeadWalk::Abort;
                        }
                        if self.is_atom(key, "_") {
                            self.error("Underscore found in map key.");
                            return HeadWalk::Abort;
                        }
                        if let Some(stop) = self.one_term(value, &mut pending) {
                            return stop;
                        }
                    }
                }
                Shape::Tuple(elems) => {
                    for e in elems {
                        if let Some(stop) = self.one_term(e, &mut pending) {
                            return stop;
                        }
                    }
                }
                Shape::List(items, tail) => {
                    for item in items {
                        if let Some(stop) = self.one_term(item, &mut pending) {
                            return stop;
                        }
                    }
                    if let Some(stop) = self.one_term(tail, &mut pending) {
                        return stop;
                    }
                }
                _ => {
                    if let Some(stop) = self.one_term(t, &mut pending) {
                        return stop;
                    }
                }
            }
        }
        HeadWalk::Done
    }

    /// A trace head: the argument patterns, as the elements of one tuple.
    fn head_elements(&mut self, args: &[RawWord]) -> HeadWalk {
        let mut pending = Vec::new();
        for &e in args {
            if let Some(stop) = self.one_term(e, &mut pending) {
                return stop;
            }
        }
        while let Some(next) = pending.pop() {
            match self.head(next) {
                HeadWalk::Done => {}
                stop => return stop,
            }
        }
        HeadWalk::Done
    }

    /// `dmc_one_term`.
    fn one_term(&mut self, term: RawWord, pending: &mut Vec<RawWord>) -> Option<HeadWalk> {
        if let Some(n) = self.variable(term) {
            if n >= self.size {
                return Some(HeadWalk::Renumber);
            }
            self.bound[n as usize] = true;
        } else if matches!(self.heap.ptr_tag(term), Some(TAG_CONS | TAG_TUPLE))
            || is_map(self.heap, term)
        {
            pending.push(term);
        }
        None
    }

    /// `compile_guard_expr`: a guard or body list.
    fn guard_list(&mut self, list: RawWord) {
        match self.shape(list) {
            Shape::Nil => {}
            Shape::List(items, tail) => {
                for item in items {
                    self.expr(item);
                }
                if !tail.is_nil() {
                    self.error("Match expression is not a proper list.");
                }
            }
            _ => self.error("Match expression is not a list."),
        }
    }

    /// `dmc_expr`.
    fn expr(&mut self, t: RawWord) {
        match self.shape(t) {
            Shape::List(items, tail) => {
                for item in items {
                    self.expr(item);
                }
                self.expr(tail);
            }
            Shape::Map(pairs) => self.map(&pairs),
            Shape::Tuple(elems) => {
                if let [inner] = elems.as_slice()
                    && let Some(inner) = tuple_elems(self.heap, *inner)
                {
                    self.array(&inner);
                } else if let Some(first) = elems.first()
                    && first.is_atom()
                    && self.variable(*first).is_none()
                {
                    self.function(t, &elems);
                } else {
                    self.term_error(
                        "",
                        t,
                        " is neither a function call, nor a tuple (tuples are written {{ ... }}).",
                    );
                }
            }
            Shape::Atom => {
                if let Some(n) = self.variable(t) {
                    self.check_bound(n);
                }
            }
            _ => {}
        }
    }

    /// `dmc_array`: elements are compiled last to first.
    fn array(&mut self, elems: &[RawWord]) {
        for &e in elems.iter().rev() {
            self.expr(e);
        }
    }

    /// `dmc_map`: a flatmap compiles its values and then its keys, each last to
    /// first. A hash map compiles its pairs last to first, each key before its
    /// value. Each traversal follows the map's storage order.
    fn map(&mut self, pairs: &[(RawWord, RawWord)]) {
        if pairs.len() <= MAX_FLATMAP_ARITY {
            for &(_, value) in pairs.iter().rev() {
                self.expr(value);
            }
            for &(key, _) in pairs.iter().rev() {
                self.expr(key);
            }
        } else {
            for &(key, value) in pairs.iter().rev() {
                self.expr(key);
                self.expr(value);
            }
        }
    }

    /// `dmc_variable`.
    fn check_bound(&mut self, n: u32) {
        let bound = self.bound.get(n as usize).copied().unwrap_or(false);
        if !bound {
            let shown = self
                .translation
                .and_then(|t| t.get(n as usize))
                .copied()
                .unwrap_or(n);
            self.error(&format!("Variable ${shown} is unbound."));
        }
    }

    /// `check_trace`: whether a trace-only special form may be used here. `guard_ok`
    /// says whether it is allowed in a guard.
    fn trace_form(&mut self, name: &str, guard_ok: bool, need: Need) -> bool {
        if self.dialect != Dialect::Trace {
            self.error(&format!("Special form '{name}' used in wrong dialect."));
            return false;
        }
        let allowed = match need {
            Need::Nothing => true,
            Need::TraceOps => self.permissions.trace_ops,
            Need::CallTrace => self.permissions.trace_ops && self.permissions.call_trace,
        };
        if !allowed {
            // OTP's own wording.
            self.error(&format!(
                "Special form '{name}' not allow for this trace event."
            ));
            return false;
        }
        if self.is_guard && !guard_ok {
            self.error(&format!("Special form '{name}' called in guard context."));
            return false;
        }
        true
    }

    /// `dmc_fun`: a special form or a call of a guard BIF.
    fn function(&mut self, t: RawWord, elems: &[RawWord]) {
        let arity = elems.len();
        let Some(name) = self.atom_name(elems[0]) else {
            return;
        };
        let wrong_count = |this: &mut Self, what: &str, qualifier: &str| {
            this.term_error(
                &format!("Special form '{what}' called with {qualifier} in "),
                t,
                ".",
            );
        };
        match name.as_str() {
            "const" => {
                if arity != 2 {
                    wrong_count(self, "const", "more than one argument");
                }
            }
            "and" | "or" => {
                if arity < 2 {
                    self.term_error(
                        &format!("Special form '{name}' called without arguments in "),
                        t,
                        ".",
                    );
                } else {
                    self.array(&elems[1..]);
                }
            }
            "andalso" | "andthen" | "orelse" => {
                if arity < 2 {
                    let shown = if name == "orelse" {
                        "orelse"
                    } else {
                        "andalso"
                    };
                    self.term_error(
                        &format!("Special form '{shown}' called without arguments in "),
                        t,
                        ".",
                    );
                } else {
                    for &e in &elems[1..] {
                        self.expr(e);
                    }
                }
            }
            "self" => {
                if arity != 1 {
                    wrong_count(self, "self", "arguments");
                }
            }
            "message" | "display" | "silent" => {
                let need = if name == "silent" {
                    Need::TraceOps
                } else {
                    Need::Nothing
                };
                if !self.trace_form(&name, false, need) {
                    return;
                }
                if arity != 2 {
                    wrong_count(self, &name, "wrong number of arguments");
                } else {
                    self.expr(elems[1]);
                }
            }
            "return_trace" | "exception_trace" => {
                if self.trace_form(&name, false, Need::Nothing) && arity != 1 {
                    wrong_count(self, &name, "arguments");
                }
            }
            "is_seq_trace" => {
                if self.trace_form("is_seq_trace", true, Need::TraceOps) && arity != 1 {
                    wrong_count(self, "is_seq_trace", "arguments");
                }
            }
            "get_seq_token" | "process_dump" | "caller" | "caller_line" => {
                let need = if name.starts_with("caller") {
                    Need::CallTrace
                } else {
                    Need::TraceOps
                };
                if self.trace_form(&name, false, need) && arity != 1 {
                    wrong_count(self, &name, "arguments");
                }
            }
            "set_seq_token" => {
                // OTP uses the older name for context errors and the form's
                // actual name for arity errors.
                if !self.trace_form("set_seq_trace", false, Need::TraceOps) {
                    return;
                }
                if arity != 3 {
                    wrong_count(self, "set_seq_token", "wrong number of arguments");
                } else {
                    self.array(&elems[1..]);
                }
            }
            "enable_trace" | "disable_trace" => {
                if !self.trace_form(&name, false, Need::TraceOps) {
                    return;
                }
                if matches!(arity, 2 | 3) {
                    self.array(&elems[1..]);
                } else {
                    wrong_count(self, &name, "wrong number of arguments");
                }
            }
            "trace" => {
                if !self.trace_form("trace", false, Need::TraceOps) {
                    return;
                }
                if matches!(arity, 3 | 4) {
                    self.array(&elems[1..]);
                } else {
                    wrong_count(self, "trace", "wrong number of arguments");
                }
            }
            "current_stacktrace" => {
                if !self.trace_form("current_stacktrace", false, Need::CallTrace) {
                    return;
                }
                // The optional depth is a literal non-negative small integer.
                match arity {
                    1 => {}
                    2 => match self.shape(elems[1]) {
                        Shape::Int(Some(n)) => {
                            if n < 0 {
                                self.error(
                                    "Special form 'current_stacktrace' called with negative integer argument.",
                                );
                            }
                        }
                        _ => self.error(
                            "Special form 'current_stacktrace' called with non small argument.",
                        ),
                    },
                    _ => wrong_count(self, "current_stacktrace", "wrong number of arguments"),
                }
            }
            _ => self.guard_bif(&name, elems),
        }
    }

    /// The tail of `dmc_fun`: look the function up in the guard BIF table.
    fn guard_bif(&mut self, name: &str, elems: &[RawWord]) {
        let arity = elems.len() - 1;
        // With a fake-destructive compile `set_tcw` is the table's `set_tcw_fake`.
        let lookup = if name == "set_tcw" {
            "set_tcw_fake"
        } else {
            name
        };
        let Some(bif) = super::bif::lookup(lookup, arity) else {
            self.term_error("Function ", elems[0], &format!("/{arity} does_not_exist."));
            return;
        };
        if !bif.allowed(self.dialect, self.is_guard) {
            self.term_error(
                "Function ",
                elems[0],
                &format!("/{arity} cannot be called in this context."),
            );
            return;
        }
        self.array(&elems[1..]);
    }
}
