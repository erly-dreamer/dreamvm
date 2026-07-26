use rustler::{EnifAllocator, Nif};

struct State;

impl rustler::Resource for State {
    const IMPLEMENTS_DYNCALL: bool = true;

    unsafe fn dyncall<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _call_data: *mut core::ffi::c_void,
    ) {
    }
}

fn call_dynamic<'a>(
    env: rustler::Env<'a>,
    module: rustler::Atom,
    name: rustler::Atom,
    resource: rustler::Term<'a>,
) {
    let _ =
        unsafe { env.dynamic_resource_call(module, name, resource, core::ptr::null_mut()) };
}

fn main() {
    let _: Option<EnifAllocator> = None;
    let _: Option<Nif> = None;
}
