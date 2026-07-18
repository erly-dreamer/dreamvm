use rustler::{Decoder, Encoder, Env, NifResult, Term};

struct UserId(i64);

impl Encoder for UserId {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.0.encode(env)
    }
}

impl<'a> Decoder<'a> for UserId {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Ok(Self(term.decode()?))
    }
}

fn encode_dynamic<'a>(value: &dyn Encoder, env: Env<'a>) -> Term<'a> {
    value.encode(env)
}

fn encode_sized_box<'a>(value: &Box<UserId>, env: Env<'a>) -> Term<'a> {
    value.encode(env)
}

fn main() {
    let _ = encode_dynamic;
    let _ = encode_sized_box;
}
