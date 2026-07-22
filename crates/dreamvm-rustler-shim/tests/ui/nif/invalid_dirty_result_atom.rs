rustler::init!("Elixir.Nif.InvalidDirtyResultAtom");

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_result_atom() -> Result<i64, rustler::Atom> {
    Err(rustler::types::atom::error())
}

fn main() {}
