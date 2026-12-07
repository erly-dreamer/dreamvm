//! Lookup tests for the stdlib + kernel corpus.
//!
//! Covers well-known signatures across multiple modules, verified against
//! the OTP source the corpus is generated from. Module sources checked:
//! `lib/stdlib/src/{lists,string,binary,queue,calendar,gen_server,gen_statem,supervisor,sys}.erl`,
//! `lib/kernel/src/{os,file}.erl`,
//! `erts/preloaded/src/erlang.erl`.
//!
//! A note on type variables: lowering substitutes each `when` constraint's
//! *bound* into the signature, and top-bound variables can stay
//! polymorphic `Param`s. `reverse(List1) ->
//! List2 when List1 :: [T], List2 :: [T], T :: term()` lowers to
//! `([T]) -> [T]` with the SAME element param linking arg and return --
//! real parametric polymorphism, not the lossy `([any()]) -> [any()]`.
//! `lists:map/2` likewise lowers to `(fun((A) -> B), [A]) -> [B]`. A
//! consumer instantiates these `Param`s at the call site (the lattice's
//! `substitute_params`); see `lists_reverse_is_parametrically_polymorphic`.
//! Not every declared link survives: `erlang:send/2` declares
//! `send(Dest, Msg) -> Msg when Msg :: term()` but lowers to an
//! independent `term()` argument and return, and `gen_server:call/2`
//! flattens its `term()`-bound `Reply` to `any()`.

use erly_symbols::{Atom, Mfa, ModuleRef, TypeRef};
use erly_types::{AtomKind, IntBound, IntRange, Type, TypeCtx, TypeKind, is_subtype};
use erly_types_stdlib::{build_signature, register_stdlib_types, signature};

fn mfa(module: &str, function: &str, arity: u32) -> Mfa {
    Mfa {
        module: Atom::known(module),
        function: Atom::known(function),
        arity,
    }
}

/// Build a TypeRef for a known-good corpus type.
fn tr(module: &str, name: &str, arity: u32) -> TypeRef {
    TypeRef::new(
        ModuleRef::Erlang(Atom::known(module)),
        Atom::known(name),
        arity,
    )
}

/// Build the single clause of a signature, asserting there is exactly
/// one (every function asserted here is single-clause in OTP).
fn only_clause(ctx: &TypeCtx, m: &Mfa) -> erly_types_stdlib::SigClause {
    let sig = build_signature(ctx, m).unwrap_or_else(|| panic!("{m} should resolve"));
    assert_eq!(sig.clauses.len(), 1, "{m} should be single-clause");
    sig.clauses.into_iter().next().unwrap()
}

// ---- Resolution --------------------------------------------------------

#[test]
fn known_signatures_resolve() {
    // A sample across stdlib and kernel modules.
    for m in [
        mfa("lists", "reverse", 1),
        mfa("lists", "seq", 2),
        mfa("lists", "map", 2),
        mfa("lists", "all", 2),
        mfa("lists", "concat", 1),
        // stdlib fan-out
        mfa("string", "length", 1),
        mfa("binary", "part", 2),
        mfa("queue", "new", 0),
        mfa("calendar", "day_of_the_week", 3),
        mfa("gen_server", "call", 2),
        // kernel
        mfa("os", "getenv", 1),
    ] {
        assert!(signature(&m).is_some(), "{m} should resolve to a builder");
    }
}

