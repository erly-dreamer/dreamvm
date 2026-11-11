//! Checked scalar wire reads shared by streaming and resident decoding.

use super::{Atom, EtfError, SelectedEtfDecodeFailure, direct_tag};

fn malformed(error: erly_etf::DecodeError) -> SelectedEtfDecodeFailure {
    SelectedEtfDecodeFailure::Badarg(EtfError::Decode(error))
}

/// A validated wire spelling, without an allocated canonical atom owner.
/// Internal references still resolve through the original global registry.
#[derive(Clone, Copy)]
pub(super) enum WireAtomName<'a> {
    Utf8(&'a str),
    Latin1(&'a [u8]),
    Internal(u32),
}

impl WireAtomName<'_> {
    pub(super) fn into_atom(self) -> Result<Atom, SelectedEtfDecodeFailure> {
        if let Self::Internal(index) = self {
            return dreamvm_term::atom_registry::resolve(index)
                .map(|entry| entry.atom_index().atom().clone())
                .ok_or_else(|| malformed(erly_etf::DecodeError::InvalidAtom));
        }
        self.with_utf8(|name| Atom::from_utf8(name.as_bytes()))?
            .map_err(|_| malformed(erly_etf::DecodeError::InvalidAtom))
    }

    pub(super) fn with_utf8<R>(
        self,
        read: impl FnOnce(&str) -> R,
    ) -> Result<R, SelectedEtfDecodeFailure> {
        match self {
            Self::Utf8(name) => Ok(read(name)),
            Self::Internal(index) => {
                let entry = dreamvm_term::atom_registry::resolve(index)
                    .ok_or_else(|| malformed(erly_etf::DecodeError::InvalidAtom))?;
                Ok(read(entry.name()))
            }
            Self::Latin1(bytes) => {
                if bytes.is_ascii() {
                    let name = core::str::from_utf8(bytes)
                        .map_err(|_| malformed(erly_etf::DecodeError::InvalidAtom))?;
                    return Ok(read(name));
                }
                let mut utf8 = [0; 510];
                let mut len = 0;
                for byte in bytes.iter().copied() {
                    if byte.is_ascii() {
                        utf8[len] = byte;
                        len += 1;
                    } else {
                        utf8[len] = 0xc0 | byte >> 6;
                        utf8[len + 1] = 0x80 | byte & 0x3f;
                        len += 2;
                    }
                }
                let name = core::str::from_utf8(&utf8[..len])
                    .map_err(|_| malformed(erly_etf::DecodeError::InvalidAtom))?;
                Ok(read(name))
            }
        }
    }
}

pub(super) struct ReadCursor {
    pub(super) pos: usize,
    pub(super) maximum_payload_bytes: usize,
}

impl ReadCursor {
    pub(super) fn new(pos: usize, maximum_payload_bytes: usize) -> Self {
        Self {
            pos,
            maximum_payload_bytes,
        }
    }
    pub(super) fn read_u8(&mut self, bytes: &[u8]) -> Result<u8, SelectedEtfDecodeFailure> {
        Ok(self.read_bytes(bytes, 1)?[0])
    }

    pub(super) fn read_u16(&mut self, bytes: &[u8]) -> Result<u16, SelectedEtfDecodeFailure> {
        let bytes: [u8; 2] = self
            .read_bytes(bytes, 2)?
            .try_into()
            .expect("two requested ETF bytes have width two");
        Ok(u16::from_be_bytes(bytes))
    }

    pub(super) fn read_u32(&mut self, bytes: &[u8]) -> Result<u32, SelectedEtfDecodeFailure> {
        let bytes: [u8; 4] = self
            .read_bytes(bytes, 4)?
            .try_into()
            .expect("four requested ETF bytes have width four");
        Ok(u32::from_be_bytes(bytes))
    }

