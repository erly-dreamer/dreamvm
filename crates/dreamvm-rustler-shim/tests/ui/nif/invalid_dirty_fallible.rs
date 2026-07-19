rustler::init!("Elixir.Nif.InvalidDirtyFallible");

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_fallible(value: i64) -> rustler::NifResult<i64> {
    Ok(value)
}

fn main() {}
