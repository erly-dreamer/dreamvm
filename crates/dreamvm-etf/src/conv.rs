//! Convert selected immutable term ownership into the generic ETF tree.

use std::collections::VecDeque;

use dreamvm_term::{
    FragmentBigIntSign, FunKind, OwnedTerm, OwnedTermFunHeader, OwnedTermNativeRecordHeader,
    OwnedTermVisitEvent, OwnedTermVisitFailure, OwnedTermVisitor,
};
use erly_etf::{
    BigInt as EtfBigInt, BitBinary as EtfBitBinary, EtfFloat, Export as EtfExport,
    NativeRecord as EtfNativeRecord, NewFun as EtfNewFun, Sign as EtfSign, Term as EtfTerm,
};
use erly_symbols::Atom as ErlAtom;
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

use crate::error::EtfError;

enum OwnedEtfValue {
    Term(EtfTerm),
    List {
        elements: VecDeque<EtfTerm>,
        tail: Box<EtfTerm>,
    },
}

impl OwnedEtfValue {
    fn into_term(self) -> EtfTerm {
        match self {
            Self::Term(term) => term,
            Self::List { elements, tail } => EtfTerm::List {
                elements: elements.into_iter().collect(),
                tail,
            },
        }
    }
}

enum OwnedEtfFrame {
    Tuple {
        arity: usize,
        values: Vec<OwnedEtfValue>,
    },
    Cons {
        values_start: usize,
    },
    Map {
        pair_count: usize,
        values: Vec<OwnedEtfValue>,
    },
    Fun {
        header: OwnedTermFunHeader,
        values: Vec<OwnedEtfValue>,
    },
    NativeRecord {
        header: OwnedTermNativeRecordHeader,
        values: Vec<OwnedEtfValue>,
    },
}

#[derive(Default)]
struct OwnedEtfVisitor {
    frames: Vec<OwnedEtfFrame>,
    // Each cons owns the suffix above its saved start in this shared stack.
    cons_values: Vec<OwnedEtfValue>,
    root: Option<OwnedEtfValue>,
}

impl OwnedEtfVisitor {
    fn invariant(reason: &'static str) -> EtfError {
        EtfError::OwnedTermProjection { reason }
    }

    fn append(&mut self, value: OwnedEtfValue) -> Result<(), EtfError> {
        if let Some(frame) = self.frames.last_mut() {
            let values = match frame {
                OwnedEtfFrame::Cons { .. } => &mut self.cons_values,
                OwnedEtfFrame::Tuple { values, .. }
                | OwnedEtfFrame::Map { values, .. }
                | OwnedEtfFrame::Fun { values, .. }
                | OwnedEtfFrame::NativeRecord { values, .. } => values,
            };
            values.push(value);
            Ok(())
        } else if self.root.replace(value).is_none() {
            Ok(())
        } else {
            Err(Self::invariant(
                "semantic visitor produced more than one root",
            ))
        }
    }

