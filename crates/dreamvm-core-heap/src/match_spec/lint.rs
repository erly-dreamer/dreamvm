//! The match-specification compiler's checks, as `db_match_set_lint` and
//! `db_match_compile` in OTP's `erl_db_util.c` run them with an error list.
//!
//! The diagnostics are OTP's strings, in OTP's order. The order follows the C
//! control flow: the checks over the whole spec come first, then each clause is
//! compiled in turn (head, guards, body) and the first clause with an error stops
//! the compilation, so only that clause reports. OTP 29 has no call site that
//! raises a warning; every diagnostic is an error.

use super::term::{Term, is_otp_small, print_limited};
use num_traits::Signed;

/// `DMC_ERR_STR_LEN - 1`: the longest message the formatter keeps.
const MAX_MESSAGE: usize = 99;

/// Initial size of the variable table (`DMC_DEFAULT_SIZE`).
const DEFAULT_VARIABLES: u32 = 25;

/// Which match-spec dialect a spec is compiled for. `erlang:match_spec_test/3`
/// compiles a trace spec as a call-trace spec with trace operations allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// `ets` and `dets`: the body returns a value.
    Table,
    /// Call tracing: the head is matched against an argument list.
    Trace,
}

/// One clause of a spec that passed the checks.
#[derive(Clone, Debug)]
pub struct Clause {
    /// For [`Dialect::Trace`] the argument list as a tuple (or a lone variable or `_`).
    pub head: Term,
    pub guard: Term,
    pub body: Term,
    /// The argument list ended in `'_'`: it matches any arity from the tuple's up.
    pub prefix: bool,
}

/// A spec that lints clean, ready to run. Variables are renumbered as OTP does when
/// a head uses a number the initial variable table cannot hold.
#[derive(Clone, Debug)]
pub struct Program {
    pub clauses: Vec<Clause>,
    /// After a renumbering, the original number of each variable, by its new one.
    pub renumbered: Option<Vec<u32>>,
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

/// Which compile flags a trace special form needs (`check_trace`'s `need_cflags`).
#[derive(Clone, Copy)]
enum Need {
    Nothing,
    TraceOps,
    CallTrace,
}

/// Lints `spec` as `erlang:match_spec_test/3` does: a trace spec may use every
/// form. `Ok` holds the clauses to run; `Err` holds the error messages.
pub fn lint(spec: &Term, dialect: Dialect) -> Result<Program, Vec<Vec<u8>>> {
    lint_with(spec, dialect, Permissions::CALL)
}

/// Lints `spec` for a trace event that allows only `permissions`.
pub fn lint_with(
    spec: &Term,
    dialect: Dialect,
    permissions: Permissions,
) -> Result<Program, Vec<Vec<u8>>> {
    let mut linter = Linter::new(dialect, permissions);
    let Some(clauses) = linter.split(spec) else {
        return Err(linter.diagnostics);
    };
    linter.compile(clauses)
}

struct Linter {
    dialect: Dialect,
    permissions: Permissions,
    /// `heap->size`: variable numbers at or above it make the compiler renumber.
    size: u32,
    /// `var_trans`: the original number of each renumbered variable.
    translation: Option<Vec<u32>>,
    bound: Vec<bool>,
    is_guard: bool,
    diagnostics: Vec<Vec<u8>>,
}

enum ClauseCheck {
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

impl Linter {
    fn new(dialect: Dialect, permissions: Permissions) -> Self {
        Self {
            dialect,
            permissions,
            size: DEFAULT_VARIABLES,
            translation: None,
            bound: Vec::new(),
            is_guard: false,
            diagnostics: Vec::new(),
        }
    }

    fn error(&mut self, text: &str) {
        self.diagnostics.push(text.as_bytes().to_vec());
    }

    /// An error whose text holds a printed term: `before`, `term`, `after`.
    fn term_error(&mut self, before: &str, term: &Term, after: &str) {
        let mut text = before.as_bytes().to_vec();
        text.extend(print_limited(term, MAX_MESSAGE));
        text.extend_from_slice(after.as_bytes());
        text.truncate(MAX_MESSAGE);
        self.diagnostics.push(text);
    }

