//! The arena BDD manager: [`TypeCtx`] and the [`Type`] index.
//!
//! [`Type`] is a `Copy` newtype over a `u32` index into the ctx arena.
//! Equality is index comparison; structural sharing is the unique-table's
//! job. [`TypeCtx`] owns every mutable table behind interior mutability
//! ([`RefCell`] / [`Cell`]), so the recursive algebra threads `&TypeCtx`
//! rather than `&mut`.
//!
//! The two constants `False` (index 0) and `True` (index 1) are seeded at
//! construction so [`TypeCtx::none`] and [`TypeCtx::any`] are allocation-
//! free.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;

use erly_symbols::{Atom, TypeRef};

use crate::bdd::body::TypeBodyTable;
use crate::bdd::node::BddNode;
use crate::kind::{AtomKind, ImproperListAtom, IntBound, IntRange, MapShape, ParamId, TypeKind};
use crate::widening::WideningParams;

/// A hash-consed type in the lattice: an index into a [`TypeCtx`] arena.
///
/// `Type` is `Copy` and equality is index comparison. The unique table
/// gives identical BDD nodes the same index. Different nodes can still
/// describe the same set of values.
///
/// A `Type` is only meaningful against the [`TypeCtx`] that minted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Type(pub(crate) u32);

/// Index of the `False` (`none()`) node, seeded at ctx construction.
pub(crate) const FALSE: Type = Type(0);
/// Index of the `True` (`any()`) node, seeded at ctx construction.
pub(crate) const TRUE: Type = Type(1);

/// The binary operation a computed-table entry memoises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BinOp {
    Or,
    And,
}

#[derive(Debug)]
struct MapSnapshot<K, V> {
    parent: Option<Rc<MapSnapshot<K, V>>>,
    entries: HashMap<K, V>,
}

/// A hash map whose existing entries become immutable shared state at a fork.
///
/// Each ctx writes into its own local overlay. Forking moves that overlay into
/// an immutable snapshot layer shared by the source and child, so no keys or
/// values are cloned.
#[derive(Debug)]
pub(crate) struct SnapshotMap<K, V> {
    snapshot: Option<Rc<MapSnapshot<K, V>>>,
    local: HashMap<K, V>,
}