    fn reserve_values(count: usize) -> Result<Vec<OwnedEtfValue>, EtfError> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(count)
            .map_err(|_| Self::invariant("semantic visitor container storage rejected"))?;
        Ok(values)
    }

    fn leaf(event: OwnedTermVisitEvent) -> Result<EtfTerm, EtfError> {
        Ok(match event {
            OwnedTermVisitEvent::Small(value) if (0..=255).contains(&value) => {
                EtfTerm::SmallInteger(value as u8)
            }
            OwnedTermVisitEvent::Small(value)
                if (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&value) =>
            {
                EtfTerm::Integer(value as i32)
            }
            OwnedTermVisitEvent::Small(value) => bigint_to_etf(&NumBigInt::from(value)),
            OwnedTermVisitEvent::Atom(atom) => EtfTerm::Atom(atom),
            OwnedTermVisitEvent::Nil => EtfTerm::Nil,
            OwnedTermVisitEvent::Float(value) => {
                EtfTerm::Float(EtfFloat::try_from(value).map_err(|_| {
                    EtfError::UnsupportedTermShape {
                        reason: "non-finite float cannot be encoded in ETF",
                    }
                })?)
            }
            OwnedTermVisitEvent::BigInt { sign, limbs } => Self::magnitude_to_etf(sign, &limbs)?,
            OwnedTermVisitEvent::Reference(reference) => EtfTerm::Reference(reference.to_erly()),
            OwnedTermVisitEvent::Port(port) => EtfTerm::Port(port.to_erly()),
            OwnedTermVisitEvent::Pid(pid) => EtfTerm::Pid(pid.to_erly()),
            OwnedTermVisitEvent::Binary {
                bytes,
                tail_bits: 0,
            } => EtfTerm::Binary(bytes),
            OwnedTermVisitEvent::Binary { bytes, tail_bits } => EtfTerm::BitBinary(
                EtfBitBinary::new(bytes, tail_bits)
                    .map_err(|_| Self::invariant("owned bitstring tail width is outside 1..=7"))?,
            ),
            OwnedTermVisitEvent::BeginTuple { .. }
            | OwnedTermVisitEvent::BeginCons
            | OwnedTermVisitEvent::BeginMap { .. }
            | OwnedTermVisitEvent::BeginFun(_)
            | OwnedTermVisitEvent::BeginNativeRecord(_)
            | OwnedTermVisitEvent::End => {
                return Err(Self::invariant(
                    "container event reached the leaf converter",
                ));
            }
        })
    }

    fn magnitude_to_etf(sign: FragmentBigIntSign, limbs: &[u64]) -> Result<EtfTerm, EtfError> {
        let capacity = limbs
            .len()
            .checked_mul(8)
            .ok_or_else(|| Self::invariant("owned bignum conversion storage rejected"))?;
        let mut digits = Vec::new();
        digits
            .try_reserve_exact(capacity.max(1))
            .map_err(|_| Self::invariant("owned bignum conversion storage rejected"))?;
        for limb in limbs.iter() {
            digits.extend_from_slice(&limb.to_le_bytes());
        }
        while digits.last() == Some(&0) {
            digits.pop();
        }
        let sign = if digits.is_empty() {
            digits.push(0);
            EtfSign::Positive
        } else {
            match sign {
                FragmentBigIntSign::Positive => EtfSign::Positive,
                FragmentBigIntSign::Negative => EtfSign::Negative,
            }
        };
        Ok(EtfTerm::BigInt(EtfBigInt { sign, digits }))
    }

    fn finish_frame(
        frame: OwnedEtfFrame,
        cons_values: &mut Vec<OwnedEtfValue>,
    ) -> Result<OwnedEtfValue, EtfError> {
        match frame {
            OwnedEtfFrame::Tuple { arity, values } => {
                if values.len() != arity {
                    return Err(Self::invariant("owned tuple event arity changed"));
                }
                Ok(OwnedEtfValue::Term(EtfTerm::Tuple(
                    values.into_iter().map(OwnedEtfValue::into_term).collect(),
                )))
            }
            OwnedEtfFrame::Cons { values_start } => {
                if cons_values.len().checked_sub(values_start) != Some(2) {
                    return Err(Self::invariant(
                        "owned cons event did not produce two children",
                    ));
                }
                let tail = cons_values.pop().expect("the checked cons has a tail");
                let head = cons_values
                    .pop()
                    .expect("the checked cons has a head")
                    .into_term();
                Ok(match tail {
                    OwnedEtfValue::List { mut elements, tail } => {
                        elements.push_front(head);
                        OwnedEtfValue::List { elements, tail }
                    }
                    tail => {
                        let mut elements = VecDeque::new();
                        elements.push_back(head);
                        OwnedEtfValue::List {
                            elements,
                            tail: Box::new(tail.into_term()),
                        }
                    }
                })
            }
            OwnedEtfFrame::Map { pair_count, values } => {
                let expected = pair_count
                    .checked_mul(2)
                    .ok_or_else(|| Self::invariant("owned map arity overflowed"))?;
                if values.len() != expected {
                    return Err(Self::invariant("owned map event pair count changed"));
                }
                let mut terms = values.into_iter().map(OwnedEtfValue::into_term);
                let mut pairs = Vec::new();
                pairs
                    .try_reserve_exact(pair_count)
                    .map_err(|_| Self::invariant("owned map result storage rejected"))?;
                while let Some(key) = terms.next() {
                    let value = terms
                        .next()
                        .ok_or_else(|| Self::invariant("owned map value is absent"))?;
                    pairs.push((key, value));
                }
                Ok(OwnedEtfValue::Term(EtfTerm::Map(pairs)))
            }
            OwnedEtfFrame::Fun { header, values } => {
                if values.len() != header.env_len {
                    return Err(Self::invariant("owned fun environment arity changed"));
                }
                let arity =
                    u8::try_from(header.arity).map_err(|_| EtfError::UnsupportedTermShape {
                        reason: "fun arity exceeds the 255 ETF wire limit",
                    })?;
                let value = match header.kind {
                    FunKind::External => {
                        if !values.is_empty() {
                            return Err(Self::invariant(
                                "external fun retained a nonempty environment",
                            ));
                        }
                        EtfTerm::Export(EtfExport {
                            module: header.module,
                            function: header.function,
                            arity,
                        })
                    }
                    FunKind::Local => DreamNewFunHeader {
                        arity,
                        uniq: header.new_uniq.ok_or(EtfError::UnsupportedTermShape {
                            reason: "local fun cannot be ETF-encoded without its 16-byte MD5 uniq",
                        })?,
                        index: header.index,
                        module: header.module,
                        old_index: header.old_index,
                        old_uniq: header.old_uniq as i32,
                        pid: header
                            .creator
                            .ok_or(EtfError::UnsupportedTermShape {
                                reason: "local fun cannot be ETF-encoded without its creator pid",
                            })?
                            .init_process()
                            .to_erly(),
                    }
                    .finish(values.into_iter().map(OwnedEtfValue::into_term).collect()),
                };
                Ok(OwnedEtfValue::Term(value))
            }
            OwnedEtfFrame::NativeRecord { header, values } => {
                if values.len() != header.field_names.len() {
                    return Err(Self::invariant("owned native-record field arity changed"));
                }
                let fields = header
                    .field_names
                    .into_vec()
                    .into_iter()
                    .zip(values.into_iter().map(OwnedEtfValue::into_term))
                    .collect();
                Ok(OwnedEtfValue::Term(EtfTerm::native_record(
                    EtfNativeRecord {
                        module: header.module,
                        name: header.name,
                        is_exported: header.is_exported,
                        fields,
                    },
                )))
            }
        }
    }

    fn finish(self) -> Result<EtfTerm, EtfError> {
        if !self.frames.is_empty() || !self.cons_values.is_empty() {
            return Err(Self::invariant(
                "owned semantic stream ended inside a container",
            ));
        }
        self.root
            .map(OwnedEtfValue::into_term)
            .ok_or_else(|| Self::invariant("owned semantic stream produced no root"))
    }
}

