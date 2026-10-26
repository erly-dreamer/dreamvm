//! Lexical projections over an exact map-key semantic source.
//!
//! These readers decode the shapes the BIF layer consumes (iodata, socket
//! addresses and control messages, owner-resource maps, function arities)
//! from any [`ExactMapKeySemanticSource`]. They sit beside the persistent
//! map store because they share its source contract, but they own no map
//! state.

use super::*;

/// Project only the exact bit extent of one semantic binary.
///
/// Writable construction uses this during its sizing pass. No payload byte,
/// owner capability, or storage coordinate crosses the projection boundary.
pub(in crate::execution_word) fn lexical_binary_bit_len<Source>(
    source: &Source,
) -> Result<Option<u64>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Binary(binary)) => Some(binary.bit_len()),
        _ => None,
    })
}

pub(in crate::execution_word) fn lexical_push_binary<Source>(
    source: &Source,
    builder: &mut BinaryBuilder,
    size_bits: Option<usize>,
    unit: u32,
) -> Result<Result<u64, BuildError>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let SemanticValue::Scalar(SemanticScalar::Binary(binary)) = source.root_value()? else {
        return Ok(Err(BuildError::Badarg(ValueFail::Type)));
    };
    if let SemanticBinary::Borrowed {
        data,
        bit_start,
        bit_len,
    }
    | SemanticBinary::Leased {
        data,
        bit_start,
        bit_len,
    } = binary
    {
        let available =
            usize::try_from(bit_len).map_err(|_| PersistentMapRejection::CounterOverflow)?;
        let take_bits = size_bits.unwrap_or(available);
        if bit_start.is_multiple_of(8)
            && take_bits.is_multiple_of(8)
            && take_bits <= available
            && (size_bits.is_some() || unit <= 1 || available.is_multiple_of(unit as usize))
        {
            let start = usize::try_from(bit_start / 8)
                .map_err(|_| PersistentMapRejection::CounterOverflow)?;
            let end = start
                .checked_add(take_bits / 8)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let bytes = data
                .get(start..end)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            return Ok(builder
                .push_selected_bytes(bytes)
                .map(|()| take_bits as u64));
        }
    }
    Ok(
        builder.push_selected_semantic_bitstring(binary.bit_len(), size_bits, unit, |start| {
            binary.chunk_bits(start)
        }),
    )
}

pub(in crate::execution_word) fn lexical_push_integer<Source>(
    source: &Source,
    builder: &mut BinaryBuilder,
    num_bits: usize,
    flags: BuildFlags,
) -> Result<Result<(), BuildError>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Small(value)) => builder.push_selected_integer_limbs(
            Some(value.value()),
            value.value() < 0,
            0,
            |_| None,
            num_bits,
            flags,
        ),
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) => builder
            .push_selected_integer_limbs(
                None,
                value.negative(),
                value.limb_count(),
                |index| value.limb(index),
                num_bits,
                flags,
            ),
        _ => Err(BuildError::Badarg(ValueFail::Type)),
    })
}

pub(in crate::execution_word) fn lexical_push_float<Source>(
    source: &Source,
    builder: &mut BinaryBuilder,
    num_bits: usize,
    flags: BuildFlags,
) -> Result<Result<(), BuildError>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    if !matches!(num_bits, 16 | 32 | 64) {
        return Ok(Err(BuildError::Badarg(ValueFail::Invalid)));
    }
    let value = match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Small(value)) => value.value() as f64,
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) => {
            let Some(value) = value.to_f64() else {
                return Ok(Err(BuildError::Badarg(ValueFail::NoFloat)));
            };
            value
        }
        SemanticValue::Scalar(SemanticScalar::Float(value)) => f64::from_bits(value.0),
        _ => return Ok(Err(BuildError::Badarg(ValueFail::Type))),
    };
    Ok(builder.push_selected_float_value(value, num_bits, flags))
}

pub(in crate::execution_word) fn lexical_term_class<Source>(
    source: &Source,
) -> Result<LexicalTermClass, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(scalar) => match scalar {
            SemanticScalar::Small(_) | SemanticScalar::BigInt(_) => LexicalTermClass::Integer,
            SemanticScalar::Float(_) => LexicalTermClass::Float,
            SemanticScalar::Atom(_) => LexicalTermClass::Atom,
            SemanticScalar::LocalIdentity(identity) => match identity {
                SemanticLocalIdentity::Ref { .. } => LexicalTermClass::Reference,
                SemanticLocalIdentity::Port { .. } => LexicalTermClass::Port,
                SemanticLocalIdentity::Pid { .. } => LexicalTermClass::Pid,
            },
            SemanticScalar::ExternalIdentity(identity) => match identity.kind() {
                ObjectKind::Ref => LexicalTermClass::Reference,
                ObjectKind::Port => LexicalTermClass::Port,
                ObjectKind::Pid => LexicalTermClass::Pid,
                _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
            },
            SemanticScalar::CanonicalIdentity(identity) => match identity.value {
                SemanticLocalIdentity::Ref { .. } => LexicalTermClass::Reference,
                SemanticLocalIdentity::Port { .. } => LexicalTermClass::Port,
                SemanticLocalIdentity::Pid { .. } => LexicalTermClass::Pid,
            },
            SemanticScalar::Resource(_) => LexicalTermClass::Resource,
            SemanticScalar::Binary(binary) => LexicalTermClass::Binary {
                bit_len: binary.bit_len(),
            },
            SemanticScalar::EmptyTuple => LexicalTermClass::Tuple { arity: 0 },
            SemanticScalar::Nil => LexicalTermClass::Nil,
        },
        SemanticValue::Object(object) => match source.object_header(object)? {
            SemanticObjectHeader::FunLocal { .. } | SemanticObjectHeader::FunExternal { .. } => {
                LexicalTermClass::Function
            }
            SemanticObjectHeader::Tuple { arity } => LexicalTermClass::Tuple { arity },
            SemanticObjectHeader::NativeRecord { field_count, .. } => {
                LexicalTermClass::NativeRecord {
                    fields: field_count,
                }
            }
            SemanticObjectHeader::Cons => LexicalTermClass::ListCell,
            SemanticObjectHeader::Map { pair_count, .. } => {
                LexicalTermClass::Map { pairs: pair_count }
            }
        },
    })
}

