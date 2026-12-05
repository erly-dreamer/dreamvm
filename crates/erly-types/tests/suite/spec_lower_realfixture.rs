//! Real-fixture end-to-end lowering test.
//!
//! Drives the full integration path the per-form unit tests don't:
//!
//!   committed OTP `.beam`
//!     -> `erly_beam` `ParsedBeam::parse` / `.dbgi()`
//!     -> `DebugInfo::Erlang { abstract_code }`
//!     -> `erly_syntax::erl_ast::parse_forms`
//!     -> `erly_syntax::spec::from_forms` (SpecDb)
//!     -> `erly_types::spec_lower::lower_spec_db`
//!
//! and asserts a handful of lowered signatures by subtyping against the
//! lattice. The forms come from the real Erlang compiler, so this proves
//! the lowering consumes genuine OTP absform shapes, not just the
//! hand-constructed `TypeExpr`s the unit tests build.
//!
//! Fixture provenance:
//!   dreamvm-test-support/fixtures/otp/gen_server.beam (the file
//!   `include_bytes!` loads below)
//!   The OTP stdlib `gen_server` module, compiled with `+debug_info`.
//!   Chosen because it carries a rich, stable set of `-spec` / `-type`
//!   forms (35+ specs, 14 types) whose signatures are pinned by OTP
//!   source -- the assertions below are verified against
//!   `lib/stdlib/src/gen_server.erl`, not assumed.

use erly_beam::{DebugInfo, ParsedBeam};
use erly_symbols::{Atom, FunctionRef, ModuleRef};
use erly_syntax::erl_ast::parse_forms;
use erly_types::spec_lower::{LoweredSpec, lower_spec_db};
use erly_types::{TypeCtx, is_subtype};

const GEN_SERVER_BEAM: &[u8] =
    include_bytes!("../../../dreamvm-test-support/fixtures/otp/gen_server.beam");

/// Parameterised maybe_improper_list probe compiled with the pinned OTP
/// (`tests/fixtures/improper_list_spec.erl`, `erlc +debug_info`).
const IMPROPER_LIST_BEAM: &[u8] = include_bytes!("../fixtures/improper_list_spec.beam");

/// Mutual subtyping = set equality in the lattice.
fn same(ctx: &TypeCtx, a: erly_types::Type, b: erly_types::Type) -> bool {
    is_subtype(ctx, a, b) && is_subtype(ctx, b, a)
}

/// The single clause of a one-clause `-spec`.
fn only_clause(spec: &LoweredSpec) -> &erly_types::spec_lower::LoweredClause {
    assert_eq!(
        spec.clauses.len(),
        1,
        "expected a single-clause spec, got {} clauses",
        spec.clauses.len()
    );
    &spec.clauses[0]
}

