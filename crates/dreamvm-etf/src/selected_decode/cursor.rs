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
    /// Direct extent known before large-map keys determine inner routing nodes.
    pub direct_words: usize,
    /// Required typed cold seats.
    pub cold_slots: usize,
    /// Initial pressure admission, with conservative identity shell bounds.
    /// Pending map topology can still require additional capacity.
    pub physical_words: usize,
    /// First term width, including its version prefix.
    pub bytes_used: usize,
    /// Logical OTP decoder work, independent of scratch construction.
    pub work_charged: usize,
    used: bool,
    limits: DecodeLimits,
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
    SyntheticAtom(&'static str),
    Identity(super::wire::WireIdentityFields<super::wire::WireAtomName<'a>>),
    LocalFun(super::wire::WireNewFunFields<super::wire::WireAtomName<'a>>),
    Export(super::wire::WireExportFields<super::wire::WireAtomName<'a>>),
}

struct RecordPrefix {
    fields: usize,
    exported: bool,
    next: usize,
}

struct PendingLocal {
    expected: u32,
    body_start: usize,
    term_end: usize,
}

struct Source<'a> {
    bytes: &'a [u8],
    read: ReadCursor,
    limits: DecodeLimits,
    unsupported: bool,
    work: usize,
    record_prefix: Option<RecordPrefix>,
    wire_pending: usize,
    local: Option<PendingLocal>,
    local_ext_seed: u32,
    work_limit: usize,
}

fn malformed(error: erly_etf::DecodeError) -> SelectedEtfDecodeFailure {
    SelectedEtfDecodeFailure::Badarg(EtfError::Decode(error))
}

impl<'a> Source<'a> {
    fn new(
        bytes: &'a [u8],
        limits: DecodeLimits,
        local_ext_seed: u32,
        work_limit: usize,
    ) -> Result<Self, SelectedEtfDecodeFailure> {
        if bytes.first() != Some(&131) {
            return Err(malformed(erly_etf::DecodeError::Truncated));
        }
        Ok(Self {
            bytes,
            read: ReadCursor::new(1, limits.max_size_bytes),
            limits,
            unsupported: false,
            work: 0,
            record_prefix: None,
            wire_pending: 1,
            local: None,
            local_ext_seed,
            work_limit,
        })
    }

    fn finish_local(&mut self) -> Result<(), SelectedEtfDecodeFailure> {
        let Some(local) = &self.local else {
            return Ok(());
        };
        if self.wire_pending != local.term_end || self.record_prefix.is_some() {
            return Ok(());
        }
        let bytes = &self.bytes[local.body_start..self.read.pos];
        let work = self
            .work
            .checked_add(bytes.len())
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        // Bound the prospective hash walk before touching payload bytes.
        // Combined admitted work fits the caller's conservative allowance,
        // so this synchronous path cannot encounter a logical hash trap.
        if work > self.work_limit || self.read.pos > self.work_limit {
            self.unsupported = true;
            return Err(malformed(erly_etf::DecodeError::UnknownTag(
                direct_tag::LOCAL,
            )));
        }
        let mut hash = crate::SelectedBlockHash::new(self.local_ext_seed, bytes.len());
        hash.push(bytes);
        if hash.finish() != Some(local.expected) {
            // Keep malformed LOCAL on the original logical-budget session,
            // which owns its error settlement and possible unfinished hash.
            self.unsupported = true;
            return Err(SelectedEtfDecodeFailure::Badarg(
                EtfError::LocalExtHashMismatch,
            ));
        }
        self.work = work;
        self.local = None;
        Ok(())
    }

    fn event(&mut self, depth: u32) -> Result<ParsedEvent<'a>, SelectedEtfDecodeFailure> {
        let metadata = self.record_prefix.is_some();
        let event = self.read_event(depth)?;
        if !metadata {
            let children = match &event {
                ParsedEvent::Build(
                    YoungBuildEvent::Tuple(n) | YoungBuildEvent::NativeRecord(n),
                ) => *n,
                ParsedEvent::Build(YoungBuildEvent::List(n)) => n
                    .checked_add(1)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
                ParsedEvent::Build(YoungBuildEvent::Map(n)) => n
                    .checked_mul(2)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
                ParsedEvent::LocalFun(fields) => fields.environment,
                _ => 0,
            };
            self.wire_pending = self
                .wire_pending
                .checked_sub(1)
                .and_then(|pending| pending.checked_add(children))
                .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        }
        self.finish_local()?;
        Ok(event)
    }

    fn read_event(&mut self, depth: u32) -> Result<ParsedEvent<'a>, SelectedEtfDecodeFailure> {
        if let Some(mut prefix) = self.record_prefix.take() {
            // Metadata atoms cost one size-pass unit without adding wire
            // nesting. The synthetic export flag is not a wire atom.
            let event = match prefix.next {
                0 => ParsedEvent::Build(YoungBuildEvent::NativeRecordDefinition(prefix.fields)),
                3 => ParsedEvent::SyntheticAtom(if prefix.exported { "true" } else { "false" }),
                _ => {
                    let tag = self.read.read_u8(self.bytes)?;
                    let name = self.read.read_atom_name_for_tag(self.bytes, tag)?;
                    self.work = self
                        .work
                        .checked_add(1)
                        .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                    ParsedEvent::Atom(name)
                }
            };
            prefix.next += 1;
            if prefix.next <= prefix.fields + 3 {
                self.record_prefix = Some(prefix);
            }
            return Ok(event);
        }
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
            .checked_add(2)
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
                self.work = self
                    .work
                    .checked_add(count)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                YoungBuildEvent::Tuple(count)
            }
            direct_tag::RECORD => {
                let fields = self.read.read_u32(self.bytes)? as usize;
                fields
                    .checked_add(3)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                let exported = match self.read.read_u8(self.bytes)? {
                    0 => false,
                    1 => true,
                    flags => {
                        return Err(malformed(erly_etf::DecodeError::InvalidRecordFlags(flags)));
                    }
                };
                self.record_prefix = Some(RecordPrefix {
                    fields,
                    exported,
                    next: 0,
                });
                YoungBuildEvent::NativeRecord(fields)
            }
            direct_tag::MAP => YoungBuildEvent::Map(self.read.read_u32(self.bytes)? as usize),
            direct_tag::LIST => {
                let length = self.read.read_u32(self.bytes)? as usize;
                self.work = self
                    .work
                    .checked_add(length.saturating_sub(1))
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                YoungBuildEvent::List(length)
            }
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
            direct_tag::SMALL_BIG | direct_tag::LARGE_BIG => {
                let len = if tag == direct_tag::SMALL_BIG {
                    usize::from(self.read.read_u8(self.bytes)?)
                } else {
                    self.read.read_u32(self.bytes)? as usize
                };
                if len > 65535 * 8 {
                    return Err(malformed(erly_etf::DecodeError::BigIntTooLarge {
                        declared: len,
                        cap: 65535 * 8,
                    }));
                }
                let negative = self.read.read_u8(self.bytes)? != 0;
                let digits = self.read.read_bytes(self.bytes, len)?;
                YoungBuildEvent::Integer { negative, digits }
            }
            direct_tag::BIT_BINARY => {
                let len = self.read.read_u32(self.bytes)? as usize;
                let last_bits = self.read.read_u8(self.bytes)?;
                if len == 0 || !(1..=8).contains(&last_bits) {
                    return Err(malformed(erly_etf::DecodeError::InvalidBitCount(last_bits)));
                }
                let bytes = self.read.read_bytes(self.bytes, len)?;
                let bit_len = ((len - 1) as u64) * 8 + u64::from(last_bits);
                self.work = self
                    .work
                    .checked_add(len / 8)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                YoungBuildEvent::BitBinary { bytes, bit_len }
            }
            direct_tag::NEW_PID
            | direct_tag::PID
            | direct_tag::V4_PORT
            | direct_tag::NEW_PORT
            | direct_tag::PORT
            | direct_tag::NEWER_REFERENCE
            | direct_tag::NEW_REFERENCE
            | direct_tag::REFERENCE => {
                let fields =
                    self.read
                        .read_identity_fields(self.bytes, tag, self.local.is_some())?;
                if fields.may_recover_magic() {
                    // The recipe retains a recovered payload across moving
                    // installation retry. A rejected direct transaction must
                    // not release that custody and change a later recovery.
                    self.unsupported = true;
                    return Err(malformed(erly_etf::DecodeError::UnknownTag(tag)));
                }
                self.work = self
                    .work
                    .checked_add(1)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                return Ok(ParsedEvent::Identity(fields));
            }
            direct_tag::NEW_FUN => {
                let fields = self
                    .read
                    .read_new_fun_fields(self.bytes, self.local.is_some())?;
                self.work = self
                    .work
                    .checked_add(5)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                return Ok(ParsedEvent::LocalFun(fields));
            }
            direct_tag::EXPORT => {
                let fields = self.read.read_export_fields(self.bytes)?;
                self.work = self
                    .work
                    .checked_add(3)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                return Ok(ParsedEvent::Export(fields));
            }
            direct_tag::LOCAL => {
                let expected = self.read.read_u32(self.bytes)?;
                self.local = Some(PendingLocal {
                    expected,
                    body_start: self.read.pos,
                    term_end: self
                        .wire_pending
                        .checked_sub(1)
                        .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
                });
                // A zero-length list prefix forwards its sole child unchanged.
                // LOCAL itself has only a size-pass tag and adds wire depth.
                self.work -= 1;
                YoungBuildEvent::List(0)
            }
            direct_tag::COMPRESSED => {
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
    identity_domain: &'a VmIdentityDomain,
    export: &'a mut dyn FnMut(&AtomIndex, &AtomIndex, u32) -> Result<(), SelectedEtfDecodeFailure>,
    failure: Option<SelectedEtfDecodeFailure>,
}

impl YoungBuildSource for CursorSource<'_, '_> {
    fn next(&mut self, depth: u32) -> Result<YoungBuildEvent<'_>, YoungAllocError> {
        let event = match self.source.event(depth) {
            Ok(ParsedEvent::Build(event)) => Ok(event),
            Ok(ParsedEvent::SyntheticAtom(name)) => (self.atom)(name).map(YoungBuildEvent::Atom),
            Ok(ParsedEvent::Identity(fields)) => fields
                .map_node(|name| {
                    name.with_utf8(|name| (self.atom)(name).map(|atom| atom.atom().clone()))?
                })
                .and_then(|fields| fields.classify(self.identity_domain)),
            Ok(ParsedEvent::LocalFun(fields)) => fields
                .map_atoms(|name| name.with_utf8(&mut *self.atom)?)
                .and_then(|fields| {
                    fields
                        .creator
                        .map_node(|atom| Ok(atom.atom().clone()))?
                        .classify(self.identity_domain)?;
                    Ok(YoungBuildEvent::LocalFun {
                        module: fields.module,
                        arity: fields.arity,
                        index: fields.index,
                        old_index: fields.old_index,
                        old_uniq: fields.old_uniq,
                        new_uniq: fields.new_uniq,
                        environment: fields.environment,
                    })
                }),
            Ok(ParsedEvent::Export(fields)) => fields
                .map_atoms(|name| name.with_utf8(&mut *self.atom)?)
                .and_then(|fields| {
                    (self.export)(&fields.module, &fields.function, fields.arity)?;
                    Ok(YoungBuildEvent::ExternalFun {
                        module: fields.module,
                        function: fields.function,
                        arity: fields.arity,
                    })
                }),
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

    fn duplicate_map_key(&mut self) -> YoungAllocError {
        self.failure = Some(SelectedEtfDecodeFailure::Badarg(
            EtfError::UnsupportedTermShape {
                reason: "duplicate map key",
            },
        ));
        RegionSetTermBuildRejection::InvalidBuiltTerm.into()
    }
}

/// Validate and size a supported uncompressed byte prefix without a term plan.
/// The callbacks perform noncreating destination atom and export checks.
/// `local_ext_seed` is read from the receiving VM's identity domain.
/// The slice limit independently bounds logical decoder units and input-prefix
/// bytes inspected. Neither physical limit adds an OTP fee. Unsupported typed
/// events or either exhausted bound return `None` before mutation.
/// # Errors
/// Rejects malformed input, configured limits or atom/export admission.
#[doc(hidden)]
pub fn b2t_measure_uncompressed(
    local_ext_seed: u32,
    bytes: &[u8],
    used: bool,
    limits: DecodeLimits,
    slice_limit: usize,
    atom: &mut dyn FnMut(&str) -> Result<(), SelectedEtfDecodeFailure>,
    export: &mut dyn FnMut(&str, &str, u32) -> Result<(), SelectedEtfDecodeFailure>,
) -> Result<Option<B2tMeasure>, SelectedEtfDecodeFailure> {
    if slice_limit == 0 {
        return Ok(None);
    }
    let mut source = Source::new(bytes, limits, local_ext_seed, slice_limit)?;
    let mut pending = SmallVec::<[(usize, u32); 16]>::new();
    pending.push((1, 0));
    let mut direct_words = usize::from(used) * 3;
    let mut cold_slots = 0usize;
    let mut physical_words = direct_words;
    while let Some((remaining, depth)) = pending.last_mut() {
        if source.work > slice_limit {
            return Ok(None);
        }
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
        // Byte traversal has a separate bound: OTP does not bill every
        // bignum magnitude byte, so logical fees cannot cap its scans.
        if source.work > slice_limit || source.read.pos > slice_limit {
            return Ok(None);
        }
        let layout = match event {
            ParsedEvent::SyntheticAtom(_) => dreamvm_term::YoungBuildLayout::default(),
            ParsedEvent::LocalFun(fields) => {
                fields.module.with_utf8(&mut *atom)??;
                if let Some(node) = fields.creator.node {
                    node.with_utf8(&mut *atom)??;
                }
                dreamvm_term::YoungBuildLayout::local_fun(fields.environment)
                    .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?
            }
            ParsedEvent::Export(fields) => {
                fields.with_names(|module, function| {
                    atom(module)?;
                    atom(function)?;
                    export(module, function, fields.arity)
                })??;
                dreamvm_term::YoungBuildLayout {
                    cold_slots: 1,
                    ..dreamvm_term::YoungBuildLayout::default()
                }
            }
            ParsedEvent::Identity(fields) => {
                if let Some(node) = fields.node {
                    node.with_utf8(&mut *atom)??;
                }
                dreamvm_term::YoungBuildLayout {
                    cold_slots: 1,
                    physical_words: fields.maximum_heap_words(),
                    ..dreamvm_term::YoungBuildLayout::default()
                }
            }
            ParsedEvent::Atom(name) => {
                name.with_utf8(&mut *atom)??;
                dreamvm_term::YoungBuildLayout::default()
            }
            ParsedEvent::Build(event) => event
                .layout()
                .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?,
        };
        direct_words = direct_words
            .checked_add(layout.direct_words)
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        cold_slots = cold_slots
            .checked_add(layout.cold_slots)
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        physical_words = physical_words
            .checked_add(layout.physical_words)
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        if layout.children != 0 {
            pending
                .try_reserve(1)
                .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
            pending.push((
                layout.children,
                depth
                    .checked_add(1)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
            ));
        }
    }
    Ok(Some(B2tMeasure {
        direct_words,
        cold_slots,
        physical_words,
        bytes_used: source.read.pos,
        work_charged: source.work,
        used,
        limits,
    }))
}

/// Fill validated input using its measured options and the common writer.
/// # Errors
/// Leaves partial output unpublished on source or destination refusal.
#[doc(hidden)]
pub fn b2t_build_in_young_cursor(
    cursor: &mut YoungCursor<'_>,
    identity_domain: &VmIdentityDomain,
    bytes: &[u8],
    measure: &B2tMeasure,
    atom: &mut dyn FnMut(&str) -> Result<AtomIndex, SelectedEtfDecodeFailure>,
    export: &mut dyn FnMut(&AtomIndex, &AtomIndex, u32) -> Result<(), SelectedEtfDecodeFailure>,
) -> Result<ExecutionWord, B2tBuildFailure> {
    let mut source = CursorSource {
        source: Source::new(
            bytes,
            measure.limits,
            identity_domain.local_ext_seed(),
            measure.work_charged.max(measure.bytes_used),
        )
        .map_err(B2tBuildFailure::Decode)?,
        atom,
        identity_domain,
        export,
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
    if measure.used {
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
    fn borrowed_local_wrappers_use_latest_hash_and_exact_prefix() {
        let domain = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(domain.clone());
        let (_domain_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::with_capacity_in_term_domain(&lease, 256).unwrap();
        let wrap = |body: &[u8]| {
            let mut hash = crate::SelectedBlockHash::new(domain.local_ext_seed(), body.len());
            hash.push(body);
            [
                vec![131, direct_tag::LOCAL],
                hash.finish().unwrap().to_be_bytes().to_vec(),
                body.to_vec(),
            ]
            .concat()
        };
        let nil = wrap(&[direct_tag::NIL]);
        let nested = [vec![131, direct_tag::LOCAL, 0, 0, 0, 0], nil[1..].to_vec()].concat();
        let tuple = [vec![131, direct_tag::SMALL_TUPLE, 1], nil[1..].to_vec()].concat();
        let record =
            erly_etf::encode_with_prefix(&erly_etf::Term::native_record(erly_etf::NativeRecord {
                module: erly_symbols::Atom::known("fixture"),
                name: erly_symbols::Atom::known("empty"),
                is_exported: true,
                fields: Vec::new(),
            }));
        let local_record = wrap(&record[1..]);
        for (mut bytes, expected_work) in [
            (nil, 4),
            (nested, 5),
            (tuple, 7),
            (local_record, 5 + record.len() - 1),
        ] {
            let width = bytes.len();
            bytes.extend_from_slice(&[42, 99]);
            let measure = b2t_measure_uncompressed(
                domain.local_ext_seed(),
                &bytes,
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut check_atom,
                &mut |_, _, _| Ok(()),
            )
            .unwrap()
            .expect("bounded LOCAL should use the borrowed cursor");
            assert_eq!(measure.bytes_used, width);
            assert_eq!(measure.work_charged, expected_work);
            heap.with_term_scope(|mut scope| {
                scope
                    .collect_with_region_root_inventory_and_min_heap_size(
                        &lease,
                        dreamvm_term::RegionSetCollectionKind::Full,
                        256,
                        |_| {
                            Ok::<_, core::convert::Infallible>((
                                dreamvm_gc::Rootset::with_capacity(0),
                                dreamvm_gc::ProcessRegionPostCollection::none(),
                            ))
                        },
                    )
                    .unwrap();
                let built = scope
                    .with_young_built_term(measure.cold_slots, |cursor| {
                        b2t_build_in_young_cursor(
                            cursor,
                            &domain,
                            &bytes,
                            &measure,
                            &mut atom,
                            &mut |_, _, _| Ok(()),
                        )
                        .map_err(|error| match error {
                            B2tBuildFailure::Young(error) => error,
                            B2tBuildFailure::Decode(error) => {
                                panic!("measured LOCAL failed: {error:?}")
                            }
                        })
                    })
                    .unwrap()
                    .unwrap();
                drop(built);
            });
        }
        let mut corrupt = wrap(&[direct_tag::NIL]);
        corrupt[2] ^= 1;
        assert!(
            b2t_measure_uncompressed(
                domain.local_ext_seed(),
                &corrupt,
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut check_atom,
                &mut |_, _, _| Ok(())
            )
            .unwrap()
            .is_none(),
            "corrupt LOCAL retains original error settlement"
        );
        let mut binary = vec![direct_tag::BINARY, 0, 0, 1, 0];
        binary.extend_from_slice(&[7; 256]);
        assert!(
            b2t_measure_uncompressed(
                domain.local_ext_seed(),
                &wrap(&binary),
                false,
                DecodeLimits::default(),
                64,
                &mut check_atom,
                &mut |_, _, _| Ok(())
            )
            .unwrap()
            .is_none(),
            "prospective LOCAL hashing is bounded before its payload walk"
        );
    }

    #[test]
    fn native_record_definition_metadata_has_no_wire_depth_or_safe_boolean_check() {
        let value = erly_etf::Term::native_record(erly_etf::NativeRecord {
            module: erly_symbols::Atom::known("fixture"),
            name: erly_symbols::Atom::known("empty"),
            is_exported: true,
            fields: Vec::new(),
        });
        let bytes = erly_etf::encode_with_prefix(&value);
        let mut names = Vec::new();
        let measured = b2t_measure_uncompressed(
            0,
            &bytes,
            false,
            DecodeLimits {
                max_depth: 0,
                ..DecodeLimits::default()
            },
            usize::MAX,
            &mut |name| {
                assert_ne!(name, "true", "the flag is not a safe wire-atom effect");
                names.push(name.to_owned());
                Ok(())
            },
            &mut |_, _, _| Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(names, ["fixture", "empty"]);
        assert_eq!(measured.bytes_used, bytes.len());
        assert_eq!(measured.physical_words, 8);
        assert_eq!(measured.cold_slots, 1);
    }

    #[test]
    fn borrowed_measure_declines_large_unbilled_integer_byte_scans() {
        let mut bytes = vec![131, 104, 2];
        for _ in 0..2 {
            bytes.push(111);
            bytes.extend_from_slice(&524_280_u32.to_be_bytes());
            bytes.push(0);
            bytes.resize(bytes.len() + 524_280, 0);
        }
        assert!(
            b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                DecodeLimits::default(),
                64 * 1024,
                &mut |_| unreachable!(),
                &mut |_, _, _| Ok(())
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn borrowed_measure_admits_actual_work_and_stops_before_later_effects() {
        let mut bytes = vec![131, 109];
        bytes.extend_from_slice(&85_316_u32.to_be_bytes());
        bytes.resize(bytes.len() + 85_316, 7);
        let measure = b2t_measure_uncompressed(
            0,
            &bytes,
            false,
            DecodeLimits::default(),
            128 * 4000,
            &mut |_| unreachable!(),
            &mut |_, _, _| Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(measure.bytes_used, bytes.len());
        assert!(
            b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                DecodeLimits::default(),
                measure.bytes_used - 1,
                &mut |_| unreachable!(),
                &mut |_, _, _| Ok(())
            )
            .unwrap()
            .is_none()
        );
        assert!(
            b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                DecodeLimits::default(),
                measure.bytes_used,
                &mut |_| unreachable!(),
                &mut |_, _, _| Ok(())
            )
            .unwrap()
            .is_some()
        );
        // The later atom is left for the ordinary continuation after work refusal.
        assert!(
            b2t_measure_uncompressed(
                0,
                &[131, 104, 2, 97, 1, 119, 1, b'a'],
                false,
                DecodeLimits::default(),
                4,
                &mut |_| panic!("work stopped before this effect"),
                &mut |_, _, _| Ok(())
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn borrowed_atom_names_share_utf8_and_latin1_validation() {
        let utf8 = [131, 119, 2, 0xc3, 0xa9];
        let latin1 = [131, 115, 1, 0xe9];
        for bytes in [&utf8[..], &latin1[..]] {
            let mut checks = 0;
            let measure = b2t_measure_uncompressed(
                0,
                bytes,
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut |name| {
                    assert_eq!(name, "\u{00e9}");
                    checks += 1;
                    Ok(())
                },
                &mut |_, _, _| Ok(()),
            )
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
            b2t_measure_uncompressed(
                0,
                &long,
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut check_atom,
                &mut |_, _, _| Ok(())
            )
            .unwrap()
            .is_some()
        );
        long[2..4].copy_from_slice(&512_u16.to_be_bytes());
        long.extend_from_slice(&[0xc3, 0xa9]);
        assert!(
            b2t_measure_uncompressed(
                0,
                &long,
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut check_atom,
                &mut |_, _, _| Ok(())
            )
            .is_err()
        );
        assert!(
            b2t_measure_uncompressed(
                0,
                &[131, 119, 1, 0xff],
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut |_| { panic!("malformed UTF-8 rejects before destination atom checks") },
                &mut |_, _, _| Ok(())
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
        let measure = b2t_measure_uncompressed(
            0,
            &bytes,
            true,
            limits,
            usize::MAX,
            &mut check_atom,
            &mut |_, _, _| Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(measure.bytes_used, bytes.len() - 1);
        assert_eq!(measure.direct_words, 10);
        assert_eq!(measure.cold_slots, 0);
        let identity_domain = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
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
                        cursor,
                        &identity_domain,
                        &bytes,
                        &measure,
                        &mut atom,
                        &mut |_, _, _| Ok(()),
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
        let measure = b2t_measure_uncompressed(
            0,
            &bytes,
            false,
            limits,
            usize::MAX,
            &mut check_atom,
            &mut |_, _, _| Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(measure.direct_words, 2048);
        let identity_domain = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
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
                        cursor,
                        &identity_domain,
                        &bytes,
                        &measure,
                        &mut atom,
                        &mut |_, _, _| Ok(()),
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
                0,
                &bytes,
                false,
                DecodeLimits {
                    max_depth: 1023,
                    ..limits
                },
                usize::MAX,
                &mut check_atom,
                &mut |_, _, _| Ok(())
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod scalar_tests {
    use super::*;
    use dreamvm_gc::{ProcessHeap, ProcessRegionPostCollection, Rootset};
    use dreamvm_term::{RegionSetNumber, VmIdentityDomain, VmIdentityRuntimeOwner};
    use num_bigint::BigInt;

    #[test]
    fn raw_bitbinary_padding_is_ignored_before_recipe_construction() {
        let mut session = SelectedEtfDecodeSession::new(
            Box::from([131, 77, 0, 0, 0, 1, 1, 255]),
            SelectedEtfDecodeOptions::new(false, false),
            VmIdentityDomain::new(),
            SelectedEtfTermBuildLimits::unlimited(),
        );
        loop {
            match session.resume(4096) {
                SelectedEtfDecodeProgress::Pending { session: next, .. } => session = next,
                SelectedEtfDecodeProgress::Ready { decoded, .. } => {
                    assert!(
                        decoded.into_parts().0.prepare_plan().is_ok(),
                        "unused wire padding has no bitstring value, as in pinned OTP"
                    );
                    break;
                }
                _ => panic!("a structurally valid one-bit payload needs no external effects"),
            }
        }
    }

    fn heap(lease: &dreamvm_term::SchedulerTermLease) -> ProcessHeap {
        heap_with_min(lease, 64)
    }

    fn heap_with_min(lease: &dreamvm_term::SchedulerTermLease, min: usize) -> ProcessHeap {
        let mut heap = ProcessHeap::with_capacity_in_term_domain(lease, min).unwrap();
        heap.with_term_scope(|mut scope| {
            scope.collect_with_region_root_inventory_and_min_heap_size(
                lease,
                dreamvm_term::RegionSetCollectionKind::Full,
                min,
                |_| {
                    Ok::<_, core::convert::Infallible>((
                        Rootset::with_capacity(0),
                        ProcessRegionPostCollection::none(),
                    ))
                },
            )
        })
        .unwrap();
        heap
    }

    #[test]
    fn borrowed_identities_preserve_canonical_provenance_and_actual_stock() {
        let identity_domain = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let remote = erly_symbols::Atom::known("cursor_remote@host");
        let values = [
            YoungBuildEvent::Pid(identity_domain.mint_pid(19, 2).unwrap()),
            YoungBuildEvent::Port(identity_domain.mint_port(31).unwrap()),
            YoungBuildEvent::Reference(identity_domain.mint_ref([1, 2, 3]).unwrap()),
            YoungBuildEvent::Pid(
                identity_domain
                    .classify_pid(
                        erly_symbols::Pid::new(remote.clone(), u32::MAX, 17, 7),
                        None,
                    )
                    .unwrap(),
            ),
            YoungBuildEvent::Port(
                identity_domain
                    .classify_port(erly_symbols::Port::new(remote.clone(), u64::MAX, 7), None)
                    .unwrap(),
            ),
            YoungBuildEvent::Reference(
                identity_domain
                    .classify_ref(
                        erly_symbols::Ref::new(remote, 7, &[1, 2, 3, 4, 5]).unwrap(),
                        None,
                    )
                    .unwrap(),
            ),
        ];
        for value in values {
            let wire = match &value {
                YoungBuildEvent::Pid(value) => erly_etf::Term::Pid(value.to_erly()),
                YoungBuildEvent::Port(value) => erly_etf::Term::Port(value.to_erly()),
                YoungBuildEvent::Reference(value) => erly_etf::Term::Reference(value.to_erly()),
                _ => unreachable!(),
            };
            let bytes = erly_etf::encode_with_prefix(&wire);
            let actual_words = value.layout().unwrap().physical_words;
            let limits = DecodeLimits::default();
            let measure = b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                limits,
                usize::MAX,
                &mut |_| Ok(()),
                &mut |_, _, _| Ok(()),
            )
            .unwrap()
            .unwrap();
            assert_eq!(measure.direct_words, 0);
            assert_eq!(measure.cold_slots, 1);
            assert_eq!(measure.work_charged, 3);
            assert!(actual_words <= measure.physical_words);
            let mut heap = heap(&lease);
            heap.with_term_scope(|mut scope| {
                let built = scope
                    .with_young_built_term(measure.cold_slots, |cursor| {
                        let root = b2t_build_in_young_cursor(
                            cursor,
                            &identity_domain,
                            &bytes,
                            &measure,
                            &mut |name| Ok(dreamvm_term::atom_registry::intern(name)),
                            &mut |_, _, _| Ok(()),
                        )
                        .unwrap();
                        cursor.with_term_ref(root, |term| match &value {
                            YoungBuildEvent::Pid(expected) => {
                                let actual = term.with_pid(Clone::clone).unwrap().unwrap();
                                assert_eq!(&actual, expected);
                                assert_eq!(
                                    actual.local_parts(&identity_domain),
                                    expected.local_parts(&identity_domain)
                                );
                            }
                            YoungBuildEvent::Port(expected) => {
                                let actual = term.as_port().unwrap().unwrap();
                                assert_eq!(&actual, expected);
                                assert_eq!(
                                    actual.local_parts(&identity_domain),
                                    expected.local_parts(&identity_domain)
                                );
                            }
                            YoungBuildEvent::Reference(expected) => {
                                let actual = term.with_ordinary_ref(Clone::clone).unwrap().unwrap();
                                assert_eq!(&actual, expected);
                                assert_eq!(
                                    actual.local_parts(&identity_domain),
                                    expected.local_parts(&identity_domain)
                                );
                            }
                            _ => unreachable!(),
                        })?;
                        assert_eq!(cursor.allocation_report().physical_words, actual_words);
                        Ok(root)
                    })
                    .unwrap()
                    .unwrap();
                drop(built);
            });
        }
    }

    #[test]
    fn borrowed_local_fun_uses_owning_creator_and_final_capture_stock() {
        for environment in [0, 1, 65, 255] {
            let value = erly_etf::Term::new_fun(erly_etf::NewFun {
                size: 0,
                arity: 2,
                uniq: [3; 16],
                index: 7,
                module: erly_symbols::Atom::known("cursor_fun_fixture"),
                old_index: -5,
                old_uniq: -7,
                pid: erly_symbols::Pid::new(erly_symbols::Atom::known("creator@remote"), 19, 2, 7),
                free_vars: (0..environment)
                    .map(|value| erly_etf::Term::SmallInteger(value as u8))
                    .collect(),
            });
            let mut bytes = erly_etf::encode_with_prefix(&value);
            bytes[2..6].copy_from_slice(&u32::MAX.to_be_bytes());
            let limits = DecodeLimits {
                max_depth: usize::from(environment != 0) as u32,
                ..DecodeLimits::default()
            };
            let mut names = Vec::new();
            let measure = b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                limits,
                usize::MAX,
                &mut |name| {
                    names.push(name.to_owned());
                    Ok(())
                },
                &mut |_, _, _| Ok(()),
            )
            .unwrap()
            .unwrap();
            assert_eq!(names, ["cursor_fun_fixture", "creator@remote"]);
            assert_eq!(measure.direct_words, 0);
            assert_eq!(measure.cold_slots, 1);
            assert_eq!(measure.physical_words, 2 + environment);
            assert_eq!(measure.work_charged, 7 + 2 * environment);
            let identity_domain = VmIdentityDomain::new();
            let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
            let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
            let mut heap = heap_with_min(&lease, measure.physical_words.max(64));
            heap.with_term_scope(|mut scope| {
                let built = scope
                    .with_young_built_term(measure.cold_slots, |cursor| {
                        let word = b2t_build_in_young_cursor(
                            cursor,
                            &identity_domain,
                            &bytes,
                            &measure,
                            &mut |name| Ok(dreamvm_term::atom_registry::intern(name)),
                            &mut |_, _, _| Ok(()),
                        )
                        .unwrap();
                        let fun = cursor
                            .with_term_ref(word, |term| term.fun_metadata())?
                            .unwrap()
                            .unwrap();
                        assert_eq!(fun.module().atom().as_str(), "cursor_fun_fixture");
                        assert_eq!(
                            fun.creator().unwrap().local_parts(&identity_domain),
                            Some((0, 0))
                        );
                        assert_eq!(fun.arity(), 2);
                        assert_eq!(fun.index(), 7);
                        assert_eq!(fun.old_index(), -5);
                        assert_eq!(fun.old_uniq(), (-7_i32) as u32);
                        assert_eq!(fun.new_uniq(), Some(&[3; 16]));
                        assert_eq!(fun.environment_len(), environment);
                        assert_eq!(
                            cursor.allocation_report().physical_words,
                            measure.physical_words
                        );
                        Ok(word)
                    })
                    .unwrap()
                    .unwrap();
                drop(built);
            });
        }
    }

    #[test]
    fn borrowed_export_preserves_admission_order_global_identity_and_zero_stock() {
        let bytes = erly_etf::encode_with_prefix(&erly_etf::Term::Export(erly_etf::Export {
            module: erly_symbols::Atom::known("erlang"),
            function: erly_symbols::Atom::known("length"),
            arity: 1,
        }));
        let calls = std::cell::RefCell::new(Vec::new());
        let measure = b2t_measure_uncompressed(
            0,
            &bytes,
            false,
            DecodeLimits::default(),
            usize::MAX,
            &mut |name| {
                calls.borrow_mut().push(format!("atom:{name}"));
                Ok(())
            },
            &mut |module, function, arity| {
                calls
                    .borrow_mut()
                    .push(format!("export:{module}:{function}/{arity}"));
                Ok(())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            ["atom:erlang", "atom:length", "export:erlang:length/1"]
        );
        assert_eq!(measure.direct_words, 0);
        assert_eq!(measure.cold_slots, 1);
        assert_eq!(measure.physical_words, 0);
        assert_eq!(measure.work_charged, 5);
        let identity_domain = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = heap(&lease);
        heap.with_term_scope(|mut scope| {
            let built = scope
                .with_young_built_term(2, |cursor| {
                    let mut roots = Vec::new();
                    for _ in 0..2 {
                        calls.borrow_mut().clear();
                        let root = b2t_build_in_young_cursor(
                            cursor,
                            &identity_domain,
                            &bytes,
                            &measure,
                            &mut |name| {
                                calls.borrow_mut().push(format!("atom:{name}"));
                                Ok(dreamvm_term::atom_registry::intern(name))
                            },
                            &mut |module, function, arity| {
                                calls.borrow_mut().push(format!(
                                    "export:{}:{}/{arity}",
                                    module.atom().as_str(),
                                    function.atom().as_str()
                                ));
                                Ok(())
                            },
                        )
                        .unwrap();
                        roots.push(root);
                        assert_eq!(
                            *calls.borrow(),
                            ["atom:erlang", "atom:length", "export:erlang:length/1"]
                        );
                    }
                    assert!(
                        cursor
                            .with_term_ref(roots[0], |left| {
                                cursor
                                    .with_term_ref(roots[1], |right| left.same_tagged_word(&right))
                            })??
                            .unwrap()
                    );
                    let fun = cursor
                        .with_term_ref(roots[0], |term| term.fun_metadata())?
                        .unwrap()
                        .unwrap();
                    assert_eq!(fun.kind(), dreamvm_term::FunKind::External);
                    assert_eq!(fun.module().atom().as_str(), "erlang");
                    assert_eq!(fun.function().atom().as_str(), "length");
                    assert_eq!(fun.arity(), 1);
                    assert_eq!(fun.environment_len(), 0);
                    assert!(fun.creator().is_none());
                    assert_eq!(cursor.allocation_report().physical_words, 0);
                    Ok(roots[0])
                })
                .unwrap()
                .unwrap();
            drop(built);
        });
        assert!(matches!(
            b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut |_| Ok(()),
                &mut |_, _, _| Err(SelectedEtfDecodeFailure::Badarg(
                    EtfError::UnsupportedTermShape {
                        reason: "active export refused"
                    }
                ))
            ),
            Err(SelectedEtfDecodeFailure::Badarg(_))
        ));
    }

    #[test]
    fn borrowed_magic_marker_keeps_recovery_with_the_recipe() {
        let domain = VmIdentityDomain::new();
        let reference = domain.mint_magic_ref([1, 1 << 17, 3]).unwrap();
        let bytes = erly_etf::encode_with_prefix(&erly_etf::Term::Reference(reference.to_erly()));
        assert!(
            b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut |_| panic!("direct refusal precedes atom admission"),
                &mut |_, _, _| Ok(())
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn borrowed_map_duplicates_are_badarg_after_unpublished_children_finish() {
        for pairs in [2_u32, 33] {
            let mut bytes = vec![131, 116];
            bytes.extend_from_slice(&pairs.to_be_bytes());
            for _ in 0..pairs {
                bytes.extend_from_slice(&[97, 1, 97, 2]);
            }
            let limits = DecodeLimits::default();
            let measure = b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                limits,
                usize::MAX,
                &mut |_| Ok(()),
                &mut |_, _, _| Ok(()),
            )
            .unwrap()
            .unwrap();
            let identity_domain = VmIdentityDomain::new();
            let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
            let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
            let mut heap = heap_with_min(&lease, 4096);
            heap.with_term_scope(|mut scope| {
                let result = scope.with_young_built_term(measure.cold_slots, |cursor| {
                    assert!(matches!(
                        b2t_build_in_young_cursor(
                            cursor,
                            &identity_domain,
                            &bytes,
                            &measure,
                            &mut |_| unreachable!(),
                            &mut |_, _, _| Ok(())
                        ),
                        Err(B2tBuildFailure::Decode(SelectedEtfDecodeFailure::Badarg(_)))
                    ));
                    Err::<ExecutionWord, _>(RegionSetTermBuildRejection::InvalidBuiltTerm.into())
                });
                assert!(result.is_err());
            });
        }
    }

    #[test]
    fn borrowed_integer_layout_matches_normalized_values_and_cold_pressure() {
        let cases = [
            (true, vec![0, 0, 0], BigInt::from(0), 0),
            (
                false,
                ((1_u64 << 59) - 1).to_le_bytes().to_vec(),
                BigInt::from((1_i64 << 59) - 1),
                0,
            ),
            (
                true,
                (1_u64 << 59).to_le_bytes().to_vec(),
                BigInt::from(-(1_i64 << 59)),
                0,
            ),
            (
                false,
                (1_u64 << 59).to_le_bytes().to_vec(),
                BigInt::from(1_u64 << 59),
                2,
            ),
            (
                true,
                ((1_u64 << 59) + 1).to_le_bytes().to_vec(),
                -BigInt::from((1_u64 << 59) + 1),
                2,
            ),
            (
                true,
                (1_u64 << 63).to_le_bytes().to_vec(),
                BigInt::from(i64::MIN),
                2,
            ),
            (
                false,
                vec![3, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0],
                (BigInt::from(1) << 64) + 3,
                3,
            ),
        ];
        for (negative, digits, expected, words) in cases {
            let mut bytes = vec![131, 110, digits.len() as u8, u8::from(negative)];
            bytes.extend_from_slice(&digits);
            let limits = DecodeLimits::default();
            let measure = b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                limits,
                usize::MAX,
                &mut |_| Ok(()),
                &mut |_, _, _| Ok(()),
            )
            .unwrap()
            .unwrap();
            assert_eq!(measure.direct_words, 0);
            assert_eq!(measure.physical_words, words);
            assert_eq!(measure.cold_slots, usize::from(words != 0));
            let identity_domain = VmIdentityDomain::new();
            let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
            let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
            let mut heap = heap(&lease);
            heap.with_term_scope(|mut scope| {
                let result = scope
                    .with_young_built_term(measure.cold_slots, |cursor| {
                        let root = b2t_build_in_young_cursor(
                            cursor,
                            &identity_domain,
                            &bytes,
                            &measure,
                            &mut |_| unreachable!(),
                            &mut |_, _, _| Ok(()),
                        )
                        .unwrap();
                        let actual = cursor
                            .with_term_ref(root, |term| term.as_number())?
                            .unwrap()
                            .unwrap();
                        let actual = match actual {
                            RegionSetNumber::Small(value) => BigInt::from(value),
                            RegionSetNumber::BigInt(value) => value,
                            _ => panic!("an integer payload remains an integer"),
                        };
                        assert_eq!(actual, expected);
                        assert_eq!(
                            cursor.allocation_report().physical_words,
                            measure.physical_words
                        );
                        Ok(root)
                    })
                    .unwrap()
                    .unwrap();
                drop(result);
            });
        }
    }

    #[test]
    fn borrowed_bitbinary_layout_keeps_threshold_and_normalizes_padding() {
        for (len, last_bits) in [(1, 1_u8), (64, 7), (64, 8), (65, 1), (65, 8)] {
            let mut bytes = vec![131, 77];
            bytes.extend_from_slice(&(len as u32).to_be_bytes());
            bytes.push(last_bits);
            bytes.resize(bytes.len() + len, 0xff);
            let bit_len = ((len - 1) as u64) * 8 + u64::from(last_bits);
            let mut expected = vec![0xff; len];
            *expected.last_mut().unwrap() &= u8::MAX << (8 - last_bits);
            let limits = DecodeLimits::default();
            let measure = b2t_measure_uncompressed(
                0,
                &bytes,
                false,
                limits,
                usize::MAX,
                &mut |_| Ok(()),
                &mut |_, _, _| Ok(()),
            )
            .unwrap()
            .unwrap();
            assert_eq!(
                measure.direct_words,
                if len <= 64 { 3 + len.div_ceil(8) } else { 6 }
            );
            assert_eq!(
                measure.physical_words,
                if len <= 64 { measure.direct_words } else { 9 }
            );
            let identity_domain = VmIdentityDomain::new();
            let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
            let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
            let mut heap = heap(&lease);
            heap.with_term_scope(|mut scope| {
                let result = scope
                    .with_young_built_term(measure.cold_slots, |cursor| {
                        let root = b2t_build_in_young_cursor(
                            cursor,
                            &identity_domain,
                            &bytes,
                            &measure,
                            &mut |_| unreachable!(),
                            &mut |_, _, _| Ok(()),
                        )
                        .unwrap();
                        cursor.with_term_ref(root, |term| {
                            assert_eq!(term.bitstring_bit_len().unwrap(), Some(bit_len));
                            let mut source = term.prepare_binary_match_source().unwrap().unwrap();
                            assert!(source.match_bytes(bit_len, &expected));
                        })?;
                        assert_eq!(
                            cursor.allocation_report().physical_words,
                            measure.physical_words
                        );
                        Ok(root)
                    })
                    .unwrap()
                    .unwrap();
                drop(result);
            });
        }
        assert!(
            b2t_measure_uncompressed(
                0,
                &[131, 77, 0, 0, 0, 0, 0],
                false,
                DecodeLimits::default(),
                usize::MAX,
                &mut |_| Ok(()),
                &mut |_, _, _| Ok(())
            )
            .is_err()
        );
    }
}
