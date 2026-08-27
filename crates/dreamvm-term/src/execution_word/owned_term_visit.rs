//! Consuming semantic projection for one immutable owned term.

use std::sync::Arc;

use erly_symbols::Atom;

use crate::vm_identity::LocalIdentityMaterialization;
use crate::{FunKind, MagicReferenceSaveError, Pid, Port, Ref};

use super::fragment_lifecycle::{B5ExternalIdentityHandoff, OwnedTermStorage, SharedFragmentRoot};
use super::persistent_map::PersistentMapPairRoot;
use super::persistent_map_store::PersistentMapStore;
use super::structural_fragment::{FragmentBigIntSign, FragmentObjectShape, ResolvedFragmentRoot};
use super::{DecodedFragmentStorageWord, FragmentStorageWord, OwnedTerm, PortableImmediate};

/// One serialization-complete semantic event from a consumed [`OwnedTerm`].
///
/// Events carry values and container metadata only. They never expose an
/// execution word, Fragment coordinate, manifest, RegionSet owner, or retained
/// storage capability.
#[doc(hidden)]
pub enum OwnedTermVisitEvent {
    /// Canonical signed i61 integer.
    Small(i64),
    /// Canonical atom identity.
    Atom(Atom),
    /// Empty list.
    Nil,
    /// Canonical finite float.
    Float(f64),
    /// Signed-magnitude bignum in little-endian 64-bit limbs.
    BigInt {
        /// Magnitude sign.
        sign: FragmentBigIntSign,
        /// Least-significant limb first.
        limbs: Box<[u64]>,
    },
    /// Exact reference identity.
    Reference(Ref),
    /// Exact port identity.
    Port(Port),
    /// Exact process identity.
    Pid(Pid),
    /// Canonical binary or partial-bitstring value.
    Binary {
        /// Canonical bytes, with unused tail bits cleared.
        bytes: Vec<u8>,
        /// Zero for a whole-byte binary, otherwise `1..=7` significant bits
        /// in the final byte.
        tail_bits: u8,
    },
    /// Begin one tuple container.
    BeginTuple {
        /// Exact field count.
        arity: usize,
    },
    /// Begin one cons cell. Exactly two child values follow.
    BeginCons,
    /// Begin one map in canonical BEAM key order.
    BeginMap {
        /// Exact key/value pair count.
        pair_count: usize,
    },
    /// Begin one fun environment.
    BeginFun(OwnedTermFunHeader),
    /// Begin one native-record value sequence.
    BeginNativeRecord(OwnedTermNativeRecordHeader),
    /// End the most recently begun container.
    End,
}

/// Complete semantic metadata for one owned fun.
#[doc(hidden)]
pub struct OwnedTermFunHeader {
    /// Local closure or external export.
    pub kind: FunKind,
    /// Defining module.
    pub module: Atom,
    /// Function name retained by the VM representation.
    pub function: Atom,
    /// Declared arity.
    pub arity: u32,
    /// Loader-local label.
    pub fun_label: u32,
    /// ETF fun index.
    pub index: u32,
    /// Legacy fun index.
    pub old_index: i32,
    /// Legacy uniq value.
    pub old_uniq: u32,
    /// OTP MD5 uniq for a local closure.
    pub new_uniq: Option<[u8; 16]>,
    /// Creator for a local closure.
    pub creator: Option<Pid>,
    /// Exact environment value count.
    pub env_len: usize,
}

/// Complete semantic metadata for one owned native record.
#[doc(hidden)]
pub struct OwnedTermNativeRecordHeader {
    /// Defining module.
    pub module: Atom,
    /// Record name.
    pub name: Atom,
    /// Whether the record is exported.
    pub is_exported: bool,
    /// Definition-order field names.
    pub field_names: Box<[Atom]>,
}

/// Destination-owned consumer of one closed semantic event stream.
#[doc(hidden)]
pub trait OwnedTermVisitor {
    /// Consumer-specific failure.
    type Error;

    /// Consume one event before the source advances.
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error>;
}