    pub(super) fn read_u64(&mut self, bytes: &[u8]) -> Result<u64, SelectedEtfDecodeFailure> {
        let bytes: [u8; 8] = self
            .read_bytes(bytes, 8)?
            .try_into()
            .expect("eight requested ETF bytes have width eight");
        Ok(u64::from_be_bytes(bytes))
    }

    pub(super) fn read_bytes<'a>(
        &mut self,
        bytes: &'a [u8],
        len: usize,
    ) -> Result<&'a [u8], SelectedEtfDecodeFailure> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| malformed(erly_etf::DecodeError::Truncated))?;
        if end > self.maximum_payload_bytes {
            return Err(SelectedEtfDecodeFailure::Badarg(
                EtfError::SizeLimitExceeded {
                    size: end,
                    max: self.maximum_payload_bytes,
                },
            ));
        }
        let bytes = bytes
            .get(self.pos..end)
            .ok_or_else(|| malformed(erly_etf::DecodeError::Truncated))?;
        self.pos = end;
        Ok(bytes)
    }

    pub(super) fn read_atom_name_for_tag<'a>(
        &mut self,
        bytes: &'a [u8],
        tag: u8,
    ) -> Result<WireAtomName<'a>, SelectedEtfDecodeFailure> {
        let invalid = || malformed(erly_etf::DecodeError::InvalidAtom);
        Ok(match tag {
            direct_tag::ATOM_UTF8 | direct_tag::SMALL_ATOM_UTF8 => {
                let len = if tag == direct_tag::ATOM_UTF8 {
                    usize::from(self.read_u16(bytes)?)
                } else {
                    usize::from(self.read_u8(bytes)?)
                };
                let name =
                    core::str::from_utf8(self.read_bytes(bytes, len)?).map_err(|_| invalid())?;
                if name.len() > 255 && name.chars().count() > 255 {
                    return Err(invalid());
                }
                WireAtomName::Utf8(name)
            }
            direct_tag::ATOM | direct_tag::SMALL_ATOM => {
                let len = if tag == direct_tag::ATOM {
                    usize::from(self.read_u16(bytes)?)
                } else {
                    usize::from(self.read_u8(bytes)?)
                };
                let name = self.read_bytes(bytes, len)?;
                if name.len() > 255 {
                    return Err(invalid());
                }
                WireAtomName::Latin1(name)
            }
            direct_tag::ATOM_INTERNAL_REF2 | direct_tag::ATOM_INTERNAL_REF3 => {
                let index = if tag == direct_tag::ATOM_INTERNAL_REF2 {
                    u32::from(self.read_u16(bytes)?)
                } else {
                    (u32::from(self.read_u8(bytes)?) << 16) | u32::from(self.read_u16(bytes)?)
                };
                if dreamvm_term::atom_registry::resolve(index).is_none() {
                    return Err(invalid());
                }
                WireAtomName::Internal(index)
            }
            direct_tag::ATOM_CACHE_REF => {
                let _ = self.read_u8(bytes)?;
                return Err(malformed(erly_etf::DecodeError::AtomCacheRef));
            }
            other => return Err(malformed(erly_etf::DecodeError::UnknownTag(other))),
        })
    }

    pub(super) fn read_atom_for_tag(
        &mut self,
        bytes: &[u8],
        tag: u8,
    ) -> Result<Atom, SelectedEtfDecodeFailure> {
        self.read_atom_name_for_tag(bytes, tag)?.into_atom()
    }

    pub(super) fn parse_legacy_float_field(raw: &[u8]) -> Result<f64, erly_etf::DecodeError> {
        let Some(end) = raw.iter().position(|&b| b == 0) else {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        };
        let slice = &raw[..end];
        if slice.is_empty() || slice.len() > 31 {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }
        let mut buf = [0_u8; 31];
        let mut i = 0;

        // 1. Optional '+' | '-'
        if i < slice.len() && (slice[i] == b'+' || slice[i] == b'-') {
            buf[i] = slice[i];
            i += 1;
        }

        // 2. At least one ASCII digit
        let start_digits = i;
        while i < slice.len() && slice[i].is_ascii_digit() {
            buf[i] = slice[i];
            i += 1;
        }
        if i == start_digits {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }

        // 3. Required '.' or ',' (normalized to '.')
        if i >= slice.len() || (slice[i] != b'.' && slice[i] != b',') {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }
        buf[i] = b'.';
        i += 1;

        // 4. At least one ASCII digit
        let frac_digits = i;
        while i < slice.len() && slice[i].is_ascii_digit() {
            buf[i] = slice[i];
            i += 1;
        }
        if i == frac_digits {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }

        // 5. Optional exponent: 'e' | 'E', optional '+' | '-', at least one ASCII digit
        if i < slice.len() && (slice[i] == b'e' || slice[i] == b'E') {
            buf[i] = slice[i];
            i += 1;
            if i < slice.len() && (slice[i] == b'+' || slice[i] == b'-') {
                buf[i] = slice[i];
                i += 1;
            }
            let exp_digits = i;
            while i < slice.len() && slice[i].is_ascii_digit() {
                buf[i] = slice[i];
                i += 1;
            }
            if i == exp_digits {
                return Err(erly_etf::DecodeError::InvalidLegacyFloat);
            }
        }

        // 6. Must reach end (immediate NUL terminator, no trailing chars or whitespace)
        if i != slice.len() {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }

        let text = core::str::from_utf8(&buf[..end])
            .map_err(|_| erly_etf::DecodeError::InvalidLegacyFloat)?;
        let value = text
            .parse::<f64>()
            .map_err(|_| erly_etf::DecodeError::InvalidLegacyFloat)?;
        if !value.is_finite() {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }
        Ok(value)
    }
    pub(super) fn read_integer_i64(
        &mut self,
        bytes: &[u8],
    ) -> Result<i64, SelectedEtfDecodeFailure> {
        let tag = self.read_u8(bytes)?;
        match tag {
            direct_tag::SMALL_INTEGER => Ok(i64::from(self.read_u8(bytes)?)),
            direct_tag::INTEGER => Ok(i64::from(self.read_u32(bytes)? as i32)),
            direct_tag::SMALL_BIG | direct_tag::LARGE_BIG => {
                let digit_count = if tag == direct_tag::SMALL_BIG {
                    usize::from(self.read_u8(bytes)?)
                } else {
                    usize::try_from(self.read_u32(bytes)?)
                        .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?
                };
                let negative = self.read_u8(bytes)? != 0;
                let digits = self.read_bytes(bytes, digit_count)?;
                if digit_count > 8
                    || digits
                        .get(8..)
                        .is_some_and(|rest| rest.iter().any(|b| *b != 0))
                {
                    return Err(malformed(erly_etf::DecodeError::IntegerOutOfRangeI32));
                }
                let mut magnitude = [0_u8; 8];
                magnitude[..digits.len().min(8)].copy_from_slice(&digits[..digits.len().min(8)]);
                let magnitude = u64::from_le_bytes(magnitude);
                if negative {
                    i64::try_from(magnitude)
                        .ok()
                        .and_then(i64::checked_neg)
                        .ok_or_else(|| malformed(erly_etf::DecodeError::IntegerOutOfRangeI32))
                } else {
                    i64::try_from(magnitude)
                        .map_err(|_| malformed(erly_etf::DecodeError::IntegerOutOfRangeI32))
                }
            }
            _ => Err(malformed(erly_etf::DecodeError::IntegerOutOfRangeI32)),
        }
    }

    pub(super) fn read_new_fun_word(
        &mut self,
        bytes: &[u8],
    ) -> Result<u32, SelectedEtfDecodeFailure> {
        let value = self.read_integer_i64(bytes)?;
        if !(-(1_i64 << 59)..=(1_i64 << 59) - 1).contains(&value) {
            return Err(malformed(erly_etf::DecodeError::IntegerOutOfRangeI32));
        }
        Ok(value as u32)
    }
}

