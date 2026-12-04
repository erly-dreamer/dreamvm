//! Outbound distribution-fragmentation wire format.
//!
//! A message larger than the 64 KiB dist fragment threshold
//! (`ERTS_DIST_FRAGMENT_SIZE`, `erts/emulator/beam/dist.h`) is sent as
//! fragments. OTP's fragmented-message START frame
//! (`external.c` `erts_encode_ext_dist_header_setup`) is a SINGLE header:
//!
//!     VERSION_MAGIC(131) | DIST_FRAG_HEADER('E'=69) | SequenceId(8) |
//!     FragmentId(8) | NumberOfAtomCacheRefs | Flags | AtomCacheRefs | ...
//!
//! The `DIST_FRAG_HEADER` tag *replaces* the normal `DIST_HEADER('D'=68)` tag
//! (the two branches are mutually exclusive), so a first fragment never carries
//! a nested `VERSION_MAGIC` / `DIST_HEADER` pair after the frag header, and
//! continuation fragments are bare `DIST_FRAG_CONT` frames. C BEAM kills the
//! connection with "corrupted distribution header" if the first fragment has a
//! stray `131 'D'` after the 18-byte frag header.
//!
//! DREAM advertises `DFLAG_FRAGMENTS` and delegates the codec to `erly-dist`;
//! these tests drive that codec directly (no live `erl` node needed), the same
//! encoder DREAM's outbound dist path uses, and pin the OTP layout.

use erly_dist::{Connection, DFlag, DFlags, FRAGMENT_SIZE};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};

const VERSION_MAGIC: u8 = 131;
const DIST_HEADER: u8 = b'D'; // 68
const DIST_FRAG_HEADER: u8 = b'E'; // 69
const DIST_FRAG_CONT: u8 = b'F'; // 70

/// VERSION_MAGIC(1) + tag(1) + seq_id(8) + frag_id(8); `dist.h`
/// `ERTS_DIST_FRAGMENT_HEADER_SIZE (1 + 1 + 8 + 8)`.
const FRAG_HDR_OVERHEAD: usize = 18;

/// Encode a `REG_SEND` whose payload is a binary just past `FRAGMENT_SIZE`,
/// over a `DFlags::default()` (Fragments + DistHdrAtomCache) connection, and
/// return the raw wire bytes the codec produced.
fn encode_large_reg_send() -> Vec<u8> {
    // Payload that, with the dist-header + control-tuple overhead, pushes the
    // assembled body past the 64 KiB fragment threshold so fragmentation
    // engages (the exact regime the rig hits at payload >= 65536).
    let payload = Term::Binary(vec![0x5au8; FRAGMENT_SIZE + 4096]);
    let from = Pid::new(Atom::known("dream@127.0.0.1"), 1, 0, 1);
    let to_name = Atom::known("rex");

    let msg = erly_dist::DistMessage::RegSend {
        from,
        to_name,
        message: payload,
        trace_token: None,
    };

    // DFlags::default() negotiates Fragments + DistHdrAtomCache (matches what
    // DREAM advertises and a modern C BEAM peer accepts).
    let mut conn = Connection::establish(DFlags::default(), 1, 1);
    assert!(
        conn.negotiated_flags().contains(DFlag::Fragments),
        "test precondition: Fragments must be negotiated for the frag path",
    );
    conn.send(msg).expect("encode large RegSend")
}

#[test]
fn first_fragment_matches_otp_wire_format() {
    let wire = encode_large_reg_send();

    // The first frame: u32 BE length prefix, then the fragment body.
    assert!(wire.len() > 4, "wire output too short");
    let len = u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize;
    assert!(wire.len() >= 4 + len, "first frame truncated");
    let body = &wire[4..4 + len];

    // The first fragment header: VERSION_MAGIC, DIST_FRAG_HEADER, seq, frag.
    assert_eq!(
        body[0], VERSION_MAGIC,
        "frame[0] must be VERSION_MAGIC(131)"
    );
    assert_eq!(
        body[1], DIST_FRAG_HEADER,
        "frame[1] must be DIST_FRAG_HEADER('E'=69)",
    );

    // The byte immediately after the 18-byte frag header is
    // `NumberOfAtomCacheRefs` (external.c:449) -- NOT a second VERSION_MAGIC.
    // The defect leaves `131 'D'` here.
    let after_hdr = &body[FRAG_HDR_OVERHEAD..];
    assert_ne!(
        after_hdr[0], VERSION_MAGIC,
        "BUG: spurious VERSION_MAGIC(131) after FRAG_HEADER -- the dist-header \
         prefix was nested inside the fragment instead of being replaced by the \
         FRAG_HEADER tag (erly encode_fragmented). C BEAM rejects this as a \
         corrupted distribution header.",
    );
    assert_ne!(
        after_hdr[1], DIST_HEADER,
        "BUG: DIST_HEADER('D') nested inside the FRAG_HEADER fragment body",
    );
}

#[test]
fn continuation_fragments_are_bare_frag_cont() {
    let wire = encode_large_reg_send();

    // Walk every length-prefixed frame; collect the fragment tags.
    let mut tags = Vec::new();
    let mut off = 0usize;
    while off + 4 <= wire.len() {
        let len =
            u32::from_be_bytes([wire[off], wire[off + 1], wire[off + 2], wire[off + 3]]) as usize;
        let body = &wire[off + 4..off + 4 + len];
        assert_eq!(body[0], VERSION_MAGIC, "each fragment starts 131");
        tags.push(body[1]);
        off += 4 + len;
    }

    assert!(
        tags.len() >= 2,
        "payload past FRAGMENT_SIZE must split into >= 2 fragments, got {}",
        tags.len(),
    );
    assert_eq!(tags[0], DIST_FRAG_HEADER, "first fragment is FRAG_HEADER");
    for (i, t) in tags.iter().enumerate().skip(1) {
        assert_eq!(
            *t, DIST_FRAG_CONT,
            "continuation fragment {i} must be DIST_FRAG_CONT('F')",
        );
    }
    // The walk above must have consumed the whole wire: no trailing partial
    // frame may remain.
    assert_eq!(
        off,
        wire.len(),
        "fragment walk must consume the wire exactly; {} trailing bytes",
        wire.len() - off,
    );
}
