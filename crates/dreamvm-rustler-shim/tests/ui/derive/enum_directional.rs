use rustler::{Decoder, Encoder, Env, Error, NifResult, NifTaggedEnum, NifUntaggedEnum, Term};

struct EncodeField;

impl Encoder for EncodeField {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        1_i64.encode(env)
    }
}

#[derive(NifTaggedEnum)]
#[rustler(encode)]
enum TaggedEncodeOnly {
    Value(EncodeField),
}

#[derive(NifUntaggedEnum)]
#[rustler(encode)]
enum UntaggedEncodeOnly {
    Value(EncodeField),
}

struct DecodeField;

impl<'a> Decoder<'a> for DecodeField {
    fn decode(_term: Term<'a>) -> NifResult<Self> {
        Ok(Self)
    }
}

#[derive(NifTaggedEnum)]
#[rustler(decode)]
enum TaggedDecodeOnly {
    Value(DecodeField),
}

#[derive(NifUntaggedEnum)]
#[rustler(decode)]
enum UntaggedDecodeOnly {
    Value(DecodeField),
}

#[derive(rustler::NifUnitEnum)]
#[rustler(encode)]
enum UnitEncodeOnly {
    Value,
}

impl<'a> Decoder<'a> for UnitEncodeOnly {
    fn decode(_term: Term<'a>) -> NifResult<Self> {
        Err(Error::BadArg)
    }
}

#[derive(rustler::NifUnitEnum)]
#[rustler(decode)]
enum UnitDecodeOnly {
    Value,
}

impl Encoder for UnitDecodeOnly {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        1_i64.encode(env)
    }
}

fn main() {}
