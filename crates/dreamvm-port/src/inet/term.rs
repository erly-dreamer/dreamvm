//! The terms the inet driver sends, built into detached message slabs.
//!
//! OTP's driver describes each message as an `ErlDrvTermData` spec; this is the
//! same idea as a small tree that [`send`] lays out as a `ProcessSlab`.

use std::sync::Arc;

use dreamvm_core_actor::kernel::{DetachedTerm, PidSlotDirectory, ProcessSlab, SignalEnvelope};
use dreamvm_core_heap::origin_alloc::{OriginAlloc, Processes};
use dreamvm_core_heap::region::{alloc_tracked_bin_box, pack_bytes_le_into_proc_vec};
use dreamvm_core_word::{
    AtomTable, HeaderSubtag, HeaderWord, RawWord, SPACE_DETACHED, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

/// Heap binaries up to this size are copied into the message; larger ones are shared.
const HEAP_BIN_LIMIT: usize = 64;

/// A message term.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Term {
    /// An atom by table index.
    Atom(u32),
    /// A small integer.
    Int(i64),
    /// An immediate word such as a port or a local pid.
    Word(RawWord),
    /// A binary.
    Bin(Vec<u8>),
    /// A list of byte integers ending in `tail` (`[]` for a proper string).
    Bytes(Vec<u8>, Box<Term>),
    /// A tuple.
    Tuple(Vec<Term>),
    /// A list of `items` ending in `tail` (`[]` for a proper list).
    List(Vec<Term>, Box<Term>),
    /// A local reference by its three wire ids.
    Ref([u32; 3]),
    /// `[]`.
    Nil,
}

impl Term {
    /// A byte string as a proper list.
    pub(crate) fn string(bytes: &[u8]) -> Self {
        Self::Bytes(bytes.to_vec(), Box::new(Self::Nil))
    }
}

type Words = Vec<RawWord, OriginAlloc<Processes>>;

struct Slab {
    words: Words,
    bins: dreamvm_core_actor::kernel::ProcBinVec,
}

impl Slab {
    fn build(&mut self, term: &Term) -> RawWord {
        match term {
            Term::Atom(id) => RawWord::atom(*id),
            Term::Int(n) => RawWord::small(*n),
            Term::Word(w) => *w,
            Term::Nil => RawWord::NIL,
            Term::Bin(bytes) => {
                let idx = self.words.len();
                if bytes.len() <= HEAP_BIN_LIMIT {
                    self.words.push(RawWord::heap_bin_header(bytes.len()));
                    pack_bytes_le_into_proc_vec(&mut self.words, bytes);
                } else {
                    let bin_id = self.bins.len() as u64;
                    self.bins.push(Arc::new(alloc_tracked_bin_box(bytes)));
                    self.words.push(RawWord::refc_bin_header(bytes.len()));
                    self.words.push(RawWord(bin_id));
                }
                RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
            }
            Term::Bytes(bytes, tail) => {
                let mut list = self.build(tail);
                for &b in bytes.iter().rev() {
                    list = self.cons(RawWord::small(i64::from(b)), list);
                }
                list
            }
            Term::List(items, tail) => {
                let elems: Vec<RawWord> = items.iter().map(|t| self.build(t)).collect();
                let tail = self.build(tail);
                elems
                    .into_iter()
                    .rev()
                    .fold(tail, |tail, head| self.cons(head, tail))
            }
            Term::Tuple(items) => {
                let elems: Vec<RawWord> = items.iter().map(|t| self.build(t)).collect();
                let idx = self.words.len();
                self.words.push(RawWord::tuple_header(elems.len()));
                self.words.extend(elems);
                RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
            }
            // A local reference: `id2` in the header, `id1` and `id0` in the body.
            Term::Ref([id0, id1, id2]) => {
                let idx = self.words.len();
                self.words.push(RawWord(
                    HeaderWord::new(HeaderSubtag::LocalRef, 0, u64::from(*id2)).0,
                ));
                self.words
                    .push(RawWord((u64::from(*id1) << 32) | u64::from(*id0)));
                RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
            }
        }
    }

