//! Post-handshake connection state machine.
//!
//! [`Connection`] parses the 4-byte-prefixed distribution message stream
//! once the handshake is complete. Construct via
//! [`crate::Handshake::into_connection`].

use rizer_etf::{Term, decode_term, encode_with_prefix};
use rizer_symbols::{Atom, Pid, Ref};

use crate::message::MonitorTarget;
use crate::{DFlags, DistError, DistMessage, IdentityKind};

// ETF version magic byte.
const ETF_VERSION: u8 = 131;

/// Maximum inbound frame body length we will buffer.
///
/// 64 MiB matches a reasonable upper bound for distribution messages in
/// practice.  OTP does not document a hard cap; this is a correctness bound
/// that prevents runaway allocation before a byte is read from the socket.
/// We surface `DistError::FrameLengthExceedsCap` rather than crashing or
/// silently allocating.
pub const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;

// Distribution-header tag bytes.
const TAG_DIST_HEADER: u8 = b'D'; // 68
const TAG_PASSTHROUGH: u8 = b'p'; // 112
const TAG_FRAG_HEADER: u8 = b'E'; // 69
const TAG_FRAG_CONT: u8 = b'F'; // 70

/// Known-but-unsupported opcodes (in `enum dop` per `dist.h`) that the
/// state machine surfaces as [`DistEvent::UnsupportedOp`] rather than
/// treating as a protocol error.
///
/// Ops 1-3, 6-8, 19-22, 24, 26, 28, 35-36 are handled by v0.1.
/// The remainder (listed here) are decoded as no-ops that leave the
/// connection open.
pub const UNSUPPORTED_OPS: &[u8] = &[
    4, // DOP_UNLINK (obsolete since OTP 26)
    // 5 is not in the enum ("was here, can be reused") -- treated as BadOp
    12, // DOP_SEND_TT
    13, // DOP_EXIT_TT
    16, // DOP_REG_SEND_TT
    18, // DOP_EXIT2_TT
    23, // DOP_SEND_SENDER_TT
    25, // DOP_PAYLOAD_EXIT_TT
    27, // DOP_PAYLOAD_EXIT2_TT
    29, // DOP_SPAWN_REQUEST
    30, // DOP_SPAWN_REQUEST_TT
    31, // DOP_SPAWN_REPLY
    32, // DOP_SPAWN_REPLY_TT
    // 33 (DOP_ALIAS_SEND) is supported -- see DistMessage::AliasSend.
    34, // DOP_ALIAS_SEND_TT (trace-token form; deferred alongside other *_TT)
    37, // DOP_ALTACT_SIG_SEND
];

/// Events emitted by [`Connection::feed_bytes`].
#[derive(Debug)]
pub enum DistEvent {
    /// A successfully-parsed distribution control message.
    Message(DistMessage),

    /// A keepalive tick frame (4 bytes of zero).
    ///
    /// The adapter resets its inbound-tick deadline; the state machine
    /// itself owns no clock. Reference: `dist_util.erl` tick convention.
    Tick,

    /// A control-tuple opcode that is outside the v0.1 supported set.
    ///
    /// `raw` carries the full frame bytes for forensics. The connection
    /// remains open; the consumer may log and ignore.
    UnsupportedOp {
        /// The opcode byte that was not handled.
        op: u8,
        /// The full frame bytes for forensic logging.
        raw: Vec<u8>,
    },

    /// A frame that could not be decoded.
    ///
    /// The state machine transitions to a failed state; the adapter must
    /// close the socket.
    BadFrame {
        /// The typed decode error.
        source: DistError,
    },

