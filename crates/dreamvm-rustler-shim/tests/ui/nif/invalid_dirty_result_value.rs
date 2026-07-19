rustler::init!("Elixir.Nif.InvalidDirtyResultValue");

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_result_value(value: i64) -> Result<i64, String> {
    Ok(value)
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_result_atom() -> Result<i64, rustler::Atom> {
    Err(rustler::types::atom::error())
}

fn main() {}
