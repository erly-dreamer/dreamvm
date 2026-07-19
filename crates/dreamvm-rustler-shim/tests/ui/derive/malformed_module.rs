#[derive(rustler::NifStruct)]
#[module = 42]
struct Invalid {
    value: i64,
}

fn main() {}
