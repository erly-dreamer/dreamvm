//! Borrowed wire events for the synchronous young construction transaction.

use super::*;
use dreamvm_term::{
    AtomIndex, ExecutionWord, YoungAllocError, YoungBuildEvent, YoungBuildSource, YoungCursor,
};
use smallvec::SmallVec;

/// Measured input prefix and its construction admission.
#[doc(hidden)]
#[derive(Debug)]
pub struct B2tMeasure {
    /// Exact direct extent of the supported primitive and structural events.
    pub direct_words: usize,
    /// Required typed cold seats.
    pub cold_slots: usize,
    /// First term width, including its version prefix.
    pub bytes_used: usize,
    /// Logical OTP decoder work, independent of scratch construction.
    pub work_charged: usize,
}

/// Refusal while filling a measured borrowed source.
#[doc(hidden)]
#[derive(Debug)]
pub enum B2tBuildFailure {
    /// Input or semantic admission failed before publication.
    Decode(SelectedEtfDecodeFailure),
    /// Destination capacity or storage refused the unpublished transaction.
    Young(YoungAllocError),
}

enum ParsedEvent<'a> {
    Build(YoungBuildEvent<'a>),
    Atom(super::wire::WireAtomName<'a>),
}

struct Source<'a> {
    bytes: &'a [u8],
    read: ReadCursor,
    limits: DecodeLimits,
    unsupported: bool,
    work: usize,
}

fn malformed(error: erly_etf::DecodeError) -> SelectedEtfDecodeFailure {
    SelectedEtfDecodeFailure::Badarg(EtfError::Decode(error))
}

impl<'a> Source<'a> {
    fn new(bytes: &'a [u8], limits: DecodeLimits) -> Result<Self, SelectedEtfDecodeFailure> {
        if bytes.first() != Some(&131) {
            return Err(malformed(erly_etf::DecodeError::Truncated));
        }
        Ok(Self {
            bytes,
            read: ReadCursor::new(1, limits.max_size_bytes),
            limits,
            unsupported: false,
            work: 1,
        })
    }

    fn event(&mut self, depth: u32) -> Result<ParsedEvent<'a>, SelectedEtfDecodeFailure> {
        if depth > self.limits.max_depth {
            return Err(SelectedEtfDecodeFailure::Badarg(
                EtfError::DepthLimitExceeded {
                    depth,
                    max: self.limits.max_depth,
                },
            ));
        }
        let tag = self.read.read_u8(self.bytes)?;
        self.work = self
            .work
            .checked_add(3)
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        let event = match tag {
            direct_tag::NIL => YoungBuildEvent::Nil,
            direct_tag::SMALL_INTEGER => {
                YoungBuildEvent::Small(i64::from(self.read.read_u8(self.bytes)?))
            }
            direct_tag::INTEGER => {
                YoungBuildEvent::Small(i64::from(self.read.read_u32(self.bytes)? as i32))
            }
            direct_tag::NEW_FLOAT => {
                let value = f64::from_bits(self.read.read_u64(self.bytes)?);
                if !value.is_finite() {
                    return Err(malformed(erly_etf::DecodeError::NonFiniteFloat));
                }
                YoungBuildEvent::Float(value)
            }
            direct_tag::FLOAT => {
                let value =
                    ReadCursor::parse_legacy_float_field(self.read.read_bytes(self.bytes, 31)?)
                        .map_err(malformed)?;
                YoungBuildEvent::Float(value)
            }
            direct_tag::ATOM
            | direct_tag::SMALL_ATOM
            | direct_tag::ATOM_UTF8
            | direct_tag::SMALL_ATOM_UTF8
            | direct_tag::ATOM_INTERNAL_REF2
            | direct_tag::ATOM_INTERNAL_REF3 => {
                return self
                    .read
                    .read_atom_name_for_tag(self.bytes, tag)
                    .map(ParsedEvent::Atom);
            }
            direct_tag::SMALL_TUPLE | direct_tag::LARGE_TUPLE => {
                let count = if tag == direct_tag::SMALL_TUPLE {
                    usize::from(self.read.read_u8(self.bytes)?)
                } else {
                    let count = self.read.read_u32(self.bytes)?;
                    if count > (1 << 24) - 1 {
                        return Err(malformed(erly_etf::DecodeError::TupleArityTooLarge {
                            declared: count,
                            cap: (1 << 24) - 1,
                        }));
                    }
                    count as usize
                };
                YoungBuildEvent::Tuple(count)
            }
            direct_tag::LIST => YoungBuildEvent::List(self.read.read_u32(self.bytes)? as usize),
            direct_tag::STRING => {
                let len = usize::from(self.read.read_u16(self.bytes)?);
                let bytes = self.read.read_bytes(self.bytes, len)?;
                self.work = self
                    .work
                    .checked_add(len)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                YoungBuildEvent::String(bytes)
            }
            direct_tag::BINARY => {
                let len = self.read.read_u32(self.bytes)? as usize;
                let bytes = self.read.read_bytes(self.bytes, len)?;
                self.work = self
                    .work
                    .checked_add(len / 8)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                YoungBuildEvent::Binary(bytes)
            }
            // These retain the existing parser until their typed cursor events
            // and complete map-finalization boundary are implemented.
            direct_tag::BIT_BINARY
            | direct_tag::SMALL_BIG
            | direct_tag::LARGE_BIG
            | direct_tag::MAP
            | direct_tag::NEW_PID
            | direct_tag::PID
            | direct_tag::V4_PORT
            | direct_tag::NEW_PORT
            | direct_tag::PORT
            | direct_tag::NEWER_REFERENCE
            | direct_tag::NEW_REFERENCE
            | direct_tag::REFERENCE
            | direct_tag::NEW_FUN
            | direct_tag::EXPORT
            | direct_tag::RECORD
            | direct_tag::LOCAL
            | direct_tag::COMPRESSED => {
                self.unsupported = true;
                return Err(malformed(erly_etf::DecodeError::UnknownTag(tag)));
            }
            direct_tag::ATOM_CACHE_REF => {
                let _ = self.read.read_u8(self.bytes)?;
                return Err(malformed(erly_etf::DecodeError::AtomCacheRef));
            }
            direct_tag::FUN => return Err(malformed(erly_etf::DecodeError::RemovedFunExt)),
            _ => return Err(malformed(erly_etf::DecodeError::UnknownTag(tag))),
        };
        Ok(ParsedEvent::Build(event))
    }
}