/// Parsed wire fields, before the receiving VM classifies a canonical value.
/// A missing node is the LOCAL_EXT implicit node, not an identity authority.
pub(super) struct WireIdentityFields<Node> {
    pub(super) node: Option<Node>,
    kind: WireIdentityKind,
}

enum WireIdentityKind {
    Pid {
        id: u32,
        serial: u32,
        creation: u32,
    },
    Port {
        id: u64,
        creation: u32,
    },
    Reference {
        ids: [u32; 5],
        count: usize,
        creation: u32,
    },
}

impl<Node> WireIdentityFields<Node> {
    pub(super) fn map_node<T>(
        self,
        map: impl FnOnce(Node) -> Result<T, SelectedEtfDecodeFailure>,
    ) -> Result<WireIdentityFields<T>, SelectedEtfDecodeFailure> {
        Ok(WireIdentityFields {
            node: self.node.map(map).transpose()?,
            kind: self.kind,
        })
    }

    /// Bound cold-shell pressure without creating an identity or node lease.
    /// The writer still charges the classified value's actual stock.
    pub(super) fn maximum_heap_words(&self) -> usize {
        match self.kind {
            WireIdentityKind::Pid { .. } | WireIdentityKind::Port { .. } => 4,
            WireIdentityKind::Reference { count, .. } => 4 + count / 2,
        }
    }