pub(in crate::execution_word) fn lexical_otp_utf_sizing_role<Source>(
    source: &Source,
) -> Result<OtpUtfSizingRole, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let scalar = match source.root_value()? {
        SemanticValue::Scalar(scalar) => scalar,
        SemanticValue::Object(_) => return Ok(OtpUtfSizingRole::High),
    };
    Ok(match scalar {
        SemanticScalar::Small(value) => OtpUtfSizingRole::Small(value.value()),
        SemanticScalar::Atom(name) => OtpUtfSizingRole::Atom(
            Atom::from_utf8(name.as_bytes())
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
        ),
        SemanticScalar::EmptyTuple => OtpUtfSizingRole::High,
        SemanticScalar::Nil => OtpUtfSizingRole::Nil,
        SemanticScalar::LocalIdentity(identity) => match identity {
            SemanticLocalIdentity::Pid { id, serial } => {
                OtpUtfSizingRole::InternalPid { id, serial }
            }
            SemanticLocalIdentity::Port { id } => OtpUtfSizingRole::InternalPort { id },
            SemanticLocalIdentity::Ref { .. } => OtpUtfSizingRole::High,
        },
        SemanticScalar::CanonicalIdentity(identity) if identity.internal => match identity.value {
            SemanticLocalIdentity::Pid { id, serial } => {
                OtpUtfSizingRole::InternalPid { id, serial }
            }
            SemanticLocalIdentity::Port { id } => OtpUtfSizingRole::InternalPort { id },
            SemanticLocalIdentity::Ref { .. } => OtpUtfSizingRole::High,
        },
        SemanticScalar::BigInt(_)
        | SemanticScalar::Float(_)
        | SemanticScalar::ExternalIdentity(_)
        | SemanticScalar::CanonicalIdentity(_)
        | SemanticScalar::Resource(_)
        | SemanticScalar::Binary(_) => OtpUtfSizingRole::High,
    })
}

type LexicalAtomMapScalar = (Option<Atom>, Option<i64>);

/// Source-free native-resource descriptor fields read from one canonical map.
#[doc(hidden)]
pub struct RegionSetOwnerResourceMapFields {
    /// Missing owner differs from an existing nonmatching or non-PID owner.
    pub owner_matches: Option<bool>,
    /// Whether the named resource field exists.
    pub resource_present: bool,
    /// Exact existing opaque resource identity, when the field is a resource.
    pub resource: Option<ResourceRef>,
    /// Whether the named optional buffer field exists.
    pub buffer_present: bool,
    /// Exact existing optional buffer resource identity.
    pub buffer: Option<ResourceRef>,
    /// Missing numeric field differs from an existing nonnumeric field.
    pub number: Option<Option<super::super::region_set::RegionSetNumber>>,
}

