//! Ill-founded (uninhabited) type detection over a [`SpecDb`].
//!
//! A local type declaration is **ill-founded** if no finite term inhabits it.
//! The canonical motivating cases are direct self-reference (`-type t() ::
//! t().`) and mutual recursion with no base case (`-type a() :: b(). -type
//! b() :: a().`).
//!
//! # Algorithm
//!
//! Least-fixpoint inhabitation over the type-declaration graph. Start every
//! local type-ref as UNKNOWN (not yet known to be inhabited). Each iteration
//! marks a type inhabited when its body is inhabited under current knowledge.
//! Repeat until no type changes state. Any type still not inhabited at
//! fixpoint has no finite inhabitant and is reported.
//!
//! This is a **least**-fixpoint question ("does a finite inhabitant exist?"),
//! which is the opposite of the greatest-fixpoint question that `erly-types`
//! answers. `erly-types` conservatively answers "non-empty" for `t() :: t()`
//! (greatest-fixpoint / widening semantics); that is the correct answer for
//! subtyping and refinement but the wrong answer for inhabitation. This
//! analysis does NOT use `erly-types`.
//!
//! # Parametric types
//!
//! When evaluating a declaration's inhabitance we treat every type parameter
//! (`Var`) as inhabited: a parameter can always be instantiated to an
//! inhabited type. So `-type box(A) :: {A}.` is well-founded: the tuple has
//! one element, a `Var`, which is inhabited. Use-site emptiness (e.g.
//! `box(none())`) is out of scope; we validate declarations.
//!
//! # Precision boundary
//!
//! Four rules that are easy to get wrong:
//!
//! - `[T]` (proper list) is ALWAYS inhabited: `[]` inhabits it even when `T`
//!   is ill-founded. `[T, ...]` (nonempty) requires at least one `T`, so it is
//!   inhabited only when `T` is.
//! - A map is inhabited unless it has at least one *required* (`:=`) entry
//!   whose key or value type is uninhabited: a required entry needs a key
//!   from the key type and a value from the value type, and either being
//!   empty blocks the entry. Optional (`=>`) entries never block inhabitation.
//! - A record is inhabited unless one of its explicit `#r{f :: T}` field
//!   overrides narrows `f` to an uninhabited type: the override alone is a
//!   local fact, independent of the (unindexed) rest of the record
//!   declaration. `nonempty_improper_list(Content, Tail)` is likewise built
//!   from its operands: an uninhabited content or terminus empties it.
//! - A type reference naming the analysed module -- explicitly qualified
//!   (`m:t()`) or not (`t()`) -- resolves against the module's own
//!   declarations (`erl_lint` resolves a self-qualifier through the local
//!   table). Only a genuinely foreign module qualifier is assumed inhabited.

//! # Cycle-witness detail
//!
//! The return value reports the uninhabited `TypeRef`s only. The witnessing
//! cycle (the recursive loop that left a type uninhabited) is not part of the
//! surface.

use std::collections::HashMap;

use crate::erl_ast::{ListKind, MapEntryKind, TypeExpr};
use erly_symbols::{Atom, ModuleRef, TypeRef};

use crate::spec::types::SpecDb;

