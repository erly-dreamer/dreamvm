//! Ambient and armed causal provenance (`CausalToken`, `StateLineage`, and fast
//! depth-bounded structural state/message hashing) for `dreamvm-core-exec`.

#![forbid(unsafe_code)]

use dreamvm_core_actor::{
    Actor, CAUSAL_FLAG_CRASH_REPORT, CausalToken, ColdSuspendedState, DetachedTerm, ExecutionHome,
    MessageCausalToken, PidSlotDirectory, StateLineageRing, gate_bits,
};
use dreamvm_core_heap::binary::read_binary;
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_heap::{OffHeapBinTable, OriginAlloc, Processes, RegionOwner, TurnRead};
use dreamvm_core_word::{
    AtomTable, BrandWord, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_EXTERNAL_ID, HDR_FLATMAP,
    HDR_FLOAT, HDR_HAMT_NODE, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_SUBTAG_MASK, RawWord, TAG_BOXED,
    TAG_CONS, TAG_TUPLE,
};

#[inline]
pub fn fnv1a_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    h
}

#[inline]
pub fn fnv1a_u64(h: u64, word: u64) -> u64 {
    fnv1a_bytes(h, &word.to_le_bytes())
}

#[inline]
#[must_use]
pub fn digest_str_fnv1a(s: &str) -> u64 {
    fnv1a_bytes(0xCBF2_9CE4_8422_2325, s.as_bytes())
}

/// Computes a 64-bit structural digest over `root` inside `read`. The digest
/// visits up to 64 terms and `max_depth` levels. Map traversal collects entries
/// before the digest samples the first 16 pairs.
#[must_use]
pub fn digest_turn_read_bounded(read: &TurnRead<'_, '_>, root: RawWord, max_depth: usize) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    let mut stack: Vec<(RawWord, usize)> = Vec::with_capacity(16);
    stack.push((root, 0));
    let mut visited = 0usize;

    while let Some((w, depth)) = stack.pop() {
        visited += 1;
        if visited > 64 {
            h = fnv1a_u64(h, 0xDEAD_BEEF_CAFE_6464);
            break;
        }
        if !w.is_direct_ptr() {
            h = fnv1a_u64(h, w.0);
            continue;
        }
        if depth >= max_depth {
            h = fnv1a_u64(h, w.tag() | 0xFF00);
            continue;
        }
        let bw = BrandWord::from_raw_unchecked_brand(w);
        match w.tag() {
            TAG_CONS => {
                h = fnv1a_u64(h, 0xC045);
                if let Some((hd, tl)) = read.as_cons(bw) {
                    stack.push((tl.raw(), depth + 1));
                    stack.push((hd.raw(), depth + 1));
                }
            }
            TAG_TUPLE => {
                let arity = read.tuple_arity(bw).unwrap_or(0);
                h = fnv1a_u64(h, 0x7091_0000 | (arity as u64));
                for i in (1..=arity.min(16)).rev() {
                    if let Some(elem) = read.tuple_element_1based(bw, i) {
                        stack.push((elem.raw(), depth + 1));
                    }
                }
            }
            TAG_BOXED => {
                if let Some(bv) = read_binary(read, bw) {
                    let bytes = bv.as_slice();
                    h = fnv1a_u64(h, 0xB140_0000 | (bytes.len() as u64));
                    h = fnv1a_bytes(h, &bytes[..bytes.len().min(64)]);
                    continue;
                }
                let slice = read.space_slice(w.0);
                let idx = w.ptr_index();
                let Some(&hdr_w) = slice.get(idx) else {
                    continue;
                };
                let hdr = hdr_w.0;
                match hdr & HDR_SUBTAG_MASK {
                    HDR_FLATMAP | HDR_HAMT_NODE => {
                        let pairs = collect_map_pairs(read, w);
                        h = fnv1a_u64(h, 0x4A90_0000 | pairs.len() as u64);
                        for &(k, v) in pairs.iter().take(16).rev() {
                            stack.push((v, depth + 1));
                            stack.push((k, depth + 1));
                        }
                    }
                    HDR_FLOAT | HDR_LOCAL_REF => {
                        h = fnv1a_u64(h, hdr);
                        if let Some(&w1) = slice.get(idx + 1) {
                            h = fnv1a_u64(h, w1.0);
                        }
                    }
                    HDR_BIG_INT | HDR_EXTERNAL_ID => {
                        let payload = if hdr & HDR_SUBTAG_MASK == HDR_EXTERNAL_ID {
                            dreamvm_core_word::erly_bridge::external_id_words(hdr) - 1
                        } else {
                            RawWord::header_payload(hdr).min(8)
                        };
                        h = fnv1a_u64(h, hdr);
                        for off in 1..=payload {
                            if let Some(&limb) = slice.get(idx + off) {
                                h = fnv1a_u64(h, limb.0);
                            }
                        }
                    }
                    HDR_NATIVE_REC => {
                        let len = RawWord::header_payload(hdr).min(16);
                        h = fnv1a_u64(h, hdr);
                        if let Some(&packed) = slice.get(idx + 1) {
                            h = fnv1a_u64(h, packed.0);
                        }
                        if let Some(&kt) = slice.get(idx + 2) {
                            stack.push((kt, depth + 1));
                        }
                        for off in (0..len).rev() {
                            if let Some(&fv) = slice.get(idx + 3 + off) {
                                stack.push((fv, depth + 1));
                            }
                        }
                    }
                    HDR_CLOSURE => {
                        let len = RawWord::header_payload(hdr).min(8);
                        h = fnv1a_u64(h, hdr);
                        if let Some(&packed) = slice.get(idx + 1) {
                            h = fnv1a_u64(h, packed.0);
                        }
                        for off in (0..len).rev() {
                            if let Some(&fv) = slice.get(idx + 2 + off) {
                                stack.push((fv, depth + 1));
                            }
                        }
                    }
                    _ => {
                        h = fnv1a_u64(h, hdr);
                    }
                }
            }
            _ => {
                h = fnv1a_u64(h, w.0);
            }
        }
    }
    h
}