impl<K, V> Default for SnapshotMap<K, V> {
    fn default() -> Self {
        Self {
            snapshot: None,
            local: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash, V> SnapshotMap<K, V> {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn get(&self, key: &K) -> Option<&V> {
        if let Some(value) = self.local.get(key) {
            return Some(value);
        }

        let mut snapshot = self.snapshot.as_deref();
        while let Some(layer) = snapshot {
            if let Some(value) = layer.entries.get(key) {
                return Some(value);
            }
            snapshot = layer.parent.as_deref();
        }
        None
    }

    pub(crate) fn insert(&mut self, key: K, value: V) {
        self.local.insert(key, value);
    }

    pub(crate) fn clear(&mut self) {
        self.snapshot = None;
        self.local.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.local.is_empty() && self.snapshot.is_none()
    }

    pub(crate) fn fork(&mut self) -> Self {
        if !self.local.is_empty() {
            self.snapshot = Some(Rc::new(MapSnapshot {
                parent: self.snapshot.take(),
                entries: std::mem::take(&mut self.local),
            }));
        }

        Self {
            snapshot: self.snapshot.clone(),
            local: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn shares_snapshot_with(&self, other: &Self) -> bool {
        match (&self.snapshot, &other.snapshot) {
            (Some(left), Some(right)) => Rc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        }
    }
}

#[derive(Debug)]
struct NodeSnapshot {
    parent: Option<Rc<NodeSnapshot>>,
    start: usize,
    nodes: Vec<BddNode>,
}

#[derive(Debug)]
struct NodeArena {
    snapshot: Option<Rc<NodeSnapshot>>,
    snapshot_len: usize,
    local: Vec<BddNode>,
}

impl NodeArena {
    fn seeded() -> Self {
        let mut local = Vec::with_capacity(64);
        local.push(BddNode::False);
        local.push(BddNode::True);
        Self {
            snapshot: None,
            snapshot_len: 0,
            local,
        }
    }

    fn len(&self) -> usize {
        self.snapshot_len + self.local.len()
    }

    fn push(&mut self, node: BddNode) {
        self.local.push(node);
    }

    fn get(&self, index: usize) -> &BddNode {
        if index >= self.snapshot_len {
            return &self.local[index - self.snapshot_len];
        }

        let mut snapshot = self.snapshot.as_deref();
        while let Some(layer) = snapshot {
            if index >= layer.start {
                return &layer.nodes[index - layer.start];
            }
            snapshot = layer.parent.as_deref();
        }
        unreachable!("type index must refer to a node in this context")
    }

    fn fork(&mut self) -> Self {
        if !self.local.is_empty() {
            let start = self.snapshot_len;
            let nodes = std::mem::take(&mut self.local);
            self.snapshot_len += nodes.len();
            self.snapshot = Some(Rc::new(NodeSnapshot {
                parent: self.snapshot.take(),
                start,
                nodes,
            }));
        }

        Self {
            snapshot: self.snapshot.clone(),
            snapshot_len: self.snapshot_len,
            local: Vec::new(),
        }
    }

    #[cfg(test)]
    fn shares_snapshot_with(&self, other: &Self) -> bool {
        match (&self.snapshot, &other.snapshot) {
            (Some(left), Some(right)) => Rc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        }
    }
}

/// The arena BDD manager. Owns the unique-table (hash-cons), the
/// computed-table (memoised apply results), the user-type / opaque body
/// table, and the bounded expand-limit state. Pass it by shared
/// reference; interior mutability handles the rest.
pub struct TypeCtx {
    /// The node arena. `nodes[i]` is the `BddNode` for `Type(i)`.
    nodes: RefCell<NodeArena>,
    /// Hash-cons table: `BddNode -> Type`.
    unique: RefCell<SnapshotMap<BddNode, Type>>,
    /// Cross-call apply memoisation for `sup` / `inf`.
    computed_bin: RefCell<SnapshotMap<(BinOp, Type, Type), Type>>,
    /// Cross-call apply memoisation for `negate`.
    computed_not: RefCell<SnapshotMap<Type, Type>>,
    /// User-type / opaque body resolution table.
    body: RefCell<TypeBodyTable>,
    /// Convergence + expand-limit configuration the ctx was built with.
    widening: WideningParams,
    /// Current `expand_depth` recursion counter (user-type body
    /// unfolding). See [`crate::widening`].
    pub(crate) expand_depth: Cell<u32>,
    /// Current `expand_limit` BDD-node-count counter for the in-flight
    /// top-level lattice op.
    pub(crate) bdd_node_count: Cell<u32>,
    /// `true` while a top-level bounded lattice op (`sup` / `inf` /
    /// `is_subtype_in` / `is_empty_in`) is in flight.
    pub(crate) bdd_op_toplevel: Cell<bool>,
    /// Set when a proof inside the in-flight emptiness walk stayed
    /// undecided: a recursive user-type body unfolding that gave up at
    /// the configured `expand_depth` cap, a user-type body that does not
    /// resolve, or a bitstring line whose negatives may jointly cover
    /// the positives. Subset proofs that receive a conservative `false`
    /// answer consult this flag to tell a decided "inhabited" apart from
    /// an inconclusive answer; reset at the `is_empty_bdd` entry.
    pub(crate) bdd_unfold_gave_up: Cell<bool>,
}

impl Default for TypeCtx {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeCtx {
    /// Build an empty ctx with default widening parameters.
    pub fn new() -> Self {
        Self::with_widening(WideningParams::default())
    }

    /// Build an empty ctx with explicit widening parameters.
    pub fn with_widening(widening: WideningParams) -> Self {
        let mut unique = SnapshotMap::new();
        unique.insert(BddNode::False, FALSE);
        unique.insert(BddNode::True, TRUE);
        TypeCtx {
            nodes: RefCell::new(NodeArena::seeded()),
            unique: RefCell::new(unique),
            computed_bin: RefCell::new(SnapshotMap::new()),
            computed_not: RefCell::new(SnapshotMap::new()),
            body: RefCell::new(TypeBodyTable::new()),
            widening,
            expand_depth: Cell::new(0),
            bdd_node_count: Cell::new(0),
            bdd_op_toplevel: Cell::new(false),
            bdd_unfold_gave_up: Cell::new(false),
        }
    }

    /// The widening parameters this ctx was built with.
    pub fn widening(&self) -> WideningParams {
        self.widening
    }

    /// Build a new [`TypeCtx`] populated with all the arena state of
    /// `self`: interned nodes, hash-cons table, user-type body
    /// resolution, and apply memo-tables. Per-op counters reset to
    /// zero. Widening is inherited.
    ///
    /// Use this to amortise expensive ctx population (e.g.
    /// `erly_types_stdlib::register_stdlib_types`) across many
    /// short-lived per-SCC or per-module ctxs. Build the template once,
    /// fork per caller. Forking freezes each local store into an
    /// immutable snapshot layer shared by the source and child; no arena
    /// nodes or map entries are cloned. Each ctx then grows through
    /// independent local overlays.
    ///
    /// `Type` indices minted in the template remain valid in the
    /// fork: both ctxs see the same arena layout. Indices minted in
    /// the fork are NOT valid against the template (the fork's arena
    /// grows independently).
    pub fn fork(&self) -> Self {
        let nodes = self.nodes.borrow_mut().fork();
        let unique = self.unique.borrow_mut().fork();
        let computed_bin = self.computed_bin.borrow_mut().fork();
        let computed_not = self.computed_not.borrow_mut().fork();
        let body = self.body.borrow_mut().fork();

        TypeCtx {
            nodes: RefCell::new(nodes),
            unique: RefCell::new(unique),
            computed_bin: RefCell::new(computed_bin),
            computed_not: RefCell::new(computed_not),
            body: RefCell::new(body),
            widening: self.widening,
            expand_depth: Cell::new(0),
            bdd_node_count: Cell::new(0),
            bdd_op_toplevel: Cell::new(false),
            bdd_unfold_gave_up: Cell::new(false),
        }
    }

    /// [`fork`](Self::fork) with explicit widening override.
    ///
    /// When the override differs from the template's widening, the
    /// inherited apply memo tables are flushed so the fork applies its
    /// own operation limits.
    pub fn fork_with_widening(&self, widening: WideningParams) -> Self {
        let mut forked = self.fork();
        if widening != forked.widening {
            forked.computed_bin.borrow_mut().clear();
            forked.computed_not.borrow_mut().clear();
        }
        forked.widening = widening;
        forked
    }

    // -----------------------------------------------------------------
    // Arena primitives
    // -----------------------------------------------------------------

    /// Hash-cons a node into a [`Type`]: return the existing index if the
    /// node was already interned, otherwise push it onto the arena.
    pub(crate) fn intern(&self, node: BddNode) -> Type {
        if let Some(&t) = self.unique.borrow().get(&node) {
            return t;
        }
        let mut nodes = self.nodes.borrow_mut();
        let idx = nodes.len() as u32;
        let t = Type(idx);
        nodes.push(node.clone());
        self.unique.borrow_mut().insert(node, t);
        t
    }

    /// Clone the node backing a type before recursing or interning.
    pub(crate) fn node(&self, t: Type) -> BddNode {
        self.with_node(t, Clone::clone)
    }

    pub(crate) fn with_node<R>(&self, t: Type, inspect: impl FnOnce(&BddNode) -> R) -> R {
        inspect(self.nodes.borrow().get(t.0 as usize))
    }

    /// `true` if `t` is the `True` (`any()`) constant.
    pub(crate) fn is_true(&self, t: Type) -> bool {
        t == TRUE
    }

    /// `true` if `t` is the `False` (`none()`) constant.
    pub(crate) fn is_false(&self, t: Type) -> bool {
        t == FALSE
    }

    // -----------------------------------------------------------------
    // Computed-table accessors
    // -----------------------------------------------------------------

    pub(crate) fn computed_bin_get(&self, op: BinOp, a: Type, b: Type) -> Option<Type> {
        self.computed_bin.borrow().get(&(op, a, b)).copied()
    }

    pub(crate) fn computed_bin_put(&self, op: BinOp, a: Type, b: Type, result: Type) {
        self.computed_bin.borrow_mut().insert((op, a, b), result);
    }

    pub(crate) fn computed_not_get(&self, a: Type) -> Option<Type> {
        self.computed_not.borrow().get(&a).copied()
    }

    pub(crate) fn computed_not_put(&self, a: Type, result: Type) {
        self.computed_not.borrow_mut().insert(a, result);
    }

    // -----------------------------------------------------------------
    // Body table accessors
    // -----------------------------------------------------------------

    /// Register the resolved body of a `-type` declaration for `r` at the
    /// given arity. Replaces any prior body under the same key.
    pub fn define_body(&self, r: &TypeRef, arity: usize, body: Type) {
        self.body
            .borrow_mut()
            .insert(crate::bdd::body::TypeBodyKey::from_type_ref(r, arity), body);
    }

    /// Register the underlying body of an `-opaque` declaration for `r` at
    /// the given arity. The body is visible to subtype and emptiness
    /// checks that name `r`'s defining module, so an opaque is treated as
    /// transparent inside its own module and opaque elsewhere.
    ///
    /// Opaque resolution prefers the dedicated opaque table and falls
    /// back to a regular `-type` body registered under the same key
    /// (see `TypeBodyTable::get_opaque`).
    pub fn define_opaque_body(&self, r: &TypeRef, arity: usize, body: Type) {
        self.body
            .borrow_mut()
            .insert_opaque_body(crate::bdd::body::TypeBodyKey::from_type_ref(r, arity), body);
    }

    /// Look up the underlying body of a `-type` declaration for structural
    /// pattern-match inspection. Returns `None` when no body has been
    /// registered for `(r, arity)` (either the type is unknown or the
    /// body table was not seeded via `define_body` / `register_into`).
    ///
    /// Use this for UserType alias resolution in structural matchers
    /// (e.g. pattern-match checkers that dispatch on `TypeKind` directly
    /// rather than delegating to the BDD emptiness machinery).
    pub fn resolve_user_type_body(&self, r: &TypeRef, arity: usize) -> Option<Type> {
        self.body
            .borrow()
            .get(&crate::bdd::body::TypeBodyKey::from_type_ref(r, arity))
    }

    pub(crate) fn resolve_user_type(&self, r: &TypeRef, arity: usize) -> Option<Type> {
        self.resolve_user_type_body(r, arity)
    }

    pub(crate) fn resolve_opaque(&self, r: &TypeRef, arity: usize) -> Option<Type> {
        self.body
            .borrow()
            .get_opaque(&crate::bdd::body::TypeBodyKey::from_type_ref(r, arity))
    }

    pub(crate) fn no_active_body(&self) -> bool {
        self.body.borrow().is_empty()
    }

    // -----------------------------------------------------------------
    // Constructors
    // -----------------------------------------------------------------

    /// `any()`: top of the lattice.
    pub fn any(&self) -> Type {
        TRUE
    }

    /// `none()`: bottom of the lattice.
    pub fn none(&self) -> Type {
        FALSE
    }

    /// The canonical "single positive atom" node `Branch { atom, any,
    /// none }`.
    pub(crate) fn positive_atom(&self, atom: AtomKind) -> Type {
        // A reversed integer range is the empty set, not a rigid leaf:
        // normalise to none() so every IntRange leaf is inhabited by
        // construction. (OTP maps reversed finite bounds to bottom,
        // `erl_types.erl::from_range`.) Without this the emptiness walk
        // and the rigid-leaf subtype shortcut would both treat the
        // value-less interval as a concrete integer type.
        if let AtomKind::IntRange(range) = &atom
            && range.is_empty_interval()
        {
            return FALSE;
        }
        self.intern(BddNode::Branch {
            atom,
            if_in: TRUE,
            if_out: FALSE,
        })
    }

    /// Singleton type for a specific atom literal (e.g. the `Type`
    /// representing only `'ok'`).
    pub fn atom_lit(&self, name: Atom) -> Type {
        self.positive_atom(AtomKind::AtomLit(name))
    }

    /// All atoms (`atom()`).
    pub fn atom_any(&self) -> Type {
        self.positive_atom(AtomKind::AtomAny)
    }

    /// `boolean()` = `true | false`. A fixed builtin: the two literals
    /// join through the raw apply op, outside both the caller-configured
    /// union widening and the `expand_limit` budget scope, so neither can
    /// broaden or truncate the two-literal type (a ctx with
    /// `set_size_limit == 1` widens caller unions of two distinct
    /// literals to `atom()`, and one with `expand_limit == 1` still
    /// observes exactly the two-literal boolean).
    pub fn boolean(&self) -> Type {
        let t = self.atom_lit(Atom::from_utf8(b"true").expect("static atom"));
        let f = self.atom_lit(Atom::from_utf8(b"false").expect("static atom"));
        crate::bdd::apply::bdd_or(self, t, f)
    }

    /// A specific integer range.
    pub fn int_range(&self, range: IntRange) -> Type {
        self.positive_atom(AtomKind::IntRange(range))
    }

    /// All integers (`integer()`).
    pub fn integer(&self) -> Type {
        self.int_range(IntRange::all())
    }

    /// All non-negative integers (`non_neg_integer()`).
    pub fn non_neg_integer(&self) -> Type {
        self.int_range(IntRange::non_neg())
    }

    /// Positive integers (`pos_integer()`): the range `1..+inf`.
    pub fn pos_integer(&self) -> Type {
        self.int_range(IntRange {
            low: IntBound::Value(1),
            high: IntBound::PosInf,
        })
    }

    /// All floats (`float()`).
    pub fn float(&self) -> Type {
        self.positive_atom(AtomKind::Float)
    }

    /// All numbers (`number()`).
    pub fn number(&self) -> Type {
        let i = self.integer();
        let f = self.float();
        self.union_pair(i, f)
    }

    /// `binary()`.
    pub fn binary(&self) -> Type {
        self.bitstring(8, 0)
    }

    /// `bitstring()`.
    pub fn bitstring_any(&self) -> Type {
        self.bitstring(1, 0)
    }

    /// A bitstring with the given unit and base (both in bits).
    pub fn bitstring(&self, unit: u32, base: u32) -> Type {
        self.positive_atom(AtomKind::Bitstring { unit, base })
    }

    /// A non-empty binary (`nonempty_binary()`): `binary() AND NOT <<>>`.
    pub fn nonempty_binary(&self) -> Type {
        let bin = self.binary();
        let empty = self.bitstring(0, 0);
        let not_empty = self.negation(empty);
        self.intersection_pair(bin, not_empty)
    }

    /// A non-empty bitstring (`nonempty_bitstring()`): `bitstring() AND
    /// NOT <<>>`.
    pub fn nonempty_bitstring(&self) -> Type {
        let bs = self.bitstring_any();
        let empty = self.bitstring(0, 0);
        let not_empty = self.negation(empty);
        self.intersection_pair(bs, not_empty)
    }

    /// A tuple of the given element types.
    pub fn tuple(&self, elements: Vec<Type>) -> Type {
        self.positive_atom(AtomKind::Tuple(elements))
    }

    /// All tuples (`tuple()`).
    pub fn tuple_any(&self) -> Type {
        self.positive_atom(AtomKind::TupleAny)
    }

    /// The empty list `[]` (`nil`).
    pub fn empty_list(&self) -> Type {
        self.positive_atom(AtomKind::EmptyList)
    }

    /// `nil` is `[]` in Erlang / Elixir.
    pub fn nil(&self) -> Type {
        self.empty_list()
    }

    /// A list cell `[head | tail]`.
    pub fn cons(&self, head: Type, tail: Type) -> Type {
        self.positive_atom(AtomKind::Cons(head, tail))
    }

    /// A proper list of `element` (`[element]`).
    pub fn proper_list(&self, element: Type) -> Type {
        self.positive_atom(AtomKind::ProperList(element))
    }

    /// A non-empty proper list of `element` (`[element, ...]`):
    /// `ProperList(element) AND NOT []`.
    pub fn nonempty_list(&self, element: Type) -> Type {
        let pl = self.proper_list(element);
        let empty = self.empty_list();
        let not_empty = self.negation(empty);
        self.intersection_pair(pl, not_empty)
    }

    /// The raw constructor for `mu X. term | Cons(head, X)`, exposed
    /// for oracle round-tripping and tooling that reconstructs the exact
    /// atom it observed. A value is either a terminator drawn from `term`
    /// or another cons cell of `head` whose tail recurses; this is the
    /// inner fixpoint behind the improper-list family. Unlike the
    /// public list constructors it admits the bare terminator itself
    /// (e.g. `done`), so it is a spine internal, not a list type.
    ///
    /// # When to use
    ///
    /// Most callers want [`Self::improper_list`],
    /// [`Self::maybe_improper_list`], or
    /// [`Self::nonempty_maybe_improper_list`]; reach for
    /// `improper_list_tail` only when you need the raw atom (oracle
    /// round-trip, atom-equality test) or as the tail of an outer cons.
    /// The wrappers add the outer cons (or empty list) that gives the
    /// result proper list shape; a bare `term` value reached through
    /// `improper_list_tail` is the spine terminator, and need not be a
    /// list itself.
    pub fn improper_list_tail(&self, head: Type, term: Type) -> Type {
        self.positive_atom(AtomKind::ImproperList(ImproperListAtom::new(head, term)))
    }

    /// `nonempty_improper_list(head, term)`: one-or-more `head` elements
    /// with the spine terminated EXACTLY by a value from `term` (never
    /// `nil` unless `term` itself admits it). This is the direct lowering
    /// of Erlang's `nonempty_improper_list` and OTP's `?nonempty_list(
    /// head, term)`: `Cons(head, mu X. term | Cons(head, X))`.
    pub fn improper_list(&self, head: Type, term: Type) -> Type {
        let tail = self.improper_list_tail(head, term);
        self.cons(head, tail)
    }

    /// `maybe_improper_list(head, term)`: zero-or-more `head` elements
    /// whose spine is terminated by a value from `term`. Matches OTP's
    /// `t_maybe_improper_list(Content, Termination)` (`erl_types.erl`):
    /// an empty content or an empty termination leaves nothing, and the
    /// empty list is a member exactly when `term` admits it
    /// (`t_inf_aux(?nil, list(_, T, _)) = t_inf(?nil, T)`). The bare
    /// terminator itself is never a member — `maybe_improper_list(atom(),
    /// done)` does not admit `done` — and nil never joins the spine on
    /// its own; it enters only through `term`.
    ///
    /// Like OTP's list record, which carries `Termination` in the type
    /// itself, the nil admission stays carried by the terminator: the
    /// result unions `term & []` rather than a decided `[]`, so a
    /// terminator that is an unresolved parameter or alias keeps the
    /// admission undecided until its body resolves, and parameter
    /// substitution decides it from the substituted terminator.
    pub fn maybe_improper_list(&self, head: Type, term: Type) -> Type {
        if crate::ops::is_empty(self, head) || crate::ops::is_empty(self, term) {
            return self.none();
        }
        let spine = self.improper_list(head, term);
        let nil_admission = self.intersection_pair(term, self.empty_list());
        if crate::ops::is_empty(self, nil_admission) {
            spine
        } else {
            self.union_pair(spine, nil_admission)
        }
    }

    /// `nonempty_maybe_improper_list(head, term)`: one-or-more `head`
    /// elements terminated by a value from `term`:
    /// `Cons(head, mu X. term | Cons(head, X))`. OTP lowers this form to
    /// the same `t_cons(head, term)` as `nonempty_improper_list/2`
    /// (`erl_types.erl::from_form`), so like that constructor it injects
    /// no nil; the empty list is excluded and the terminator is `term`
    /// exactly.
    pub fn nonempty_maybe_improper_list(&self, head: Type, term: Type) -> Type {
        self.improper_list(head, term)
    }

    /// A map with an explicit shape.
    pub fn map_with_shape(&self, shape: MapShape) -> Type {
        self.positive_atom(AtomKind::Map(shape))
    }

    /// Whether a map key is a bare atom literal or single-integer range.
    pub(crate) fn is_singleton_map_key(&self, key: Type) -> bool {
        self.with_node(key, |node| match node {
            BddNode::Branch { atom: AtomKind::AtomLit(_), if_in: TRUE, if_out: FALSE } => true,
            BddNode::Branch { atom: AtomKind::IntRange(range), if_in: TRUE, if_out: FALSE } => {
                matches!((range.low, range.high), (IntBound::Value(a), IntBound::Value(b)) if a == b)
            }
            _ => false,
        })
    }

    /// An open map admitting any key/value pair (`map()`).
    pub fn map_any(&self) -> Type {
        let any = self.any();
        self.map_with_shape(MapShape {
            required: Vec::new(),
            optional: Vec::new(),
            rest: Some((any, any)),
        })
    }

    /// A function with the given domain and range.
    pub fn function(&self, domain: Vec<Type>, range: Type) -> Type {
        self.positive_atom(AtomKind::Function(domain, range))
    }

    /// All functions (`fun()`).
    pub fn function_any(&self) -> Type {
        self.positive_atom(AtomKind::FunctionAny)
    }

    /// A function of any arity with a known return type: `fun((...) -> R)`.
    ///
    /// Strictly narrower than [`Self::function_any`] when `range` is not
    /// `any()`. The lattice models this as a distinct atomic kind rather
    /// than the (infinite) union `⋃_{k ≥ 0} Function([any; k], range)` it
    /// semantically is; subtype and intersection rules are defined
    /// directly in the BDD machinery.
    ///
    /// Normalisation: when `range == any()` this is exactly
    /// [`Self::function_any`], so we collapse to that to avoid two
    /// representations of the same type.
    pub fn function_any_arity(&self, range: Type) -> Type {
        self.positive_atom(self.function_any_arity_atom(range))
    }

    pub(crate) fn function_any_arity_atom(&self, range: Type) -> AtomKind {
        if range == self.any() {
            AtomKind::FunctionAny
        } else {
            AtomKind::FunctionAnyArity(range)
        }
    }

    /// `pid()`.
    pub fn pid(&self) -> Type {
        self.positive_atom(AtomKind::Pid)
    }

    /// `port()`.
    pub fn port(&self) -> Type {
        self.positive_atom(AtomKind::Port)
    }

    /// `reference()`.
    pub fn reference(&self) -> Type {
        self.positive_atom(AtomKind::Reference)
    }

    /// A locally-bound type parameter `Param(idx)`. Rewritten via
    /// [`crate::bdd::substitute::substitute_params_at_indices`] once
    /// concrete arguments are known.
    pub fn param(&self, idx: u32) -> Type {
        self.positive_atom(AtomKind::Param(ParamId(idx)))
    }

    /// Reference to a user-defined named type (a type declared via
    /// `-type`). `r` identifies the declaration; `args` are the parametric
    /// arguments. The owned vector becomes the atom's immutable
    /// allocation-sharing [`NamedTypeArgs`](crate::kind::NamedTypeArgs);
    /// an empty vector keeps the zero-arity representation allocation-free.
    /// Register the resolved body with
    /// [`define_body`](Self::define_body) before running lattice ops that
    /// need to unfold the alias.
    pub fn user_type(&self, r: TypeRef, args: Vec<Type>) -> Type {
        self.positive_atom(AtomKind::UserType(r, args.into()))
    }

    /// Reference to an opaque user-defined type. Unlike `user_type`,
    /// opaque types preserve their `TypeRef` identity across subtype /
    /// intersection checks; downstream callers cannot peek inside the
    /// body. Arguments use the same immutable shared representation as
    /// [`user_type`](Self::user_type).
    pub fn opaque(&self, r: TypeRef, args: Vec<Type>) -> Type {
        self.positive_atom(AtomKind::Opaque(r, args.into()))
    }

    // -----------------------------------------------------------------
    // Lattice operations (thin methods over the free ops in `ops`)
    // -----------------------------------------------------------------

    /// Union of types via `balanced_reduce`, which combines the inputs
    /// pairwise in place over O(log N) iterative rounds (a left-fold
    /// would build O(N) intermediate results). The BDD depth of each
    /// intermediate depends on the atom ordering and the specific types
    /// being unioned, not on N; two unions of the same N types can
    /// produce BDDs of very different depths.
    ///
    /// `ctx.union(vec![])` is `none()`. Pre-reduces under the ctx's
    /// [`WideningParams`] when the convergence knobs are non-zero:
    /// `set_size_limit` collapses a union of more distinct atom literals
    /// to `atom()`, and `tuple_arity_widen` collapses a tuple union
    /// spanning more arities to `tuple_any()`.
    pub fn union(&self, types: Vec<Type>) -> Type {
        let mut widened = crate::widening::widen_union_inputs(self, types);
        let none = self.none();
        balanced_reduce(&mut widened, none, |a, b| crate::ops::sup(self, a, b))
    }

    /// Slice-accepting multi-type union helper. Stages up to 8 inputs
    /// without allocating a temporary `Vec<Type>`; the lattice work
    /// underneath still allocates as [`union`](Self::union) does.
    ///
    /// The stack staging applies only while the configured convergence
    /// caps admit the input count: the staged path skips the union
    /// pre-reduction, so a slice whose length exceeds an enabled
    /// `set_size_limit` or `tuple_arity_widen` cap falls back to the
    /// allocating [`union`](Self::union) path, where that collapse runs.
    ///
    /// Preserves the exact semantics of [`union`](Self::union), including
    /// [`WideningParams`] pre-reduction.
    pub fn union2(&self, types: &[Type]) -> Type {
        match types {
            [] => self.none(),
            [only] => *only,
            [a, b] => self.union_pair(*a, *b),
            many if many.len() <= 8 => {
                let params = self.widening();
                let within_atom_cap =
                    params.set_size_limit == 0 || many.len() <= params.set_size_limit as usize;
                let within_tuple_cap = params.tuple_arity_widen == 0
                    || many.len() <= params.tuple_arity_widen as usize;
                if within_atom_cap && within_tuple_cap {
                    let none = self.none();
                    let mut buf = [none; 8];
                    buf[..many.len()].copy_from_slice(many);
                    balanced_reduce(&mut buf[..many.len()], none, |a, b| {
                        crate::ops::sup(self, a, b)
                    })
                } else {
                    self.union(many.to_vec())
                }
            }
            many => self.union(many.to_vec()),
        }
    }

    /// Alias for [`union2`](Self::union2) accepting a borrowed slice of types.
    #[inline]
    pub fn union_slice(&self, types: &[Type]) -> Type {
        self.union2(types)
    }

    /// Intersection of types. Intersection of zero types (the identity
    /// element for intersection) is `any()`. (Not to be confused with the
    /// set-theoretic "empty intersection" which would be `none()`.)
    pub fn intersection(&self, mut types: Vec<Type>) -> Type {
        let any = self.any();
        balanced_reduce(&mut types, any, |a, b| crate::ops::inf(self, a, b))
    }

    /// Slice-accepting multi-type intersection helper (allocation-free for up
    /// to 8 elements).
    pub fn intersection_slice(&self, types: &[Type]) -> Type {
        match types {
            [] => self.any(),
            [only] => *only,
            [a, b] => self.intersection_pair(*a, *b),
            many if many.len() <= 8 => {
                let any = self.any();
                let mut buf = [any; 8];
                buf[..many.len()].copy_from_slice(many);
                balanced_reduce(&mut buf[..many.len()], any, |a, b| {
                    crate::ops::inf(self, a, b)
                })
            }
            many => self.intersection(many.to_vec()),
        }
    }

    /// Binary union of two types without allocating a `Vec`, preserving
    /// [`WideningParams`] convergence behaviour.
    pub fn union_pair(&self, a: Type, b: Type) -> Type {
        crate::widening::widen_union_pair(self, a, b).unwrap_or_else(|| crate::ops::sup(self, a, b))
    }

    /// Binary intersection of two types without allocating a `Vec`.
    pub fn intersection_pair(&self, a: Type, b: Type) -> Type {
        crate::ops::inf(self, a, b)
    }

    /// Negation of a type. Equivalent to `any() \ ty` (the
    /// set-theoretic complement).
    pub fn negation(&self, ty: Type) -> Type {
        crate::ops::negate(self, ty)
    }

    /// Derive a [`TypeKind`] structural view of `t`. Structural readback
    /// performs ctx work: the general path interns the Shannon-expansion
    /// atoms (positive and negative branch copies) through the arena and
    /// unique table.
    pub fn kind(&self, t: Type) -> TypeKind {
        crate::bdd::view::to_kind(self, t)
    }

    /// Reconstruct a [`Type`] from a [`TypeKind`] view. Structural,
    /// not a round-trip inverse of [`kind`](Self::kind). A caller that
    /// does `ctx.from_kind(ctx.kind(t))` may get a `Type` index
    /// different from `t` because reconstruction goes through `union` /
    /// `intersection` / `negation` (which intern through the
    /// unique-table); the resulting BDD may not match the original even
    /// though the represented set is the same. Reconstruction is also
    /// bounded by the configured convergence caps, and a reconstruction
    /// whose union work passes the `expand_limit` budget gives up and
    /// widens to `any()`, growing the represented set: with
    /// `expand_limit = 1`, `from_kind(kind(boolean()))` reconstructs
    /// `any()`, not the two-literal boolean. Use for building types from
    /// a structural description, not as a true identity round-trip.
    pub fn from_kind(&self, kind: TypeKind) -> Type {
        match kind {
            TypeKind::Any => self.any(),
            TypeKind::None => self.none(),
            TypeKind::Atom(atom) => self.positive_atom(atom),
            TypeKind::Union(parts) => self.union(parts),
            TypeKind::Intersection(parts) => self.intersection(parts),
            TypeKind::Negation(inner) => self.negation(inner),
        }
    }
}

/// Balanced pair-up reduction over an associative + commutative
/// combinator. Empty input returns `identity`; single-element input
/// returns that element unchanged. Reduction rounds are O(log N)
/// instead of O(N) for a left-fold over N values, keeping the
/// intermediate BDD shape balanced.
fn balanced_reduce<F>(types: &mut [Type], identity: Type, mut combine: F) -> Type
where
    F: FnMut(Type, Type) -> Type,
{
    if types.is_empty() {
        return identity;
    }
    let mut len = types.len();
    while len > 1 {
        let round_len = len;
        let mut read = 0;
        let mut write = 0;
        while read + 1 < round_len {
            types[write] = combine(types[read], types[read + 1]);
            read += 2;
            write += 1;
        }
        if read < round_len {
            types[write] = types[read];
            write += 1;
        }
        len = write;
    }
    types[0]
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn fork_shares_frozen_storage_without_cloning_entries() {
        let template = TypeCtx::new();
        let integer = template.integer();
        let float = template.float();
        let union = template.union(vec![integer, float]);
        let _ = template.negation(union);

        let reference = TypeRef::new(
            erly_symbols::ModuleRef::Erlang("snapshot".parse().unwrap()),
            "body".parse().unwrap(),
            0,
        );
        template.define_body(&reference, 0, integer);

        let forked = template.fork();

        assert!(
            template
                .nodes
                .borrow()
                .shares_snapshot_with(&forked.nodes.borrow())
        );
        assert!(
            template
                .unique
                .borrow()
                .shares_snapshot_with(&forked.unique.borrow())
        );
        assert!(
            template
                .computed_bin
                .borrow()
                .shares_snapshot_with(&forked.computed_bin.borrow())
        );
        assert!(
            template
                .computed_not
                .borrow()
                .shares_snapshot_with(&forked.computed_not.borrow())
        );
        assert!(
            template
                .body
                .borrow()
                .shares_snapshot_with(&forked.body.borrow())
        );
    }

    #[test]
    fn nested_forks_read_shared_layers_and_isolate_local_nodes() {
        let template = TypeCtx::new();
        let root = template.atom_lit("root".parse().unwrap());
        let first = template.fork();
        let first_only = first.atom_lit("first".parse().unwrap());
        let second = first.fork();

        assert_eq!(second.atom_lit("root".parse().unwrap()), root);
        assert_eq!(second.atom_lit("first".parse().unwrap()), first_only);

        let first_divergent = first.atom_lit("left".parse().unwrap());
        let second_divergent = second.atom_lit("right".parse().unwrap());
        assert_eq!(
            first_divergent, second_divergent,
            "independent arenas may reuse the same local index"
        );
        assert_eq!(
            first.kind(first_divergent),
            TypeKind::Atom(AtomKind::AtomLit("left".parse().unwrap()))
        );
        assert_eq!(
            second.kind(second_divergent),
            TypeKind::Atom(AtomKind::AtomLit("right".parse().unwrap()))
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn in_place_balanced_reduce_matches_round_allocating_reference(
            values in prop::collection::vec(any::<u32>(), 0..128),
        ) {
            let (actual, actual_trace, capacity_before, capacity_after) =
                reduce_in_place_with_trace(&values);
            let (expected, expected_trace) = reduce_reference_with_trace(&values);

            prop_assert_eq!(actual, expected);
            prop_assert_eq!(actual_trace, expected_trace);
            prop_assert_eq!(capacity_after, capacity_before);
        }
    }

    #[test]
    fn balanced_reduce_preserves_exact_pairing_for_small_lengths() {
        for len in 0..=17 {
            let values: Vec<u32> = (0..len).collect();
            let (actual, actual_trace, capacity_before, capacity_after) =
                reduce_in_place_with_trace(&values);
            let (expected, expected_trace) = reduce_reference_with_trace(&values);

            assert_eq!(actual, expected, "length {len}");
            assert_eq!(actual_trace, expected_trace, "length {len}");
            assert_eq!(capacity_after, capacity_before, "length {len}");
        }
    }

    #[test]
    fn internal_pair_seams_match_nary_entry_points() {
        for ctx in [
            TypeCtx::new(),
            TypeCtx::with_widening(WideningParams {
                set_size_limit: 1,
                tuple_arity_widen: 1,
                ..WideningParams::default()
            }),
        ] {
            let values = [
                ctx.atom_lit(Atom::from_utf8(b"a").unwrap()),
                ctx.atom_lit(Atom::from_utf8(b"b").unwrap()),
                ctx.integer(),
                ctx.float(),
                ctx.tuple(Vec::new()),
                ctx.tuple(vec![ctx.any()]),
            ];
            for &a in &values {
                for &b in &values {
                    assert_eq!(ctx.union_pair(a, b), ctx.union(vec![a, b]));
                    assert_eq!(ctx.intersection_pair(a, b), ctx.intersection(vec![a, b]));
                }
            }
        }
    }

    #[test]
    fn standard_pair_constructors_keep_exact_nary_results() {
        let ctx = TypeCtx::new();
        let true_atom = ctx.atom_lit(Atom::from_utf8(b"true").unwrap());
        let false_atom = ctx.atom_lit(Atom::from_utf8(b"false").unwrap());
        assert_eq!(ctx.boolean(), ctx.union(vec![true_atom, false_atom]));

        assert_eq!(ctx.number(), ctx.union(vec![ctx.integer(), ctx.float()]));

        let binary = ctx.binary();
        let bitstring = ctx.bitstring_any();
        let not_empty = ctx.negation(ctx.bitstring(0, 0));
        assert_eq!(
            ctx.nonempty_binary(),
            ctx.intersection(vec![binary, not_empty])
        );
        assert_eq!(
            ctx.nonempty_bitstring(),
            ctx.intersection(vec![bitstring, not_empty])
        );

        let element = ctx.integer();
        let proper = ctx.proper_list(element);
        let not_nil = ctx.negation(ctx.empty_list());
        assert_eq!(
            ctx.nonempty_list(element),
            ctx.intersection(vec![proper, not_nil])
        );

        let term = ctx.atom_any();
        // OTP parity (`erl_types.erl`): with a nil-excluding terminator
        // the maybe form is the one-or-more cons spine (identical to the
        // nonempty variant and to `nonempty_improper_list`), and the
        // nonempty variant stays that spine; nil joins only through
        // `term`, so the bare fixpoint spine atom is never the public
        // maybe result.
        assert_eq!(
            ctx.maybe_improper_list(element, ctx.atom_lit(Atom::known("done"))),
            ctx.improper_list(element, ctx.atom_lit(Atom::known("done")))
        );
        assert_ne!(
            ctx.maybe_improper_list(element, ctx.atom_lit(Atom::known("done"))),
            ctx.improper_list_tail(element, ctx.atom_lit(Atom::known("done")))
        );
        assert_eq!(
            ctx.nonempty_maybe_improper_list(element, term),
            ctx.improper_list(element, term)
        );

        // Slice-accepting union2 / union_slice / intersection_slice match Vec forms.
        assert_eq!(ctx.union2(&[]), ctx.none());
        assert_eq!(ctx.union2(&[element]), element);
        assert_eq!(
            ctx.union2(&[true_atom, false_atom]),
            ctx.union(vec![true_atom, false_atom])
        );
        let four = [true_atom, false_atom, element, ctx.float()];
        assert_eq!(ctx.union2(&four), ctx.union(four.to_vec()));
        assert_eq!(ctx.union_slice(&four), ctx.union(four.to_vec()));
        assert_eq!(ctx.intersection_slice(&[]), ctx.any());
        assert_eq!(ctx.intersection_slice(&[element]), element);
        assert_eq!(
            ctx.intersection_slice(&[proper, not_nil, ctx.any()]),
            ctx.intersection(vec![proper, not_nil, ctx.any()])
        );
    }

    /// Differential facts against pinned OTP 29.1.2 (`erl_types.erl`):
    /// `t_inf(maybe_improper_list(atom, done), [ready])` and
    /// `t_inf(.., nil)` are both `none`, and `t_cons(atom, done)` (what
    /// the nonempty two-argument forms lower to) agrees. The bare
    /// terminator is never a member (`t_inf(maybe_improper_list(atom,
    /// done), done)` is `none`), an empty content makes the whole list
    /// empty (`t_maybe_improper_list(none, nil)` is `none`), and the
    /// empty list is a member exactly when the termination admits it.
    #[test]
    fn parameterised_maybe_improper_lists_forward_their_terminator() {
        let ctx = TypeCtx::new();
        let atom = ctx.atom_any();
        let done = ctx.atom_lit(Atom::from_utf8(b"done").unwrap());
        let ready = ctx.atom_lit(Atom::from_utf8(b"ready").unwrap());
        // `[done | done]`: one element, terminated by `done` itself.
        let one_done = ctx.cons(done, done);

        let maybe = ctx.maybe_improper_list(atom, done);
        assert!(crate::ops::is_subtype(&ctx, one_done, maybe));
        // `[]` and `[ready]` are outside: `done` excludes nil.
        assert!(!crate::ops::is_subtype(&ctx, ctx.empty_list(), maybe));
        assert!(crate::ops::is_empty(
            &ctx,
            ctx.intersection_pair(maybe, ctx.proper_list(ready))
        ));
        // The bare terminator itself is outside (OTP 29.1.2:
        // `t_inf(maybe_improper_list(atom(), done), done)` is `none`).
        assert!(crate::ops::is_empty(
            &ctx,
            ctx.intersection_pair(maybe, done)
        ));

        // An empty content leaves nothing, not even the admitted nil
        // (OTP 29.1.2: `t_maybe_improper_list(none, nil)` is `none`).
        assert_eq!(
            ctx.maybe_improper_list(ctx.none(), ctx.empty_list()),
            ctx.none()
        );
        // An empty termination likewise.
        assert_eq!(ctx.maybe_improper_list(atom, ctx.none()), ctx.none());

        let nonempty = ctx.nonempty_maybe_improper_list(atom, done);
        assert!(crate::ops::is_subtype(&ctx, one_done, nonempty));
        assert!(!crate::ops::is_subtype(&ctx, ctx.empty_list(), nonempty));
        assert!(crate::ops::is_empty(
            &ctx,
            ctx.intersection_pair(nonempty, ctx.proper_list(ready))
        ));

        // With a nil-admitting terminator, the empty list joins the
        // maybe form through `term` itself; with `[]` as the terminator
        // the whole list is the proper list of the content (OTP 29.1.2
        // prints `maybe_improper_list(atom(), [])` as `[atom()]`).
        let maybe_nil_term = ctx.maybe_improper_list(atom, ctx.empty_list());
        assert!(crate::ops::is_subtype(
            &ctx,
            ctx.empty_list(),
            maybe_nil_term
        ));
        let proper_atoms = ctx.proper_list(atom);
        assert!(crate::ops::is_subtype(&ctx, maybe_nil_term, proper_atoms));
        assert!(crate::ops::is_subtype(&ctx, proper_atoms, maybe_nil_term));
    }

    /// A parameterised `maybe_improper_list(atom(), T)` keeps its nil
    /// admission carried by the terminator instead of baking it in at
    /// construction: substituting `T` decides the admission from the
    /// substituted terminator, so `p(done)` equals the direct lowering
    /// (no `[]`), `p([])` admits `[]`, and `p(integer())` excludes it.
    #[test]
    fn parameterised_maybe_improper_list_nil_tracks_the_substituted_terminator() {
        let ctx = TypeCtx::new();
        let atom = ctx.atom_any();
        let done = ctx.atom_lit(Atom::from_utf8(b"done").unwrap());
        let body = ctx.maybe_improper_list(atom, ctx.param(0));

        let p_done = crate::substitute_params_at_indices(&ctx, body, &[done]);
        assert_eq!(
            p_done,
            ctx.improper_list(atom, done),
            "p(done) must match the direct lowering and exclude []"
        );

        let p_nil = crate::substitute_params_at_indices(&ctx, body, &[ctx.empty_list()]);
        assert_eq!(
            p_nil,
            ctx.maybe_improper_list(atom, ctx.empty_list()),
            "p([]) must admit [] exactly as the direct lowering does"
        );

        let p_int = crate::substitute_params_at_indices(&ctx, body, &[ctx.integer()]);
        assert_eq!(
            p_int,
            ctx.improper_list(atom, ctx.integer()),
            "p(integer()) must exclude []"
        );
    }

    /// A provably empty head leaves nothing, matching OTP: `{none()}`
    /// lowers to `none` (`erl_types.erl` `t_tuple/1` collapses a tuple
    /// with an empty component), and the whole list type is `none`.
    #[test]
    fn maybe_improper_list_with_provably_empty_head_is_none() {
        let ctx = TypeCtx::new();
        let empty_head = ctx.tuple(vec![ctx.none()]);
        assert_ne!(empty_head, ctx.none(), "precondition: not canonical none");
        assert_eq!(
            ctx.maybe_improper_list(empty_head, ctx.integer()),
            ctx.none()
        );
        assert_eq!(
            ctx.maybe_improper_list(empty_head, ctx.empty_list()),
            ctx.none()
        );
    }

    fn reduce_in_place_with_trace(values: &[u32]) -> (Type, Vec<(Type, Type)>, usize, usize) {
        let mut types: Vec<Type> = values.iter().copied().map(Type).collect();
        let capacity_before = types.capacity();
        let mut trace = Vec::new();
        let mut next = 0x8000_0000;
        let result = balanced_reduce(&mut types, Type(u32::MAX), |a, b| {
            trace.push((a, b));
            let result = Type(next);
            next += 1;
            result
        });
        (result, trace, capacity_before, types.capacity())
    }

    /// The former round-allocating implementation, retained only as an
    /// exact pairing/order oracle.
    fn reduce_reference_with_trace(values: &[u32]) -> (Type, Vec<(Type, Type)>) {
        let mut types: Vec<Type> = values.iter().copied().map(Type).collect();
        let mut trace = Vec::new();
        let mut next_id = 0x8000_0000;
        if types.is_empty() {
            return (Type(u32::MAX), trace);
        }
        while types.len() > 1 {
            let mut next = Vec::with_capacity(types.len().div_ceil(2));
            let mut iter = types.into_iter();
            while let Some(a) = iter.next() {
                match iter.next() {
                    Some(b) => {
                        trace.push((a, b));
                        next.push(Type(next_id));
                        next_id += 1;
                    }
                    None => next.push(a),
                }
            }
            types = next;
        }
        (types[0], trace)
    }

    /// The recursive apply walk must stop expanding once its work passes
    /// the configured `expand_limit`: a union whose full walk interns
    /// hundreds of branches interns only about `expand_limit` nodes under
    /// the cap, and the wrapper returns the conservative `any()` fallback.
    #[test]
    fn expand_limit_stops_the_union_walk_past_the_cap() {
        use crate::ops;
        use crate::widening::WideningParams as W;

        let uncapped_ctx = TypeCtx::with_widening(W {
            expand_limit: 0,
            ..W::default()
        });
        let capped_ctx = TypeCtx::with_widening(W {
            expand_limit: 50,
            ..W::default()
        });

        // Two 300-literal positive chains, built once per ctx as faithful
        // forks of the same procedure. The chains are built with the raw
        // apply op, which charges only inside a bounded operation scope:
        // construction stays out of the probe's budget and both ctxs end
        // up with complete 300-literal chains, so the capped `sup` below
        // is the op that trips the cap.
        let build = |ctx: &TypeCtx| {
            let chain = |prefix: &str| {
                let mut t = ctx.none();
                for i in 0..300 {
                    let lit = ctx.atom_lit(format!("{prefix}{i:03}").parse::<Atom>().unwrap());
                    t = crate::bdd::apply::bdd_or(ctx, t, lit);
                }
                t
            };
            (chain("a"), chain("b"))
        };
        let (ua, ub) = build(&uncapped_ctx);
        let (ca, cb) = build(&capped_ctx);

        // The capped operands must be complete forks of the uncapped ones,
        // not chains truncated to the any() fallback mid-setup by budget
        // charging outside any operation scope.
        assert_ne!(ua, uncapped_ctx.any());
        assert_ne!(
            ca,
            capped_ctx.any(),
            "capped operand truncated during setup"
        );
        assert_ne!(
            cb,
            capped_ctx.any(),
            "capped operand truncated during setup"
        );

        let uncapped_before = uncapped_ctx.nodes.borrow().len();
        let uncapped = ops::sup(&uncapped_ctx, ua, ub);
        let uncapped_delta = uncapped_ctx.nodes.borrow().len() - uncapped_before;
        assert_ne!(uncapped, uncapped_ctx.any(), "uncapped walk completes");
        assert!(
            uncapped_delta > 100,
            "the workload must exceed the cap without the stop: {uncapped_delta}"
        );

        let capped_before = capped_ctx.nodes.borrow().len();
        let capped = ops::sup(&capped_ctx, ca, cb);
        let capped_delta = capped_ctx.nodes.borrow().len() - capped_before;
        assert_eq!(capped, capped_ctx.any(), "over-budget sup falls back");
        assert!(
            capped_delta <= 100,
            "the walk must stop near the cap instead of completing: {capped_delta}"
        );
    }

    /// Budget charging and enforcement live inside a bounded operation
    /// scope. With `expand_limit = 1`, construction outside any scope must
    /// still be precise: the fixed `boolean()` stays the two literals and
    /// substituting `P0 := ok` yields `ok` rather than the conservative
    /// `any()` fallback that unscoped charging used to leak into raw
    /// apply callers.
    #[test]
    fn expand_limit_charges_only_inside_a_bounded_operation_scope() {
        use crate::widening::WideningParams as W;

        let ctx = TypeCtx::with_widening(W {
            expand_limit: 1,
            ..W::default()
        });

        // The fixed boolean stays exactly true | false.
        let boolean = ctx.boolean();
        let t = ctx.atom_lit(Atom::from_utf8(b"true").unwrap());
        let f = ctx.atom_lit(Atom::from_utf8(b"false").unwrap());
        let TypeKind::Union(members) = ctx.kind(boolean) else {
            panic!(
                "boolean() must stay the two literals, got {:?}",
                ctx.kind(boolean)
            );
        };
        assert!(
            members.contains(&t) && members.contains(&f) && members.len() == 2,
            "boolean() must admit exactly true and false: {members:?}"
        );

        // Parameter substitution of a body outside any op keeps its
        // replacement instead of collapsing to the fallback.
        let ok = ctx.atom_lit(Atom::known("ok"));
        let body = ctx.param(0);
        let subst = std::iter::once((ParamId(0), ok)).collect();
        assert_eq!(
            crate::bdd::substitute::substitute_params(&ctx, body, &subst),
            ok
        );
    }
}
