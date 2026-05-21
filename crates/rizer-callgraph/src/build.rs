//! Builders: walk Core Erlang `Module` values and classify call sites.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use rizer_core_erlang::{
    CApply, CCall, CCons, CLiteral, CVar, Cerl, FunctionName, Module, VarName,
};
use rizer_etf::Term;
use rizer_symbols::{Atom, FunctionRef, ModuleRef};

use crate::graph::{ModuleCallGraph, ProgramCallGraph};

/// Errors that surface from whole-program builders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// Two `Module` values in the program input have the same
    /// `ModuleRef`. The whole-program graph indexes by `ModuleRef`,
    /// so a duplicate would silently discard one fragment and make
    /// iteration order observable. The scope doc declares iteration
    /// order non-observable; surfacing the conflict preserves that
    /// contract.
    DuplicateModule {
        /// The duplicated module identity.
        module: ModuleRef,
    },
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::DuplicateModule { module } => {
                write!(f, "duplicate module in program input: {module:?}")
            }
        }
    }
}

impl std::error::Error for BuildError {}

/// Build a per-module call graph.
///
/// Total over the input shape; never returns `Err`. Unexpected tree
/// shapes (a non-fname `Apply` op, a non-literal `Call` module/name,
/// or a 256+ arity) are folded into the dynamic-call counter.
pub fn build(module: &Module) -> ModuleCallGraph {
    let module_ref = ModuleRef::Erlang(module.name.clone());
    let mut defined: BTreeSet<FunctionRef> = BTreeSet::new();
    let mut top_level: HashMap<FunctionName, FunctionRef> = HashMap::new();
    for (fname, _) in &module.defs {
        if let Some(fref) = function_name_to_ref(fname, &module_ref) {
            defined.insert(fref.clone());
            top_level.insert(fname.clone(), fref);
        }
    }

    let mut local_calls: BTreeMap<FunctionRef, BTreeSet<FunctionRef>> = BTreeMap::new();
    let mut remote_calls: BTreeMap<FunctionRef, BTreeSet<FunctionRef>> = BTreeMap::new();
    let mut dynamic_call_count: BTreeMap<FunctionRef, u32> = BTreeMap::new();

    for (fname, body) in &module.defs {
        let Some(caller) = top_level.get(fname).cloned() else {
            continue;
        };
        let mut walker = Walker {
            top_level: &top_level,
            caller: &caller,
            local_calls: &mut local_calls,
            remote_calls: &mut remote_calls,
            dynamic_count: dynamic_call_count.entry(caller.clone()).or_insert(0),
        };
        walker.visit(body);
    }

    // Trim zero entries from dynamic counts so the field stays a sparse
    // map (callers with no dynamic calls are absent rather than 0).
    dynamic_call_count.retain(|_, count| *count > 0);

    ModuleCallGraph {
        module: module_ref,
        defined,
        local_calls,
        remote_calls,
        dynamic_call_count,
    }
}

/// Build a whole-program call graph from a set of modules.
///
/// Accepts both owned and borrowed `Module` values via `Borrow`, so
/// callers can pass `Vec<Module>`, `Vec<&Module>`, or any iterator of
/// either.
///
/// Returns `Err(BuildError::DuplicateModule)` if the input contains
/// two `Module` values with the same `ModuleRef`. Silently keeping
/// last-wins would make iteration order observable and contradict
/// the scope doc's "iteration order has no observable behaviour"
/// contract.
pub fn build_program<I, M>(modules: I) -> Result<ProgramCallGraph, BuildError>
where
    I: IntoIterator<Item = M>,
    M: Borrow<Module>,
{
    let mut by_module: BTreeMap<ModuleRef, ModuleCallGraph> = BTreeMap::new();
    for m in modules {
        let frag = build(m.borrow());
        let module = frag.module.clone();
        if by_module.contains_key(&module) {
            return Err(BuildError::DuplicateModule { module });
        }
        by_module.insert(module, frag);
    }
    Ok(ProgramCallGraph { modules: by_module })
}

/// Per-function tree walker.
struct Walker<'a> {
    top_level: &'a HashMap<FunctionName, FunctionRef>,
    caller: &'a FunctionRef,
    local_calls: &'a mut BTreeMap<FunctionRef, BTreeSet<FunctionRef>>,
    remote_calls: &'a mut BTreeMap<FunctionRef, BTreeSet<FunctionRef>>,
    dynamic_count: &'a mut u32,
}

