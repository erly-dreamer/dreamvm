use rustler::{Env, ResourceArc};

struct Bytes(Vec<u8>);

impl rustler::Resource for Bytes {}

fn unavailable<'env>(env: Env<'env>, resource: &ResourceArc<Bytes>) {
    let _ = unsafe { resource.make_binary_unsafe(env, |value| value.0.as_slice()) };
}

fn main() {}