    fn cons(&mut self, head: RawWord, tail: RawWord) -> RawWord {
        let idx = self.words.len();
        self.words.push(head);
        self.words.push(tail);
        RawWord::direct(TAG_CONS, SPACE_DETACHED, idx)
    }
}

/// Lays `term` out as a detached message payload.
pub(crate) fn detach(term: &Term) -> DetachedTerm {
    let mut slab = Slab {
        words: Vec::with_capacity_in(16, OriginAlloc::new()),
        bins: Vec::new_in(OriginAlloc::new()),
    };
    let root = slab.build(term);
    if slab.words.is_empty() {
        return DetachedTerm::immediate(root);
    }
    DetachedTerm::Slab(ProcessSlab {
        words: slab.words,
        shared_bins: slab.bins,
        custody: dreamvm_core_actor::kernel::SlabCustody::default(),
        root,
    })
}

/// Sends `term` to `to` as a message from `port`. Returns whether it was enqueued.
pub(crate) fn send(dir: &PidSlotDirectory, to: RawWord, port: RawWord, term: &Term) -> bool {
    dir.send_signal(
        to,
        SignalEnvelope::Message {
            from: port,
            payload: detach(term),
        },
    )
}

/// Decodes a caller tag: the external term `prim_inet` frames each send with and
/// the driver splices into its `inet_reply` (`ERL_DRV_EXT2TERM`). Bytes after the
/// term are ignored. `local_node` is this node's name; the driver host does not
/// know its creation, so a pid or reference naming this node is taken as local
/// whatever its creation.
///
/// `None` (no reply) for bytes that are not an external term, and for terms the
/// driver cannot rebuild here: floats, bignums, maps, funs, bit strings, ports,
/// remote pids and references, and nesting deeper than [`MAX_TAG_DEPTH`].
pub(crate) fn decode_tag(ext: &[u8], atoms: &AtomTable, local_node: u32) -> Option<Term> {
    let mut rest = ext.strip_prefix(&[ext::VERSION])?;
    // `term_to_binary(T, [local])`: a node hash, then `[]` for this node's name.
    let local = rest.first() == Some(&ext::LOCAL);
    if local {
        rest = rest.get(5..)?;
    }
    TagReader {
        rest,
        atoms,
        local_node,
        local,
        depth: 0,
    }
    .term()
}

/// How deeply a caller tag may nest.
const MAX_TAG_DEPTH: usize = 256;

/// External term format tags (`external.h`).
mod ext {
    pub(super) const VERSION: u8 = 131;
    pub(super) const LOCAL: u8 = 121;
    pub(super) const NEW_PID: u8 = 88;
    pub(super) const NEWER_REFERENCE: u8 = 90;
    pub(super) const SMALL_INTEGER: u8 = 97;
    pub(super) const INTEGER: u8 = 98;
    pub(super) const ATOM: u8 = 100;
    pub(super) const SMALL_TUPLE: u8 = 104;
    pub(super) const LARGE_TUPLE: u8 = 105;
    pub(super) const NIL: u8 = 106;
    pub(super) const STRING: u8 = 107;
    pub(super) const LIST: u8 = 108;
    pub(super) const BINARY: u8 = 109;
    pub(super) const SMALL_BIG: u8 = 110;
    pub(super) const SMALL_ATOM: u8 = 115;
    pub(super) const ATOM_UTF8: u8 = 118;
    pub(super) const SMALL_ATOM_UTF8: u8 = 119;
}

struct TagReader<'a> {
    rest: &'a [u8],
    atoms: &'a AtomTable,
    local_node: u32,
    local: bool,
    depth: usize,
}

