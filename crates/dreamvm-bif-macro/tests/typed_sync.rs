//! Runtime coverage for typed synchronous `#[bif]` signatures.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifProcess, EnvOps, SchedulingPolicy};
use dreamvm_error::{BifDeclaration, Exception, NativeOutcome};
use dreamvm_nif::{ByteList, OwnedTerm, TermRef};
use dreamvm_term::Term;

#[bif(module = "typed_sync_test", name = "add", arity = 2, cost = 1)]
fn typed_add(left: u64, right: u64) -> u64 {
    left + right
}

#[bif(module = "typed_sync_test", name = "noop", arity = 0, cost = 1)]
fn typed_noop() {}

#[bif(
    module = "typed_sync_test",
    name = "fallible_noop",
    arity = 0,
    cost = 1
)]
fn typed_fallible_noop() -> Result<(), Exception> {
    Ok(())
}

#[bif(module = "typed_sync_test", name = "describe", arity = 1, cost = 1)]
fn typed_describe(value: &str) -> Result<(String, u64), Exception> {
    Ok((value.to_owned(), value.len() as u64))
}

#[bif(
    module = "typed_sync_test",
    name = "reverse_bytes",
    arity = 1,
    cost = 1
)]
fn typed_reverse_bytes(value: ByteList) -> ByteList {
    let mut value = value.into_vec();
    value.reverse();
    value.into()
}

#[bif(module = "typed_sync_test", name = "raw_echo", arity = 1, cost = 1)]
fn raw_echo(value: Term) -> Term {
    value
}

#[bif(module = "typed_sync_test", name = "raw_borrow", arity = 1, cost = 1)]
fn raw_borrow(value: &Term) -> Term {
    value.clone()
}

#[bif(module = "typed_sync_test", name = "term_view", arity = 1, cost = 1)]
fn typed_term_view(value: TermRef<'_>) -> OwnedTerm {
    value.to_owned()
}

#[bif(module = "typed_sync_test", name = "owned_list", arity = 1, cost = 1)]
fn typed_owned_list(value: Vec<u64>) -> u64 {
    value.into_iter().sum()
}

#[bif(
    module = "typed_sync_test",
    name = "with_env",
    arity = 1,
    cost = 1,
    wants_env = true
)]
fn typed_with_env(_env: &mut dyn EnvOps, value: u64) -> u64 {
    value + 1
}

struct TestPolicy;

impl SchedulingPolicy for TestPolicy {
    const COST_MULTIPLIER_NUMERATOR: u32 = 1;
    const COST_MULTIPLIER_DENOMINATOR: u32 = 1;
}

#[derive(Default)]
struct TestProcess {
    exception: Option<Exception>,
    charged: u32,
}

impl BifProcess for TestProcess {
    type Ctx<'a> = ();

    fn set_exception(&mut self, exc: Exception) {
        self.exception = Some(exc);
    }

    fn charge_reductions(&mut self, cost: u32) {
        self.charged += cost;
    }

    fn apply_fun(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Term, Exception> {
        unreachable!("the typed signature tests do not call a BEAM fun")
    }
}

fn returned(outcome: NativeOutcome) -> Term {
    match outcome {
        NativeOutcome::Return(term) => term,
        _ => panic!("expected a synchronous return"),
    }
}

#[test]
fn shim_decodes_owned_and_borrowed_arguments_and_encodes_returns() {
    assert_eq!(
        returned(typed_add_shim(&[Term::int(20), Term::int(22)])),
        Term::int(42)
    );

    let result = returned(typed_describe_shim(&[Term::binary(b"hello".to_vec())]));
    let fields = result.as_tuple().expect("typed tuple return");
    assert_eq!(fields[0].as_binary().expect("string binary"), b"hello");
    assert_eq!(fields[1].as_int(), Some(5));

    let byte_list = Term::cons(
        Term::int(1),
        Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
    );
    let reversed = returned(typed_reverse_bytes_shim(&[byte_list]));
    assert_eq!(
        reversed,
        Term::cons(
            Term::int(3),
            Term::cons(Term::int(2), Term::cons(Term::int(1), Term::nil())),
        )
    );

    let unit = returned(typed_noop_shim(&[]));
    assert_eq!(unit.as_tuple(), Some([].as_slice()));
    let fallible_unit = returned(typed_fallible_noop_shim(&[]));
    assert_eq!(fallible_unit.as_tuple(), Some([].as_slice()));

    let arbitrary = Term::tuple(vec![Term::int(7), Term::int(42)]);
    assert_eq!(
        returned(typed_term_view_shim(std::slice::from_ref(&arbitrary))),
        arbitrary
    );

    let owned_list = Term::cons(Term::int(20), Term::cons(Term::int(22), Term::nil()));
    assert_eq!(
        returned(typed_owned_list_shim(&[owned_list])),
        Term::int(42)
    );
}

#[test]
fn decode_failure_becomes_badarg_before_the_body_runs() {
    let outcome = typed_add_shim(&[Term::nil(), Term::int(1)]);
    let NativeOutcome::Except(exception) = outcome else {
        panic!("expected decode failure");
    };
    assert_eq!(
        exception
            .value
            .as_atom()
            .expect("badarg atom")
            .atom()
            .as_str(),
        "badarg"
    );
}

#[test]
fn fast_wrapper_preserves_costs_and_records_decode_errors() {
    let mut process = TestProcess::default();
    let result = typed_add_bif::<TestPolicy, _>(&mut process, &[Term::int(20), Term::int(22)]);
    assert_eq!(result, Term::int(42));
    assert_eq!(process.charged, 1);
    assert!(process.exception.is_none());

    let result = typed_add_bif::<TestPolicy, _>(&mut process, &[Term::nil(), Term::int(1)]);
    assert_eq!(result, Term::NON_VALUE);
    assert_eq!(process.charged, 2);
    assert_eq!(
        process
            .exception
            .as_ref()
            .and_then(|exception| exception.value.as_atom())
            .map(|atom| atom.atom().as_str()),
        Some("badarg"),
    );
}

#[test]
fn raw_terms_remain_an_escape_hatch() {
    let value = Term::tuple(vec![Term::int(1), Term::int(2)]);
    assert_eq!(returned(raw_echo_shim(std::slice::from_ref(&value))), value);
    assert_eq!(
        returned(raw_borrow_shim(std::slice::from_ref(&value))),
        value
    );
}

#[test]
fn generated_descriptors_match_the_shared_inventory() {
    assert_eq!(TYPED_ADD_BIF.module, "typed_sync_test");
    assert_eq!(TYPED_ADD_BIF.function, "add");
    assert_eq!(TYPED_ADD_BIF.arity, 2);
    assert_eq!(TYPED_ADD_BIF.native_impl, env!("CARGO_PKG_NAME"));

    let linked: Vec<_> = inventory::iter::<BifDeclaration>()
        .filter(|declaration| declaration.module == "typed_sync_test")
        .copied()
        .collect();
    assert!(linked.contains(&TYPED_ADD_BIF));
    assert!(linked.contains(&TYPED_FALLIBLE_NOOP_BIF));
    assert!(linked.contains(&TYPED_NOOP_BIF));
    assert!(linked.contains(&TYPED_WITH_ENV_BIF));
}