    pub(super) fn may_recover_magic(&self) -> bool {
        match self.kind {
            WireIdentityKind::Reference { ids, count, .. } if count > 1 => {
                ids[1] & (1 << 17) != 0 && ids[1] & (1 << 16) == 0
            }
            _ => false,
        }
    }
}

impl WireIdentityFields<Atom> {
    pub(super) fn classify(
        self,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<dreamvm_term::YoungBuildEvent<'static>, SelectedEtfDecodeFailure> {
        use dreamvm_term::YoungBuildEvent;
        use erly_symbols::{Pid, Port, Ref};
        let classified = |error| match error {
            dreamvm_term::IdentityClassificationError::NodeEntryCapacity => {
                SelectedEtfDecodeFailure::Capacity
            }
            error => SelectedEtfDecodeFailure::Badarg(EtfError::IdentityClassification(error)),
        };
        let local = |error| SelectedEtfDecodeFailure::Badarg(EtfError::LocalIdentity(error));
        Ok(match self.kind {
            WireIdentityKind::Pid {
                id,
                serial,
                creation,
            } => YoungBuildEvent::Pid(match self.node {
                Some(node) => domain
                    .classify_pid(Pid::new(node, id, serial, creation), None)
                    .map_err(classified)?,
                None => domain.mint_pid(id, serial).map_err(local)?,
            }),
            WireIdentityKind::Port { id, creation } => YoungBuildEvent::Port(match self.node {
                Some(node) => domain
                    .classify_port(Port::new(node, id, creation), None)
                    .map_err(classified)?,
                None => domain.mint_port(id).map_err(local)?,
            }),
            WireIdentityKind::Reference {
                ids,
                count,
                creation,
            } => {
                let (node, creation) = match self.node {
                    Some(node) => (node, creation),
                    None => {
                        let wire = domain.wire_identity();
                        (wire.atom().clone(), wire.creation())
                    }
                };
                let value = Ref::new(node, creation, &ids[..count])
                    .map_err(|_| malformed(erly_etf::DecodeError::RefTooManyIds))?;
                YoungBuildEvent::Reference(domain.classify_ref(value, None).map_err(classified)?)
            }
        })
    }
}