#[test]
fn gen_server_specs_lower_from_real_dbgi() {
    // --- Walk the real pipeline from BEAM bytes to lowered specs. ---
    let parsed = ParsedBeam::parse(GEN_SERVER_BEAM).expect("ParsedBeam::parse on gen_server.beam");
    let dbgi = parsed
        .dbgi()
        .expect("gen_server.beam must have a Dbgi chunk")
        .expect("Dbgi decode");
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!("expected DebugInfo::Erlang, got {other:?}"),
    };
    let module = parse_forms(abstract_code).expect("parse_forms on gen_server.beam");
    assert_eq!(module.name.as_str(), "gen_server");

    let home = ModuleRef::Erlang(module.name.clone());
    let db = erly_syntax::spec::from_forms(home.clone(), module.forms).expect("from_forms");

    let ctx = TypeCtx::new();
    let lowered = lower_spec_db(&ctx, &db);

    // The real module carries dozens of specs; lowering must produce a
    // LoweredSpec for exactly the declared -spec keys, without dropping
    // or inventing any.
    let lowered_keys: std::collections::BTreeSet<_> = lowered.specs.keys().collect();
    let declared_keys: std::collections::BTreeSet<_> = db.specs.keys().collect();
    assert_eq!(
        lowered_keys, declared_keys,
        "every declared -spec should lower to a LoweredSpec, none invented"
    );

    let spec = |name: &str, arity: u8| -> &LoweredSpec {
        lowered
            .specs
            .get(&FunctionRef::new(home.clone(), Atom::known(name), arity))
            .unwrap_or_else(|| panic!("missing lowered spec for {name}/{arity}"))
    };

    // -spec reqids_size(request_id_collection()) -> non_neg_integer().
    // The return is the builtin non_neg_integer(); assert it lowered to
    // exactly that lattice type (mutual subtype).
    let reqids_size = only_clause(spec("reqids_size", 1));
    assert_eq!(reqids_size.args.len(), 1);
    assert!(
        same(&ctx, reqids_size.ret, ctx.non_neg_integer()),
        "reqids_size/1 must return non_neg_integer()"
    );

    // -spec reply(Client :: from(), Reply :: term()) -> ok.
    // arg0 is the user type from(); arg1 is term() == any(); the return is
    // the singleton atom `ok`.
    let reply = only_clause(spec("reply", 2));
    assert_eq!(reply.args.len(), 2);
    assert!(
        same(&ctx, reply.args[1], ctx.any()),
        "reply/2 second arg term() lowers to any()"
    );
    let ok = ctx.atom_lit(Atom::known("ok"));
    assert!(
        same(&ctx, reply.ret, ok),
        "reply/2 must return the singleton atom `ok`"
    );

    // -spec abcast(Name :: atom(), Request :: term()) -> abcast.
    // Return is the singleton atom `abcast`; arg0 is atom().
    let abcast = only_clause(spec("abcast", 2));
    assert_eq!(abcast.args.len(), 2);
    assert!(
        same(&ctx, abcast.args[0], ctx.atom_any()),
        "abcast/2 first arg is atom()"
    );
    let abcast_atom = ctx.atom_lit(Atom::known("abcast"));
    assert!(
        same(&ctx, abcast.ret, abcast_atom),
        "abcast/2 must return the singleton atom `abcast`"
    );
    // Sanity: a different atom is not a member of the abcast/2 return.
    assert!(
        !is_subtype(&ctx, ctx.atom_lit(Atom::known("ok")), abcast.ret),
        "`ok` is not the abcast return"
    );
}

/// The compiled `-type p(T) :: maybe_improper_list(atom(), T).` keeps its
/// nil admission carried by the terminator: instantiating `p(done)` must
/// match the direct lowering (which excludes `[]`), not admit `[]`
/// because the unsubstituted parameter left the admission undecided.
/// The `{none()}` head control in the same fixture lowers to `none`
/// (OTP `erl_types.erl` collapses a tuple with an empty component).
#[test]
fn improper_list_spec_lowers_with_substitution_decided_nil() {
    let parsed = ParsedBeam::parse(IMPROPER_LIST_BEAM)
        .expect("ParsedBeam::parse on improper_list_spec.beam");
    let dbgi = parsed
        .dbgi()
        .expect("improper_list_spec.beam must have a Dbgi chunk")
        .expect("Dbgi decode");
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!("expected DebugInfo::Erlang, got {other:?}"),
    };
    let module = parse_forms(abstract_code).expect("parse_forms");
    let home = ModuleRef::Erlang(module.name.clone());
    let db = erly_syntax::spec::from_forms(home.clone(), module.forms).expect("from_forms");

    let ctx = TypeCtx::new();
    lower_spec_db(&ctx, &db);

    let atom_any = ctx.atom_any();
    let done = ctx.atom_lit(Atom::known("done"));
    let direct = ctx.maybe_improper_list(atom_any, done);

    let p_ref = erly_symbols::TypeRef::new(home.clone(), Atom::known("p"), 1);
    let body = ctx
        .resolve_user_type_body(&p_ref, 1)
        .expect("p/1 body registered by lower_spec_db");
    let p_done = erly_types::substitute_params_at_indices(&ctx, body, &[done]);
    assert_eq!(
        p_done, direct,
        "p(done) must equal the direct maybe_improper_list(atom(), done) lowering"
    );
    assert!(
        !is_subtype(&ctx, ctx.empty_list(), p_done),
        "p(done) must not admit []"
    );

    // Control: a terminator that admits nil keeps admitting it.
    let p_nil = erly_types::substitute_params_at_indices(&ctx, body, &[ctx.empty_list()]);
    assert!(
        is_subtype(&ctx, ctx.empty_list(), p_nil),
        "p([]) must admit []"
    );

    // The `{none()}` head is provably empty, so q() lowers to none.
    let q_ref = erly_symbols::TypeRef::new(home, Atom::known("q"), 0);
    let q_body = ctx
        .resolve_user_type_body(&q_ref, 0)
        .expect("q/0 body registered by lower_spec_db");
    assert_eq!(
        q_body,
        ctx.none(),
        "the tuple with the none() component lowers q() to none"
    );
}
