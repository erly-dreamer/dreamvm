//! Running a linted match spec: the semantics of `db_prog_match` in OTP's
//! `erl_db_util.c`, over the owned [`Term`] model.
//!
//! A clause runs in three steps. The head is matched against the object; guards
//! run next, and a guard that is not `true` or whose function call fails makes
//! the clause fail; the body runs last, where a failing function call yields the
//! atom `'EXIT'` for that call and evaluation goes on.

use std::cmp::Ordering;
use std::rc::Rc;

use num_bigint::BigInt;
use num_traits::{FromPrimitive, Signed, ToPrimitive, Zero};

use super::lint::{Clause, Dialect, Program};
use super::term::{
    Opaque, OpaqueKind, OpaqueOrder, Term, compare, eq_exact, is_otp_small, print_limited,
};

/// What a match spec needs from the process that runs it.
pub trait Host: OpaqueOrder {
    fn self_pid(&self) -> Term;
    /// Name of this node, as `node()` answers.
    fn node_name(&self) -> Rc<str>;
    /// `node/1` of a pid, port or reference; `None` when `o` has no node.
    fn node_of(&self, o: &Opaque) -> Option<Rc<str>>;
    /// The calling process's sequential trace token, if it has one.
    fn seq_token(&self) -> Option<SeqToken>;
    /// Writes `text` as `erlang:display/1` does.
    fn display(&mut self, text: &[u8]);
}

/// The parts of a sequential trace token `seq_trace_info/1` reports.
#[derive(Clone, Debug)]
pub struct SeqToken {
    pub label: Term,
    pub last_count: Term,
    pub serial: Term,
    /// Names of the trace flags that are on.
    pub flags: Vec<&'static str>,
}

/// Why a spec that linted clean cannot be run.
#[derive(Debug, PartialEq, Eq)]
pub enum RunError {
    /// The spec uses something DREAM cannot do in this context.
    Unsupported(&'static str),
}

/// What a clause that matched produced.
#[derive(Debug)]
pub struct Outcome {
    /// The body's value (table) or `true`/the `message` term (trace); `false` when
    /// nothing matched.
    pub value: Term,
    pub return_trace: bool,
    pub exception_trace: bool,
}

/// Why evaluation stopped early.
enum Stop {
    /// A guard failed.
    Fail,
    Unsupported(&'static str),
}

/// Why a function call did not produce a value.
enum Bad {
    Error,
    Unsupported(&'static str),
}

type Eval = Result<Term, Stop>;
type Call = Result<Term, Bad>;

/// Runs a table spec against one object.
pub fn run_table(
    program: &Program,
    object: &Term,
    host: &mut dyn Host,
) -> Result<Outcome, RunError> {
    run(program, Dialect::Table, object, &[], host)
}

/// Runs a trace spec against an argument list.
pub fn run_trace(
    program: &Program,
    args: &[Term],
    host: &mut dyn Host,
) -> Result<Outcome, RunError> {
    let whole = Term::proper_list(args.to_vec());
    run(program, Dialect::Trace, &whole, args, host)
}

fn run(
    program: &Program,
    dialect: Dialect,
    whole: &Term,
    args: &[Term],
    host: &mut dyn Host,
) -> Result<Outcome, RunError> {
    for clause in &program.clauses {
        let mut run = Run {
            host: &mut *host,
            dialect,
            vars: Vec::new(),
            whole,
            ret: Term::boolean(true),
            catch: false,
            return_trace: false,
            exception_trace: false,
        };
        let matched = match dialect {
            Dialect::Table => run.match_term(&clause.head, whole),
            Dialect::Trace => run.match_arguments(clause, args),
        };
        if !matched {
            continue;
        }
        match run.clause(clause) {
            Ok(true) => {
                return Ok(Outcome {
                    value: run.ret,
                    return_trace: run.return_trace,
                    exception_trace: run.exception_trace,
                });
            }
            Ok(false) => {}
            Err(Stop::Unsupported(what)) => return Err(RunError::Unsupported(what)),
            Err(Stop::Fail) => unreachable!("a clause reports its own guard failure"),
        }
    }
    Ok(Outcome {
        value: Term::boolean(false),
        return_trace: false,
        exception_trace: false,
    })
}

struct Run<'a> {
    host: &'a mut dyn Host,
    dialect: Dialect,
    vars: Vec<Option<Term>>,
    /// `'$_'`: the object, or the argument list.
    whole: &'a Term,
    /// What `matchReturn` last stored: the body's value, or a `message` term.
    ret: Term,
    /// In a body, a failing call yields `'EXIT'` instead of failing the clause.
    catch: bool,
    return_trace: bool,
    exception_trace: bool,
}

impl Run<'_> {
    // --- Heads ---------------------------------------------------------------

