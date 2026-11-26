#[allow(non_camel_case_types)]
#[derive(rustler::NifUnitEnum)]
enum DuplicateUnitEnumAtom {
    FooBar,
    Foo_Bar,
}

fn main() {}
