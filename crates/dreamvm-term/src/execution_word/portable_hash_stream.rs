//! Canonical event adapter for resident portable hashing.

use erly_term_hash::{PortableHashEvent, PortableHashEventRejection, PortableHashStream};

use crate::FunKind;

use super::{FragmentBigIntSign, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor};

pub(super) struct PortableHashVisitor<'hash> {
    pub(super) hash: &'hash mut PortableHashStream,
}

impl OwnedTermBoundedVisitor for PortableHashVisitor<'_> {
    type Error = PortableHashEventRejection;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::Resource => Err(PortableHashEventRejection::Hash(
                erly_term_hash::HashError::UnsupportedTerm { kind: "resource" },
            )),
            OwnedTermBoundedVisitEvent::Small(value) => {
                self.hash.accept(PortableHashEvent::Integer(value))
            }
            OwnedTermBoundedVisitEvent::Atom(atom) => {
                self.hash.accept(PortableHashEvent::Atom(atom.as_bytes()))
            }
            OwnedTermBoundedVisitEvent::Nil => self.hash.accept(PortableHashEvent::Nil),
            OwnedTermBoundedVisitEvent::Float(value) => {
                self.hash.accept(PortableHashEvent::Float(value))
            }
            OwnedTermBoundedVisitEvent::BeginBigInt { sign, limb_count } => {
                self.hash.accept(PortableHashEvent::BeginBigInteger {
                    negative: sign == FragmentBigIntSign::Negative,
                    limb_count,
                })
            }
            OwnedTermBoundedVisitEvent::BigIntLimb(limb) => {
                self.hash.accept(PortableHashEvent::BigIntegerLimb(limb))
            }
            OwnedTermBoundedVisitEvent::EndBigInt => {
                self.hash.accept(PortableHashEvent::EndBigInteger)
            }
            OwnedTermBoundedVisitEvent::Reference(reference) => self.hash.accept(
                PortableHashEvent::Reference(reference.ids().first().copied().unwrap_or(0)),
            ),
            OwnedTermBoundedVisitEvent::Port(port) => {
                self.hash.accept(PortableHashEvent::Port(port.id()))
            }
            OwnedTermBoundedVisitEvent::Pid(pid) => {
                self.hash.accept(PortableHashEvent::Pid(pid.id()))
            }
            OwnedTermBoundedVisitEvent::BeginBinary { bit_len, .. } => self
                .hash
                .accept(PortableHashEvent::BeginBitString { bit_len }),
            OwnedTermBoundedVisitEvent::BinaryChunk { bits, width } => self
                .hash
                .accept(PortableHashEvent::BitStringChunk { bits, width }),
            OwnedTermBoundedVisitEvent::EndBinary => {
                self.hash.accept(PortableHashEvent::EndBitString)
            }
            OwnedTermBoundedVisitEvent::BeginTuple { arity } => {
                self.hash.accept(PortableHashEvent::BeginTuple { arity })
            }
            OwnedTermBoundedVisitEvent::BeginCons => self.hash.accept(PortableHashEvent::BeginCons),
            OwnedTermBoundedVisitEvent::BeginMap { pair_count } => {
                self.hash.accept(PortableHashEvent::BeginMap { pair_count })
            }
            OwnedTermBoundedVisitEvent::BeginFun(fun) => match fun.kind {
                FunKind::Local => self.hash.accept(PortableHashEvent::BeginLocalFun {
                    module: fun.module.as_bytes(),
                    index: fun.index,
                    old_uniq: fun.old_uniq,
                    env_len: fun.env_len,
                }),
                FunKind::External => self.hash.accept(PortableHashEvent::BeginExternalFun {
                    module: fun.module.as_bytes(),
                    function: fun.function.as_bytes(),
                    arity: fun.arity,
                }),
            },
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => self.hash.accept(PortableHashEvent::BeginNativeRecord {
                module: module.as_bytes(),
                name: name.as_bytes(),
                exported: is_exported,
                field_count,
            }),
            OwnedTermBoundedVisitEvent::NativeRecordField {
                atom,
                atom_table_index,
            } => self.hash.accept(PortableHashEvent::NativeRecordField {
                name: atom.as_bytes(),
                atom_table_index,
            }),
            OwnedTermBoundedVisitEvent::NativeRecordValue { atom_table_index } => self
                .hash
                .accept(PortableHashEvent::NativeRecordValue { atom_table_index }),
            OwnedTermBoundedVisitEvent::End => self.hash.accept(PortableHashEvent::End),
        }
    }
}
