#![no_main]

use erly_dist::{Connection, DFlags};
use libfuzzer_sys::fuzz_target;

// Contract (resilience.md): the post-handshake distribution frame parser must
// return errors on any malformed input, never panic. A panic here is a P1 bug
// per the resilience guarantee that DREAM treats bytes arriving from network
// peers as data, not as trusted input that may trigger undefined control flow.
//
// `Connection::feed_bytes` consumes the 4-byte-prefixed distribution message
// stream (OTP erl_dist_protocol.md "Message protocol" section). It parses
// wire framing (passthrough 'p' and atom-cache 'D' headers), ETF-encoded DOP
// control tuples (LINK, SEND, EXIT, REG_SEND, MONITOR_P, UNLINK_ID, etc.),
// embedded ETF payload terms, and fragment frames (DIST_FRAG_HEADER/CONT).
// Any byte sequence that causes a Rust panic rather than a typed DistError or
// DistEvent::BadFrame is a finding.
//
// Wire-format references:
//   erts/doc/guides/erl_dist_protocol.md -- OTP distribution wire spec
//   erts/emulator/beam/dist.h             -- enum dop opcode values
//   erts/emulator/beam/external.h         -- ETF tag bytes
fuzz_target!(|data: &[u8]| {
    // Construct a minimal post-handshake Connection using the public
    // `establish` constructor. `DFlags::default()` advertises the modern
    // capability set (atom-cache and fragment support included), while the
    // parser accepts every frame class (`'p'`, `'D'`, `'E'`/`'F'`) based on
    // each frame's leading byte. This exercises the core decode path that
    // handles well-formed and malformed frames from any OTP-speaking peer.
    let mut conn = Connection::establish(DFlags::default(), 1, 1);
    let _ = conn.feed_bytes(data);
});
