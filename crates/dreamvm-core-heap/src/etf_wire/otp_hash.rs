//! OTP's map hash (`erts_map_hash` = `erts_internal_hash`, `erl_term_hashing.c`), which
//! places every key of a large map (`HAMT`) and so fixes its iteration order.
//!
//! An immediate hashes as `ihash_mix64` of its raw OTP `Eterm`; anything else goes
//! through `make_internal_hash`'s streaming mix. An atom's `Eterm` carries its atom-table
//! index, which DREAM reproduces for the atoms OTP has at start-up (see `AtomTable`), so
//! maps keyed by those, by integers, or by compound terms built from them hash as on OTP.
//! Pids, ports, references and funs carry identities local to each VM; they hash
//! deterministically but not as on OTP, which promises nothing across VMs either.

use dreamvm_core_word::{
    EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_SUBTAG_MASK, NIL_RAW, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use super::{
    IntView, RawWordSource, active_limb_slice, as_int_view, is_cons_like, is_immediate_word,
    is_tuple_like, read_bitstring_data, read_float_word,
};

const C1: u64 = 0x87C3_7B91_1142_53D5;
const C2: u64 = 0x4CF5_AD43_2745_937F;

// `IHASH_TYPE_*`, in declaration order from 1.
const TYPE_IMMEDIATE: u64 = 1;
const TYPE_ARRAY_ELEMENT: u64 = 2;
const TYPE_CAR: u64 = 3;
const TYPE_CDR: u64 = 4;
const TYPE_STRING: u64 = 5;
const TYPE_TUPLE: u64 = 6;
const TYPE_FLATMAP: u64 = 8;
const TYPE_HASHMAP_HEAD_ARRAY: u64 = 9;
const TYPE_HASHMAP_HEAD_BITMAP: u64 = 10;
const TYPE_HASHMAP_NODE: u64 = 11;
const TYPE_BINARY: u64 = 12;
const TYPE_LOCAL_FUN: u64 = 13;
const TYPE_NEG_BIGNUM: u64 = 15;
const TYPE_POS_BIGNUM: u64 = 16;
const TYPE_LOCAL_REF: u64 = 17;
const TYPE_FLOAT: u64 = 21;

// OTP immediate tags (`erl_term.h`).
const OTP_TAG_SMALL: u64 = 0xF;
const OTP_TAG_ATOM: u64 = 0x0B;
const OTP_NIL: u64 = 0x3B;

/// `ihash_mix64`: the finaliser of MurmurHash3's 64-bit mix.
#[inline]
pub(crate) const fn ihash_mix64(input: u64) -> u64 {
    let mut hash = input;
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    hash ^= hash >> 33;
    hash
}

/// OTP's small-integer range (`MIN_SMALL..=MAX_SMALL`, 60 bits on a 64-bit word); DREAM's
/// smalls are one bit wider, and OTP stores the rest as one-digit bignums.
const OTP_MAX_SMALL: i64 = (1 << 59) - 1;
const OTP_MIN_SMALL: i64 = -(1 << 59);

/// Whether OTP stores `w` as an immediate. DREAM's empty tuple is immediate, OTP's boxed,
/// and so are integers outside OTP's small range.
#[inline]
fn is_otp_immediate(w: RawWord) -> bool {
    is_immediate_word(w)
        && w.0 != EMPTY_TUPLE_RAW
        && w.as_small()
            .is_none_or(|v| (OTP_MIN_SMALL..=OTP_MAX_SMALL).contains(&v))
}

/// The OTP `Eterm` of an immediate DREAM word.
#[inline]
fn otp_immediate(w: RawWord) -> u64 {
    if let Some(v) = w.as_small() {
        return ((v as u64) << 4) | OTP_TAG_SMALL;
    }
    if let Some(id) = w.as_atom() {
        // DREAM atom ids are OTP's atom-table indices plus one (id 0 is reserved).
        return (u64::from(id.wrapping_sub(1)) << 6) | OTP_TAG_ATOM;
    }
    if w.0 == NIL_RAW {
        return OTP_NIL;
    }
    // Pids and ports: VM-local identities, kept distinct and deterministic.
    w.0
}

/// [`otp_map_hash`] of a key OTP stores as an immediate.
pub(crate) fn otp_immediate_key_hash(key: RawWord) -> Option<u64> {
    is_otp_immediate(key).then(|| ihash_mix64(otp_immediate(key)))
}

/// Whether OTP stores `w` as an immediate, taking no heap words.
pub fn is_otp_immediate_term(w: RawWord) -> bool {
    is_otp_immediate(w)
}

/// The hash OTP's process dictionary places `key` by (`MAKE_HASH`,
/// erl_process_dict.c): a small integer's value bits, an atom's table index,
/// and `erts_internal_hash` of anything else.
pub fn otp_pdict_hash(src: &impl RawWordSource, key: RawWord) -> u64 {
    if is_otp_immediate(key) {
        if let Some(v) = key.as_small() {
            return (v as u64) & ((1 << 60) - 1);
        }
        if let Some(id) = key.as_atom() {
            return u64::from(id.wrapping_sub(1));
        }
    }
    otp_map_hash(src, key)
}

/// [`otp_map_hash`] of a byte-aligned binary key with these bytes.
pub(crate) fn otp_binary_key_hash(bytes: &[u8]) -> u64 {
    let mut hasher = InternalHash::default();
    hasher.hash_bitstring(bytes, bytes.len() * 8);
    hasher.finish()
}

/// `erts_map_hash(key)`: the 64-bit hash that places `key` in a large map.
pub(crate) fn otp_map_hash(src: &impl RawWordSource, key: RawWord) -> u64 {
    if is_otp_immediate(key) {
        return ihash_mix64(otp_immediate(key));
    }
    let mut hasher = InternalHash::default();
    hasher.run(src, key);
    hasher.finish()
}

#[derive(Default)]
struct InternalHash {
    alpha: u64,
    beta: u64,
    ticks: u64,
}

enum Pending {
    Term(RawWord),
    /// A `HAMT` node below the root: hashed as `HAMT_SUBTAG_NODE_BITMAP`.
    Node(RawWord),
    /// `IHASH_CDR_MARKER`: the tail of an improper list follows.
    Cdr,
}

impl InternalHash {
    #[inline]
    fn mix_alpha(&mut self, expr: u64) {
        let mut e = expr.wrapping_mul(C1);
        e = e.rotate_left(31);
        e = e.wrapping_mul(C2);
        self.alpha ^= e;
        self.alpha = self.alpha.rotate_left(27);
        self.alpha = self.alpha.wrapping_add(self.beta);
        self.alpha = self.alpha.wrapping_mul(5).wrapping_add(0x52DC_E729);
        self.ticks += 1;
    }

    #[inline]
    fn mix_beta(&mut self, expr: u64) {
        let mut e = expr.wrapping_mul(C2);
        e = e.rotate_left(33);
        e = e.wrapping_mul(C1);
        self.beta ^= e;
        self.beta = self.beta.rotate_left(31);
        self.beta = self.beta.wrapping_add(self.alpha);
        self.beta = self.beta.wrapping_mul(5).wrapping_add(0x3849_5AB5);
        self.ticks += 1;
    }

    #[inline]
    fn mix_alpha_2f32(&mut self, low: u64, high: u64) {
        self.mix_alpha(low | (high << 32));
    }

    #[inline]
    fn mix_immediate(&mut self, w: RawWord) {
        self.mix_alpha(TYPE_IMMEDIATE);
        self.mix_beta(otp_immediate(w));
    }

    /// `IHASH_PUSH_TERM`: immediates are mixed at once, anything else is deferred.
    #[inline]
    fn push_term(&mut self, stack: &mut Vec<Pending>, w: RawWord) {
        if is_otp_immediate(w) {
            self.mix_immediate(w);
        } else {
            self.mix_alpha(TYPE_ARRAY_ELEMENT);
            stack.push(Pending::Term(w));
        }
    }

    fn finish(self) -> u64 {
        let (mut a, mut b) = (self.alpha, self.beta);
        a ^= self.ticks;
        b ^= self.ticks;
        a = a.wrapping_add(b);
        b = b.wrapping_add(a);
        a = ihash_mix64(a);
        b = ihash_mix64(b);
        a = a.wrapping_add(b);
        b = b.wrapping_add(a);
        a ^ b
    }

    /// `make_internal_hash`'s main loop, iterative over an explicit stack.
    fn run(&mut self, src: &impl RawWordSource, root: RawWord) {
        let mut stack: Vec<Pending> = Vec::new();
        let mut next = Some(Pending::Term(root));
        while let Some(item) = next.take() {
            match item {
                Pending::Cdr => {
                    self.mix_beta(TYPE_CDR);
                }
                Pending::Node(node) => self.hash_hamt(src, &mut stack, node, false),
                Pending::Term(term) => {
                    if let Some(continue_with) = self.hash_term(src, &mut stack, term) {
                        next = Some(Pending::Term(continue_with));
                        continue;
                    }
                }
            }
            next = stack.pop();
        }
    }

    /// Hashes one term; returns the term OTP continues with directly (`continue`), or
    /// `None` to pop the stack (`goto pop_next`).
    fn hash_term(
        &mut self,
        src: &impl RawWordSource,
        stack: &mut Vec<Pending>,
        term: RawWord,
    ) -> Option<RawWord> {
        if is_otp_immediate(term) {
            self.mix_immediate(term);
            return None;
        }
        if term.0 == EMPTY_TUPLE_RAW {
            self.mix_alpha(TYPE_TUPLE);
            self.mix_beta(0);
            return None;
        }
        if let Some(v) = term.as_small() {
            // Outside OTP's small range: a one-digit bignum.
            let kind = if v < 0 {
                TYPE_NEG_BIGNUM
            } else {
                TYPE_POS_BIGNUM
            };
            self.mix_alpha_2f32(kind, 1);
            self.mix_beta(v.unsigned_abs());
            return None;
        }
        if is_cons_like(term) {
            return self.hash_list(src, stack, term);
        }
        if is_tuple_like(term) {
            let tail = src.read_tail(term, TAG_TUPLE)?;
            let arity = RawWord::header_payload(tail.first()?.0);
            self.mix_alpha(TYPE_TUPLE);
            self.mix_beta(arity as u64);
            let elems = tail.get(1..1 + arity)?;
            let (&last, rest) = elems.split_last()?;
            for &e in rest {
                self.push_term(stack, e);
            }
            return Some(last);
        }
        if let Some(f) = read_float_word(src, term) {
            self.mix_alpha(TYPE_FLOAT);
            self.mix_beta(f.to_bits());
            return None;
        }
        if let Some(IntView::Big(is_neg, limbs)) = as_int_view(src, term) {
            let digits = active_limb_slice(limbs);
            let kind = if is_neg {
                TYPE_NEG_BIGNUM
            } else {
                TYPE_POS_BIGNUM
            };
            self.mix_alpha_2f32(kind, digits.len() as u64);
            let (pairs, odd) = digits.as_chunks::<2>();
            for &[lo, hi] in pairs {
                self.mix_alpha(lo.0);
                self.mix_beta(hi.0);
            }
            if let Some(&last) = odd.first() {
                self.mix_beta(last.0);
            }
            return None;
        }
        if let Some(bits) = read_bitstring_data(src, term) {
            self.hash_bitstring(bits.bytes.as_slice(), bits.bit_len);
            return None;
        }
        let tail = src.read_tail(term, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_FLATMAP => {
                let size = RawWord::header_payload(hdr);
                self.mix_alpha(TYPE_FLATMAP);
                self.mix_beta(size as u64);
                if size == 0 {
                    return None;
                }
                let kt = *tail.get(1)?;
                let keys = src.read_tail(kt, TAG_TUPLE)?.get(1..1 + size)?;
                let vals = tail.get(2..2 + size)?;
                for i in 0..size - 1 {
                    self.push_term(stack, vals[i]);
                    self.push_term(stack, keys[i]);
                }
                self.push_term(stack, vals[size - 1]);
                Some(keys[size - 1])
            }
            HDR_HAMT_NODE => {
                self.hash_hamt(src, stack, term, true);
                None
            }
            _ => {
                // References, funs and other VM-local objects: their header and first
                // payload word identify them within this VM.
                // Chosen by header, not by pointer tag, so a term hashes the same in
                // overflow scratch and after a collection moves it.
                let kind = match hdr & HDR_SUBTAG_MASK {
                    HDR_BIG_INT => TYPE_POS_BIGNUM,
                    HDR_FLOAT => TYPE_FLOAT,
                    HDR_CLOSURE => TYPE_LOCAL_FUN,
                    _ => TYPE_LOCAL_REF,
                };
                self.mix_alpha_2f32(kind, hdr);
                self.mix_beta(tail.get(1).map_or(0, |w| w.0));
                None
            }
        }
    }

    /// The list arm, including OTP's packing of byte elements four at a time.
    fn hash_list(
        &mut self,
        src: &impl RawWordSource,
        stack: &mut Vec<Pending>,
        mut term: RawWord,
    ) -> Option<RawWord> {
        let mut value: u64 = 0;
        let mut bytes: u64 = 0;
        let mut cell = src.read_tail(term, TAG_CONS)?.get(..2)?;
        loop {
            let head = cell[0];
            let Some(byte) = head.as_small().filter(|b| (0..=255).contains(b)) else {
                break;
            };
            value = (value << 8) | byte as u64;
            bytes += 1;
            if bytes.is_multiple_of(4) {
                self.mix_alpha_2f32(TYPE_STRING | (bytes << 8), value);
                value = 0;
                bytes = 0;
            }
            term = cell[1];
            if !is_cons_like(term) {
                break;
            }
            cell = src.read_tail(term, TAG_CONS)?.get(..2)?;
        }
        if bytes > 0 {
            self.mix_alpha_2f32(TYPE_STRING | (bytes << 8), value);
        }
        if is_cons_like(term) {
            let cell = src.read_tail(term, TAG_CONS)?.get(..2)?;
            let (head, tail) = (cell[0], cell[1]);
            if is_otp_immediate(head) {
                self.mix_alpha_2f32(TYPE_IMMEDIATE, TYPE_CAR);
                self.mix_beta(otp_immediate(head));
                if !is_cons_like(tail) {
                    self.mix_alpha(TYPE_CDR);
                }
                return Some(tail);
            }
            stack.push(Pending::Term(tail));
            if !is_cons_like(tail) {
                stack.push(Pending::Cdr);
            }
            self.mix_alpha(TYPE_CAR);
            return Some(head);
        }
        Some(term)
    }

    /// A `HAMT` node: the root (`head`) carries the map size, inner nodes do not.
    fn hash_hamt(
        &mut self,
        src: &impl RawWordSource,
        stack: &mut Vec<Pending>,
        node: RawWord,
        head: bool,
    ) {
        let Some(tail) = src.read_tail(node, TAG_BOXED) else {
            return;
        };
        let Some(&hdr) = tail.first() else {
            return;
        };
        if RawWord::is_hamt_collision(hdr.0) {
            // OTP hashes a collision node as the tuple of `[K|V]` cells it is: every
            // element but the last pushed, then the last continued with directly.
            let len = RawWord::hamt_child_len(hdr.0);
            self.mix_alpha(TYPE_TUPLE);
            self.mix_beta(len as u64);
            if let Some((&last, rest)) = tail.get(1..1 + len).and_then(|l| l.split_last()) {
                for &leaf in rest {
                    self.push_term(stack, leaf);
                }
                stack.push(Pending::Term(last));
            }
            return;
        }
        let bitmap = RawWord::hamt_bitmap(hdr.0);
        if head {
            let size = tail.get(1).and_then(|w| w.as_small()).unwrap_or(0) as u64;
            let kind = if bitmap == 0xFFFF {
                TYPE_HASHMAP_HEAD_ARRAY
            } else {
                TYPE_HASHMAP_HEAD_BITMAP
            };
            self.mix_alpha(kind);
            self.mix_beta(size);
            if size == 0 {
                return;
            }
        } else {
            self.mix_alpha(TYPE_HASHMAP_NODE);
        }
        let children = RawWord::hamt_children_offset(hdr.0)..RawWord::hamt_node_words(hdr.0);
        for &slot in tail.get(children).unwrap_or(&[]) {
            if is_cons_like(slot) {
                let Some(cell) = src.read_tail(slot, TAG_CONS).and_then(|c| c.get(..2)) else {
                    continue;
                };
                self.push_term(stack, cell[1]);
                self.push_term(stack, cell[0]);
            } else {
                stack.push(Pending::Node(slot));
            }
        }
    }

    /// The bitstring arm: 16-byte blocks, then a tail folded the way OTP's switch does.
    fn hash_bitstring(&mut self, data: &[u8], bit_len: usize) {
        self.mix_alpha(TYPE_BINARY);
        self.mix_beta(bit_len as u64);
        if bit_len == 0 {
            return;
        }
        let byte_len = bit_len / 8;
        let full = data.get(..byte_len).unwrap_or(data);
        let (blocks, rest) = full.as_chunks::<16>();
        for block in blocks {
            let (lo, hi) = block.split_at(8);
            self.mix_alpha(u64::from_le_bytes(lo.try_into().unwrap_or([0; 8])));
            self.mix_beta(u64::from_le_bytes(hi.try_into().unwrap_or([0; 8])));
        }
        if rest.len() > 8 {
            let mut value = 0u64;
            for (i, &b) in rest[8..].iter().enumerate() {
                value ^= u64::from(b) << (8 * i);
            }
            value = value.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
            self.beta ^= value;
        }
        if !rest.is_empty() {
            let mut value = 0u64;
            for (i, &b) in rest.iter().take(8).enumerate() {
                value ^= u64::from(b) << (8 * i);
            }
            value = value.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
            self.alpha ^= value;
        }
        let tail_bits = bit_len % 8;
        if tail_bits != 0
            && let Some(&last) = data.get(byte_len)
        {
            self.mix_alpha(u64::from(last >> (8 - tail_bits)));
        }
    }
}
