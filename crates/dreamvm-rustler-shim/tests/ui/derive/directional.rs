use rustler::{Decoder, Encoder, Env, Error, NifMap, NifResult, Term};

struct EncodeField;

impl Encoder for EncodeField {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        1_i64.encode(env)
    }
}

#[derive(NifMap)]
#[rustler(encode)]
struct EncodeOnly {
    field: EncodeField,
}

impl<'a> Decoder<'a> for EncodeOnly {
    fn decode(_term: Term<'a>) -> NifResult<Self> {
        Err(Error::BadArg)
    }
}

struct DecodeField;

impl<'a> Decoder<'a> for DecodeField {
    fn decode(_term: Term<'a>) -> NifResult<Self> {
        Ok(Self)
    }
}

#[derive(NifMap)]
#[rustler(decode)]
struct DecodeOnly {
    field: DecodeField,
}

impl Encoder for DecodeOnly {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        1_i64.encode(env)
    }
}

fn main() {}
