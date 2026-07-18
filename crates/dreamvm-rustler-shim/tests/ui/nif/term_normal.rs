rustler::init!("Elixir.Nif.TermNormal");

#[rustler::nif]
fn echo(env: rustler::Env<'_>, term: rustler::Term<'_>) -> rustler::Term<'_> {
    assert!(term.get_env() == env);
    term.in_env(env)
}

#[rustler::nif]
fn echo_without_source_env(term: rustler::Term<'_>) -> rustler::Term<'_> {
    term
}

fn main() {
    assert_eq!(ECHO_ARITY, 1);
    assert_eq!(ECHO_WITHOUT_SOURCE_ENV_ARITY, 1);
}