impl ReadCursor {
    pub(super) fn read_identity_fields<'a>(
        &mut self,
        bytes: &'a [u8],
        tag: u8,
        local: bool,
    ) -> Result<WireIdentityFields<WireAtomName<'a>>, SelectedEtfDecodeFailure> {
        let count = match tag {
            direct_tag::NEW_REFERENCE | direct_tag::NEWER_REFERENCE => {
                let count = usize::from(self.read_u16(bytes)?);
                if count > 5 {
                    return Err(malformed(erly_etf::DecodeError::RefTooManyIds));
                }
                count
            }
            _ => 1,
        };
        let node_tag = self.read_u8(bytes)?;
        let node = if node_tag == direct_tag::NIL && local {
            None
        } else {
            Some(self.read_atom_name_for_tag(bytes, node_tag)?)
        };
        let kind = match tag {
            direct_tag::PID | direct_tag::NEW_PID => {
                let id = self.read_u32(bytes)?;
                let serial = self.read_u32(bytes)?;
                let creation = if tag == direct_tag::PID {
                    self.read_tiny_creation(bytes, tag)?
                } else {
                    self.read_u32(bytes)?
                };
                WireIdentityKind::Pid {
                    id,
                    serial,
                    creation,
                }
            }
            direct_tag::PORT | direct_tag::NEW_PORT | direct_tag::V4_PORT => {
                let id = if tag == direct_tag::V4_PORT {
                    self.read_u64(bytes)?
                } else {
                    u64::from(self.read_u32(bytes)?)
                };
                let creation = if tag == direct_tag::PORT {
                    self.read_tiny_creation(bytes, tag)?
                } else {
                    self.read_u32(bytes)?
                };
                WireIdentityKind::Port { id, creation }
            }
            direct_tag::REFERENCE | direct_tag::NEW_REFERENCE | direct_tag::NEWER_REFERENCE => {
                let mut ids = [0; 5];
                // The old single-word form places its ID before creation.
                if tag == direct_tag::REFERENCE {
                    ids[0] = self.read_u32(bytes)?;
                }
                let creation = if tag == direct_tag::NEWER_REFERENCE {
                    self.read_u32(bytes)?
                } else {
                    self.read_tiny_creation(bytes, tag)?
                };
                if tag != direct_tag::REFERENCE {
                    for id in &mut ids[..count] {
                        *id = self.read_u32(bytes)?;
                    }
                }
                if tag != direct_tag::NEWER_REFERENCE && count > 0 && ids[0] >= 1 << 18 {
                    return Err(SelectedEtfDecodeFailure::Badarg(
                        EtfError::LegacyReferenceNumberOutOfRange,
                    ));
                }
                if count == 0 {
                    return Err(malformed(erly_etf::DecodeError::RefTooManyIds));
                }
                WireIdentityKind::Reference {
                    ids,
                    count,
                    creation,
                }
            }
            _ => return Err(malformed(erly_etf::DecodeError::UnknownTag(tag))),
        };
        Ok(WireIdentityFields { node, kind })
    }

    fn read_tiny_creation(
        &mut self,
        bytes: &[u8],
        tag: u8,
    ) -> Result<u32, SelectedEtfDecodeFailure> {
        let value = self.read_u8(bytes)?;
        if value > 3 {
            return Err(malformed(erly_etf::DecodeError::InvalidCreation {
                tag,
                value,
            }));
        }
        Ok(u32::from(value))
    }
}

/// NEW_FUN_EXT header fields; capture terms remain with the stream reader.
pub(super) struct WireNewFunFields<Node> {
    pub(super) module: Node,
    pub(super) creator: WireIdentityFields<Node>,
    pub(super) arity: u8,
    pub(super) index: u32,
    pub(super) old_index: i32,
    pub(super) old_uniq: u32,
    pub(super) new_uniq: [u8; 16],
    pub(super) environment: usize,
}