/// Why one consumed owned term could not produce a complete semantic stream.
#[doc(hidden)]
pub enum OwnedTermVisitFailure<VisitorError> {
    /// Visitor-selected failure.
    Visitor(VisitorError),
    /// Transient semantic workspace could not be reserved.
    Storage,
    /// The retained immutable graph failed its sealed projection contract.
    Projection,
    /// A Rust resource has no portable BEAM representation.
    Resource,
    /// An internal-only term family reached an owned public value.
    PrivateTerm,
    /// A MagicRef could not publish its weak recovery association.
    MagicReferenceSave(MagicReferenceSaveError),
}

enum PortableNode {
    Inline(PortableImmediate),
    Fragment {
        owner: SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
    },
    Store(Arc<PersistentMapStore>),
}

enum VisitWork {
    Node(PortableNode),
    End,
}

fn projection<VisitorError>(_: impl Sized) -> OwnedTermVisitFailure<VisitorError> {
    OwnedTermVisitFailure::Projection
}

fn emit<V: OwnedTermVisitor>(
    visitor: &mut V,
    event: OwnedTermVisitEvent,
) -> Result<(), OwnedTermVisitFailure<V::Error>> {
    visitor.visit(event).map_err(OwnedTermVisitFailure::Visitor)
}

fn inline_event(value: PortableImmediate) -> OwnedTermVisitEvent {
    if let Some(small) = value.as_small() {
        OwnedTermVisitEvent::Small(small)
    } else if let Some(atom) = value.as_atom() {
        OwnedTermVisitEvent::Atom(atom.clone())
    } else {
        debug_assert!(value.is_nil());
        OwnedTermVisitEvent::Nil
    }
}

fn node_from_word<VisitorError>(
    owner: &SharedFragmentRoot,
    backing: &super::FragmentBackingV1,
    word: FragmentStorageWord,
) -> Result<PortableNode, OwnedTermVisitFailure<VisitorError>> {
    match word.decode().map_err(projection)? {
        DecodedFragmentStorageWord::Small(value) => PortableImmediate::small(value)
            .map(PortableNode::Inline)
            .map_err(projection),
        DecodedFragmentStorageWord::Atom(index) => {
            let atom = crate::atom_registry::resolve(index)
                .ok_or(OwnedTermVisitFailure::Projection)?
                .atom_index()
                .atom()
                .clone();
            Ok(PortableNode::Inline(PortableImmediate::atom(atom)))
        }
        DecodedFragmentStorageWord::Nil => Ok(PortableNode::Inline(PortableImmediate::nil())),
        DecodedFragmentStorageWord::Local(reference) => {
            let resolved = backing.resolve_reference(reference).map_err(projection)?;
            Ok(PortableNode::Fragment {
                owner: owner.clone(),
                resolved,
            })
        }
        DecodedFragmentStorageWord::Header(_) => Err(OwnedTermVisitFailure::Projection),
    }
}

fn map_pair_node<VisitorError>(
    root: PersistentMapPairRoot,
) -> Result<PortableNode, OwnedTermVisitFailure<VisitorError>> {
    Ok(match root {
        PersistentMapPairRoot::Inline(value) => PortableNode::Inline(value),
        PersistentMapPairRoot::Fragment(root) => {
            let resolved = root.resolve().map_err(projection)?;
            PortableNode::Fragment {
                owner: root,
                resolved,
            }
        }
        PersistentMapPairRoot::NestedMap(edge) => PortableNode::Store(edge.into_map_pair_store()),
    })
}

fn binary_bytes<VisitorError>(
    view: super::fragment_lifecycle::JoinedFragmentBinarySemanticView<'_>,
) -> Result<(Vec<u8>, u8), OwnedTermVisitFailure<VisitorError>> {
    let bit_len = view.bit_len();
    let byte_len =
        usize::try_from(bit_len.div_ceil(8)).map_err(|_| OwnedTermVisitFailure::Storage)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len)
        .map_err(|_| OwnedTermVisitFailure::Storage)?;
    bytes.resize(byte_len, 0);
    let mut start = 0_u64;
    while start < bit_len {
        let (bits, width) = view
            .chunk_bits(start)
            .ok_or(OwnedTermVisitFailure::Projection)?;
        let chunk = bits.to_be_bytes();
        let count = usize::from(width).div_ceil(8);
        let offset = usize::try_from(start / 8).map_err(|_| OwnedTermVisitFailure::Storage)?;
        bytes
            .get_mut(offset..offset + count)
            .ok_or(OwnedTermVisitFailure::Projection)?
            .copy_from_slice(&chunk[..count]);
        start = start
            .checked_add(u64::from(width))
            .ok_or(OwnedTermVisitFailure::Projection)?;
    }
    let tail_bits = u8::try_from(bit_len % 8).expect("the remainder is below eight");
    Ok((bytes, tail_bits))
}

