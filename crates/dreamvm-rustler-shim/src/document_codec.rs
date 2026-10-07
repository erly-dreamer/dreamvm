//! Wire serialization and portable hashing of the retained call document.

use dreamvm_bif_traits::{
    NifCallTermDocument as Call, NifLoadBigIntSign, NifLoadFunKind, NifLoadTermDocument,
    NifLoadTermNodeId, NifLoadTermNodeKind as Kind,
};
use erly_etf::{BitBinary, EtfFloat, Term as Wire};
use num_traits::{Signed, ToPrimitive};

use crate::{Error, NifResult};

#[derive(Clone, Copy)]
enum Node<'a> {
    Call(&'a Call),
    Bounded(&'a std::sync::Arc<NifLoadTermDocument>, NifLoadTermNodeId),
    Flat(&'a [std::sync::Arc<Call>], usize, &'a Call),
}

impl<'a> Node<'a> {
    fn normalize(self) -> Self {
        match self {
            Self::Call(Call::Bounded { document, node }) => Self::Bounded(document, *node),
            node => node,
        }
    }

    fn child(self, index: usize) -> Option<Self> {
        match self.normalize() {
            Self::Bounded(document, node) => document
                .child_at(node, index)
                .map(|child| Self::Bounded(document, child)),
            Self::Call(Call::Tuple(fields)) => fields.get(index).map(|child| Self::Call(child)),
            Self::Call(Call::Cons(head, tail)) => match index {
                0 => Some(Self::Call(head)),
                1 => Some(Self::Call(tail)),
                _ => None,
            },
            Self::Call(Call::FlatList(list)) => {
                if index == list.remaining_heads().len() {
                    Some(Self::Call(list.final_tail()))
                } else {
                    list.remaining_heads()
                        .get(index)
                        .map(|child| Self::Call(child))
                }
            }
            Self::Call(Call::Map(pairs)) => pairs
                .get(index / 2)
                .map(|(key, value)| Self::Call(if index.is_multiple_of(2) { key } else { value })),
            _ => None,
        }
    }

    fn children(self) -> NifResult<usize> {
        Ok(match self.normalize() {
            Self::Call(Call::Tuple(fields)) => fields.len(),
            Self::Call(Call::Cons(_, _)) => 2,
            Self::Call(Call::FlatList(list)) => list
                .remaining_heads()
                .len()
                .checked_add(1)
                .ok_or(Error::BadArg)?,
            Self::Call(Call::Map(pairs)) => pairs.len().checked_mul(2).ok_or(Error::BadArg)?,
            Self::Bounded(document, node) => match document.kind(node).ok_or(Error::BadArg)? {
                Kind::Tuple { arity } => *arity,
                Kind::Cons => 2,
                Kind::Map { pair_count } => pair_count.checked_mul(2).ok_or(Error::BadArg)?,
                Kind::Fun(header) => header.env_len,
                Kind::NativeRecord { field_names, .. } => document
                    .native_field_names(*field_names)
                    .ok_or(Error::BadArg)?
                    .len(),
                _ => 0,
            },
            _ => 0,
        })
    }

    fn finish(self, children: Vec<Wire>) -> NifResult<Wire> {
        match self.normalize() {
            Self::Call(value) => Ok(match value {
                Call::Integer(value) => {
                    if let Some(value) = value.to_i64() {
                        small(value)
                    } else {
                        let (_, digits) = value.to_bytes_le();
                        Wire::BigInt(erly_etf::BigInt {
                            sign: if value.is_negative() {
                                erly_etf::Sign::Negative
                            } else {
                                erly_etf::Sign::Positive
                            },
                            digits,
                        })
                    }
                }
                Call::Atom(atom) => Wire::Atom(atom.clone()),
                Call::Float(bits) => float(*bits)?,
                Call::Binary(bytes) => binary(
                    bytes,
                    (bytes.len() as u64).checked_mul(8).ok_or(Error::BadArg)?,
                )?,
                Call::RetainedBinary(range) => binary(range.bytes(), range.bit_len())?,
                Call::NativeResourceBinary(lease) => binary(
                    lease.as_slice(),
                    (lease.as_slice().len() as u64)
                        .checked_mul(8)
                        .ok_or(Error::BadArg)?,
                )?,
                Call::Pid(pid) => Wire::Pid(pid.to_erly()),
                Call::Port(port) => Wire::Port(port.to_erly()),
                Call::Reference(reference) => Wire::Reference(reference.to_erly()),
                Call::MagicReference { identity, .. } => Wire::Reference(identity.to_erly()),
                Call::Nil => Wire::Nil,
                Call::Tuple(_) => Wire::Tuple(children),
                Call::Cons(_, _) | Call::FlatList(_) => list(children)?,
                Call::Map(_) => map(children)?,
                Call::Bounded { .. } => unreachable!("bounded nodes normalize before projection"),
            }),
            Self::Bounded(document, node) => {
                Ok(match document.kind(node).ok_or(Error::BadArg)? {
                    Kind::Small(value) => small(*value),
                    Kind::Atom(atom) => Wire::Atom(atom.clone()),
                    Kind::Float(bits) => float(*bits)?,
                    Kind::Nil => Wire::Nil,
                    Kind::BigInt { sign, limbs } => {
                        let limbs = document.limbs(*limbs).ok_or(Error::BadArg)?;
                        let mut digits = Vec::new();
                        digits
                            .try_reserve_exact(limbs.len().checked_mul(8).ok_or(Error::BadArg)?)
                            .map_err(|_| Error::RaiseAtom("system_limit"))?;
                        for limb in limbs {
                            digits.extend_from_slice(&limb.to_le_bytes());
                        }
                        while digits.last() == Some(&0) {
                            digits.pop();
                        }
                        Wire::BigInt(erly_etf::BigInt {
                            sign: if matches!(sign, NifLoadBigIntSign::Negative) {
                                erly_etf::Sign::Negative
                            } else {
                                erly_etf::Sign::Positive
                            },
                            digits,
                        })
                    }
                    Kind::Reference(reference) => Wire::Reference(reference.to_erly()),
                    Kind::Pid(pid) => Wire::Pid(pid.to_erly()),
                    Kind::Port(port) => Wire::Port(port.to_erly()),
                    Kind::Binary { bytes, bit_len } => {
                        binary(document.bytes(*bytes).ok_or(Error::BadArg)?, *bit_len)?
                    }
                    Kind::RetainedBinary(range) => binary(range.bytes(), range.bit_len())?,
                    Kind::Tuple { .. } => Wire::Tuple(children),
                    Kind::Cons => list(children)?,
                    Kind::Map { .. } => map(children)?,
                    Kind::Fun(header) => {
                        let arity = u8::try_from(header.arity).map_err(|_| Error::BadArg)?;
                        match header.kind {
                            NifLoadFunKind::External => {
                                if !children.is_empty() {
                                    return Err(Error::BadArg);
                                }
                                Wire::Export(erly_etf::Export {
                                    module: header.module.clone(),
                                    function: header.function.clone(),
                                    arity,
                                })
                            }
                            NifLoadFunKind::Local => Wire::new_fun(erly_etf::NewFun {
                                size: 0,
                                arity,
                                uniq: header.new_uniq.ok_or(Error::BadArg)?,
                                index: header.index,
                                module: header.module.clone(),
                                old_index: header.old_index,
                                old_uniq: header.old_uniq as i32,
                                pid: header.creator.as_ref().ok_or(Error::BadArg)?.to_erly(),
                                free_vars: children,
                            }),
                        }
                    }
                    Kind::NativeRecord {
                        module,
                        name,
                        is_exported,
                        field_names,
                    } => {
                        let names = document
                            .native_field_names(*field_names)
                            .ok_or(Error::BadArg)?;
                        let mut children = children.into_iter().map(Some).collect::<Vec<_>>();
                        let mut fields = Vec::new();
                        fields
                            .try_reserve_exact(names.len())
                            .map_err(|_| Error::RaiseAtom("system_limit"))?;
                        for (index, name) in names.iter().enumerate() {
                            let child = if let Some((field_indices, value_indices)) =
                                document.native_record_atom_indices(node)
                            {
                                let atom_index = field_indices.get(index).ok_or(Error::BadArg)?;
                                value_indices
                                    .iter()
                                    .position(|value| value == atom_index)
                                    .ok_or(Error::BadArg)?
                            } else {
                                index
                            };
                            fields.push((
                                name.clone(),
                                children
                                    .get_mut(child)
                                    .and_then(Option::take)
                                    .ok_or(Error::BadArg)?,
                            ));
                        }
                        Wire::native_record(erly_etf::NativeRecord {
                            module: module.clone(),
                            name: name.clone(),
                            is_exported: *is_exported,
                            fields,
                        })
                    }
                })
            }
            Self::Flat(_, _, _) => Err(Error::BadArg),
        }
    }
}

fn small(value: i64) -> Wire {
    if let Ok(value) = u8::try_from(value) {
        Wire::SmallInteger(value)
    } else if let Ok(value) = i32::try_from(value) {
        Wire::Integer(value)
    } else {
        let magnitude = value.unsigned_abs().to_le_bytes();
        let length = magnitude
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |index| index + 1);
        Wire::BigInt(erly_etf::BigInt {
            sign: if value < 0 {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits: magnitude[..length].to_vec(),
        })
    }
}

fn float(bits: u64) -> NifResult<Wire> {
    Ok(Wire::Float(
        EtfFloat::try_from(f64::from_bits(bits)).map_err(|_| Error::BadArg)?,
    ))
}

fn binary(bytes: &[u8], bit_len: u64) -> NifResult<Wire> {
    let length = usize::try_from(bit_len.div_ceil(8)).map_err(|_| Error::BadArg)?;
    let bytes = bytes.get(..length).ok_or(Error::BadArg)?.to_vec();
    Ok(if bit_len.is_multiple_of(8) {
        Wire::Binary(bytes)
    } else {
        Wire::BitBinary(BitBinary::new(bytes, (bit_len % 8) as u8).map_err(|_| Error::BadArg)?)
    })
}

fn list(mut children: Vec<Wire>) -> NifResult<Wire> {
    let tail = children.pop().ok_or(Error::BadArg)?;
    Ok(Wire::List {
        elements: children,
        tail: Box::new(tail),
    })
}

enum Value {
    Term(Wire),
    List(std::collections::VecDeque<Wire>, Box<Wire>),
}

impl Value {
    fn into_wire(self) -> Wire {
        match self {
            Self::Term(value) => value,
            Self::List(elements, tail) => Wire::List {
                elements: elements.into_iter().collect(),
                tail,
            },
        }
    }
}

fn map(children: Vec<Wire>) -> NifResult<Wire> {
    if !children.len().is_multiple_of(2) {
        return Err(Error::BadArg);
    }
    let mut pairs = Vec::new();
    pairs
        .try_reserve_exact(children.len() / 2)
        .map_err(|_| Error::RaiseAtom("system_limit"))?;
    let mut children = children.into_iter();
    while let Some(key) = children.next() {
        pairs.push((key, children.next().ok_or(Error::BadArg)?));
    }
    Ok(Wire::Map(pairs))
}

/// Project the immutable call document without recursively walking call depth.
fn wire_document(
    document: &Call,
) -> NifResult<(Wire, Vec<(&dreamvm_term::Ref, &dreamvm_term::MagicPayload)>)> {
    let source = HashSource::new(document)?;
    let mut saves = Vec::new();
    enum Work<'a> {
        Visit(Node<'a>),
        Finish(Node<'a>, usize),
    }
    let mut work = vec![Work::Visit(Node::Call(document))];
    let mut values: Vec<Value> = Vec::new();
    while let Some(step) = work.pop() {
        match step {
            Work::Visit(node) => {
                if let Node::Call(Call::MagicReference { identity, payload }) = node.normalize() {
                    saves
                        .try_reserve(1)
                        .map_err(|_| Error::RaiseAtom("system_limit"))?;
                    saves.push((identity, payload));
                }
                let count = source.children(node)?;
                work.try_reserve(count.checked_add(1).ok_or(Error::BadArg)?)
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                work.push(Work::Finish(node, count));
                for index in (0..count).rev() {
                    work.push(Work::Visit(source.child(node, index).ok_or(Error::BadArg)?));
                }
            }
            Work::Finish(node, count) => {
                let start = values.len().checked_sub(count).ok_or(Error::BadArg)?;
                let mut children = values.split_off(start);
                let is_list = match node.normalize() {
                    Node::Call(Call::Cons(_, _) | Call::FlatList(_)) => true,
                    Node::Bounded(document, id) => matches!(document.kind(id), Some(Kind::Cons)),
                    _ => false,
                };
                let value = if is_list {
                    let tail = children.pop().ok_or(Error::BadArg)?;
                    let (mut elements, tail) = match tail {
                        Value::List(elements, tail) => (elements, tail),
                        Value::Term(tail) => (std::collections::VecDeque::new(), Box::new(tail)),
                    };
                    elements
                        .try_reserve(children.len())
                        .map_err(|_| Error::RaiseAtom("system_limit"))?;
                    for child in children.into_iter().rev() {
                        elements.push_front(child.into_wire());
                    }
                    Value::List(elements, tail)
                } else {
                    Value::Term(node.finish(children.into_iter().map(Value::into_wire).collect())?)
                };
                values
                    .try_reserve(1)
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                values.push(value);
            }
        }
    }
    if values.len() != 1 {
        return Err(Error::BadArg);
    }
    values
        .pop()
        .map(|value| (value.into_wire(), saves))
        .ok_or(Error::BadArg)
}

pub(crate) fn encode_document(document: &Call) -> NifResult<Vec<u8>> {
    let (wire, saves) = wire_document(document)?;
    let encoded = erly_etf::encode_with_prefix(&wire);
    // Publish only weak same-VM recovery edges after complete wire validation,
    // before the independently owned ETF bytes become observable to the caller.
    for (identity, payload) in saves {
        payload
            .save_reference(identity)
            .map_err(|_| Error::BadArg)?;
    }
    Ok(encoded)
}

pub(crate) fn phash2_document(document: &Call) -> NifResult<u32> {
    // enif_hash(ERL_NIF_PHASH2) is the low 27 bits of make_hash2 and ignores salt.
    erly_term_hash::phash2(&HashSource::new(document)?).map_err(|_| Error::BadArg)
}

struct HashSource<'a> {
    root: &'a Call,
    maps: Vec<(Node<'a>, Vec<(Node<'a>, Node<'a>)>)>,
}

impl<'a> HashSource<'a> {
    fn new(root: &'a Call) -> NifResult<Self> {
        let mut source = Self {
            root,
            maps: Vec::new(),
        };
        let mut work = vec![Node::Call(root)];
        while let Some(node) = work.pop() {
            let node = node.normalize();
            let is_map = match node {
                Node::Call(Call::Map(_)) => true,
                Node::Bounded(document, id) => matches!(document.kind(id), Some(Kind::Map { .. })),
                _ => false,
            };
            if is_map {
                if source.pairs(node).is_some() {
                    continue;
                }
                let count = node.children()? / 2;
                let mut pairs = Vec::new();
                pairs
                    .try_reserve_exact(count)
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                for index in 0..count {
                    pairs.push((
                        node.child(index * 2).ok_or(Error::BadArg)?,
                        node.child(index * 2 + 1).ok_or(Error::BadArg)?,
                    ));
                }
                // Match the semantic document's stable last-value map rule.
                pairs.sort_by(|left, right| semantic_call(left.0).cmp(&semantic_call(right.0)));
                pairs.dedup_by(|right, left| {
                    if semantic_call(left.0) == semantic_call(right.0) {
                        *left = *right;
                        true
                    } else {
                        false
                    }
                });
                source
                    .maps
                    .try_reserve(1)
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                source.maps.push((node, pairs));
            }
            let count = source.children(node)?;
            work.try_reserve(count)
                .map_err(|_| Error::RaiseAtom("system_limit"))?;
            for index in (0..count).rev() {
                work.push(source.child(node, index).ok_or(Error::BadArg)?);
            }
        }
        Ok(source)
    }

    fn pairs(&self, node: Node<'a>) -> Option<&[(Node<'a>, Node<'a>)]> {
        self.maps
            .iter()
            .find(
                |(candidate, _)| match (candidate.normalize(), node.normalize()) {
                    (Node::Call(left), Node::Call(right)) => std::ptr::eq(left, right),
                    (Node::Bounded(left, left_id), Node::Bounded(right, right_id)) => {
                        std::ptr::eq(left.as_ref(), right.as_ref()) && left_id == right_id
                    }
                    _ => false,
                },
            )
            .map(|(_, pairs)| pairs.as_slice())
    }

    fn children(&self, node: Node<'a>) -> NifResult<usize> {
        match self.pairs(node) {
            Some(pairs) => pairs.len().checked_mul(2).ok_or(Error::BadArg),
            None => node.children(),
        }
    }

    fn child(&self, node: Node<'a>, index: usize) -> Option<Node<'a>> {
        if let Some(pairs) = self.pairs(node) {
            let (key, value) = pairs.get(index / 2)?;
            Some(if index.is_multiple_of(2) {
                *key
            } else {
                *value
            })
        } else {
            node.child(index)
        }
    }
}

fn semantic_call(node: Node<'_>) -> std::borrow::Cow<'_, Call> {
    match node.normalize() {
        Node::Call(call) => std::borrow::Cow::Borrowed(call),
        Node::Bounded(document, node) => std::borrow::Cow::Owned(Call::Bounded {
            document: std::sync::Arc::clone(document),
            node,
        }),
        Node::Flat(_, _, _) => unreachable!("map keys are complete document nodes"),
    }
}

fn hash_invalid() -> erly_term_hash::HashError {
    erly_term_hash::HashError::InvalidSource {
        detail: "validated call document projection changed",
    }
}

impl<'a> erly_term_hash::TermSource<'a> for HashSource<'a> {
    type Node = Node<'a>;

    fn root(&'a self) -> Self::Node {
        Node::Call(self.root)
    }

    fn view(
        &'a self,
        node: Self::Node,
    ) -> Result<erly_term_hash::TermView<'a, Self::Node>, erly_term_hash::HashError> {
        use erly_term_hash::{BigInteger, BitString, RecordValueOrder, TermView as View};
        use std::borrow::Cow;
        let binary = |bytes: &'a [u8],
                      bit_len: u64|
         -> Result<View<'a, Node<'a>>, erly_term_hash::HashError> {
            Ok(View::BitString(BitString {
                bytes: Cow::Borrowed(bytes),
                bit_len: usize::try_from(bit_len).map_err(|_| hash_invalid())?,
            }))
        };
        Ok(match node.normalize() {
            Node::Call(value) => match value {
                Call::Integer(value) => {
                    if let Some(value) = value.to_i64() {
                        View::Integer(value)
                    } else {
                        let (_, magnitude) = value.to_bytes_le();
                        View::BigInteger(BigInteger {
                            negative: value.is_negative(),
                            magnitude_le: Cow::Owned(magnitude),
                        })
                    }
                }
                Call::Atom(atom) => View::Atom(atom.as_str().as_bytes()),
                Call::Float(bits) => View::Float(f64::from_bits(*bits)),
                Call::Binary(bytes) => View::Binary(bytes),
                Call::RetainedBinary(range) => binary(range.bytes(), range.bit_len())?,
                Call::NativeResourceBinary(lease) => View::Binary(lease.as_slice()),
                Call::Pid(pid) => View::Pid(pid.to_erly().id()),
                Call::Port(port) => View::Port(port.to_erly().id()),
                Call::Reference(reference) => {
                    View::Reference(*reference.to_erly().ids().first().ok_or_else(hash_invalid)?)
                }
                Call::MagicReference { identity, .. } => {
                    View::Reference(*identity.to_erly().ids().first().ok_or_else(hash_invalid)?)
                }
                Call::Nil => View::Nil,
                Call::Tuple(fields) => View::Tuple {
                    arity: fields.len(),
                },
                Call::Cons(head, tail) => View::Cons {
                    head: Node::Call(head),
                    tail: Node::Call(tail),
                },
                Call::FlatList(list) => {
                    return self.view(Node::Flat(list.remaining_heads(), 0, list.final_tail()));
                }
                Call::Map(_) => View::Map {
                    size: self.pairs(node).ok_or_else(hash_invalid)?.len(),
                },
                Call::Bounded { .. } => unreachable!("bounded nodes normalize before hashing"),
            },
            Node::Bounded(document, id) => match document.kind(id).ok_or_else(hash_invalid)? {
                Kind::Small(value) => View::Integer(*value),
                Kind::Atom(atom) => View::Atom(atom.as_str().as_bytes()),
                Kind::Nil => View::Nil,
                Kind::Float(bits) => View::Float(f64::from_bits(*bits)),
                Kind::BigInt { sign, limbs } => {
                    let mut magnitude = Vec::new();
                    for limb in document.limbs(*limbs).ok_or_else(hash_invalid)? {
                        magnitude.extend_from_slice(&limb.to_le_bytes());
                    }
                    View::BigInteger(BigInteger {
                        negative: matches!(sign, NifLoadBigIntSign::Negative),
                        magnitude_le: Cow::Owned(magnitude),
                    })
                }
                Kind::Reference(reference) => {
                    View::Reference(*reference.to_erly().ids().first().ok_or_else(hash_invalid)?)
                }
                Kind::Pid(pid) => View::Pid(pid.to_erly().id()),
                Kind::Port(port) => View::Port(port.to_erly().id()),
                Kind::Binary { bytes, bit_len } => {
                    binary(document.bytes(*bytes).ok_or_else(hash_invalid)?, *bit_len)?
                }
                Kind::RetainedBinary(range) => binary(range.bytes(), range.bit_len())?,
                Kind::Tuple { arity } => View::Tuple { arity: *arity },
                Kind::Cons => View::Cons {
                    head: node.child(0).ok_or_else(hash_invalid)?,
                    tail: node.child(1).ok_or_else(hash_invalid)?,
                },
                Kind::Map { .. } => View::Map {
                    size: self.pairs(node).ok_or_else(hash_invalid)?.len(),
                },
                Kind::Fun(header) => match header.kind {
                    NifLoadFunKind::External => View::ExternalFun {
                        module: header.module.as_str().as_bytes(),
                        function: header.function.as_str().as_bytes(),
                        arity: header.arity,
                    },
                    NifLoadFunKind::Local => View::LocalFun {
                        module: header.module.as_str().as_bytes(),
                        index: header.index,
                        old_uniq: header.old_uniq,
                        env_len: header.env_len,
                    },
                },
                Kind::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                } => View::NativeRecord {
                    module: module.as_str().as_bytes(),
                    name: name.as_str().as_bytes(),
                    exported: *is_exported,
                    field_count: document
                        .native_field_names(*field_names)
                        .ok_or_else(hash_invalid)?
                        .len(),
                    value_order: if document.native_record_atom_indices(id).is_some() {
                        RecordValueOrder::AtomTableIndex
                    } else {
                        RecordValueOrder::Definition
                    },
                },
            },
            Node::Flat(heads, index, tail) => {
                let Some(head) = heads.get(index) else {
                    return self.view(Node::Call(tail));
                };
                View::Cons {
                    head: Node::Call(head),
                    tail: Node::Flat(heads, index + 1, tail),
                }
            }
        })
    }

    fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        node.child(index)
    }

    fn map_pair(&'a self, node: Self::Node, index: usize) -> Option<(Self::Node, Self::Node)> {
        let index = index.checked_mul(2)?;
        Some((
            self.child(node, index)?,
            self.child(node, index.checked_add(1)?)?,
        ))
    }

    fn fun_environment(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        node.child(index)
    }

    fn record_field(
        &'a self,
        node: Self::Node,
        index: usize,
    ) -> Option<erly_term_hash::RecordField<'a, Self::Node>> {
        let Node::Bounded(document, id) = node.normalize() else {
            return None;
        };
        let Kind::NativeRecord { field_names, .. } = document.kind(id)? else {
            return None;
        };
        let name = document.native_field_names(*field_names)?.get(index)?;
        let (atom_table_index, child) =
            if let Some((field_indices, value_indices)) = document.native_record_atom_indices(id) {
                let atom_index = *field_indices.get(index)?;
                (
                    Some(atom_index),
                    value_indices
                        .iter()
                        .position(|value| *value == atom_index)?,
                )
            } else {
                (None, index)
            };
        Some(erly_term_hash::RecordField {
            name: name.as_str().as_bytes(),
            atom_table_index,
            value: node.child(child)?,
        })
    }
}
