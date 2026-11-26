//! 3-class multi-stream QUIC framing, deterministic causal-lane routing, and
//! iterative payload size estimation.
//!
//! ## Stream classes
//!
//! 1. **Stream Class 0 (`StreamClass::Control`)** — One dedicated bidirectional
//!    QUIC stream per peer connection. Carries the initial Erlang distribution
//!    handshake (`Framing::Packet4`), `0x0000_0000` keepalive ticks, graceful
//!    shutdown markers, and explicit epoch synchronization barriers.
//! 2. **Stream Class 1 (`StreamClass::CausalLane(0..L)`)** — Up to `L`
//!    (default `64`) persistent unidirectional QUIC streams opened lazily on
//!    demand. Every distribution signal hashes its canonical destination
//!    endpoint (`Pid(to)` for all PID-targeted mailbox/exit/monitor-down/link
//!    signals including `{RegName, Node}` `'DOWN'`, `Name(to_name)` for
//!    registered-name targets, `Alias(alias)` for alias replies, and
//!    `SpawnFrom(from)` for spawn requests) to a deterministic lane
//!    (`lane = hash & (L - 1)`), preserving strict OTP causal FIFO across
//!    `Send`, `SendSender`, `Exit*`, and `{RegName, Node}` `MonitorPExit*` to
//!    the same receiver while packet loss on one lane never stalls the other
//!    `L - 1` lanes. Each causal lane owns its own independent `AtomCache`, so
//!    UDP packet reordering across lanes can never corrupt `ATOM_CACHE_REF`
//!    indices.
//! 3. **Stream Class 2 (`StreamClass::EphemeralBulk`)** — Short-lived
//!    unidirectional QUIC stream opened per `>= bulk_threshold_bytes`
//!    (default `256 KiB`) payload. Bound back to the selected causal lane by a
//!    `16 B` [`BulkTransferToken`] ticket frame (`22 B` total on the causal
//!    lane). The lane writer emits later frames only behind the ticket, and
//!    the lane's inbound reader pauses until the bulk payload lands, so every
//!    message co-routed onto that lane — including different targets hashing
//!    to it — waits in exact FIFO order while other lanes see no head-of-line
//!    blocking.

use crate::{AltactTarget, DistMessage, MonitorTarget};
use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};

/// ALPN protocol identifier negotiated by `inet_quic_dist` peers.
pub const QUIC_DIST_ALPN: &[u8] = b"erl-dist-quic-v1";

/// Default number of persistent unidirectional causal actor lanes (`64`).
pub const DEFAULT_CAUSAL_LANES: usize = 64;

/// Maximum configurable number of persistent unidirectional causal actor lanes (`256`).
pub const MAX_CAUSAL_LANES: usize = 256;

/// Default payload byte threshold (`256 KiB`) at or above which outbound
/// messages are routed onto a dedicated [`StreamClass::EphemeralBulk`] stream.
pub const DEFAULT_BULK_THRESHOLD_BYTES: usize = 256 * 1024;

/// Default connection-wide inbound byte budget (`64 MiB`) across active
/// [`StreamClass::EphemeralBulk`] reads and unclaimed `BulkRendezvous` entries.
pub const DEFAULT_MAX_INFLIGHT_BULK_BYTES: usize = 64 * 1024 * 1024;

/// Wire length of a Stream Class 2 completion ticket emitted on a causal lane:
/// `len(4) + ETF_VERSION(1) + TAG_QUIC_BULK_TICKET(1) + token(16) = 22` bytes.
pub const BULK_TICKET_FRAME_LEN: usize = 22;

pub(crate) const ETF_VERSION: u8 = 131;
pub(crate) const STREAM_CLASS_CAUSAL: u8 = 0x01;
pub(crate) const STREAM_CLASS_BULK: u8 = 0x02;

