//! The terms the inet driver sends, built into detached message slabs.
//!
//! OTP's driver describes each message as an `ErlDrvTermData` spec; this is the
//! same idea as a small tree that [`detach`] lays out as a `ProcessSlab`. A caller
//! tag is the one part that arrives as an external term (`ERL_DRV_EXT2TERM`):
//! [`detach_with_tag`] decodes it first and lays the rest of the reply after it.

use std::sync::Arc;

use dreamvm_core_actor::kernel::{DetachedTerm, ProcBinVec, ProcessSlab, SlabCustody};
use dreamvm_core_code::CodeServer;
use dreamvm_core_heap::etf_wire::{DetachedEtfSlab, EtfContext};
use dreamvm_core_heap::origin_alloc::{OriginAlloc, Processes};
use dreamvm_core_heap::region::{BinBacking, alloc_tracked_bin_box, pack_bytes_le_into_proc_vec};
use dreamvm_core_word::{
    AtomTable, RawWord, SMALL_MAX, SPACE_DETACHED, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm_etf::core_wire::{
    CoreBinaryToTermOpts, binary_to_term_to_detached_with_opts, local_hash_seed,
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
    /// An unsigned integer of any size.
    Uint(u64),
    /// A word already laid out: an immediate such as a port or a local pid, or
    /// the decoded caller tag [`detach_with_tag`] passes in.
    Word(RawWord),
    /// A binary.
    Bin(Vec<u8>),
    /// A list of byte integers ending in `tail` (`[]` for a proper string).
    Bytes(Vec<u8>, Box<Term>),
    /// A tuple.
    Tuple(Vec<Term>),
    /// A list of `items` ending in `tail` (`[]` for a proper list).
    List(Vec<Term>, Box<Term>),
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
    bins: ProcBinVec,
    custody: SlabCustody,
}

impl Slab {
    fn new() -> Self {
        Self {
            words: Vec::with_capacity_in(16, OriginAlloc::new()),
            bins: Vec::new_in(OriginAlloc::new()),
            custody: SlabCustody::default(),
        }
    }

    /// A slab that starts with a decoded term, whose words keep their offsets and
    /// whose binaries keep their numbers.
    fn after(decoded: DetachedEtfSlab) -> Self {
        let mut bins: ProcBinVec =
            Vec::with_capacity_in(decoded.bins.slots.len(), OriginAlloc::new());
        bins.extend(
            decoded
                .bins
                .slots
                .into_iter()
                .map(|slot| match slot.backing {
                    Some(BinBacking::Shared(bin)) => bin,
                    Some(BinBacking::Writable(bytes)) => Arc::new(alloc_tracked_bin_box(&bytes)),
                    // A decode frees no binary, but an empty slot keeps the numbering.
                    None => Arc::new(alloc_tracked_bin_box(&[])),
                }),
        );
        Self {
            words: decoded.words,
            bins,
            custody: decoded.cold_refs.into_iter().collect(),
        }
    }

    /// Lays `term` out and ends the slab as a message payload.
    fn finish(mut self, term: &Term) -> DetachedTerm {
        let root = self.build(term);
        if self.words.is_empty() {
            return DetachedTerm::immediate(root);
        }
        DetachedTerm::Slab(ProcessSlab {
            words: self.words,
            shared_bins: self.bins,
            custody: self.custody,
            root,
        })
    }

    fn build(&mut self, term: &Term) -> RawWord {
        match term {
            Term::Atom(id) => RawWord::atom(*id),
            Term::Int(n) => RawWord::small(*n),
            Term::Uint(n) => match i64::try_from(*n) {
                Ok(n) if n <= SMALL_MAX => RawWord::small(n),
                _ => {
                    let idx = self.words.len();
                    self.words.push(RawWord::big_int_header(false, 1));
                    self.words.push(RawWord(*n));
                    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
                }
            },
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
    Slab::new().finish(term)
}

/// Lays out the message `reply` builds around a caller tag: `ext` is the external
/// term `prim_inet` framed the command with, decoded against `code`'s tables as
/// `binary_to_term/1` decodes, and `reply` receives it as a [`Term::Word`]. Bytes
/// after the term are ignored.
///
/// `None` (no reply) when `ext` is not an external term, as `erl_drv_send_term`
/// sends nothing for a term it cannot decode.
pub(crate) fn detach_with_tag(
    ext: &[u8],
    atoms: &AtomTable,
    code: &CodeServer,
    reply: impl FnOnce(Term) -> Term,
) -> Option<DetachedTerm> {
    let mut local_id = code.local_vm_identity();
    if local_id.node_atom_id == 0 {
        local_id.node_atom_id = atoms.intern(&local_id.node_name);
    }
    let ctx = EtfContext {
        atoms,
        nodes: &code.nodes,
        local_id: &local_id,
        cold_table: Some(&code.resources),
    };
    let opts = CoreBinaryToTermOpts {
        local_hash_seed: Some(local_hash_seed(local_id.creation)),
        ..CoreBinaryToTermOpts::default()
    };
    let (decoded, _) = binary_to_term_to_detached_with_opts(ext, ctx, opts).ok()?;
    let tag = Term::Word(decoded.root);
    Some(Slab::after(decoded).finish(&reply(tag)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(ext: &[u8]) -> Option<DetachedTerm> {
        let atoms = AtomTable::with_bootstrap();
        let code = CodeServer::new();
        detach_with_tag(ext, &atoms, &code, |tag| {
            Term::Tuple(vec![Term::Atom(atoms.intern("inet_reply")), tag])
        })
    }

    #[test]
    fn a_tag_that_is_not_an_external_term_gets_no_reply() {
        assert!(reply(&[]).is_none());
        assert!(reply(&[131]).is_none());
        assert!(reply(&[131, 255]).is_none());
        // A tuple cut short.
        assert!(reply(&[131, 104, 2, 97, 1]).is_none());
    }

    #[test]
    fn a_tag_is_laid_out_after_its_decoded_words_and_trailing_bytes_are_ignored() {
        // `term_to_binary(#{1.5 => [1 bsl 70]})`, then one byte more.
        let ext = [
            131, 116, 0, 0, 0, 1, 70, 63, 248, 0, 0, 0, 0, 0, 0, 108, 0, 0, 0, 1, 110, 9, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 64, 106, 7,
        ];
        let Some(DetachedTerm::Slab(slab)) = reply(&ext) else {
            panic!("the reply is not a slab");
        };
        let tuple = slab.root.ptr_index();
        assert_eq!(slab.words[tuple], RawWord::tuple_header(2));
        let tag = slab.words[tuple + 2];
        assert!(tag.tag() == TAG_BOXED && tag.ptr_index() < tuple);
    }
}