/// Computes a sampled 64-bit structural digest of `root` on `heap`.
#[must_use]
pub fn digest_word_bounded(heap: &RegionOwner, root: RawWord, max_depth: usize) -> u64 {
    if !root.is_direct_ptr() || root.0 == EMPTY_TUPLE_RAW {
        return fnv1a_u64(0xCBF2_9CE4_8422_2325, root.0);
    }
    heap.with_turn_read(root, |read, _| {
        digest_turn_read_bounded(read, root, max_depth)
    })
    .unwrap_or_else(|| fnv1a_u64(0xCBF2_9CE4_8422_2325, root.0))
}

/// Computes a non-zero 32-bit message fingerprint for matching flight records.
/// The digest samples structure and uses local identity encodings and map traversal order.
#[inline]
#[must_use]
pub fn fingerprint_word_32(heap: &RegionOwner, root: RawWord) -> u32 {
    fingerprint_from_digest(digest_word_bounded(heap, root, 4))
}

pub(crate) fn fingerprint_from_digest(d64: u64) -> u32 {
    ((d64 ^ (d64 >> 32)) as u32).max(1)
}

/// Computes [`fingerprint_word_32`] directly over detached words when they are
/// self-contained. Terms sharing binary backing or literal custody are first
/// materialized to resolve their backing through the heap's read view.
#[must_use]
pub fn fingerprint_detached_32(term: &DetachedTerm) -> u32 {
    let (root, words) = match term {
        DetachedTerm::Immediate(w) => {
            return fingerprint_from_digest(fnv1a_u64(0xCBF2_9CE4_8422_2325, w.0));
        }
        DetachedTerm::InlineWords { root, len, words } => {
            (*root, &words[..usize::from(*len).min(words.len())])
        }
        DetachedTerm::Slab(slab)
            if slab.shared_bins.is_empty() && slab.custody.literals().is_none() =>
        {
            (slab.root, slab.words.as_slice())
        }
        DetachedTerm::Slab(_) => {
            let mut tmp = RegionOwner::with_capacity(16, 0);
            let rw = term.materialize_into(&mut tmp);
            return fingerprint_word_32(&tmp, rw);
        }
    };
    let bins = OffHeapBinTable::new();
    let read = TurnRead::new([&[], &[], &[], words], &bins);
    fingerprint_from_digest(digest_turn_read_bounded(&read, root, 4))
}

/// Returns a sender candidate when all matching flight records identify the same PID.
/// A basic flight event can lack a fingerprint, so it still counts as a candidate.
pub(crate) fn flight_sender_candidate(
    dir: &PidSlotDirectory,
    receiver: RawWord,
    fingerprint: u32,
) -> Option<RawWord> {
    let mut sender = None;
    for ring in &dir.shard_flight_rings {
        for ev in ring.snapshot_tail(64) {
            if ev.kind == dreamvm_core_actor::FlightKind::Send
                && ev.peer_or_aux == receiver.0
                && (ev.reductions == 0 || ev.reductions == fingerprint)
                && ev.actor_pid.as_pid().is_some()
            {
                if sender.is_some_and(|pid| pid != ev.actor_pid) {
                    return None;
                }
                sender = Some(ev.actor_pid);
            }
        }
    }
    sender
}

