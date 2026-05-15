//! Byte-level canonicalization of erldist oracle wire captures.
//!
//! Each run of `gen-erldist-oracle` produces slightly different bytes
//! because the OTP distribution handshake uses `crypto:strong_rand_bytes`
//! for its challenge and epmd assigns a fresh creation value to each node
//! registration.  Post-handshake PID/Port/Ref identity types carry both
//! the creation and internal counters, which also vary.
//!
//! This module applies deterministic substitutions so the committed fixture
//! bytes are byte-stable across regenerations:
//!
//! ## Handshake canonicalization
//!
//! All frames use 2-byte big-endian length prefixes.
//!
//! `'N'` send_challenge from peer (OTP initiator side):
//!   `[Flags:8][Challenge:4][Creation:4][NameLen:2][Name]`
//!   - Challenge -> `CANONICAL_CHALLENGE` (0xAABBCCDD)
//!   - Creation  -> `CANONICAL_CREATION`  (0x00000002)
//!
//! `'r'` challenge_reply from peer (OTP initiator side):
//!   `[Challenge:4][Digest:16]`
//!   - Challenge -> `CANONICAL_CHALLENGE`
//!   - Digest stays: it is `MD5(cookie ++ probe_challenge_decimal)` which is
//!     deterministic (probe uses a fixed acceptor challenge `0x11223344`).
//!
//! `'a'` challenge_ack from probe (acceptor / to_peer side):
//!   `[Digest:16]`
//!   - Digest -> recomputed as `MD5(cookie ++ CANONICAL_CHALLENGE_DECIMAL)`
//!     because the probe computes `MD5(cookie ++ r_challenge_decimal)` and
//!     `r_challenge` was just substituted with `CANONICAL_CHALLENGE`.
//!
//! ## Post-handshake `'p'` frame canonicalization
//!
//! Post-handshake frames use 4-byte big-endian length prefixes.
//! `'p'` frames carry a version-magic byte followed by ETF-encoded terms
//! (no ATOM_CACHE_REF; atoms appear inline).
//!
//! Inside the ETF byte stream, a **scanning walk** finds
//! `NEW_PID_EXT` (88), `NEW_PORT_EXT` (89), `V4_PORT_EXT` (120), and
//! `NEWER_REFERENCE_EXT` (90) tags and patches their random fields:
//!
//! - `NEW_PID_EXT`:  `[tag:1][Node:atom][ID:4][Serial:4][Creation:4]`
//!   - Creation -> `CANONICAL_CREATION`
//!   - (ID, Serial) -> first-seen per `(Node, OrigID, OrigSerial, OrigCreation)`;
//!     sequential synthetic values starting at (1, 0).
//!
//! - `NEW_PORT_EXT`: `[tag:1][Node:atom][ID:4][Creation:4]`
//!   - Creation -> `CANONICAL_CREATION`
//!   - ID -> sequential synthetic value.
//!
//! - `V4_PORT_EXT`:  `[tag:1][Node:atom][ID:8][Creation:4]`
//!   - Creation -> `CANONICAL_CREATION`
//!   - ID -> sequential synthetic value (written as lower 32 bits; upper 32 = 0).
//!
//! - `NEWER_REFERENCE_EXT`: `[tag:1][Len:2][Node:atom][Creation:4][ID:Len*4]`
//!   - Creation -> `CANONICAL_CREATION`
//!   - ID words -> first-seen per `(Node, OrigIDs, OrigCreation)`.
//!
//! ## `'D'` atom-cache frames
//!
//! Handled. The dispatcher recognises the OTP-native `[131, 'D', ...]`
//! shape (ETF version magic followed by the distribution-header tag) plus
//! the legacy direct-`'D'` shape. The header is skipped by
//! `skip_dist_header` (mirrors `rizer-erldist::decode_dist_header`'s
//! nibble-packed layout) and the ETF body that follows is walked with the
//! same scanner as `'p'` frames -- Pid/Port/Ref creation, ID, and serial
//! fields are substituted identically.
//!
//! ## Known residual variance
//!
//! Four scenarios (atom_cache_cold / _warm / _full / post_tick) still show
//! diff noise across regenerations. The cause is not the wire-format
//! random fields (those are now byte-stable) but **OTP startup-message
//! ordering**: at distribution startup, OTP emits multiple control
//! messages (`features_request` REG_SEND to `rex`, `init_connect` REG_SEND
//! to `global_name_server`, etc.) whose arrival order at the probe is
//! timing-dependent. The atom-cache header content reflects whatever set
//! of atoms OTP chose to ship in each frame, which itself reflects the
//! message-ordering OTP picked that run.
//!
//! Fixing this requires either probe-level message filtering (parse each
//! incoming frame's control tuple, drop OTP-startup REG_SENDs before
//! recording) or canonicalizer-level frame re-encoding (decode kept
//! frames, re-emit with a deterministic atom-cache assignment). Both are
//! substantial; the present canon pass leaves them as follow-on work.

use std::collections::HashMap;

use md5::{Digest, Md5};

// ---------------------------------------------------------------------------
// Canonical substitution constants
// ---------------------------------------------------------------------------

/// Canonical OTP challenge substituted for `crypto:strong_rand_bytes`-derived
/// values in the `'N'` and `'r'` handshake frames.
pub const CANONICAL_CHALLENGE: u32 = 0xAABB_CCDD;

/// Decimal string of `CANONICAL_CHALLENGE`, used for digest recomputation.
/// `MD5(cookie ++ "2864434397")` is the canonical challenge_ack digest.
pub const CANONICAL_CHALLENGE_DECIMAL: &str = "2864434397";