pub(in crate::execution_word) fn lexical_owner_resource_map_fields<Source>(
    source: &Source,
    expected: &crate::Pid,
    keys: [&Atom; 4],
    read_number: bool,
    charge: &mut impl FnMut(usize),
) -> Result<Option<RegionSetOwnerResourceMapFields>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    charge(8);
    let SemanticValue::Object(map) = source.root_value()? else {
        return Ok(None);
    };
    let SemanticObjectHeader::Map { pair_count, .. } = source.object_header(map)? else {
        return Ok(None);
    };
    charge(
        pair_count
            .checked_mul(9)
            .ok_or(PersistentMapRejection::CounterOverflow)?,
    );
    // All source-free output slots exist before an immutable owner is cloned.
    let mut result = RegionSetOwnerResourceMapFields {
        owner_matches: None,
        resource_present: false,
        resource: None,
        buffer_present: false,
        buffer: None,
        number: None,
    };
    let mut resource_identity = None;
    let mut buffer_identity = None;
    let expected =
        SemanticCanonicalIdentity::pid(expected, expected.node_atom(), expected.creation());
    for pass in 0..3 {
        if pass > 0 && result.owner_matches != Some(true) {
            break;
        }
        if pass == 2 && (!read_number || !result.buffer_present) {
            break;
        }
        source.visit_map_pairs(map, pair_count, &mut |index, key, value| {
            let SemanticValue::Scalar(SemanticScalar::Atom(key)) = key else {
                return Ok(true);
            };
            let Some(role) = keys.iter().position(|candidate| candidate.as_str() == key) else {
                return Ok(true);
            };
            if match pass {
                0 => role != 0,
                1 => role == 0 || role == 3,
                _ => role != 3,
            } {
                return Ok(true);
            }
            let value_slot_index = pair_count
                .checked_add(index)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            match (role, value) {
                (0, SemanticValue::Scalar(SemanticScalar::CanonicalIdentity(identity))) => {
                    result.owner_matches =
                        Some(identity.compare_same_family(&expected) == Ordering::Equal);
                }
                (0, SemanticValue::Scalar(SemanticScalar::LocalIdentity(identity))) => {
                    result.owner_matches =
                        Some(expected.compare_local(&identity) == Ordering::Equal);
                }
                (0, SemanticValue::Scalar(SemanticScalar::ExternalIdentity(identity))) => {
                    result.owner_matches = Some(
                        compare_external_to_canonical(&identity, &expected) == Ordering::Equal,
                    );
                }
                (0, _) => result.owner_matches = Some(false),
                (1, value) => {
                    result.resource_present = true;
                    if let SemanticValue::Scalar(SemanticScalar::Resource(resource)) = value {
                        resource_identity = Some(resource);
                    } else if let Some(resource) =
                        source.object_field_magic_resource(map, value_slot_index)?
                    {
                        resource_identity = Some(resource);
                    }
                }
                (2, value) => {
                    result.buffer_present = true;
                    if let SemanticValue::Scalar(SemanticScalar::Resource(resource)) = value {
                        buffer_identity = Some(resource);
                    } else if let Some(resource) =
                        source.object_field_magic_resource(map, value_slot_index)?
                    {
                        buffer_identity = Some(resource);
                    }
                }
                (3, value) => {
                    use super::super::region_set::RegionSetNumber;
                    result.number = Some(match value {
                        SemanticValue::Scalar(SemanticScalar::Small(value)) => {
                            Some(RegionSetNumber::Small(value.value()))
                        }
                        SemanticValue::Scalar(SemanticScalar::Float(value)) => {
                            Some(RegionSetNumber::Float(f64::from_bits(value.0)))
                        }
                        SemanticValue::Scalar(SemanticScalar::BigInt(value)) => {
                            let digits_len = value
                                .limb_count()
                                .checked_mul(2)
                                .ok_or(PersistentMapRejection::CounterOverflow)?;
                            charge(digits_len);
                            let mut digits = Vec::new();
                            digits.try_reserve_exact(digits_len).map_err(|_| {
                                PersistentMapRejection::Storage {
                                    stage: "native-resource map numeric projection",
                                }
                            })?;
                            for limb in 0..value.limb_count() {
                                let limb = value
                                    .limb(limb)
                                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                                digits.push(limb as u32);
                                digits.push((limb >> 32) as u32);
                            }
                            let sign = if value.negative() {
                                NumBigIntSign::Minus
                            } else {
                                NumBigIntSign::Plus
                            };
                            Some(RegionSetNumber::BigInt(NumBigInt::from_slice(
                                sign, &digits,
                            )))
                        }
                        _ => None,
                    });
                }
                _ => unreachable!("the requested map field role is in the fixed cohort"),
            }
            Ok(true)
        })?;
    }
    // All validation and fallible numeric storage precede either resource clone.
    result.resource = resource_identity.map(SemanticResourceIdentity::clone_resource);
    result.buffer = buffer_identity.map(SemanticResourceIdentity::clone_resource);
    Ok(Some(result))
}

/// Project one atom-keyed map value into the scalar families needed by a
/// bounded lexical admission parser.
///
/// Map fields are stored as every key followed by every value. The caller
/// supplies a hard pair limit before this helper inspects a key, so a
/// purpose-specific admission path cannot turn an arbitrary caller map into
/// unbounded scheduler work. `Some((Some(atom), None))` is an atom value,
/// `Some((None, Some(small)))` is a small integer, and
/// `Some((None, None))` is every other value family. `None` means the source
/// is not a map, exceeds the bound, or has no exact atom key.
pub(in crate::execution_word) fn lexical_atom_map_scalar<Source>(
    source: &Source,
    key: &str,
    pair_limit: usize,
) -> Result<Option<LexicalAtomMapScalar>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let SemanticValue::Object(map) = source.root_value()? else {
        return Ok(None);
    };
    let SemanticObjectHeader::Map { pair_count, .. } = source.object_header(map)? else {
        return Ok(None);
    };
    if pair_count > pair_limit {
        return Ok(None);
    }
    let mut selected = None;
    source.visit_map_pairs(map, pair_count, &mut |_index, candidate, value| {
        if !matches!(candidate, SemanticValue::Scalar(SemanticScalar::Atom(candidate)) if candidate == key) {
            return Ok(true);
        }
        selected = Some(match value {
            SemanticValue::Scalar(SemanticScalar::Atom(value)) => (
                Some(
                    Atom::from_utf8(value.as_bytes())
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                ),
                None,
            ),
            SemanticValue::Scalar(SemanticScalar::Small(value)) => (None, Some(value.value())),
            _ => (None, None),
        });
        Ok(false)
    })?;
    Ok(selected)
}

/// Source-free lexical roles of a bounded map pair. A caller may inspect
/// these after the owner read ends without retaining a Fragment or a word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexicalBoundedMapField {
    /// Exact canonical atom identity.
    Atom(Atom),
    /// Signed small integer value.
    Small(i64),
    /// Tuple containing only small integer fields.
    SmallTuple(Box<[i64]>),
    /// Complete bytes of the bounded binary projection.
    Binary(Box<[u8]>),
    /// A valid field outside these source-free scalar shapes.
    Other,
}

