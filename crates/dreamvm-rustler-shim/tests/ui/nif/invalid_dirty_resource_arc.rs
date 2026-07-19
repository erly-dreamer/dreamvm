struct Counter;

impl rustler::Resource for Counter {}

#[rustler::nif(schedule = "DirtyCpu")]
fn read(_counter: rustler::ResourceArc<Counter>) -> u64 {
    0
}

rustler::init!("Elixir.InvalidDirtyResourceArc");

fn main() {}
