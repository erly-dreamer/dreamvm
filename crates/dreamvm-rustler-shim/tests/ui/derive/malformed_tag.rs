#[derive(rustler::NifRecord)]
#[tag = 42]
struct Invalid {
    value: i64,
}

fn main() {}