    /// `db_match_set_lint` up to the compiler: the checks on the spec's shape.
    fn split(&mut self, spec: &Term) -> Option<Vec<Clause>> {
        let Term::List(items, tail) = spec else {
            self.error("Match programs are not in a list.");
            return None;
        };
        if !matches!(**tail, Term::Nil) {
            self.error("Match programs are not in a proper list.");
            return None;
        }
        let mut clauses = Vec::with_capacity(items.len());
        for item in items {
            let Some([head, guard, body]) =
                item.as_tuple().and_then(|t| <&[Term; 3]>::try_from(t).ok())
            else {
                self.error("Match program part is not a tuple of arity 3.");
                return None;
            };
            let (head, prefix) =
                if self.dialect == Dialect::Trace && matches!(head, Term::List(..) | Term::Nil) {
                    let (items, tail) = match head {
                        Term::List(items, tail) => (items.clone(), &**tail),
                        _ => (Vec::new(), head),
                    };
                    let prefix = tail.is_atom("_");
                    if !prefix && !matches!(tail, Term::Nil) {
                        self.term_error("Match expression part ", head, " is not a proper list.");
                        return None;
                    }
                    (Term::Tuple(items), prefix)
                } else {
                    (head.clone(), false)
                };
            clauses.push(Clause {
                head,
                guard: guard.clone(),
                body: body.clone(),
                prefix,
            });
        }
        Some(clauses)
    }

    /// `db_match_compile`.
    fn compile(&mut self, mut clauses: Vec<Clause>) -> Result<Program, Vec<Vec<u8>>> {
        let mut index = 0;
        while index < clauses.len() {
            match self.clause(&clauses[index]) {
                ClauseCheck::Clean => index += 1,
                ClauseCheck::Failed => return Err(std::mem::take(&mut self.diagnostics)),
                ClauseCheck::Renumber => {
                    self.renumber(&mut clauses);
                    index = 0;
                }
            }
        }
        Ok(Program {
            clauses,
            renumbered: self.translation.take(),
        })
    }

    fn clause(&mut self, clause: &Clause) -> ClauseCheck {
        self.bound = vec![false; self.size as usize];
        match self.head(&clause.head) {
            HeadWalk::Done => {}
            HeadWalk::Abort => return ClauseCheck::Failed,
            HeadWalk::Renumber => return ClauseCheck::Renumber,
        }
        if self.dialect == Dialect::Trace
            && !matches!(clause.head, Term::Tuple(_))
            && clause.head.variable().is_none()
            && !clause.head.is_atom("_")
        {
            self.error("Match head is invalid in this context.");
            return ClauseCheck::Failed;
        }
        self.is_guard = true;
        self.guard_list(&clause.guard);
        self.is_guard = false;
        if self.dialect == Dialect::Table && !clause.body.is_cons() {
            self.error("Body clause does not return anything.");
            return ClauseCheck::Failed;
        }
        self.guard_list(&clause.body);
        if self.diagnostics.is_empty() {
            ClauseCheck::Clean
        } else {
            ClauseCheck::Failed
        }
    }

    /// `match_compact`: numbers the variables used anywhere in the spec 0, 1, 2, ...
    /// in increasing order of their original numbers, and remembers the originals.
    fn renumber(&mut self, clauses: &mut [Clause]) {
        let mut used = std::collections::BTreeSet::new();
        for c in clauses.iter() {
            for t in [&c.head, &c.guard, &c.body] {
                collect_variables(t, &mut used);
            }
        }
        let translation: Vec<u32> = used.into_iter().collect();
        for c in clauses.iter_mut() {
            for t in [&mut c.head, &mut c.guard, &mut c.body] {
                rename_variables(t, &translation);
            }
        }
        self.size = u32::try_from(translation.len()).unwrap_or(u32::MAX);
        self.translation = Some(translation);
    }

