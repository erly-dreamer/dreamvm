rustler::init!("Elixir.Nif.InvalidSchedule");

#[rustler::nif(schedule = "Background")]
fn invalid_schedule() {}

fn main() {}
