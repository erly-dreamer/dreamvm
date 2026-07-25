rustler::init!("Elixir.Nif.DirtyResultAtom");

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_result_atom() -> Result<i64, rustler::Atom> {
    Err(rustler::types::atom::error())
}

fn main() {}
