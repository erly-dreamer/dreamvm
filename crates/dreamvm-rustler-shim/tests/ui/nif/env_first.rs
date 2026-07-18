rustler::init!("Elixir.Nif.EnvFirst");

#[rustler::nif]
fn normal(env: rustler::Env<'_>, percent: i32) -> rustler::NifResult<bool> {
    Ok(rustler::schedule::consume_timeslice(env, percent))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty(env: rustler::Env<'_>, percent: i32) -> rustler::NifResult<bool> {
    Ok(rustler::schedule::consume_timeslice(env, percent))
}

fn main() {
    assert_eq!(NORMAL_ARITY, 1);
    assert_eq!(DIRTY_ARITY, 1);
}
