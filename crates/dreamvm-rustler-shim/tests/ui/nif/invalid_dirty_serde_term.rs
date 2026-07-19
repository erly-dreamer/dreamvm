rustler::init!("Elixir.Nif.InvalidDirtySerdeTerm");

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_serde_argument(value: rustler::SerdeTerm<String>) -> usize {
    value.0.len()
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_serde_return() -> rustler::SerdeTerm<String> {
    rustler::SerdeTerm(String::new())
}

fn main() {}