    /// The head of a trace clause: a lone variable takes the argument list, `_`
    /// takes anything, a tuple is matched against the arguments one by one.
    fn match_arguments(&mut self, clause: &Clause, args: &[Term]) -> bool {
        match &clause.head {
            Term::Tuple(pattern) => {
                let arity_ok = if clause.prefix {
                    pattern.len() <= args.len()
                } else {
                    pattern.len() == args.len()
                };
                arity_ok && pattern.iter().zip(args).all(|(p, a)| self.match_term(p, a))
            }
            other => self.match_term(other, self.whole),
        }
    }

    fn bind(&mut self, n: u32, value: &Term) -> bool {
        let n = n as usize;
        if n >= self.vars.len() {
            self.vars.resize(n + 1, None);
        }
        match &self.vars[n] {
            Some(bound) => eq_exact(bound, value, self.host_order()),
            None => {
                self.vars[n] = Some(value.clone());
                true
            }
        }
    }

    fn host_order(&self) -> &dyn OpaqueOrder {
        self.host
    }

    /// The pattern-matching instructions of `db_prog_match`.
    fn match_term(&mut self, pattern: &Term, subject: &Term) -> bool {
        match pattern {
            Term::Atom(_) => match pattern.variable() {
                Some(n) => self.bind(n, subject),
                None => pattern.is_atom("_") || eq_exact(pattern, subject, self.host_order()),
            },
            Term::Tuple(p) => match subject {
                Term::Tuple(s) => {
                    p.len() == s.len() && p.iter().zip(s).all(|(p, s)| self.match_term(p, s))
                }
                _ => false,
            },
            Term::List(pitems, ptail) => {
                let Term::List(sitems, stail) = subject else {
                    return false;
                };
                if pitems.len() > sitems.len() {
                    return false;
                }
                let heads = pitems.iter().zip(sitems).all(|(p, s)| self.match_term(p, s));
                heads && {
                    let rest = Term::list(sitems[pitems.len()..].to_vec(), (**stail).clone());
                    self.match_term(ptail, &rest)
                }
            }
            Term::Map(pairs) => {
                let Term::Map(subject_pairs) = subject else {
                    return false;
                };
                if subject_pairs.len() < pairs.len() {
                    return false;
                }
                pairs.iter().all(|(key, value)| {
                    let found = subject_pairs
                        .iter()
                        .find(|(k, _)| eq_exact(k, key, self.host_order()));
                    found.is_some_and(|(_, v)| self.match_term(value, v))
                })
            }
            // Floats match by their bits, everything else by exact equality.
            Term::Float(p) => matches!(subject, Term::Float(s) if p.to_bits() == s.to_bits()),
            other => eq_exact(other, subject, self.host_order()),
        }
    }

    // --- Clauses -------------------------------------------------------------

