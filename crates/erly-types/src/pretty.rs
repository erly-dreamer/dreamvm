//! Erlang-canonical rendering of a lattice type.
//!
//! Produces Erlang typespec syntax (`integer()`, `[T]`, `{A, B}`,
//! `fun((A) -> B)`, `#{k := V}`, ...). This is the one form the crate
//! renders; Elixir / Gleam source spellings for type expressions are out
//! of scope. (`erly-syntax::dialect` renders identity types such as
//! atoms, modules, and pids per dialect, not type expressions.)
//!
//! Diagnostic-only spellings (used when Erlang source has no faithful
//! form): negation renders as `not T` (parenthesised when `T` is itself a
//! union, intersection, or negation: `not (T1 | T2)`); one-sided integer
//! ranges render as `-inf..N` / `N..inf`; a cons cell renders as the
//! conventional `[H | T]`.
//!
//! Erlang's list bracket syntax cannot express a bare cons: `[T1 | T2]`
//! parses as a proper list of the union `T1 | T2` (`erl_parse.yrl`). A
//! proper list whose element type is a union therefore renders as
//! `list(T)` so it never shares displayed text with the cons spelling.
//!
//! Remote type calls always carry their parentheses, including the
//! zero-argument form `m:t()` (`erl_parse.yrl`'s `remote_type` rules have
//! no argument-less production).
//!
//! Opaque types render as the qualified name `m:t(...)` like any other
//! remote type. The opacity is implicit in the qualified name;
//! `opaque(...)` is not Erlang syntax.
//!
//! Cycle detection: a discovery pass walks the type with an "active" stack
//! and records any identity that re-appears (a genuine back-edge). The
//! render pass emits `Tn = ...` at the binder's introduction site and `Tn`
//! at the back-edge. The arena BDD is a DAG by construction, so most types
//! render with no labels at all; the detection keeps the printer total
//! against any future construction that introduces a cycle.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::bdd::node::BddNode;
use crate::ctx::{Type, TypeCtx};
use crate::kind::{AtomKind, IntBound, IntRange, TypeKind};

/// Render `t` as an Erlang-canonical type string.
pub fn render(ctx: &TypeCtx, t: Type) -> String {
    let cycle_binders = discover_cycles(ctx, t);
    let mut p = Printer::new(ctx, cycle_binders);
    p.write(t);
    p.into_output()
}

/// Walk `t` once and return the set of types whose identity appears at
/// multiple positions on the active descent stack (the "cycle binders").
/// In practice the arena BDD is a DAG, so this is almost always empty; the
/// pass keeps the printer total.
fn discover_cycles(ctx: &TypeCtx, root: Type) -> HashSet<Type> {
    let mut active: HashSet<Type> = HashSet::new();
    let mut binders: HashSet<Type> = HashSet::new();
    walk_for_cycles(ctx, root, &mut active, &mut binders);
    binders
}

fn walk_for_cycles(
    ctx: &TypeCtx,
    ty: Type,
    active: &mut HashSet<Type>,
    binders: &mut HashSet<Type>,
) {
    if !active.insert(ty) {
        binders.insert(ty);
        return;
    }

    match ctx.kind(ty) {
        TypeKind::Any | TypeKind::None => {}
        TypeKind::Atom(atom) => walk_atom_for_cycles(ctx, &atom, active, binders),
        TypeKind::Union(parts) | TypeKind::Intersection(parts) => {
            for p in &parts {
                walk_for_cycles(ctx, *p, active, binders);
            }
        }
        TypeKind::Negation(inner) => walk_for_cycles(ctx, inner, active, binders),
    }

    active.remove(&ty);
}

