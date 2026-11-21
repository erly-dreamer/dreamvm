//! The terms the inet driver sends, built into detached message slabs.
//!
//! OTP's driver describes each message as an `ErlDrvTermData` spec; this is the
//! same idea as a small tree that [`send`] lays out as a `ProcessSlab`.

use std::sync::Arc;

use dreamvm_core_actor::kernel::{DetachedTerm, PidSlotDirectory, ProcessSlab, SignalEnvelope};
use dreamvm_core_heap::origin_alloc::{OriginAlloc, Processes};
use dreamvm_core_heap::region::{alloc_tracked_bin_box, pack_bytes_le_into_proc_vec};
use dreamvm_core_word::{
    HeaderSubtag, HeaderWord, RawWord, SPACE_DETACHED, TAG_BOXED, TAG_CONS, TAG_TUPLE,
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
    /// A proper list.
    List(Vec<Term>),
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
            Term::List(items) => {
                let elems: Vec<RawWord> = items.iter().map(|t| self.build(t)).collect();
                elems
                    .into_iter()
                    .rev()
                    .fold(RawWord::NIL, |tail, head| self.cons(head, tail))
            }
            Term::Tuple(items) => {
                let elems: Vec<RawWord> = items.iter().map(|t| self.build(t)).collect();
                let idx = self.words.len();
                self.words.push(RawWord::tuple_header(elems.len()));
                self.words.extend(elems);
                RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
            }
            // `prim_inet` tags its sends with `make_ref()`, an ordinary local
            // reference: `id2` in the header, `id1` and `id0` in the body.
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
        cold_refs: dreamvm_core_actor::kernel::ColdCarriers::default(),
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

/// Reads the reference `term_to_binary(Ref, [local])` encoded, as `prim_inet` prefixes
/// every send. OTP's driver splices those bytes back into its reply
/// (`ERL_DRV_EXT2TERM`); the reference is always one this node created, so its three
/// ids identify it.
pub(crate) fn local_ref_from_ext(ext: &[u8]) -> Option<[u32; 3]> {
    const VERSION: u8 = 131;
    const LOCAL_EXT: u8 = 121;
    const NEWER_REFERENCE_EXT: u8 = 90;
    const NIL_EXT: u8 = 106;
    const SMALL_ATOM_UTF8_EXT: u8 = 119;
    const ATOM_UTF8_EXT: u8 = 118;

    let mut rest = ext.strip_prefix(&[VERSION])?;
    if let Some(after) = rest.strip_prefix(&[LOCAL_EXT]) {
        rest = after.get(4..)?;
    }
    let rest = rest.strip_prefix(&[NEWER_REFERENCE_EXT])?;
    let (len, rest) = rest.split_first_chunk::<2>()?;
    if u16::from_be_bytes(*len) != 3 {
        return None;
    }
    let rest = match rest.split_first()? {
        (&NIL_EXT, rest) => rest,
        (&SMALL_ATOM_UTF8_EXT, rest) => rest.get(1 + usize::from(*rest.first()?)..)?,
        (&ATOM_UTF8_EXT, rest) => {
            let (n, rest) = rest.split_first_chunk::<2>()?;
            rest.get(usize::from(u16::from_be_bytes(*n))..)?
        }
        _ => return None,
    };
    let ids = rest.get(4..16)?;
    let id = |i: usize| u32::from_be_bytes([ids[i], ids[i + 1], ids[i + 2], ids[i + 3]]);
    Some([id(0), id(4), id(8)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_local_and_named_reference_ext() {
        let local = [
            131, 121, 41, 169, 182, 108, 90, 0, 3, 106, 0, 0, 0, 0, 0, 0, 48, 125, 0, 0, 0, 1, 0,
            0, 0, 2,
        ];
        assert_eq!(local_ref_from_ext(&local), Some([0x307d, 1, 2]));
        let named = [
            131, 90, 0, 3, 119, 1, b'a', 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(local_ref_from_ext(&named), Some([7, 0, 0]));
        assert_eq!(local_ref_from_ext(&[131, 97, 1]), None);
    }
}
