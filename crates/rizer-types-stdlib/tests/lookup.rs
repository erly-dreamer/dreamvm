//! Lookup tests for the pilot stdlib corpus.
//!
//! These assert that a sample of well-known `lists` / `maps` signatures
//! resolve and build into the expected lattice shapes. The expected
//! shapes are verified against the OTP `stdlib` source the corpus is
//! generated from (`lib/stdlib/src/{lists,maps}.erl`), not assumed.
//!
//! A note on type variables: a `-spec` whose argument / return type is a
//! `when`-constrained variable (`reverse(List1) -> List2 when List1 ::
//! [T], List2 :: [T]`) lowers with the constraint *bound* substituted in,
//! so `reverse/1` carries `[T]` (a proper list) for both arg and return,
//! linked through the shared element variable `T` (which stays a
//! polymorphic `Param`). A bare element variable with no concrete
//! constraint stays a `Param`; the lattice exposes `substitute_params`
//! for a consumer that wants to monomorphise it further.

use rizer_symbols::{Atom, Mfa};
use rizer_types::{IntBound, IntRange, Type, TypeCtx, is_subtype};
use rizer_types_stdlib::{build_signature, signature};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom")
}

fn mfa(module: &str, function: &str, arity: u32) -> Mfa {
    Mfa {
        module: atom(module),
        function: atom(function),
        arity,
    }
}

/// Build the single clause of a signature, asserting there is exactly
/// one (every function asserted here is single-clause in OTP).
fn only_clause(ctx: &TypeCtx, m: &Mfa) -> rizer_types_stdlib::SigClause {
    let sig = build_signature(ctx, m).unwrap_or_else(|| panic!("{m} should resolve"));
    assert_eq!(sig.clauses.len(), 1, "{m} should be single-clause");
    sig.clauses.into_iter().next().unwrap()
}

// ---- Resolution --------------------------------------------------------

#[test]
fn known_signatures_resolve() {
    for m in [
        mfa("lists", "reverse", 1),
        mfa("lists", "seq", 2),
        mfa("lists", "map", 2),
        mfa("lists", "all", 2),
        mfa("lists", "concat", 1),
        mfa("maps", "get", 2),
        mfa("maps", "get", 3),
        mfa("maps", "find", 2),
        mfa("maps", "foreach", 2),
    ] {
        assert!(signature(&m).is_some(), "{m} should resolve to a builder");
    }
}

#[test]
fn unknown_or_unspecced_signatures_resolve_to_none() {
    // A module outside the pilot's coverage.
    assert!(signature(&mfa("erlang", "abs", 1)).is_none());
    // A function name that does not exist in lists.
    assert!(signature(&mfa("lists", "definitely_not_a_function", 1)).is_none());
    // A real function at a wrong arity.
    assert!(signature(&mfa("lists", "reverse", 7)).is_none());
}

// ---- Concrete return shapes (monomorphic specs) -----------------------

#[test]
fn lists_all_returns_boolean() {
    // -spec all(Pred, List) -> boolean().
    let ctx = TypeCtx::new();
    let clause = only_clause(&ctx, &mfa("lists", "all", 2));
    let boolean = ctx.boolean();
    assert!(
        same(&ctx, clause.ret, boolean),
        "lists:all/2 must return boolean()"
    );
}

#[test]
fn lists_flatlength_returns_non_neg_integer() {
    // -spec flatlength(DeepList) -> non_neg_integer().
    let ctx = TypeCtx::new();
    let clause = only_clause(&ctx, &mfa("lists", "flatlength", 1));
    let nni = ctx.non_neg_integer();
    assert!(
        same(&ctx, clause.ret, nni),
        "lists:flatlength/1 must return non_neg_integer()"
    );
}