/// Canonical creation value substituted for epmd-assigned creation fields
/// and OTP-challenge-derived Pid/Port/Ref creation fields.
///
/// The probe uses creation=1; using 2 distinguishes the OTP peer's identity
/// from the probe's identity in round-trip parse assertions.
pub const CANONICAL_CREATION: u32 = 0x0000_0002;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Canonicalize an erldist oracle entry by substituting all random fields
/// with known-stable values, recomputing dependent digests.
///
/// Inputs:
/// - `wire_to_peer_hex`:   hex-encoded bytes the probe (acceptor) sent to OTP.
/// - `wire_from_peer_hex`: hex-encoded bytes OTP (initiator) sent to the probe.
/// - `cookie`: the shared cookie for this scenario, used for digest recomputation.
///
/// Returns `(canonical_to_peer_hex, canonical_from_peer_hex)`.
pub fn canonicalize(
    wire_to_peer_hex: &str,
    wire_from_peer_hex: &str,
    cookie: &str,
) -> Result<(String, String), String> {
    let mut to_peer = hex_decode(wire_to_peer_hex, "wire_to_peer_hex")?;
    let mut from_peer = hex_decode(wire_from_peer_hex, "wire_from_peer_hex")?;

    // Shared per-entry identity rewrite map: ensures consistent substitution
    // across both byte streams within one scenario.
    let mut ids = IdMap::default();

    canonicalize_to_peer(&mut to_peer, cookie, &mut ids)?;
    canonicalize_from_peer(&mut from_peer, &mut ids)?;

    Ok((hex_encode(&to_peer), hex_encode(&from_peer)))
}

// ---------------------------------------------------------------------------
// to_peer canonicalization  (probe -> OTP)
// ---------------------------------------------------------------------------

/// Canonicalize probe -> OTP byte stream.
///
/// Layout: `status_frame || challenge_N_frame || [challenge_ack_frame]`
/// All frames: 2-byte big-endian length prefix.
fn canonicalize_to_peer(bytes: &mut [u8], cookie: &str, ids: &mut IdMap) -> Result<(), String> {
    let mut off = 0usize;

    // Frame 1: status 'ok' or 'nok' -- fully deterministic, skip.
    off = skip_hs_frame(bytes, off, "to_peer/status")?;

    // Frame 2: challenge 'N' from probe -- fully deterministic (fixed probe
    // challenge 0x11223344, fixed creation=1, fixed name). Skip.
    off = skip_hs_frame(bytes, off, "to_peer/challenge")?;

    // Frame 3 (optional): challenge_ack 'a' -- recompute digest.
    // Present only on successful handshake.
    if off < bytes.len() {
        let (frame_start, body_start, body_end) = hs_frame_bounds(bytes, off, "to_peer/ack")?;
        let _ = frame_start;
        let body = &bytes[body_start..body_end];
        if body.first() == Some(&b'a') {
            // Recompute: MD5(cookie ++ CANONICAL_CHALLENGE_DECIMAL)
            let digest = md5_digest(cookie, CANONICAL_CHALLENGE_DECIMAL);
            let digest_start = body_start + 1;
            let digest_end = digest_start + 16;
            if digest_end > body_end {
                return Err("to_peer/ack: frame too short for 16-byte digest".to_string());
            }
            bytes[digest_start..digest_end].copy_from_slice(&digest);
        }
        off = body_end;
    }

    // No post-handshake frames in to_peer for current scenarios; probe is
    // passive after the handshake.  Walk anyway for correctness.
    canonicalize_post_hs_frames(bytes, off, ids)
}

// ---------------------------------------------------------------------------
// from_peer canonicalization  (OTP -> probe)
// ---------------------------------------------------------------------------

/// Canonicalize OTP -> probe byte stream.
///
/// Layout:
///   `send_name_N_frame || challenge_reply_r_frame || [post_hs_frames...]`
fn canonicalize_from_peer(bytes: &mut [u8], ids: &mut IdMap) -> Result<(), String> {
    let mut off = 0usize;

    // Frame 1: 'N' send_name from OTP (initiator).
    //
    // The initiator's send_name does NOT carry a challenge -- the OTP-side
    // challenge appears later in the 'r' challenge_reply frame. send_name
    // does carry the initiator's Creation (epmd-assigned, varies per
    // `erl` startup).
    //
    // Wire layout (DFLAG_HANDSHAKE_23, per erl_dist_protocol.md and
    // rizer-erldist's `handle_recv_name`):
    //   `[tag:1][Flags:8][Creation:4][NameLen:2][Name]`
    //
    // Bytes 9..13 are Creation; substitute with CANONICAL_CREATION.
    {
        let (_, body_start, body_end) = hs_frame_bounds(bytes, off, "from_peer/N")?;
        let body_len = body_end - body_start;
        // Minimum: tag(1)+flags(8)+creation(4)+name_len(2) = 15
        if body_len < 15 {
            return Err(format!("from_peer/N: body too short ({body_len} < 15)"));
        }
        let b = &mut bytes[body_start..body_end];
        if b[0] != b'N' {
            return Err(format!("from_peer/N: expected tag 'N' (78), got {}", b[0]));
        }
        // Flags: b[1..9] -- keep as-is.
        // Creation: b[9..13] -- epmd-assigned, varies per OTP startup.
        b[9..13].copy_from_slice(&CANONICAL_CREATION.to_be_bytes());
        // NameLen(2) + Name -- deterministic after Layer 1.
        off = body_end;
    }

    // Frame 2: 'r' challenge_reply from OTP.
    // Body: `[tag:1][PeerChallenge:4][Digest:16]`
    // PeerChallenge (OTP's second random) -> CANONICAL_CHALLENGE.
    // Digest = MD5(cookie ++ probe_challenge_decimal) -- already deterministic; keep.
    {
        let (_, body_start, body_end) = hs_frame_bounds(bytes, off, "from_peer/r")?;
        let body_len = body_end - body_start;
        if body_len < 21 {
            return Err(format!("from_peer/r: body too short ({body_len} < 21)"));
        }
        let b = &mut bytes[body_start..body_end];
        if b[0] != b'r' {
            // Bad-cookie scenario: no 'r' frame follows.
            off = body_end;
        } else {
            // Challenge: b[1..5]
            b[1..5].copy_from_slice(&CANONICAL_CHALLENGE.to_be_bytes());
            // Digest b[5..21]: leave untouched.
            off = body_end;
        }
    }

    // Post-handshake frames (4-byte length prefixed).
    canonicalize_post_hs_frames(bytes, off, ids)
}

// ---------------------------------------------------------------------------
// Post-handshake frame walker
// ---------------------------------------------------------------------------