struct CursorSource<'a, 'input> {
    source: Source<'input>,
    atom: &'a mut dyn FnMut(&str) -> Result<AtomIndex, SelectedEtfDecodeFailure>,
    failure: Option<SelectedEtfDecodeFailure>,
}

impl YoungBuildSource for CursorSource<'_, '_> {
    fn next(&mut self, depth: u32) -> Result<YoungBuildEvent<'_>, YoungAllocError> {
        let event = match self.source.event(depth) {
            Ok(ParsedEvent::Build(event)) => Ok(event),
            Ok(ParsedEvent::Atom(name)) => name
                .with_utf8(|name| (self.atom)(name))
                .and_then(|result| result)
                .map(YoungBuildEvent::Atom),
            Err(error) => Err(error),
        };
        match event {
            Ok(event) => Ok(event),
            Err(error) => {
                self.failure = Some(error);
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into())
            }
        }
    }
}

/// Validate and size a supported uncompressed byte prefix without a term plan.
/// The atom callback performs the destination's noncreating safe checks.
/// Unsupported typed events return `None` before destination mutation.
/// # Errors
/// Rejects malformed input, configured limits or atom admission.
#[doc(hidden)]
pub fn b2t_measure_uncompressed(
    bytes: &[u8],
    used: bool,
    limits: DecodeLimits,
    atom: &mut dyn FnMut(&str) -> Result<(), SelectedEtfDecodeFailure>,
) -> Result<Option<B2tMeasure>, SelectedEtfDecodeFailure> {
    let mut source = Source::new(bytes, limits)?;
    let mut pending = SmallVec::<[(usize, u32); 16]>::new();
    pending.push((1, 0));
    let mut direct_words = usize::from(used) * 3;
    let mut cold_slots = 0usize;
    while let Some((remaining, depth)) = pending.last_mut() {
        if *remaining == 0 {
            pending.pop();
            continue;
        }
        *remaining -= 1;
        let depth = *depth;
        let event = match source.event(depth) {
            Ok(event) => event,
            Err(_) if source.unsupported => return Ok(None),
            Err(error) => return Err(error),
        };
        let (words, slots, children) = match event {
            ParsedEvent::Atom(name) => {
                name.with_utf8(&mut *atom)??;
                (0, 0, 0)
            }
            ParsedEvent::Build(event) => match event {
                YoungBuildEvent::Nil
                | YoungBuildEvent::Small(_)
                | YoungBuildEvent::Atom(_)
                | YoungBuildEvent::Word(_) => (0, 0, 0),
                YoungBuildEvent::Float(_) => (0, 1, 0),
                YoungBuildEvent::Binary(bytes) => {
                    if bytes.len() <= 64 {
                        (3 + bytes.len().div_ceil(8), 0, 0)
                    } else {
                        (6, 1, 0)
                    }
                }
                YoungBuildEvent::String(bytes) => (2 * bytes.len(), 0, 0),
                YoungBuildEvent::Tuple(arity) => (if arity == 0 { 0 } else { arity + 1 }, 0, arity),
                YoungBuildEvent::List(length) => (
                    2 * length,
                    0,
                    length
                        .checked_add(1)
                        .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
                ),
            },
        };
        direct_words = direct_words
            .checked_add(words)
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        cold_slots = cold_slots
            .checked_add(slots)
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        if children != 0 {
            pending
                .try_reserve(1)
                .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
            pending.push((
                children,
                depth
                    .checked_add(1)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
            ));
        }
    }
    Ok(Some(B2tMeasure {
        direct_words,
        cold_slots,
        bytes_used: source.read.pos,
        work_charged: source.work,
    }))
}

