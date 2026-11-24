//! Ambient and armed causal provenance (`CausalToken`, `StateLineage`, and fast
//! depth-bounded structural state/message hashing) for `dreamvm-core-exec`.

#![forbid(unsafe_code)]

use dreamvm_core_actor::{
    Actor, CAUSAL_FLAG_CRASH_REPORT, CausalToken, ColdSuspendedState, ExecutionHome,
    MessageCausalToken, PidSlotDirectory, StateLineageRing, gate_bits,
};
use dreamvm_core_heap::binary::read_binary;
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_heap::{OriginAlloc, Processes, RegionOwner, TurnRead};
use dreamvm_core_word::{
    AtomTable, BrandWord, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_EXTERNAL_ID, HDR_FLATMAP,
    HDR_FLOAT, HDR_HAMT_NODE, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_SUBTAG_MASK, RawWord, TAG_BOXED,
    TAG_CONS, TAG_MASK, TAG_TUPLE,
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

/// Computes a fast, strictly bounded (`<= 64` nodes, `<= max_depth` levels) 64-bit
/// structural digest over `root` inside `read`.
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
                        h = fnv1a_u64(h, 0x4A90_0000 | (pairs.len() as u64));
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
                        let payload = RawWord::header_payload(hdr).min(8);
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

/// Computes a bounded 64-bit structural digest of `root` on `heap`.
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

/// Computes a non-zero 32-bit structural message fingerprint for `FlightEvent` causal
/// `Send <-> Recv` matching across selective `receive`, priority aliases, and multi-node ETF.
#[inline]
#[must_use]
pub fn fingerprint_word_32(heap: &RegionOwner, root: RawWord) -> u32 {
    let d64 = digest_word_bounded(heap, root, 4);
    ((d64 ^ (d64 >> 32)) as u32).max(1)
}

/// Computes the exact [`fingerprint_word_32`] of a [`dreamvm_core_actor::DetachedTerm`].
#[must_use]
pub fn fingerprint_detached_32(term: &dreamvm_core_actor::DetachedTerm) -> u32 {
    if let dreamvm_core_actor::DetachedTerm::Immediate(w) = term {
        let d64 = fnv1a_u64(0xCBF2_9CE4_8422_2325, w.0);
        return ((d64 ^ (d64 >> 32)) as u32).max(1);
    }
    let mut tmp = RegionOwner::with_capacity(16, 0);
    let rw = term.clone().materialize_into(&mut tmp);
    fingerprint_word_32(&tmp, rw)
}

/// Computes a bounded 64-bit structural digest over a slice of state words + `process_dict`.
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

/// Infers the best-known sender PID of `msg_word` arriving at `self_pid`.
#[must_use]
pub fn infer_message_sender_pid(
    heap: &RegionOwner,
    msg_word: RawWord,
    causal: Option<&CausalToken>,
    seq_sender: Option<RawWord>,
    dir: &PidSlotDirectory,
    self_pid: RawWord,
) -> RawWord {
    if let Some(ctok) = causal
        && ctok.parent_pid.as_pid().is_some()
    {
        return ctok.parent_pid;
    }
    if let Some(sp) = seq_sender.filter(|w| w.as_pid().is_some()) {
        return sp;
    }
    // Check common OTP envelopes: `{'$gen_call', {FromPid, _Tag}, _Req}` or `{FromPid, ...}`.
    if (msg_word.0 & TAG_MASK) == TAG_TUPLE
        && let Some(found) = heap
            .with_turn_read(msg_word, |read, bw| {
                let arity = read.tuple_arity(bw)?;
                if arity >= 1
                    && let Some(e1) = read.tuple_element_1based(bw, 1)
                    && e1.raw().as_pid().is_some()
                {
                    return Some(e1.raw());
                }
                if arity >= 2
                    && let Some(e2) = read.tuple_element_1based(bw, 2)
                    && (e2.raw().0 & TAG_MASK) == TAG_TUPLE
                    && read.tuple_arity(e2).unwrap_or(0) >= 1
                    && let Some(from_w) = read.tuple_element_1based(e2, 1)
                    && from_w.raw().as_pid().is_some()
                {
                    return Some(from_w.raw());
                }
                None
            })
            .flatten()
    {
        return found;
    }
    // Fallback: latest `FlightKind::Send` targeting `self_pid` in `shard_flight_rings`.
    let online = dir.online_schedulers();
    let mut best_seq = 0_u64;
    let mut best_sender = RawWord::NIL;
    for ring in dir.shard_flight_rings.iter().take(online) {
        for ev in ring.snapshot_tail(64).into_iter().rev() {
            if ev.kind == dreamvm_core_actor::FlightKind::Send
                && ev.peer_or_aux == self_pid.0
                && ev.seq >= best_seq
            {
                best_seq = ev.seq;
                best_sender = ev.actor_pid;
                break;
            }
        }
    }
    best_sender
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
