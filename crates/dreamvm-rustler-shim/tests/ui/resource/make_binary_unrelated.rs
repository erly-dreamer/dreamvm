use rustler::{Env, ResourceArc};

struct Bytes(Vec<u8>);

impl rustler::Resource for Bytes {}

fn unrelated<'env>(
    env: Env<'env>,
    resource: &ResourceArc<Bytes>,
    captured: Vec<u8>,
) {
    let _ = resource.make_binary(env, move |_| captured.as_slice());
}

fn main() {}
