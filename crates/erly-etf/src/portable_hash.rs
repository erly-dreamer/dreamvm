//! OTP-compatible portable hashing for [`Term`].
//!
//! This module is the ergonomic `erly-etf` entry point. The algorithms,
//! constants, and traversal schedules live once in `erly-symbols::term_hash`;
//! this module only adapts ETF's compact owned term graph to that borrowed core.

use alloc::borrow::Cow;

use erly_symbols::term_hash::{
    BigInteger, BitString, RecordField, RecordValueOrder, TermSource, TermView,
};

use crate::{Sign, Term};

pub use erly_symbols::term_hash::{HashError, HashOutcome};

/// Opaque borrowed cursor used by the `TermSource` implementation.
///
/// Callers do not construct this type; it is public only because Rust exposes
/// a public trait implementation's associated type.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct EtfHashNode<'a>(EtfNodeKind<'a>);

#[derive(Debug, Clone, Copy)]
enum EtfNodeKind<'a> {
    Term(&'a Term),
    List {
        elements: &'a [Term],
        index: usize,
        tail: &'a Term,
    },
}

fn term_node(term: &Term) -> EtfHashNode<'_> {
    EtfHashNode(EtfNodeKind::Term(term))
}

fn list_node<'a>(elements: &'a [Term], index: usize, tail: &'a Term) -> EtfHashNode<'a> {
    EtfHashNode(EtfNodeKind::List {
        elements,
        index,
        tail,
    })
}

fn normalize_node(mut node: EtfHashNode<'_>) -> EtfHashNode<'_> {
    loop {
        match node.0 {
            EtfNodeKind::Term(Term::List { elements, tail }) if elements.is_empty() => {
                node = term_node(tail);
            }
            _ => return node,
        }
    }
}

impl<'a> TermSource<'a> for Term {
    type Node = EtfHashNode<'a>;

    fn root(&'a self) -> Self::Node {
        term_node(self)
    }

    fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
        let node = normalize_node(node);
        Ok(match node.0 {
            EtfNodeKind::List {
                elements,
                index,
                tail,
            } => {
                let head = elements.get(index).ok_or(HashError::InvalidSource {
                    detail: "list cursor exceeds element slice",
                })?;
                let tail = if index + 1 < elements.len() {
                    list_node(elements, index + 1, tail)
                } else {
                    term_node(tail)
                };
                TermView::Cons {
                    head: term_node(head),
                    tail,
                }
            }
            EtfNodeKind::Term(term) => match term {
                Term::SmallInteger(value) => TermView::Integer(i64::from(*value)),
                Term::Integer(value) => TermView::Integer(i64::from(*value)),
                Term::BigInt(value) => TermView::BigInteger(BigInteger {
                    negative: value.sign == Sign::Negative,
                    magnitude_le: Cow::Borrowed(&value.digits),
                }),
                Term::Float(value) => TermView::Float(value.value()),
                Term::Atom(atom) => TermView::Atom(atom.as_bytes()),
                Term::Tuple(elements) => TermView::Tuple {
                    arity: elements.len(),
                },
                Term::Nil => TermView::Nil,
                Term::List { elements, tail } => {
                    let head = elements.first().ok_or(HashError::InvalidSource {
                        detail: "empty list was not normalized to its tail",
                    })?;
                    let tail = if elements.len() > 1 {
                        list_node(elements, 1, tail)
                    } else {
                        term_node(tail)
                    };
                    TermView::Cons {
                        head: term_node(head),
                        tail,
                    }
                }
                Term::Binary(bytes) => TermView::Binary(bytes),
                Term::BitBinary(bits) => {
                    let bit_len = if bits.bytes().is_empty() {
                        0
                    } else {
                        (bits.bytes().len() - 1) * 8 + usize::from(bits.bits_in_last_byte())
                    };
                    TermView::BitString(BitString {
                        bytes: Cow::Borrowed(bits.bytes()),
                        bit_len,
                    })
                }
                Term::Map(pairs) => TermView::Map { size: pairs.len() },
                Term::NativeRecord(record) => TermView::NativeRecord {
                    module: record.module.as_bytes(),
                    name: record.name.as_bytes(),
                    exported: record.is_exported,
                    field_count: record.fields.len(),
                    value_order: if record.fields.len() <= 1 {
                        RecordValueOrder::Definition
                    } else {
                        RecordValueOrder::Unavailable
                    },
                },
                Term::Pid(pid) => TermView::Pid(pid.id()),
                Term::Port(port) => TermView::Port(port.id()),
                Term::Reference(reference) => {
                    TermView::Reference(reference.ids().first().copied().unwrap_or(0))
                }
                Term::Export(export) => TermView::ExternalFun {
                    module: export.module.as_bytes(),
                    function: export.function.as_bytes(),
                    arity: u32::from(export.arity),
                },
                Term::NewFun(fun) => TermView::LocalFun {
                    module: fun.module.as_bytes(),
                    index: fun.index,
                    old_uniq: fun.old_uniq as u32,
                    env_len: fun.free_vars.len(),
                },
            },
        })
    }

    fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let EtfNodeKind::Term(Term::Tuple(elements)) = normalize_node(node).0 else {
            return None;
        };
        elements.get(index).map(term_node)
    }

    fn map_pair(&'a self, node: Self::Node, index: usize) -> Option<(Self::Node, Self::Node)> {
        let EtfNodeKind::Term(Term::Map(pairs)) = normalize_node(node).0 else {
            return None;
        };
        pairs
            .get(index)
            .map(|(key, value)| (term_node(key), term_node(value)))
    }

    fn fun_environment(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let EtfNodeKind::Term(Term::NewFun(fun)) = normalize_node(node).0 else {
            return None;
        };
        fun.free_vars.get(index).map(term_node)
    }

    fn record_field(
        &'a self,
        node: Self::Node,
        index: usize,
    ) -> Option<RecordField<'a, Self::Node>> {
        let EtfNodeKind::Term(Term::NativeRecord(record)) = normalize_node(node).0 else {
            return None;
        };
        record.fields.get(index).map(|(name, value)| RecordField {
            name: name.as_bytes(),
            atom_table_index: None,
            value: term_node(value),
        })
    }
}

/// Compute the full 32-bit OTP `make_hash2` word and visited-node count.
pub fn make_hash2(term: &Term) -> Result<HashOutcome, HashError> {
    erly_symbols::term_hash::make_hash2(term)
}

/// Compute `erlang:phash2/1`, the low 27 bits of [`make_hash2`].
pub fn phash2(term: &Term) -> Result<u32, HashError> {
    erly_symbols::term_hash::phash2(term)
}

/// Compute `erlang:phash2/2`.
///
/// Returns `Ok(None)` for a range outside `1..=2^32`.
pub fn phash2_range(term: &Term, range: u64) -> Result<Option<u32>, HashError> {
    erly_symbols::term_hash::phash2_range(term, range)
}

/// Compute the full 32-bit legacy OTP `make_hash` word.
pub fn make_hash(term: &Term) -> Result<u32, HashError> {
    erly_symbols::term_hash::make_hash(term)
}

/// Compute one-based `erlang:phash/2`.
///
/// Returns `Ok(None)` for a range outside `1..=2^32`.
pub fn phash_range(term: &Term, range: u64) -> Result<Option<u64>, HashError> {
    erly_symbols::term_hash::phash_range(term, range)
}
