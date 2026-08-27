//! Conversion between DREAM terms and the generic `erly_etf::Term` tree.
//!
//! Distribution uses the table-aware form so decoded atoms enter the node atom
//! table. The unindexed form preserves canonical atom identity without
//! requiring node state.

use std::collections::HashSet;
#[cfg(feature = "term-heap-kernel-migration")]
use std::collections::VecDeque;

use dreamvm_atom_table::{AtomTable, AtomTableError};
use dreamvm_term::{
    AtomIndex, ExternalNodeLease, FunClosure, FunKind, Pid as DreamPid, Port as DreamPort,
    Ref as DreamRef, ReprView, Term, VmIdentityDomain,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    FragmentBigIntSign, OwnedTerm, OwnedTermFunHeader, OwnedTermNativeRecordHeader,
    OwnedTermVisitEvent, OwnedTermVisitFailure, OwnedTermVisitor,
};
use erly_etf::{
    BigInt as EtfBigInt, BitBinary as EtfBitBinary, EtfFloat, Export as EtfExport,
    NativeRecord as EtfNativeRecord, NewFun as EtfNewFun, Sign as EtfSign, Term as EtfTerm,
};
use erly_symbols::{Atom as ErlAtom, Port as ErlPort};
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};
use smallvec::{SmallVec, smallvec};

use crate::error::EtfError;

/// How a decoded atom is turned into an [`AtomIndex`].
///
/// Two strategies exist:
///
/// - [`etf_to_dream`] interns the atom name into a node `AtomTable`, so the
///   resulting index participates in the node's atom registry and GC. The
///   distribution layer needs this (decoded atoms land in mailboxes and must
///   be resolvable via `AtomTable::by_index`).
/// - [`etf_to_dream_unindexed`] builds the atom directly from its canonical
///   `erly_symbols::Atom` with a zero table index (`AtomIndex::pack(a, 0, 0)`).
///   Atom identity is the canonical `Atom`, so equality, ordering, and MFA
///   dispatch all behave identically; only `by_index` lookup is meaningless.
///   `binary_to_term` uses this because the plain `BifFn` shim has no
///   `AtomTable` in scope.
fn intern_into(atom_table: &AtomTable) -> impl Fn(&ErlAtom) -> Result<AtomIndex, EtfError> + '_ {
    move |a| {
        atom_table.intern(a.as_str()).map_err(|e| match e {
            // Distinguish cap-exceeded from other errors (name too long etc.) so
            // the distribution layer can detect peer-induced atom flooding and
            // close the connection rather than silently dropping the message.
            // OTP source: `external.c` `erts_atom_put` -- returns THE_NON_VALUE
            // when the atom table is full; dist controller tears down connection.
            AtomTableError::CapExceeded { .. } | AtomTableError::ProcessCapacityExceeded { .. } => {
                EtfError::AtomTableCapExceeded
            }
            _ => EtfError::UnsupportedTermShape {
                reason: "atom table error during ETF->DREAM conversion",
            },
        })
    }
}

fn unindexed_atom(a: &ErlAtom) -> Result<AtomIndex, EtfError> {
    Ok(AtomIndex::pack(a.clone(), 0, 0))
}

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term`, interning atoms
/// into `atom_table`.
///
/// # Errors
///
/// Returns [`EtfError::UnsupportedTermShape`] for shapes with no DREAM
/// analogue, [`EtfError::AtomTableCapExceeded`] when an atom in the term does
/// not fit in `atom_table`, and [`EtfError::Decode`] for a term that is
/// structurally invalid, such as a map with duplicate keys.
pub fn etf_to_dream(etf: &EtfTerm, atom_table: &AtomTable) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, &intern_into(atom_table), IdentityDecode::raw())
}

/// Convert a source-erased ETF tree under one VM's identity policy.
///
/// Exact-current values become Internal, foreign and stale values remain
/// External, and `peer_lease` is reused for identities that carry that exact
/// remote incarnation. Five-word pid-reference encodings are classified
/// structurally before the same exact-current/stale/foreign policy is applied.
#[doc(hidden)]
pub fn etf_to_dream_in_domain(
    etf: &EtfTerm,
    atom_table: &AtomTable,
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<Term, EtfError> {
    etf_to_dream_with(
        etf,
        &intern_into(atom_table),
        IdentityDecode {
            domain: Some(domain),
            peer_lease,
        },
    )
}

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term` without an atom
/// table, building atoms from their canonical identity (`pack(a, 0, 0)`).
///
/// Used by `binary_to_term`, which runs in a `BifFn` shim with no `AtomTable`
/// in scope. Atom identity comes from the canonical `erly_symbols::Atom`; only
/// lookup by a node-local atom-table index is unavailable.
///
/// # Errors
///
/// Returns [`EtfError::UnsupportedTermShape`] for shapes with no DREAM
/// analogue and [`EtfError::Decode`] for a term that is structurally
/// invalid, such as a map with duplicate keys. Unlike [`etf_to_dream`], this
/// path never produces [`EtfError::AtomTableCapExceeded`]: atom construction
/// here is the infallible `pack(a, 0, 0)`, not a node atom-table intern.
pub fn etf_to_dream_unindexed(etf: &EtfTerm) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, &unindexed_atom, IdentityDecode::raw())
}

/// Convert an `erly_etf::Term` into a DREAM term with caller-owned atom
/// binding.
///
/// Relocatable formats use this after replaying their explicit atom-admission
/// plan: every atom in the ETF tree must resolve through the caller's
/// already-bound dictionary. The callback is therefore a binding seam, not an
/// instruction to invent a packed atom index from artifact bytes. Atoms are
/// presented in ETF wire order, including identity-node and fun/record metadata
/// atoms, and conversion stops immediately when the callback returns an error.
///
/// # Errors
///
/// Propagates whatever `mk_atom` returns for an atom it cannot bind (the
/// caller's own error, unmodified). Independently of `mk_atom`, returns
/// [`EtfError::UnsupportedTermShape`] for shapes with no DREAM analogue and
/// [`EtfError::Decode`] for a term that is structurally invalid, such as a
/// map with duplicate keys.
pub fn etf_to_dream_with_atom(
    etf: &EtfTerm,
    mk_atom: &dyn Fn(&ErlAtom) -> Result<AtomIndex, EtfError>,
) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, mk_atom, IdentityDecode::raw())
}

#[derive(Clone, Copy)]
struct IdentityDecode<'a> {
    domain: Option<&'a VmIdentityDomain>,
    peer_lease: Option<&'a ExternalNodeLease>,
}

impl IdentityDecode<'_> {
    const fn raw() -> Self {
        Self {
            domain: None,
            peer_lease: None,
        }
    }

    fn pid(self, value: erly_symbols::Pid) -> Result<DreamPid, EtfError> {
        match self.domain {
            Some(domain) => Ok(domain.classify_pid(value, self.peer_lease)?),
            None => Ok(DreamPid::external(value)),
        }
    }

    fn new_fun_creator(self, value: erly_symbols::Pid) -> Result<DreamPid, EtfError> {
        // Validate and classify the wire child first: OTP recursively decodes
        // the creator and therefore still rejects malformed/oversized pids.
        let decoded = self.pid(value)?;
        match self.domain {
            // OTP then discards that child and associates the local fun with
            // the receiving VM's init pid.
            Some(domain) => Ok(domain.mint_pid(0, 0)?),
            // A source-erased conversion has no receiving VM. Preserve only
            // the wire identity space while erasing the discarded numbers.
            None => Ok(decoded.init_process()),
        }
    }

    fn port(self, value: erly_symbols::Port) -> Result<DreamPort, EtfError> {
        match self.domain {
            Some(domain) => Ok(domain.classify_port(value, self.peer_lease)?),
            None => Ok(DreamPort::external(value)),
        }
    }

    fn reference(self, value: erly_symbols::Ref) -> Result<DreamRef, EtfError> {
        match self.domain {
            Some(domain) => Ok(domain.classify_ref(value, self.peer_lease)?),
            None => Ok(DreamRef::external(value)),
        }
    }
}

enum EtfToDreamWork<'a> {
    Visit(&'a EtfTerm),
    FinishTuple(usize),
    FinishList(usize),
    BuildMapKey {
        pairs: &'a [(EtfTerm, EtfTerm)],
        next_pair: usize,
        converted: Vec<(Term, Term)>,
        seen_keys: HashSet<Term>,
    },
    BuildMapValue {
        pairs: &'a [(EtfTerm, EtfTerm)],
        next_pair: usize,
        converted: Vec<(Term, Term)>,
        seen_keys: HashSet<Term>,
        key: Term,
    },
    FinishNewFun {
        fun: &'a EtfNewFun,
        module: AtomIndex,
    },
    FinishNativeRecord {
        module: AtomIndex,
        name: AtomIndex,
        is_exported: bool,
        field_names: Vec<AtomIndex>,
    },
}

fn take_last<T, A>(values: &mut SmallVec<A>, count: usize) -> Vec<T>
where
    A: smallvec::Array<Item = T>,
{
    let start = values
        .len()
        .checked_sub(count)
        .expect("conversion finish frame has all child results");
    values.drain(start..).collect()
}

