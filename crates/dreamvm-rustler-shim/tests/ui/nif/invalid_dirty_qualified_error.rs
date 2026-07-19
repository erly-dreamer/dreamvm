rustler::init!("Elixir.Nif.InvalidDirtyQualifiedError");

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_result(value: i64) -> Result<i64, rustler::Error> {
    Ok(value)
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_error() -> rustler::Error {
    rustler::Error::BadArg
}

fn main() {}