pub(in crate::execution_word) fn lexical_bounded_map_field<Source>(
    source: &Source,
    value: SemanticValue<'_, Source::Object>,
    tuple_limit: usize,
) -> Result<LexicalBoundedMapField, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    match value {
        SemanticValue::Scalar(SemanticScalar::Atom(name)) => Ok(LexicalBoundedMapField::Atom(
            Atom::from_utf8(name.as_bytes())
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
        )),
        SemanticValue::Scalar(SemanticScalar::Small(value)) => {
            Ok(LexicalBoundedMapField::Small(value.value()))
        }
        SemanticValue::Scalar(SemanticScalar::EmptyTuple) => {
            Ok(LexicalBoundedMapField::SmallTuple(Box::new([])))
        }
        SemanticValue::Scalar(SemanticScalar::Binary(binary)) => {
            // The ioctl sockaddr maps use binary path/native data of at most
            // 255 bytes. Larger binaries cannot be consumed by that boundary.
            if binary.bit_len() % 8 != 0 || binary.bit_len() > 255 * 8 {
                return Ok(LexicalBoundedMapField::Other);
            }
            let (bytes, _) = copy_semantic_binary(binary)?;
            Ok(LexicalBoundedMapField::Binary(bytes.into_boxed_slice()))
        }
        SemanticValue::Object(object) => {
            let SemanticObjectHeader::Tuple { arity } = source.object_header(object)? else {
                return Ok(LexicalBoundedMapField::Other);
            };
            if arity > tuple_limit {
                return Ok(LexicalBoundedMapField::Other);
            }
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(arity)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "bounded lexical map tuple",
                })?;
            for index in 0..arity {
                let SemanticValue::Scalar(SemanticScalar::Small(value)) =
                    source.object_field_value(object, index)?
                else {
                    return Ok(LexicalBoundedMapField::Other);
                };
                fields.push(value.value());
            }
            Ok(LexicalBoundedMapField::SmallTuple(
                fields.into_boxed_slice(),
            ))
        }
        SemanticValue::Scalar(_) => Ok(LexicalBoundedMapField::Other),
    }
}

pub(in crate::execution_word) fn lexical_bounded_persistent_root(
    root: &PersistentRoot,
    tuple_limit: usize,
) -> Result<LexicalBoundedMapField, PersistentMapRejection> {
    if matches!(root.project(), Ok(PersistentRootProjection::NestedMap)) {
        return Ok(LexicalBoundedMapField::Other);
    }
    let source = PersistentRootSemanticSource::new(root)?;
    lexical_bounded_map_field(&source, source.root_value()?, tuple_limit)
}

pub(in crate::execution_word) fn lexical_visit_projected_list<
    'source,
    Source: ExactMapKeySemanticSource,
>(
    source: &'source Source,
    mut value: SemanticValue<'source, Source::Object>,
    tuple_limit: usize,
    visit: &mut impl FnMut(LexicalBoundedMapField) -> bool,
) -> Result<super::super::region_set::RegionSetListVisit, PersistentMapRejection> {
    let mut seen = std::collections::HashSet::new();
    let mut elements = 0usize;
    loop {
        let object = match value {
            SemanticValue::Scalar(SemanticScalar::Nil) => {
                return Ok(super::super::region_set::RegionSetListVisit::Proper { elements });
            }
            SemanticValue::Object(object)
                if matches!(source.object_header(object)?, SemanticObjectHeader::Cons) =>
            {
                object
            }
            _ => return Ok(super::super::region_set::RegionSetListVisit::Improper { elements }),
        };
        seen.try_reserve(1)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "lexical map list visit",
            })?;
        if !seen.insert(object) {
            return Ok(super::super::region_set::RegionSetListVisit::Cycle { elements });
        }
        let head = source.object_field_value(object, 0)?;
        let projected = lexical_bounded_map_field(source, head, tuple_limit)?;
        if !visit(projected) {
            return Ok(super::super::region_set::RegionSetListVisit::Stopped { elements });
        }
        elements = elements
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        value = source.object_field_value(object, 1)?;
    }
}

pub(in crate::execution_word) fn lexical_visit_persistent_list(
    root: &PersistentRoot,
    tuple_limit: usize,
    visit: &mut impl FnMut(LexicalBoundedMapField) -> bool,
) -> Result<super::super::region_set::RegionSetListVisit, PersistentMapRejection> {
    let source = PersistentRootSemanticSource::new(root)?;
    lexical_visit_projected_list(&source, source.root_value()?, tuple_limit, visit)
}

/// Flatten only the iodata grammar, keeping cycle detection on the active
/// path so shared immutable list tails remain valid.
pub(in crate::execution_word) fn lexical_project_iodata<
    'source,
    Source: ExactMapKeySemanticSource,
>(
    source: &'source Source,
    value: SemanticValue<'source, Source::Object>,
) -> Result<Option<Vec<u8>>, PersistentMapRejection> {
    enum Frame<'source, Object> {
        Value(SemanticValue<'source, Object>, bool),
        Leave(Object),
    }
    let mut stack = Vec::new();
    let mut active = std::collections::HashSet::new();
    let mut bytes = Vec::new();
    let allocation = || PersistentMapRejection::Storage {
        stage: "lexical map iodata",
    };
    stack.try_reserve(1).map_err(|_| allocation())?;
    stack.push(Frame::Value(value, false));
    while let Some(frame) = stack.pop() {
        let (value, allow_byte) = match frame {
            Frame::Leave(object) => {
                active.remove(&object);
                continue;
            }
            Frame::Value(value, allow_byte) => (value, allow_byte),
        };
        match value {
            SemanticValue::Scalar(SemanticScalar::Nil) => {}
            SemanticValue::Scalar(SemanticScalar::Small(value)) if allow_byte => {
                let Ok(byte) = u8::try_from(value.value()) else {
                    return Ok(None);
                };
                bytes.try_reserve(1).map_err(|_| allocation())?;
                bytes.push(byte);
            }
            SemanticValue::Scalar(SemanticScalar::Binary(binary)) => {
                if binary.bit_len() % 8 != 0 {
                    return Ok(None);
                }
                let (part, _) = copy_semantic_binary(binary)?;
                if stack.is_empty() && bytes.is_empty() {
                    return Ok(Some(part));
                }
                bytes.try_reserve(part.len()).map_err(|_| allocation())?;
                bytes.extend_from_slice(&part);
            }
            SemanticValue::Object(object)
                if matches!(source.object_header(object)?, SemanticObjectHeader::Cons) =>
            {
                active.try_reserve(1).map_err(|_| allocation())?;
                if !active.insert(object) {
                    return Ok(None);
                }
                let head = source.object_field_value(object, 0)?;
                let tail = source.object_field_value(object, 1)?;
                stack.try_reserve(3).map_err(|_| allocation())?;
                stack.push(Frame::Leave(object));
                stack.push(Frame::Value(tail, false));
                stack.push(Frame::Value(head, true));
            }
            _ => return Ok(None),
        }
    }
    Ok(Some(bytes))
}

