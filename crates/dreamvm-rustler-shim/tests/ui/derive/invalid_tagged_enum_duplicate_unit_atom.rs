#[allow(non_camel_case_types)]
#[derive(rustler::NifTaggedEnum)]
enum DuplicateUnitAtom {
    FooBar,
    Foo_Bar,
}

fn main() {}