/// Fill one validated borrowed input through the common transactional writer.
/// # Errors
/// Leaves partial output unpublished on source or destination refusal.
#[doc(hidden)]
pub fn b2t_build_in_young_cursor(
    cursor: &mut YoungCursor<'_>,
    bytes: &[u8],
    used: bool,
    limits: DecodeLimits,
    measure: &B2tMeasure,
    atom: &mut dyn FnMut(&str) -> Result<AtomIndex, SelectedEtfDecodeFailure>,
) -> Result<ExecutionWord, B2tBuildFailure> {
    let mut source = CursorSource {
        source: Source::new(bytes, limits).map_err(B2tBuildFailure::Decode)?,
        atom,
        failure: None,
    };
    let root = match cursor.build_from_source(&mut source) {
        Ok(root) => root,
        Err(error) => {
            return Err(match source.failure {
                Some(failure) => B2tBuildFailure::Decode(failure),
                None => B2tBuildFailure::Young(error),
            });
        }
    };
    if source.source.read.pos != measure.bytes_used || source.source.work != measure.work_charged {
        return Err(B2tBuildFailure::Young(
            RegionSetTermBuildRejection::InvalidBuiltTerm.into(),
        ));
    }
    if used {
        let width = cursor
            .small(measure.bytes_used as i64)
            .map_err(B2tBuildFailure::Young)?;
        cursor
            .alloc_tuple_from_slice(&[root, width])
            .map_err(B2tBuildFailure::Young)
    } else {
        Ok(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_gc::ProcessHeap;
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner};

    fn atom(name: &str) -> Result<AtomIndex, SelectedEtfDecodeFailure> {
        Ok(dreamvm_term::atom_registry::intern(name))
    }

    fn check_atom(_: &str) -> Result<(), SelectedEtfDecodeFailure> {
        Ok(())
    }

    #[test]
    fn borrowed_atom_names_share_utf8_and_latin1_validation() {
        let utf8 = [131, 119, 2, 0xc3, 0xa9];
        let latin1 = [131, 115, 1, 0xe9];
        for bytes in [&utf8[..], &latin1[..]] {
            let mut checks = 0;
            let measure =
                b2t_measure_uncompressed(bytes, false, DecodeLimits::default(), &mut |name| {
                    assert_eq!(name, "\u{00e9}");
                    checks += 1;
                    Ok(())
                })
                .unwrap()
                .unwrap();
            assert_eq!(checks, 1);
            assert_eq!(measure.direct_words, 0);
            assert_eq!(measure.cold_slots, 0);
            assert_eq!(measure.bytes_used, bytes.len());
        }
        let mut long = vec![131, 118, 1, 254];
        for _ in 0..255 {
            long.extend_from_slice(&[0xc3, 0xa9]);
        }
        assert!(
            b2t_measure_uncompressed(&long, false, DecodeLimits::default(), &mut check_atom)
                .unwrap()
                .is_some()
        );
        long[2..4].copy_from_slice(&512_u16.to_be_bytes());
        long.extend_from_slice(&[0xc3, 0xa9]);
        assert!(
            b2t_measure_uncompressed(&long, false, DecodeLimits::default(), &mut check_atom)
                .is_err()
        );
        assert!(
            b2t_measure_uncompressed(
                &[131, 119, 1, 0xff],
                false,
                DecodeLimits::default(),
                &mut |_| { panic!("malformed UTF-8 rejects before destination atom checks") }
            )
            .is_err()
        );
    }

    #[test]
    fn borrowed_cursor_decode_keeps_empty_prefix_tail_and_exact_used_width() {
        // A zero-length LIST_EXT prefix contributes its encoded tail directly.
        let bytes = [
            131, 104, 3, 108, 0, 0, 0, 0, 97, 9, 104, 0, 109, 0, 0, 0, 0, 42,
        ];
        let limits = DecodeLimits::default();
        let measure = b2t_measure_uncompressed(&bytes, true, limits, &mut check_atom)
            .unwrap()
            .unwrap();
        assert_eq!(measure.bytes_used, bytes.len() - 1);
        assert_eq!(measure.direct_words, 10);
        assert_eq!(measure.cold_slots, 0);
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::with_capacity_in_term_domain(&lease, 64).unwrap();
        heap.with_term_scope(|mut scope| {
            scope.collect_with_region_root_inventory_and_min_heap_size(
                &lease,
                dreamvm_term::RegionSetCollectionKind::Full,
                measure.direct_words.max(64),
                |_| {
                    Ok::<_, core::convert::Infallible>((
                        dreamvm_gc::Rootset::with_capacity(0),
                        dreamvm_gc::ProcessRegionPostCollection::none(),
                    ))
                },
            )
        })
        .unwrap();
        heap.with_term_scope(|mut scope| {
            scope
                .with_young_cursor(|cursor| {
                    let root = b2t_build_in_young_cursor(
                        cursor, &bytes, true, limits, &measure, &mut atom,
                    )
                    .unwrap();
                    let width = cursor.tuple_field(root, 1)?.unwrap();
                    assert_eq!(
                        cursor.with_term_ref(width, |term| term.as_small())?,
                        Some(17)
                    );
                    let original = cursor.tuple_field(root, 0)?.unwrap();
                    let first = cursor.tuple_field(original, 0)?.unwrap();
                    assert_eq!(
                        cursor.with_term_ref(first, |term| term.as_small())?,
                        Some(9)
                    );
                    let empty = cursor.tuple_field(original, 1)?.unwrap();
                    assert_eq!(
                        cursor
                            .with_term_ref(empty, |term| term.tuple_arity())?
                            .unwrap(),
                        Some(0)
                    );
                    let binary = cursor.tuple_field(original, 2)?.unwrap();
                    assert_eq!(
                        cursor
                            .with_term_ref(binary, |term| term.binary_len())?
                            .unwrap(),
                        Some(0)
                    );
                    Ok(())
                })
                .unwrap()
                .unwrap();
        });
    }

    #[test]
    fn borrowed_cursor_decode_walks_deep_tuples_without_native_recursion() {
        let mut bytes = vec![131];
        for _ in 0..1024 {
            bytes.extend_from_slice(&[104, 1]);
        }
        bytes.push(106);
        let limits = DecodeLimits::default();
        let measure = b2t_measure_uncompressed(&bytes, false, limits, &mut check_atom)
            .unwrap()
            .unwrap();
        assert_eq!(measure.direct_words, 2048);
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::with_capacity_in_term_domain(&lease, 4096).unwrap();
        heap.with_term_scope(|mut scope| {
            scope.collect_with_region_root_inventory_and_min_heap_size(
                &lease,
                dreamvm_term::RegionSetCollectionKind::Full,
                measure.direct_words.max(64),
                |_| {
                    Ok::<_, core::convert::Infallible>((
                        dreamvm_gc::Rootset::with_capacity(0),
                        dreamvm_gc::ProcessRegionPostCollection::none(),
                    ))
                },
            )
        })
        .unwrap();
        heap.with_term_scope(|mut scope| {
            scope
                .with_young_cursor(|cursor| {
                    let mut word = b2t_build_in_young_cursor(
                        cursor, &bytes, false, limits, &measure, &mut atom,
                    )
                    .unwrap();
                    for _ in 0..1024 {
                        word = cursor.tuple_field(word, 0)?.unwrap();
                    }
                    assert!(cursor.with_term_ref(word, |term| term.is_nil())?);
                    Ok(())
                })
                .unwrap()
                .unwrap();
        });
        assert!(
            b2t_measure_uncompressed(
                &bytes,
                false,
                DecodeLimits {
                    max_depth: 1023,
                    ..limits
                },
                &mut check_atom
            )
            .is_err()
        );
    }
}