    /// The dist channel has closed.
    ///
    /// Emitted at most once per connection lifetime, at the moment
    /// closure is detected (peer EOF, dead-peer timeout, decode failure
    /// requiring socket shutdown). After this event, the adapter
    /// returns errors on further `send`/`poll` calls; consumers should
    /// stop using the connection.
    ///
    /// The companion `Rpc` state machine handles this event by calling
    /// `Rpc::on_disconnect()` internally, so generic `drive_pending`-
    /// style loops that feed every `DistEvent` to `Rpc::on_event` and
    /// then check `Rpc::poll(pending_id)` will see `Status::Unknown` for
    /// any in-flight call -- the natural signal for "peer went down."
    /// Consumers that drive the wire directly without `Rpc` can match on
    /// this variant themselves.
    ///
    /// The variant currently carries no payload. Consumers wanting the
    /// specific closure reason (missed-tick vs EOF vs I/O error vs
    /// post-handshake decode failure) call `Adapter::poll` again and
    /// inspect the canonical `Err(...)` that follows. A `reason`
    /// payload is captured as a deferred Open question in plan.md;
    /// it earns its place when a consumer wants the reason without
    /// the second-poll round trip.
    Closed,
}

/// The post-handshake distribution connection state machine.
///
/// Construct via [`crate::Handshake::into_connection`] after the
/// handshake completes. Feed incoming bytes with
/// [`Connection::feed_bytes`]; encode outbound messages with
/// [`Connection::send`]; emit keepalive ticks with
/// [`Connection::send_tick`].
///
/// The 4-byte big-endian length prefix for post-handshake frames (per
/// `erl_dist_protocol.md` message-protocol section) is consumed inside
/// `feed_bytes`.
#[derive(Debug)]
pub struct Connection {
    /// Partial-frame accumulator. Reused across `feed_bytes` calls to
    /// avoid per-call allocation.
    buffer: Vec<u8>,
    /// The capability flags negotiated during the handshake.
    negotiated_flags: DFlags,
    /// The local node's creation value (for encoding outbound identities).
    local_creation: u32,
    /// The peer node's creation value (for validating inbound identities).
    peer_creation: u32,
    /// Set to `true` when a fatal decode error has been seen. Subsequent
    /// `feed_bytes` calls return immediately.
    failed: bool,
}

impl Connection {
    /// Construct a `Connection` from the negotiated handshake state.
    ///
    /// Called exclusively by [`crate::Handshake::into_connection`]; not part
    /// of the public API.
    pub(crate) fn from_handshake(
        negotiated_flags: DFlags,
        local_creation: u32,
        peer_creation: u32,
    ) -> Self {
        Self {
            buffer: Vec::new(),
            negotiated_flags,
            local_creation,
            peer_creation,
            failed: false,
        }
    }

    /// Feed bytes from the socket into the post-handshake state machine.
    ///
    /// Parses one or more 4-byte-prefixed distribution frames per call
    /// per `erl_dist_protocol.md`. Emits a [`DistEvent::Message`] per
    /// parsed control message, [`DistEvent::Tick`] for keepalive frames,
    /// [`DistEvent::UnsupportedOp`] for known-but-out-of-scope opcodes,
    /// and [`DistEvent::BadFrame`] for decode errors (fatal).
    ///
    /// EOF / socket closure is the adapter's concern, not the state
    /// machine's: an empty `bytes` slice is a no-op here.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Vec<DistEvent> {
        if self.failed {
            return vec![];
        }

        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();

        loop {
            // Need 4 bytes for length prefix.
            if self.buffer.len() < 4 {
                break;
            }

            let len_u32 = u32::from_be_bytes([
                self.buffer[0],
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
            ]);

            if len_u32 == 0 {
                // Tick frame: 4 bytes of zero.
                events.push(DistEvent::Tick);
                self.buffer.drain(..4);
                continue;
            }

            // Guard against runaway allocation: reject frames that exceed the cap
            // before touching the rest of the buffer.  `usize::try_from` is
            // infallible on 64-bit; on 32-bit a u32 > usize::MAX is also caught.
            let len = match usize::try_from(len_u32) {
                Ok(n) if n <= MAX_FRAME_LEN => n,
                Ok(n) => {
                    let err = DistError::FrameLengthExceedsCap {
                        declared: n,
                        cap: MAX_FRAME_LEN,
                    };
                    events.push(DistEvent::BadFrame { source: err });
                    self.failed = true;
                    return events;
                }
                Err(_) => {
                    let err = DistError::FrameLengthExceedsCap {
                        declared: len_u32 as usize,
                        cap: MAX_FRAME_LEN,
                    };
                    events.push(DistEvent::BadFrame { source: err });
                    self.failed = true;
                    return events;
                }
            };

            if self.buffer.len() < 4 + len {
                // Not enough bytes yet; wait for more.
                break;
            }

            // Extract the body bytes.
            let body = self.buffer[4..4 + len].to_vec();

            match parse_dist_frame(&body) {
                Ok(evt) => events.push(evt),
                Err(e) => {
                    events.push(DistEvent::BadFrame { source: e });
                    self.failed = true;
                    self.buffer.drain(..4 + len);
                    return events;
                }
            }

            self.buffer.drain(..4 + len);
        }

