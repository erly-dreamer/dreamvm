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
fn dirty_io_last(n: i64) -> i64 {
    n
}

mod my {
    pub type Error = String;

    #[allow(non_snake_case)]
    pub mod Atom {
        pub type Payload = String;
    }
}

#[rustler::nif(schedule = "DirtyIo")]
fn qualified_non_rustler_error(n: i64) -> my::Error {
    n.to_string()
}

#[rustler::nif(schedule = "DirtyCpu")]
fn atom_namespace_payload(n: i64) -> my::Atom::Payload {
    n.to_string()
}

fn main() {
    assert_eq!(NORMAL_LAST_NAME, "normal_final");
    assert_eq!(NORMAL_LAST_ARITY, 1);
    assert_eq!(DIRTY_IO_LAST_NAME, "dirty_io_final");
    assert_eq!(DIRTY_IO_LAST_ARITY, 1);
    assert_eq!(QUALIFIED_NON_RUSTLER_ERROR_ARITY, 1);
    assert_eq!(ATOM_NAMESPACE_PAYLOAD_ARITY, 1);
}