impl OwnedTermVisitor for OwnedEtfVisitor {
    type Error = EtfError;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::BeginTuple { arity } => {
                self.frames.push(OwnedEtfFrame::Tuple {
                    arity,
                    values: Self::reserve_values(arity)?,
                });
            }
            OwnedTermVisitEvent::BeginCons => {
                self.cons_values
                    .try_reserve(2)
                    .map_err(|_| Self::invariant("semantic visitor cons storage rejected"))?;
                self.frames.push(OwnedEtfFrame::Cons {
                    values_start: self.cons_values.len(),
                });
            }
            OwnedTermVisitEvent::BeginMap { pair_count } => {
                let values = pair_count
                    .checked_mul(2)
                    .ok_or_else(|| Self::invariant("owned map arity overflowed"))?;
                self.frames.push(OwnedEtfFrame::Map {
                    pair_count,
                    values: Self::reserve_values(values)?,
                });
            }
            OwnedTermVisitEvent::BeginFun(header) => {
                let values = Self::reserve_values(header.env_len)?;
                self.frames.push(OwnedEtfFrame::Fun { header, values });
            }
            OwnedTermVisitEvent::BeginNativeRecord(header) => {
                let values = Self::reserve_values(header.field_names.len())?;
                self.frames
                    .push(OwnedEtfFrame::NativeRecord { header, values });
            }
            OwnedTermVisitEvent::End => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or_else(|| Self::invariant("owned semantic stream ended no container"))?;
                let value = Self::finish_frame(frame, &mut self.cons_values)?;
                self.append(value)?;
            }
            leaf => self.append(OwnedEtfValue::Term(Self::leaf(leaf)?))?,
        }
        Ok(())
    }
}

