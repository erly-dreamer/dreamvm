rustler::init!("Elixir.Nif.InvalidDirtyNestedAtom");

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_nested_argument(values: Vec<rustler::Atom>) -> usize {
    values.len()
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_nested_return() -> Option<rustler::Atom> {
    None
}

fn main() {}
