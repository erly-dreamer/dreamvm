rustler::init!("Elixir.Nif.InvalidDirtyQualifiedError");

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_error() -> rustler::Error {
    rustler::Error::BadArg
}

fn main() {}