#[test]
fn unknown_signatures_resolve_to_none() {
    let ctx = TypeCtx::new();
    // A function name that does not exist.
    assert!(signature(&mfa("lists", "definitely_not_a_function", 1)).is_none());
    assert!(build_signature(&ctx, &mfa("lists", "definitely_not_a_function", 1)).is_none());
    // A real function at a wrong arity.
    assert!(signature(&mfa("lists", "reverse", 7)).is_none());
    assert!(build_signature(&ctx, &mfa("lists", "reverse", 7)).is_none());
    // A module not in the corpus.
    assert!(signature(&mfa("qlc", "q", 1)).is_none());
    assert!(build_signature(&ctx, &mfa("qlc", "q", 1)).is_none());
    // Correct module but arity off by one.
    assert!(signature(&mfa("string", "length", 2)).is_none());
    assert!(build_signature(&ctx, &mfa("string", "length", 2)).is_none());
    assert!(signature(&mfa("queue", "new", 1)).is_none());
    assert!(build_signature(&ctx, &mfa("queue", "new", 1)).is_none());
    // erlang: an invented BIF name is a missing key. Real exports whose
    // `.beam` carries no -spec are absent from the corpus the same way.
    assert!(signature(&mfa("erlang", "completely_invented_bif", 99)).is_none());
    assert!(build_signature(&ctx, &mfa("erlang", "completely_invented_bif", 99)).is_none());
    // Contrast: nif_error/1 and nif_error/2 do carry OTP -specs, so both
    // arities are present in the corpus.
    assert!(signature(&mfa("erlang", "nif_error", 1)).is_some());
    assert!(signature(&mfa("erlang", "nif_error", 2)).is_some());
}

#[test]
fn register_stdlib_types_is_idempotent() {
    let ctx = TypeCtx::new();
    let array_ref = tr("array", "array", 0);

    register_stdlib_types(&ctx);
    let first = ctx
        .resolve_user_type_body(&array_ref, 0)
        .expect("array:array/0 body registered");

    register_stdlib_types(&ctx);
    let second = ctx
        .resolve_user_type_body(&array_ref, 0)
        .expect("array:array/0 body still registered");

    assert_eq!(first, second);
}