/// The iterative decode core, parameterised by the atom-building strategy.
fn etf_to_dream_with(
    etf: &EtfTerm,
    mk_atom: &dyn Fn(&ErlAtom) -> Result<AtomIndex, EtfError>,
    identity: IdentityDecode<'_>,
) -> Result<Term, EtfError> {
    let mut work: SmallVec<[EtfToDreamWork<'_>; 8]> = smallvec![EtfToDreamWork::Visit(etf)];
    let mut values: SmallVec<[Term; 8]> = SmallVec::new();

    while let Some(step) = work.pop() {
        match step {
            EtfToDreamWork::Visit(EtfTerm::Nil) => values.push(Term::nil()),
            EtfToDreamWork::Visit(EtfTerm::SmallInteger(value)) => {
                values.push(Term::int(i64::from(*value)));
            }
            EtfToDreamWork::Visit(EtfTerm::Integer(value)) => {
                values.push(Term::int(i64::from(*value)));
            }
            EtfToDreamWork::Visit(EtfTerm::Float(value)) => {
                values.push(Term::float(value.value()));
            }
            EtfToDreamWork::Visit(EtfTerm::Atom(atom)) => {
                values.push(Term::atom_indexed(mk_atom(atom)?));
            }
            EtfToDreamWork::Visit(EtfTerm::Pid(pid)) => {
                mk_atom(pid.node())?;
                values.push(Term::pid(identity.pid(pid.clone())?));
            }
            EtfToDreamWork::Visit(EtfTerm::Reference(reference)) => {
                mk_atom(reference.node())?;
                let reference = identity.reference(reference.clone())?;
                if let Some(payload) = identity
                    .domain
                    .and_then(|domain| domain.recover_magic_reference(&reference))
                {
                    values.push(Term::magic_reference(reference, payload));
                } else {
                    values.push(Term::reference(reference));
                }
            }
            EtfToDreamWork::Visit(EtfTerm::Tuple(elements)) => {
                work.push(EtfToDreamWork::FinishTuple(elements.len()));
                work.extend(elements.iter().rev().map(EtfToDreamWork::Visit));
            }
            EtfToDreamWork::Visit(EtfTerm::List { elements, tail }) => {
                work.push(EtfToDreamWork::FinishList(elements.len()));
                work.push(EtfToDreamWork::Visit(tail));
                work.extend(elements.iter().rev().map(EtfToDreamWork::Visit));
            }
            EtfToDreamWork::Visit(EtfTerm::Binary(bytes)) => {
                values.push(Term::binary(bytes.clone()));
            }

            // MAP_EXT (tag 116). DREAM canonicalises the wire-ordered pairs
            // after all key/value children have been converted.
            EtfToDreamWork::Visit(EtfTerm::Map(pairs)) => {
                if pairs.is_empty() {
                    values.push(Term::map_from_pairs(Vec::new()));
                } else {
                    work.push(EtfToDreamWork::BuildMapKey {
                        pairs,
                        next_pair: 0,
                        converted: Vec::with_capacity(pairs.len().min(64)),
                        seen_keys: HashSet::with_capacity(pairs.len().min(64)),
                    });
                    work.push(EtfToDreamWork::Visit(&pairs[0].0));
                }
            }

            EtfToDreamWork::Visit(EtfTerm::BigInt(bigint)) => {
                let sign = match bigint.sign {
                    EtfSign::Positive => NumSign::Plus,
                    EtfSign::Negative => NumSign::Minus,
                };
                let value = NumBigInt::from_bytes_le(sign, &bigint.digits);
                values.push(Term::bigint_or_int(value));
            }

            EtfToDreamWork::Visit(EtfTerm::BitBinary(bit_binary)) => {
                let bytes = bit_binary.bytes();
                let bit_len = if bytes.is_empty() {
                    0
                } else {
                    (bytes.len() as u64 - 1) * 8 + u64::from(bit_binary.bits_in_last_byte())
                };
                values.push(Term::bitstring(std::sync::Arc::from(bytes), 0, bit_len));
            }

            EtfToDreamWork::Visit(EtfTerm::Port(port)) => {
                mk_atom(port.node())?;
                values.push(Term::port(identity.port(port.clone())?));
            }

            EtfToDreamWork::Visit(EtfTerm::Export(export)) => {
                let module = mk_atom(&export.module)?;
                let function = mk_atom(&export.function)?;
                values.push(Term::fun(FunClosure {
                    module,
                    function,
                    arity: u32::from(export.arity),
                    fun_label: u32::MAX,
                    env: Vec::new(),
                    index: 0,
                    old_index: 0,
                    old_uniq: 0,
                    new_uniq: None,
                    kind: FunKind::External,
                    creator: None,
                }));
            }

            EtfToDreamWork::Visit(EtfTerm::NewFun(fun)) => {
                let module = mk_atom(&fun.module)?;
                mk_atom(fun.pid.node())?;
                work.push(EtfToDreamWork::FinishNewFun { fun, module });
                work.extend(fun.free_vars.iter().rev().map(EtfToDreamWork::Visit));
            }

            EtfToDreamWork::Visit(EtfTerm::NativeRecord(record)) => {
                let module = mk_atom(&record.module)?;
                let name = mk_atom(&record.name)?;
                let field_names = record
                    .fields
                    .iter()
                    .map(|(field, _)| mk_atom(field))
                    .collect::<Result<Vec<_>, _>>()?;
                work.push(EtfToDreamWork::FinishNativeRecord {
                    module,
                    name,
                    is_exported: record.is_exported,
                    field_names,
                });
                work.extend(
                    record
                        .fields
                        .iter()
                        .rev()
                        .map(|(_, value)| EtfToDreamWork::Visit(value)),
                );
            }
            EtfToDreamWork::FinishTuple(count) => {
                let start = values
                    .len()
                    .checked_sub(count)
                    .expect("conversion finish frame has all child results");
                let tuple = Term::tuple_from_iter(values.drain(start..));
                values.push(tuple);
            }
            EtfToDreamWork::FinishList(element_count) => {
                // The children sit on `values` as `[e0, .., e(n-1), tail]`.
                // Cons from the top down: each pop is the next head, so the
                // chain is built without materialising the children first.
                let mut list = values.pop().expect("list finish frame has tail");
                for _ in 0..element_count {
                    let head = values.pop().expect("list finish frame has all elements");
                    list = Term::cons(head, list);
                }
                values.push(list);
            }
            EtfToDreamWork::BuildMapKey {
                pairs,
                next_pair,
                converted,
                mut seen_keys,
            } => {
                let key = values.pop().expect("map key conversion produced one term");
                if !seen_keys.insert(key.clone()) {
                    return Err(EtfError::Decode(erly_etf::DecodeError::DuplicateMapKey));
                }
                work.push(EtfToDreamWork::BuildMapValue {
                    pairs,
                    next_pair,
                    converted,
                    seen_keys,
                    key,
                });
                work.push(EtfToDreamWork::Visit(&pairs[next_pair].1));
            }
            EtfToDreamWork::BuildMapValue {
                pairs,
                next_pair,
                mut converted,
                seen_keys,
                key,
            } => {
                let value = values
                    .pop()
                    .expect("map value conversion produced one term");
                converted.push((key, value));
                let next_pair = next_pair + 1;
                if next_pair == pairs.len() {
                    values.push(make_map(converted));
                } else {
                    work.push(EtfToDreamWork::BuildMapKey {
                        pairs,
                        next_pair,
                        converted,
                        seen_keys,
                    });
                    work.push(EtfToDreamWork::Visit(&pairs[next_pair].0));
                }
            }
            EtfToDreamWork::FinishNewFun { fun, module } => {
                let env = take_last(&mut values, fun.free_vars.len());
                let function = module.clone();
                values.push(Term::fun(FunClosure {
                    module,
                    function,
                    arity: u32::from(fun.arity),
                    fun_label: u32::MAX,
                    env,
                    index: fun.index,
                    old_index: fun.old_index,
                    old_uniq: fun.old_uniq as u32,
                    new_uniq: Some(Box::new(fun.uniq)),
                    kind: FunKind::Local,
                    creator: Some(identity.new_fun_creator(fun.pid.clone())?),
                }));
            }
            EtfToDreamWork::FinishNativeRecord {
                module,
                name,
                is_exported,
                field_names,
            } => {
                let field_values = take_last(&mut values, field_names.len());
                values.push(Term::native_record(dreamvm_term::NativeRecord {
                    module,
                    name,
                    is_exported,
                    fields: field_names.into_iter().zip(field_values).collect(),
                }));
            }
        }
    }

    debug_assert_eq!(values.len(), 1);
    Ok(values.pop().expect("root conversion produces one term"))
}

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for outbound encoding.
///
/// Encoding does not need an atom table. An `AtomIndex` carries its canonical
/// `erly_symbols::Atom` identity, so the encoder reads the atom name directly
/// from the term. Compound terms are traversed with an explicit worklist, so
/// manually constructed deep terms do not consume the Rust call stack.
///
/// # Errors
///
/// Returns [`EtfError::UnsupportedTermShape`] for shapes DREAM cannot
/// serialise (a `Repr::Resource` or other internal-only leaf with no ETF
/// analogue). Use [`dream_to_etf_for_format`] where such leaves must render
/// as a diagnostic placeholder instead of failing.
pub fn dream_to_etf(term: &Term) -> Result<EtfTerm, EtfError> {
    dream_to_etf_inner(term)
}

#[cfg(feature = "term-heap-kernel-migration")]
enum OwnedEtfValue {
    Term(EtfTerm),
    List {
        elements: VecDeque<EtfTerm>,
        tail: Box<EtfTerm>,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
enum OwnedEtfFrame {
    Tuple {
        arity: usize,
        values: Vec<OwnedEtfValue>,
    },
    Cons {
        values: Vec<OwnedEtfValue>,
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

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedEtfFrame {
    fn values_mut(&mut self) -> &mut Vec<OwnedEtfValue> {
        match self {
            Self::Tuple { values, .. }
            | Self::Cons { values }
            | Self::Map { values, .. }
            | Self::Fun { values, .. }
            | Self::NativeRecord { values, .. } => values,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct OwnedEtfVisitor {
    frames: Vec<OwnedEtfFrame>,
    root: Option<OwnedEtfValue>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedEtfVisitor {
    fn invariant(reason: &'static str) -> EtfError {
        EtfError::OwnedTermProjection { reason }
    }

    fn append(&mut self, value: OwnedEtfValue) -> Result<(), EtfError> {
        if let Some(frame) = self.frames.last_mut() {
            frame.values_mut().push(value);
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
            OwnedTermVisitEvent::BigInt { sign, limbs } => {
                let mut digits = Vec::new();
                digits
                    .try_reserve_exact(limbs.len().saturating_mul(2))
                    .map_err(|_| Self::invariant("owned bignum conversion storage rejected"))?;
                for limb in limbs.iter().copied() {
                    digits.push(limb as u32);
                    digits.push((limb >> 32) as u32);
                }
                while digits.last() == Some(&0) {
                    digits.pop();
                }
                let sign = match sign {
                    FragmentBigIntSign::Positive => NumSign::Plus,
                    FragmentBigIntSign::Negative => NumSign::Minus,
                };
                bigint_to_etf(&NumBigInt::new(sign, digits))
            }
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

    fn finish_frame(frame: OwnedEtfFrame) -> Result<OwnedEtfValue, EtfError> {
        match frame {
            OwnedEtfFrame::Tuple { arity, values } => {
                if values.len() != arity {
                    return Err(Self::invariant("owned tuple event arity changed"));
                }
                Ok(OwnedEtfValue::Term(EtfTerm::Tuple(
                    values.into_iter().map(OwnedEtfValue::into_term).collect(),
                )))
            }
            OwnedEtfFrame::Cons { mut values } => {
                if values.len() != 2 {
                    return Err(Self::invariant(
                        "owned cons event did not produce two children",
                    ));
                }
                let tail = values.pop().expect("the checked cons has a tail");
                let head = values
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
        if !self.frames.is_empty() {
            return Err(Self::invariant(
                "owned semantic stream ended inside a container",
            ));
        }
        self.root
            .map(OwnedEtfValue::into_term)
            .ok_or_else(|| Self::invariant("owned semantic stream produced no root"))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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
                self.frames.push(OwnedEtfFrame::Cons {
                    values: Self::reserve_values(2)?,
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
                let value = Self::finish_frame(frame)?;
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
#[cfg(feature = "term-heap-kernel-migration")]
pub fn owned_to_etf(term: OwnedTerm) -> Result<EtfTerm, EtfError> {
    let mut visitor = OwnedEtfVisitor::default();
    match term.visit_consuming(&mut visitor) {
        Ok(()) => visitor.finish(),
        Err(OwnedTermVisitFailure::Visitor(error)) => Err(error),
        Err(OwnedTermVisitFailure::Resource) => Err(EtfError::UnsupportedTermShape {
            reason: "Resource terms are not ETF-serialisable (OTP: not distributable)",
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

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for display purposes
/// (io:format `~p` / `~w`).
///
/// Identical to [`dream_to_etf`] except that `Repr::Resource` terms
/// are converted to a synthetic `EtfTerm::Port` instead of returning an error.
/// Other internal or malformed leaves retain the historical diagnostic port
/// placeholder. Both substitutions are local to the leaf, so an otherwise
/// valid containing tuple, list, map, fun, or native record remains visible.
/// Compound traversal uses the same explicit parent continuations as strict
/// conversion and therefore does not consume native stack in proportion to
/// term depth or queue duplicate work in proportion to flat width.
///
/// ## OTP fidelity
///
/// In OTP, sockets and similar handles are ports and print as `#Port<0.N>`.
/// DREAM models them as `Repr::Resource` for internal reasons. When
/// `io_lib:format("~p", [Socket])` is called, the term must not raise badarg;
/// it should print as an OTP-shaped port. The pointer address of the resource's
/// `Arc` allocation provides a stable, unique port id.
///
/// OTP source for port printing: `lib/stdlib/src/io_lib.erl::write1/4`,
/// `is_port` guard -> `erlang:port_to_list(Term)` -> `"#Port<0.N>"`.
///
/// # Panics
///
/// The internal `expect` never fires in practice: it exists because the
/// shared conversion core returns `Result`, but `DreamToEtfPolicy::Display`
/// substitutes a placeholder for every leaf `DreamToEtfPolicy::Strict` would
/// reject instead of returning `Err` (see `unsupported_leaf`), so this
/// function is not reachable through any public-API input that produces an
/// error.
pub fn dream_to_etf_for_format(term: &Term) -> EtfTerm {
    dream_to_etf_inner_with_policy(term, DreamToEtfPolicy::Display)
        .expect("display conversion replaces unsupported leaves instead of returning errors")
}

#[derive(Clone, Copy)]
enum DreamToEtfPolicy {
    Strict,
    Display,
}

fn display_port(id: u64) -> EtfTerm {
    EtfTerm::Port(ErlPort::new(ErlAtom::known("nonode@nohost"), id, 0))
}

fn unsupported_leaf(policy: DreamToEtfPolicy, reason: &'static str) -> Result<EtfTerm, EtfError> {
    match policy {
        DreamToEtfPolicy::Strict => Err(EtfError::UnsupportedTermShape { reason }),
        // Internal sentinels and malformed closures should not reach a
        // user-visible formatter. Retain the historical diagnostic
        // placeholder at the unsupported leaf without discarding its
        // otherwise valid containing tuple, list, map, fun, or record.
        DreamToEtfPolicy::Display => Ok(display_port(0)),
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

fn new_fun_header(fun: &FunClosure) -> Result<DreamNewFunHeader, &'static str> {
    let arity = u8::try_from(fun.arity).map_err(|_| "fun arity exceeds the 255 ETF wire limit")?;
    let uniq = fun
        .new_uniq
        .as_deref()
        .copied()
        .ok_or("local fun cannot be ETF-encoded without its 16-byte MD5 uniq")?;
    let creator = fun
        .creator
        .as_ref()
        .ok_or("local fun cannot be ETF-encoded without its creator pid")?;
    Ok(DreamNewFunHeader {
        arity,
        uniq,
        index: fun.index,
        module: fun.module.atom().clone(),
        old_index: fun.old_index,
        old_uniq: fun.old_uniq as i32,
        pid: creator.init_process().to_erly(),
    })
}

/// Convert a leaf immediately, returning `None` only for a non-empty compound.
///
/// Keeping this check ahead of frame construction makes the ordinary shallow
/// path allocation-free apart from the final ETF value. It also lets each
/// active container consume a run of leaf children directly into its final
/// output vector instead of queueing O(width) work entries.
fn dream_to_etf_leaf(term: &Term, policy: DreamToEtfPolicy) -> Result<Option<EtfTerm>, EtfError> {
    let value = match term.view() {
        ReprView::Nil => EtfTerm::Nil,
        ReprView::Int(value) if (0..=255).contains(&value) => EtfTerm::SmallInteger(value as u8),
        ReprView::Int(value) if (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&value) => {
            EtfTerm::Integer(value as i32)
        }
        ReprView::Int(value) => bigint_to_etf(&NumBigInt::from(value)),
        ReprView::Float(value) => match EtfFloat::try_from(value) {
            Ok(float) => EtfTerm::Float(float),
            Err(_) => unsupported_leaf(policy, "non-finite float cannot be encoded in ETF")?,
        },
        ReprView::Atom(index) => EtfTerm::Atom(index.atom().clone()),
        ReprView::Pid(pid) => EtfTerm::Pid(pid.to_erly()),
        ReprView::Ref(reference) => {
            // OTP's generic distribution encoder publishes the same weak
            // magic-reference association as the direct ETF encoder before
            // exposing NEWER_REFERENCE_EXT.
            if matches!(policy, DreamToEtfPolicy::Strict)
                && let Some(payload) = term.magic_payload()
            {
                payload.save_reference(reference)?;
            }
            EtfTerm::Reference(reference.to_erly())
        }
        ReprView::Tuple([]) => EtfTerm::Tuple(Vec::new()),
        ReprView::Tuple(_) | ReprView::Cons(_, _) => return Ok(None),
        ReprView::Binary(bytes) => EtfTerm::Binary(bytes.to_vec()),
        ReprView::BitBinary(bit_binary) => {
            let (bytes, tail_bits) = bit_binary.to_canonical_bytes();
            EtfTerm::BitBinary(
                EtfBitBinary::new(bytes, tail_bits)
                    .expect("canonical BitBinary has 1..=7 tail bits over a non-empty buffer"),
            )
        }
        ReprView::Map(map) if map.is_empty() => EtfTerm::Map(Vec::new()),
        ReprView::Map(_) => return Ok(None),
        ReprView::HamtMap(map) if map.is_empty() => EtfTerm::Map(Vec::new()),
        ReprView::HamtMap(_) => return Ok(None),
        ReprView::BigInt(value) => bigint_to_etf(value),
        ReprView::Port(port) => EtfTerm::Port(port.to_erly()),
        ReprView::Fun(fun) => {
            let arity = match u8::try_from(fun.arity) {
                Ok(arity) => arity,
                Err(_) => {
                    return unsupported_leaf(policy, "fun arity exceeds the 255 ETF wire limit")
                        .map(Some);
                }
            };
            match fun.kind {
                FunKind::External => EtfTerm::Export(EtfExport {
                    module: fun.module.atom().clone(),
                    function: fun.function.atom().clone(),
                    arity,
                }),
                FunKind::Local => {
                    let Some(uniq) = fun.new_uniq.as_deref().copied() else {
                        return unsupported_leaf(
                            policy,
                            "local fun cannot be ETF-encoded without its 16-byte MD5 uniq",
                        )
                        .map(Some);
                    };
                    let Some(creator) = fun.creator.as_ref() else {
                        return unsupported_leaf(
                            policy,
                            "local fun cannot be ETF-encoded without its creator pid",
                        )
                        .map(Some);
                    };
                    if fun.env.is_empty() {
                        DreamNewFunHeader {
                            arity,
                            uniq,
                            index: fun.index,
                            module: fun.module.atom().clone(),
                            old_index: fun.old_index,
                            old_uniq: fun.old_uniq as i32,
                            pid: creator.init_process().to_erly(),
                        }
                        .finish(Vec::new())
                    } else {
                        return Ok(None);
                    }
                }
            }
        }
        ReprView::Resource(resource) => match policy {
            DreamToEtfPolicy::Strict => {
                return Err(EtfError::UnsupportedTermShape {
                    reason: "Resource terms are not ETF-serialisable (OTP: not distributable)",
                });
            }
            DreamToEtfPolicy::Display => display_port(resource.as_ptr() as usize as u64),
        },
        ReprView::NonValue => {
            unsupported_leaf(policy, "NonValue sentinel must never be serialised")?
        }
        ReprView::MatchContext(_) => {
            unsupported_leaf(policy, "binary match context must never be serialised")?
        }
        ReprView::NativeRecord(record) if record.fields.is_empty() => {
            EtfTerm::native_record(EtfNativeRecord {
                module: record.module.atom().clone(),
                name: record.name.atom().clone(),
                is_exported: record.is_exported,
                fields: Vec::new(),
            })
        }
        ReprView::NativeRecord(_) => return Ok(None),
    };
    Ok(Some(value))
}

enum DreamMapPairs<'a> {
    Small(&'a [(Term, Term)]),
    Hamt(Vec<(&'a Term, &'a Term)>),
}

impl<'a> DreamMapPairs<'a> {
    fn len(&self) -> usize {
        match self {
            Self::Small(pairs) => pairs.len(),
            Self::Hamt(pairs) => pairs.len(),
        }
    }

    fn pair(&self, index: usize) -> (&'a Term, &'a Term) {
        match self {
            Self::Small(pairs) => (&pairs[index].0, &pairs[index].1),
            Self::Hamt(pairs) => pairs[index],
        }
    }
}

enum DreamToEtfFrame<'a> {
    Tuple {
        elements: &'a [Term],
        next: usize,
        converted: Vec<EtfTerm>,
    },
    ListHead {
        cursor: &'a Term,
        converted: Vec<EtfTerm>,
    },
    ListTail {
        converted: Vec<EtfTerm>,
    },
    MapKey {
        pairs: DreamMapPairs<'a>,
        index: usize,
        converted: Vec<(EtfTerm, EtfTerm)>,
    },
    MapValue {
        pairs: DreamMapPairs<'a>,
        index: usize,
        key: EtfTerm,
        converted: Vec<(EtfTerm, EtfTerm)>,
    },
    NewFun {
        header: DreamNewFunHeader,
        env: &'a [Term],
        next: usize,
        converted: Vec<EtfTerm>,
    },
    NativeRecord {
        module: ErlAtom,
        name: ErlAtom,
        is_exported: bool,
        fields: &'a [(AtomIndex, Term)],
        next: usize,
        pending_name: ErlAtom,
        converted: Vec<(ErlAtom, EtfTerm)>,
    },
}

enum DreamToEtfStep<'a> {
    Complete(EtfTerm),
    Descend {
        child: &'a Term,
        frame: DreamToEtfFrame<'a>,
    },
}

fn scan_tuple<'a>(
    elements: &'a [Term],
    mut next: usize,
    mut converted: Vec<EtfTerm>,
    policy: DreamToEtfPolicy,
) -> Result<DreamToEtfStep<'a>, EtfError> {
    while next < elements.len() {
        let child = &elements[next];
        next += 1;
        match dream_to_etf_leaf(child, policy)? {
            Some(value) => converted.push(value),
            None => {
                return Ok(DreamToEtfStep::Descend {
                    child,
                    frame: DreamToEtfFrame::Tuple {
                        elements,
                        next,
                        converted,
                    },
                });
            }
        }
    }
    Ok(DreamToEtfStep::Complete(EtfTerm::Tuple(converted)))
}

fn scan_list<'a>(
    mut cursor: &'a Term,
    mut converted: Vec<EtfTerm>,
    policy: DreamToEtfPolicy,
) -> Result<DreamToEtfStep<'a>, EtfError> {
    loop {
        match cursor.view() {
            ReprView::Cons(head, tail) => match dream_to_etf_leaf(head, policy)? {
                Some(value) => {
                    converted.push(value);
                    cursor = tail;
                }
                None => {
                    return Ok(DreamToEtfStep::Descend {
                        child: head,
                        frame: DreamToEtfFrame::ListHead {
                            cursor: tail,
                            converted,
                        },
                    });
                }
            },
            _ => match dream_to_etf_leaf(cursor, policy)? {
                Some(tail) => {
                    return Ok(DreamToEtfStep::Complete(EtfTerm::List {
                        elements: converted,
                        tail: Box::new(tail),
                    }));
                }
                None => {
                    return Ok(DreamToEtfStep::Descend {
                        child: cursor,
                        frame: DreamToEtfFrame::ListTail { converted },
                    });
                }
            },
        }
    }
}

fn scan_map_key<'a>(
    pairs: DreamMapPairs<'a>,
    mut index: usize,
    mut converted: Vec<(EtfTerm, EtfTerm)>,
    policy: DreamToEtfPolicy,
) -> Result<DreamToEtfStep<'a>, EtfError> {
    while index < pairs.len() {
        let (key, value) = pairs.pair(index);
        match dream_to_etf_leaf(key, policy)? {
            Some(key) => match dream_to_etf_leaf(value, policy)? {
                Some(value) => {
                    converted.push((key, value));
                    index += 1;
                }
                None => {
                    return Ok(DreamToEtfStep::Descend {
                        child: value,
                        frame: DreamToEtfFrame::MapValue {
                            pairs,
                            index,
                            key,
                            converted,
                        },
                    });
                }
            },
            None => {
                return Ok(DreamToEtfStep::Descend {
                    child: key,
                    frame: DreamToEtfFrame::MapKey {
                        pairs,
                        index,
                        converted,
                    },
                });
            }
        }
    }
    Ok(DreamToEtfStep::Complete(EtfTerm::Map(converted)))
}

fn scan_map_value<'a>(
    pairs: DreamMapPairs<'a>,
    index: usize,
    key: EtfTerm,
    converted: Vec<(EtfTerm, EtfTerm)>,
    policy: DreamToEtfPolicy,
) -> Result<DreamToEtfStep<'a>, EtfError> {
    let (_, value) = pairs.pair(index);
    match dream_to_etf_leaf(value, policy)? {
        Some(value) => {
            let mut converted = converted;
            converted.push((key, value));
            scan_map_key(pairs, index + 1, converted, policy)
        }
        None => Ok(DreamToEtfStep::Descend {
            child: value,
            frame: DreamToEtfFrame::MapValue {
                pairs,
                index,
                key,
                converted,
            },
        }),
    }
}

fn scan_new_fun<'a>(
    header: DreamNewFunHeader,
    env: &'a [Term],
    mut next: usize,
    mut converted: Vec<EtfTerm>,
    policy: DreamToEtfPolicy,
) -> Result<DreamToEtfStep<'a>, EtfError> {
    while next < env.len() {
        let child = &env[next];
        next += 1;
        match dream_to_etf_leaf(child, policy)? {
            Some(value) => converted.push(value),
            None => {
                return Ok(DreamToEtfStep::Descend {
                    child,
                    frame: DreamToEtfFrame::NewFun {
                        header,
                        env,
                        next,
                        converted,
                    },
                });
            }
        }
    }
    Ok(DreamToEtfStep::Complete(header.finish(converted)))
}

struct DreamRecordScan<'a> {
    module: ErlAtom,
    name: ErlAtom,
    is_exported: bool,
    fields: &'a [(AtomIndex, Term)],
    next: usize,
    converted: Vec<(ErlAtom, EtfTerm)>,
}

fn scan_native_record(
    mut scan: DreamRecordScan<'_>,
    policy: DreamToEtfPolicy,
) -> Result<DreamToEtfStep<'_>, EtfError> {
    while scan.next < scan.fields.len() {
        let (field, child) = &scan.fields[scan.next];
        let field_name = field.atom().clone();
        scan.next += 1;
        match dream_to_etf_leaf(child, policy)? {
            Some(value) => scan.converted.push((field_name, value)),
            None => {
                return Ok(DreamToEtfStep::Descend {
                    child,
                    frame: DreamToEtfFrame::NativeRecord {
                        module: scan.module,
                        name: scan.name,
                        is_exported: scan.is_exported,
                        fields: scan.fields,
                        next: scan.next,
                        pending_name: field_name,
                        converted: scan.converted,
                    },
                });
            }
        }
    }
    Ok(DreamToEtfStep::Complete(EtfTerm::native_record(
        EtfNativeRecord {
            module: scan.module,
            name: scan.name,
            is_exported: scan.is_exported,
            fields: scan.converted,
        },
    )))
}

fn start_compound(term: &Term, policy: DreamToEtfPolicy) -> Result<DreamToEtfStep<'_>, EtfError> {
    match term.view() {
        ReprView::Tuple(elements) => {
            scan_tuple(elements, 0, Vec::with_capacity(elements.len()), policy)
        }
        ReprView::Cons(_, _) => scan_list(term, Vec::new(), policy),
        ReprView::Map(map) => {
            let pairs = DreamMapPairs::Small(map.as_slice());
            let capacity = pairs.len();
            scan_map_key(pairs, 0, Vec::with_capacity(capacity), policy)
        }
        ReprView::HamtMap(map) => {
            // The HAMT has no canonical iterator order, so this is the one
            // source-side width allocation retained by the converter.
            let mut pairs: Vec<(&Term, &Term)> = map.iter().collect();
            pairs.sort_by_key(|(left, _)| *left);
            let capacity = pairs.len();
            scan_map_key(
                DreamMapPairs::Hamt(pairs),
                0,
                Vec::with_capacity(capacity),
                policy,
            )
        }
        ReprView::Fun(fun) if matches!(fun.kind, FunKind::Local) => {
            // The leaf classifier validates every header field before exposing
            // a non-empty environment as a compound.
            let header =
                new_fun_header(fun).expect("local fun header was validated before descent");
            scan_new_fun(
                header,
                &fun.env,
                0,
                Vec::with_capacity(fun.env.len()),
                policy,
            )
        }
        ReprView::NativeRecord(record) => scan_native_record(
            DreamRecordScan {
                module: record.module.atom().clone(),
                name: record.name.atom().clone(),
                is_exported: record.is_exported,
                fields: &record.fields,
                next: 0,
                converted: Vec::with_capacity(record.fields.len()),
            },
            policy,
        ),
        _ => unreachable!("leaf classifier returns None only for non-empty compounds"),
    }
}

fn resume_frame<'a>(
    frame: DreamToEtfFrame<'a>,
    value: EtfTerm,
    policy: DreamToEtfPolicy,
) -> Result<DreamToEtfStep<'a>, EtfError> {
    match frame {
        DreamToEtfFrame::Tuple {
            elements,
            next,
            mut converted,
        } => {
            converted.push(value);
            scan_tuple(elements, next, converted, policy)
        }
        DreamToEtfFrame::ListHead {
            cursor,
            mut converted,
        } => {
            converted.push(value);
            scan_list(cursor, converted, policy)
        }
        DreamToEtfFrame::ListTail { converted } => Ok(DreamToEtfStep::Complete(EtfTerm::List {
            elements: converted,
            tail: Box::new(value),
        })),
        DreamToEtfFrame::MapKey {
            pairs,
            index,
            converted,
        } => scan_map_value(pairs, index, value, converted, policy),
        DreamToEtfFrame::MapValue {
            pairs,
            index,
            key,
            mut converted,
        } => {
            converted.push((key, value));
            scan_map_key(pairs, index + 1, converted, policy)
        }
        DreamToEtfFrame::NewFun {
            header,
            env,
            next,
            mut converted,
        } => {
            converted.push(value);
            scan_new_fun(header, env, next, converted, policy)
        }
        DreamToEtfFrame::NativeRecord {
            module,
            name,
            is_exported,
            fields,
            next,
            pending_name,
            mut converted,
        } => {
            converted.push((pending_name, value));
            scan_native_record(
                DreamRecordScan {
                    module,
                    name,
                    is_exported,
                    fields,
                    next,
                    converted,
                },
                policy,
            )
        }
    }
}

fn dream_to_etf_inner(term: &Term) -> Result<EtfTerm, EtfError> {
    dream_to_etf_inner_with_policy(term, DreamToEtfPolicy::Strict)
}

fn dream_to_etf_inner_with_policy(
    term: &Term,
    policy: DreamToEtfPolicy,
) -> Result<EtfTerm, EtfError> {
    let mut parents: SmallVec<[DreamToEtfFrame<'_>; 8]> = SmallVec::new();
    let mut current = term;

    loop {
        let mut step = match dream_to_etf_leaf(current, policy)? {
            Some(value) => DreamToEtfStep::Complete(value),
            None => start_compound(current, policy)?,
        };
        loop {
            match step {
                DreamToEtfStep::Complete(value) => match parents.pop() {
                    Some(frame) => step = resume_frame(frame, value, policy)?,
                    None => return Ok(value),
                },
                DreamToEtfStep::Descend { child, frame } => {
                    parents.push(frame);
                    current = child;
                    break;
                }
            }
        }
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

/// Build a `Repr::Map` from key/value pairs, enforcing DREAM's map invariant:
/// pairs sorted by key in BEAM term order.
///
/// This mirrors `dreamvm-bif-maps::make_map_from_unsorted`, reimplemented here
/// because that helper lives in a higher layer. The sort key is `Term`'s `Ord`,
/// which is BEAM term order defined in `dreamvm-term`.
///
/// MAP_EXT conversion rejects duplicate keys before reaching this helper,
/// matching OTP's external decoder. DREAM then normalises the accepted pairs
/// to sorted key order, a BEAM-safe choice because map iteration order is an
/// implementation detail.
fn make_map(pairs: Vec<(Term, Term)>) -> Term {
    debug_assert_eq!(
        pairs
            .iter()
            .map(|(key, _)| key)
            .collect::<HashSet<_>>()
            .len(),
        pairs.len(),
        "MAP_EXT duplicate keys are rejected while converting each key"
    );
    Term::map_from_pairs(pairs)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{
        ExternalNodeLease, IdentityClassificationError, NodeIdentityReservation, NodeName,
        ReprView, Term,
    };

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    #[test]
    fn raw_and_vm_bound_generic_conversion_keep_distinct_identity_policies() {
        let atoms = atom_table();
        let domain = VmIdentityDomain::new();
        let etf = EtfTerm::Pid(erly_symbols::Pid::new(
            ErlAtom::known("nonode@nohost"),
            23,
            4,
            0,
        ));

        let raw = etf_to_dream(&etf, &atoms).unwrap();
        let ReprView::Pid(raw_pid) = raw.view() else {
            panic!("converted pid");
        };
        assert_eq!(raw_pid.local_parts(&domain), None);

        let bound = etf_to_dream_in_domain(&etf, &atoms, &domain, None).unwrap();
        let ReprView::Pid(bound_pid) = bound.view() else {
            panic!("converted pid");
        };
        assert_eq!(bound_pid.local_parts(&domain), Some((23, 4)));
    }

    #[test]
    fn generic_identity_policy_covers_exact_stale_foreign_nested_fun_and_bounds() {
        let atoms = atom_table();
        let domain = VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::exact(
            NodeName::parse("generic-current@identity.test").unwrap(),
            9,
        )
        .unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();

        let current = ErlAtom::known("generic-current@identity.test");
        let foreign = ErlAtom::known("generic-foreign@identity.test");
        let exact_pid = erly_symbols::Pid::new(current.clone(), 31, 4, 9);
        let stale_pid = erly_symbols::Pid::new(current.clone(), 32, 5, 8);
        let foreign_pid = erly_symbols::Pid::new(foreign.clone(), 33, 6, 7);
        let peer_lease = ExternalNodeLease::acquire_atom(foreign, 7);
        let fun = EtfNewFun {
            size: 0,
            arity: 0,
            uniq: [7; 16],
            index: 2,
            module: ErlAtom::known("identity_fun"),
            old_index: 3,
            old_uniq: 4,
            pid: exact_pid.clone(),
            free_vars: vec![EtfTerm::Pid(exact_pid.clone())],
        };
        let tree = EtfTerm::Tuple(vec![
            EtfTerm::Pid(exact_pid),
            EtfTerm::Pid(stale_pid.clone()),
            EtfTerm::Pid(foreign_pid.clone()),
            EtfTerm::new_fun(fun),
        ]);

        let raw = etf_to_dream(&tree, &atoms).unwrap();
        let ReprView::Tuple(raw_fields) = raw.view() else {
            panic!("raw tuple");
        };
        assert!(raw_fields.iter().take(3).all(
            |term| matches!(term.view(), ReprView::Pid(pid) if pid.local_parts(&domain).is_none())
        ));

        let bound = etf_to_dream_in_domain(&tree, &atoms, &domain, Some(&peer_lease)).unwrap();
        let ReprView::Tuple(fields) = bound.view() else {
            panic!("bound tuple");
        };
        assert!(matches!(
            fields[0].view(),
            ReprView::Pid(pid) if pid.local_parts(&domain) == Some((31, 4))
        ));
        assert!(matches!(
            fields[1].view(),
            ReprView::Pid(pid)
                if pid.local_parts(&domain).is_none() && pid.to_erly() == stale_pid
        ));
        assert!(matches!(
            fields[2].view(),
            ReprView::Pid(pid)
                if pid.local_parts(&domain).is_none()
                    && pid.to_erly() == foreign_pid
                    && pid.retains_external_lease(&peer_lease)
        ));
        let ReprView::Fun(fun) = fields[3].view() else {
            panic!("fun");
        };
        assert_eq!(
            fun.creator
                .as_ref()
                .and_then(|pid| pid.local_parts(&domain)),
            Some((0, 0))
        );
        assert!(matches!(
            fun.env[0].view(),
            ReprView::Pid(pid) if pid.local_parts(&domain) == Some((31, 4))
        ));

        let oversized = EtfTerm::Pid(erly_symbols::Pid::new(current, 1 << 28, 0, 9));
        assert!(matches!(
            etf_to_dream_in_domain(&oversized, &atoms, &domain, None),
            Err(EtfError::IdentityClassification(
                IdentityClassificationError::PidNumberOutOfRange
            ))
        ));
        let raw_oversized = etf_to_dream(&oversized, &atoms).unwrap();
        assert!(matches!(
            raw_oversized.view(),
            ReprView::Pid(pid) if pid.local_parts(&domain).is_none()
        ));
    }

    #[test]
    fn generic_port_and_reference_policy_matrix_covers_shapes_and_bounds() {
        const PID_MARKER: u32 = 1 << 16;
        const MAGIC_MARKER: u32 = 1 << 17;

        let atoms = atom_table();
        let domain = VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::exact(
            NodeName::parse("generic-kinds@identity.test").unwrap(),
            13,
        )
        .unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        let current = ErlAtom::known("generic-kinds@identity.test");
        let foreign = ErlAtom::known("generic-kinds-foreign@identity.test");
        let ordinary = [51, 0, 0];
        let magic = [52, MAGIC_MARKER, 0];
        let pid_ref = [53, PID_MARKER, 0, 0x43, 0];
        let tree = EtfTerm::Tuple(vec![
            EtfTerm::Port(erly_symbols::Port::new(current.clone(), 61, 13)),
            EtfTerm::Port(erly_symbols::Port::new(current.clone(), 62, 12)),
            EtfTerm::Port(erly_symbols::Port::new(foreign.clone(), 63, 7)),
            EtfTerm::Reference(erly_symbols::Ref::new(current.clone(), 13, &ordinary).unwrap()),
            EtfTerm::Reference(erly_symbols::Ref::new(current.clone(), 13, &magic).unwrap()),
            EtfTerm::Reference(erly_symbols::Ref::new(current.clone(), 13, &pid_ref).unwrap()),
            EtfTerm::Reference(erly_symbols::Ref::new(current.clone(), 12, &ordinary).unwrap()),
            EtfTerm::Reference(erly_symbols::Ref::new(foreign, 7, &ordinary).unwrap()),
        ]);
        let bound = etf_to_dream_in_domain(&tree, &atoms, &domain, None).unwrap();
        let ReprView::Tuple(fields) = bound.view() else {
            panic!("tuple");
        };
        assert!(matches!(
            fields[0].view(),
            ReprView::Port(port) if port.local_parts(&domain) == Some(61)
        ));
        assert!(matches!(
            fields[1].view(),
            ReprView::Port(port) if port.local_parts(&domain).is_none()
        ));
        assert!(matches!(
            fields[2].view(),
            ReprView::Port(port) if port.local_parts(&domain).is_none()
        ));
        for (index, expected) in [(3, &ordinary[..]), (4, &magic[..]), (5, &pid_ref[..])] {
            assert!(matches!(
                fields[index].view(),
                ReprView::Ref(reference)
                    if reference.local_parts(&domain) == Some(expected)
            ));
        }
        assert!(matches!(
            fields[6].view(),
            ReprView::Ref(reference) if reference.local_parts(&domain).is_none()
        ));
        assert!(matches!(
            fields[7].view(),
            ReprView::Ref(reference) if reference.local_parts(&domain).is_none()
        ));

        let raw = etf_to_dream(&tree, &atoms).unwrap();
        let ReprView::Tuple(raw_fields) = raw.view() else {
            panic!("raw tuple");
        };
        assert!(raw_fields.iter().all(|term| match term.view() {
            ReprView::Port(port) => port.local_parts(&domain).is_none(),
            ReprView::Ref(reference) => reference.local_parts(&domain).is_none(),
            _ => false,
        }));

        let oversized_port = EtfTerm::Port(erly_symbols::Port::new(current.clone(), 1 << 60, 13));
        assert!(matches!(
            etf_to_dream_in_domain(&oversized_port, &atoms, &domain, None),
            Err(EtfError::IdentityClassification(
                IdentityClassificationError::PortNumberOutOfRange
            ))
        ));
        assert!(etf_to_dream(&oversized_port, &atoms).is_ok());

        let oversized_ref =
            EtfTerm::Reference(erly_symbols::Ref::new(current.clone(), 13, &[1 << 18]).unwrap());
        assert!(matches!(
            etf_to_dream_in_domain(&oversized_ref, &atoms, &domain, None),
            Err(EtfError::IdentityClassification(
                IdentityClassificationError::ReferenceNumberOutOfRange
            ))
        ));
        assert!(etf_to_dream(&oversized_ref, &atoms).is_ok());

        let stale_oversized =
            EtfTerm::Reference(erly_symbols::Ref::new(current, 12, &[1 << 18]).unwrap());
        let stale = etf_to_dream_in_domain(&stale_oversized, &atoms, &domain, None).unwrap();
        assert!(matches!(
            stale.view(),
            ReprView::Ref(reference) if reference.local_parts(&domain).is_none()
        ));
    }

    #[test]
    fn nil_round_trips() {
        let at = atom_table();
        let etf = EtfTerm::Nil;
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.view(), ReprView::Nil));
        let back = dream_to_etf(&dream).unwrap();
        assert!(matches!(back, EtfTerm::Nil));
    }

    #[test]
    fn integer_round_trips() {
        // A value above 255 stays in the INTEGER_EXT path; 0..=255 canonicalise
        // to SmallInteger (see small_integer_canonicalizes).
        let at = atom_table();
        let etf = EtfTerm::Integer(4242);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.view(), ReprView::Int(4242)));
        let back = dream_to_etf(&dream).unwrap();
        assert!(matches!(back, EtfTerm::Integer(4242)));
    }

    #[test]
    fn small_integer_converts() {
        let at = atom_table();
        let etf = EtfTerm::SmallInteger(7);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.view(), ReprView::Int(7)));
    }

    #[test]
    fn small_integer_canonicalizes() {
        // dream_to_etf must emit SmallInteger (-> SMALL_INTEGER_EXT) for
        // 0..=255 to match OTP's canonical wire shape (DRIFT 1 fix).
        for v in [0i64, 7, 255] {
            let back = dream_to_etf(&Term::from(v)).unwrap();
            assert!(
                matches!(back, EtfTerm::SmallInteger(b) if b as i64 == v),
                "Int({v}) must encode as SmallInteger, got {back:?}"
            );
        }
        // 256 stays Integer.
        assert!(matches!(
            dream_to_etf(&Term::from(256i64)).unwrap(),
            EtfTerm::Integer(256)
        ));
    }

    #[test]
    fn generic_map_conversion_rejects_duplicate_keys_in_wire_order() {
        use std::cell::RefCell;

        let atom = |name: &str| EtfTerm::Atom(ErlAtom::from_utf8(name.as_bytes()).unwrap());
        let map = EtfTerm::Map(vec![
            (atom("key"), atom("first")),
            (atom("key"), atom("duplicate_value")),
            (atom("later_key"), atom("later_value")),
        ]);
        let seen = RefCell::new(Vec::new());
        let result = etf_to_dream_with_atom(&map, &|atom| {
            seen.borrow_mut().push(atom.as_str().to_string());
            unindexed_atom(atom)
        });

        assert!(matches!(
            result,
            Err(EtfError::Decode(erly_etf::DecodeError::DuplicateMapKey))
        ));
        assert_eq!(
            *seen.borrow(),
            ["key", "first", "key"],
            "duplicate rejection must stop before its value or later pairs are admitted"
        );
    }

    #[test]
    fn atom_round_trips() {
        let at = atom_table();
        let erl_atom = erly_symbols::Atom::from_utf8(b"hello").unwrap();
        let etf = EtfTerm::Atom(erl_atom);
        let dream = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Atom(idx) = dream.view() else {
            panic!("expected Atom repr");
        };
        assert_eq!(idx.atom().as_str(), "hello");
        let back = dream_to_etf(&dream).unwrap();
        let EtfTerm::Atom(a) = &back else {
            panic!("expected ETF Atom");
        };
        assert_eq!(a.as_str(), "hello");
    }

    #[test]
    fn map_round_trips() {
        // MAP_EXT support is additive over the old distribution copy, which
        // rejected maps. Phoenix needs it for term_to_binary of stored state.
        let at = atom_table();
        let k = at.intern("key").unwrap();
        let dream_in = make_map(vec![(Term::atom_indexed(k), Term::from(42i64))]);
        let etf = dream_to_etf(&dream_in).unwrap();
        assert!(matches!(etf, EtfTerm::Map(_)), "got {etf:?}");
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out, "map round-trip preserves value");
    }

    #[test]
    fn bigint_round_trips() {
        let at = atom_table();
        let n: NumBigInt = NumBigInt::from(1u64) << 64; // 2^64, doesn't fit i64
        let dream_in = Term::bigint(n.clone());
        let etf = dream_to_etf(&dream_in).unwrap();
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert!(dream_out.is_bigint(), "2^64 stays BigInt");
        assert_eq!(dream_in, dream_out);
    }

    /// Sub-byte bitstring round-trips via BIT_BINARY_EXT (tag 77):
    /// `Repr::BitBinary` <-> `EtfTerm::BitBinary`.
    ///
    /// The 3-bit value `<<5:3>>` stores its significant bits MSB-first in the
    /// single backing byte: bits `101` left-aligned = `0b1010_0000` = 160. The
    /// ETF wire form carries `(bytes=[160], bits_in_last_byte=3)`. OTP probed
    /// (29.0.5): `term_to_binary(<<5:3>>)` = `<<131,77,0,0,0,1,3,160>>`.
    ///
    /// OTP source: `erts/emulator/beam/external.c` BIT_BINARY_EXT enc/dec;
    /// `external.h` `BIT_BINARY_EXT` (tag 77).
    #[test]
    fn sub_byte_bitstring_round_trips() {
        use std::sync::Arc;
        let at = atom_table();
        // <<5:3>>: 3 significant bits, value 5 = 0b101, stored MSB-first as 0xA0.
        let data: Arc<[u8]> = Arc::from([0b1010_0000u8].as_slice());
        let dream_in = Term::bitstring(data, 0, 3);
        // Canonical-repr invariant: a 3-bit value is genuinely sub-byte.
        assert!(dream_in.as_bit_binary().is_some(), "got {dream_in:?}");

        // DREAM -> ETF: tag 77 with the canonical (bytes, bits_in_last_byte).
        let etf = dream_to_etf(&dream_in).unwrap();
        let EtfTerm::BitBinary(ref bb) = etf else {
            panic!("expected EtfTerm::BitBinary, got {etf:?}");
        };
        assert_eq!(bb.bytes(), &[0b1010_0000u8]);
        assert_eq!(bb.bits_in_last_byte(), 3);

        // ETF -> DREAM: back to the same sub-byte value.
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out, "tag-77 round-trip preserves value");
    }

    /// A multi-byte sub-byte bitstring (`<<0:9>>`: one full byte + 1 bit)
    /// round-trips. OTP probed: `term_to_binary(<<0:9>>)` =
    /// `<<131,77,0,0,0,2,1,0,0>>` (Len=2 bytes, bits=1, data=[0,0]).
    #[test]
    fn multi_byte_sub_byte_bitstring_round_trips() {
        use std::sync::Arc;
        let at = atom_table();
        // <<0:9>>: 9 zero bits across 2 bytes, last byte carries 1 bit.
        let data: Arc<[u8]> = Arc::from([0u8, 0u8].as_slice());
        let dream_in = Term::bitstring(data, 0, 9);
        assert!(dream_in.as_bit_binary().is_some(), "got {dream_in:?}");
        let etf = dream_to_etf(&dream_in).unwrap();
        let EtfTerm::BitBinary(ref bb) = etf else {
            panic!("expected EtfTerm::BitBinary, got {etf:?}");
        };
        assert_eq!(bb.bytes().len(), 2);
        assert_eq!(bb.bits_in_last_byte(), 1);
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out);
    }

    /// A byte-aligned value never reaches tag 77: the canonical-repr invariant
    /// demotes it to `Repr::Binary`, which encodes as BINARY_EXT (tag 109).
    /// OTP probed: `term_to_binary(<<255:8>>)` = `<<131,109,0,0,0,1,255>>`.
    #[test]
    fn byte_aligned_value_does_not_reach_bit_binary() {
        let dream = Term::binary(vec![255]);
        let etf = dream_to_etf(&dream).unwrap();
        assert!(
            matches!(etf, EtfTerm::Binary(_)),
            "byte-aligned encodes as BINARY_EXT, got {etf:?}"
        );
    }

    #[test]
    fn nonvalue_encoding_returns_error() {
        let nv = Term::NON_VALUE;
        assert!(matches!(
            dream_to_etf(&nv),
            Err(EtfError::UnsupportedTermShape { .. })
        ));
    }

    /// A native record (OTP 29 typed records) round-trips DREAM -> ETF -> DREAM
    /// through the RECORD_EXT (tag 67) codec: module, name, export flag, and the
    /// definition-ordered `(field_name, value)` pairs are all preserved.
    #[test]
    fn native_record_round_trips_dream_etf_dream() {
        let at = atom_table();
        let mk_idx = |n: &str| AtomIndex::pack(ErlAtom::from_utf8(n.as_bytes()).unwrap(), 0, 0);
        let original = Term::native_record(dreamvm_term::NativeRecord {
            module: mk_idx("xrec_defs"),
            name: mk_idx("vec"),
            is_exported: true,
            fields: vec![
                (mk_idx("x"), Term::int(11)),
                (mk_idx("y"), Term::int(22)),
                (mk_idx("z"), Term::int(100)),
            ],
        });

        // DREAM -> ETF: must build an EtfTerm::NativeRecord (not an error).
        let etf = dream_to_etf(&original).expect("record encodes to RECORD_EXT");
        let EtfTerm::NativeRecord(ref er) = etf else {
            panic!("expected EtfTerm::NativeRecord, got {etf:?}");
        };
        assert_eq!(er.module.as_str(), "xrec_defs");
        assert_eq!(er.name.as_str(), "vec");
        assert!(er.is_exported);
        let field_names: Vec<&str> = er.fields.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(field_names, ["x", "y", "z"], "definition order preserved");

        // ETF -> DREAM: reconstruct an equal native record.
        let back = etf_to_dream(&etf, &at).expect("RECORD_EXT decodes to a native record");
        assert_eq!(back, original, "record survives the ETF round-trip");
    }

    /// ETF Port round-trip: `Repr::Port` <-> `EtfTerm::Port` via V4_PORT_EXT
    /// (tag 120). erly-etf's encoder always emits V4_PORT_EXT regardless of
    /// the legacy tag that was decoded (NEW_PORT_EXT tag 89 is widened to the
    /// V4 shape on the way in).
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` port path
    /// (emits V4_PORT_EXT) + `dec_term` tags 120/89.
    #[test]
    fn round_trip_port() {
        let at = atom_table();
        let node = ErlAtom::from_utf8(b"nonode@nohost").unwrap();
        let erl_port = ErlPort::new(node, 42u64, 0u32);
        let etf_in = EtfTerm::Port(erl_port.clone());

        // ETF -> DREAM
        let dream = etf_to_dream(&etf_in, &at).unwrap();
        let ReprView::Port(dp) = dream.view() else {
            panic!("expected Repr::Port, got {:?}", dream);
        };
        assert_eq!(dp.to_erly(), erl_port);

        // DREAM -> ETF
        let etf_out = dream_to_etf(&dream).unwrap();
        let EtfTerm::Port(ref out_port) = etf_out else {
            panic!("expected EtfTerm::Port, got {etf_out:?}");
        };
        assert_eq!(out_port, &erl_port, "round-trip preserves Port identity");
    }

    /// External `fun M:F/A` round-trips via EXPORT_EXT (tag 113).
    ///
    /// OTP encodes `fun erlang:length/1` as EXPORT_EXT and decodes it back to
    /// an external fun. DREAM must do the same; before this fix the encoder
    /// rejected every `Repr::Fun`.
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` / `dec_term`
    /// EXPORT_EXT arms.
    #[test]
    fn external_fun_round_trips() {
        let at = atom_table();
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"erlang").unwrap(), 0, 0);
        let function = AtomIndex::pack(ErlAtom::from_utf8(b"length").unwrap(), 0, 0);
        let dream_in = Term::fun(FunClosure {
            module,
            function,
            arity: 1,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });

        let etf = dream_to_etf(&dream_in).unwrap();
        assert!(matches!(etf, EtfTerm::Export(_)), "got {etf:?}");
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Fun(c) = dream_out.view() else {
            panic!("expected Repr::Fun, got {dream_out:?}");
        };
        assert_eq!(c.module.atom().as_str(), "erlang");
        assert_eq!(c.function.atom().as_str(), "length");
        assert_eq!(c.arity, 1);
        assert_eq!(c.kind, FunKind::External);
    }

    /// Local closure round-trips via NEW_FUN_EXT (tag 112) when it carries the
    /// 16-byte MD5 `uniq` and a VM identity anchor for the init pid.
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` / `dec_term`
    /// NEW_FUN_EXT arms.
    #[test]
    fn local_fun_round_trips() {
        let at = atom_table();
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"mymod").unwrap(), 0, 0);
        let creator = DreamPid::external(erly_symbols::Pid::new(
            ErlAtom::from_utf8(b"nonode@nohost").unwrap(),
            7,
            0,
            0,
        ));
        let dream_in = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: vec![Term::from(42i64)],
            index: 3,
            old_index: -17,
            old_uniq: 99,
            new_uniq: Some(Box::new([0xABu8; 16])),
            kind: FunKind::Local,
            creator: Some(creator),
        });

        let etf = dream_to_etf(&dream_in).unwrap();
        let EtfTerm::NewFun(ref wire_fun) = etf else {
            panic!("got {etf:?}");
        };
        assert_eq!(wire_fun.index, 3);
        assert_eq!(wire_fun.old_index, -17);
        assert_eq!(wire_fun.pid.id(), 0);
        assert_eq!(wire_fun.pid.serial(), 0);
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Fun(c) = dream_out.view() else {
            panic!("expected Repr::Fun, got {dream_out:?}");
        };
        assert_eq!(c.module.atom().as_str(), "mymod");
        assert_eq!(c.arity, 0);
        assert_eq!(c.index, 3);
        assert_eq!(c.old_index, -17);
        assert_eq!(c.kind, FunKind::Local);
        assert_eq!(c.new_uniq.as_deref(), Some(&[0xABu8; 16]));
        assert_eq!(c.env, vec![Term::from(42i64)]);
        assert_eq!(c.creator.as_ref().map(DreamPid::id), Some(0));
        assert_eq!(c.creator.as_ref().map(DreamPid::serial), Some(0));
    }

    /// A local closure missing its MD5 `uniq` cannot be encoded: NEW_FUN_EXT
    /// needs the digest and DREAM must not fabricate it.
    #[test]
    fn local_fun_without_uniq_is_error() {
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"mymod").unwrap(), 0, 0);
        let dream_in = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        assert!(matches!(
            dream_to_etf(&dream_in),
            Err(EtfError::UnsupportedTermShape { .. })
        ));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn owned_conversion_consumes_portable_immediates() {
        assert_eq!(
            owned_to_etf(OwnedTerm::portable_small(255).unwrap()).unwrap(),
            EtfTerm::SmallInteger(255)
        );
        assert_eq!(
            owned_to_etf(OwnedTerm::portable_small(-37).unwrap()).unwrap(),
            EtfTerm::Integer(-37)
        );
        assert_eq!(
            owned_to_etf(OwnedTerm::portable_atom(ErlAtom::known("normal"))).unwrap(),
            EtfTerm::Atom(ErlAtom::known("normal"))
        );
        assert_eq!(
            owned_to_etf(OwnedTerm::portable_nil()).unwrap(),
            EtfTerm::Nil
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn etf_from_owned_events(events: Vec<OwnedTermVisitEvent>) -> EtfTerm {
        let mut visitor = OwnedEtfVisitor::default();
        for event in events {
            visitor
                .visit(event)
                .unwrap_or_else(|error| panic!("owned event must convert: {error}"));
        }
        visitor.finish().unwrap()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn owned_event_builder_preserves_nested_wire_shapes() {
        let pid = DreamPid::external(erly_symbols::Pid::new(
            ErlAtom::known("peer@example"),
            41,
            7,
            3,
        ));
        let value = etf_from_owned_events(vec![
            OwnedTermVisitEvent::BeginTuple { arity: 7 },
            OwnedTermVisitEvent::Float(-0.0),
            OwnedTermVisitEvent::BigInt {
                sign: FragmentBigIntSign::Negative,
                limbs: vec![9, 1].into_boxed_slice(),
            },
            OwnedTermVisitEvent::Pid(pid.clone()),
            OwnedTermVisitEvent::Binary {
                bytes: vec![0xA8],
                tail_bits: 5,
            },
            OwnedTermVisitEvent::BeginMap { pair_count: 1 },
            OwnedTermVisitEvent::Atom(ErlAtom::known("answer")),
            OwnedTermVisitEvent::Small(42),
            OwnedTermVisitEvent::End,
            OwnedTermVisitEvent::BeginFun(OwnedTermFunHeader {
                kind: FunKind::External,
                module: ErlAtom::known("erlang"),
                function: ErlAtom::known("length"),
                arity: 1,
                fun_label: u32::MAX,
                index: 0,
                old_index: 0,
                old_uniq: 0,
                new_uniq: None,
                creator: None,
                env_len: 0,
            }),
            OwnedTermVisitEvent::End,
            OwnedTermVisitEvent::BeginNativeRecord(OwnedTermNativeRecordHeader {
                module: ErlAtom::known("record_defs"),
                name: ErlAtom::known("sample"),
                is_exported: true,
                field_names: vec![ErlAtom::known("field")].into_boxed_slice(),
            }),
            OwnedTermVisitEvent::Small(17),
            OwnedTermVisitEvent::End,
            OwnedTermVisitEvent::End,
        ]);

        let EtfTerm::Tuple(ref fields) = value else {
            panic!("owned compound conversion must preserve its tuple root");
        };
        assert_eq!(fields.len(), 7);
        assert_eq!(fields[0], EtfTerm::Float(EtfFloat::try_from(-0.0).unwrap()));
        assert_eq!(
            fields[1],
            bigint_to_etf(&NumBigInt::new(NumSign::Minus, vec![9, 0, 1]))
        );
        assert_eq!(fields[2], EtfTerm::Pid(pid.to_erly()));
        assert!(matches!(fields[3], EtfTerm::BitBinary(_)));
        assert_eq!(
            fields[4],
            EtfTerm::Map(vec![(
                EtfTerm::Atom(ErlAtom::known("answer")),
                EtfTerm::SmallInteger(42),
            )])
        );
        assert!(matches!(fields[5], EtfTerm::Export(_)));
        let EtfTerm::NativeRecord(record) = &fields[6] else {
            panic!("native record must remain a native record");
        };
        assert_eq!(record.fields[0].0.as_str(), "field");
        assert_eq!(record.fields[0].1, EtfTerm::SmallInteger(17));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn owned_event_builder_flattens_proper_and_improper_cons_runs() {
        let proper = etf_from_owned_events(vec![
            OwnedTermVisitEvent::BeginCons,
            OwnedTermVisitEvent::Small(1),
            OwnedTermVisitEvent::BeginCons,
            OwnedTermVisitEvent::Small(2),
            OwnedTermVisitEvent::Nil,
            OwnedTermVisitEvent::End,
            OwnedTermVisitEvent::End,
        ]);
        assert_eq!(
            proper,
            EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(2)],
                tail: Box::new(EtfTerm::Nil),
            }
        );

        let improper = etf_from_owned_events(vec![
            OwnedTermVisitEvent::BeginCons,
            OwnedTermVisitEvent::Small(1),
            OwnedTermVisitEvent::Atom(ErlAtom::known("tail")),
            OwnedTermVisitEvent::End,
        ]);
        assert_eq!(
            improper,
            EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(1)],
                tail: Box::new(EtfTerm::Atom(ErlAtom::known("tail"))),
            }
        );
    }
}