impl Walker<'_> {
    fn visit(&mut self, node: &Cerl) {
        match node {
            Cerl::Apply(CApply { op, args, .. }) => {
                self.classify_apply(op, args.len());
                self.visit(op);
                for a in args {
                    self.visit(a);
                }
            }
            Cerl::Call(CCall {
                module, name, args, ..
            }) => {
                self.classify_call(module, name, args);
                self.visit(module);
                self.visit(name);
                for a in args {
                    self.visit(a);
                }
            }
            // Recurse into every child position. The walker is
            // exhaustive over the cerl variants; new variants land
            // here when rizer-core-erlang adds them.
            Cerl::Alias(n) => {
                self.visit(&n.var);
                self.visit(&n.pat);
            }
            Cerl::Binary(n) => {
                for seg in &n.segments {
                    self.visit(&seg.val);
                    self.visit(&seg.size);
                    self.visit(&seg.unit);
                    self.visit(&seg.type_);
                    self.visit(&seg.flags);
                }
            }
            Cerl::Bitstr(seg) => {
                self.visit(&seg.val);
                self.visit(&seg.size);
                self.visit(&seg.unit);
                self.visit(&seg.type_);
                self.visit(&seg.flags);
            }
            Cerl::Case(n) => {
                self.visit(&n.arg);
                for c in &n.clauses {
                    self.visit(c);
                }
            }
            Cerl::Catch(n) => self.visit(&n.body),
            Cerl::Clause(n) => {
                for p in &n.pats {
                    self.visit(p);
                }
                self.visit(&n.guard);
                self.visit(&n.body);
            }
            Cerl::Cons(n) => {
                self.visit(&n.hd);
                self.visit(&n.tl);
            }
            Cerl::Fun(n) => {
                for v in &n.vars {
                    self.visit(v);
                }
                self.visit(&n.body);
            }
            Cerl::Let(n) => {
                for v in &n.vars {
                    self.visit(v);
                }
                self.visit(&n.arg);
                self.visit(&n.body);
            }
            Cerl::Letrec(n) => {
                // v0.1: do not bind letrec function names; calls that
                // resolve to letrec-bound funs become dynamic per the
                // scope doc's deferred section.
                for (var, body) in &n.defs {
                    self.visit(var);
                    self.visit(body);
                }
                self.visit(&n.body);
            }
            Cerl::Map(n) => {
                self.visit(&n.arg);
                for e in &n.es {
                    self.visit(e);
                }
            }
            Cerl::MapPair(n) => {
                self.visit(&n.op);
                self.visit(&n.key);
                self.visit(&n.val);
            }
            Cerl::Primop(n) => {
                self.visit(&n.name);
                for a in &n.args {
                    self.visit(a);
                }
            }
            Cerl::Receive(n) => {
                for c in &n.clauses {
                    self.visit(c);
                }
                self.visit(&n.timeout);
                self.visit(&n.action);
            }
            Cerl::Record(n) => {
                self.visit(&n.arg);
                self.visit(&n.id);
                for e in &n.es {
                    self.visit(e);
                }
            }
            Cerl::RecordPair(n) => {
                self.visit(&n.key);
                self.visit(&n.val);
            }
            Cerl::Seq(n) => {
                self.visit(&n.arg);
                self.visit(&n.body);
            }
            Cerl::Try(n) => {
                self.visit(&n.arg);
                for v in &n.vars {
                    self.visit(v);
                }
                self.visit(&n.body);
                for v in &n.evars {
                    self.visit(v);
                }
                self.visit(&n.handler);
            }
            Cerl::Tuple(n) => {
                for e in &n.es {
                    self.visit(e);
                }
            }
            Cerl::Values(n) => {
                for e in &n.es {
                    self.visit(e);
                }
            }
            // Leaves: no recursion.
            Cerl::Literal(_) | Cerl::Var(_) | Cerl::Opaque(_) => {}
        }
    }

    fn classify_apply(&mut self, op: &Cerl, arity: usize) {
        let Some(fname) = fname_in_var(op) else {
            *self.dynamic_count += 1;
            return;
        };
        let Some(target) = self.top_level.get(&fname) else {
            // letrec-bound or otherwise unresolved local fname.
            *self.dynamic_count += 1;
            return;
        };
        if !arity_matches(target, arity) {
            *self.dynamic_count += 1;
            return;
        }
        self.local_calls
            .entry(self.caller.clone())
            .or_default()
            .insert(target.clone());
    }

    fn classify_call(&mut self, module: &Cerl, name: &Cerl, args: &[Cerl]) {
        let Some(m_atom) = literal_atom(module) else {
            *self.dynamic_count += 1;
            return;
        };
        let Some(n_atom) = literal_atom(name) else {
            *self.dynamic_count += 1;
            return;
        };
        // Intercept erlang:apply and erlang:make_fun before falling through
        // to the generic remote-call emitter.
        if m_atom.as_str() == "erlang" {
            match (n_atom.as_str(), args.len()) {
                ("apply", 3) => return self.classify_apply3(&args[0], &args[1], &args[2]),
                ("apply", 2) => {
                    // apply/2 applies a fun value: always dynamic.
                    *self.dynamic_count += 1;
                    return;
                }
                ("make_fun", 3) => {
                    return self.classify_make_fun(&args[0], &args[1], &args[2]);
                }
                _ => {}
            }
        }
        let Some(arity_u8) = arity_to_u8(args.len()) else {
            *self.dynamic_count += 1;
            return;
        };
        // Cross-language labelling: classify the module atom via from_atom so
        // that Elixir-prefixed and @-containing atoms get the right ModuleRef
        // variant. Pure Erlang atoms (e.g. `erlang`, `lists`) remain Erlang.
        let target = FunctionRef::new(ModuleRef::from_atom(&m_atom), n_atom, arity_u8);
        self.remote_calls
            .entry(self.caller.clone())
            .or_default()
            .insert(target);
    }

    /// Attempt to recover a static target from `erlang:apply/3`.
    ///
    /// Succeeds when `m` and `f` are literal atoms and `arglist` is a
    /// statically-countable proper list. Falls through to dynamic otherwise.
    fn classify_apply3(&mut self, m: &Cerl, f: &Cerl, arglist: &Cerl) {
        let Some(m_atom) = literal_atom(m) else {
            *self.dynamic_count += 1;
            return;
        };
        let Some(f_atom) = literal_atom(f) else {
            *self.dynamic_count += 1;
            return;
        };
        let Some(arity) = countable_arity(arglist) else {
            *self.dynamic_count += 1;
            return;
        };
        let target = FunctionRef::new(ModuleRef::from_atom(&m_atom), f_atom, arity);
        self.remote_calls
            .entry(self.caller.clone())
            .or_default()
            .insert(target);
    }

    /// Attempt to recover a static function reference from `erlang:make_fun/3`.
    ///
    /// `fun M:F/A` lowers to `erlang:make_fun(M, F, A)`. When all three
    /// arguments are literals (atom, atom, small non-negative integer) the
    /// referenced function is statically known and we emit a remote edge.
    fn classify_make_fun(&mut self, m: &Cerl, f: &Cerl, a: &Cerl) {
        let Some(m_atom) = literal_atom(m) else {
            *self.dynamic_count += 1;
            return;
        };
        let Some(f_atom) = literal_atom(f) else {
            *self.dynamic_count += 1;
            return;
        };
        let Some(arity) = literal_u8(a) else {
            *self.dynamic_count += 1;
            return;
        };
        let target = FunctionRef::new(ModuleRef::from_atom(&m_atom), f_atom, arity);
        self.remote_calls
            .entry(self.caller.clone())
            .or_default()
            .insert(target);
    }
}

