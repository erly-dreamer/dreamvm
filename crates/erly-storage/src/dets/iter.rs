//! Object iterator: walks the slot table, decodes each active
//! collection, and yields decoded `(key, object)` pairs.
//!
//! Layout reference: `dets_v9.erl::slot_position` at line 2439
//! and the per-type body parsers `bin2objs` / `bin2objs2` at
//! lines 2716-2732.

use crate::dets::error::DetsError;
use crate::dets::file::{DetsFile, DetsObject};
use crate::dets::header::{HEADEND, TableType};
use erly_etf::Term;
use std::collections::VecDeque;

/// `?ACTIVE = 0x12345678` from `dets.hrl:36`.
const ACTIVE: u32 = 0x1234_5678;

/// `?FREE = 16#3abcdef` from `dets.hrl:35`.
const FREE: u32 = 0x03ab_cdef;

/// Slots per segment (`?SEGSZP`).
const SLOTS_PER_SEGMENT: u32 = 256;
/// Pointers per segment-array part (`?SEGPARTSZ`).
const SEGS_PER_PART: u32 = 512;

/// Eight bytes per slot (`?SEGOBJSZ = 4 * ?SZOBJP = 8`).
const SLOT_SIZE: u32 = 8;
/// Four bytes per part-pointer in a segment-array part.
const PART_PTR_SIZE: u32 = 4;

pub(crate) struct ObjectIter<'a> {
    bytes: &'a [u8],
    table_type: TableType,
    keypos: u32,
    slot_count: u32,
    next_slot: u32,
    /// Pending objects from the last decoded collection. Capacity
    /// is retained as collections are drained so a table scan does
    /// not allocate a fresh queue for every active slot.
    pending: VecDeque<Result<DetsObject, DetsError>>,
    /// Cached part-array address for the most recently visited
    /// `part_no`, to avoid re-reading the segment-array pointer
    /// for every consecutive slot in the same part.
    cached_part: Option<(u32, u32)>,
    /// Cached segment address for the most recently visited
    /// `seg_no`.
    cached_seg: Option<(u32, u32)>,
}

impl<'a> ObjectIter<'a> {
    pub(crate) fn new(file: &DetsFile<'a>) -> Self {
        Self {
            bytes: file.bytes,
            table_type: file.header.table_type,
            keypos: file.header.keypos,
            slot_count: file.header.next,
            next_slot: 0,
            pending: VecDeque::new(),
            cached_part: None,
            cached_seg: None,
        }
    }

    /// Build an iterator bounded to one hash slot.
    ///
    /// A slot beyond the allocated range is represented as an empty
    /// iterator. Valid DETS hash state should never select one, but keeping
    /// this constructor total preserves the iterator's malformed-input
    /// posture.
    pub(crate) fn for_slot(file: &DetsFile<'a>, slot: u32) -> Self {
        let (next_slot, slot_count) = if slot < file.header.next {
            (slot, slot + 1)
        } else {
            (file.header.next, file.header.next)
        };
        Self {
            bytes: file.bytes,
            table_type: file.header.table_type,
            keypos: file.header.keypos,
            slot_count,
            next_slot,
            pending: VecDeque::new(),
            cached_part: None,
            cached_seg: None,
        }
    }

    fn slot_offset(&mut self, slot: u32) -> Result<u32, DetsError> {
        let seg_no = slot / SLOTS_PER_SEGMENT;
        let part_no = seg_no / SEGS_PER_PART;

        let part_base = match self.cached_part {
            Some((cached_no, addr)) if cached_no == part_no => addr,
            _ => {
                // HEADEND + PART_PTR_SIZE * part_no fits in u32 by
                // construction: part_no <= MAXSLOTS / (SEGSZP *
                // SEGPARTSZ) = 256, so the offset stays under 2 KiB.
                let off = HEADEND as u32 + PART_PTR_SIZE * part_no;
                let addr = read_u32_at(self.bytes, off)?;
                self.cached_part = Some((part_no, addr));
                self.cached_seg = None;
                addr
            }
        };

        let seg_addr = match self.cached_seg {
            Some((cached_no, addr)) if cached_no == seg_no => addr,
            _ => {
                // part_base is read from on-disk bytes and may sit
                // anywhere in u32 range; checked_add guards against
                // overflow when the file is corrupt or maliciously
                // crafted.
                let off = part_base
                    .checked_add(PART_PTR_SIZE * (seg_no % SEGS_PER_PART))
                    .ok_or(DetsError::PointerOutOfRange {
                        offset: part_base,
                        len: self.bytes.len(),
                    })?;
                let addr = read_u32_at(self.bytes, off)?;
                self.cached_seg = Some((seg_no, addr));
                addr
            }
        };

        seg_addr
            .checked_add(SLOT_SIZE * (slot % SLOTS_PER_SEGMENT))
            .ok_or(DetsError::PointerOutOfRange {
                offset: seg_addr,
                len: self.bytes.len(),
            })
    }