/// Consume one selected immutable term into the generic ETF tree.
///
/// Conversion traverses the retained semantic graph directly. It does not
/// install into a process heap or reconstruct the legacy owning `Term`.
///
/// # Errors
///
/// Returns the ordinary ETF wire and unsupported-shape errors, the existing
/// MagicRef publication error, or a typed owned-projection failure. Every path
/// consumes and retires the supplied owner exactly once.
pub fn owned_to_etf(term: OwnedTerm) -> Result<EtfTerm, EtfError> {
    let mut visitor = OwnedEtfVisitor::default();
    match term.visit_consuming(&mut visitor) {
        Ok(()) => visitor.finish(),
        Err(OwnedTermVisitFailure::Visitor(error)) => Err(error),
        Err(OwnedTermVisitFailure::Resource) => Err(EtfError::UnsupportedTermShape {
            reason: "DREAM Resource terms are not ETF-serialisable",
        }),
        Err(OwnedTermVisitFailure::PrivateTerm) => Err(EtfError::UnsupportedTermShape {
            reason: "private VM term cannot be encoded in ETF",
        }),
        Err(OwnedTermVisitFailure::MagicReferenceSave(error)) => {
            Err(EtfError::MagicReferenceSave(error))
        }
        Err(OwnedTermVisitFailure::Storage) => Err(EtfError::OwnedTermProjection {
            reason: "semantic visitor storage allocation rejected",
        }),
        Err(OwnedTermVisitFailure::Projection) => Err(EtfError::OwnedTermProjection {
            reason: "sealed owned graph projection rejected",
        }),
    }
}

struct DreamNewFunHeader {
    arity: u8,
    uniq: [u8; 16],
    index: u32,
    module: ErlAtom,
    old_index: i32,
    old_uniq: i32,
    pid: erly_symbols::Pid,
}

impl DreamNewFunHeader {
    fn finish(self, free_vars: Vec<EtfTerm>) -> EtfTerm {
        EtfTerm::new_fun(EtfNewFun {
            size: 0,
            arity: self.arity,
            uniq: self.uniq,
            index: self.index,
            module: self.module,
            old_index: self.old_index,
            old_uniq: self.old_uniq,
            pid: self.pid,
            free_vars,
        })
    }
}

/// Convert a `num_bigint::BigInt` to an `erly_etf::Term::BigInt`.
///
/// erly-etf's encoder selects SMALL_BIG_EXT (tag 110) when the digit count
/// fits in u8 (0..=255 bytes), otherwise LARGE_BIG_EXT (tag 111).
///
/// OTP source: `erts/emulator/beam/external.c` `enc_big`: uses `SMALL_BIG_EXT`
/// when `bignum_header_arity(*bp) <= 255`, else `LARGE_BIG_EXT`. The body in
/// both cases is sign byte + little-endian base-256 magnitude digits.
fn bigint_to_etf(n: &NumBigInt) -> EtfTerm {
    let (sign, bytes) = n.to_bytes_le();
    let etf_sign = match sign {
        NumSign::Minus => EtfSign::Negative,
        // Plus and NoSign (zero) are both positive for the wire encoding.
        NumSign::Plus | NumSign::NoSign => EtfSign::Positive,
    };
    EtfTerm::BigInt(EtfBigInt {
        sign: etf_sign,
        digits: bytes,
    })
}

#[cfg(test)]
#[path = "conv_perf.rs"]
mod perf;
