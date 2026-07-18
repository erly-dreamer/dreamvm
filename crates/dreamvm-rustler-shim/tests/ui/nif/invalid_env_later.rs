rustler::init!("Elixir.Nif.InvalidEnvLater");

#[rustler::nif]
fn invalid(percent: i32, env: rustler::Env<'_>) -> bool {
    rustler::schedule::consume_timeslice(env, percent)
}

fn main() {}