    /// Decode the collection at `ptr`, populating `pending` with
    /// the resulting objects (or error markers). `slot_size` is the size the
    /// owning slot records for the collection. Returns `Ok(())`
    /// even on object-level errors; decode failures surface as
    /// `Err` items in `pending`.
    fn decode_collection(&mut self, slot_size: u32, ptr: u32) -> Result<(), DetsError> {
        let total_size = read_u32_at(self.bytes, ptr)?;
        let status_off = ptr.checked_add(4).ok_or(DetsError::PointerOutOfRange {
            offset: ptr,
            len: self.bytes.len(),
        })?;
        let status = read_u32_at(self.bytes, status_off)?;
        if status == FREE {
            // A FREE collection is skipped without validating its declared
            // size: the buddy allocator may legitimately mark a deallocated
            // region with a stale size, and traversal does not depend on
            // those bytes being well-formed.
            return Ok(());
        }
        if status != ACTIVE {
            return Err(DetsError::CollectionStatus {
                status,
                offset: ptr,
            });
        }
        if total_size != slot_size {
            return Err(DetsError::CollectionSizeMismatch {
                slot_size,
                declared: total_size,
                offset: ptr,
            });
        }
        if total_size < 8 {
            return Err(DetsError::CollectionOverflow {
                declared: total_size,
                offset: ptr,
            });
        }
        let body_len = total_size - 8;
        let body_start = ptr.checked_add(8).ok_or(DetsError::PointerOutOfRange {
            offset: ptr,
            len: self.bytes.len(),
        })?;
        let body_end = body_start
            .checked_add(body_len)
            .ok_or(DetsError::CollectionOverflow {
                declared: total_size,
                offset: ptr,
            })?;
        if body_end as usize > self.bytes.len() {
            return Err(DetsError::CollectionOverflow {
                declared: total_size,
                offset: ptr,
            });
        }
        let body = &self.bytes[body_start as usize..body_end as usize];

        debug_assert!(self.pending.is_empty());
        match self.table_type {
            TableType::Set => {
                decode_set_body(body, body_start, self.keypos, &mut self.pending);
            }
            TableType::Bag | TableType::DuplicateBag => {
                decode_bag_body(body, body_start, self.keypos, &mut self.pending);
            }
        }
        Ok(())
    }
}

impl<'a> Iterator for ObjectIter<'a> {
    type Item = Result<DetsObject, DetsError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = self.pending.pop_front() {
                return Some(item);
            }
            if self.next_slot >= self.slot_count {
                return None;
            }
            let slot = self.next_slot;
            self.next_slot += 1;

            let slot_off = match self.slot_offset(slot) {
                Ok(o) => o,
                Err(e) => return Some(Err(e)),
            };
            // Slot bytes are `[BSize:32, Pointer:32]`. OTP's `slot_objects`
            // requires BSize to equal the size word of the collection at
            // Pointer. checked_add guards against u32 overflow when the
            // segment table itself points near u32::MAX.
            let ptr_off = match slot_off.checked_add(4) {
                Some(v) => v,
                None => {
                    return Some(Err(DetsError::PointerOutOfRange {
                        offset: slot_off,
                        len: self.bytes.len(),
                    }));
                }
            };
            let (slot_size, ptr) = match read_u32_at(self.bytes, slot_off)
                .and_then(|size| read_u32_at(self.bytes, ptr_off).map(|ptr| (size, ptr)))
            {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            // Only `(0, 0)` is an empty slot (OTP's `ipread` maps exactly
            // `{0, 0, eof}` to no bucket); a lone zero word is damage.
            match (slot_size, ptr) {
                (0, 0) => continue,
                (0, _) | (_, 0) => {
                    return Some(Err(DetsError::SlotHalfEmpty {
                        size: slot_size,
                        pointer: ptr,
                        offset: slot_off,
                    }));
                }
                _ => {}
            }
            if let Err(e) = self.decode_collection(slot_size, ptr) {
                return Some(Err(e));
            }
        }
    }
}

