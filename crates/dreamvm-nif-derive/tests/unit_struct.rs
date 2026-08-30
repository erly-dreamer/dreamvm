#![allow(missing_docs)]
// This is a self-contained mock of the `Decode` trait/derive target used to
// exercise the derive macro's generated code, not part of any crate's public
// surface (integration tests are never rendered on docs.rs). Doc-comment
// lints do not carry their usual value here; extend the existing
// missing_docs allowance to match.
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

extern crate self as dreamvm_nif;

use dreamvm_nif_derive::Decode;

#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_nif_codec_boundary {
    (default { $($default:tt)* } selected { $($selected:tt)* }) => {
        $($default)*
    };
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConvError {
    WrongType { expected: &'static str },
}

pub struct TermRef<'a> {
    term: &'a Term,
}

impl<'a> TermRef<'a> {
    fn new(term: &'a Term) -> Self {
        Self { term }
    }

    pub fn raw(&self) -> &Term {
        self.term
    }
}

pub trait Decode: Sized {
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError>;
}

pub enum Term {
    Atom(&'static str),
    Tuple(Vec<Term>),
}

pub mod __private {
    pub use super::__dreamvm_nif_codec_boundary;
    use super::ConvError;
    pub use super::Term;

    pub fn tuple_of_arity(term: &Term, arity: usize) -> Result<&[Term], ConvError> {
        match term {
            Term::Tuple(elements) if elements.len() == arity => Ok(elements),
            _ => Err(ConvError::WrongType { expected: "tuple" }),
        }
    }

    pub fn tag_name(term: &Term) -> Option<&str> {
        match term {
            Term::Atom(name) => Some(name),
            Term::Tuple(_) => None,
        }
    }

    pub fn wrong_tag(_term: &Term, _expected: &'static str) -> ConvError {
        ConvError::WrongType { expected: "tag" }
    }
}

#[derive(Debug, PartialEq, Eq, Decode)]
#[term(tuple)]
struct Get;

#[test]
fn tagged_unit_struct_decodes_with_its_unit_constructor() {
    let term = Term::Tuple(vec![Term::Atom("get")]);

    assert_eq!(Get::decode(TermRef::new(&term)), Ok(Get));
}
