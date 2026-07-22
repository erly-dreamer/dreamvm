use rustler::{Binary, Decoder, Encoder, Env, Error, NifResult, Reference, Term};

rustler::init!("Elixir.Nif.DirtySemantic");

struct BorrowedPayload<'a>(&'a [u8]);

impl<'a> Decoder<'a> for BorrowedPayload<'a> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let binary: Binary<'a> = term.decode()?;
        Ok(Self(binary.as_slice()))
    }
}

struct CustomReply(usize);

impl Encoder for CustomReply {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        (self.0 as u64, vec![1_i64, 2, 3]).encode(env)
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_term_and_borrows<'a>(
    env: Env<'a>,
    term: Term<'a>,
    binary: Binary<'a>,
    borrowed: BorrowedPayload<'a>,
    reference: Reference<'a>,
) -> NifResult<Term<'a>> {
    if binary.as_slice() != borrowed.0 {
        return Err(Error::BadArg);
    }
    Ok((term, reference).encode(env))
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_custom_codec(payload: BorrowedPayload<'_>) -> Result<CustomReply, Error> {
    Ok(CustomReply(payload.0.len()))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_raise_payload(value: i64) -> NifResult<i64> {
    Err(Error::RaiseTerm(Box::new(value)))
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_panics(value: i64) -> i64 {
    panic!("dirty semantic panic: {value}")
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_map_iterator(iterator: rustler::MapIterator<'_>) -> usize {
    iterator.count()
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_new_binary<'a>(env: Env<'a>, size: usize) -> Term<'a> {
    let mut binary = rustler::NewBinary::new(env, size);
    binary.as_mut_slice().fill(1);
    binary.into()
}

fn main() {}