fn canonicalize_post_hs_frames(
    bytes: &mut [u8],
    mut off: usize,
    ids: &mut IdMap,
) -> Result<(), String> {
    while off < bytes.len() {
        if off + 4 > bytes.len() {
            return Err(format!(
                "post-hs: truncated 4-byte length prefix at offset {off}"
            ));
        }
        let flen = u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
            as usize;
        off += 4;

        if flen == 0 {
            // Tick frame: no body.
            continue;
        }

        let frame_end = off + flen;
        if frame_end > bytes.len() {
            return Err(format!(
                "post-hs: frame at offset {} claims {flen} bytes but only {} remain",
                off - 4,
                bytes.len() - off
            ));
        }

        // Distribution frame body can start with several shapes per
        // rizer-erldist `parse_dist_frame`:
        //   - 'p'(1) + 131 + ETF_control_term [+ 131 + ETF_payload]
        //     (legacy pass-through; control / payload prefixed by version magic)
        //   - 131 + 'D' + AtomRefHeader + ETF_control_term [+ ETF_payload]
        //     (OTP native atom-cache; NO version magic between header and term)
        //   - 'D' + AtomRefHeader + ... (legacy direct 'D')
        //   - 131 + non-'D' (bare ETF)
        let tag0 = bytes[off];
        let tag1 = if off + 1 < frame_end {
            Some(bytes[off + 1])
        } else {
            None
        };
        match (tag0, tag1) {
            (b'p', _) => {
                // 'p' pass-through: skip 'p' and version byte.
                let etf_start = off + 2;
                if etf_start > frame_end {
                    return Err(format!(
                        "post-hs: 'p' frame at {off} too short for ETF body"
                    ));
                }
                canonicalize_etf_bytes(bytes, etf_start, frame_end, ids)?;
            }
            (131, Some(b'D')) => {
                // OTP native atom-cache: 131 + 'D' + header + body (no version
                // magic between header and body). skip_dist_header expects the
                // 'D' byte at the offset it's called with.
                let body_start = skip_dist_header(bytes, off + 1)?;
                canonicalize_etf_bytes(bytes, body_start, frame_end, ids)?;
            }
            (b'D', _) => {
                // Legacy direct 'D' at frame start.
                let body_start = skip_dist_header(bytes, off)?;
                canonicalize_etf_bytes(bytes, body_start, frame_end, ids)?;
            }
            (131, _) => {
                // Bare ETF, no distribution header.
                canonicalize_etf_bytes(bytes, off, frame_end, ids)?;
            }
            _ => {
                // Unknown frame tag -- skip silently.
            }
        }

        off = frame_end;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ETF byte scanner
//
// Walks the ETF byte stream without full decoding, finds Pid/Port/Ref tags,
// and patches their creation/id/serial fields in-place.  Atoms are skipped
// by reading their length prefix.  All other term types are recursed into
// via their well-defined subterm structures.
// ---------------------------------------------------------------------------

fn canonicalize_etf_bytes(
    bytes: &mut [u8],
    start: usize,
    end: usize,
    ids: &mut IdMap,
) -> Result<(), String> {
    let mut off = start;
    while off < end {
        // Skip ETF version byte 131 (0x83) that prefixes each top-level term.
        // A 'p' frame contains: 'p'(1) + version(1) + term1 [+ version(1) + term2].
        // After the first term, off may point at another version byte before term2.
        if bytes[off] == 131 {
            off += 1;
            if off >= end {
                break;
            }
        }
        off = canon_term(bytes, off, end, ids)?;
    }
    Ok(())
}

/// Walk one ETF term starting at `off`, canonicalizing in-place.
/// Returns the offset after the term.
fn canon_term(bytes: &mut [u8], off: usize, end: usize, ids: &mut IdMap) -> Result<usize, String> {
    check_bounds(bytes, off, 1, "ETF tag")?;
    let tag = bytes[off];

    match tag {
        // SMALL_INTEGER_EXT: tag(1) + value(1)
        // Small integers (0-255) are common for opcodes, arities, and flag bytes;
        // leave untouched to preserve structural semantics.
        97 => Ok(off + 2),
        // INTEGER_EXT: tag(1) + signed-i32-value(4)
        // Large integers in post-handshake frames include OTP's `connection_id`
        // counter which is non-deterministic across invocations (it depends on
        // how many dist connections the OTP node has established internally).
        // Canonicalize using a first-seen sequential map so the same value
        // maps to the same canonical integer across the frame set, while
        // distinct values get distinct canonical replacements.
        // Canonical values are in the range 1..=N; 0 is reserved for the
        // uninitialized case.  All values are written as i32 big-endian; the
        // canonical value fits in i32 (sequential counter starting at 1).
        98 => {
            check_bounds(bytes, off + 1, 4, "INTEGER_EXT value")?;
            let orig = i32::from_be_bytes([
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
            ]);
            let canon = ids.integer_entry(orig);
            bytes[off + 1..off + 5].copy_from_slice(&canon.to_be_bytes());
            Ok(off + 5)
        }
        // NEW_FLOAT_EXT: tag(1) + value(8)
        70 => Ok(off + 9),
        // BIT_BINARY_EXT: tag(1) + len(4) + bits(1) + data(len)
        77 => {
            check_bounds(bytes, off + 1, 4, "BIT_BINARY_EXT len")?;
            let len = u32::from_be_bytes([
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
            ]) as usize;
            Ok(off + 6 + len)
        }
        // SMALL_BIG_EXT: tag(1) + n(1) + sign(1) + digits(n)
        110 => {
            check_bounds(bytes, off + 1, 1, "SMALL_BIG_EXT n")?;
            let n = bytes[off + 1] as usize;
            Ok(off + 2 + 1 + n)
        }
        // LARGE_BIG_EXT: tag(1) + n(4) + sign(1) + digits(n)
        111 => {
            check_bounds(bytes, off + 1, 4, "LARGE_BIG_EXT n")?;
            let n = u32::from_be_bytes([
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
            ]) as usize;
            Ok(off + 5 + 1 + n)
        }
        // ATOM_CACHE_REF: tag(1) + index(1)
        82 => Ok(off + 2),
        // SMALL_ATOM_UTF8_EXT: tag(1) + len(1) + utf8(len)
        119 => {
            check_bounds(bytes, off + 1, 1, "SMALL_ATOM_UTF8_EXT len")?;
            let len = bytes[off + 1] as usize;
            Ok(off + 2 + len)
        }
        // ATOM_UTF8_EXT: tag(1) + len(2) + utf8(len)
        118 => {
            check_bounds(bytes, off + 1, 2, "ATOM_UTF8_EXT len")?;
            let len = u16::from_be_bytes([bytes[off + 1], bytes[off + 2]]) as usize;
            Ok(off + 3 + len)
        }
        // SMALL_ATOM_EXT (legacy): tag(1) + len(1) + latin1(len)
        115 => {
            check_bounds(bytes, off + 1, 1, "SMALL_ATOM_EXT len")?;
            let len = bytes[off + 1] as usize;
            Ok(off + 2 + len)
        }
        // ATOM_EXT (legacy): tag(1) + len(2) + latin1(len)
        100 => {
            check_bounds(bytes, off + 1, 2, "ATOM_EXT len")?;
            let len = u16::from_be_bytes([bytes[off + 1], bytes[off + 2]]) as usize;
            Ok(off + 3 + len)
        }
        // NIL_EXT: tag(1)
        106 => Ok(off + 1),
        // STRING_EXT: tag(1) + len(2) + chars(len)
        107 => {
            check_bounds(bytes, off + 1, 2, "STRING_EXT len")?;
            let len = u16::from_be_bytes([bytes[off + 1], bytes[off + 2]]) as usize;
            Ok(off + 3 + len)
        }
        // BINARY_EXT: tag(1) + len(4) + data(len)
        109 => {
            check_bounds(bytes, off + 1, 4, "BINARY_EXT len")?;
            let len = u32::from_be_bytes([
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
            ]) as usize;
            Ok(off + 5 + len)
        }
        // SMALL_TUPLE_EXT: tag(1) + arity(1) + elements...
        104 => {
            check_bounds(bytes, off + 1, 1, "SMALL_TUPLE_EXT arity")?;
            let arity = bytes[off + 1] as usize;
            let mut cur = off + 2;
            for _ in 0..arity {
                cur = canon_term(bytes, cur, end, ids)?;
            }
            Ok(cur)
        }
        // LARGE_TUPLE_EXT: tag(1) + arity(4) + elements...
        105 => {
            check_bounds(bytes, off + 1, 4, "LARGE_TUPLE_EXT arity")?;
            let arity = u32::from_be_bytes([
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
            ]) as usize;
            let mut cur = off + 5;
            for _ in 0..arity {
                cur = canon_term(bytes, cur, end, ids)?;
            }
            Ok(cur)
        }
        // LIST_EXT: tag(1) + len(4) + elements(len) + tail
        108 => {
            check_bounds(bytes, off + 1, 4, "LIST_EXT len")?;
            let len = u32::from_be_bytes([
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
            ]) as usize;
            let mut cur = off + 5;
            for _ in 0..len {
                cur = canon_term(bytes, cur, end, ids)?;
            }
            // tail term
            cur = canon_term(bytes, cur, end, ids)?;
            Ok(cur)
        }
        // MAP_EXT: tag(1) + len(4) + pairs(len*2)
        116 => {
            check_bounds(bytes, off + 1, 4, "MAP_EXT len")?;
            let len = u32::from_be_bytes([
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
            ]) as usize;
            let mut cur = off + 5;
            for _ in 0..len {
                cur = canon_term(bytes, cur, end, ids)?; // key
                cur = canon_term(bytes, cur, end, ids)?; // val
            }
            Ok(cur)
        }
        // NEW_PID_EXT: tag(1) + Node:atom + ID:4 + Serial:4 + Creation:4
        88 => canon_new_pid(bytes, off, end, ids),
        // PID_EXT (legacy): tag(1) + Node:atom + ID:4 + Serial:4 + Creation:4
        103 => canon_new_pid(bytes, off, end, ids),
        // NEW_PORT_EXT: tag(1) + Node:atom + ID:4 + Creation:4
        89 => canon_new_port(bytes, off, end, ids),
        // PORT_EXT (legacy): tag(1) + Node:atom + ID:4 + Creation:4
        102 => canon_new_port(bytes, off, end, ids),
        // V4_PORT_EXT: tag(1) + Node:atom + ID:8 + Creation:4
        120 => canon_v4_port(bytes, off, end, ids),
        // NEWER_REFERENCE_EXT: tag(1) + Len:2 + Node:atom + Creation:4 + ID:Len*4
        90 => canon_newer_reference(bytes, off, end, ids),
        // REFERENCE_EXT (legacy): tag(1) + Node:atom + ID:4 + Creation:1
        101 => {
            // OLD format: Creation is 1 byte not 4. Skip without patching.
            let after_atom = skip_atom_at(bytes, off + 1, end)?;
            Ok(after_atom + 4 + 1)
        }
        // NEW_REFERENCE_EXT (semi-legacy): tag(1) + Len:2 + Node:atom + Creation:4 + ID:Len*4
        // Treat same as NEWER_REFERENCE_EXT for patching purposes.
        114 => canon_newer_reference(bytes, off, end, ids),
        // FUN_EXT (legacy): complex, skip over by tracking sub-terms.
        117 => {
            // tag(1) + num_free(4) + Pid(1 term) + Module:atom + Index:term + Uniq:term + free_vars...
            check_bounds(bytes, off + 1, 4, "FUN_EXT num_free")?;
            let num_free = u32::from_be_bytes([
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
            ]) as usize;
            let mut cur = off + 5;
            // pid
            cur = canon_term(bytes, cur, end, ids)?;
            // module atom
            cur = canon_term(bytes, cur, end, ids)?;
            // index
            cur = canon_term(bytes, cur, end, ids)?;
            // uniq
            cur = canon_term(bytes, cur, end, ids)?;
            // free vars
            for _ in 0..num_free {
                cur = canon_term(bytes, cur, end, ids)?;
            }
            Ok(cur)
        }
        // NEW_FUN_EXT: tag(1) + Size:4 + Arity:1 + Uniq:16 + Index:4 + NumFree:4
        //              + Module:atom + OldIndex:term + OldUniq:term + Pid:term
        //              + FreeVars...
        112 => {
            check_bounds(bytes, off + 1, 4, "NEW_FUN_EXT size")?;
            // Size includes everything from Arity onwards; read NumFree.
            // arity(1)+uniq(16)+index(4)+numfree(4) = 25 bytes to numfree.
            check_bounds(bytes, off + 5, 21, "NEW_FUN_EXT header")?;
            let num_free = u32::from_be_bytes([
                bytes[off + 25],
                bytes[off + 26],
                bytes[off + 27],
                bytes[off + 28],
            ]) as usize;
            let mut cur = off + 29; // past tag+size+arity+uniq+index+numfree
            // module atom, old_index, old_uniq, pid
            cur = canon_term(bytes, cur, end, ids)?;
            cur = canon_term(bytes, cur, end, ids)?;
            cur = canon_term(bytes, cur, end, ids)?;
            cur = canon_term(bytes, cur, end, ids)?;
            for _ in 0..num_free {
                cur = canon_term(bytes, cur, end, ids)?;
            }
            Ok(cur)
        }
        // EXPORT_EXT: tag(1) + Module:atom + Function:atom + Arity:term
        113 => {
            let mut cur = off + 1;
            cur = canon_term(bytes, cur, end, ids)?;
            cur = canon_term(bytes, cur, end, ids)?;
            cur = canon_term(bytes, cur, end, ids)?;
            Ok(cur)
        }
        // FLOAT_EXT (legacy): tag(1) + 31 ascii bytes
        99 => Ok(off + 32),
        // LOCAL_EXT: tag(1) -- internal; should not appear on the wire
        121 => Err(format!(
            "canon_term: LOCAL_EXT (121) at {off} -- unexpected in dist frames"
        )),
        // COMPRESSED: tag(1) + uncompressed_size(4) + zlib_data
        80 => Err(format!(
            "canon_term: COMPRESSED (80) at {off} -- not handled"
        )),
        other => Err(format!(
            "canon_term: unknown ETF tag {other} at offset {off}"
        )),
    }
}

// ---------------------------------------------------------------------------
// Identity-type patchers
// ---------------------------------------------------------------------------

fn canon_new_pid(
    bytes: &mut [u8],
    off: usize,
    end: usize,
    ids: &mut IdMap,
) -> Result<usize, String> {
    // tag(1) + Node:atom + ID:4 + Serial:4 + Creation:4
    let after_atom = skip_atom_at(bytes, off + 1, end)?;
    check_bounds(bytes, after_atom, 12, "NEW_PID_EXT fields")?;

    let orig_id = u32::from_be_bytes([
        bytes[after_atom],
        bytes[after_atom + 1],
        bytes[after_atom + 2],
        bytes[after_atom + 3],
    ]);
    let orig_serial = u32::from_be_bytes([
        bytes[after_atom + 4],
        bytes[after_atom + 5],
        bytes[after_atom + 6],
        bytes[after_atom + 7],
    ]);
    let orig_creation = u32::from_be_bytes([
        bytes[after_atom + 8],
        bytes[after_atom + 9],
        bytes[after_atom + 10],
        bytes[after_atom + 11],
    ]);

    let node_bytes = atom_bytes_at(bytes, off + 1, end)?;
    let key = PidKey {
        node: node_bytes,
        id: orig_id,
        serial: orig_serial,
        creation: orig_creation,
    };
    let (canon_id, canon_serial) = ids.pid_entry(key);

    bytes[after_atom..after_atom + 4].copy_from_slice(&canon_id.to_be_bytes());
    bytes[after_atom + 4..after_atom + 8].copy_from_slice(&canon_serial.to_be_bytes());
    bytes[after_atom + 8..after_atom + 12].copy_from_slice(&CANONICAL_CREATION.to_be_bytes());

    Ok(after_atom + 12)
}

fn canon_new_port(
    bytes: &mut [u8],
    off: usize,
    end: usize,
    ids: &mut IdMap,
) -> Result<usize, String> {
    // tag(1) + Node:atom + ID:4 + Creation:4
    let after_atom = skip_atom_at(bytes, off + 1, end)?;
    check_bounds(bytes, after_atom, 8, "NEW_PORT_EXT fields")?;

    let orig_id = u32::from_be_bytes([
        bytes[after_atom],
        bytes[after_atom + 1],
        bytes[after_atom + 2],
        bytes[after_atom + 3],
    ]);
    let orig_creation = u32::from_be_bytes([
        bytes[after_atom + 4],
        bytes[after_atom + 5],
        bytes[after_atom + 6],
        bytes[after_atom + 7],
    ]);

    let node_bytes = atom_bytes_at(bytes, off + 1, end)?;
    let key = PortKey {
        node: node_bytes,
        id_lo: orig_id,
        id_hi: 0,
        creation: orig_creation,
    };
    let canon_id = ids.port_entry(key);

    bytes[after_atom..after_atom + 4].copy_from_slice(&canon_id.to_be_bytes());
    bytes[after_atom + 4..after_atom + 8].copy_from_slice(&CANONICAL_CREATION.to_be_bytes());

    Ok(after_atom + 8)
}

fn canon_v4_port(
    bytes: &mut [u8],
    off: usize,
    end: usize,
    ids: &mut IdMap,
) -> Result<usize, String> {
    // tag(1) + Node:atom + ID:8 + Creation:4
    let after_atom = skip_atom_at(bytes, off + 1, end)?;
    check_bounds(bytes, after_atom, 12, "V4_PORT_EXT fields")?;

    let orig_id_hi = u32::from_be_bytes([
        bytes[after_atom],
        bytes[after_atom + 1],
        bytes[after_atom + 2],
        bytes[after_atom + 3],
    ]);
    let orig_id_lo = u32::from_be_bytes([
        bytes[after_atom + 4],
        bytes[after_atom + 5],
        bytes[after_atom + 6],
        bytes[after_atom + 7],
    ]);
    let orig_creation = u32::from_be_bytes([
        bytes[after_atom + 8],
        bytes[after_atom + 9],
        bytes[after_atom + 10],
        bytes[after_atom + 11],
    ]);

    let node_bytes = atom_bytes_at(bytes, off + 1, end)?;
    let key = PortKey {
        node: node_bytes,
        id_lo: orig_id_lo,
        id_hi: orig_id_hi,
        creation: orig_creation,
    };
    let canon_id = ids.port_entry(key);

    // Write canonical ID as 8-byte big-endian (upper 32 = 0, lower 32 = canon).
    bytes[after_atom..after_atom + 4].copy_from_slice(&0u32.to_be_bytes());
    bytes[after_atom + 4..after_atom + 8].copy_from_slice(&canon_id.to_be_bytes());
    bytes[after_atom + 8..after_atom + 12].copy_from_slice(&CANONICAL_CREATION.to_be_bytes());

    Ok(after_atom + 12)
}

fn canon_newer_reference(
    bytes: &mut [u8],
    off: usize,
    end: usize,
    ids: &mut IdMap,
) -> Result<usize, String> {
    // tag(1) + Len:2 + Node:atom + Creation:4 + ID:Len*4
    check_bounds(bytes, off + 1, 2, "NEWER_REFERENCE_EXT len")?;
    let len = u16::from_be_bytes([bytes[off + 1], bytes[off + 2]]) as usize;
    let after_atom = skip_atom_at(bytes, off + 3, end)?;
    check_bounds(bytes, after_atom, 4 + len * 4, "NEWER_REFERENCE_EXT fields")?;

    let orig_creation = u32::from_be_bytes([
        bytes[after_atom],
        bytes[after_atom + 1],
        bytes[after_atom + 2],
        bytes[after_atom + 3],
    ]);
    let mut orig_ids = Vec::with_capacity(len);
    for i in 0..len {
        let base = after_atom + 4 + i * 4;
        orig_ids.push(u32::from_be_bytes([
            bytes[base],
            bytes[base + 1],
            bytes[base + 2],
            bytes[base + 3],
        ]));
    }

    let node_bytes = atom_bytes_at(bytes, off + 3, end)?;
    let key = RefKey {
        node: node_bytes,
        ids: orig_ids,
        creation: orig_creation,
    };
    let canon_ids = ids.ref_entry(key, len);

    bytes[after_atom..after_atom + 4].copy_from_slice(&CANONICAL_CREATION.to_be_bytes());
    for (i, &cid) in canon_ids.iter().enumerate() {
        let base = after_atom + 4 + i * 4;
        bytes[base..base + 4].copy_from_slice(&cid.to_be_bytes());
    }

    Ok(after_atom + 4 + len * 4)
}

// ---------------------------------------------------------------------------
// Atom skipping / reading helpers
// ---------------------------------------------------------------------------

/// Return the offset immediately after the atom starting at `off`.
fn skip_atom_at(bytes: &[u8], off: usize, _end: usize) -> Result<usize, String> {
    check_bounds_slice(bytes, off, 1, "atom tag")?;
    let tag = bytes[off];
    match tag {
        // SMALL_ATOM_UTF8_EXT / SMALL_ATOM_EXT
        119 | 115 => {
            check_bounds_slice(bytes, off + 1, 1, "small atom len")?;
            let len = bytes[off + 1] as usize;
            Ok(off + 2 + len)
        }
        // ATOM_UTF8_EXT / ATOM_EXT
        118 | 100 => {
            check_bounds_slice(bytes, off + 1, 2, "atom len")?;
            let len = u16::from_be_bytes([bytes[off + 1], bytes[off + 2]]) as usize;
            Ok(off + 3 + len)
        }
        // ATOM_CACHE_REF: tag(1) + index(1) -- treated as a stand-in atom
        82 => Ok(off + 2),
        other => Err(format!(
            "skip_atom_at: expected atom tag at {off}, got {other}"
        )),
    }
}

/// Skip past a distribution header ('D' frame), returning the offset of
/// the first byte of the ETF body that follows.
///
/// Wire shape (per `external.c:1006-1108` / rizer-erldist `decode_dist_header`):
///   `'D'(1) + N:u8 + Flags(N/2+1 bytes if N>0) + [refs * N]`
///
/// Each ref consists of `lower_cix:u8` plus, if the ref is "new" (high
/// nibble bit set), an atom-text length (`u8` or `u16` depending on the
/// LongAtoms flag in the last nibble) and the atom bytes themselves.
fn skip_dist_header(bytes: &[u8], off: usize) -> Result<usize, String> {
    // Caller already verified bytes[off] == 'D'.
    let mut cur = off + 1;
    check_bounds_slice(bytes, cur, 1, "'D' N byte")?;
    let n = bytes[cur] as usize;
    cur += 1;
    if n == 0 {
        return Ok(cur);
    }
    let flag_bytes = n / 2 + 1;
    check_bounds_slice(bytes, cur, flag_bytes, "'D' flag bytes")?;
    let flags = bytes[cur..cur + flag_bytes].to_vec();
    cur += flag_bytes;
    let long_byte_idx = n / 2;
    let long_bit_shift = (n & 1) * 4;
    let long_atoms = (flags[long_byte_idx] >> long_bit_shift) & 0x01 != 0;
    for tix in 0..n {
        let byte_idx = tix / 2;
        let bit_shift = (tix & 1) * 4;
        let nibble = (flags[byte_idx] >> bit_shift) & 0x0F;
        let is_new = (nibble & 0x08) != 0;
        check_bounds_slice(bytes, cur, 1, "'D' lower_cix")?;
        cur += 1;
        if is_new {
            let atom_len = if long_atoms {
                check_bounds_slice(bytes, cur, 2, "'D' new-atom u16 len")?;
                let l = u16::from_be_bytes([bytes[cur], bytes[cur + 1]]) as usize;
                cur += 2;
                l
            } else {
                check_bounds_slice(bytes, cur, 1, "'D' new-atom u8 len")?;
                let l = bytes[cur] as usize;
                cur += 1;
                l
            };
            check_bounds_slice(bytes, cur, atom_len, "'D' new-atom data")?;
            cur += atom_len;
        }
    }
    Ok(cur)
}

/// Return the raw atom name bytes (UTF-8 slice, no tag/len prefix).
fn atom_bytes_at(bytes: &[u8], off: usize, _end: usize) -> Result<Vec<u8>, String> {
    check_bounds_slice(bytes, off, 1, "atom tag (read)")?;
    let tag = bytes[off];
    match tag {
        119 | 115 => {
            check_bounds_slice(bytes, off + 1, 1, "small atom len (read)")?;
            let len = bytes[off + 1] as usize;
            check_bounds_slice(bytes, off + 2, len, "small atom data")?;
            Ok(bytes[off + 2..off + 2 + len].to_vec())
        }
        118 | 100 => {
            check_bounds_slice(bytes, off + 1, 2, "atom len (read)")?;
            let len = u16::from_be_bytes([bytes[off + 1], bytes[off + 2]]) as usize;
            check_bounds_slice(bytes, off + 3, len, "atom data")?;
            Ok(bytes[off + 3..off + 3 + len].to_vec())
        }
        82 => {
            // ATOM_CACHE_REF: no name to extract; use the index as a surrogate key.
            check_bounds_slice(bytes, off + 1, 1, "atom cache ref index")?;
            Ok(vec![82, bytes[off + 1]]) // sentinel prefix + index
        }
        other => Err(format!(
            "atom_bytes_at: expected atom tag at {off}, got {other}"
        )),
    }
}

// ---------------------------------------------------------------------------
// Handshake frame helpers
// ---------------------------------------------------------------------------

fn hs_frame_bounds(bytes: &[u8], off: usize, ctx: &str) -> Result<(usize, usize, usize), String> {
    if off + 2 > bytes.len() {
        return Err(format!("{ctx}: truncated 2-byte frame prefix at {off}"));
    }
    let len = u16::from_be_bytes([bytes[off], bytes[off + 1]]) as usize;
    let body_start = off + 2;
    let body_end = body_start + len;
    if body_end > bytes.len() {
        return Err(format!(
            "{ctx}: frame at {off} claims {len} bytes but stream ends at {}",
            bytes.len()
        ));
    }
    Ok((off, body_start, body_end))
}

fn skip_hs_frame(bytes: &[u8], off: usize, ctx: &str) -> Result<usize, String> {
    let (_, _, body_end) = hs_frame_bounds(bytes, off, ctx)?;
    Ok(body_end)
}

// ---------------------------------------------------------------------------
// Bounds checks
// ---------------------------------------------------------------------------

#[inline]
fn check_bounds(bytes: &[u8], off: usize, needed: usize, ctx: &str) -> Result<(), String> {
    if off + needed > bytes.len() {
        Err(format!(
            "{ctx}: need {needed} bytes at {off} but only {} available",
            bytes.len().saturating_sub(off)
        ))
    } else {
        Ok(())
    }
}

#[inline]
fn check_bounds_slice(bytes: &[u8], off: usize, needed: usize, ctx: &str) -> Result<(), String> {
    check_bounds(bytes, off, needed, ctx)
}

// ---------------------------------------------------------------------------
// MD5 helper
// ---------------------------------------------------------------------------

fn md5_digest(cookie: &str, challenge_decimal: &str) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(cookie.as_bytes());
    hasher.update(challenge_decimal.as_bytes());
    hasher.finalize().into()
}

// ---------------------------------------------------------------------------
// Identity rewrite map
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct IdMap {
    pids: HashMap<PidKey, (u32, u32)>,
    ports: HashMap<PortKey, u32>,
    refs: HashMap<RefKey, Vec<u32>>,
    integers: HashMap<i32, i32>,
    pid_counter: u32,
    port_counter: u32,
    ref_counter: u32,
    int_counter: i32,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct PidKey {
    node: Vec<u8>,
    id: u32,
    serial: u32,
    creation: u32,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct PortKey {
    node: Vec<u8>,
    id_lo: u32,
    id_hi: u32,
    creation: u32,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct RefKey {
    node: Vec<u8>,
    ids: Vec<u32>,
    creation: u32,
}

impl IdMap {
    fn pid_entry(&mut self, key: PidKey) -> (u32, u32) {
        if let Some(&v) = self.pids.get(&key) {
            return v;
        }
        self.pid_counter += 1;
        let v = (self.pid_counter, 0u32);
        self.pids.insert(key, v);
        v
    }

    fn port_entry(&mut self, key: PortKey) -> u32 {
        if let Some(&v) = self.ports.get(&key) {
            return v;
        }
        self.port_counter += 1;
        let v = self.port_counter;
        self.ports.insert(key, v);
        v
    }

    fn integer_entry(&mut self, orig: i32) -> i32 {
        if let Some(&v) = self.integers.get(&orig) {
            return v;
        }
        self.int_counter += 1;
        let v = self.int_counter;
        self.integers.insert(orig, v);
        v
    }

    fn ref_entry(&mut self, key: RefKey, len: usize) -> Vec<u32> {
        if let Some(v) = self.refs.get(&key) {
            return v.clone();
        }
        self.ref_counter += 1;
        // Canonical ref IDs: [counter, 0, 0, ...] up to len words.
        let mut v = vec![0u32; len];
        if !v.is_empty() {
            v[0] = self.ref_counter;
        }
        self.refs.insert(key, v.clone());
        v
    }
}

// ---------------------------------------------------------------------------
// Hex helpers
// ---------------------------------------------------------------------------

fn hex_decode(s: &str, ctx: &str) -> Result<Vec<u8>, String> {
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|_| format!("{ctx}: invalid hex at position {i}: {:?}", &s[i..i + 2]))
        })
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that the canonical challenge and its decimal string are consistent.
    #[test]
    fn canonical_challenge_decimal_matches_value() {
        assert_eq!(
            CANONICAL_CHALLENGE_DECIMAL,
            CANONICAL_CHALLENGE.to_string().as_str(),
        );
    }

    /// Check that the canonical ack digest is MD5(cookie + CANONICAL_CHALLENGE_DECIMAL).
    #[test]
    fn canonical_ack_digest_correct() {
        let cookie = "rizer_test_cookie_42";
        let digest = md5_digest(cookie, CANONICAL_CHALLENGE_DECIMAL);
        // Pre-computed: MD5("rizer_test_cookie_42" ++ "2864434397")
        let expected = hex_decode("738ad561c31f63156f54c3082e3283a6", "expected").unwrap();
        assert_eq!(digest.as_ref(), expected.as_slice());
    }

    /// Verify that canonicalizing a hand-crafted handshake_ok byte pair:
    ///   1. Produces the expected canonical bytes.
    ///   2. Is idempotent (second canonicalization = first).
    #[test]
    fn canonicalize_handshake_ok_idempotent() {
        // Minimal handshake_ok scenario bytes captured from a real run.
        // to_peer: status("ok") + challenge('N') + ack('a')
        // from_peer: send_name('N') + challenge_reply('r')
        //
        // These match the fixture format (OTP release 28, host=mizu).
        // The challenge/creation/digest values are the random fields that
        // need canonicalization.
        let cookie = "rizer_test_cookie_42";

        // from_peer: N (send_name) frame + r (challenge_reply) frame.
        //
        // Initiator's send_name wire shape (DFLAG_HANDSHAKE_23):
        //   tag(1) + flags(8) + creation(4) + name_len(2) + name
        //
        // Initiator's challenge_reply wire shape:
        //   tag(1) + initiator_challenge(4) + digest(16)
        //
        // The OTP-side challenge appears only in the 'r' frame, not in
        // send_name.
        let otp_creation: u32 = 0x0019_7269;
        let name_bytes = b"rizer_handshake_ok_basic@mizu";
        let name_len = name_bytes.len() as u16;
        let mut n_body = Vec::new();
        n_body.push(b'N');
        n_body.extend_from_slice(&0x0000_002D_07DF_7FBDu64.to_be_bytes()); // flags
        n_body.extend_from_slice(&otp_creation.to_be_bytes());
        n_body.extend_from_slice(&name_len.to_be_bytes());
        n_body.extend_from_slice(name_bytes);
        let mut from_peer = Vec::new();
        from_peer.extend_from_slice(&(n_body.len() as u16).to_be_bytes());
        from_peer.extend_from_slice(&n_body);

        // r frame: tag(1)+challenge(4)+digest(16)
        let r_challenge: u32 = 0x5C6B_D95F;
        let probe_challenge: u32 = 0x1122_3344;
        let r_digest = md5_digest(cookie, &probe_challenge.to_string());
        let mut r_body = Vec::new();
        r_body.push(b'r');
        r_body.extend_from_slice(&r_challenge.to_be_bytes());
        r_body.extend_from_slice(&r_digest);
        from_peer.extend_from_slice(&(r_body.len() as u16).to_be_bytes());
        from_peer.extend_from_slice(&r_body);

        // to_peer: status + probe challenge + ack
        let mut to_peer = Vec::new();
        // status "ok": 2-byte len prefix + body "sok" (tag 's' + "ok")
        to_peer.extend_from_slice(&3u16.to_be_bytes());
        to_peer.extend_from_slice(b"sok");
        // probe challenge (fixed, already deterministic -- we just need it present)
        // challenge 'N': tag(1)+flags(8)+challenge(4)+creation(4)+name_len(2)+name
        let probe_name = b"fake_node@mizu";
        let mut chal_body = Vec::new();
        chal_body.push(b'N');
        chal_body.extend_from_slice(&0x0000_0005_074F_0F95u64.to_be_bytes()); // probe flags
        chal_body.extend_from_slice(&probe_challenge.to_be_bytes());
        chal_body.extend_from_slice(&1u32.to_be_bytes()); // probe creation
        chal_body.extend_from_slice(&(probe_name.len() as u16).to_be_bytes());
        chal_body.extend_from_slice(probe_name);
        to_peer.extend_from_slice(&(chal_body.len() as u16).to_be_bytes());
        to_peer.extend_from_slice(&chal_body);
        // ack 'a': digest = MD5(cookie + r_challenge_decimal)
        let ack_digest = md5_digest(cookie, &r_challenge.to_string());
        let mut ack_body = Vec::new();
        ack_body.push(b'a');
        ack_body.extend_from_slice(&ack_digest);
        to_peer.extend_from_slice(&(ack_body.len() as u16).to_be_bytes());
        to_peer.extend_from_slice(&ack_body);

        let from_hex = hex_encode(&from_peer);
        let to_hex = hex_encode(&to_peer);

        let (canon_to, canon_from) =
            canonicalize(&to_hex, &from_hex, cookie).expect("canonicalize failed on first pass");

        // Verify N.creation was substituted (send_name has no challenge field;
        // bytes 9..13 are Creation per dist_util.erl).
        let from_bytes = hex_decode(&canon_from, "from_bytes").unwrap();
        let n_len = u16::from_be_bytes([from_bytes[0], from_bytes[1]]) as usize;
        let n_b = &from_bytes[2..2 + n_len];
        let got_creation = u32::from_be_bytes([n_b[9], n_b[10], n_b[11], n_b[12]]);
        assert_eq!(
            got_creation, CANONICAL_CREATION,
            "N.creation not canonicalized"
        );

        // Verify r.challenge was substituted.
        let r_off = 2 + n_len;
        let r_len = u16::from_be_bytes([from_bytes[r_off], from_bytes[r_off + 1]]) as usize;
        let r_b = &from_bytes[r_off + 2..r_off + 2 + r_len];
        let got_r_challenge = u32::from_be_bytes([r_b[1], r_b[2], r_b[3], r_b[4]]);
        assert_eq!(
            got_r_challenge, CANONICAL_CHALLENGE,
            "r.challenge not canonicalized"
        );

        // Verify ack digest = MD5(cookie + CANONICAL_CHALLENGE_DECIMAL).
        let to_bytes = hex_decode(&canon_to, "to_bytes").unwrap();
        // skip status(5) + challenge(2+len_chal)
        let status_len = u16::from_be_bytes([to_bytes[0], to_bytes[1]]) as usize;
        let chal_len =
            u16::from_be_bytes([to_bytes[2 + status_len], to_bytes[3 + status_len]]) as usize;
        let ack_off = 2 + status_len + 2 + chal_len;
        let ack_len = u16::from_be_bytes([to_bytes[ack_off], to_bytes[ack_off + 1]]) as usize;
        let ack_b = &to_bytes[ack_off + 2..ack_off + 2 + ack_len];
        let expected_ack = md5_digest(cookie, CANONICAL_CHALLENGE_DECIMAL);
        assert_eq!(
            &ack_b[1..17],
            &expected_ack,
            "ack digest not recomputed correctly"
        );

        // Idempotence: second pass must be a no-op.
        let (canon_to2, canon_from2) = canonicalize(&canon_to, &canon_from, cookie)
            .expect("canonicalize failed on second pass");
        assert_eq!(canon_to, canon_to2, "to_peer not idempotent");
        assert_eq!(canon_from, canon_from2, "from_peer not idempotent");
    }
}
