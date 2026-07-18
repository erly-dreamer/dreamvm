rustler::init!("Elixir.Nif.SchedulePrecedence");

#[rustler::nif(
    name = "discarded_normal_name",
    schedule = "DirtyCpu",
    name = "normal_final",
    schedule = "Normal"
)]
fn normal_last(n: i64) -> rustler::NifResult<i64> {
    if n < 0 {
        Err(rustler::Error::Atom("negative"))
    } else {
        Ok(n)
    }
}

#[rustler::nif(
    schedule = "Normal",
    name = "discarded_dirty_name",
    schedule = "DirtyCpu",
    name = "dirty_io_final",
    schedule = "DirtyIo"
)]
fn dirty_io_last(n: i64) -> rustler::NifResult<i64> {
    if n < 0 {
        Err(rustler::Error::RaiseAtom("negative"))
    } else {
        Ok(n)
    }
}

fn main() {
    assert_eq!(NORMAL_LAST_NAME, "normal_final");
    assert_eq!(NORMAL_LAST_ARITY, 1);
    assert_eq!(DIRTY_IO_LAST_NAME, "dirty_io_final");
    assert_eq!(DIRTY_IO_LAST_ARITY, 1);
}
