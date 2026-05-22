//! Real-fixture end-to-end lowering test.
//!
//! Drives the full integration path the per-form unit tests don't:
//!
//!   committed OTP `.beam`
//!     -> rizer-beam-format `ParsedBeam::parse` / `.dbgi()`
//!     -> `DebugInfo::Erlang { abstract_code }`
//!     -> rizer-erl-ast `parse_forms`
//!     -> rizer-spec `from_forms` (SpecDb)
//!     -> rizer-spec-lower `lower_spec_db`
//!
//! and asserts a handful of lowered signatures by subtyping against the
//! lattice. The forms come from the real Erlang compiler, so this proves
//! the lowering consumes genuine OTP absform shapes, not just the
//! hand-constructed `TypeExpr`s the unit tests build.
//!
//! Fixture provenance:
//!   crates/rizer-behaviours/tests/fixtures/gen_server.beam
//!   The OTP stdlib `gen_server` module, compiled with `+debug_info`.
//!   Chosen because it carries a rich, stable set of `-spec` / `-type`
//!   forms (35+ specs, 14 types) whose signatures are pinned by OTP
//!   source -- the assertions below are verified against
//!   `lib/stdlib/src/gen_server.erl`, not assumed.

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_erl_ast::parse_forms;
use rizer_spec_lower::{LoweredSpec, lower_spec_db};
use rizer_symbols::{Atom, FunctionRef, ModuleRef};
use rizer_types::{TypeCtx, is_subtype};

const GEN_SERVER_BEAM: &[u8] =
    include_bytes!("../../rizer-behaviours/tests/fixtures/gen_server.beam");

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom")
}

/// Mutual subtyping = set equality in the lattice.
fn same(ctx: &TypeCtx, a: rizer_types::Type, b: rizer_types::Type) -> bool {
    is_subtype(ctx, a, b) && is_subtype(ctx, b, a)
}

/// The single clause of a one-clause `-spec`.
fn only_clause(spec: &LoweredSpec) -> &rizer_spec_lower::LoweredClause {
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
    let db = rizer_spec::from_forms(home.clone(), &module.forms).expect("from_forms");

    let ctx = TypeCtx::new();
    let lowered = lower_spec_db(&ctx, &db);

    // The real module carries dozens of specs; lowering must produce one
    // LoweredSpec per declared -spec without dropping any.
    assert_eq!(
        lowered.specs.len(),
        db.specs.len(),
        "every -spec should lower to a LoweredSpec"
    );

    let spec = |name: &str, arity: u8| -> &LoweredSpec {
        lowered
            .specs
            .get(&FunctionRef::new(home.clone(), atom(name), arity))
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
    let ok = ctx.atom_lit(atom("ok"));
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
    let abcast_atom = ctx.atom_lit(atom("abcast"));
    assert!(
        same(&ctx, abcast.ret, abcast_atom),
        "abcast/2 must return the singleton atom `abcast`"
    );
    // Sanity: a different atom is not a member of the abcast/2 return.
    assert!(
        !is_subtype(&ctx, ctx.atom_lit(atom("ok")), abcast.ret),
        "`ok` is not the abcast return"
    );
}
