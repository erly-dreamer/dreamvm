use rustler::{Binary, Env, NewBinary, Term};

fn converted<'a>(env: Env<'a>) -> (Binary<'a>, Term<'a>, Binary<'a>) {
    let mut binary = NewBinary::new(env, 4);
    binary.copy_from_slice(b"beam");

    let mut term = rustler::types::binary::NewBinary::new(env, 4);
    term.as_mut_slice().copy_from_slice(b"term");

    let empty = NewBinary::new(env, 0);
    (binary.into(), term.into(), empty.into())
}

fn main() {}