#[test]
fn erlang_append_returns_what_its_bif_alias_returns() {
    // The preloaded stub declares `maybe_improper_list()`, but its BIF type
    // authority aliases it to `'++'/2`, and an empty left list returns the
    // tail unchanged: `erlang:append([], marker)` is the atom `marker`.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let append = only_clause(&ctx, &mfa("erlang", "append", 2));
    let plus_plus = only_clause(&ctx, &mfa("erlang", "++", 2));
    assert!(
        same(&ctx, append.ret, plus_plus.ret),
        "append/2 and ++/2 share one result"
    );
    assert!(
        is_subtype(&ctx, ctx.atom_any(), append.ret),
        "an atom tail comes back as itself"
    );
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

// ---- Type-variable (polymorphic) shapes -------------------------------

#[test]
fn lists_reverse_is_parametrically_polymorphic() {
    // -spec reverse(List1) -> List2
    //     when List1 :: [T], List2 :: [T], T :: term().
    // `T :: term()` is a genuine type variable, so it stays a polymorphic
    // `Param` rather than flattening to any(). reverse/1 lowers to
    // `([T]) -> [T]` with the SAME element param linking arg and return --
    // the precision the corpus exists to carry (NOT the lossy
    // `([any()]) -> [any()]`).
    use erly_types::{AtomKind, ParamId, TypeKind, substitute_params};

    let ctx = TypeCtx::new();
    let clause = only_clause(&ctx, &mfa("lists", "reverse", 1));
    assert_eq!(clause.args.len(), 1);
    let arg = clause.args[0];

    // Arg and return are the SAME type (linked through the shared T).
    assert!(
        same(&ctx, arg, clause.ret),
        "reverse/1: arg and return share T"
    );
    // It is genuinely polymorphic, not flattened: NOT proper_list(any()).
    let list_any = ctx.proper_list(ctx.any());
    assert!(
        !same(&ctx, arg, list_any),
        "reverse/1 must stay polymorphic ([T]), not collapse to [any()]"
    );

    // The element is a Param; instantiate it and the linkage propagates to
    // both sides: reverse([integer()]) :: ([integer()]) -> [integer()].
    let TypeKind::Atom(AtomKind::ProperList(elem)) = ctx.kind(arg) else {
        panic!("reverse/1 arg should be a proper list");
    };
    let TypeKind::Atom(AtomKind::Param(ParamId(pid))) = ctx.kind(elem) else {
        panic!("reverse/1 list element should be a polymorphic Param");
    };
    let subst = std::collections::HashMap::from([(ParamId(pid), ctx.integer())]);
    let arg_int = substitute_params(&ctx, arg, &subst);
    let ret_int = substitute_params(&ctx, clause.ret, &subst);
    let list_int = ctx.proper_list(ctx.integer());
    assert!(
        same(&ctx, arg_int, list_int),
        "instantiating T:=integer() -> arg [integer()]"
    );
    assert!(
        same(&ctx, ret_int, list_int),
        "instantiating T:=integer() -> return [integer()]"
    );
}

#[test]
fn lists_reverse_2_tail_is_an_input_only_param() {
    // -spec reverse(List1, Tail) -> List2
    //     when List1 :: [T], Tail :: term(), List2 :: [T], T :: term().
    // List1/List2 link through T (element param); Tail is a SEPARATE
    // top-bound var that appears only in the args, not the return. This is
    // the case a consumer must instantiate carefully: a bare `param(N)` is
    // an opaque placeholder, NOT a wildcard, so an uninstantiated check
    // `is_subtype(integer(), Tail)` is FALSE -- the consumer substitutes
    // the actual argument type first.
    use erly_types::{AtomKind, ParamId, TypeKind, substitute_params};

    let ctx = TypeCtx::new();
    let clause = only_clause(&ctx, &mfa("lists", "reverse", 2));
    assert_eq!(clause.args.len(), 2);
    let tail = clause.args[1];

    // Tail is a bare Param.
    let TypeKind::Atom(AtomKind::Param(ParamId(tail_pid))) = ctx.kind(tail) else {
        panic!("reverse/2 Tail should be a bare polymorphic Param");
    };
    // It is input-only: the return (a proper list over the element param)
    // does not contain Tail's param, so substituting Tail does not touch
    // the return.
    let sub_tail =
        std::collections::HashMap::from([(ParamId(tail_pid), ctx.atom_lit(Atom::known("z")))]);
    assert!(
        same(
            &ctx,
            substitute_params(&ctx, clause.ret, &sub_tail),
            clause.ret
        ),
        "substituting Tail must not change the return (Tail is input-only)"
    );
    // The naive-consumer gotcha: a concrete type is NOT a subtype of the
    // bare param; only after instantiation does it match.
    assert!(
        !is_subtype(&ctx, ctx.integer(), tail),
        "integer() is not a subtype of a bare param(N) -- instantiate first"
    );
    // Instantiating Tail := term() recovers the `Tail :: term()` semantic.
    let sub_any = std::collections::HashMap::from([(ParamId(tail_pid), ctx.any())]);
    assert!(
        same(&ctx, substitute_params(&ctx, tail, &sub_any), ctx.any()),
        "instantiating Tail := any() yields term()"
    );
}

// ---- Cross-module spot-checks (stdlib + kernel fan-out) ---------------

#[test]
fn string_length_returns_non_neg_integer() {
    // -spec length(String :: unicode:chardata()) -> non_neg_integer().
    // Verified against lib/stdlib/src/string.erl.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let clause = only_clause(&ctx, &mfa("string", "length", 1));
    let nni = ctx.non_neg_integer();
    assert!(
        same(&ctx, clause.ret, nni),
        "string:length/1 must return non_neg_integer()"
    );
    assert_eq!(clause.args.len(), 1, "string:length/1 is unary");
}

#[test]
fn binary_part_arity_and_return() {
    // -spec part(Subject :: binary(), PosLen :: binary:part()) -> binary().
    // -spec part(Subject :: binary(), Pos :: non_neg_integer(),
    //            Len :: integer()) -> binary().
    // Verified against lib/stdlib/src/binary.erl: these tests pin the
    // argument domains and returns the corpus carries for both arities.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let binary = ctx.binary();

    let clause = only_clause(&ctx, &mfa("binary", "part", 2));
    assert_eq!(clause.args.len(), 2, "binary:part/2 is binary");
    // Subject is binary(); PosLen is the transparent binary:part()
    // alias, whose registered body is the declared
    // {non_neg_integer(), integer()} pair. Compare against that
    // concrete tuple directly so a changed body fails.
    assert!(
        same(&ctx, clause.args[0], binary),
        "binary:part/2 Subject must be binary()"
    );
    let pos_len = ctx.tuple(vec![ctx.non_neg_integer(), ctx.integer()]);
    assert!(
        same(&ctx, clause.args[1], pos_len),
        "binary:part/2 PosLen must be binary:part() == \
         {{non_neg_integer(), integer()}}"
    );
    // Return is binary() == bitstring(8, 0).
    assert!(
        same(&ctx, clause.ret, binary),
        "binary:part/2 must return binary()"
    );

    // part/3 pins the (non_neg_integer(), integer()) position domains.
    let clause3 = only_clause(&ctx, &mfa("binary", "part", 3));
    assert_eq!(clause3.args.len(), 3, "binary:part/3 is ternary");
    assert!(
        same(&ctx, clause3.args[0], binary),
        "binary:part/3 Subject must be binary()"
    );
    assert!(
        same(&ctx, clause3.args[1], ctx.non_neg_integer()),
        "binary:part/3 Pos must be non_neg_integer()"
    );
    assert!(
        same(&ctx, clause3.args[2], ctx.integer()),
        "binary:part/3 Len must be integer()"
    );
    assert!(
        same(&ctx, clause3.ret, binary),
        "binary:part/3 must return binary()"
    );
}

#[test]
fn queue_new_returns_opaque_queue_of_none() {
    // -spec new() -> queue(none()).
    // Verified against lib/stdlib/src/queue.erl: returns the opaque queue/1
    // type instantiated with none() (the empty queue has no elements).
    // Opaques are nominal outside their defining module, so we check the
    // exact emitted shape rather than structural subtyping.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let clause = only_clause(&ctx, &mfa("queue", "new", 0));
    assert_eq!(clause.args.len(), 0, "queue:new/0 is nullary");
    // Exact shape: opaque(queue::queue/1, [none()]).
    let queue_none = ctx.opaque(tr("queue", "queue", 1), vec![ctx.none()]);
    assert!(
        same(&ctx, clause.ret, queue_none),
        "queue:new/0 must return queue:queue(none()) (opaque, element is none)"
    );
}

#[test]
fn calendar_day_of_the_week_arity_3_returns_daynum() {
    // -spec day_of_the_week(Year, Month, Day) -> daynum()
    //     when Year :: year(), Month :: month(), Day :: day().
    // daynum() = 1..7. Verified against lib/stdlib/src/calendar.erl.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let clause = only_clause(&ctx, &mfa("calendar", "day_of_the_week", 3));
    assert_eq!(
        clause.args.len(),
        3,
        "calendar:day_of_the_week/3 takes year, month, day"
    );
    // Return is user_type daynum(), which after registration resolves to 1..7.
    let one_to_seven = ctx.int_range(IntRange {
        low: IntBound::Value(1),
        high: IntBound::Value(7),
    });
    let daynum = ctx.user_type(tr("calendar", "daynum", 0), vec![]);
    assert!(
        same(&ctx, clause.ret, daynum),
        "calendar:day_of_the_week/3 must return calendar:daynum()"
    );
    // The registered daynum body is exactly 1..7: mutual subtyping (full
    // inclusion both ways), not just the upper bound.
    assert!(
        same(&ctx, clause.ret, one_to_seven),
        "daynum() must expand to exactly IntRange(1..7)"
    );
}

#[test]
fn os_getenv_1_returns_string_or_false() {
    // -spec getenv(VarName) -> Value | false
    //     when VarName :: env_var_name(), Value :: env_var_value().
    // Verified against lib/kernel/src/os.erl. Return is a union including
    // the atom `false`.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let clause = only_clause(&ctx, &mfa("os", "getenv", 1));
    assert_eq!(clause.args.len(), 1, "os:getenv/1 is unary");
    // The return includes false -- it must be a subtype of any() and
    // the atom false must be a subtype of the return.
    let false_atom = ctx.atom_lit(Atom::known("false"));
    assert!(
        is_subtype(&ctx, false_atom, clause.ret),
        "os:getenv/1 return must include the atom false"
    );
    // The value half is os:env_var_value/0, a proper list of code points
    // (0..16#10FFFF) after registration: that resolved list must be a
    // subtype of the return, so the string branch is really present.
    let codepoints = ctx.proper_list(ctx.int_range(IntRange {
        low: IntBound::Value(0),
        high: IntBound::Value(0x10_FFFF),
    }));
    assert!(
        is_subtype(&ctx, codepoints, clause.ret),
        "os:getenv/1 return must include the env_var_value() string branch"
    );
    // And it must NOT have widened to any(): the value half is a string,
    // so a pid is not a possible return. (is_subtype(any(), ret) holds
    // only when ret == any(), so this fails if the spec collapsed.)
    assert!(
        !is_subtype(&ctx, ctx.any(), clause.ret),
        "os:getenv/1 return must be a strict subtype of any(), not widened"
    );
}

#[test]
fn gen_server_call_2_has_correct_arity() {
    // -spec call(ServerRef :: server_ref(), Request :: term()) -> Reply.
    // Verified against lib/stdlib/src/gen_server.erl. Two args, returns any().
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let clause = only_clause(&ctx, &mfa("gen_server", "call", 2));
    assert_eq!(
        clause.args.len(),
        2,
        "gen_server:call/2 takes server_ref + request"
    );
    // Return is any() (Reply is unconstrained in the spec).
    let any = ctx.any();
    assert!(
        same(&ctx, clause.ret, any),
        "gen_server:call/2 must return any() (Reply is unconstrained)"
    );
}

#[test]
fn sys_statistics_and_supervisor_child_spec_shapes() {
    // sys:statistics/2 takes (name(), Act :: false | get | true) and
    // returns ok | {ok, Statistics}; sys:debug_options/1 returns the
    // opaque [dbg_opt()]; supervisor:child_spec/0 is a map whose
    // required fields are `id` and `start`. Verified against
    // lib/stdlib/src/{sys,supervisor}.erl.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);

    let ok = ctx.atom_lit(Atom::known("ok"));

    let clause = only_clause(&ctx, &mfa("sys", "statistics", 2));
    assert_eq!(clause.args.len(), 2, "sys:statistics/2 takes name + act");
    // All three Act flags are accepted and unrelated atoms are not.
    for flag in ["false", "get", "true"] {
        assert!(
            is_subtype(&ctx, ctx.atom_lit(Atom::known(flag)), clause.args[1]),
            "sys:statistics/2 Act argument accepts {flag}"
        );
    }
    assert!(
        !is_subtype(&ctx, ctx.atom_lit(Atom::known("nope")), clause.args[1]),
        "sys:statistics/2 Act argument rejects unrelated atoms"
    );
    // The return includes bare ok and admits a concrete statistics-list
    // result such as {ok, [{reductions, N}]}.
    let reductions = ctx.tuple(vec![
        ctx.atom_lit(Atom::known("reductions")),
        ctx.non_neg_integer(),
    ]);
    let concrete_result = ctx.tuple(vec![ok, ctx.proper_list(reductions)]);
    assert!(
        is_subtype(&ctx, ok, clause.ret),
        "sys:statistics/2 return includes ok"
    );
    assert!(
        is_subtype(&ctx, concrete_result, clause.ret),
        "sys:statistics/2 return admits a {{ok, [{{reductions, N}}]}} result"
    );
    // A {ok, <unrelated atom>} shape is not a possible result, so the
    // return is not top and the Statistics slot keeps its domain.
    let wrong_result = ctx.tuple(vec![ok, ctx.atom_lit(Atom::known("nope"))]);
    assert!(
        !is_subtype(&ctx, wrong_result, clause.ret),
        "sys:statistics/2 return rejects an unrelated Statistics payload"
    );
    assert!(
        !is_subtype(&ctx, clause.ret, ctx.none()),
        "sys:statistics/2 return is inhabited"
    );

    // sys:debug_options/1 returns the opaque [dbg_opt()].
    let clause = only_clause(&ctx, &mfa("sys", "debug_options", 1));
    let dbg_opts = ctx.proper_list(ctx.opaque(tr("sys", "dbg_opt", 0), vec![]));
    assert!(
        same(&ctx, clause.ret, dbg_opts),
        "sys:debug_options/1 must return the opaque [sys:dbg_opt()]"
    );

    // supervisor:check_childspecs/1 takes a list of child_spec().
    let clause = only_clause(&ctx, &mfa("supervisor", "check_childspecs", 1));
    let child_specs = ctx.proper_list(ctx.user_type(tr("supervisor", "child_spec", 0), vec![]));
    assert!(
        same(&ctx, clause.args[0], child_specs),
        "supervisor:check_childspecs/1 takes [child_spec()]"
    );

    // The registered child_spec body is a union of the map form
    // (required `id` and `start`, optional the rest) and the legacy
    // six-tuple {Id, StartFunc, Restart, Shutdown, Type, Modules} that
    // supervisor.erl keeps for backward compatibility. The lattice
    // proves map containment only between identical shapes, so pin the
    // required fields by inspecting the registered body.
    let child_spec_body = ctx
        .resolve_user_type_body(&tr("supervisor", "child_spec", 0), 0)
        .expect("supervisor:child_spec/0 body registered");
    let TypeKind::Union(members) = ctx.kind(child_spec_body) else {
        panic!("child_spec/0 body should be a union");
    };
    let map_fields = members.iter().find_map(|m| match ctx.kind(*m) {
        TypeKind::Atom(AtomKind::Map(shape)) => Some(shape),
        _ => None,
    });
    let shape = map_fields.expect("child_spec/0 union carries a map member");
    let required_keys: Vec<_> = shape
        .required
        .iter()
        .map(|(k, _)| match ctx.kind(*k) {
            TypeKind::Atom(AtomKind::AtomLit(a)) => a.as_str().to_owned(),
            _ => panic!("child_spec/0 map keys are atom literals"),
        })
        .collect();
    assert_eq!(
        required_keys,
        vec!["id".to_owned(), "start".to_owned()],
        "child_spec/0 map requires exactly id and start"
    );
    assert!(
        members.iter().any(
            |m| matches!(ctx.kind(*m), TypeKind::Atom(AtomKind::Tuple(fields)) if fields.len() == 6)
        ),
        "child_spec/0 union carries the legacy six-tuple member"
    );
}

// ---- Cross-module transparent-type registration -----------------------
//
// The shared-ctx design registers all corpus bodies via register_stdlib_types.
// file::date_time is defined as user_type(calendar::datetime, []) -- a
// transparent alias that crosses from the `file` module into `calendar`.
// This exercises the cross-module-within-corpus case the shared-ctx design
// was built for.
//
// The observable correctness guarantee: after registration, any signature
// builder that emits a `user_type(file::date_time)` node references a body
// that itself chains to `calendar::datetime`. We verify this by:
//   1. Checking that `file:change_time/2` resolves and its second argument
//      is exactly `user_type(file::date_time, [])` -- cross-module reference
//      emitted correctly in the builder.
//   2. Checking that `calendar::datetime` (the target of the alias) is a
//      subtype of `tuple_any()` -- body registration makes the alias
//      structurally visible one level up.
//   3. Checking that after registration `user_type(file::date_time)` is
//      a subtype of `any()` (trivially) and that the registered body is
//      the calendar reference: `file::date_time <: calendar::datetime`
//      holds via one body-expansion step.

#[test]
fn cross_module_transparent_reference_registered() {
    // file:change_time/2 takes (name_all(), date_time()) where date_time()
    // is a transparent alias defined as calendar:datetime() in types.rs.
    // Verify the builder emits the cross-module user_type reference correctly.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);

    let sig = build_signature(&ctx, &mfa("file", "change_time", 2))
        .expect("file:change_time/2 must resolve");
    assert_eq!(sig.clauses.len(), 1);
    let clause = sig.clauses.into_iter().next().unwrap();
    assert_eq!(clause.args.len(), 2, "file:change_time/2 takes two args");

    // The second arg is file:date_time/0 -- a transparent alias to
    // calendar:datetime/0.  After registration, both have bodies, so the
    // user_type node should be subtype-equal to itself (trivially) and the
    // exact shape should match.
    let expected_date_time = ctx.user_type(tr("file", "date_time", 0), vec![]);
    assert!(
        same(&ctx, clause.args[1], expected_date_time),
        "file:change_time/2 second arg must be user_type(file::date_time, [])"
    );

    // calendar:datetime/0 is a tuple type. After registration, it must be
    // a subtype of tuple_any() -- verifying its body was registered.
    let calendar_datetime = ctx.user_type(tr("calendar", "datetime", 0), vec![]);
    let tuple_any = ctx.tuple_any();
    assert!(
        is_subtype(&ctx, calendar_datetime, tuple_any),
        "calendar:datetime/0 must be a subtype of tuple_any() after registration"
    );

    // file:date_time/0 body = user_type(calendar:datetime/0). After one level
    // of expansion file:date_time <: calendar:datetime (the body IS exactly
    // calendar:datetime). We verify by checking that user_type(file::date_time)
    // is a subtype of user_type(calendar::datetime) -- one body-expansion step
    // produces the LHS body = user_type(calendar::datetime) = RHS.
    let file_date_time = ctx.user_type(tr("file", "date_time", 0), vec![]);
    assert!(
        is_subtype(&ctx, file_date_time, calendar_datetime),
        "file:date_time/0 must be a subtype of calendar:datetime/0 \
         (body of file:date_time is user_type(calendar:datetime), \
         one expansion step produces the same type)"
    );
}

// ---- erlang BIF corpus (OTP 29 erts/preloaded/src/erlang.erl) ----------

#[test]
fn erlang_element_2_args_are_builtins_not_nominal() {
    // -spec element(N, Tuple) -> term() when N :: pos_integer(), Tuple :: tuple().
    // Verified against erts/preloaded/src/erlang.erl (OTP 29).
    // The fix for predefined-builtin markers must cause N and Tuple to lower
    // to the lattice builtins, NOT to nominal user_type(erlang:pos_integer/0)
    // / user_type(erlang:tuple/0) tokens.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let clause = only_clause(&ctx, &mfa("erlang", "element", 2));
    assert_eq!(clause.args.len(), 2, "element/2 takes two args");

    // Arg 1: pos_integer() -- must be a structural subtype of pos_integer(),
    // not a nominal user_type that never resolves.
    let pos_int = ctx.pos_integer();
    assert!(
        is_subtype(&ctx, clause.args[0], pos_int),
        "element/2 first arg must be a subtype of pos_integer()"
    );
    assert!(
        is_subtype(&ctx, pos_int, clause.args[0]),
        "pos_integer() must be a subtype of element/2 first arg"
    );

    // Arg 2: tuple() -- ctx.tuple_any(). A concrete tuple must be a subtype.
    let tuple_any = ctx.tuple_any();
    assert!(
        is_subtype(&ctx, clause.args[1], tuple_any),
        "element/2 second arg must be tuple_any()"
    );
    assert!(
        is_subtype(&ctx, tuple_any, clause.args[1]),
        "tuple_any() must be a subtype of element/2 second arg"
    );
    // A concrete fixed tuple is a member of tuple_any().
    let concrete_tuple = ctx.tuple(vec![ctx.atom_any(), ctx.integer()]);
    assert!(
        is_subtype(&ctx, concrete_tuple, clause.args[1]),
        "a concrete tuple must be a subtype of element/2 second arg"
    );
    // Arg 2 is NOT bottom.
    assert!(
        !is_subtype(&ctx, clause.args[1], ctx.none()),
        "element/2 second arg is not bottom"
    );
}

#[test]
fn erlang_atom_to_list_1_returns_string() {
    // -spec atom_to_list(Atom) -> string() when Atom :: atom().
    // Verified against erts/preloaded/src/erlang.erl (OTP 29).
    // atom() arg must be the lattice atom_any(), not user_type(erlang:atom/0).
    // The declared string() return carries the codepoint domain: after
    // registration it is a proper list over char() = 0..16#10FFFF.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let clause = only_clause(&ctx, &mfa("erlang", "atom_to_list", 1));
    assert_eq!(clause.args.len(), 1, "atom_to_list/1 is unary");

    // Arg: atom_any() -- must be structural, not nominal.
    let atom_any = ctx.atom_any();
    assert!(
        is_subtype(&ctx, clause.args[0], atom_any),
        "atom_to_list/1 arg must be a subtype of atom_any()"
    );
    assert!(
        is_subtype(&ctx, atom_any, clause.args[0]),
        "atom_any() must be a subtype of atom_to_list/1 arg"
    );

    // Return: after registration the declared string() return must
    // expand to exactly the proper codepoint list (char() = 0..16#10FFFF).
    let codepoints = ctx.proper_list(ctx.int_range(IntRange {
        low: IntBound::Value(0),
        high: IntBound::Value(0x10_FFFF),
    }));
    assert!(
        same(&ctx, clause.ret, codepoints),
        "atom_to_list/1 return must be exactly proper_list(0..16#10FFFF) (string())"
    );
    // The return is not bottom.
    assert!(
        !is_subtype(&ctx, clause.ret, ctx.none()),
        "atom_to_list/1 return is not bottom"
    );
}

#[test]
fn erlang_abs_1_has_correct_arity() {
    // -spec abs(Float) -> float() when Float :: float();
    //           (Int)   -> non_neg_integer() when Int :: integer().
    // Verified against erts/preloaded/src/erlang.erl (OTP 29).
    // Multi-clause spec; each clause takes one argument.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    let sig = build_signature(&ctx, &mfa("erlang", "abs", 1)).expect("erlang:abs/1 must resolve");
    assert_eq!(
        sig.clauses.len(),
        2,
        "erlang:abs/1 is two-clause (float, integer)"
    );
    for (i, clause) in sig.clauses.iter().enumerate() {
        assert_eq!(clause.args.len(), 1, "abs/1 clause {i} must be unary");
    }

    // Each clause's argument matches its result domain: the float clause
    // takes float(), the integer clause takes integer().
    assert!(
        same(&ctx, sig.clauses[0].args[0], ctx.float()),
        "abs/1 float clause must take float()"
    );
    assert!(
        same(&ctx, sig.clauses[1].args[0], ctx.integer()),
        "abs/1 integer clause must take integer()"
    );

    assert!(
        same(&ctx, sig.clauses[0].ret, ctx.float()),
        "abs/1 float clause must return float()"
    );
    assert!(
        same(&ctx, sig.clauses[1].ret, ctx.non_neg_integer()),
        "abs/1 integer clause must return non_neg_integer()"
    );
}

// ---- Helpers -----------------------------------------------------------

// Mutual subtyping is lattice set-equality.
fn same(ctx: &TypeCtx, a: Type, b: Type) -> bool {
    is_subtype(ctx, a, b) && is_subtype(ctx, b, a)
}