        events
    }

    /// Encode a typed control message into a length-prefixed frame.
    ///
    /// The returned bytes include the 4-byte big-endian length, the
    /// "no atom cache" distribution header (`'D'` followed by `0x00`
    /// per the out-of-scope decision in `docs/crates/rizer-erldist.md`),
    /// the encoded control tuple, and (where applicable) the encoded
    /// message payload.
    ///
    /// Returns `Err(DistError)` if the message cannot be encoded given
    /// the negotiated flags.
    pub fn send(&mut self, msg: DistMessage) -> Result<Vec<u8>, DistError> {
        let (control_tuple, payload) = encode_dist_message(msg);

        // Encode control tuple with 131 version prefix.
        let control_bytes = encode_with_prefix(&control_tuple);

        // Body: ['p', 131, ...control..., (131, ...payload...)]
        //
        // Per `erts/emulator/beam/external.c:407-411` real OTP nodes emit
        // the `'p'` PASS_THROUGH header when neither atom cache nor
        // fragments are negotiated. The `'D' 0x00` no-atom-cache header
        // shape is for OTP-version interop only -- it appears on
        // unsynchronised dist channels but live OTP-side decoders treat
        // it as a malformed frame in the no-cache case. The decoder side
        // (`feed_bytes`) accepts both shapes for forward-compat; the
        // encoder always emits `'p'`.
        let payload_bytes: Option<Vec<u8>> = payload.map(|p| encode_with_prefix(&p));

        let body_capacity = 1 + control_bytes.len() + payload_bytes.as_ref().map_or(0, Vec::len);
        let mut body = Vec::with_capacity(body_capacity);
        body.push(TAG_PASSTHROUGH);
        body.extend_from_slice(&control_bytes);
        if let Some(ref pb) = payload_bytes {
            body.extend_from_slice(pb);
        }

        // Frame: [len:u32 big-endian][body]
        let len =
            u32::try_from(body.len()).map_err(|_| DistError::FrameTooLarge { len: body.len() })?;
        let mut frame = Vec::with_capacity(4 + body.len());
        frame.extend_from_slice(&len.to_be_bytes());
        frame.extend_from_slice(&body);
        Ok(frame)
    }

    /// Emit a keepalive tick frame.
    ///
    /// Returns 4 bytes of zero (the tick convention from
    /// `dist_util.erl`). The adapter's timer wheel calls this on its
    /// tick interval; the state machine itself owns no clock.
    pub fn send_tick(&mut self) -> Vec<u8> {
        vec![0u8, 0, 0, 0]
    }

    /// Returns `true` if the connection has transitioned to a failed
    /// state due to a fatal decode error.
    ///
    /// Once failed, [`Connection::feed_bytes`] returns immediately
    /// with no events. The adapter must close the socket.
    pub fn is_failed(&self) -> bool {
        self.failed
    }

    /// Returns the capability flags negotiated during the handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    /// Returns the local node's creation value.
    pub fn local_creation(&self) -> u32 {
        self.local_creation
    }

    /// Returns the peer node's creation value.
    pub fn peer_creation(&self) -> u32 {
        self.peer_creation
    }
}

// ---------------------------------------------------------------------------
// Frame parser (private)
// ---------------------------------------------------------------------------