#[test]
fn lists_concat_returns_string() {
    // -spec concat(Things) -> string(). string() is a proper list of
    // unicode code points (0..0x10FFFF).
    let ctx = TypeCtx::new();
    let clause = only_clause(&ctx, &mfa("lists", "concat", 1));
    let string = ctx.proper_list(ctx.int_range(IntRange {
        low: IntBound::Value(0),
        high: IntBound::Value(0x10_FFFF),
    }));
    assert!(
        same(&ctx, clause.ret, string),
        "lists:concat/1 must return string() (a list of code points)"
    );
    // And it is a subtype of list() (proper_list(any())).
    let list_any = ctx.proper_list(ctx.any());
    assert!(is_subtype(&ctx, clause.ret, list_any));
}

#[test]
fn maps_foreach_returns_ok() {
    // -spec foreach(Fun, MapOrIter) -> ok.
    let ctx = TypeCtx::new();
    let clause = only_clause(&ctx, &mfa("maps", "foreach", 2));
    let ok = ctx.atom_lit(atom("ok"));
    assert!(same(&ctx, clause.ret, ok), "maps:foreach/2 must return ok");
}

#[test]
fn maps_find_returns_ok_tuple_or_error() {
    // -spec find(Key, Map) -> {ok, Value} | error.
    let ctx = TypeCtx::new();
    let clause = only_clause(&ctx, &mfa("maps", "find", 2));
    // `error` (a bare atom) inhabits the return.
    let error = ctx.atom_lit(atom("error"));
    assert!(
        is_subtype(&ctx, error, clause.ret),
        "error must inhabit maps:find/2's return"
    );
    // A concrete `{ok, V}` tuple inhabits it too.
    let ok_tuple = ctx.tuple(vec![ctx.atom_lit(atom("ok")), ctx.integer()]);
    assert!(
        is_subtype(&ctx, ok_tuple, clause.ret),
        "{{ok, V}} must inhabit maps:find/2's return"
    );
    // A bare unrelated atom does not.
    let nope = ctx.atom_lit(atom("nope"));
    assert!(!is_subtype(&ctx, nope, clause.ret));
}

#[test]
fn maps_get_2_and_3_have_expected_arity() {
    let ctx = TypeCtx::new();
    let two = only_clause(&ctx, &mfa("maps", "get", 2));
    assert_eq!(two.args.len(), 2, "maps:get/2 takes two args");
    let three = only_clause(&ctx, &mfa("maps", "get", 3));
    assert_eq!(three.args.len(), 3, "maps:get/3 takes three args");
}

// ---- Type-variable (polymorphic) shapes -------------------------------

#[test]
fn lists_reverse_carries_substituted_list_bound() {
    // -spec reverse(List1) -> List2
    //     when List1 :: [T], List2 :: [T], T :: term().
    // The constraint bounds are substituted in: arg and return both lower
    // to a proper list directly (no manual substitute_params step). The
    // element variable T is itself constrained to term() (== any()), so
    // each is exactly proper_list(any()) -- list(). The shared T links arg
    // and return: they are the SAME type.
    let ctx = TypeCtx::new();
    let clause = only_clause(&ctx, &mfa("lists", "reverse", 1));
    assert_eq!(clause.args.len(), 1);

    let arg = clause.args[0];
    let list_any = ctx.proper_list(ctx.any());
    assert!(
        same(&ctx, arg, list_any),
        "reverse/1 arg is list() (the substituted [T], T :: term() bound)"
    );
    assert!(
        same(&ctx, clause.ret, list_any),
        "reverse/1 return is list() (the substituted [T] bound)"
    );
    // The shared element variable T links arg and return.
    assert!(
        same(&ctx, arg, clause.ret),
        "arg and return share the element variable T -- same type"
    );
}

// ---- Helpers -----------------------------------------------------------

// Mutual subtyping is lattice set-equality.
fn same(ctx: &TypeCtx, a: Type, b: Type) -> bool {
    is_subtype(ctx, a, b) && is_subtype(ctx, b, a)
}
