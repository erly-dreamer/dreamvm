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
    reference: Reference<'a>,
    owned: OwnedBinary,
) -> (Atom, Binary<'a>, LocalPid, Reference<'a>, OwnedBinary) {
    (atom, binary, pid, reference, owned)
}

fn reference_contract<'a>(
    env: Env<'a>,
    reference: Reference<'a>,
) -> Result<(Reference<'a>, rustler::Term<'a>), Error> {
    let copied = reference;
    let term: rustler::Term<'a> = copied.in_env(env).into();
    let decoded = Reference::try_from(term)?;
    Ok((decoded, *reference))
}

fn term_in_env_lifetimes_are_independent<'source, 'destination>(
    term: &rustler::Term<'source>,
    env: Env<'destination>,
) -> rustler::Term<'destination> {
    term.in_env(env)
}

fn reference_in_env_lifetimes_are_independent<'source, 'destination>(
    reference: &Reference<'source>,
    env: Env<'destination>,
) -> Reference<'destination> {
    reference.in_env(env)
}

fn binary_into_term<'a>(binary: Binary<'a>) -> rustler::Term<'a> {
    binary.into()
}

fn whereis_pid_contract<'a>(
    env: Env<'a>,
    name_or_pid: rustler::Term<'a>,
) -> Option<LocalPid> {
    env.whereis_pid(name_or_pid)
}

fn local_pid_env_contract<'a>(
    env: Env<'a>,
    pid: LocalPid,
    message: rustler::Term<'a>,
) -> Result<bool, rustler::env::SendError> {
    let alive = env.is_process_alive(pid.clone());
    env.send(&pid, message)?;
    Ok(alive)
}

fn binary_to_term_contract<'a>(
    env: Env<'a>,
    data: &[u8],
) -> Option<(rustler::Term<'a>, usize)> {
    env.binary_to_term(data)
}

#[allow(unsafe_code)]
unsafe fn binary_to_term_trusted_contract<'a>(
    env: Env<'a>,
    data: &[u8],
) -> Option<(rustler::Term<'a>, usize)> {
    unsafe { env.binary_to_term_trusted(data) }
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
        atom, binary, elixir_struct, erlang_option, i128, list, local_pid, map, path, primitive,
        reference, string, truthy, tuple,
    };

    let _ = std::any::TypeId::of::<atom::Atom>();
    let _ = std::any::TypeId::of::<local_pid::LocalPid>();
    let _ = std::any::TypeId::of::<reference::Reference<'static>>();
    let _ = std::any::TypeId::of::<erlang_option::ErlOption<()>>();
    let _ = std::any::TypeId::of::<truthy::Truthy>();
    let _ = (
        stringify!(binary),
        stringify!(elixir_struct),
        stringify!(i128),
        stringify!(list),
        stringify!(map),
        stringify!(path),
        stringify!(primitive),
        stringify!(string),
        stringify!(tuple),
    );
    let _scheduler_query: fn() -> bool = rustler::thread::is_scheduler_thread;
}

fn main() {
    fn assert_copy<T: Copy>() {}
    fn assert_send_error_traits<T: Clone + Copy + std::fmt::Debug>() {}
    fn assert_send_sync<T: Send + Sync>() {}

    let _ = root_aliases;
    let _ = type_aliases;
    let _ = reference_contract;
    let _ = term_in_env_lifetimes_are_independent;
    let _ = reference_in_env_lifetimes_are_independent;
    let _ = binary_into_term;
    let _ = whereis_pid_contract;
    let _ = local_pid_env_contract;
    let _ = binary_to_term_contract;
    let _ = binary_to_term_trusted_contract;
    let _ = generic_aliases::<i64>;
    module_paths_compile();
    assert_copy::<Reference<'static>>();
    assert_send_sync::<Atom>();
    assert_send_error_traits::<rustler::env::SendError>();

    assert_eq!(SchedulerFlags::Normal as isize, 0);
    assert_eq!(rustler::schedule::SchedulerFlags::DirtyCpu as isize, 1);
    assert_eq!(rustler::schedule::SchedulerFlags::DirtyIo as isize, 2);
}