/// Parse one distribution frame body into a [`DistEvent`].
///
/// `body` is the bytes after the 4-byte length prefix; the tick case
/// (len == 0) is handled by the caller.
fn parse_dist_frame(body: &[u8]) -> Result<DistEvent, DistError> {
    if body.is_empty() {
        return Err(DistError::BadFraming {
            reason: "distribution frame body is empty",
        });
    }

    let (payload_start, control_start) = match body[0] {
        TAG_DIST_HEADER => {
            // 'D' distribution header.
            if body.len() < 2 {
                return Err(DistError::BadFraming {
                    reason: "distribution header truncated (need at least 2 bytes)",
                });
            }
            let atom_cache_count = body[1];
            if atom_cache_count != 0 {
                return Err(DistError::UnsupportedDistributionHeader {
                    reason: "non-zero atom cache count is out of scope for v0.1",
                });
            }
            // After 'D' + 0 comes the ETF version byte + control tuple.
            (&body[2..], 2usize)
        }
        TAG_PASSTHROUGH => {
            // 'p' legacy pass-through: skip the tag, control starts at body[1].
            (&body[1..], 1usize)
        }
        TAG_FRAG_HEADER | TAG_FRAG_CONT => {
            return Err(DistError::UnknownTag { tag: body[0] });
        }
        ETF_VERSION => {
            // Some implementations omit the distribution header and emit
            // the ETF version byte directly. Accept defensively.
            (&body[0..], 0usize)
        }
        other => {
            return Err(DistError::UnknownTag { tag: other });
        }
    };
    let _ = control_start; // used for documentation only; payload_start is the live ref

    // Expect ETF version magic before the control tuple.
    if payload_start.is_empty() {
        return Err(DistError::BadFraming {
            reason: "missing ETF version byte before control tuple",
        });
    }
    if payload_start[0] != ETF_VERSION {
        return Err(DistError::BadFraming {
            reason: "expected ETF version byte (131) before control tuple",
        });
    }
    let after_version = &payload_start[1..];

    // Decode the control tuple.
    let (control_term, remainder) =
        decode_term(after_version).map_err(|e| DistError::EtfDecode { source: e })?;

    let elements = match &control_term {
        Term::Tuple(elems) => elems,
        _ => {
            return Err(DistError::BadFraming {
                reason: "distribution control message is not a tuple",
            });
        }
    };

    if elements.is_empty() {
        return Err(DistError::BadFraming {
            reason: "distribution control tuple is empty",
        });
    }

    // Extract the opcode from element 0.
    let op = extract_op_u8(&elements[0])?;

    // Dispatch on opcode.
    dispatch_op(op, elements, remainder, body)
}

/// Extract an opcode byte from a Term that should be a small integer.
fn extract_op_u8(term: &Term) -> Result<u8, DistError> {
    match term {
        Term::SmallInteger(v) => Ok(*v),
        Term::Integer(v) if *v >= 0 && *v <= 255 => Ok(*v as u8),
        _ => Err(DistError::BadFraming {
            reason: "control tuple op is not a small integer",
        }),
    }
}

/// Extract a Pid from a Term.
fn extract_pid(term: &Term) -> Result<Pid, DistError> {
    match term {
        Term::Pid(p) => Ok(p.clone()),
        _ => Err(DistError::IdentityKindMismatch {
            expected: IdentityKind::Pid,
        }),
    }
}

/// Extract a Ref from a Term.
fn extract_ref(term: &Term) -> Result<Ref, DistError> {
    match term {
        Term::Reference(r) => Ok(r.clone()),
        _ => Err(DistError::IdentityKindMismatch {
            expected: IdentityKind::Reference,
        }),
    }
}

/// Extract an Atom from a Term.
fn extract_atom(term: &Term) -> Result<Atom, DistError> {
    match term {
        Term::Atom(a) => Ok(a.clone()),
        _ => Err(DistError::BadFraming {
            reason: "expected atom in control tuple field",
        }),
    }
}

/// Extract a MonitorTarget (Pid or Atom) from a Term.
fn extract_monitor_target(term: &Term) -> Result<MonitorTarget, DistError> {
    match term {
        Term::Pid(p) => Ok(MonitorTarget::Pid(p.clone())),
        Term::Atom(a) => Ok(MonitorTarget::Name(a.clone())),
        _ => Err(DistError::BadFraming {
            reason: "expected Pid or Atom for MonitorTarget in control tuple",
        }),
    }
}