/// Return local type declarations that have no finite inhabitant
/// (ill-founded), sorted by [`TypeRef`].
///
/// Recursive types with no base case are the motivating case; an
/// explicitly-empty alias such as `-type t() :: none().` is also reported.
///
/// The result is sorted for determinism. Only local declarations (those
/// inside `db.types`) are considered; references to types owned by a
/// *different* module are assumed inhabited (single-module analysis cannot
/// inspect foreign bodies).
pub fn ill_founded_types(db: &SpecDb) -> Vec<TypeRef> {
    // Map from each declaration's full identity (module, name, arity) to
    // its current inhabitance belief: `false` = not yet known inhabited,
    // `true` = known inhabited. Keys keep module identity so caller-
    // assembled declarations from different modules never alias each
    // other through a shared name/arity.
    let mut inhabited: HashMap<TypeRef, bool> =
        db.types.keys().map(|tr| (tr.clone(), false)).collect();

    // Iterate until stable. Each declaration resolves its references
    // against its OWN module: unqualified names (and self-qualifiers)
    // belong to the declaring module's declaration set, so a foreign row
    // with the same name/arity never answers for it.
    loop {
        let mut changed = false;
        for (tr, decl) in &db.types {
            if inhabited[tr] {
                // Already known inhabited; nothing to do.
                continue;
            }
            let owner = tr.module();
            let owner_atom = owner.to_atom().ok();
            if expr_inhabited(&decl.body, owner, owner_atom.as_ref(), &inhabited) {
                *inhabited.get_mut(tr).unwrap() = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Collect type-refs that are NOT inhabited at fixpoint.
    let mut result: Vec<TypeRef> = db
        .types
        .keys()
        .filter(|tr| !inhabited[tr])
        .cloned()
        .collect();
    result.sort();
    result
}

/// Return `true` iff `expr` is inhabited under the current `known` map.
///
/// `known` maps each local declaration's full [`TypeRef`] to whether it is
/// currently believed inhabited. `owner` is the module of the declaration
/// whose body is being analysed: an unqualified reference, or one
/// explicitly qualified with the owner's own atom, resolves against
/// `known`; any other module qualifier is foreign and conservatively
/// inhabited.
fn expr_inhabited(
    expr: &TypeExpr,
    owner: &ModuleRef,
    owner_atom: Option<&Atom>,
    known: &HashMap<TypeRef, bool>,
) -> bool {
    match expr {
        // ------------------------------------------------------------------
        // Type variables: a parameter can always be instantiated to something
        // inhabited.
        // ------------------------------------------------------------------
        TypeExpr::Var { .. } => true,

        // ------------------------------------------------------------------
        // Atom / integer / char / big-integer literals are always inhabited.
        // ------------------------------------------------------------------
        TypeExpr::Atom { .. }
        | TypeExpr::Integer { .. }
        | TypeExpr::Char { .. }
        | TypeExpr::BigInteger { .. } => true,

        // ------------------------------------------------------------------
        // Integer range: inhabited iff the bounds define a non-empty range.
        // If the bounds are not simple integer literals we assume inhabited.
        // ------------------------------------------------------------------
        TypeExpr::Range { low, high, .. } => {
            match (low.as_ref(), high.as_ref()) {
                (TypeExpr::Integer { value: lo, .. }, TypeExpr::Integer { value: hi, .. }) => {
                    lo <= hi
                }
                // BigInteger bounds -- conservatively inhabited (ranges that
                // span the bigint domain always contain something).
                _ => true,
            }
        }

        // ------------------------------------------------------------------
        // Binary / bitstring spec: always inhabited (e.g. <<>> inhabits
        // <<_:0>> and <<>> inhabits `binary()`).
        // ------------------------------------------------------------------
        TypeExpr::Binary { .. } => true,

        // ------------------------------------------------------------------
        // Union: inhabited iff ANY variant is inhabited.
        // ------------------------------------------------------------------
        TypeExpr::Union { variants, .. } => variants
            .iter()
            .any(|v| expr_inhabited(v, owner, owner_atom, known)),

        // ------------------------------------------------------------------
        // Annotated (`Name :: Type`): inhabited iff the body is.
        // ------------------------------------------------------------------
        TypeExpr::Annotated { body, .. } => expr_inhabited(body, owner, owner_atom, known),

        // ------------------------------------------------------------------
        // Tuple: inhabited iff ALL elements are inhabited.
        // ------------------------------------------------------------------
        TypeExpr::Tuple { elements, .. } => elements
            .iter()
            .all(|e| expr_inhabited(e, owner, owner_atom, known)),

        // ------------------------------------------------------------------
        // List: depends on ListKind.
        //
        // Proper list `[T]`: ALWAYS inhabited -- `[]` is a proper list even
        // when `T` is uninhabited.
        //
        // Nonempty list `[T, ...]`: needs at least one element of type `T`,
        // so inhabited iff `T` is.
        //
        // Note: the improper-list builtins do NOT come through here --
        // `erly_syntax::erl_ast` routes them to `TypeExpr::Call` (preserving the
        // tail type), so they hit the `Call` arm.
        // `maybe_improper_list` includes the empty list (genuinely
        // inhabited); the two-arity `nonempty_improper_list` and
        // `nonempty_maybe_improper_list` are checked by their operands in
        // the `Call` arm.
        // ------------------------------------------------------------------
        TypeExpr::List {
            element, list_kind, ..
        } => match list_kind {
            ListKind::Proper => true,
            ListKind::Nonempty => expr_inhabited(element, owner, owner_atom, known),
        },

        // ------------------------------------------------------------------
        // Map: inhabited unless a REQUIRED (`:=`) entry has an uninhabited
        // key or value type. A required entry needs a key from the key type
        // and a value from the value type, so an empty operand on either
        // side blocks the entry. Optional (`=>`) entries are skippable --
        // `#{}` always inhabits a map with only optional entries.
        // ------------------------------------------------------------------
        TypeExpr::Map { entries, .. } => !entries.iter().any(|e| {
            e.kind == MapEntryKind::Exact
                && (!expr_inhabited(&e.key, owner, owner_atom, known)
                    || !expr_inhabited(&e.value, owner, owner_atom, known))
        }),

        // ------------------------------------------------------------------
        // Record: conservatively inhabited apart from its explicit field
        // overrides. The record declaration's other fields are not indexed
        // here, but an override (`#r{f :: T}`) is a local fact: an
        // uninhabited `T` leaves no possible value for `f`, hence none for
        // the record.
        // ------------------------------------------------------------------
        TypeExpr::Record {
            field_overrides, ..
        } => field_overrides
            .iter()
            .all(|f| expr_inhabited(&f.value, owner, owner_atom, known)),

        // ------------------------------------------------------------------
        // Function type: inhabited (function values exist).
        // ------------------------------------------------------------------
        TypeExpr::Fun { .. } => true,

        // ------------------------------------------------------------------
        // Type call: local vs remote vs builtin.
        // ------------------------------------------------------------------
        TypeExpr::Call {
            module, name, args, ..
        } => {
            // A reference naming the analysed module -- unqualified, or
            // explicitly qualified with the owner's own atom (erl_lint
            // resolves `m:t()` inside `m` through the local table) --
            // resolves against the declaration set. Any other qualifier is
            // a foreign body.
            let arity = u32::try_from(args.len()).ok();
            let local = arity.and_then(|arity| match module {
                None => Some(erly_symbols::TypeRef::new(
                    owner.clone(),
                    name.clone(),
                    arity,
                )),
                Some(atom) if owner_atom == Some(atom) => Some(erly_symbols::TypeRef::new(
                    owner.clone(),
                    name.clone(),
                    arity,
                )),
                Some(_) => None,
            });
            match local.and_then(|tr| known.get(&tr)) {
                Some(&inhabited) => inhabited,
                // Not declared here: a qualified reference belongs to a
                // foreign module we cannot inspect (conservatively
                // inhabited); an unqualified name must be a builtin.
                None => match module {
                    Some(_) => true,
                    None => {
                        if matches!(
                            name.as_str(),
                            "nonempty_improper_list" | "nonempty_maybe_improper_list"
                        ) && args.len() == 2
                        {
                            // Both map to a nonempty cons cell over their
                            // operands (`erl_types.erl::from_form` ->
                            // `t_cons(T1, T2)`, which is `?none` when
                            // either operand is), so an uninhabited
                            // content or terminus empties the type.
                            args.iter()
                                .all(|a| expr_inhabited(a, owner, owner_atom, known))
                        } else {
                            builtin_inhabited(name.as_str(), arity)
                        }
                    }
                },
            }
        }
    }
}

/// Return `true` for builtins that are inhabited, `false` for empty types.
///
/// OTP recognises exactly two empty-type builtins: `none` and `no_return`,
/// both at arity zero (`erl_internal:is_type/2`). Any other identity --
/// unknown names, or either name at a nonzero arity -- is conservatively
/// treated as inhabited.
fn builtin_inhabited(name: &str, arity: Option<u32>) -> bool {
    match (name, arity) {
        // OTP's empty-type builtins exist only at arity zero
        // (`erl_internal:is_type/2`); `none/1` is not that builtin.
        ("none" | "no_return", Some(0)) => false,
        // Any other identity -- unknown names, or either name at a
        // nonzero arity -- is conservatively inhabited.
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erl_ast::{Anno, MapTypeEntry, TypeRecordName};
    use erly_symbols::{Atom, ModuleRef, TypeRef};

    use crate::spec::types::{SpecDb, TypeDecl, TypeDeclKind};

    fn module() -> ModuleRef {
        ModuleRef::Erlang(Atom::known("m"))
    }

    fn tref(name: &str) -> TypeRef {
        TypeRef::new(module(), Atom::known(name), 0)
    }

    fn tref_arity(name: &str, arity: u32) -> TypeRef {
        TypeRef::new(module(), Atom::known(name), arity)
    }

    /// Make a SpecDb that contains only the given type declarations.
    fn db_with_types(decls: Vec<(TypeRef, TypeExpr)>) -> SpecDb {
        let module = module();
        let mut types = std::collections::BTreeMap::new();
        for (tr, body) in decls {
            let decl = TypeDecl {
                kind: TypeDeclKind::Type,
                type_ref: tr.clone(),
                params: Vec::new(),
                body,
                anno: Anno::default(),
            };
            types.insert(tr, decl);
        }
        SpecDb {
            module,
            specs: std::collections::BTreeMap::new(),
            types,
            callbacks: std::collections::BTreeMap::new(),
            optional_callbacks: std::collections::BTreeSet::new(),
            exported_types: std::collections::BTreeSet::new(),
        }
    }

    /// Make a local Call with no module qualifier.
    fn local_call(name: &str, arity: usize) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: Atom::known(name),
            args: vec![
                TypeExpr::Var {
                    name: Atom::known("_"),
                    anno: Anno::default()
                };
                arity
            ],
            anno: Anno::default(),
        }
    }

    fn builtin(name: &str) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: Atom::known(name),
            args: Vec::new(),
            anno: Anno::default(),
        }
    }

    fn remote_call(module_name: &str, name: &str) -> TypeExpr {
        TypeExpr::Call {
            module: Some(Atom::known(module_name)),
            name: Atom::known(name),
            args: Vec::new(),
            anno: Anno::default(),
        }
    }

    // ------------------------------------------------------------------
    // Ill-founded cases: must be flagged
    // ------------------------------------------------------------------

    #[test]
    fn direct_self_reference_is_ill_founded() {
        // -type t() :: t().
        let db = db_with_types(vec![(tref("t"), local_call("t", 0))]);
        assert_eq!(ill_founded_types(&db), vec![tref("t")]);
    }

    #[test]
    fn mutual_recursion_no_base_case_is_ill_founded() {
        // -type a() :: b().   -type b() :: a().
        let db = db_with_types(vec![
            (tref("a"), local_call("b", 0)),
            (tref("b"), local_call("a", 0)),
        ]);
        let result = ill_founded_types(&db);
        assert!(result.contains(&tref("a")), "expected a in {result:?}");
        assert!(result.contains(&tref("b")), "expected b in {result:?}");
    }

    #[test]
    fn stream_tuple_self_ref_is_ill_founded() {
        // -type stream() :: {integer(), stream()}.
        let body = TypeExpr::Tuple {
            elements: vec![builtin("integer"), local_call("stream", 0)],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("stream"), body)]);
        assert_eq!(ill_founded_types(&db), vec![tref("stream")]);
    }

    #[test]
    fn explicit_none_alias_is_ill_founded() {
        // -type e() :: none().
        let db = db_with_types(vec![(tref("e"), builtin("none"))]);
        assert_eq!(ill_founded_types(&db), vec![tref("e")]);
    }

    #[test]
    fn local_lookup_distinguishes_same_name_by_arity() {
        let zero_arity = tref("t");
        let one_arity = tref_arity("t", 1);
        let caller = tref("caller");
        let db = db_with_types(vec![
            (zero_arity.clone(), local_call("t", 0)),
            (
                one_arity,
                TypeExpr::Atom {
                    value: Atom::known("inhabited"),
                    anno: Anno::default(),
                },
            ),
            (caller, local_call("t", 1)),
        ]);

        assert_eq!(ill_founded_types(&db), vec![zero_arity]);
    }

    #[test]
    fn tuple_all_union_branches_are_self_ref_is_ill_founded() {
        // -type t() :: {a | t()}.  All union branches in the element
        // are either the atom `a` (inhabited) or self-ref ... but the
        // element itself is inhabited because the union has `a`.
        // Let's do a truly all-ill case: t() :: {t() | t()}.
        let all_ill_union = TypeExpr::Union {
            variants: vec![local_call("t", 0), local_call("t", 0)],
            anno: Anno::default(),
        };
        let body = TypeExpr::Tuple {
            elements: vec![all_ill_union],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body)]);
        assert_eq!(ill_founded_types(&db), vec![tref("t")]);
    }

    #[test]
    fn nonempty_list_of_ill_founded_element_is_ill_founded() {
        // -type t() :: t().
        // -type nonempty_lst() :: [t(), ...].
        // nonempty needs an element of type t() which is ill-founded.
        let body_t = local_call("t", 0);
        let body_lst = TypeExpr::List {
            element: Box::new(local_call("t", 0)),
            list_kind: ListKind::Nonempty,
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body_t), (tref("nonempty_lst"), body_lst)]);
        let result = ill_founded_types(&db);
        assert!(result.contains(&tref("t")), "t must be flagged");
        assert!(
            result.contains(&tref("nonempty_lst")),
            "nonempty_lst must be flagged"
        );
    }

    #[test]
    fn map_with_required_key_of_ill_founded_value_is_ill_founded() {
        // -type t() :: t().
        // -type m() :: #{integer() := t()}.
        let body_t = local_call("t", 0);
        let body_m = TypeExpr::Map {
            entries: vec![MapTypeEntry {
                kind: MapEntryKind::Exact,
                key: builtin("integer"),
                value: local_call("t", 0),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body_t), (tref("m"), body_m)]);
        let result = ill_founded_types(&db);
        assert!(result.contains(&tref("t")), "t must be flagged");
        assert!(result.contains(&tref("m")), "m must be flagged");
    }

    // ------------------------------------------------------------------
    // Well-founded cases: must NOT be flagged
    // ------------------------------------------------------------------

    #[test]
    fn tree_with_base_case_is_well_founded() {
        // -type tree() :: leaf | {tree(), tree()}.
        // `leaf` is an atom literal -> inhabited -> union is inhabited.
        let body = TypeExpr::Union {
            variants: vec![
                TypeExpr::Atom {
                    value: Atom::known("leaf"),
                    anno: Anno::default(),
                },
                TypeExpr::Tuple {
                    elements: vec![local_call("tree", 0), local_call("tree", 0)],
                    anno: Anno::default(),
                },
            ],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("tree"), body)]);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    #[test]
    fn proper_list_of_ill_founded_element_is_well_founded() {
        // -type t() :: t().           -- ill-founded
        // -type lst() :: [t()].       -- proper list: [] inhabits it, well-founded
        let body_t = local_call("t", 0);
        let body_lst = TypeExpr::List {
            element: Box::new(local_call("t", 0)),
            list_kind: ListKind::Proper,
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body_t), (tref("lst"), body_lst)]);
        let result = ill_founded_types(&db);
        // t is ill-founded, but lst is NOT
        assert!(result.contains(&tref("t")), "t must be flagged");
        assert!(
            !result.contains(&tref("lst")),
            "lst must NOT be flagged ([] inhabits [t()])"
        );
    }

    #[test]
    fn parametric_box_is_well_founded() {
        // -type box(A) :: {A}.
        // A is a Var -> inhabited; tuple of inhabited -> inhabited.
        let mut db = db_with_types(vec![]);
        let tr = tref_arity("box", 1);
        let decl = TypeDecl {
            kind: TypeDeclKind::Type,
            type_ref: tr.clone(),
            params: vec![Atom::known("A")],
            body: TypeExpr::Tuple {
                elements: vec![TypeExpr::Var {
                    name: Atom::known("A"),
                    anno: Anno::default(),
                }],
                anno: Anno::default(),
            },
            anno: Anno::default(),
        };
        db.types.insert(tr.clone(), decl);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    #[test]
    fn remote_type_reference_is_assumed_inhabited() {
        // -type t() :: other_mod:thing().
        // We cannot see the other module; conservatively inhabited.
        let body = remote_call("other_mod", "thing");
        let db = db_with_types(vec![(tref("t"), body)]);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    #[test]
    fn map_with_only_optional_entries_of_ill_founded_is_well_founded() {
        // -type t() :: t().
        // -type m() :: #{integer() => t()}.  -- optional entry, #{} inhabits
        let body_t = local_call("t", 0);
        let body_m = TypeExpr::Map {
            entries: vec![MapTypeEntry {
                kind: MapEntryKind::Assoc,
                key: builtin("integer"),
                value: local_call("t", 0),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body_t), (tref("m"), body_m)]);
        let result = ill_founded_types(&db);
        assert!(result.contains(&tref("t")), "t must be flagged");
        assert!(
            !result.contains(&tref("m")),
            "m must NOT be flagged (empty map inhabits it)"
        );
    }

    #[test]
    fn integer_builtin_is_well_founded() {
        // -type t() :: integer().
        let db = db_with_types(vec![(tref("t"), builtin("integer"))]);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    #[test]
    fn empty_db_returns_empty() {
        let db = db_with_types(vec![]);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    #[test]
    fn result_is_sorted() {
        // Three ill-founded types; result should come back in BTreeMap order.
        let db = db_with_types(vec![
            (tref("z"), local_call("z", 0)),
            (tref("a"), local_call("a", 0)),
            (tref("m"), local_call("m", 0)),
        ]);
        let result = ill_founded_types(&db);
        let mut sorted = result.clone();
        sorted.sort();
        assert_eq!(result, sorted, "result must be sorted");
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn no_return_alias_is_ill_founded() {
        // -type t() :: no_return().
        let db = db_with_types(vec![(tref("t"), builtin("no_return"))]);
        assert_eq!(ill_founded_types(&db), vec![tref("t")]);
    }

    #[test]
    fn any_builtin_is_well_founded() {
        // -type t() :: any().
        let db = db_with_types(vec![(tref("t"), builtin("any"))]);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    #[test]
    fn never_is_not_an_otp_builtin_so_type_alias_is_well_founded() {
        // `never` does not appear in erl_internal:is_type/2 (exhaustive
        // catch-all at line 516 falls through for it). An unknown name is
        // conservatively treated as inhabited; a type aliasing `never()` must
        // NOT be flagged as ill-founded.
        let db = db_with_types(vec![(tref("t"), builtin("never"))]);
        assert_eq!(
            ill_founded_types(&db),
            vec![],
            "never is not an OTP empty-type builtin; must not be flagged"
        );
    }
    // ------------------------------------------------------------------
    // Required map entries check both operands
    // ------------------------------------------------------------------

    #[test]
    fn map_with_required_entry_of_empty_key_type_is_ill_founded() {
        // -type t() :: t().
        // -type m() :: #{none() := integer()}.
        // A required entry needs a key from the key type; none() has none.
        let body_t = local_call("t", 0);
        let body_m = TypeExpr::Map {
            entries: vec![MapTypeEntry {
                kind: MapEntryKind::Exact,
                key: builtin("none"),
                value: builtin("integer"),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body_t), (tref("m"), body_m)]);
        let result = ill_founded_types(&db);
        assert!(result.contains(&tref("t")), "t must be flagged");
        assert!(
            result.contains(&tref("m")),
            "m must be flagged (no key can inhabit none())"
        );
    }

    #[test]
    fn map_with_optional_entry_of_empty_key_type_is_well_founded() {
        // #{none() => integer()} is skippable: #{} inhabits it.
        let body_m = TypeExpr::Map {
            entries: vec![MapTypeEntry {
                kind: MapEntryKind::Assoc,
                key: builtin("none"),
                value: builtin("integer"),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("m"), body_m)]);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    // ------------------------------------------------------------------
    // Record field overrides are checked locally
    // ------------------------------------------------------------------

    #[test]
    fn record_with_override_of_empty_field_type_is_ill_founded() {
        // -type t() :: t().
        // -type r() :: #rec{f :: t()}.
        // The override alone proves no #rec value can exist.
        let body_t = local_call("t", 0);
        let body_r = TypeExpr::Record {
            name: TypeRecordName::local(Atom::known("rec")),
            field_overrides: vec![MapTypeEntry {
                kind: MapEntryKind::Assoc,
                key: TypeExpr::Atom {
                    value: Atom::known("f"),
                    anno: Anno::default(),
                },
                value: local_call("t", 0),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body_t), (tref("r"), body_r)]);
        let result = ill_founded_types(&db);
        assert!(result.contains(&tref("t")), "t must be flagged");
        assert!(
            result.contains(&tref("r")),
            "r must be flagged (its override narrows f to t())"
        );
    }

    #[test]
    fn record_with_inhabited_overrides_is_well_founded() {
        let body_r = TypeExpr::Record {
            name: TypeRecordName::local(Atom::known("rec")),
            field_overrides: vec![MapTypeEntry {
                kind: MapEntryKind::Assoc,
                key: TypeExpr::Atom {
                    value: Atom::known("f"),
                    anno: Anno::default(),
                },
                value: builtin("integer"),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("r"), body_r)]);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    // ------------------------------------------------------------------
    // nonempty_improper_list checks content and terminus
    // ------------------------------------------------------------------

    #[test]
    fn nonempty_improper_list_checks_both_operands() {
        let improper = |content: TypeExpr, tail: TypeExpr| TypeExpr::Call {
            module: None,
            name: Atom::known("nonempty_improper_list"),
            args: vec![content, tail],
            anno: Anno::default(),
        };
        let body_t = local_call("t", 0);
        let bad_content = db_with_types(vec![
            (tref("t"), body_t),
            (
                tref("bad"),
                improper(local_call("t", 0), builtin("integer")),
            ),
        ]);
        let result = ill_founded_types(&bad_content);
        assert!(
            result.contains(&tref("bad")),
            "an empty content empties the improper list"
        );

        let body_u = local_call("u", 0);
        let bad_tail = db_with_types(vec![
            (tref("u"), body_u),
            (
                tref("bad"),
                improper(builtin("integer"), local_call("u", 0)),
            ),
        ]);
        let result = ill_founded_types(&bad_tail);
        assert!(
            result.contains(&tref("bad")),
            "an empty terminus empties the improper list"
        );

        let good = db_with_types(vec![(
            tref("good"),
            improper(builtin("integer"), builtin("atom")),
        )]);
        assert_eq!(ill_founded_types(&good), vec![]);
    }

    // ------------------------------------------------------------------
    // Same-module qualified references resolve locally
    // ------------------------------------------------------------------

    #[test]
    fn qualified_same_module_reference_stays_in_the_fixed_point() {
        // -type t() :: m:t().   inside module m: still a bare self-cycle.
        let body = TypeExpr::Call {
            module: Some(Atom::known("m")),
            name: Atom::known("t"),
            args: Vec::new(),
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body)]);
        assert_eq!(
            ill_founded_types(&db),
            vec![tref("t")],
            "an explicit self-qualifier must not supply a spurious base case"
        );
    }

    #[test]
    fn qualified_foreign_reference_is_still_conservatively_inhabited() {
        let body = remote_call("other_mod", "thing");
        let db = db_with_types(vec![(tref("t"), body)]);
        assert_eq!(ill_founded_types(&db), vec![]);
    }

    #[test]
    fn caller_assembled_modules_do_not_alias_by_name_and_arity() {
        // Two declarations share the name/arity but not the module: each
        // resolves against its own owner, so marking the inhabited foreign
        // row true must not absorb the uninhabited local row.
        let other = ModuleRef::Erlang(Atom::known("other"));
        let other_t = TypeRef::new(other.clone(), Atom::known("t"), 0);
        let mut types = std::collections::BTreeMap::new();
        for (tr, body) in [
            (tref("t"), builtin("none")),
            (
                other_t.clone(),
                TypeExpr::Atom {
                    value: Atom::known("inhabited"),
                    anno: Anno::default(),
                },
            ),
        ] {
            types.insert(
                tr.clone(),
                TypeDecl {
                    kind: TypeDeclKind::Type,
                    type_ref: tr,
                    params: Vec::new(),
                    body,
                    anno: Anno::default(),
                },
            );
        }
        let db = SpecDb {
            module: module(),
            specs: std::collections::BTreeMap::new(),
            types,
            callbacks: std::collections::BTreeMap::new(),
            optional_callbacks: std::collections::BTreeSet::new(),
            exported_types: std::collections::BTreeSet::new(),
        };
        let result = ill_founded_types(&db);
        assert_eq!(
            result,
            vec![tref("t")],
            "only the local uninhabited row is flagged; the foreign row keeps its own belief"
        );
    }

    // ------------------------------------------------------------------
    // Empty builtins only exist at arity zero
    // ------------------------------------------------------------------

    /// `nonempty_maybe_improper_list/2` maps to the same `t_cons`
    /// construction as `nonempty_improper_list/2` (`erl_types.erl`), so
    /// an uninhabited content or terminus empties it too. The zero-arity
    /// form has unconstrained components and stays inhabited.
    #[test]
    fn nonempty_maybe_improper_list_checks_both_operands() {
        let improper = |content: TypeExpr, tail: TypeExpr| TypeExpr::Call {
            module: None,
            name: Atom::known("nonempty_maybe_improper_list"),
            args: vec![content, tail],
            anno: Anno::default(),
        };
        let body_t = local_call("t", 0);
        let bad_content = db_with_types(vec![
            (tref("t"), body_t),
            (
                tref("bad"),
                improper(local_call("t", 0), builtin("integer")),
            ),
        ]);
        let result = ill_founded_types(&bad_content);
        assert!(
            result.contains(&tref("bad")),
            "an empty content empties nonempty_maybe_improper_list/2"
        );

        let body_u = local_call("u", 0);
        let bad_tail = db_with_types(vec![
            (tref("u"), body_u),
            (
                tref("bad"),
                improper(builtin("integer"), local_call("u", 0)),
            ),
        ]);
        let result = ill_founded_types(&bad_tail);
        assert!(
            result.contains(&tref("bad")),
            "an empty terminus empties nonempty_maybe_improper_list/2"
        );

        let good = db_with_types(vec![(
            tref("good"),
            improper(builtin("integer"), builtin("atom")),
        )]);
        assert_eq!(ill_founded_types(&good), vec![]);

        // The zero-arity builtin has unconstrained components (OTP lowers
        // it to t_cons(any(), any())), so it is inhabited.
        let zero_arity = db_with_types(vec![(
            tref("good"),
            TypeExpr::Call {
                module: None,
                name: Atom::known("nonempty_maybe_improper_list"),
                args: Vec::new(),
                anno: Anno::default(),
            },
        )]);
        assert_eq!(ill_founded_types(&zero_arity), vec![]);
    }

    /// A caller-assembled declaration owned by a different module
    /// resolves its references against ITS OWN owner, not the database's
    /// module: an unqualified `t()` and a self-qualified `other:t()` in
    /// an `other`-owned row must stay flagged even when the `m`-owned
    /// row of the same name/arity is inhabited.
    #[test]
    fn a_foreign_declaration_resolves_against_its_own_module() {
        let other = ModuleRef::Erlang(Atom::known("other"));
        let other_t = TypeRef::new(other.clone(), Atom::known("t"), 0);
        let other_u = TypeRef::new(other.clone(), Atom::known("u"), 0);

        let mut types = std::collections::BTreeMap::new();
        for (tr, body) in [
            (
                tref("t"),
                TypeExpr::Atom {
                    value: Atom::known("ok"),
                    anno: Anno::default(),
                },
            ),
            // (other, t, 0) :: t() -- unqualified self-cycle.
            (other_t.clone(), local_call("t", 0)),
            // (other, u, 0) :: other:u() -- qualified self-cycle.
            (
                other_u.clone(),
                TypeExpr::Call {
                    module: Some(Atom::known("other")),
                    name: Atom::known("u"),
                    args: Vec::new(),
                    anno: Anno::default(),
                },
            ),
        ] {
            types.insert(
                tr.clone(),
                TypeDecl {
                    kind: TypeDeclKind::Type,
                    type_ref: tr,
                    params: Vec::new(),
                    body,
                    anno: Anno::default(),
                },
            );
        }
        let db = SpecDb {
            module: module(),
            specs: std::collections::BTreeMap::new(),
            types,
            callbacks: std::collections::BTreeMap::new(),
            optional_callbacks: std::collections::BTreeSet::new(),
            exported_types: std::collections::BTreeSet::new(),
        };

        let result = ill_founded_types(&db);
        assert!(
            result.contains(&other_t),
            "the other-owned t() self-cycle must be flagged: {result:?}"
        );
        assert!(
            result.contains(&other_u),
            "the other-owned other:u() self-cycle must be flagged: {result:?}"
        );
        assert!(
            !result.contains(&tref("t")),
            "the inhabited m-owned row must stay well-founded: {result:?}"
        );
    }

    #[test]
    fn none_at_nonzero_arity_is_an_unknown_identity_not_empty() {
        // -type t() :: none(1).
        // `none` is an OTP builtin only at arity zero; at a nonzero arity
        // the identity is unknown and conservatively inhabited.
        let body = TypeExpr::Call {
            module: None,
            name: Atom::known("none"),
            args: vec![TypeExpr::Var {
                name: Atom::known("_"),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let db = db_with_types(vec![(tref("t"), body)]);
        assert_eq!(
            ill_founded_types(&db),
            vec![],
            "none/1 is not an OTP empty-type builtin; must not be flagged"
        );
    }
}