fn walk_atom_for_cycles(
    ctx: &TypeCtx,
    atom: &AtomKind,
    active: &mut HashSet<Type>,
    binders: &mut HashSet<Type>,
) {
    match atom {
        AtomKind::AtomLit(_)
        | AtomKind::AtomAny
        | AtomKind::IntRange(_)
        | AtomKind::FloatLit(_)
        | AtomKind::Float
        | AtomKind::Bitstring { .. }
        | AtomKind::TupleAny
        | AtomKind::EmptyList
        | AtomKind::FunctionAny
        | AtomKind::Pid
        | AtomKind::Port
        | AtomKind::Reference
        | AtomKind::Param(_) => {}
        AtomKind::Tuple(elements) => {
            for e in elements {
                walk_for_cycles(ctx, *e, active, binders);
            }
        }
        AtomKind::Cons(head, tail) => {
            walk_for_cycles(ctx, *head, active, binders);
            walk_for_cycles(ctx, *tail, active, binders);
        }
        AtomKind::ProperList(element) => walk_for_cycles(ctx, *element, active, binders),
        AtomKind::ImproperList(il) => {
            walk_for_cycles(ctx, il.head(), active, binders);
            walk_for_cycles(ctx, il.term(), active, binders);
        }
        AtomKind::Map(shape) => {
            for (k, v) in &shape.required {
                walk_for_cycles(ctx, *k, active, binders);
                walk_for_cycles(ctx, *v, active, binders);
            }
            for (k, v) in &shape.optional {
                walk_for_cycles(ctx, *k, active, binders);
                walk_for_cycles(ctx, *v, active, binders);
            }
            if let Some((k, v)) = &shape.rest {
                walk_for_cycles(ctx, *k, active, binders);
                walk_for_cycles(ctx, *v, active, binders);
            }
        }
        AtomKind::Function(domain, range) => {
            for a in domain {
                walk_for_cycles(ctx, *a, active, binders);
            }
            walk_for_cycles(ctx, *range, active, binders);
        }
        AtomKind::FunctionAnyArity(range) => walk_for_cycles(ctx, *range, active, binders),
        AtomKind::UserType(_, args) | AtomKind::Opaque(_, args) => {
            for a in args {
                walk_for_cycles(ctx, *a, active, binders);
            }
        }
    }
}

struct Printer<'ctx> {
    ctx: &'ctx TypeCtx,
    out: String,
    /// Types currently on the descent stack with their assigned labels.
    active: HashMap<Type, u32>,
    /// Types known (from discovery) to participate in a genuine cycle.
    cycle_binders: HashSet<Type>,
    next_label: u32,
}

impl<'ctx> Printer<'ctx> {
    fn new(ctx: &'ctx TypeCtx, cycle_binders: HashSet<Type>) -> Self {
        Printer {
            ctx,
            out: String::new(),
            active: HashMap::new(),
            cycle_binders,
            next_label: 0,
        }
    }

    fn into_output(self) -> String {
        self.out
    }

    fn write(&mut self, ty: Type) {
        if let Some(&label) = self.active.get(&ty) {
            let _ = write!(self.out, "T{label}");
            return;
        }

        let is_binder = self.cycle_binders.contains(&ty);
        if is_binder {
            let label = self.next_label;
            self.next_label += 1;
            self.active.insert(ty, label);
            let _ = write!(self.out, "T{label} = ");
        }

        match self.ctx.kind(ty) {
            TypeKind::Any => self.out.push_str("any()"),
            TypeKind::None => self.out.push_str("none()"),
            TypeKind::Atom(atom) => self.write_atom(&atom),
            TypeKind::Union(parts) => {
                if parts.is_empty() {
                    self.out.push_str("none()");
                } else {
                    for (i, p) in parts.iter().enumerate() {
                        if i > 0 {
                            self.out.push_str(" | ");
                        }
                        self.write(*p);
                    }
                }
            }
            TypeKind::Intersection(parts) => {
                if parts.is_empty() {
                    self.out.push_str("any()");
                } else {
                    self.out.push('(');
                    for (i, p) in parts.iter().enumerate() {
                        if i > 0 {
                            self.out.push_str(" & ");
                        }
                        self.write(*p);
                    }
                    self.out.push(')');
                }
            }
            TypeKind::Negation(inner) => self.write_negation(inner),
        }

        if is_binder {
            self.active.remove(&ty);
        }
    }

    fn write_negation(&mut self, inner: Type) {
        let needs_parens = matches!(
            self.ctx.kind(inner),
            TypeKind::Union(_) | TypeKind::Intersection(_) | TypeKind::Negation(_)
        );
        self.out.push_str("not ");
        if needs_parens {
            self.out.push('(');
            self.write(inner);
            self.out.push(')');
        } else {
            self.write(inner);
        }
    }