pub(in crate::execution_word) fn lexical_project_persistent_iodata(
    root: &PersistentRoot,
) -> Result<Option<Vec<u8>>, PersistentMapRejection> {
    if matches!(root.project(), Ok(PersistentRootProjection::NestedMap)) {
        return Ok(None);
    }
    let source = PersistentRootSemanticSource::new(root)?;
    lexical_project_iodata(&source, source.root_value()?)
}

/// Projection of one optional socket message field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexicalSocketField<Value> {
    /// The named field is absent.
    Absent,
    /// The field is present outside its accepted structural grammar.
    Invalid,
    /// Initialized source-free facts for the selected field.
    Value(Value),
}

/// The binary I/O-vector prefix inspected by one socket message syscall.
///
/// `has_tail` records a proper list beyond the host I/O-vector limit. OTP's
/// NIF does not inspect that tail during the current `sendmmsg` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexicalSocketIovPrefix {
    /// Nonempty whole-byte binary chunks in source order.
    pub chunks: Vec<Vec<u8>>,
    /// Exact byte length represented by the inspected prefix.
    pub byte_len: usize,
    /// Whether another list cell follows the inspected prefix.
    pub has_tail: bool,
}

/// Initialized sockaddr facts selected from a socket message's address map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexicalSocketAddress {
    /// Named scalar and small-tuple fields used by the sockaddr decoder.
    pub fields: Vec<(Atom, LexicalBoundedMapField)>,
    /// Whole-byte native address data, including accepted nested iolists.
    pub native_data: Option<Vec<u8>>,
    /// Whole-byte local path data, including accepted nested iolists.
    pub local_path: Option<Vec<u8>>,
}

/// A source-free control-message scalar with the complete signed 64-bit range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexicalSocketScalar {
    /// Exact canonical atom identity.
    Atom(Atom),
    /// Exact signed integer value.
    Integer(i64),
    /// A valid term outside these scalar families or this integer range.
    Other,
}

/// Initialized control-message data before its host ABI encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexicalSocketControlData {
    /// Bytes copied from the exact iodata grammar.
    Bytes(Vec<u8>),
    /// Integer or boolean data interpreted by the socket codec.
    Scalar(LexicalSocketScalar),
}

/// Typed control-message values supported by the pinned socket grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexicalSocketControlValue {
    /// One atom or signed integer value.
    Scalar(LexicalSocketScalar),
    /// Named scalar fields for timestamp and IP type-of-service values.
    Fields(Vec<(Atom, LexicalSocketScalar)>),
}

/// Initialized facts from one map in a socket message's control list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexicalSocketControlMessage {
    /// Control level before its symbolic or numeric host decoding.
    pub level: LexicalSocketScalar,
    /// Control type before its symbolic or numeric host decoding.
    pub kind: LexicalSocketScalar,
    /// Raw data, mutually exclusive with `value`.
    pub data: Option<LexicalSocketControlData>,
    /// Typed value, mutually exclusive with `data`.
    pub value: Option<LexicalSocketControlValue>,
}

pub(in crate::execution_word) fn socket_map_field<'source, Source: ExactMapKeySemanticSource>(
    source: &'source Source,
    map: Source::Object,
    key: &str,
) -> Result<Option<SemanticValue<'source, Source::Object>>, PersistentMapRejection> {
    let SemanticObjectHeader::Map { pair_count, .. } = source.object_header(map)? else {
        return Ok(None);
    };
    let mut selected = None;
    source.visit_map_pairs(map, pair_count, &mut |_index, candidate, value| {
        if matches!(candidate, SemanticValue::Scalar(SemanticScalar::Atom(name)) if name == key) {
            selected = Some(value);
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(selected)
}

fn socket_scalar<Object>(
    value: SemanticValue<'_, Object>,
) -> Result<LexicalSocketScalar, PersistentMapRejection> {
    Ok(match value {
        SemanticValue::Scalar(SemanticScalar::Atom(name)) => LexicalSocketScalar::Atom(
            Atom::from_utf8(name.as_bytes())
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
        ),
        SemanticValue::Scalar(SemanticScalar::Small(value)) => {
            LexicalSocketScalar::Integer(value.value())
        }
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) if value.limb_count() == 1 => {
            let magnitude = i128::from(
                value
                    .limb(0)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
            );
            let signed = if value.negative() {
                -magnitude
            } else {
                magnitude
            };
            i64::try_from(signed).map_or(LexicalSocketScalar::Other, LexicalSocketScalar::Integer)
        }
        _ => LexicalSocketScalar::Other,
    })
}

pub(in crate::execution_word) fn lexical_socket_address<Source: ExactMapKeySemanticSource>(
    source: &Source,
) -> Result<LexicalSocketField<LexicalSocketAddress>, PersistentMapRejection> {
    let SemanticValue::Object(message) = source.root_value()? else {
        return Ok(LexicalSocketField::Invalid);
    };
    let Some(address) = socket_map_field(source, message, "addr")? else {
        return Ok(LexicalSocketField::Absent);
    };
    let SemanticValue::Object(map) = address else {
        return Ok(LexicalSocketField::Invalid);
    };
    if !matches!(source.object_header(map)?, SemanticObjectHeader::Map { .. }) {
        return Ok(LexicalSocketField::Invalid);
    }
    let mut fields = Vec::new();
    for key in ["family", "addr", "port", "flowinfo", "scope_id", "path"] {
        if let Some(value) = socket_map_field(source, map, key)? {
            let field = lexical_bounded_map_field(source, value, 8)?;
            fields
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "socket address projection",
                })?;
            fields.push((
                Atom::from_utf8(key.as_bytes())
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                field,
            ));
        }
    }
    let native_data = match socket_map_field(source, map, "addr")? {
        Some(value) => lexical_project_iodata(source, value)?,
        None => None,
    };
    let local_path = match socket_map_field(source, map, "path")? {
        Some(value) => lexical_project_iodata(source, value)?,
        None => None,
    };
    Ok(LexicalSocketField::Value(LexicalSocketAddress {
        fields,
        native_data,
        local_path,
    }))
}

