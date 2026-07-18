rustler::init!("Elixir.Nif.InvalidMultipleEnv");

#[rustler::nif]
fn invalid(first: rustler::Env<'_>, second: rustler::Env<'_>) -> bool {
    rustler::schedule::consume_timeslice(first, 50)
        || rustler::schedule::consume_timeslice(second, 50)
}

fn main() {}
