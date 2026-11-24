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
//! Two rules that are easy to get wrong:
//!
//! - `[T]` (proper list) is ALWAYS inhabited: `[]` inhabits it even when `T`
//!   is ill-founded. `[T, ...]` (nonempty) requires at least one `T`, so it is
//!   inhabited only when `T` is.
//! - A map is inhabited unless it has at least one *required* (`:=`) entry
//!   whose value type is uninhabited: a required key with an empty value type
//!   cannot be filled. Optional (`=>`) entries never block inhabitation.
//!
//! # Cycle-witness detail
//!
//! The return value reports the uninhabited `TypeRef`s only. The witnessing
//! cycle (the recursive loop that left a type uninhabited) is not part of the
//! surface.

use std::collections::HashMap;

use crate::erl_ast::{ListKind, MapEntryKind, TypeExpr};
use erly_symbols::TypeRef;

use crate::spec::types::SpecDb;

/// Return local type declarations that have no finite inhabitant
/// (ill-founded), sorted by [`TypeRef`].
///
/// Recursive types with no base case are the motivating case; an
/// explicitly-empty alias such as `-type t() :: none().` is also reported.
///
/// The result is sorted for determinism. Only local declarations (those
/// inside `db.types`) are considered; remote type references are assumed
/// inhabited (single-module analysis cannot inspect foreign bodies).
pub fn ill_founded_types(db: &SpecDb) -> Vec<TypeRef> {
    // Map from TypeRef to current inhabitance belief: `false` = unknown /
    // not yet known inhabited, `true` = known inhabited.  We start all
    // local types at `false` and iterate to a least fixpoint.
    let mut inhabited: HashMap<(&str, u8), bool> = db
        .types
        .keys()
        .map(|tr| ((tr.name().as_str(), tr.arity()), false))
        .collect();

    // Iterate until stable.
    loop {
        let mut changed = false;
        for (tr, decl) in &db.types {
            let key = (tr.name().as_str(), tr.arity());
            if inhabited[&key] {
                // Already known inhabited; nothing to do.
                continue;
            }
            if expr_inhabited(&decl.body, &inhabited) {
                *inhabited.get_mut(&key).unwrap() = true;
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
        .filter(|tr| !inhabited[&(tr.name().as_str(), tr.arity())])
        .cloned()
        .collect();
    result.sort();
    result
}

/// Return `true` iff `expr` is inhabited under the current `known` map.
///
/// `known` maps each local `(name, arity)` to whether it is currently believed
/// inhabited. Types not in `known` are remote (or built-in aliases not
/// declared locally) and are conservatively treated as inhabited.
fn expr_inhabited(expr: &TypeExpr, known: &HashMap<(&str, u8), bool>) -> bool {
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
        TypeExpr::Union { variants, .. } => variants.iter().any(|v| expr_inhabited(v, known)),

        // ------------------------------------------------------------------
        // Annotated (`Name :: Type`): inhabited iff the body is.
        // ------------------------------------------------------------------
        TypeExpr::Annotated { body, .. } => expr_inhabited(body, known),

        // ------------------------------------------------------------------
        // Tuple: inhabited iff ALL elements are inhabited.
        // ------------------------------------------------------------------
        TypeExpr::Tuple { elements, .. } => elements.iter().all(|e| expr_inhabited(e, known)),

        // ------------------------------------------------------------------
        // List: depends on ListKind.
        //
        // Proper list `[T]`: ALWAYS inhabited -- `[]` is a proper list even
        // when `T` is uninhabited.
        //
        // Nonempty list `[T, ...]`: needs at least one element of type `T`,
        // so inhabited iff `T` is.
        //
        // Note: `maybe_improper_list` / `nonempty_improper_list` do NOT come
        // through here -- `erly-erl-ast` routes them to `TypeExpr::Call`
        // (preserving the tail type), so they hit the `Call` arm and resolve
        // via `builtin_inhabited` -> inhabited. That is sound:
        // `maybe_improper_list` includes the empty list (genuinely inhabited),
        // and `nonempty_improper_list(none(), _)` is the only imprecise case --
        // reported inhabited when it is not, a safe false-negative.
        // ------------------------------------------------------------------
        TypeExpr::List {
            element, list_kind, ..
        } => match list_kind {
            ListKind::Proper => true,
            ListKind::Nonempty => expr_inhabited(element, known),
        },

        // ------------------------------------------------------------------
        // Map: inhabited unless a REQUIRED (`:=`) entry has an uninhabited
        // value type (you cannot construct a value for that key).  Optional
        // (`=>`) entries are skippable -- `#{}` always inhabits a map with
        // only optional entries.
        // ------------------------------------------------------------------
        TypeExpr::Map { entries, .. } => !entries
            .iter()
            .any(|e| e.kind == MapEntryKind::Exact && !expr_inhabited(&e.value, known)),

        // ------------------------------------------------------------------
        // Record: conservative -- record tuples always exist (the record
        // type does not impose a recursive self-reference by construction).
        // ------------------------------------------------------------------
        TypeExpr::Record { .. } => true,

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
            match module {
                Some(_) => {
                    // Remote type: single-module analysis cannot inspect the
                    // body.  Conservative: assume inhabited.
                    true
                }
                None => {
                    // Could be a builtin or a locally-declared type.
                    let name_str = name.as_str();

                    // Every key shares the SpecDb's single module, so name and
                    // arity uniquely identify a local declaration.
                    let local_match = u8::try_from(args.len())
                        .ok()
                        .and_then(|arity| known.get(&(name_str, arity)));

                    if let Some(&inh) = local_match {
                        // This call refers to a locally-declared type.
                        inh
                    } else {
                        // Not a local type: must be a builtin (or an
                        // out-of-scope remote that slipped through).
                        builtin_inhabited(name_str)
                    }
                }
            }
        }
    }
}

/// Return `true` for builtins that are inhabited, `false` for empty types.
///
/// OTP recognises exactly two empty-type builtins: `none` and `no_return`
/// (both appear in `erl_internal:is_type/2`). Unknown names (future OTP
/// builtins, third-party type aliases not declared locally) are
/// conservatively treated as inhabited.
fn builtin_inhabited(name: &str) -> bool {
    !matches!(name, "none" | "no_return")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erl_ast::{Anno, MapTypeEntry};
    use erly_symbols::{Atom, ModuleRef};

    use crate::spec::types::{SpecDb, TypeDecl, TypeDeclKind};

    fn module() -> ModuleRef {
        ModuleRef::Erlang(Atom::known("m"))
    }

    fn tref(name: &str) -> TypeRef {
        TypeRef::new(module(), Atom::known(name), 0)
    }

    fn tref_arity(name: &str, arity: u8) -> TypeRef {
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
}