/// Inspect only the I/O-vector cells the host can consume in this syscall.
///
/// `enif_inspect_iovec` accepts a flat list of whole-byte binaries. At its
/// element limit it checks that the immediate tail is another list or nil,
/// without walking the rest of that list. Empty binaries count as cells but
/// need no host `iovec` entry.
pub(in crate::execution_word) fn lexical_socket_iov_prefix<Source: ExactMapKeySemanticSource>(
    source: &Source,
    max_cells: usize,
) -> Result<LexicalSocketField<LexicalSocketIovPrefix>, PersistentMapRejection> {
    let SemanticValue::Object(message) = source.root_value()? else {
        return Ok(LexicalSocketField::Invalid);
    };
    if !matches!(
        source.object_header(message)?,
        SemanticObjectHeader::Map { .. }
    ) {
        return Ok(LexicalSocketField::Invalid);
    }
    let Some(mut list) = socket_map_field(source, message, "iov")? else {
        return Ok(LexicalSocketField::Absent);
    };
    let mut result = LexicalSocketIovPrefix {
        chunks: Vec::new(),
        byte_len: 0,
        has_tail: false,
    };
    let mut inspected = 0;
    let mut active = HashSet::new();
    loop {
        let cell = match list {
            SemanticValue::Scalar(SemanticScalar::Nil) => {
                return Ok(LexicalSocketField::Value(result));
            }
            SemanticValue::Object(cell)
                if matches!(source.object_header(cell)?, SemanticObjectHeader::Cons) =>
            {
                cell
            }
            _ => return Ok(LexicalSocketField::Invalid),
        };
        if inspected == max_cells {
            result.has_tail = true;
            return Ok(LexicalSocketField::Value(result));
        }
        active
            .try_reserve(1)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "socket message iov traversal",
            })?;
        if !active.insert(cell) {
            return Ok(LexicalSocketField::Invalid);
        }
        let SemanticValue::Scalar(SemanticScalar::Binary(binary)) =
            source.object_field_value(cell, 0)?
        else {
            return Ok(LexicalSocketField::Invalid);
        };
        if binary.bit_len() % 8 != 0 {
            return Ok(LexicalSocketField::Invalid);
        }
        let (bytes, _) = copy_semantic_binary(binary)?;
        result.byte_len = result
            .byte_len
            .checked_add(bytes.len())
            .filter(|length| *length <= isize::MAX as usize)
            .ok_or(PersistentMapRejection::Storage {
                stage: "socket message iov length",
            })?;
        if !bytes.is_empty() {
            result
                .chunks
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "socket message iov chunks",
                })?;
            result.chunks.push(bytes);
        }
        inspected += 1;
        list = source.object_field_value(cell, 1)?;
    }
}

pub(in crate::execution_word) fn lexical_socket_controls<Source: ExactMapKeySemanticSource>(
    source: &Source,
) -> Result<LexicalSocketField<Vec<LexicalSocketControlMessage>>, PersistentMapRejection> {
    let SemanticValue::Object(message) = source.root_value()? else {
        return Ok(LexicalSocketField::Invalid);
    };
    let Some(mut list) = socket_map_field(source, message, "ctrl")? else {
        return Ok(LexicalSocketField::Absent);
    };
    let mut controls = Vec::new();
    let mut active = HashSet::new();
    loop {
        let cell = match list {
            SemanticValue::Scalar(SemanticScalar::Nil) => {
                return Ok(LexicalSocketField::Value(controls));
            }
            SemanticValue::Object(cell)
                if matches!(source.object_header(cell)?, SemanticObjectHeader::Cons) =>
            {
                cell
            }
            _ => return Ok(LexicalSocketField::Invalid),
        };
        active
            .try_reserve(1)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "socket control list projection",
            })?;
        if !active.insert(cell) {
            return Ok(LexicalSocketField::Invalid);
        }
        let SemanticValue::Object(map) = source.object_field_value(cell, 0)? else {
            return Ok(LexicalSocketField::Invalid);
        };
        if !matches!(source.object_header(map)?, SemanticObjectHeader::Map { .. }) {
            return Ok(LexicalSocketField::Invalid);
        }
        let Some(level) = socket_map_field(source, map, "level")? else {
            return Ok(LexicalSocketField::Invalid);
        };
        let Some(kind) = socket_map_field(source, map, "type")? else {
            return Ok(LexicalSocketField::Invalid);
        };
        let level = socket_scalar(level)?;
        let kind = socket_scalar(kind)?;
        let data = socket_map_field(source, map, "data")?;
        let value = socket_map_field(source, map, "value")?;
        if data.is_some() == value.is_some() {
            return Ok(LexicalSocketField::Invalid);
        }
        let data = match data {
            Some(data) => Some(match lexical_project_iodata(source, data)? {
                Some(bytes) => LexicalSocketControlData::Bytes(bytes),
                None => LexicalSocketControlData::Scalar(socket_scalar(
                    socket_map_field(source, map, "data")?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                )?),
            }),
            None => None,
        };
        let value = match value {
            Some(SemanticValue::Object(value))
                if matches!(
                    source.object_header(value)?,
                    SemanticObjectHeader::Map { .. }
                ) =>
            {
                let mut fields = Vec::new();
                for key in ["sec", "usec", "nsec", "precedence", "tos"] {
                    if let Some(field) = socket_map_field(source, value, key)? {
                        fields
                            .try_reserve(1)
                            .map_err(|_| PersistentMapRejection::Storage {
                                stage: "socket control value projection",
                            })?;
                        fields.push((
                            Atom::from_utf8(key.as_bytes())
                                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                            socket_scalar(field)?,
                        ));
                    }
                }
                Some(LexicalSocketControlValue::Fields(fields))
            }
            Some(value) => Some(LexicalSocketControlValue::Scalar(socket_scalar(value)?)),
            None => None,
        };
        controls
            .try_reserve(1)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "socket control list projection",
            })?;
        controls.push(LexicalSocketControlMessage {
            level,
            kind,
            data,
            value,
        });
        list = source.object_field_value(cell, 1)?;
    }
}