impl<Node> WireNewFunFields<Node> {
    pub(super) fn map_atoms<T>(
        self,
        mut map: impl FnMut(Node) -> Result<T, SelectedEtfDecodeFailure>,
    ) -> Result<WireNewFunFields<T>, SelectedEtfDecodeFailure> {
        Ok(WireNewFunFields {
            module: map(self.module)?,
            creator: self.creator.map_node(map)?,
            arity: self.arity,
            index: self.index,
            old_index: self.old_index,
            old_uniq: self.old_uniq,
            new_uniq: self.new_uniq,
            environment: self.environment,
        })
    }
}

impl ReadCursor {
    pub(super) fn read_new_fun_fields<'a>(
        &mut self,
        bytes: &'a [u8],
        local: bool,
    ) -> Result<WireNewFunFields<WireAtomName<'a>>, SelectedEtfDecodeFailure> {
        // Pinned external.c intentionally ignores the encoded Size field.
        let _size = self.read_u32(bytes)?;
        let arity = self.read_u8(bytes)?;
        let new_uniq = self
            .read_bytes(bytes, 16)?
            .try_into()
            .expect("requested uniq has sixteen bytes");
        let index = self.read_u32(bytes)?;
        let environment = self.read_u32(bytes)?;
        if environment > 255 {
            return Err(malformed(erly_etf::DecodeError::NewFunTooManyFreeVars {
                declared: environment,
            }));
        }
        let tag = self.read_u8(bytes)?;
        let module = self.read_atom_name_for_tag(bytes, tag)?;
        let old_index = self.read_new_fun_word(bytes)? as i32;
        let old_uniq = self.read_new_fun_word(bytes)?;
        let tag = self.read_u8(bytes)?;
        if !matches!(tag, direct_tag::NEW_PID | direct_tag::PID) {
            return Err(malformed(erly_etf::DecodeError::NewFunPidExpected {
                observed_tag: tag,
            }));
        }
        let creator = self.read_identity_fields(bytes, tag, local)?;
        Ok(WireNewFunFields {
            module,
            creator,
            arity,
            index,
            old_index,
            old_uniq,
            new_uniq,
            environment: environment as usize,
        })
    }
}

/// EXPORT_EXT metadata, independent of the destination export registry.
pub(super) struct WireExportFields<Node> {
    pub(super) module: Node,
    pub(super) function: Node,
    pub(super) arity: u32,
}

impl<Node> WireExportFields<Node> {
    pub(super) fn map_atoms<T>(
        self,
        mut map: impl FnMut(Node) -> Result<T, SelectedEtfDecodeFailure>,
    ) -> Result<WireExportFields<T>, SelectedEtfDecodeFailure> {
        Ok(WireExportFields {
            module: map(self.module)?,
            function: map(self.function)?,
            arity: self.arity,
        })
    }
}

impl WireExportFields<WireAtomName<'_>> {
    pub(super) fn with_names<R>(
        &self,
        read: impl FnOnce(&str, &str) -> R,
    ) -> Result<R, SelectedEtfDecodeFailure> {
        self.module
            .with_utf8(|module| self.function.with_utf8(|function| read(module, function)))?
    }
}

impl ReadCursor {
    pub(super) fn read_export_fields<'a>(
        &mut self,
        bytes: &'a [u8],
    ) -> Result<WireExportFields<WireAtomName<'a>>, SelectedEtfDecodeFailure> {
        let tag = self.read_u8(bytes)?;
        let module = self.read_atom_name_for_tag(bytes, tag)?;
        let tag = self.read_u8(bytes)?;
        let function = self.read_atom_name_for_tag(bytes, tag)?;
        let arity = self.read_integer_i64(bytes)?;
        if !(0..=(1_i64 << 59) - 1).contains(&arity) {
            return Err(malformed(erly_etf::DecodeError::InvalidExportArity));
        }
        // dec_term validates a signed Small, then the export stub uses its
        // unsigned-int key. Preserve that cast independently of packed arity.
        Ok(WireExportFields {
            module,
            function,
            arity: arity as u32,
        })
    }
}
