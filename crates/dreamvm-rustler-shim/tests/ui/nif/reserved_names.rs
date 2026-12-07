rustler::init!("Elixir.Nif.ReservedNames");

/// A source function may be named like a generated decoded argument.
#[rustler::nif]
fn __rustler_arg_0(n: i64) -> i64 {
    n + 1
}

#[rustler::nif]
fn __rustler_arg_1(left: i64, right: i64) -> i64 {
    left + right
}

/// A signature may declare the lifetime the adapter uses to name `'_`.
#[rustler::nif]
fn declared_call_lifetime<'__rustler_call>(
    left: rustler::Term<'__rustler_call>,
    right: rustler::Term<'_>,
) -> rustler::Term<'__rustler_call> {
    let _ = right;
    left
}

fn main() {
    assert_eq!(__RUSTLER_ARG_0_ARITY, 1);
    assert_eq!(__RUSTLER_ARG_1_ARITY, 2);
    assert_eq!(DECLARED_CALL_LIFETIME_ARITY, 2);
}