/// Extract a u64 from a Term (for UnlinkId/UnlinkIdAck id field).
///
/// OTP encodes large u64 values as `SMALL_BIG_EXT` little-endian digits;
/// small values fit in `SmallInteger` or `Integer`.
fn extract_u64(term: &Term) -> Result<u64, DistError> {
    match term {
        Term::SmallInteger(v) => Ok(*v as u64),
        Term::Integer(v) => {
            if *v >= 0 {
                Ok(*v as u64)
            } else {
                Err(DistError::BadFraming {
                    reason: "unlink id is a negative integer",
                })
            }
        }
        Term::BigInt(b) => {
            use rizer_etf::Sign;
            if b.sign == Sign::Negative {
                return Err(DistError::BadFraming {
                    reason: "unlink id bigint is negative",
                });
            }
            if b.digits.len() > 8 {
                return Err(DistError::BadFraming {
                    reason: "unlink id bigint exceeds u64 range",
                });
            }
            // digits are little-endian base-256.
            let mut val: u64 = 0;
            for (i, &byte) in b.digits.iter().enumerate() {
                val |= (byte as u64) << (i * 8);
            }
            Ok(val)
        }
        _ => Err(DistError::BadFraming {
            reason: "unlink id is not an integer",
        }),
    }
}

/// Decode the optional payload term from the remainder after the control tuple.
///
/// The payload is prefixed with ETF version magic (131).
fn decode_payload(remainder: &[u8]) -> Result<Term, DistError> {
    if remainder.is_empty() {
        return Err(DistError::BadFraming {
            reason: "expected payload after control tuple but remainder is empty",
        });
    }
    if remainder[0] != ETF_VERSION {
        return Err(DistError::BadFraming {
            reason: "expected ETF version byte (131) before payload term",
        });
    }
    let (term, _) = decode_term(&remainder[1..]).map_err(|e| DistError::EtfDecode { source: e })?;
    Ok(term)
}

/// Check arity and return BadControlTupleArity if it doesn't match.
fn check_arity(op: u8, elements: &[Term], expected: usize) -> Result<(), DistError> {
    if elements.len() != expected {
        return Err(DistError::BadControlTupleArity {
            op,
            expected,
            got: elements.len(),
        });
    }
    Ok(())
}