    /// Guards and body of a clause whose head matched. `Ok(false)`: a guard failed.
    fn clause(&mut self, clause: &Clause) -> Result<bool, Stop> {
        for guard in clause.guard.proper_items().unwrap_or(&[]) {
            match self.eval(guard) {
                Ok(v) if v.is_atom("true") => {}
                Ok(_) | Err(Stop::Fail) => return Ok(false),
                Err(unsupported) => return Err(unsupported),
            }
        }
        self.catch = true;
        let body = clause.body.proper_items().unwrap_or(&[]);
        for (i, expr) in body.iter().enumerate() {
            // A trace body discards each action's value, and these two only build one.
            if self.dialect == Dialect::Trace && is_form(expr, &["process_dump", "current_stacktrace"]) {
                continue;
            }
            let value = self.eval(expr)?;
            if self.dialect == Dialect::Table && i + 1 == body.len() {
                self.ret = value;
            }
        }
        Ok(true)
    }

    // --- Expressions ---------------------------------------------------------

    /// What a failing function call stands for here.
    fn failed(&self) -> Eval {
        if self.catch {
            Ok(Term::atom("EXIT"))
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

    /// Evaluates elements last to first, as the compiled code does, and returns
    /// them in their own order.
    fn eval_reversed(&mut self, elems: &[Term]) -> Result<Vec<Term>, Stop> {
        let mut values = Vec::with_capacity(elems.len());
        for e in elems.iter().rev() {
            values.push(self.eval(e)?);
        }
        values.reverse();
        Ok(values)
    }

    fn eval(&mut self, t: &Term) -> Eval {
        match t {
            Term::List(items, tail) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    values.push(self.eval(item)?);
                }
                let tail = self.eval(tail)?;
                Ok(Term::list(values, tail))
            }
            Term::Map(pairs) => {
                let (keys, values) = if pairs.len() <= super::term::FLATMAP_LIMIT {
                    let values: Vec<Term> = pairs.iter().map(|(_, v)| v.clone()).collect();
                    let keys: Vec<Term> = pairs.iter().map(|(k, _)| k.clone()).collect();
                    let values = self.eval_reversed(&values)?;
                    (self.eval_reversed(&keys)?, values)
                } else {
                    let mut keys = Vec::with_capacity(pairs.len());
                    let mut values = Vec::with_capacity(pairs.len());
                    for (k, v) in pairs.iter().rev() {
                        keys.push(self.eval(k)?);
                        values.push(self.eval(v)?);
                    }
                    keys.reverse();
                    values.reverse();
                    (keys, values)
                };
                Ok(self.build_map(keys, values))
            }
            Term::Tuple(elems) => match elems.as_slice() {
                [Term::Tuple(inner)] => Ok(Term::Tuple(self.eval_reversed(inner)?)),
                [Term::Atom(_), ..] => self.call(elems),
                _ => Ok(t.clone()),
            },
            Term::Atom(_) => Ok(match t.variable() {
                Some(n) => self
                    .vars
                    .get(n as usize)
                    .cloned()
                    .flatten()
                    .unwrap_or_else(|| t.clone()),
                None if t.is_atom("$_") => self.whole.clone(),
                None if t.is_atom("$$") => {
                    Term::proper_list(self.vars.iter().flatten().cloned().collect())
                }
                None => t.clone(),
            }),
            _ => Ok(t.clone()),
        }
    }

    /// A map from evaluated keys and values; a later pair replaces an earlier one
    /// with the same key.
    fn build_map(&self, keys: Vec<Term>, values: Vec<Term>) -> Term {
        let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(keys.len());
        for (k, v) in keys.into_iter().zip(values) {
            match pairs
                .iter_mut()
                .find(|(existing, _)| eq_exact(existing, &k, self.host_order()))
            {
                Some(slot) => slot.1 = v,
                None => pairs.push((k, v)),
            }
        }
        Term::Map(pairs)
    }