    fn write_atom(&mut self, atom: &AtomKind) {
        match atom {
            AtomKind::AtomLit(s) => {
                erly_symbols::push_atom_name(&mut self.out, s.as_str());
            }
            AtomKind::AtomAny => self.out.push_str("atom()"),
            AtomKind::IntRange(r) => self.write_int_range(*r),
            AtomKind::FloatLit(f) => self.write_float_lit(f.0),
            AtomKind::Float => self.out.push_str("float()"),
            AtomKind::Bitstring { unit, base } => match (*unit, *base) {
                (8, 0) => self.out.push_str("binary()"),
                (1, 0) => self.out.push_str("bitstring()"),
                (u, b) => {
                    let _ = write!(self.out, "<<_:{b}, _:_*{u}>>");
                }
            },
            AtomKind::Tuple(elements) => {
                self.out.push('{');
                for (i, e) in elements.iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(", ");
                    }
                    self.write(*e);
                }
                self.out.push('}');
            }
            AtomKind::TupleAny => self.out.push_str("tuple()"),
            AtomKind::EmptyList => self.out.push_str("[]"),
            AtomKind::Cons(head, tail) => {
                // Diagnostic cons spelling; see the module docs. Erlang's
                // bracket syntax would re-parse `[T1 | T2]` as a proper
                // list of the union `T1 | T2`, which is why the
                // `ProperList` arm switches to `list(T)` for union
                // elements rather than rendering both shapes identically.
                self.out.push('[');
                self.write(*head);
                self.out.push_str(" | ");
                self.write(*tail);
                self.out.push(']');
            }
            AtomKind::ProperList(element) => {
                // A union element must not render inside plain brackets:
                // `[T1 | T2]` re-parses as the cons spelling above, so
                // the union form renders through the `list/1` builtin.
                let element_is_union = self.ctx.with_node(*element, |node| match node {
                    BddNode::Branch { if_in, if_out, .. } => {
                        self.ctx.is_true(*if_in) && !self.ctx.is_false(*if_out)
                    }
                    _ => false,
                });
                if element_is_union {
                    self.out.push_str("list(");
                    self.write(*element);
                    self.out.push(')');
                } else {
                    self.out.push('[');
                    self.write(*element);
                    self.out.push(']');
                }
            }
            AtomKind::ImproperList(il) => {
                // The raw fixpoint `mu X. term | Cons(head, X)` is exactly
                // OTP's two-argument `maybe_improper_list(head, term)`
                // (`?list(head, term, ?unknown_qual)`): the bare
                // terminator is a member, so `nonempty_improper_list(...)`
                // (the one-or-more cons wrapper) would render a narrower
                // value set than the atom admits.
                self.out.push_str("maybe_improper_list(");
                self.write(il.head());
                self.out.push_str(", ");
                self.write(il.term());
                self.out.push(')');
            }
            AtomKind::Map(shape) => {
                self.out.push('#');
                self.out.push('{');
                let mut first = true;
                for (k, v) in &shape.required {
                    if !first {
                        self.out.push_str(", ");
                    }
                    first = false;
                    self.write(*k);
                    self.out.push_str(" := ");
                    self.write(*v);
                }
                for (k, v) in &shape.optional {
                    if !first {
                        self.out.push_str(", ");
                    }
                    first = false;
                    self.write(*k);
                    self.out.push_str(" => ");
                    self.write(*v);
                }
                if let Some((k, v)) = &shape.rest {
                    if !first {
                        self.out.push_str(", ");
                    }
                    self.write(*k);
                    self.out.push_str(" => ");
                    self.write(*v);
                }
                self.out.push('}');
            }
            AtomKind::Function(domain, range) => {
                self.out.push_str("fun((");
                for (i, a) in domain.iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(", ");
                    }
                    self.write(*a);
                }
                self.out.push_str(") -> ");
                self.write(*range);
                self.out.push(')');
            }
            AtomKind::FunctionAny => self.out.push_str("fun()"),
            AtomKind::FunctionAnyArity(range) => {
                self.out.push_str("fun((...) -> ");
                self.write(*range);
                self.out.push(')');
            }
            AtomKind::Pid => self.out.push_str("pid()"),
            AtomKind::Port => self.out.push_str("port()"),
            AtomKind::Reference => self.out.push_str("reference()"),
            AtomKind::Param(p) => {
                let _ = write!(self.out, "P{}", p.0);
            }
            AtomKind::UserType(r, args) | AtomKind::Opaque(r, args) => {
                // Render as the qualified call `m:t(...)`, parentheses
                // included for the zero-argument form (`m:t()`): Erlang's
                // remote_type grammar has no argument-less production.
                // For Opaque the opacity is implicit in the qualified
                // name (Erlang typespec syntax has no `opaque(...)`
                // wrapper).
                self.write_qualified_name(r);
                self.out.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(", ");
                    }
                    self.write(*a);
                }
                self.out.push(')');
            }
        }
    }

    fn write_qualified_name(&mut self, r: &erly_symbols::TypeRef) {
        // Both the module name and the type name are atoms; non-bare atoms
        // (reserved words, contain non-bare characters, etc.) must be
        // single-quoted to round-trip as valid Erlang source. Same discipline
        // as `write_atom` above; the module side routes through the
        // streaming `write_erlang_atom_form`, which applies the same quoting
        // without the atom round-trip's 255-character cap, so an over-long
        // structured module name (a deep Gleam path) renders in full
        // instead of collapsing to a placeholder.
        let _ = r.module().write_erlang_atom_form(&mut self.out);
        self.out.push(':');
        erly_symbols::push_atom_name(&mut self.out, r.name().as_str());
    }

    /// Erlang float literals always carry a decimal point (`1.0`, never
    /// `1`); Rust's `Display` omits it for integral values, which would
    /// display the float as an integer literal.
    fn write_float_lit(&mut self, v: f64) {
        let s = v.to_string();
        self.out.push_str(&s);
        if v.is_finite() && !s.contains('.') {
            self.out.push_str(".0");
        }
    }

    fn write_int_range(&mut self, r: IntRange) {
        match (r.low, r.high) {
            (IntBound::NegInf, IntBound::PosInf) => self.out.push_str("integer()"),
            (IntBound::Value(0), IntBound::PosInf) => self.out.push_str("non_neg_integer()"),
            (IntBound::Value(1), IntBound::PosInf) => self.out.push_str("pos_integer()"),
            (IntBound::NegInf, IntBound::Value(-1)) => self.out.push_str("neg_integer()"),
            (IntBound::Value(a), IntBound::Value(b)) if a == b => {
                let _ = write!(self.out, "{a}");
            }
            (IntBound::Value(a), IntBound::Value(b)) => {
                let _ = write!(self.out, "{a}..{b}");
            }
            (IntBound::NegInf, IntBound::Value(b)) => {
                // Diagnostic spelling: Erlang has no source form for a
                // range open on the left. See the module docs.
                let _ = write!(self.out, "-inf..{b}");
            }
            (IntBound::Value(a), IntBound::PosInf) => {
                let _ = write!(self.out, "{a}..inf");
            }
            (IntBound::PosInf, _) | (_, IntBound::NegInf) => {
                // Empty range; should not occur in well-formed types.
                self.out.push_str("none()");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_primitive_singletons() {
        let ctx = TypeCtx::new();
        assert_eq!(render(&ctx, ctx.any()), "any()");
        assert_eq!(render(&ctx, ctx.none()), "none()");
        assert_eq!(render(&ctx, ctx.integer()), "integer()");
        assert_eq!(render(&ctx, ctx.non_neg_integer()), "non_neg_integer()");
        assert_eq!(render(&ctx, ctx.pos_integer()), "pos_integer()");
        assert_eq!(render(&ctx, ctx.float()), "float()");
        assert_eq!(render(&ctx, ctx.atom_any()), "atom()");
        assert_eq!(render(&ctx, ctx.binary()), "binary()");
        assert_eq!(render(&ctx, ctx.bitstring_any()), "bitstring()");
        assert_eq!(render(&ctx, ctx.pid()), "pid()");
        assert_eq!(render(&ctx, ctx.tuple_any()), "tuple()");
        assert_eq!(render(&ctx, ctx.function_any()), "fun()");
    }

    #[test]
    fn renders_atom_literal() {
        let ctx = TypeCtx::new();
        let ok = ctx.atom_lit("ok".parse().unwrap());
        assert_eq!(render(&ctx, ok), "ok");
    }

    #[test]
    fn renders_non_bare_atom_with_single_quotes() {
        // Atoms whose name is not a bare-name match (reserved word, contains
        // non-bare characters, etc.) must be single-quoted to round-trip as
        // valid Erlang source. The canonical quoting facility lives in
        // `erly_symbols::push_atom_name`.
        let ctx = TypeCtx::new();
        let plus = ctx.atom_lit("+".parse().unwrap());
        assert_eq!(render(&ctx, plus), "'+'");

        let space = ctx.atom_lit("hello world".parse().unwrap());
        assert_eq!(render(&ctx, space), "'hello world'");

        let capital = ctx.atom_lit("Foo".parse().unwrap());
        assert_eq!(render(&ctx, capital), "'Foo'");

        let reserved = ctx.atom_lit("case".parse().unwrap());
        assert_eq!(render(&ctx, reserved), "'case'");
    }

    #[test]
    fn renders_tuple() {
        let ctx = TypeCtx::new();
        let t = ctx.tuple(vec![ctx.atom_lit("state".parse().unwrap()), ctx.integer()]);
        assert_eq!(render(&ctx, t), "{state, integer()}");
    }

    #[test]
    fn renders_proper_list() {
        let ctx = TypeCtx::new();
        let t = ctx.proper_list(ctx.integer());
        assert_eq!(render(&ctx, t), "[integer()]");
    }

    #[test]
    fn renders_int_range() {
        let ctx = TypeCtx::new();
        let r = ctx.int_range(IntRange {
            low: IntBound::Value(1),
            high: IntBound::Value(10),
        });
        assert_eq!(render(&ctx, r), "1..10");
    }

    #[test]
    fn renders_function() {
        let ctx = TypeCtx::new();
        let f = ctx.function(vec![ctx.integer()], ctx.atom_any());
        assert_eq!(render(&ctx, f), "fun((integer()) -> atom())");
    }

    #[test]
    fn renders_negation_with_parens_for_complex_inner() {
        let ctx = TypeCtx::new();
        let foo = ctx.atom_lit("foo".parse().unwrap());
        let bar = ctx.atom_lit("bar".parse().unwrap());
        let union = ctx.union(vec![foo, bar]);
        let mut p = Printer::new(&ctx, HashSet::new());
        p.write_negation(union);
        let s = p.into_output();
        assert!(
            s.starts_with("not ("),
            "complex inner must be parenthesised: {s}"
        );
        assert!(
            s.ends_with(')'),
            "complex inner must close its parenthesis: {s}"
        );
        assert!(s.contains(" | "), "inner form should still be a union: {s}");
    }

    #[test]
    fn renders_qualified_user_type() {
        let ctx = TypeCtx::new();
        let r = erly_symbols::TypeRef::new(
            erly_symbols::ModuleRef::Erlang("queue".parse().unwrap()),
            "queue".parse().unwrap(),
            0,
        );
        let u = ctx.user_type(r, vec![]);
        // Zero-argument remote calls keep their parentheses, matching the
        // `remote_type` grammar productions.
        assert_eq!(render(&ctx, u), "queue:queue()");
    }

    #[test]
    fn renders_qualified_user_type_with_non_bare_atoms() {
        // Module and type atoms that need single-quoting must be quoted
        // by `write_qualified_name` too -- same discipline as `write_atom`.
        let ctx = TypeCtx::new();
        let r = erly_symbols::TypeRef::new(
            erly_symbols::ModuleRef::Erlang("My Mod".parse().unwrap()),
            "Foo".parse().unwrap(),
            0,
        );
        let u = ctx.user_type(r, vec![]);
        assert_eq!(render(&ctx, u), "'My Mod':'Foo'()");

        // Reserved-word type names need quoting too.
        let r2 = erly_symbols::TypeRef::new(
            erly_symbols::ModuleRef::Erlang("m".parse().unwrap()),
            "case".parse().unwrap(),
            0,
        );
        let u2 = ctx.user_type(r2, vec![]);
        assert_eq!(render(&ctx, u2), "m:'case'()");
    }

    #[test]
    fn renders_over_long_structured_module_in_full() {
        // A Gleam module path whose atom round-trip exceeds OTP's
        // 255-character atom cap must still render its full name; the
        // streaming module formatter has no length limit.
        let ctx = TypeCtx::new();
        let long_segment = "a".repeat(300);
        let r = erly_symbols::TypeRef::new(
            erly_symbols::ModuleRef::gleam(&[long_segment.as_str()]),
            "t".parse().unwrap(),
            0,
        );
        assert!(r.module().to_atom().is_err(), "precondition: atom cap");
        let u = ctx.user_type(r, vec![]);
        let rendered = render(&ctx, u);
        assert_eq!(rendered, format!("{long_segment}:t()"));
    }

    #[test]
    fn renders_cons_distinct_from_proper_list_of_union() {
        // `Cons(a, b)` renders as the cons spelling `[a | b]`, while a
        // proper list whose element type is the same union renders as
        // `list(a | b)`: Erlang's bracket syntax would re-parse
        // `[a | b]` as the list-of-union form, so the two shapes must not
        // share displayed text.
        let ctx = TypeCtx::new();
        let a = ctx.atom_lit("a".parse().unwrap());
        let b = ctx.atom_lit("b".parse().unwrap());
        let ab = ctx.union(vec![a, b]);
        let cons = ctx.cons(a, b);
        assert_eq!(render(&ctx, cons), "[a | b]");
        let list_of_union = ctx.proper_list(ab);
        assert_eq!(render(&ctx, list_of_union), "list(a | b)");
        // A single-type element keeps the bracket form.
        assert_eq!(render(&ctx, ctx.proper_list(a)), "[a]");
    }

    #[test]
    fn renders_float_literal_with_decimal_point() {
        // An integral float must not display as an integer literal.
        let ctx = TypeCtx::new();
        let one = ctx.positive_atom(crate::kind::AtomKind::FloatLit(crate::FloatLit(1.0)));
        assert_eq!(render(&ctx, one), "1.0");
        let half = ctx.positive_atom(crate::kind::AtomKind::FloatLit(crate::FloatLit(2.5)));
        assert_eq!(render(&ctx, half), "2.5");
        let neg = ctx.positive_atom(crate::kind::AtomKind::FloatLit(crate::FloatLit(-4.0)));
        assert_eq!(render(&ctx, neg), "-4.0");
    }

    #[test]
    fn renders_one_sided_ranges_in_diagnostic_notation() {
        // Ranges open on one side have no Erlang source form; they render
        // with an explicit unbounded endpoint rather than a truncated
        // range delimiter.
        let ctx = TypeCtx::new();
        let up_to = ctx.int_range(IntRange {
            low: IntBound::NegInf,
            high: IntBound::Value(10),
        });
        assert_eq!(render(&ctx, up_to), "-inf..10");
        let from = ctx.int_range(IntRange {
            low: IntBound::Value(5),
            high: IntBound::PosInf,
        });
        assert_eq!(render(&ctx, from), "5..inf");
    }

    #[test]
    fn cycle_binder_renders_label_at_introduction_site() {
        // The arena BDD is a DAG, so a real cycle cannot arise through the
        // public API; wire the binder set directly to exercise labelling.
        let ctx = TypeCtx::new();
        let outer = ctx.proper_list(ctx.integer());
        let mut binders: HashSet<Type> = HashSet::new();
        binders.insert(outer);
        let mut p = Printer::new(&ctx, binders);
        p.write(outer);
        assert_eq!(p.into_output(), "T0 = [integer()]");
    }

    #[test]
    fn back_edge_renders_short_label_without_recursing() {
        let ctx = TypeCtx::new();
        let outer = ctx.proper_list(ctx.integer());
        let mut binders: HashSet<Type> = HashSet::new();
        binders.insert(outer);
        let mut p = Printer::new(&ctx, binders);
        p.active.insert(outer, 0);
        p.next_label = 1;
        p.write(outer);
        assert_eq!(p.out, "T0", "back-edge must render as the short label");
    }
}
