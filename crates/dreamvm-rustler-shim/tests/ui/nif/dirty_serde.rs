use rustler::SerdeTerm;

rustler::init!("Elixir.Nif.DirtySerde");

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_serde_argument(value: SerdeTerm<String>) -> usize {
    value.0.len()
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_serde_return(value: String) -> SerdeTerm<String> {
    SerdeTerm(value)
}

fn main() {}
