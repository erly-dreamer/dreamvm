struct Automatic;

#[rustler::resource_impl(name = "automatic-resource")]
impl rustler::Resource for Automatic {
    fn destructor(self, _env: rustler::Env<'_>) {}
}

struct PlatformDestructor;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for PlatformDestructor {
    #[cfg(unix)]
    fn destructor(self, _env: rustler::Env<'_>) {}

    #[cfg(not(unix))]
    fn destructor(self, _env: rustler::Env<'_>) {}
}

struct ExplicitFlag;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for ExplicitFlag {
    const IMPLEMENTS_DOWN: bool = false;

    fn down<'a>(&'a self, _env: rustler::Env<'a>, _pid: rustler::LocalPid, _monitor: rustler::Monitor) {}
}

struct Manual;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for Manual {}

fn load(env: rustler::Env<'_>, _load_info: rustler::Term<'_>) -> bool {
    env.register::<Manual>().is_ok()
}

rustler::init!("Elixir.Resource.Registration", load = load);

fn assert_copy<T: Copy>() {}

fn main() {
    assert_copy::<rustler::Monitor>();
}