impl<'a> TagReader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.rest.split_at_checked(n)?;
        self.rest = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<usize> {
        self.take(2)
            .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn len32(&mut self) -> Option<usize> {
        self.u32().and_then(|n| usize::try_from(n).ok())
    }

    fn term(&mut self) -> Option<Term> {
        self.depth += 1;
        if self.depth > MAX_TAG_DEPTH {
            return None;
        }
        let term = match self.u8()? {
            ext::SMALL_INTEGER => Term::Int(i64::from(self.u8()?)),
            ext::INTEGER => Term::Int(i64::from(self.u32()? as i32)),
            ext::SMALL_BIG => {
                let n = usize::from(self.u8()?);
                let negative = self.u8()? != 0;
                let digits = self.take(n)?;
                if n > 8 {
                    return None;
                }
                let magnitude = digits
                    .iter()
                    .rev()
                    .fold(0u64, |acc, &d| (acc << 8) | u64::from(d));
                let value = i64::try_from(magnitude).ok()?;
                let value = if negative { -value } else { value };
                RawWord::try_from_i64(value)?;
                Term::Int(value)
            }
            tag @ (ext::ATOM | ext::SMALL_ATOM | ext::ATOM_UTF8 | ext::SMALL_ATOM_UTF8) => {
                Term::Atom(self.atom(tag)?)
            }
            ext::SMALL_TUPLE => {
                let n = usize::from(self.u8()?);
                Term::Tuple(self.terms(n)?)
            }
            ext::LARGE_TUPLE => {
                let n = self.len32()?;
                Term::Tuple(self.terms(n)?)
            }
            ext::NIL => Term::Nil,
            ext::STRING => {
                let n = self.u16()?;
                Term::string(self.take(n)?)
            }
            ext::LIST => {
                let n = self.len32()?;
                let items = self.terms(n)?;
                Term::List(items, Box::new(self.term()?))
            }
            ext::BINARY => {
                let n = self.len32()?;
                Term::Bin(self.take(n)?.to_vec())
            }
            ext::NEW_PID => {
                self.local_node()?;
                let id = self.u32()?;
                let serial = self.u32()?;
                self.creation()?;
                // This node's pids carry no bits above the serial's 24.
                if serial >> 24 != 0 {
                    return None;
                }
                let generation = (serial & 0x3FFF) as u16;
                let sched_home = ((serial >> 14) & 0x3FF) as u16;
                Term::Word(RawWord::local_pid(sched_home, generation, id))
            }
            ext::NEWER_REFERENCE => {
                let n = self.u16()?;
                self.local_node()?;
                self.creation()?;
                if n != 3 {
                    return None;
                }
                Term::Ref([self.u32()?, self.u32()?, self.u32()?])
            }
            _ => return None,
        };
        self.depth -= 1;
        Some(term)
    }

    fn terms(&mut self, n: usize) -> Option<Vec<Term>> {
        // Every element takes at least one byte.
        if n > self.rest.len() {
            return None;
        }
        (0..n).map(|_| self.term()).collect()
    }

    fn atom(&mut self, tag: u8) -> Option<u32> {
        let n = match tag {
            ext::SMALL_ATOM | ext::SMALL_ATOM_UTF8 => usize::from(self.u8()?),
            _ => self.u16()?,
        };
        let raw = self.take(n)?;
        let name: String = if matches!(tag, ext::ATOM | ext::SMALL_ATOM) {
            raw.iter().copied().map(char::from).collect()
        } else {
            std::str::from_utf8(raw).ok()?.to_owned()
        };
        if name.chars().count() > 255 {
            return None;
        }
        self.atoms.try_intern(&name).ok()
    }

    /// The node of a pid or reference, which must be this one.
    fn local_node(&mut self) -> Option<()> {
        if self.local && self.rest.first() == Some(&ext::NIL) {
            self.rest = &self.rest[1..];
            return Some(());
        }
        let tag = self.u8()?;
        if !matches!(
            tag,
            ext::ATOM | ext::SMALL_ATOM | ext::ATOM_UTF8 | ext::SMALL_ATOM_UTF8
        ) {
            return None;
        }
        (self.atom(tag)? == self.local_node).then_some(())
    }

    fn creation(&mut self) -> Option<u32> {
        self.u32()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(ext: &[u8]) -> (Option<Term>, AtomTable) {
        let atoms = AtomTable::with_bootstrap();
        let node = atoms.intern("nonode@nohost");
        (decode_tag(ext, &atoms, node), atoms)
    }

    #[test]
    fn reads_local_and_named_references() {
        // `term_to_binary(make_ref(), [local])`.
        let local = [
            131, 121, 41, 169, 182, 108, 90, 0, 3, 106, 0, 0, 0, 0, 0, 0, 48, 125, 0, 0, 0, 1, 0,
            0, 0, 2,
        ];
        assert_eq!(decode(&local).0, Some(Term::Ref([0x307d, 1, 2])));
        let mut named = vec![131, 90, 0, 3, 119, 13];
        named.extend_from_slice(b"nonode@nohost");
        named.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(decode(&named).0, Some(Term::Ref([7, 0, 0])));
        let remote = [
            131, 90, 0, 3, 119, 1, b'a', 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(decode(&remote).0, None);
    }

    #[test]
    fn reads_a_tuple_with_a_local_pid_and_ignores_trailing_bytes() {
        // `term_to_binary({udp_tag, self(), [1, 2]})` from `<0.81.0>`, plus one byte.
        let mut ext = vec![131, 104, 3, 119, 7];
        ext.extend_from_slice(b"udp_tag");
        ext.extend_from_slice(&[88, 119, 13]);
        ext.extend_from_slice(b"nonode@nohost");
        ext.extend_from_slice(&[0, 0, 0, 81, 0, 0, 0, 0, 0, 0, 0, 0, 107, 0, 2, 1, 2, 255]);
        let (term, atoms) = decode(&ext);
        let Some(Term::Tuple(items)) = term else {
            panic!("not a tuple: {term:?}");
        };
        assert_eq!(items[0], Term::Atom(atoms.intern("udp_tag")));
        assert_eq!(items[1], Term::Word(RawWord::local_pid(0, 0, 81)));
        assert_eq!(items[2], Term::string(&[1, 2]));
    }

    #[test]
    fn reads_integers_binaries_and_improper_lists() {
        assert_eq!(
            decode(&[131, 98, 255, 255, 255, 254]).0,
            Some(Term::Int(-2))
        );
        // `1 bsl 40` and `-(1 bsl 40)`.
        assert_eq!(
            decode(&[131, 110, 6, 0, 0, 0, 0, 0, 0, 1]).0,
            Some(Term::Int(1 << 40))
        );
        assert_eq!(
            decode(&[131, 110, 6, 1, 0, 0, 0, 0, 0, 1]).0,
            Some(Term::Int(-(1 << 40)))
        );
        assert_eq!(
            decode(&[131, 109, 0, 0, 0, 2, 7, 8]).0,
            Some(Term::Bin(vec![7, 8]))
        );
        // `[1 | 2]`.
        assert_eq!(
            decode(&[131, 108, 0, 0, 0, 1, 97, 1, 97, 2]).0,
            Some(Term::List(vec![Term::Int(1)], Box::new(Term::Int(2))))
        );
    }

    #[test]
    fn refuses_what_it_cannot_rebuild() {
        assert_eq!(decode(&[]).0, None);
        assert_eq!(decode(&[131, 255]).0, None);
        // A float, a 9-byte bignum and an empty map.
        assert_eq!(decode(&[131, 70, 63, 240, 0, 0, 0, 0, 0, 0]).0, None);
        assert_eq!(decode(&[131, 110, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]).0, None);
        assert_eq!(decode(&[131, 116, 0, 0, 0, 0]).0, None);
        // A truncated tuple, and nesting past the depth bound.
        assert_eq!(decode(&[131, 104, 2, 97, 1]).0, None);
        let mut deep = vec![131];
        deep.extend(std::iter::repeat_n([104, 1], MAX_TAG_DEPTH + 1).flatten());
        deep.push(106);
        assert_eq!(decode(&deep).0, None);
    }
}