pub(crate) const TAG_QUIC_BULK_TICKET: u8 = b'B';
pub(crate) const TAG_CTRL_EPOCH_SYNC: u8 = b'S';
pub(crate) const TAG_CTRL_EPOCH_ACK: u8 = b'A';
pub(crate) const TAG_CTRL_GOAWAY: u8 = b'G';

/// QUIC application close code when post-handshake client-cert CN/SAN pinning fails.
pub(crate) const APP_ERR_CERT_VERIFY: u32 = 0x4552_4c01;
/// QUIC application close code for framing / protocol violations.
pub(crate) const APP_ERR_PROTOCOL: u32 = 0x4552_4c02;
/// QUIC application close code for normal connection shutdown.
pub(crate) const APP_ERR_NORMAL_CLOSE: u32 = 0;

/// Logical stream class within a `QuicDistConnection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamClass {
    /// Stream Class 0: dedicated bidirectional handshake, heartbeat tick, and
    /// epoch-barrier stream.
    Control,
    /// Stream Class 1: persistent unidirectional causal actor lane `0..L-1`.
    CausalLane(u8),
    /// Stream Class 2: dedicated short-lived unidirectional bulk payload stream
    /// bound to `lane` via a [`BulkTransferToken`].
    EphemeralBulk {
        /// Causal lane index whose [`BulkTransferToken`] orders delivery.
        lane: u8,
    },
}

/// `16 B` causal envelope / completion token binding an ephemeral bulk stream
/// back to its originating causal actor lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BulkTransferToken(pub [u8; 16]);

impl BulkTransferToken {
    /// Construct a token from a 64-bit connection nonce and 64-bit monotonic sequence.
    #[must_use]
    pub fn new(conn_nonce: u64, seq: u64) -> Self {
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&conn_nonce.to_be_bytes());
        out[8..].copy_from_slice(&seq.to_be_bytes());
        Self(out)
    }
}

pub(crate) fn encode_bulk_ticket_frame(token: BulkTransferToken) -> [u8; BULK_TICKET_FRAME_LEN] {
    let mut frame = [0u8; BULK_TICKET_FRAME_LEN];
    frame[..4].copy_from_slice(&18u32.to_be_bytes());
    frame[4] = ETF_VERSION;
    frame[5] = TAG_QUIC_BULK_TICKET;
    frame[6..22].copy_from_slice(&token.0);
    frame
}

pub(crate) fn decode_bulk_ticket_body(body: &[u8]) -> Option<BulkTransferToken> {
    if body.len() == 18 && body[0] == ETF_VERSION && body[1] == TAG_QUIC_BULK_TICKET {
        let mut raw = [0u8; 16];
        raw.copy_from_slice(&body[2..18]);
        Some(BulkTransferToken(raw))
    } else {
        None
    }
}

pub(crate) fn encode_ctrl_epoch_frame(tag: u8, epoch: u64) -> [u8; 14] {
    let mut frame = [0u8; 14];
    frame[..4].copy_from_slice(&10u32.to_be_bytes());
    frame[4] = ETF_VERSION;
    frame[5] = tag;
    frame[6..14].copy_from_slice(&epoch.to_be_bytes());
    frame
}

pub(crate) fn encode_ctrl_goaway_frame() -> [u8; 6] {
    let mut frame = [0u8; 6];
    frame[..4].copy_from_slice(&2u32.to_be_bytes());
    frame[4] = ETF_VERSION;
    frame[5] = TAG_CTRL_GOAWAY;
    frame
}

