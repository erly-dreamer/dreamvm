rustler::init!("Elixir.Nif.InvalidDirtyAtom");

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_atom(atom: rustler::Atom) -> rustler::Atom {
    atom
}

fn main() {}
