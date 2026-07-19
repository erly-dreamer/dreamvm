struct Counter;

impl rustler::Resource for Counter {}

#[rustler::nif(schedule = "DirtyIo")]
fn make() -> rustler::ResourceArc<Counter> {
    rustler::ResourceArc::new(Counter)
}

rustler::init!("Elixir.InvalidDirtyResourceReturn");

fn main() {}