/// Project a [`FunctionName`] (cerl `{Name, Arity}`) into a
/// [`FunctionRef`] under the given module. Returns `None` when the
/// arity does not fit in a `u8`.
fn function_name_to_ref(fname: &FunctionName, module: &ModuleRef) -> Option<FunctionRef> {
    let arity = arity_to_u8(fname.arity as usize)?;
    Some(FunctionRef::new(module.clone(), fname.name.clone(), arity))
}

fn fname_in_var(node: &Cerl) -> Option<FunctionName> {
    match node {
        Cerl::Var(CVar {
            name: VarName::FunctionName(fname),
            ..
        }) => Some(fname.clone()),
        _ => None,
    }
}

fn literal_atom(node: &Cerl) -> Option<Atom> {
    match node {
        Cerl::Literal(CLiteral {
            val: Term::Atom(a), ..
        }) => Some(a.clone()),
        _ => None,
    }
}

fn arity_to_u8(arity: usize) -> Option<u8> {
    u8::try_from(arity).ok()
}

fn arity_matches(target: &FunctionRef, arity: usize) -> bool {
    arity_to_u8(arity)
        .map(|a| a == target.arity())
        .unwrap_or(false)
}

/// Walk a Core Erlang list spine to count its static length.
///
/// Handles three shapes:
/// - `Cerl::Cons` nodes (each adds one to the head count).
/// - `Cerl::Literal(Term::Nil)` tail — proper terminator, count is exact.
/// - `Cerl::Literal(Term::List { elements, tail: Nil })` tail — adds the
///   ETF list's element count to the running head count.
///
/// Returns `None` for variable tails, improper lists, or overflow.
fn countable_arity(node: &Cerl) -> Option<u8> {
    let mut count: usize = 0;
    let mut current = node;
    loop {
        match current {
            Cerl::Cons(CCons { tl, .. }) => {
                count += 1;
                current = tl;
            }
            Cerl::Literal(CLiteral { val, .. }) => {
                let extra = match val {
                    Term::Nil => 0,
                    Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.len(),
                    _ => return None,
                };
                return u8::try_from(count.checked_add(extra)?).ok();
            }
            _ => return None,
        }
    }
}

/// Extract a small non-negative integer arity from a literal `Cerl` node.
fn literal_u8(node: &Cerl) -> Option<u8> {
    match node {
        Cerl::Literal(CLiteral {
            val: Term::SmallInteger(n),
            ..
        }) => Some(*n),
        Cerl::Literal(CLiteral {
            val: Term::Integer(i),
            ..
        }) if *i >= 0 && *i <= 255 => Some(*i as u8),
        _ => None,
    }
}
