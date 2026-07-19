use rustler::types::{
    Atom, Binary, Decoder, Encoder, ErlOption, ListIterator, LocalPid, MapIterator, NewBinary,
    OwnedBinary, Reference,
};
use rustler::{Env, Error, Return, SchedulerFlags};

fn root_aliases<'a>(
    env: rustler::env::Env<'a>,
    error: rustler::error::Error,
    returned: rustler::r#return::Return<'a>,
) -> (Env<'a>, Error, Return<'a>) {
    (env, error, returned)
}

fn type_aliases<'a>(
    atom: Atom,
    binary: Binary<'a>,
    pid: LocalPid,
    reference: Reference,
    owned: OwnedBinary,
) -> (Atom, Binary<'a>, LocalPid, Reference, OwnedBinary) {
    (atom, binary, pid, reference, owned)
}

fn binary_into_term<'a>(binary: Binary<'a>) -> rustler::Term<'a> {
    binary.into()
}

fn generic_aliases<'a, T: Decoder<'a> + Encoder>(
    value: T,
    option: ErlOption<T>,
    list: ListIterator<'a>,
    map: MapIterator<'a>,
    new_binary: NewBinary<'a>,
) -> (T, ErlOption<T>, ListIterator<'a>, MapIterator<'a>, NewBinary<'a>) {
    (value, option, list, map, new_binary)
}

fn module_paths_compile() {
    #[allow(unused_imports)]
    use rustler::types::{
        atom, binary, erlang_option, i128, list, local_pid, map, path, primitive, reference,
        string, truthy, tuple,
    };

    let _ = std::any::TypeId::of::<atom::Atom>();
    let _ = std::any::TypeId::of::<local_pid::LocalPid>();
    let _ = std::any::TypeId::of::<reference::Reference>();
    let _ = std::any::TypeId::of::<erlang_option::ErlOption<()>>();
    let _ = std::any::TypeId::of::<truthy::Truthy>();
    let _ = (
        stringify!(binary),
        stringify!(i128),
        stringify!(list),
        stringify!(map),
        stringify!(path),
        stringify!(primitive),
        stringify!(string),
        stringify!(tuple),
    );
}

fn main() {
    let _ = root_aliases;
    let _ = type_aliases;
    let _ = binary_into_term;
    let _ = generic_aliases::<i64>;
    module_paths_compile();

    assert_eq!(SchedulerFlags::Normal as isize, 0);
    assert_eq!(rustler::schedule::SchedulerFlags::DirtyCpu as isize, 1);
    assert_eq!(rustler::schedule::SchedulerFlags::DirtyIo as isize, 2);
}
