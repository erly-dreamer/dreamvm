fn cross_call<'left, 'right>(
    term: rustler::Term<'left>,
    env: rustler::Env<'right>,
) -> rustler::Term<'right> {
    term.in_env(env)
}

fn main() {}