    /// `{Name, Arg...}`: a special form or a function call.
    fn call(&mut self, elems: &[Term]) -> Eval {
        let name = elems[0].as_atom().unwrap_or_default();
        let args = &elems[1..];
        match name {
            "const" => Ok(args[0].clone()),
            "and" | "or" => {
                let values = self.eval_reversed(args)?;
                let mut result = name == "and";
                for v in &values {
                    match v.as_atom() {
                        Some("true") if name == "or" => result = true,
                        Some("false") if name == "and" => result = false,
                        Some("true" | "false") => {}
                        _ => return self.failed(),
                    }
                }
                Ok(Term::boolean(result))
            }
            "andalso" | "andthen" | "orelse" => {
                let short_circuit = if name == "orelse" { "true" } else { "false" };
                let (last, init) = args.split_last().ok_or(Stop::Fail)?;
                for e in init {
                    let v = self.eval(e)?;
                    match v.as_atom() {
                        Some(b) if b == short_circuit => return Ok(v),
                        Some("true" | "false") => {}
                        _ => return self.failed(),
                    }
                }
                self.eval(last)
            }
            "self" => Ok(self.host.self_pid()),
            "message" => {
                let v = self.eval(&args[0])?;
                self.ret = v;
                Ok(Term::boolean(true))
            }
            "return_trace" => {
                self.return_trace = true;
                Ok(Term::boolean(true))
            }
            "exception_trace" => {
                self.exception_trace = true;
                Ok(Term::boolean(true))
            }
            "is_seq_trace" => Ok(Term::boolean(self.host.seq_token().is_some())),
            "get_seq_token" => match self.host.seq_token() {
                None => Ok(Term::Nil),
                Some(_) => Err(Stop::Unsupported("{get_seq_token} with an active token")),
            },
            "set_seq_token" => {
                let values = self.eval_reversed(args)?;
                let item = &values[0];
                let info = seq_trace_info(self.host.seq_token().as_ref(), item);
                self.settle(info)
            }
            "display" => {
                let v = self.eval(&args[0])?;
                let mut text = print_limited(&v, 100_000);
                text.push(b'\n');
                self.host.display(&text);
                Ok(Term::boolean(true))
            }
            "silent" => {
                self.eval(&args[0])?;
                Ok(Term::boolean(true))
            }
            "caller" | "caller_line" => Ok(Term::atom("undefined")),
            "process_dump" => Err(Stop::Unsupported("{process_dump}")),
            "current_stacktrace" => Err(Stop::Unsupported("{current_stacktrace}")),
            // `matchEnableTrace` and friends: an unknown flag is `FAIL_TERM`, the
            // atom `'EXIT'`, before any process is looked up or changed.
            "enable_trace" | "disable_trace" => {
                let values = self.eval_reversed(args)?;
                let flag = values.last().and_then(Term::as_atom).unwrap_or_default();
                if TRACE_FLAGS.contains(&flag) {
                    Err(Stop::Unsupported("changing trace flags from a match spec"))
                } else {
                    Ok(Term::atom("EXIT"))
                }
            }
            "trace" => Err(Stop::Unsupported("changing trace flags from a match spec")),
            _ => {
                let values = self.eval_reversed(args)?;
                let result = self.bif(name, &values);
                self.settle(result)
            }
        }
    }

    fn order(&self, a: &Term, b: &Term, exact: bool) -> Ordering {
        compare(a, b, exact, self.host_order())
    }

