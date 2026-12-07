rustler::init!("Elixir.Nif.SourceFunctionScope");

macro_rules! encoded {
    () => {
        impl rustler::Encoder
    };
}

/// A recursive call names the source function, not the generated wrapper.
#[rustler::nif]
fn factorial(n: u64) -> u64 {
    if n <= 1 { 1 } else { n * factorial(n - 1) }
}

/// A return type a macro expands to `impl Trait` is stated only on the
/// declaration.
#[rustler::nif]
fn macro_opaque(value: i64) -> encoded!() {
    value + 1
}

#[rustler::nif]
fn written_opaque<'a>(env: rustler::Env<'a>, term: rustler::Term<'a>) -> impl rustler::Encoder + 'a {
    let _ = env;
    term
}

fn main() {
    assert_eq!(FACTORIAL_ARITY, 1);
    assert_eq!(MACRO_OPAQUE_ARITY, 1);
    assert_eq!(WRITTEN_OPAQUE_ARITY, 1);
}