/// Dispatch on opcode, parsing the control tuple elements into a DistMessage.
fn dispatch_op(
    op: u8,
    elements: &[Term],
    remainder: &[u8],
    raw_frame: &[u8],
) -> Result<DistEvent, DistError> {
    // Check if this is a known-but-unsupported op.
    if UNSUPPORTED_OPS.contains(&op) {
        return Ok(DistEvent::UnsupportedOp {
            op,
            raw: raw_frame.to_vec(),
        });
    }

    match op {
        // Op 1: LINK -- {1, FromPid, ToPid}
        1 => {
            check_arity(op, elements, 3)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            Ok(DistEvent::Message(DistMessage::Link { from, to }))
        }

        // Op 2: SEND -- {2, Unused, ToPid} + payload
        2 => {
            check_arity(op, elements, 3)?;
            // elements[1] is Unused (ignored)
            let to = extract_pid(&elements[2])?;
            let message = decode_payload(remainder)?;
            Ok(DistEvent::Message(DistMessage::Send { to, message }))
        }

        // Op 3: EXIT -- {3, FromPid, ToPid, Reason}
        3 => {
            check_arity(op, elements, 4)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let reason = elements[3].clone();
            Ok(DistEvent::Message(DistMessage::Exit { from, to, reason }))
        }

        // Op 6: REG_SEND -- {6, FromPid, Unused, ToName} + payload
        6 => {
            check_arity(op, elements, 4)?;
            let from = extract_pid(&elements[1])?;
            // elements[2] is Unused (ignored)
            let to_name = extract_atom(&elements[3])?;
            let message = decode_payload(remainder)?;
            Ok(DistEvent::Message(DistMessage::RegSend {
                from,
                to_name,
                message,
            }))
        }

        // Op 7: GROUP_LEADER -- {7, FromPid, ToPid}
        7 => {
            check_arity(op, elements, 3)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            Ok(DistEvent::Message(DistMessage::GroupLeader { from, to }))
        }

        // Op 8: EXIT2 -- {8, FromPid, ToPid, Reason}
        8 => {
            check_arity(op, elements, 4)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let reason = elements[3].clone();
            Ok(DistEvent::Message(DistMessage::Exit2 { from, to, reason }))
        }

        // Op 19: MONITOR_P -- {19, FromPid, ToProc, Ref}
        19 => {
            check_arity(op, elements, 4)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_monitor_target(&elements[2])?;
            let ref_ = extract_ref(&elements[3])?;
            Ok(DistEvent::Message(DistMessage::MonitorP { from, to, ref_ }))
        }

        // Op 20: DEMONITOR_P -- {20, FromPid, ToProc, Ref}
        20 => {
            check_arity(op, elements, 4)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_monitor_target(&elements[2])?;
            let ref_ = extract_ref(&elements[3])?;
            Ok(DistEvent::Message(DistMessage::DemonitorP {
                from,
                to,
                ref_,
            }))
        }

        // Op 21: MONITOR_P_EXIT -- {21, FromProc, ToPid, Ref, Reason}
        21 => {
            check_arity(op, elements, 5)?;
            let from = extract_monitor_target(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let ref_ = extract_ref(&elements[3])?;
            let reason = elements[4].clone();
            Ok(DistEvent::Message(DistMessage::MonitorPExit {
                from,
                to,
                ref_,
                reason,
            }))
        }

        // Op 22: SEND_SENDER -- {22, FromPid, ToPid} + payload
        22 => {
            check_arity(op, elements, 3)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let message = decode_payload(remainder)?;
            Ok(DistEvent::Message(DistMessage::SendSender {
                from,
                to,
                message,
            }))
        }

        // Op 24: PAYLOAD_EXIT -- {24, FromPid, ToPid} + reason payload
        24 => {
            check_arity(op, elements, 3)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let reason = decode_payload(remainder)?;
            Ok(DistEvent::Message(DistMessage::PayloadExit {
                from,
                to,
                reason,
            }))
        }

        // Op 26: PAYLOAD_EXIT2 -- {26, FromPid, ToPid} + reason payload
        26 => {
            check_arity(op, elements, 3)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let reason = decode_payload(remainder)?;
            Ok(DistEvent::Message(DistMessage::PayloadExit2 {
                from,
                to,
                reason,
            }))
        }

        // Op 28: PAYLOAD_MONITOR_P_EXIT -- {28, FromProc, ToPid, Ref} + reason payload
        28 => {
            check_arity(op, elements, 4)?;
            let from = extract_monitor_target(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let ref_ = extract_ref(&elements[3])?;
            let reason = decode_payload(remainder)?;
            Ok(DistEvent::Message(DistMessage::PayloadMonitorPExit {
                from,
                to,
                ref_,
                reason,
            }))
        }

        // Op 33: ALIAS_SEND -- {33, FromPid, AliasRef} + payload
        // Reference: erts/emulator/beam/dist.c:1675-1681 (emit) and
        // dist.c:2555-2576 (receive).
        33 => {
            check_arity(op, elements, 3)?;
            let from = extract_pid(&elements[1])?;
            let alias = extract_ref(&elements[2])?;
            let message = decode_payload(remainder)?;
            Ok(DistEvent::Message(DistMessage::AliasSend {
                from,
                alias,
                message,
            }))
        }

        // Op 35: UNLINK_ID -- {35, Id, FromPid, ToPid}
        35 => {
            check_arity(op, elements, 4)?;
            let id = extract_u64(&elements[1])?;
            let from = extract_pid(&elements[2])?;
            let to = extract_pid(&elements[3])?;
            Ok(DistEvent::Message(DistMessage::UnlinkId { id, from, to }))
        }

        // Op 36: UNLINK_ID_ACK -- {36, Id, FromPid, ToPid}
        36 => {
            check_arity(op, elements, 4)?;
            let id = extract_u64(&elements[1])?;
            let from = extract_pid(&elements[2])?;
            let to = extract_pid(&elements[3])?;
            Ok(DistEvent::Message(DistMessage::UnlinkIdAck {
                id,
                from,
                to,
            }))
        }

        // Totally unknown op (not in OTP's enum dop).
        other => Err(DistError::BadOp { op: other }),
    }
}

// ---------------------------------------------------------------------------
// Message encoder (private)
// ---------------------------------------------------------------------------

/// Encode a [`DistMessage`] into a `(control_tuple, Option<payload>)` pair.
///
/// The caller wraps these in the distribution header and length prefix.
fn encode_dist_message(msg: DistMessage) -> (Term, Option<Term>) {
    match msg {
        // Op 1: LINK -- {1, FromPid, ToPid}
        DistMessage::Link { from, to } => {
            let tuple = Term::Tuple(vec![Term::SmallInteger(1), Term::Pid(from), Term::Pid(to)]);
            (tuple, None)
        }

        // Op 2: SEND -- {2, nil, ToPid} + payload
        DistMessage::Send { to, message } => {
            let tuple = Term::Tuple(vec![Term::SmallInteger(2), Term::Nil, Term::Pid(to)]);
            (tuple, Some(message))
        }

        // Op 3: EXIT -- {3, FromPid, ToPid, Reason}
        DistMessage::Exit { from, to, reason } => {
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(3),
                Term::Pid(from),
                Term::Pid(to),
                reason,
            ]);
            (tuple, None)
        }

        // Op 6: REG_SEND -- {6, FromPid, nil, ToName} + payload
        DistMessage::RegSend {
            from,
            to_name,
            message,
        } => {
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(6),
                Term::Pid(from),
                Term::Nil,
                Term::Atom(to_name),
            ]);
            (tuple, Some(message))
        }

        // Op 7: GROUP_LEADER -- {7, FromPid, ToPid}
        DistMessage::GroupLeader { from, to } => {
            let tuple = Term::Tuple(vec![Term::SmallInteger(7), Term::Pid(from), Term::Pid(to)]);
            (tuple, None)
        }

        // Op 8: EXIT2 -- {8, FromPid, ToPid, Reason}
        DistMessage::Exit2 { from, to, reason } => {
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(8),
                Term::Pid(from),
                Term::Pid(to),
                reason,
            ]);
            (tuple, None)
        }

        // Op 19: MONITOR_P -- {19, FromPid, ToProc, Ref}
        DistMessage::MonitorP { from, to, ref_ } => {
            let to_term = monitor_target_to_term(to);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(19),
                Term::Pid(from),
                to_term,
                Term::Reference(ref_),
            ]);
            (tuple, None)
        }

        // Op 20: DEMONITOR_P -- {20, FromPid, ToProc, Ref}
        DistMessage::DemonitorP { from, to, ref_ } => {
            let to_term = monitor_target_to_term(to);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(20),
                Term::Pid(from),
                to_term,
                Term::Reference(ref_),
            ]);
            (tuple, None)
        }

        // Op 21: MONITOR_P_EXIT -- {21, FromProc, ToPid, Ref, Reason}
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let from_term = monitor_target_to_term(from);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(21),
                from_term,
                Term::Pid(to),
                Term::Reference(ref_),
                reason,
            ]);
            (tuple, None)
        }

        // Op 22: SEND_SENDER -- {22, FromPid, ToPid} + payload
        DistMessage::SendSender { from, to, message } => {
            let tuple = Term::Tuple(vec![Term::SmallInteger(22), Term::Pid(from), Term::Pid(to)]);
            (tuple, Some(message))
        }

        // Op 24: PAYLOAD_EXIT -- {24, FromPid, ToPid} + reason payload
        DistMessage::PayloadExit { from, to, reason } => {
            let tuple = Term::Tuple(vec![Term::SmallInteger(24), Term::Pid(from), Term::Pid(to)]);
            (tuple, Some(reason))
        }

        // Op 26: PAYLOAD_EXIT2 -- {26, FromPid, ToPid} + reason payload
        DistMessage::PayloadExit2 { from, to, reason } => {
            let tuple = Term::Tuple(vec![Term::SmallInteger(26), Term::Pid(from), Term::Pid(to)]);
            (tuple, Some(reason))
        }

        // Op 28: PAYLOAD_MONITOR_P_EXIT -- {28, FromProc, ToPid, Ref} + reason payload
        DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let from_term = monitor_target_to_term(from);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(28),
                from_term,
                Term::Pid(to),
                Term::Reference(ref_),
            ]);
            (tuple, Some(reason))
        }

        // Op 33: ALIAS_SEND -- {33, FromPid, AliasRef} + payload
        DistMessage::AliasSend {
            from,
            alias,
            message,
        } => {
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(33),
                Term::Pid(from),
                Term::Reference(alias),
            ]);
            (tuple, Some(message))
        }

        // Op 35: UNLINK_ID -- {35, Id, FromPid, ToPid}
        DistMessage::UnlinkId { id, from, to } => {
            let id_term = encode_u64_as_term(id);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(35),
                id_term,
                Term::Pid(from),
                Term::Pid(to),
            ]);
            (tuple, None)
        }

        // Op 36: UNLINK_ID_ACK -- {36, Id, FromPid, ToPid}
        DistMessage::UnlinkIdAck { id, from, to } => {
            let id_term = encode_u64_as_term(id);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(36),
                id_term,
                Term::Pid(from),
                Term::Pid(to),
            ]);
            (tuple, None)
        }
    }
}