    /// The guard BIFs.
    fn bif(&mut self, name: &str, args: &[Term]) -> Call {
        match (name, args) {
            ("is_atom", [x]) => Ok(Term::boolean(matches!(x, Term::Atom(_)))),
            ("is_float", [x]) => Ok(Term::boolean(matches!(x, Term::Float(_)))),
            ("is_integer", [x]) => Ok(Term::boolean(matches!(x, Term::Int(_)))),
            ("is_integer", [x, lo, hi]) => match (lo, hi) {
                (Term::Int(_), Term::Int(_)) => Ok(Term::boolean(
                    matches!(x, Term::Int(_))
                        && self.order(lo, x, false) != Ordering::Greater
                        && self.order(x, hi, false) != Ordering::Greater,
                )),
                _ => Err(Bad::Error),
            },
            ("is_list", [x]) => Ok(Term::boolean(matches!(x, Term::Nil | Term::List(..)))),
            ("is_number", [x]) => Ok(Term::boolean(matches!(x, Term::Int(_) | Term::Float(_)))),
            ("is_pid", [x]) => Ok(Term::boolean(is_opaque(x, OpaqueKind::Pid))),
            ("is_port", [x]) => Ok(Term::boolean(is_opaque(x, OpaqueKind::Port))),
            ("is_reference", [x]) => Ok(Term::boolean(is_opaque(x, OpaqueKind::Ref))),
            ("is_tuple", [x]) => Ok(Term::boolean(matches!(x, Term::Tuple(_)))),
            ("is_map", [x]) => Ok(Term::boolean(matches!(x, Term::Map(_)))),
            ("is_binary", [x]) => Ok(Term::boolean(matches!(x, Term::Binary(_)))),
            ("is_bitstring", [x]) => Ok(Term::boolean(matches!(x, Term::Binary(_) | Term::Bits(..)))),
            ("is_boolean", [x]) => Ok(Term::boolean(x.is_atom("true") || x.is_atom("false"))),
            ("is_function", [x]) => Ok(Term::boolean(is_opaque(x, OpaqueKind::Fun))),
            ("is_function", [x, arity]) => self.is_function(x, arity),
            ("is_record", [x, tag, size]) => is_record(x, tag, size),
            ("abs", [x]) => match x {
                Term::Int(n) => Ok(Term::Int(n.abs())),
                Term::Float(f) => Ok(Term::Float(if *f <= 0.0 { f.abs() } else { *f })),
                _ => Err(Bad::Error),
            },
            ("element", [index, tuple]) => match (index, tuple) {
                (Term::Int(n), Term::Tuple(elems)) => n
                    .to_usize()
                    .filter(|i| (1..=elems.len()).contains(i))
                    .map(|i| elems[i - 1].clone())
                    .ok_or(Bad::Error),
                _ => Err(Bad::Error),
            },
            ("hd", [x]) => match x {
                Term::List(items, _) => Ok(items[0].clone()),
                _ => Err(Bad::Error),
            },
            ("tl", [x]) => match x {
                Term::List(items, tail) => {
                    Ok(Term::list(items[1..].to_vec(), (**tail).clone()))
                }
                _ => Err(Bad::Error),
            },
            ("length", [x]) => x
                .proper_items()
                .map(|items| Term::small(items.len() as i64))
                .ok_or(Bad::Error),
            ("max", [a, b]) => Ok(if self.order(a, b, false) == Ordering::Less {
                b.clone()
            } else {
                a.clone()
            }),
            ("min", [a, b]) => Ok(if self.order(a, b, false) == Ordering::Greater {
                b.clone()
            } else {
                a.clone()
            }),
            ("node", []) => Ok(Term::Atom(self.host.node_name())),
            ("node", [Term::Opaque(o)]) => self
                .host
                .node_of(o)
                .map(Term::Atom)
                .ok_or(Bad::Error),
            ("round" | "trunc" | "floor" | "ceil", [x]) => round_like(name, x),
            ("float", [x]) => match x {
                Term::Float(_) => Ok(x.clone()),
                Term::Int(n) => float_of(n).map(Term::Float),
                _ => Err(Bad::Error),
            },
            ("size", [x]) => match x {
                Term::Tuple(elems) => Ok(Term::small(elems.len() as i64)),
                Term::Binary(b) => Ok(Term::small(b.len() as i64)),
                // Whole bytes only, unlike `byte_size/1`.
                Term::Bits(_, bits) => Ok(Term::small((bits / 8) as i64)),
                _ => Err(Bad::Error),
            },
            ("byte_size", [x]) => match x {
                Term::Binary(b) => Ok(Term::small(b.len() as i64)),
                Term::Bits(_, bits) => Ok(Term::small(bits.div_ceil(8) as i64)),
                _ => Err(Bad::Error),
            },
            ("bit_size", [x]) => match x {
                Term::Binary(b) => Ok(Term::small(b.len() as i64 * 8)),
                Term::Bits(_, bits) => Ok(Term::small(*bits as i64)),
                _ => Err(Bad::Error),
            },
            ("tuple_size", [x]) => match x {
                Term::Tuple(elems) => Ok(Term::small(elems.len() as i64)),
                _ => Err(Bad::Error),
            },
            ("map_size", [x]) => match x {
                Term::Map(pairs) => Ok(Term::small(pairs.len() as i64)),
                _ => Err(Bad::Error),
            },
            ("map_get", [key, map]) => match map {
                Term::Map(pairs) => pairs
                    .iter()
                    .find(|(k, _)| eq_exact(k, key, self.host_order()))
                    .map(|(_, v)| v.clone())
                    .ok_or(Bad::Error),
                _ => Err(Bad::Error),
            },
            ("is_map_key", [key, map]) => match map {
                Term::Map(pairs) => Ok(Term::boolean(
                    pairs.iter().any(|(k, _)| eq_exact(k, key, self.host_order())),
                )),
                _ => Err(Bad::Error),
            },
            ("binary_part", [bin, Term::Tuple(range)]) => match range.as_slice() {
                [start, len] => binary_part(bin, start, len),
                _ => Err(Bad::Error),
            },
            ("binary_part", [bin, start, len]) => binary_part(bin, start, len),
            ("+", [x]) => match x {
                Term::Int(_) | Term::Float(_) => Ok(x.clone()),
                _ => Err(Bad::Error),
            },
            ("-", [x]) => match x {
                Term::Int(n) => Ok(Term::Int(-n)),
                Term::Float(f) => Ok(Term::Float(-f)),
                _ => Err(Bad::Error),
            },
            ("+" | "-" | "*", [a, b]) => arithmetic(name, a, b),
            ("/", [a, b]) => {
                let (x, y) = (as_float(a)?, as_float(b)?);
                finite(if y == 0.0 { f64::NAN } else { x / y })
            }
            ("div" | "rem", [Term::Int(a), Term::Int(b)]) => {
                if b.is_zero() {
                    Err(Bad::Error)
                } else {
                    Ok(Term::Int(if name == "div" { a / b } else { a % b }))
                }
            }
            ("band" | "bor" | "bxor", [Term::Int(a), Term::Int(b)]) => Ok(Term::Int(match name {
                "band" => a & b,
                "bor" => a | b,
                _ => a ^ b,
            })),
            ("bnot", [Term::Int(a)]) => Ok(Term::Int(!a)),
            ("bsl" | "bsr", [Term::Int(a), Term::Int(shift)]) => shift_int(name == "bsl", a, shift),
            (">", [a, b]) => Ok(Term::boolean(self.order(a, b, false) == Ordering::Greater)),
            (">=", [a, b]) => Ok(Term::boolean(self.order(a, b, false) != Ordering::Less)),
            ("<", [a, b]) => Ok(Term::boolean(self.order(a, b, false) == Ordering::Less)),
            ("=<", [a, b]) => Ok(Term::boolean(self.order(a, b, false) != Ordering::Greater)),
            ("==", [a, b]) => Ok(Term::boolean(self.order(a, b, false) == Ordering::Equal)),
            ("/=", [a, b]) => Ok(Term::boolean(self.order(a, b, false) != Ordering::Equal)),
            ("=:=", [a, b]) => Ok(Term::boolean(self.order(a, b, true) == Ordering::Equal)),
            ("=/=", [a, b]) => Ok(Term::boolean(self.order(a, b, true) != Ordering::Equal)),
            ("not", [x]) => match x.as_atom() {
                Some("true") => Ok(Term::boolean(false)),
                Some("false") => Ok(Term::boolean(true)),
                _ => Err(Bad::Error),
            },
            ("xor", [a, b]) => match (a.as_atom(), b.as_atom()) {
                (Some(x @ ("true" | "false")), Some(y @ ("true" | "false"))) => {
                    Ok(Term::boolean((x == "true") != (y == "true")))
                }
                _ => Err(Bad::Error),
            },
            // DREAM keeps no trace control word, so it reads as OTP's initial `0`,
            // and the `set_tcw` of a test run only validates its argument.
            ("get_tcw", []) => Ok(Term::small(0)),
            ("set_tcw" | "set_tcw_fake", [x]) => match x {
                Term::Int(n) if n.to_u32().is_some() => Ok(Term::small(0)),
                _ => Err(Bad::Error),
            },
            _ => Err(Bad::Error),
        }
    }

