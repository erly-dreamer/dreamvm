struct Counter;

impl rustler::Resource for Counter {}

type CounterArc = rustler::ResourceArc<Counter>;

#[rustler::nif(schedule = "DirtyCpu")]
fn read(_counter: CounterArc) -> u64 {
    0
}

#[rustler::nif(schedule = "DirtyIo")]
fn read_borrowed(_counter: &Counter) -> u64 {
    0
}

rustler::init!("Elixir.DirtyResourceArc");

fn main() {}