#[derive(Clone, Copy)]
enum EndpointKey<'a> {
    Pid(&'a Pid),
    Name(&'a Atom),
    Alias(&'a Ref),
    SpawnFrom(&'a Pid),
}

#[inline]
fn fnv_mix_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

#[inline]
fn fnv_mix_u32(h: u64, v: u32) -> u64 {
    fnv_mix_bytes(h, &v.to_le_bytes())
}

fn hash_endpoint(mut h: u64, key: EndpointKey<'_>) -> u64 {
    match key {
        EndpointKey::Pid(pid) => {
            h = fnv_mix_bytes(h, &[0x01]);
            h = fnv_mix_bytes(h, pid.node().as_bytes());
            h = fnv_mix_u32(h, pid.id());
            h = fnv_mix_u32(h, pid.serial());
            fnv_mix_u32(h, pid.creation())
        }
        EndpointKey::Name(name) => {
            h = fnv_mix_bytes(h, &[0x02]);
            fnv_mix_bytes(h, name.as_bytes())
        }
        EndpointKey::Alias(r) => {
            h = fnv_mix_bytes(h, &[0x03]);
            h = fnv_mix_bytes(h, r.node().as_bytes());
            h = fnv_mix_u32(h, r.creation());
            for &word in r.ids() {
                h = fnv_mix_u32(h, word);
            }
            h
        }
        EndpointKey::SpawnFrom(pid) => {
            h = fnv_mix_bytes(h, &[0x04]);
            h = fnv_mix_bytes(h, pid.node().as_bytes());
            h = fnv_mix_u32(h, pid.id());
            h = fnv_mix_u32(h, pid.serial());
            fnv_mix_u32(h, pid.creation())
        }
    }
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn monitor_target_key(target: &MonitorTarget) -> EndpointKey<'_> {
    match target {
        MonitorTarget::Pid(pid) => EndpointKey::Pid(pid),
        MonitorTarget::Name(name) => EndpointKey::Name(name),
    }
}

fn altact_target_key(target: &AltactTarget) -> EndpointKey<'_> {
    match target {
        AltactTarget::Pid(pid) => EndpointKey::Pid(pid),
        AltactTarget::Alias(alias) => EndpointKey::Alias(alias),
        AltactTarget::Name(name) => EndpointKey::Name(name),
    }
}

/// Compute the deterministic Stream Class 1 causal lane index in `0..lane_count`
/// for `msg`.
///
/// `lane_count` must be a power of two in `1..=MAX_CAUSAL_LANES` (for example
/// [`DEFAULT_CAUSAL_LANES`] = `64`). All PID-targeted mailbox/exit/monitor-down
/// signals (`Send`, `SendSender`, `Exit*`, `PayloadExit*`, `MonitorPExit*` for
/// both `Pid` and `Name` origins, `Link`, `UnlinkId*`, `GroupLeader`,
/// `SpawnReply`, `MonitorP(Pid)`, `DemonitorP(Pid)`, `AltactSigSend(Pid)`) hash
/// `EndpointKey::Pid(to)` so signals targeting the same receiver `Pid` can
/// never overtake one another across lanes.
#[must_use]
pub fn causal_lane_for(msg: &DistMessage, lane_count: usize) -> usize {
    debug_assert!(
        lane_count.is_power_of_two() && (1..=MAX_CAUSAL_LANES).contains(&lane_count),
        "lane_count must be a power of two in 1..={MAX_CAUSAL_LANES}"
    );
    let target_key = match msg {
        DistMessage::Link { to, .. }
        | DistMessage::Send { to, .. }
        | DistMessage::SendSender { to, .. }
        | DistMessage::GroupLeader { to, .. }
        | DistMessage::UnlinkId { to, .. }
        | DistMessage::UnlinkIdAck { to, .. }
        | DistMessage::Exit { to, .. }
        | DistMessage::Exit2 { to, .. }
        | DistMessage::PayloadExit { to, .. }
        | DistMessage::PayloadExit2 { to, .. }
        | DistMessage::MonitorPExit { to, .. }
        | DistMessage::PayloadMonitorPExit { to, .. }
        | DistMessage::SpawnReply { to, .. } => EndpointKey::Pid(to),
        DistMessage::RegSend { to_name, .. } => EndpointKey::Name(to_name),
        DistMessage::MonitorP { to, .. } | DistMessage::DemonitorP { to, .. } => {
            monitor_target_key(to)
        }
        DistMessage::AliasSend { alias, .. } => EndpointKey::Alias(alias),
        DistMessage::SpawnRequest { from, .. } => EndpointKey::SpawnFrom(from),
        DistMessage::AltactSigSend { to, .. } => altact_target_key(to),
    };

    let h = hash_endpoint(0xcbf2_9ce4_8422_2325, target_key);
    (splitmix64(h) as usize) & (lane_count - 1)
}

/// Estimate the serialized payload byte size of `msg` using an explicit heap
/// worklist, short-circuiting as soon as the accumulated estimate reaches `cap`.
///
/// Fixed-size control messages never touch the worklist: they are classified
/// first and answered with their constant size, so no traversal allocation
/// is requested for them.
///
/// Used to route payloads `>= bulk_threshold_bytes` onto
/// [`StreamClass::EphemeralBulk`] before mutating a causal lane's `AtomCache`.
#[must_use]
pub fn estimated_payload_bytes(msg: &DistMessage, cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    // The worklist is only reserved for the payload-bearing families; the
    // fixed-size control branch below returns before any allocation.
    let mut stack: Vec<&Term> = match msg {
        DistMessage::Send {
            message,
            trace_token,
            ..
        }
        | DistMessage::RegSend {
            message,
            trace_token,
            ..
        }
        | DistMessage::SendSender {
            message,
            trace_token,
            ..
        }
        | DistMessage::AliasSend {
            message,
            trace_token,
            ..
        } => {
            let mut stack = Vec::with_capacity(2);
            stack.push(message);
            if let Some(tok) = trace_token {
                stack.push(tok);
            }
            stack
        }
        DistMessage::Exit {
            reason,
            trace_token,
            ..
        }
        | DistMessage::Exit2 {
            reason,
            trace_token,
            ..
        }
        | DistMessage::PayloadExit {
            reason,
            trace_token,
            ..
        }
        | DistMessage::PayloadExit2 {
            reason,
            trace_token,
            ..
        } => {
            let mut stack = Vec::with_capacity(2);
            stack.push(reason);
            if let Some(tok) = trace_token {
                stack.push(tok);
            }
            stack
        }
        DistMessage::MonitorPExit { reason, .. }
        | DistMessage::PayloadMonitorPExit { reason, .. } => vec![reason],
        DistMessage::SpawnRequest {
            arg_list,
            trace_token,
            ..
        } => {
            let mut stack = Vec::with_capacity(2);
            stack.push(arg_list);
            if let Some(tok) = trace_token {
                stack.push(tok);
            }
            stack
        }
        DistMessage::SpawnReply {
            trace_token: Some(tok),
            ..
        } => vec![tok],
        DistMessage::AltactSigSend {
            payload,
            trace_token,
            ..
        } => {
            let mut stack = Vec::with_capacity(2);
            stack.push(payload);
            if let Some(tok) = trace_token {
                stack.push(tok);
            }
            stack
        }
        // Fixed-size control messages: no payload term to traverse.
        _ => return 32,
    };

    let mut total = 32usize;
    while let Some(term) = stack.pop() {
        if total >= cap {
            return total;
        }
        match term {
            Term::SmallInteger(_) => total = total.saturating_add(2),
            Term::Integer(_) => total = total.saturating_add(5),
            Term::Float(_) => total = total.saturating_add(9),
            Term::Nil => total = total.saturating_add(1),
            Term::Atom(a) => total = total.saturating_add(3 + a.len()),
            Term::BigInt(b) => total = total.saturating_add(6 + b.digits.len()),
            Term::Binary(b) => total = total.saturating_add(5 + b.len()),
            Term::BitBinary(bb) => total = total.saturating_add(6 + bb.bytes().len()),
            Term::Pid(_) | Term::Port(_) => total = total.saturating_add(24),
            Term::Reference(_) | Term::Export(_) => total = total.saturating_add(36),
            Term::Tuple(elems) => {
                total = total.saturating_add(5);
                stack.extend(elems.iter());
            }
            Term::List { elements, tail } => {
                total = total.saturating_add(5);
                stack.push(tail);
                stack.extend(elements.iter());
            }
            Term::Map(pairs) => {
                total = total.saturating_add(5);
                for (k, v) in pairs {
                    stack.push(k);
                    stack.push(v);
                }
            }
            Term::NativeRecord(rec) => {
                total = total.saturating_add(16 + rec.module.len() + rec.name.len());
                for (field_name, val) in &rec.fields {
                    total = total.saturating_add(3 + field_name.len());
                    stack.push(val);
                }
            }
            Term::NewFun(fun) => {
                total = total.saturating_add(48);
                stack.extend(fun.free_vars.iter());
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::MonitorTarget;

    #[test]
    fn related_signals_between_same_actor_pair_map_to_identical_lane() {
        let a = Pid::new(Atom::from_static("a@host"), 11, 0, 1);
        let b = Pid::new(Atom::from_static("b@host"), 22, 0, 1);
        let r = Ref::new(Atom::from_static("a@host"), 1, &[9, 0, 0]).unwrap();

        let link = DistMessage::Link {
            from: a.clone(),
            to: b.clone(),
        };
        let mon = DistMessage::MonitorP {
            from: a.clone(),
            to: MonitorTarget::Pid(b.clone()),
            ref_: r.clone(),
        };
        let send = DistMessage::SendSender {
            from: a.clone(),
            to: b.clone(),
            message: Term::SmallInteger(7),
            trace_token: None,
        };
        let exit2 = DistMessage::PayloadExit2 {
            from: a.clone(),
            to: b.clone(),
            reason: Term::Atom(Atom::from_static("kill")),
            trace_token: None,
        };
        let unlink = DistMessage::UnlinkId {
            id: 99,
            from: a.clone(),
            to: b.clone(),
        };
        let anon_send = DistMessage::Send {
            to: b.clone(),
            message: Term::SmallInteger(8),
            trace_token: None,
        };
        let regname_down = DistMessage::PayloadMonitorPExit {
            from: MonitorTarget::Name(Atom::from_static("srv")),
            to: b,
            ref_: r,
            reason: Term::Atom(Atom::from_static("noproc")),
        };

        let expected = causal_lane_for(&link, DEFAULT_CAUSAL_LANES);
        assert_eq!(causal_lane_for(&mon, DEFAULT_CAUSAL_LANES), expected);
        assert_eq!(causal_lane_for(&send, DEFAULT_CAUSAL_LANES), expected);
        assert_eq!(causal_lane_for(&anon_send, DEFAULT_CAUSAL_LANES), expected);
        assert_eq!(
            causal_lane_for(&regname_down, DEFAULT_CAUSAL_LANES),
            expected
        );
        assert_eq!(causal_lane_for(&exit2, DEFAULT_CAUSAL_LANES), expected);
        assert_eq!(causal_lane_for(&unlink, DEFAULT_CAUSAL_LANES), expected);
    }

    #[test]
    fn bulk_ticket_round_trips_and_payload_estimator_short_circuits() {
        let tok = BulkTransferToken::new(0x1122_3344_5566_7788, 42);
        let frame = encode_bulk_ticket_frame(tok);
        assert_eq!(u32::from_be_bytes(frame[..4].try_into().unwrap()), 18);
        assert_eq!(decode_bulk_ticket_body(&frame[4..]), Some(tok));

        let to = Pid::new(Atom::from_static("b@host"), 1, 0, 1);
        let big = DistMessage::Send {
            to,
            message: Term::Binary(vec![0u8; 300_000]),
            trace_token: None,
        };
        assert!(
            estimated_payload_bytes(&big, DEFAULT_BULK_THRESHOLD_BYTES)
                >= DEFAULT_BULK_THRESHOLD_BYTES
        );
    }
}