    /// Visits a head the way `db_match_compile` does: a term's own elements first,
    /// its nested structures afterwards.
    fn head(&mut self, head: &Term) -> HeadWalk {
        let mut pending: Vec<&Term> = Vec::new();
        let mut t = head;
        loop {
            match t {
                Term::Map(pairs) => {
                    for (key, value) in pairs {
                        if key.variable().is_some() {
                            self.error("Variable found in map key.");
                            return HeadWalk::Abort;
                        }
                        if key.is_atom("_") {
                            self.error("Underscore found in map key.");
                            return HeadWalk::Abort;
                        }
                        if let Some(stop) = self.one_term(value, &mut pending) {
                            return stop;
                        }
                    }
                }
                Term::Tuple(elems) => {
                    for e in elems {
                        if let Some(stop) = self.one_term(e, &mut pending) {
                            return stop;
                        }
                    }
                }
                Term::List(items, tail) => {
                    for item in items {
                        if let Some(stop) = self.one_term(item, &mut pending) {
                            return stop;
                        }
                    }
                    t = &**tail;
                    continue;
                }
                other => {
                    if let Some(stop) = self.one_term(other, &mut pending) {
                        return stop;
                    }
                }
            }
            match pending.pop() {
                Some(next) => t = next,
                None => return HeadWalk::Done,
            }
        }
    }

    /// `dmc_one_term`.
    fn one_term<'t>(&mut self, term: &'t Term, pending: &mut Vec<&'t Term>) -> Option<HeadWalk> {
        match term {
            Term::Atom(_) => {
                if let Some(n) = term.variable() {
                    if n >= self.size {
                        return Some(HeadWalk::Renumber);
                    }
                    let n = n as usize;
                    if n >= self.bound.len() {
                        self.bound.resize(n + 1, false);
                    }
                    self.bound[n] = true;
                }
            }
            Term::List(..) | Term::Tuple(_) | Term::Map(_) => pending.push(term),
            _ => {}
        }
        None
    }

    /// `compile_guard_expr`: a guard or body list.
    fn guard_list(&mut self, list: &Term) {
        if matches!(list, Term::Nil) {
            return;
        }
        let Term::List(items, tail) = list else {
            self.error("Match expression is not a list.");
            return;
        };
        for item in items {
            self.expr(item);
        }
        if !matches!(**tail, Term::Nil) {
            self.error("Match expression is not a proper list.");
        }
    }

    /// `dmc_expr`.
    fn expr(&mut self, t: &Term) {
        match t {
            Term::List(items, tail) => {
                for item in items {
                    self.expr(item);
                }
                self.expr(tail);
            }
            Term::Map(pairs) => self.map(pairs),
            Term::Tuple(elems) => match elems.as_slice() {
                [Term::Tuple(inner)] => self.array(inner),
                [Term::Atom(_), ..] if elems[0].variable().is_none() => self.function(t, elems),
                _ => self.term_error(
                    "",
                    t,
                    " is neither a function call, nor a tuple (tuples are written {{ ... }}).",
                ),
            },
            Term::Atom(_) => {
                if let Some(n) = t.variable() {
                    self.variable(n);
                }
            }
            _ => {}
        }
    }

    /// `dmc_array`: elements are compiled last to first.
    fn array(&mut self, elems: &[Term]) {
        for e in elems.iter().rev() {
            self.expr(e);
        }
    }

    /// `dmc_map`: a flatmap compiles its values and then its keys, each last to
    /// first; a hash map compiles its pairs last to first, each key before its value.
    fn map(&mut self, pairs: &[(Term, Term)]) {
        if pairs.len() <= super::term::FLATMAP_LIMIT {
            for (_, value) in pairs.iter().rev() {
                self.expr(value);
            }
            for (key, _) in pairs.iter().rev() {
                self.expr(key);
            }
        } else {
            for (key, value) in pairs.iter().rev() {
                self.expr(key);
                self.expr(value);
            }
        }
    }

