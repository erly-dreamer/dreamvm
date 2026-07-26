rustler::init!("Elixir.Nif.SemanticReturns");

type TermResult<'call> = rustler::NifResult<rustler::Term<'call>>;

struct UserId(i64);

impl rustler::Encoder for UserId {
    fn encode<'a>(&self, env: rustler::Env<'a>) -> rustler::Term<'a> {
        self.0.encode(env)
    }
}

impl<'a> rustler::Decoder<'a> for UserId {
    fn decode(term: rustler::Term<'a>) -> rustler::NifResult<Self> {
        Ok(Self(term.decode()?))
    }
}

#[rustler::nif]
fn custom_codec(value: UserId) -> UserId {
    UserId(value.0 + 1)
}

#[rustler::nif]
fn fallible_term<'call>(term: rustler::Term<'call>) -> TermResult<'call> {
    Ok(term)
}

#[rustler::nif]
fn direct_error() -> rustler::Error {
    rustler::Error::Atom("semantic_error")
}

#[rustler::nif]
fn owned_binary() -> rustler::OwnedBinary {
    let mut binary = rustler::OwnedBinary::new(5).unwrap();
    binary.as_mut_slice().copy_from_slice(b"owned");
    binary
}

#[rustler::nif]
fn selected_return<'call>(term: rustler::Term<'call>) -> rustler::Return<'call> {
    rustler::Return::Term(term)
}

fn main() {
    assert_eq!(CUSTOM_CODEC_ARITY, 1);
    assert_eq!(FALLIBLE_TERM_ARITY, 1);
    assert_eq!(DIRECT_ERROR_ARITY, 0);
    assert_eq!(OWNED_BINARY_ARITY, 0);
    assert_eq!(SELECTED_RETURN_ARITY, 1);
}