#[derive(Clone, Copy)]
pub(in crate::execution_word) enum SocketPersistentObject<'root> {
    Fragment {
        root: &'root PersistentRoot,
        resolved: ResolvedFragmentRoot,
    },
    Map(&'root PersistentMapStore),
}

/// Borrow the backing of this exact persistent Fragment root for typed reads.
pub(in crate::execution_word) fn socket_persistent_fragment_backing(
    root: &PersistentRoot,
) -> Result<&FragmentBackingV1, PersistentMapRejection> {
    PersistentRootSemanticSource::new(root)?.backing()
}

/// Resolve one checked Fragment word under its original persistent root.
pub(in crate::execution_word) fn socket_persistent_fragment_word(
    root: &PersistentRoot,
    word: FragmentStorageWord,
) -> Result<SemanticValue<'_, SocketPersistentObject<'_>>, PersistentMapRejection> {
    match word.decode()? {
        DecodedFragmentStorageWord::Small(value) => Ok(SemanticValue::Scalar(
            SemanticScalar::Small(CanonicalSmall::new(value)?),
        )),
        DecodedFragmentStorageWord::Atom(index) => atom_registry::resolve(index)
            .map(|entry| SemanticValue::Scalar(SemanticScalar::Atom(entry.name())))
            .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index }),
        DecodedFragmentStorageWord::EmptyTuple => {
            Ok(SemanticValue::Scalar(SemanticScalar::EmptyTuple))
        }
        DecodedFragmentStorageWord::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
        DecodedFragmentStorageWord::Local(reference) => socket_persistent_fragment_value(
            root,
            socket_persistent_fragment_backing(root)?.resolve_reference(reference)?,
        ),
        DecodedFragmentStorageWord::Header(_) => Err(PersistentMapRejection::InvalidFragmentWord),
    }
}

impl PartialEq for SocketPersistentObject<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (
                Self::Fragment {
                    root: left,
                    resolved: a,
                },
                Self::Fragment {
                    root: right,
                    resolved: b,
                },
            ) => std::ptr::eq(left, right) && a == b,
            (Self::Map(left), Self::Map(right)) => std::ptr::eq(left, right),
            _ => false,
        }
    }
}
impl Eq for SocketPersistentObject<'_> {}
impl Hash for SocketPersistentObject<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match *self {
            Self::Fragment { root, resolved } => {
                0u8.hash(state);
                std::ptr::from_ref(root).hash(state);
                resolved.hash(state);
            }
            Self::Map(store) => {
                1u8.hash(state);
                std::ptr::from_ref(store).hash(state);
            }
        }
    }
}

pub(in crate::execution_word) fn socket_persistent_root_value(
    root: &PersistentRoot,
) -> Result<SemanticValue<'_, SocketPersistentObject<'_>>, PersistentMapRejection> {
    match root.project()? {
        PersistentRootProjection::Inline(immediate) => Ok(immediate_value(immediate)),
        PersistentRootProjection::NestedMap => {
            Ok(SemanticValue::Object(SocketPersistentObject::Map(
                root.nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .store(),
            )))
        }
        PersistentRootProjection::Fragment { resolved, .. } => {
            socket_persistent_fragment_value(root, resolved)
        }
    }
}