    /// `dmc_variable`.
    fn variable(&mut self, n: u32) {
        let bound = self.bound.get(n as usize).copied().unwrap_or(false);
        if !bound {
            let shown = self
                .translation
                .as_ref()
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
    fn function(&mut self, t: &Term, elems: &[Term]) {
        let arity = elems.len();
        let Some(name) = elems[0].as_atom() else {
            return;
        };
        let wrong_count = |this: &mut Self, what: &str, qualifier: &str| {
            this.term_error(
                &format!("Special form '{what}' called with {qualifier} in "),
                t,
                ".",
            );
        };
        match name {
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
                    for e in &elems[1..] {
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
                if !self.trace_form(name, false, need) {
                    return;
                }
                if arity != 2 {
                    wrong_count(self, name, "wrong number of arguments");
                } else {
                    self.expr(&elems[1]);
                }
            }
            "return_trace" | "exception_trace" => {
                if self.trace_form(name, false, Need::Nothing) && arity != 1 {
                    wrong_count(self, name, "arguments");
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
                if self.trace_form(name, false, need) && arity != 1 {
                    wrong_count(self, name, "arguments");
                }
            }
            "set_seq_token" => {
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
                if !self.trace_form(name, false, Need::TraceOps) {
                    return;
                }
                if matches!(arity, 2 | 3) {
                    self.array(&elems[1..]);
                } else {
                    wrong_count(self, name, "wrong number of arguments");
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
                match arity {
                    1 => {}
                    2 => match &elems[1] {
                        Term::Int(n) if is_otp_small(n) => {
                            if n.is_negative() {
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
            _ => self.guard_bif(name, elems),
        }
    }

    /// The tail of `dmc_fun`: look the function up in the guard BIF table.
    fn guard_bif(&mut self, name: &str, elems: &[Term]) {
        let arity = elems.len() - 1;
        // With a fake-destructive compile `set_tcw` is the table's `set_tcw_fake`.
        let lookup = if name == "set_tcw" {
            "set_tcw_fake"
        } else {
            name
        };
        let Some(bif) = super::bif::lookup(lookup, arity) else {
            self.term_error("Function ", &elems[0], &format!("/{arity} does_not_exist."));
            return;
        };
        if !bif.allowed(self.dialect, self.is_guard) {
            self.term_error(
                "Function ",
                &elems[0],
                &format!("/{arity} cannot be called in this context."),
            );
            return;
        }
        self.array(&elems[1..]);
    }
}

fn collect_variables(t: &Term, used: &mut std::collections::BTreeSet<u32>) {
    match t {
        Term::Atom(_) => used.extend(t.variable()),
        Term::Tuple(es) => es.iter().for_each(|e| collect_variables(e, used)),
        Term::List(items, tail) => {
            items.iter().for_each(|e| collect_variables(e, used));
            collect_variables(tail, used);
        }
        Term::Map(pairs) => pairs.iter().for_each(|(k, v)| {
            collect_variables(k, used);
            collect_variables(v, used);
        }),
        _ => {}
    }
}

/// Renames each variable to its index in `sorted`, as `match_compact` does to the
/// whole spec, constants included.
pub fn rename_variables(t: &mut Term, sorted: &[u32]) {
    match t {
        Term::Atom(_) => {
            if let Some(n) = t.variable()
                && let Ok(index) = sorted.binary_search(&n)
            {
                *t = Term::atom(&format!("${index}"));
            }
        }
        Term::Tuple(es) => es.iter_mut().for_each(|e| rename_variables(e, sorted)),
        Term::List(items, tail) => {
            items.iter_mut().for_each(|e| rename_variables(e, sorted));
            rename_variables(tail, sorted);
        }
        Term::Map(pairs) => pairs.iter_mut().for_each(|(k, v)| {
            rename_variables(k, sorted);
            rename_variables(v, sorted);
        }),
        _ => {}
    }
}