impl OwnedTerm {
    /// Consume this immutable owner through one serialization-complete visitor.
    ///
    /// The visitor receives only semantic values and balanced container events.
    /// Every source owner retires when this method returns, including visitor
    /// and projection failures.
    ///
    /// # Errors
    ///
    /// Returns the visitor's exact failure, a typed storage or sealed-projection
    /// rejection, the nonportable Resource family, or a MagicRef publication
    /// failure. Internal-only families cannot enter a valid owned value.
    pub fn visit_consuming<V: OwnedTermVisitor>(
        self,
        visitor: &mut V,
    ) -> Result<(), OwnedTermVisitFailure<V::Error>> {
        let first = match self.storage {
            OwnedTermStorage::Inline(value) => PortableNode::Inline(value),
            OwnedTermStorage::FragmentRoot(root) => {
                let resolved = root.resolve().map_err(projection)?;
                PortableNode::Fragment {
                    owner: root,
                    resolved,
                }
            }
        };
        let mut work = Vec::new();
        work.try_reserve(32)
            .map_err(|_| OwnedTermVisitFailure::Storage)?;
        work.push(VisitWork::Node(first));

        while let Some(next) = work.pop() {
            match next {
                VisitWork::End => emit(visitor, OwnedTermVisitEvent::End)?,
                VisitWork::Node(PortableNode::Inline(value)) => {
                    emit(visitor, inline_event(value))?;
                }
                VisitWork::Node(PortableNode::Store(store)) => {
                    let pairs = store
                        .materialize_portable_pairs()
                        .map_err(|_| OwnedTermVisitFailure::Projection)?;
                    emit(
                        visitor,
                        OwnedTermVisitEvent::BeginMap {
                            pair_count: pairs.len(),
                        },
                    )?;
                    work.push(VisitWork::End);
                    for (key, value) in pairs.into_iter().rev() {
                        work.push(VisitWork::Node(map_pair_node(value)?));
                        work.push(VisitWork::Node(map_pair_node(key)?));
                    }
                }
                VisitWork::Node(PortableNode::Fragment { owner, resolved }) => {
                    let (backing, _) = owner.projection().map_err(projection)?;
                    match resolved.shape() {
                        FragmentObjectShape::Tuple => {
                            let fields = backing.object_fields(resolved).map_err(projection)?;
                            emit(
                                visitor,
                                OwnedTermVisitEvent::BeginTuple {
                                    arity: fields.len(),
                                },
                            )?;
                            work.push(VisitWork::End);
                            for word in fields.iter().copied().rev() {
                                work.push(VisitWork::Node(node_from_word(&owner, backing, word)?));
                            }
                        }
                        FragmentObjectShape::Cons => {
                            let fields = backing.object_fields(resolved).map_err(projection)?;
                            let [head, tail] = fields else {
                                return Err(OwnedTermVisitFailure::Projection);
                            };
                            emit(visitor, OwnedTermVisitEvent::BeginCons)?;
                            work.push(VisitWork::End);
                            work.push(VisitWork::Node(node_from_word(&owner, backing, *tail)?));
                            work.push(VisitWork::Node(node_from_word(&owner, backing, *head)?));
                        }
                        FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                            match backing.numeric_projection(resolved).map_err(projection)? {
                                super::structural_fragment::FragmentNumericProjection::FloatBits(
                                    bits,
                                ) => emit(
                                    visitor,
                                    OwnedTermVisitEvent::Float(f64::from_bits(bits)),
                                )?,
                                super::structural_fragment::FragmentNumericProjection::BigInt {
                                    sign,
                                    limbs,
                                } => {
                                    let mut copied = Vec::new();
                                    copied
                                        .try_reserve_exact(limbs.len())
                                        .map_err(|_| OwnedTermVisitFailure::Storage)?;
                                    copied.extend(limbs.iter());
                                    emit(
                                        visitor,
                                        OwnedTermVisitEvent::BigInt {
                                            sign,
                                            limbs: copied.into_boxed_slice(),
                                        },
                                    )?;
                                }
                            }
                        }
                        shape @ (FragmentObjectShape::Ref
                        | FragmentObjectShape::Port
                        | FragmentObjectShape::Pid) => {
                            let identity = if let Some(external) = owner
                                .clone_external_identity_for_portable(resolved)
                                .map_err(projection)?
                            {
                                match external {
                                    B5ExternalIdentityHandoff::Ref(value) => {
                                        OwnedTermVisitEvent::Reference(value)
                                    }
                                    B5ExternalIdentityHandoff::Port(value) => {
                                        OwnedTermVisitEvent::Port(value)
                                    }
                                    B5ExternalIdentityHandoff::Pid(value) => {
                                        OwnedTermVisitEvent::Pid(value)
                                    }
                                }
                            } else {
                                match backing
                                    .identity_projection(resolved)
                                    .map_err(projection)?
                                    .materialize(owner.vm())
                                {
                                    LocalIdentityMaterialization::Ref(value) => {
                                        OwnedTermVisitEvent::Reference(value)
                                    }
                                    LocalIdentityMaterialization::Port(value) => {
                                        OwnedTermVisitEvent::Port(value)
                                    }
                                    LocalIdentityMaterialization::Pid(value) => {
                                        OwnedTermVisitEvent::Pid(value)
                                    }
                                }
                            };
                            let correct = matches!(
                                (&identity, shape),
                                (OwnedTermVisitEvent::Reference(_), FragmentObjectShape::Ref)
                                    | (OwnedTermVisitEvent::Port(_), FragmentObjectShape::Port)
                                    | (OwnedTermVisitEvent::Pid(_), FragmentObjectShape::Pid)
                            );
                            if !correct {
                                return Err(OwnedTermVisitFailure::Projection);
                            }
                            emit(visitor, identity)?;
                        }
                        FragmentObjectShape::MagicRef => {
                            let magic = owner
                                .joined_magic_projection(resolved)
                                .map_err(projection)?;
                            magic
                                .payload
                                .save_reference(magic.identity)
                                .map_err(OwnedTermVisitFailure::MagicReferenceSave)?;
                            emit(
                                visitor,
                                OwnedTermVisitEvent::Reference(magic.identity.clone()),
                            )?;
                        }
                        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                            let view = owner
                                .joined_binary_semantic_view(resolved)
                                .map_err(projection)?;
                            let (bytes, tail_bits) = binary_bytes(view)?;
                            emit(visitor, OwnedTermVisitEvent::Binary { bytes, tail_bits })?;
                        }
                        FragmentObjectShape::Fun => {
                            let fun = backing.fun_projection(resolved).map_err(projection)?;
                            let creator = fun
                                .creator
                                .map(|payload| match payload.materialize(owner.vm()) {
                                    LocalIdentityMaterialization::Pid(pid) => Ok(pid),
                                    LocalIdentityMaterialization::Ref(_)
                                    | LocalIdentityMaterialization::Port(_) => {
                                        Err(OwnedTermVisitFailure::Projection)
                                    }
                                })
                                .transpose()?;
                            emit(
                                visitor,
                                OwnedTermVisitEvent::BeginFun(OwnedTermFunHeader {
                                    kind: fun.kind,
                                    module: fun.module.atom().clone(),
                                    function: fun.function.atom().clone(),
                                    arity: fun.arity,
                                    fun_label: fun.fun_label,
                                    index: fun.index,
                                    old_index: fun.old_index,
                                    old_uniq: fun.old_uniq,
                                    new_uniq: fun.new_uniq,
                                    creator,
                                    env_len: fun.env.len(),
                                }),
                            )?;
                            work.push(VisitWork::End);
                            for word in fun.env.iter().copied().rev() {
                                work.push(VisitWork::Node(node_from_word(&owner, backing, word)?));
                            }
                        }
                        FragmentObjectShape::NativeRecord => {
                            let record = backing
                                .native_record_projection(resolved)
                                .map_err(projection)?;
                            let mut field_names = Vec::new();
                            field_names
                                .try_reserve_exact(record.field_count())
                                .map_err(|_| OwnedTermVisitFailure::Storage)?;
                            for index in 0..record.field_count() {
                                field_names.push(
                                    record
                                        .field_name(index)
                                        .ok_or(OwnedTermVisitFailure::Projection)?
                                        .atom()
                                        .clone(),
                                );
                            }
                            emit(
                                visitor,
                                OwnedTermVisitEvent::BeginNativeRecord(
                                    OwnedTermNativeRecordHeader {
                                        module: record.module.atom().clone(),
                                        name: record.name.atom().clone(),
                                        is_exported: record.is_exported,
                                        field_names: field_names.into_boxed_slice(),
                                    },
                                ),
                            )?;
                            work.push(VisitWork::End);
                            for word in record.values.iter().copied().rev() {
                                work.push(VisitWork::Node(node_from_word(&owner, backing, word)?));
                            }
                        }
                        FragmentObjectShape::FlatMap => {
                            let map = backing
                                .structural_map_projection(resolved)
                                .map_err(projection)?;
                            emit(
                                visitor,
                                OwnedTermVisitEvent::BeginMap {
                                    pair_count: map.pair_count(),
                                },
                            )?;
                            work.push(VisitWork::End);
                            for index in (0..map.pair_count()).rev() {
                                let (key, value) =
                                    map.pair(index).ok_or(OwnedTermVisitFailure::Projection)?;
                                work.push(VisitWork::Node(node_from_word(&owner, backing, value)?));
                                work.push(VisitWork::Node(node_from_word(&owner, backing, key)?));
                            }
                        }
                        FragmentObjectShape::HamtMap => {
                            if let Some(store) = owner
                                .clone_persistent_map_for_portable(resolved)
                                .map_err(projection)?
                            {
                                work.push(VisitWork::Node(PortableNode::Store(store)));
                            } else {
                                let map = backing
                                    .structural_map_projection(resolved)
                                    .map_err(projection)?;
                                emit(
                                    visitor,
                                    OwnedTermVisitEvent::BeginMap {
                                        pair_count: map.pair_count(),
                                    },
                                )?;
                                work.push(VisitWork::End);
                                for index in (0..map.pair_count()).rev() {
                                    let (key, value) =
                                        map.pair(index).ok_or(OwnedTermVisitFailure::Projection)?;
                                    work.push(VisitWork::Node(node_from_word(
                                        &owner, backing, value,
                                    )?));
                                    work.push(VisitWork::Node(node_from_word(
                                        &owner, backing, key,
                                    )?));
                                }
                            }
                        }
                        FragmentObjectShape::Resource => {
                            return Err(OwnedTermVisitFailure::Resource);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct ImmediateVisitor {
        small: Option<i64>,
        atom: Option<Atom>,
        nil: bool,
    }

    impl OwnedTermVisitor for ImmediateVisitor {
        type Error = &'static str;

        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
            match event {
                OwnedTermVisitEvent::Small(value) => self.small = Some(value),
                OwnedTermVisitEvent::Atom(atom) => self.atom = Some(atom),
                OwnedTermVisitEvent::Nil => self.nil = true,
                _ => return Err("unexpected compound event"),
            }
            Ok(())
        }
    }

    #[test]
    fn consuming_visitor_projects_every_portable_immediate() {
        let mut small = ImmediateVisitor::default();
        OwnedTerm::portable_small(-37)
            .unwrap()
            .visit_consuming(&mut small)
            .unwrap_or_else(|_| panic!("a selected small must visit"));
        assert_eq!(small.small, Some(-37));

        let expected = Atom::known("normal");
        let mut atom = ImmediateVisitor::default();
        OwnedTerm::portable_atom(expected.clone())
            .visit_consuming(&mut atom)
            .unwrap_or_else(|_| panic!("a portable atom must visit"));
        assert_eq!(atom.atom, Some(expected));

        let mut nil = ImmediateVisitor::default();
        OwnedTerm::portable_nil()
            .visit_consuming(&mut nil)
            .unwrap_or_else(|_| panic!("nil must visit"));
        assert!(nil.nil);
    }

    #[test]
    fn consuming_visitor_propagates_the_first_destination_failure() {
        struct Reject;

        impl OwnedTermVisitor for Reject {
            type Error = u8;

            fn visit(&mut self, _: OwnedTermVisitEvent) -> Result<(), Self::Error> {
                Err(19)
            }
        }

        let failure = OwnedTerm::portable_nil().visit_consuming(&mut Reject);
        assert!(matches!(failure, Err(OwnedTermVisitFailure::Visitor(19))));
    }
}