pub(in crate::execution_word) fn socket_persistent_fragment_value(
    root: &PersistentRoot,
    resolved: ResolvedFragmentRoot,
) -> Result<SemanticValue<'_, SocketPersistentObject<'_>>, PersistentMapRejection> {
    if resolved.shape() == FragmentObjectShape::HamtMap
        && let Some(store) = root
            .borrow_joined_persistent_map_for_lexical(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
    {
        return Ok(SemanticValue::Object(SocketPersistentObject::Map(store)));
    }
    if matches!(
        resolved.shape(),
        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
    ) {
        return Ok(SemanticValue::Object(SocketPersistentObject::Fragment {
            root,
            resolved,
        }));
    }
    Ok(
        match PersistentRootSemanticSource::new(root)?.fragment_value(resolved)? {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(resolved) => {
                SemanticValue::Object(SocketPersistentObject::Fragment { root, resolved })
            }
        },
    )
}

pub(in crate::execution_word) fn socket_persistent_header(
    object: SocketPersistentObject<'_>,
) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
    match object {
        SocketPersistentObject::Map(store) => {
            let pair_count = store.len();
            Ok(SemanticObjectHeader::Map {
                pair_count,
                field_count: pair_count
                    .checked_mul(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            })
        }
        SocketPersistentObject::Fragment { root, resolved } => {
            let source = PersistentRootSemanticSource::new(root)?;
            if matches!(
                resolved.shape(),
                FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
            ) {
                let map = source.backing()?.structural_map_projection(resolved)?;
                let pair_count = map.pair_count();
                Ok(SemanticObjectHeader::Map {
                    pair_count,
                    field_count: pair_count
                        .checked_mul(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                })
            } else {
                source.fragment_header(resolved)
            }
        }
    }
}

pub(in crate::execution_word) fn socket_persistent_native_field(
    object: SocketPersistentObject<'_>,
    index: usize,
) -> Result<&str, PersistentMapRejection> {
    let SocketPersistentObject::Fragment { root, resolved } = object else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    PersistentRootSemanticSource::new(root)?
        .backing()?
        .native_record_projection(resolved)?
        .field_name_str(index)
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)
}

pub(in crate::execution_word) fn socket_persistent_field(
    object: SocketPersistentObject<'_>,
    index: usize,
) -> Result<SemanticValue<'_, SocketPersistentObject<'_>>, PersistentMapRejection> {
    socket_persistent_field_with_plan(object, index, None)
}

pub(in crate::execution_word) fn socket_persistent_field_with_plan<'root>(
    object: SocketPersistentObject<'root>,
    index: usize,
    plan: Option<&PersistentSemanticPlan>,
) -> Result<SemanticValue<'root, SocketPersistentObject<'root>>, PersistentMapRejection> {
    match object {
        SocketPersistentObject::Map(store) => {
            let count = store.len();
            if index
                >= count
                    .checked_mul(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?
            {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            let pair = index % count;
            let mut checkpoint = PersistentMapSnapshotCheckpoint::Initial;
            for selected_pair in 0..=pair {
                match store.representation_snapshot_borrowed_entry(
                    checkpoint,
                    PersistentMapSnapshotDirection::Forward,
                )? {
                    PersistentMapSnapshotBorrowedSelection::Selected {
                        key,
                        value,
                        next_checkpoint,
                        ..
                    } => {
                        if selected_pair == pair {
                            return socket_persistent_root_value(if index < count {
                                key
                            } else {
                                value
                            });
                        }
                        checkpoint = next_checkpoint;
                    }
                    PersistentMapSnapshotBorrowedSelection::End { .. } => {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                }
            }
            Err(PersistentMapRejection::InvalidFragmentProjection)
        }
        SocketPersistentObject::Fragment { root, resolved } => {
            let source = PersistentRootSemanticSource::new(root)?;
            let backing = source.backing()?;
            let field = if matches!(
                resolved.shape(),
                FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
            ) {
                let map = backing.structural_map_projection(resolved)?;
                let count = map.pair_count();
                let pair_index = if index < count { index } else { index - count };
                let pair = match plan {
                    Some(plan) => plan.borrowed_fragment_map_pair(root, resolved, pair_index)?,
                    None => map
                        .pair(pair_index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                };
                if index < count { pair.0 } else { pair.1 }
            } else if resolved.shape() == FragmentObjectShape::NativeRecord {
                backing
                    .native_record_projection(resolved)?
                    .value(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            } else {
                *backing
                    .object_fields(resolved)?
                    .get(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            };
            socket_persistent_fragment_word(root, field)
        }
    }
}

pub(in crate::execution_word) fn lexical_is_tagged_tuple<Source>(
    source: &Source,
    expected_arity: usize,
    expected_tag: &str,
) -> Result<bool, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let SemanticValue::Object(object) = source.root_value()? else {
        return Ok(false);
    };
    let SemanticObjectHeader::Tuple { arity } = source.object_header(object)? else {
        return Ok(false);
    };
    if arity != expected_arity || arity == 0 {
        return Ok(false);
    }
    Ok(matches!(
        source.object_field_value(object, 0)?,
        SemanticValue::Scalar(SemanticScalar::Atom(tag)) if tag == expected_tag
    ))
}

pub(in crate::execution_word) fn lexical_exact_f64<Source>(
    source: &Source,
) -> Result<Option<f64>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Float(value)) => Some(f64::from_bits(value.0)),
        _ => None,
    })
}

pub(in crate::execution_word) fn lexical_fconv_f64<Source>(
    source: &Source,
) -> Result<LexicalFconvF64, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Small(value)) => {
            LexicalFconvF64::Value(value.value() as f64)
        }
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) => value
            .to_f64()
            .map_or(LexicalFconvF64::Badarith, LexicalFconvF64::Value),
        SemanticValue::Scalar(SemanticScalar::Float(value)) => {
            LexicalFconvF64::Value(f64::from_bits(value.0))
        }
        _ => LexicalFconvF64::Badarith,
    })
}

pub(in crate::execution_word) fn lexical_callable_arity<Source>(
    source: &Source,
) -> Result<Option<u32>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let SemanticValue::Object(object) = source.root_value()? else {
        return Ok(None);
    };
    Ok(match source.object_header(object)? {
        SemanticObjectHeader::FunLocal { arity, .. }
        | SemanticObjectHeader::FunExternal { arity, .. } => Some(arity),
        _ => None,
    })
}

pub(in crate::execution_word) fn lexical_function_arity_argument<Source>(
    source: &Source,
) -> Result<LexicalFunctionArityArgument, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Small(value)) if value.value() >= 0 => {
            u32::try_from(value.value()).map_or(
                LexicalFunctionArityArgument::NeverMatches,
                LexicalFunctionArityArgument::Exact,
            )
        }
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) if !value.negative() => {
            if value.limb_count() == 1 {
                value
                    .limb(0)
                    .and_then(|limb| u32::try_from(limb).ok())
                    .map_or(
                        LexicalFunctionArityArgument::NeverMatches,
                        LexicalFunctionArityArgument::Exact,
                    )
            } else {
                LexicalFunctionArityArgument::NeverMatches
            }
        }
        SemanticValue::Scalar(SemanticScalar::Small(_) | SemanticScalar::BigInt(_)) => {
            LexicalFunctionArityArgument::Invalid
        }
        _ => LexicalFunctionArityArgument::Invalid,
    })
}
