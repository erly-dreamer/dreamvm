//! Dynamic BEAM term classification.
//!
//! Rustler exposes this module as hidden-but-public compatibility surface.

use dreamvm_term::ReprView;

use crate::Term;

/// Rustler 0.37's broad term categories.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TermType {
    Atom,
    Binary,
    Fun,
    List,
    Map,
    Integer,
    Float,
    Pid,
    Port,
    Ref,
    Tuple,
    Unknown,
}

/// Return the Rustler category for `term`.
///
/// Rustler enables NIF 2.15 by default, whose C API reports both binaries and
/// partial-bit bitstrings as `ERL_NIF_TERM_TYPE_BITSTRING`; both therefore map
/// to [`TermType::Binary`]. `Term::is_binary` remains the narrower byte-aligned
/// predicate. OTP classifies NIF resources as references, so both native
/// resource representations map to [`TermType::Ref`].
#[inline]
pub fn get_type(term: Term<'_>) -> TermType {
    if let Some(selected) = term.selected() {
        return match selected.kind_name() {
            "atom" => TermType::Atom,
            "binary" => TermType::Binary,
            "fun" => TermType::Fun,
            "nil" | "cons" => TermType::List,
            "map" => TermType::Map,
            "integer" => TermType::Integer,
            "float" => TermType::Float,
            "pid" => TermType::Pid,
            "port" => TermType::Port,
            "reference" => TermType::Ref,
            "tuple" => TermType::Tuple,
            _ => TermType::Unknown,
        };
    }
    match term.raw().view() {
        ReprView::Atom(_) => TermType::Atom,
        ReprView::Binary(_) | ReprView::BitBinary(_) => TermType::Binary,
        ReprView::Fun(_) => TermType::Fun,
        ReprView::Nil | ReprView::Cons(_, _) => TermType::List,
        ReprView::Map(_) | ReprView::HamtMap(_) => TermType::Map,
        ReprView::Int(_) | ReprView::BigInt(_) => TermType::Integer,
        ReprView::Float(_) => TermType::Float,
        ReprView::Pid(_) => TermType::Pid,
        ReprView::Port(_) => TermType::Port,
        ReprView::Ref(_) | ReprView::Resource(_) => TermType::Ref,
        ReprView::Tuple(_) => TermType::Tuple,
        _ => TermType::Unknown,
    }
}

impl Term<'_> {
    #[inline]
    pub fn get_type(self) -> TermType {
        get_type(self)
    }

    #[inline]
    pub fn is_atom(self) -> bool {
        self.get_type() == TermType::Atom
    }

    #[inline]
    pub fn is_binary(self) -> bool {
        self.selected().map_or_else(
            || self.raw().is_binary(),
            |term| term.binary_bytes().is_some(),
        )
    }

    #[inline]
    pub fn is_empty_list(self) -> bool {
        self.selected().map_or_else(
            || matches!(self.raw().view(), ReprView::Nil),
            |term| term.kind_name() == "nil",
        )
    }

    #[inline]
    pub fn is_fun(self) -> bool {
        self.get_type() == TermType::Fun
    }

    #[inline]
    pub fn is_list(self) -> bool {
        self.get_type() == TermType::List
    }

    #[inline]
    pub fn is_map(self) -> bool {
        self.get_type() == TermType::Map
    }

    #[inline]
    pub fn is_number(self) -> bool {
        matches!(self.get_type(), TermType::Integer | TermType::Float)
    }

    #[inline]
    pub fn is_pid(self) -> bool {
        self.get_type() == TermType::Pid
    }

    #[inline]
    pub fn is_port(self) -> bool {
        self.get_type() == TermType::Port
    }

    #[inline]
    pub fn is_ref(self) -> bool {
        self.get_type() == TermType::Ref
    }

    #[inline]
    pub fn is_tuple(self) -> bool {
        self.get_type() == TermType::Tuple
    }

    #[inline]
    pub fn is_float(self) -> bool {
        self.get_type() == TermType::Float
    }

    #[inline]
    pub fn is_integer(self) -> bool {
        self.get_type() == TermType::Integer
    }
}