/// Convert a [`MonitorTarget`] to a [`Term`].
fn monitor_target_to_term(target: MonitorTarget) -> Term {
    match target {
        MonitorTarget::Pid(p) => Term::Pid(p),
        MonitorTarget::Name(a) => Term::Atom(a),
    }
}

// ---------------------------------------------------------------------------
// Adapter trait
// ---------------------------------------------------------------------------

/// Generic dist-channel I/O contract.
///
/// Defines the minimum surface a transport implementation needs to expose so
/// consumers (live wrappers, `rizer-cluster::Session`, alternate I/O layers)
/// can drive the distribution protocol over it: encode-and-send one
/// [`DistMessage`], then poll for inbound [`DistEvent`]s with a bounded
/// timeout.
///
/// The trait lives in `rizer-erldist` (sans-io tier) so it does not couple
/// consumers to any specific I/O runtime. `rizer-erldist-blocking` provides
/// the canonical `impl Adapter for DistConnection` over `std::net::TcpStream`;
/// a hypothetical async sibling crate would implement the same trait against
/// `tokio::net::TcpStream` etc. Test mocks (e.g.
/// `rizer_otp_harness::mock::MockAdapter`) implement the trait directly so
/// unit tests do not need real sockets.
///
/// # Closure contract
///
/// When an adapter's underlying transport closes (peer EOF, missed-tick
/// timeout, socket I/O error, post-handshake decode failure), the adapter
/// MUST emit [`DistEvent::Closed`] exactly once before returning errors on
/// further `send`/`poll` calls. The companion `Rpc` state machine's
/// `on_event` handles `Closed` by calling `Rpc::on_disconnect()` internally,
/// so generic `drive_pending`-style loops surface the closure as
/// `Status::Unknown` without needing per-adapter closure detection. Adapters
/// that do not honour this contract leak the peer-drop signal into the
/// generic `Adapter(_)` error variant of their consumers.
pub trait Adapter {
    /// Errors this adapter can produce.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Encode and send a distribution message.
    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;

    /// Receive available events, blocking for at most `timeout`.
    fn poll(&mut self, timeout: std::time::Duration) -> Result<Vec<DistEvent>, Self::Error>;
}

/// Encode a `u64` as the canonical ETF integer term.
///
/// OTP uses `SMALL_INTEGER_EXT` for 0-255, `INTEGER_EXT` for i32 range,
/// and `SMALL_BIG_EXT` for larger values. For u64 values that exceed i32
/// range we emit `SMALL_BIG_EXT` with little-endian digits.
fn encode_u64_as_term(v: u64) -> Term {
    if v <= 255 {
        Term::SmallInteger(v as u8)
    } else if v <= i32::MAX as u64 {
        Term::Integer(v as i32)
    } else {
        // Encode as BigInt (SMALL_BIG_EXT), little-endian digits.
        use rizer_etf::{BigInt, Sign};
        let mut digits = Vec::with_capacity(8);
        let mut remaining = v;
        while remaining > 0 {
            digits.push((remaining & 0xff) as u8);
            remaining >>= 8;
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
    }
}
