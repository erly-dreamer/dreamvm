rustler::init!("Elixir.Nif.DirtyQualifiedError");

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_error() -> rustler::Error {
    rustler::Error::BadArg
}

fn main() {}
