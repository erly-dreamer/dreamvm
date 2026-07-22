use rustler::{codegen_runtime, sys, wrapper};

fn main() {
    let _ = (
        core::mem::size_of::<codegen_runtime::NifReturned>(),
        core::mem::size_of::<sys::ERL_NIF_TERM>(),
        core::mem::size_of::<wrapper::NifEnv>(),
    );
}