fn decode_set_body(
    mut body: &[u8],
    body_offset: u32,
    keypos: u32,
    out: &mut VecDeque<Result<DetsObject, DetsError>>,
) {
    let mut cursor: u32 = body_offset;
    while !body.is_empty() {
        let (obj_sz, rest) = match split_u32(body) {
            Some(v) => v,
            None => {
                out.push_back(Err(DetsError::ObjectOverflow {
                    declared: 0,
                    offset: cursor,
                }));
                return;
            }
        };
        if obj_sz < 4 {
            out.push_back(Err(DetsError::ObjectOverflow {
                declared: obj_sz,
                offset: cursor,
            }));
            return;
        }
        let payload_len = (obj_sz - 4) as usize;
        if rest.len() < payload_len {
            out.push_back(Err(DetsError::ObjectOverflow {
                declared: obj_sz,
                offset: cursor,
            }));
            return;
        }
        let (payload, tail) = rest.split_at(payload_len);
        out.push_back(decode_object(payload, cursor + 4, keypos));
        cursor += obj_sz;
        body = tail;
    }
}

fn decode_bag_body(
    mut body: &[u8],
    body_offset: u32,
    keypos: u32,
    out: &mut VecDeque<Result<DetsObject, DetsError>>,
) {
    let mut cursor: u32 = body_offset;
    while !body.is_empty() {
        let (group_size, after_group) = match split_u32(body) {
            Some(v) => v,
            None => {
                out.push_back(Err(DetsError::ObjectOverflow {
                    declared: 0,
                    offset: cursor,
                }));
                return;
            }
        };
        if group_size < 4 {
            out.push_back(Err(DetsError::ObjectOverflow {
                declared: group_size,
                offset: cursor,
            }));
            return;
        }
        // group_size includes the group_size word itself.
        let mut remaining = group_size - 4;
        let group_cursor_start = cursor;
        cursor += 4;
        body = after_group;
        while remaining > 0 {
            let (obj_sz, rest) = match split_u32(body) {
                Some(v) => v,
                None => {
                    out.push_back(Err(DetsError::ObjectOverflow {
                        declared: 0,
                        offset: cursor,
                    }));
                    return;
                }
            };
            if obj_sz < 4 || obj_sz > remaining {
                out.push_back(Err(DetsError::ObjectOverflow {
                    declared: obj_sz,
                    offset: cursor,
                }));
                return;
            }
            let payload_len = (obj_sz - 4) as usize;
            if rest.len() < payload_len {
                out.push_back(Err(DetsError::ObjectOverflow {
                    declared: obj_sz,
                    offset: cursor,
                }));
                return;
            }
            let (payload, tail) = rest.split_at(payload_len);
            out.push_back(decode_object(payload, cursor + 4, keypos));
            cursor += obj_sz;
            body = tail;
            remaining -= obj_sz;
        }
        // Sanity: cursor advanced by group_size from group start.
        debug_assert_eq!(cursor - group_cursor_start, group_size);
    }
}

fn decode_object(payload: &[u8], offset: u32, keypos: u32) -> Result<DetsObject, DetsError> {
    let term = erly_etf::decode_with_prefix(payload)
        .map_err(|source| DetsError::Etf { offset, source })?;
    let key_index = extract_key_index(&term, keypos, offset)?;
    Ok(DetsObject {
        key_index,
        object: term,
    })
}

fn extract_key_index(term: &Term, keypos: u32, offset: u32) -> Result<usize, DetsError> {
    let elems = match term {
        Term::Tuple(e) => e,
        other => {
            return Err(DetsError::ObjectNotTuple {
                offset,
                kind: term_kind(other),
            });
        }
    };
    if keypos == 0 || (keypos as usize) > elems.len() {
        return Err(DetsError::KeyposOutOfRange {
            keypos,
            arity: elems.len(),
            offset,
        });
    }
    Ok((keypos - 1) as usize)
}

fn term_kind(term: &Term) -> &'static str {
    match term {
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => "integer",
        Term::Float(_) => "float",
        Term::Atom(_) => "atom",
        Term::Tuple(_) => "tuple",
        Term::Nil | Term::List { .. } => "list",
        Term::Binary(_) => "binary",
        Term::BitBinary(_) => "bit-binary",
        Term::Map(_) => "map",
        Term::NativeRecord(_) => "native-record",
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "fun",
    }
}

fn split_u32(bytes: &[u8]) -> Option<(u32, &[u8])> {
    if bytes.len() < 4 {
        return None;
    }
    let v = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    Some((v, &bytes[4..]))
}

fn read_u32_at(bytes: &[u8], offset: u32) -> Result<u32, DetsError> {
    let off = offset as usize;
    if off.checked_add(4).is_none_or(|end| end > bytes.len()) {
        return Err(DetsError::PointerOutOfRange {
            offset,
            len: bytes.len(),
        });
    }
    Ok(u32::from_be_bytes([
        bytes[off],
        bytes[off + 1],
        bytes[off + 2],
        bytes[off + 3],
    ]))
}
