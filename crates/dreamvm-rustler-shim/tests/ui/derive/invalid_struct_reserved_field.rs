#[derive(rustler::NifStruct)]
#[module = "Fixture.ReservedStruct"]
struct ReservedStruct {
    __struct__: rustler::Atom,
}

fn main() {}
