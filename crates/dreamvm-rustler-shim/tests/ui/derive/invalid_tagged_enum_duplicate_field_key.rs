#[allow(non_snake_case)]
#[derive(rustler::NifTaggedEnum)]
enum DuplicateNamedFieldKey {
    Detail { fooBar: i64, foo_bar: i64 },
}

fn main() {}