    fn is_function(&self, x: &Term, arity: &Term) -> Call {
        let arity_ok = match arity {
            Term::Int(n) if !n.is_negative() => true,
            _ => false,
        };
        if !arity_ok {
            return Err(Bad::Error);
        }
        // A fun's arity is not readable here; only a test that cannot succeed is exact.
        if is_opaque(x, OpaqueKind::Fun) {
            Err(Bad::Unsupported("is_function/2 on a fun"))
        } else {
            Ok(Term::boolean(false))
        }
    }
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

/// Whether `t` is a `{Name, ...}` special form with one of `names`.
fn is_form(t: &Term, names: &[&str]) -> bool {
    matches!(t, Term::Tuple(e) if e.first().and_then(Term::as_atom).is_some_and(|n| names.contains(&n)))
}

fn is_opaque(t: &Term, kind: OpaqueKind) -> bool {
    matches!(t, Term::Opaque(o) if o.kind == kind)
}

fn is_record(x: &Term, tag: &Term, size: &Term) -> Call {
    if !matches!(tag, Term::Atom(_)) {
        return Err(Bad::Error);
    }
    match size {
        Term::Atom(_) => {
            if is_opaque(x, OpaqueKind::Other) {
                Err(Bad::Unsupported("is_record/3 on a native record"))
            } else {
                Ok(Term::boolean(false))
            }
        }
        Term::Int(n) if is_otp_small(n) => Ok(Term::boolean(match x {
            Term::Tuple(elems) => {
                BigInt::from(elems.len()) == *n
                    && elems.first().is_some_and(|first| first.as_atom() == tag.as_atom())
            }
            _ => false,
        })),
        _ => Err(Bad::Error),
    }
}

fn float_of(n: &BigInt) -> Result<f64, Bad> {
    n.to_f64().filter(|f| f.is_finite()).ok_or(Bad::Error)
}

fn as_float(t: &Term) -> Result<f64, Bad> {
    match t {
        Term::Int(n) => float_of(n),
        Term::Float(f) => Ok(*f),
        _ => Err(Bad::Error),
    }
}

fn finite(f: f64) -> Call {
    if f.is_finite() {
        Ok(Term::Float(f))
    } else {
        Err(Bad::Error)
    }
}

/// `+`, `-` and `*`: integers stay integers, a float on either side makes a float.
fn arithmetic(op: &str, a: &Term, b: &Term) -> Call {
    if let (Term::Int(x), Term::Int(y)) = (a, b) {
        return Ok(Term::Int(match op {
            "+" => x + y,
            "-" => x - y,
            _ => x * y,
        }));
    }
    let (x, y) = (as_float(a)?, as_float(b)?);
    finite(match op {
        "+" => x + y,
        "-" => x - y,
        _ => x * y,
    })
}

/// `round/1`, `trunc/1`, `floor/1` and `ceil/1`: an integer is its own result.
fn round_like(name: &str, x: &Term) -> Call {
    match x {
        Term::Int(_) => Ok(x.clone()),
        Term::Float(f) => {
            let rounded = match name {
                "round" => f.round(),
                "trunc" => f.trunc(),
                "floor" => f.floor(),
                _ => f.ceil(),
            };
            BigInt::from_f64(rounded).map(Term::Int).ok_or(Bad::Error)
        }
        _ => Err(Bad::Error),
    }
}

/// Most bits `bsl` will produce before the call is refused as a system limit.
const MAX_SHIFT_BITS: u64 = 1 << 26;

/// `bsl` and `bsr`: a negative shift goes the other way.
fn shift_int(left: bool, a: &BigInt, shift: &BigInt) -> Call {
    if a.is_zero() {
        return Ok(Term::Int(BigInt::zero()));
    }
    let Some(mut n) = shift.to_i64() else {
        // Too large for a shift: a right shift of any size leaves only the sign.
        let right = shift.is_negative() == left;
        return if right {
            Ok(Term::Int(if a.is_negative() { BigInt::from(-1) } else { BigInt::zero() }))
        } else {
            Err(Bad::Error)
        };
    };
    if !left {
        n = n.checked_neg().ok_or(Bad::Error)?;
    }
    if n >= 0 {
        let bits = a.bits().saturating_add(n.unsigned_abs());
        if !a.is_zero() && bits > MAX_SHIFT_BITS {
            return Err(Bad::Error);
        }
        Ok(Term::Int(a << n.unsigned_abs()))
    } else {
        Ok(Term::Int(a >> n.unsigned_abs()))
    }
}

/// `erts_binary_part`: `Start` is a non-negative position, `Len` may be negative
/// to count backwards from `Start`.
fn binary_part(bin: &Term, start: &Term, len: &Term) -> Call {
    let (Term::Binary(bytes), Term::Int(start), Term::Int(len)) = (bin, start, len) else {
        return Err(Bad::Error);
    };
    let start = start.to_u64().ok_or(Bad::Error)?;
    let len = len.to_i64().ok_or(Bad::Error)?;
    let (from, count) = if len < 0 {
        let back = len.unsigned_abs();
        (start.checked_sub(back).ok_or(Bad::Error)?, back)
    } else {
        (start, len.unsigned_abs())
    };
    let end = from.checked_add(count).ok_or(Bad::Error)?;
    let end = usize::try_from(end).ok().filter(|&e| e <= bytes.len()).ok_or(Bad::Error)?;
    Ok(Term::Binary(bytes[from as usize..end].to_vec()))
}

/// `{set_seq_token, Item, _}` under `DCOMP_FAKE_DESTRUCTIVE`: `seq_trace_fake`
/// returns `erl_seq_trace_info(Item)` whole. It means to unwrap the `{Item, Value}`
/// pair, but compares the tuple's header word with 2, which never holds.
fn seq_trace_info(token: Option<&SeqToken>, item: &Term) -> Call {
    let name = item.as_atom().ok_or(Bad::Error)?;
    let pair = |value: Term| Ok(Term::Tuple(vec![item.clone(), value]));
    let Some(token) = token else {
        return match name {
            "send" | "spawn" | "receive" | "print" | "timestamp" | "monotonic_timestamp"
            | "strict_monotonic_timestamp" => pair(Term::boolean(false)),
            "label" | "serial" => Ok(Term::Nil),
            _ => Err(Bad::Error),
        };
    };
    match name {
        "send" | "receive" | "print" | "timestamp" | "monotonic_timestamp"
        | "strict_monotonic_timestamp" => pair(Term::boolean(token.flags.contains(&name))),
        "label" => pair(token.label.clone()),
        "serial" => pair(Term::Tuple(vec![token.last_count.clone(), token.serial.clone()])),
        _ => Err(Bad::Error),
    }
}