/// Computes a bounded 64-bit structural digest over a sample of state words +
/// `process_dict`. The sample is the first 16 supplied words and the first 16
/// process-dictionary entries; the slice and dictionary lengths feed the digest
/// first, so longer inputs change it. Each sampled term goes through
/// [`digest_word_bounded`], whose argument limits traversal depth (4 levels for
/// words, 3 for each dictionary key and value) alongside that digest's 64-term
/// visit cap and 16-element tuple/map fan-out, so a small tuple still
/// contributes all of its elements. The dictionary mix XORs per-entry hashes,
/// so reordering entries inside the selected prefix does not change the
/// digest, while an entry moving across the 16-entry prefix boundary can
/// change it.
#[must_use]
pub fn digest_words_and_pdict(heap: &RegionOwner, words: &[RawWord]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    h = fnv1a_u64(h, words.len() as u64);
    for &w in words.iter().take(16) {
        h ^= digest_word_bounded(heap, w, 4);
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    let pdict = heap.process_dict_slice();
    if !pdict.is_empty() {
        h = fnv1a_u64(h, pdict.len() as u64);
        for &(k, v) in pdict.iter().take(16) {
            // Order-independent XOR mix over `(k, v)` pairs in case pdict order shifts.
            let pair_h = digest_word_bounded(heap, k, 3).wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ digest_word_bounded(heap, v, 3);
            h ^= pair_h;
        }
    }
    h
}

/// Computes a structural state digest for a parked or between-turns BEAM [`Actor`].
///
/// The sample is the top call frame's saved words when that slice is nonempty;
/// a missing frame and an empty top frame both fall back to the six inline
/// `hot.x` words. The extended X register window is not part of the digest.
/// Either slice then goes through [`digest_words_and_pdict`]'s 16-word /
/// 16-entry sample bound.
#[must_use]
pub fn digest_actor_beam_state(actor: &Actor) -> u64 {
    let ExecutionHome::Beam(beam) = &actor.exec.home else {
        return 0;
    };
    let top_base = beam
        .call_frames
        .last()
        .map_or(0, |cf| (cf.saved_base as usize).min(beam.saved_words.len()));
    let top_y = &beam.saved_words[top_base..];
    if !top_y.is_empty() {
        digest_words_and_pdict(&actor.exec.heap, top_y)
    } else {
        digest_words_and_pdict(&actor.exec.heap, &actor.hot.x)
    }
}

/// Prepares an outbound `CausalToken` hop (`serial + 1`) when `cold.causal_token` is armed,
/// recording the hop in `dir.causal_contexts`.
pub fn prepare_causal_hop(
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    self_pid: RawWord,
    target_pid: RawWord,
    dir: &PidSlotDirectory,
    now_ns: u64,
    note: &str,
) -> Option<Box<CausalToken>> {
    let tok = cold.as_mut()?.causal_token.as_mut()?;
    let hop = tok.next_hop(self_pid);
    tok.serial = hop.serial;
    dir.causal_contexts
        .record_hop(&hop, self_pid, target_pid, now_ns, note);
    Some(Box::new(hop))
}

/// Applies an inbound [`MessageCausalToken`] when a message is removed from `MailboxQueue`.
pub fn apply_received_causal_token(
    gates: &mut u32,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    arrived: MessageCausalToken,
) {
    match arrived {
        MessageCausalToken::Preserve => {}
        MessageCausalToken::Token(tok) => {
            *gates |= gate_bits::SEQ_CAUSAL;
            cold.get_or_insert_with(ColdSuspendedState::new_empty)
                .causal_token = Some(tok);
        }
        MessageCausalToken::Reset => {
            if let Some(c) = cold.as_mut() {
                c.causal_token = None;
                if c.seq_token.is_none() {
                    *gates &= !gate_bits::SEQ_CAUSAL;
                }
            }
        }
    }
}

/// Arms a fresh ingress `CausalToken` on `self_pid` if an ingress MFA rule matches `(m, f, a)`.
#[allow(clippy::too_many_arguments)]
pub fn maybe_arm_ingress_mfa(
    gates: &mut u32,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    dir: &PidSlotDirectory,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    self_pid: RawWord,
    now_ns: u64,
) {
    if !dir.causal_contexts.has_ingress_rules() {
        return;
    }
    if let Some(tok) = dir
        .causal_contexts
        .match_and_mint(mod_atom, fun_atom, arity, self_pid, now_ns)
    {
        *gates |= gate_bits::SEQ_CAUSAL;
        cold.get_or_insert_with(ColdSuspendedState::new_empty)
            .causal_token = Some(Box::new(tok));
    }
}

/// Arms a new `CausalToken` directly from an explicit route/label (`dreamvm:context/1`).
pub fn arm_explicit_context(
    gates: &mut u32,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    route_label: String,
    self_pid: RawWord,
    now_ns: u64,
) -> CausalToken {
    let ingress_tag = atoms.intern(&route_label);
    let tok = dir.causal_contexts.mint_context(
        route_label,
        ingress_tag,
        CAUSAL_FLAG_CRASH_REPORT,
        self_pid,
        now_ns,
    );
    *gates |= gate_bits::SEQ_CAUSAL;
    cold.get_or_insert_with(ColdSuspendedState::new_empty)
        .causal_token = Some(Box::new(tok));
    tok
}

/// Records `StateLineage` at behaviour tail-call boundaries (`gen_server:loop/7` where `X2`
/// is `State`, `gen_statem:loop/3` where `(X1, X2)` is `(State, Data)`, or local receive-loop
/// re-entry `X0..X(arity)`).
#[allow(clippy::too_many_arguments)]
pub fn observe_tail_call_lineage(
    heap: &RegionOwner,
    atoms: Option<&AtomTable>,
    regs: &[RawWord],
    lineage: &mut StateLineageRing,
    target_mod: u32,
    target_fun: u32,
    arity: u8,
    now_ns: u64,
) {
    let mod_name = atoms.and_then(|a| a.resolve(target_mod));
    let fun_name = atoms.and_then(|a| a.resolve(target_fun));
    let digest = match (mod_name.as_deref(), fun_name.as_deref(), arity) {
        (Some("gen_server"), Some("loop"), 7) => digest_words_and_pdict(heap, &regs[2..3]),
        (Some("gen_statem"), Some("loop"), 3) => digest_words_and_pdict(heap, &regs[1..3]),
        (_, _, a) if a >= 1 => {
            let n = usize::from(a).min(6);
            digest_words_and_pdict(heap, &regs[..n])
        }
        _ => return,
    };
    if lineage.last_state_digest.is_none() {
        lineage.seed_baseline_if_unset(digest);
    } else if lineage.pending_msg_hash != 0 {
        let _ = lineage.record_if_changed(None, digest, now_ns);
        lineage.pending_msg_hash = 0;
    }
}

std::thread_local! {
    static PENDING_DIST_CAUSAL: std::cell::RefCell<Option<Box<CausalToken>>> = const { std::cell::RefCell::new(None) };
}

/// Stages an outbound `CausalToken` for synchronous consumption by `SimNodeHooks::dist_send_remote_*`
/// without altering `CoreSubsystemHooks` trait signatures in unowned crates.
pub fn stage_dist_causal_token(token: Option<Box<CausalToken>>) {
    PENDING_DIST_CAUSAL.with(|slot| {
        *slot.borrow_mut() = token;
    });
}

/// Takes any staged outbound `CausalToken` inside `SimNodeHooks::dist_send_remote_*`.
#[must_use]
pub fn take_dist_causal_token() -> Option<Box<CausalToken>> {
    PENDING_DIST_CAUSAL.with(|slot| slot.borrow_mut().take())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_word::{HeaderSubtag, HeaderWord, SPACE_YOUNG};

    #[test]
    fn external_pid_digest_reads_only_its_identity_word() {
        let mut heap = RegionOwner::with_capacity(8, 2);
        let root = RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0);
        heap.young_top = 3;
        for slot in [0, 5] {
            let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, 0, slot).0);
            heap.young[..3].copy_from_slice(&[hdr, RawWord(17), RawWord(29)]);
            let first = digest_word_bounded(&heap, root, 4);
            heap.young[2] = RawWord(30);
            assert_eq!(first, digest_word_bounded(&heap, root, 4));
            heap.young[1] = RawWord(18);
            assert_ne!(first, digest_word_bounded(&heap, root, 4));
        }
    }

    #[test]
    fn detached_slab_fingerprint_matches_heap_fingerprint() {
        let mut heap = RegionOwner::with_capacity(512, 2);
        let root = (0..256).rev().fold(RawWord::NIL, |tail, n| {
            heap.try_alloc_cons(RawWord::small(n), tail).unwrap()
        });
        let detached = DetachedTerm::from_owner(&mut heap, root);
        assert!(matches!(detached, DetachedTerm::Slab(_)));
        assert_eq!(
            fingerprint_detached_32(&detached),
            fingerprint_word_32(&heap, root)
        );
    }

    #[test]
    fn flight_sender_ignores_other_fingerprints_and_rejects_ambiguity() {
        use dreamvm_core_actor::FlightKind;

        let dir = PidSlotDirectory::new(2, 0, 0, 0);
        let first = RawWord::local_pid(0, 1, 1);
        let other = RawWord::local_pid(1, 1, 1);
        let receiver = RawWord::local_pid(1, 1, 2);
        let rings = &dir.shard_flight_rings;
        rings[0].record(0, first, 0, FlightKind::Send, 7, receiver.0);
        rings[1].record(1, other, 0, FlightKind::Send, 13, receiver.0);
        assert_eq!(flight_sender_candidate(&dir, receiver, 7), Some(first));
        rings[1].record(1, other, 0, FlightKind::Send, 7, receiver.0);
        assert_eq!(flight_sender_candidate(&dir, receiver, 7), None);
    }
}
