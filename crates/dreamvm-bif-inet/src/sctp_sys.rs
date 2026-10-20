//! Kernel-level SCTP: the `msghdr` control-message traffic and the
//! `IPPROTO_SCTP` option structures the classic `gen_sctp` host runs on.
//!
//! SCTP carries per-message metadata that neither `socket2` nor `nix` models:
//! every send may attach a `SCTP_SNDRCV` control message naming the
//! association, the stream, and the send flags, and every receive may return
//! either user data plus that same control message, or -- with `MSG_NOTIFICATION`
//! set -- an association notification in place of data. `nix`'s `ControlMessage`
//! enum has no SCTP variants and no raw escape hatch on the send side, so the
//! `sendmsg(2)` / `recvmsg(2)` pair is wrapped here directly.
//!
//! The `#[allow(unsafe_code)]` attribute below covers only this module. The
//! crate's other necessary-FFI seams are isolated independently in
//! `raw_sockopt.rs`, `getifaddrs.rs`, and `net_nif.rs`; all remaining modules
//! are safe Rust.
//!
//! ## Safety contract (isolated here)
//!
//! Three kinds of unsafe appear:
//!
//! * `sendmsg(2)` / `recvmsg(2)`: a stack-local `msghdr` points at stack-local
//!   `iovec`, address, and control buffers that outlive the call. The kernel
//!   copies in and out; nothing escapes.
//! * `#[repr(C)]` option structs viewed as bytes. Each struct is plain old
//!   data with no padding the kernel does not also have, so the byte view is
//!   exactly the kernel ABI. Decoding checks the length first and reads from a
//!   correctly sized, correctly aligned local before returning an owned value.
//!
//! OTP source: `erts/emulator/drivers/common/inet_drv.c` (`sctp_set_opts`,
//! `sctp_get_opts`, `sctp_parse_async_event`, `sctp_parse_ancillary_data`);
//! kernel source: `include/uapi/linux/sctp.h`.
#![allow(unsafe_code)]

use std::io;
use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::fd::{AsFd, RawFd};
use std::os::unix::io::AsRawFd;

// ---------------------------------------------------------------------------
// Protocol and option numbers
// ---------------------------------------------------------------------------

/// `IPPROTO_SCTP`, the option level for every constant below.
pub const IPPROTO_SCTP: i32 = 132;

/// `SCTP_RTOINFO` -- retransmission timeout parameters.
pub const SCTP_RTOINFO: i32 = 0;
/// `SCTP_ASSOCINFO` -- association parameters.
pub const SCTP_ASSOCINFO: i32 = 1;
/// `SCTP_INITMSG` -- INIT chunk parameters.
pub const SCTP_INITMSG: i32 = 2;
/// `SCTP_NODELAY` -- disable Nagle-equivalent bundling.
pub const SCTP_NODELAY: i32 = 3;
/// `SCTP_AUTOCLOSE` -- idle seconds before an association closes itself.
pub const SCTP_AUTOCLOSE: i32 = 4;
/// `SCTP_SET_PEER_PRIMARY_ADDR` -- sets the peer's primary address.
pub const SCTP_SET_PEER_PRIMARY_ADDR: i32 = 5;
/// `SCTP_PRIMARY_ADDR` -- sets the local primary address for an association.
pub const SCTP_PRIMARY_ADDR: i32 = 6;
/// `SCTP_ADAPTATION_LAYER` -- adaptation-layer indication.
pub const SCTP_ADAPTATION_LAYER: i32 = 7;
/// `SCTP_DISABLE_FRAGMENTS` -- refuse to fragment a user message.
pub const SCTP_DISABLE_FRAGMENTS: i32 = 8;
/// `SCTP_PEER_ADDR_PARAMS` -- heartbeat, path MTU, and max retransmissions.
pub const SCTP_PEER_ADDR_PARAMS: i32 = 9;
/// `SCTP_DEFAULT_SEND_PARAM` -- default `sctp_sndrcvinfo` for sends.
pub const SCTP_DEFAULT_SEND_PARAM: i32 = 10;
/// `SCTP_EVENTS` -- notification subscription.
pub const SCTP_EVENTS: i32 = 11;
/// `SCTP_I_WANT_MAPPED_V4_ADDR` -- report IPv4 peers as v4-mapped IPv6.
pub const SCTP_I_WANT_MAPPED_V4_ADDR: i32 = 12;
/// `SCTP_MAXSEG` -- maximum fragment size.
pub const SCTP_MAXSEG: i32 = 13;
/// `SCTP_STATUS` -- association state and window counters.
pub const SCTP_STATUS: i32 = 14;
/// `SCTP_GET_PEER_ADDR_INFO` -- peer address state and metrics.
pub const SCTP_GET_PEER_ADDR_INFO: i32 = 15;
/// `SCTP_DELAYED_ACK_TIME` -- delayed SACK interval.
pub const SCTP_DELAYED_ACK_TIME: i32 = 16;
/// `SCTP_GET_ASSOC_STATS` -- association statistics.
pub const SCTP_GET_ASSOC_STATS: i32 = 112;

/// `SCTP_SOCKOPT_CONNECTX` -- legacy connectx fallback.
pub const SCTP_SOCKOPT_CONNECTX: i32 = 110;
/// `SCTP_SOCKOPT_CONNECTX3` -- connectx returning assoc_id.
pub const SCTP_SOCKOPT_CONNECTX3: i32 = 111;

/// `SPP_HB_ENABLE` -- enable heartbeats.
pub const SPP_HB_ENABLE: u32 = 1 << 0;
/// `SPP_HB_DISABLE` -- disable heartbeats.
pub const SPP_HB_DISABLE: u32 = 1 << 1;
/// `SPP_HB_DEMAND` -- trigger an immediate heartbeat.
pub const SPP_HB_DEMAND: u32 = 1 << 2;
/// `SPP_PMTUD_ENABLE` -- enable path MTU discovery.
pub const SPP_PMTUD_ENABLE: u32 = 1 << 3;
/// `SPP_PMTUD_DISABLE` -- disable path MTU discovery.
pub const SPP_PMTUD_DISABLE: u32 = 1 << 4;
/// `SPP_SACKDELAY_ENABLE` -- enable delayed SACK.
pub const SPP_SACKDELAY_ENABLE: u32 = 1 << 5;
/// `SPP_SACKDELAY_DISABLE` -- disable delayed SACK.
pub const SPP_SACKDELAY_DISABLE: u32 = 1 << 6;
/// `SPP_HB_TIME_IS_ZERO` -- explicit zero heartbeat interval.
pub const SPP_HB_TIME_IS_ZERO: u32 = 1 << 7;

/// `SCTP_SNDRCV`, the `cmsg_type` of the per-message send/receive info.
const SCTP_SNDRCV: i32 = 1;

/// `MSG_NOTIFICATION`: the received message is an event, not user data.
///
/// Linux publishes this only through the optional SCTP headers, which DREAM
/// does not link against; the value is stable ABI.
pub const MSG_NOTIFICATION: i32 = 0x8000;

/// `enum sctp_sinfo_flags`. Set on send, reported on receive.
pub const SCTP_UNORDERED: u16 = 1 << 0;
/// Override the association's primary destination for this message.
pub const SCTP_ADDR_OVER: u16 = 1 << 1;
/// Abort the association instead of sending the message.
pub const SCTP_ABORT: u16 = 1 << 2;
/// Begin a graceful shutdown of the association (`MSG_FIN`).
pub const SCTP_EOF: u16 = 0x200;

/// `enum sctp_sn_type` values DREAM decodes. `SCTP_SN_TYPE_BASE` is `1 << 15`.
pub const SCTP_ASSOC_CHANGE: u16 = 32769;
/// A peer address changed state.
pub const SCTP_PEER_ADDR_CHANGE: u16 = 32770;
/// An outbound message could not be delivered.
pub const SCTP_SEND_FAILED: u16 = 32771;
/// The peer reported an operational error.
pub const SCTP_REMOTE_ERROR: u16 = 32772;
/// The peer began a graceful shutdown.
pub const SCTP_SHUTDOWN_EVENT: u16 = 32773;
/// A partial delivery was interrupted.
pub const SCTP_PARTIAL_DELIVERY_EVENT: u16 = 32774;
/// The peer announced its adaptation layer.
pub const SCTP_ADAPTATION_INDICATION: u16 = 32775;

// ---------------------------------------------------------------------------
// Plain-old-data option structures
// ---------------------------------------------------------------------------

/// View any `#[repr(C)]` POD value as the bytes the kernel expects.
///
/// # Safety contract
///
/// `T` must be a `#[repr(C)]` struct of integer fields only, with no padding
/// (each encoded `Pod` asserts its size equals the sum of its fields), so every
/// byte of its representation is initialised and its layout equals the
/// kernel's.
pub fn as_bytes<T: Pod>(value: &T) -> &[u8] {
    // SAFETY: `T: Pod` restricts this to `#[repr(C)]` integer aggregates, whose
    // representation is fully initialised for `size_of::<T>()` bytes. The
    // borrow of `value` bounds the slice's lifetime.
    unsafe { std::slice::from_raw_parts((value as *const T).cast::<u8>(), size_of::<T>()) }
}

/// Rebuild a POD value from kernel-returned bytes, or `None` when the kernel
/// wrote fewer bytes than the structure needs.
pub fn decode<T: Pod>(bytes: &[u8]) -> Option<T> {
    from_bytes(bytes)
}

/// Rebuild a POD value from kernel-returned bytes, or `None` when the kernel
/// wrote fewer bytes than the structure needs.
fn from_bytes<T: Pod>(bytes: &[u8]) -> Option<T> {
    if bytes.len() < size_of::<T>() {
        return None;
    }
    let mut value = MaybeUninit::<T>::uninit();
    // SAFETY: `value` is a correctly aligned, correctly sized destination, and
    // `bytes` was length-checked above. The regions cannot overlap: `value` is
    // a fresh local. `T: Pod` makes any bit pattern valid.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            value.as_mut_ptr().cast::<u8>(),
            size_of::<T>(),
        );
        Some(value.assume_init())
    }
}

/// Marker for `#[repr(C)]` aggregates of integers: every bit pattern is a
/// valid value and every byte of the representation is initialised.
///
/// # Safety
///
/// Implementors must be `#[repr(C)]` (or `#[repr(C, packed)]`) structs whose
/// fields are all integers or nested `Pod` types, matching a kernel structure
/// byte for byte.
pub unsafe trait Pod: Copy {}

/// `struct sctp_sndrcvinfo` -- the `SCTP_SNDRCV` control message.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SndRcvInfo {
    /// Stream number the message travels on.
    pub stream: u16,
    /// Stream sequence number (receive only).
    pub ssn: u16,
    /// `SCTP_UNORDERED` / `SCTP_ADDR_OVER` / `SCTP_ABORT` / `SCTP_EOF`.
    pub flags: u16,
    /// Explicit alignment padding before `ppid`, so no byte of the structure
    /// is uninitialised when it is viewed as bytes.
    pub pad: u16,
    /// Payload protocol identifier, carried to the peer in network order.
    pub ppid: u32,
    /// Opaque value returned to the sender on failure.
    pub context: u32,
    /// Message lifetime in milliseconds; `0` never expires.
    pub timetolive: u32,
    /// Transmission sequence number (receive only).
    pub tsn: u32,
    /// Cumulative TSN (receive only, unordered messages).
    pub cumtsn: u32,
    /// Association this message belongs to.
    pub assoc_id: i32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching `struct sctp_sndrcvinfo`.
unsafe impl Pod for SndRcvInfo {}
const _: () = assert!(size_of::<SndRcvInfo>() == 3 * 2 + 2 + 6 * 4);

/// `struct sctp_initmsg` -- `SCTP_INITMSG`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct InitMsg {
    /// Outbound streams requested.
    pub num_ostreams: u16,
    /// Maximum inbound streams accepted.
    pub max_instreams: u16,
    /// INIT retransmission attempts.
    pub max_attempts: u16,
    /// INIT retransmission timeout, milliseconds.
    pub max_init_timeo: u16,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching `struct sctp_initmsg`.
unsafe impl Pod for InitMsg {}
const _: () = assert!(size_of::<InitMsg>() == 4 * 2);

/// `struct sctp_event_subscribe`, truncated to the eight events OTP encodes.
///
/// The kernel structure has grown past these fields; OTP writes exactly
/// `offsetof(sctp_event_subscribe, sctp_adaptation_layer_event) + 1` bytes on
/// Linux and leaves the rest at the kernel default, so this mirror stops at the
/// same field. `authentication_event` is read back as `false` unconditionally,
/// which is what OTP reports as well.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventSubscribe {
    /// Deliver `#sctp_sndrcvinfo{}` ancillary data with each message.
    pub data_io: u8,
    /// Deliver `#sctp_assoc_change{}`.
    pub association: u8,
    /// Deliver `#sctp_paddr_change{}`.
    pub address: u8,
    /// Deliver `#sctp_send_failed{}`.
    pub send_failure: u8,
    /// Deliver `#sctp_remote_error{}`.
    pub peer_error: u8,
    /// Deliver `#sctp_shutdown_event{}`.
    pub shutdown: u8,
    /// Deliver `#sctp_pdapi_event{}`.
    pub partial_delivery: u8,
    /// Deliver `#sctp_adaptation_event{}`.
    pub adaptation_layer: u8,
}

// SAFETY: `#[repr(C)]` aggregate of `u8` matching the leading fields of
// `struct sctp_event_subscribe`.
unsafe impl Pod for EventSubscribe {}
const _: () = assert!(size_of::<EventSubscribe>() == 8);

/// `struct sctp_rtoinfo` -- `SCTP_RTOINFO`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RtoInfo {
    /// Association the values apply to; `0` is the endpoint default.
    pub assoc_id: i32,
    /// Initial retransmission timeout, milliseconds.
    pub initial: u32,
    /// Maximum retransmission timeout, milliseconds.
    pub max: u32,
    /// Minimum retransmission timeout, milliseconds.
    pub min: u32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching `struct sctp_rtoinfo`.
unsafe impl Pod for RtoInfo {}
const _: () = assert!(size_of::<RtoInfo>() == 4 * 4);

/// `struct sctp_assocparams` -- `SCTP_ASSOCINFO`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AssocParams {
    /// Association the values apply to; `0` is the endpoint default.
    pub assoc_id: i32,
    /// Retransmissions before the association is abandoned.
    pub asocmaxrxt: u16,
    /// Number of peer destination addresses (read only).
    pub number_peer_destinations: u16,
    /// Peer receive window (read only).
    pub peer_rwnd: u32,
    /// Local receive window (read only).
    pub local_rwnd: u32,
    /// Cookie lifetime, milliseconds.
    pub cookie_life: u32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching `struct sctp_assocparams`.
unsafe impl Pod for AssocParams {}
const _: () = assert!(size_of::<AssocParams>() == 4 + 2 * 2 + 3 * 4);

/// `struct sctp_setadaptation` -- `SCTP_ADAPTATION_LAYER`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SetAdaptation {
    /// Opaque adaptation indication announced in INIT / INIT-ACK.
    pub adaptation_ind: u32,
}

// SAFETY: `#[repr(C)]` single-field integer struct matching
// `struct sctp_setadaptation`.
unsafe impl Pod for SetAdaptation {}
const _: () = assert!(size_of::<SetAdaptation>() == 4);

/// `struct sctp_assoc_value` -- `SCTP_DELAYED_ACK_TIME`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AssocValue {
    /// Association the value applies to; `0` is the endpoint default.
    pub assoc_id: i32,
    /// The option's value.
    pub assoc_value: u32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching
// `struct sctp_assoc_value`.
unsafe impl Pod for AssocValue {}
const _: () = assert!(size_of::<AssocValue>() == 2 * 4);

/// `struct sctp_setpeerprim` -- `SCTP_SET_PEER_PRIMARY_ADDR`.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SctpSetPeerPrim {
    pub assoc_id: i32,
    pub addr: [u8; 128],
}
unsafe impl Pod for SctpSetPeerPrim {}
const _: () = assert!(size_of::<SctpSetPeerPrim>() == 132);

impl Default for SctpSetPeerPrim {
    fn default() -> Self {
        Self {
            assoc_id: 0,
            addr: [0u8; 128],
        }
    }
}

/// `struct sctp_prim` -- `SCTP_PRIMARY_ADDR`.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SctpPrim {
    pub assoc_id: i32,
    pub addr: [u8; 128],
}
unsafe impl Pod for SctpPrim {}
const _: () = assert!(size_of::<SctpPrim>() == 132);

impl Default for SctpPrim {
    fn default() -> Self {
        Self {
            assoc_id: 0,
            addr: [0u8; 128],
        }
    }
}

/// `struct sctp_paddrparams` -- `SCTP_PEER_ADDR_PARAMS`.
///
/// In Linux `sctp.h`, this struct is `packed, aligned(4)`:
/// - `spp_assoc_id`: offset 0..4 (4 bytes)
/// - `spp_address`: offset 4..132 (128 bytes)
/// - `spp_hbinterval`: offset 132..136 (4 bytes)
/// - `spp_pathmaxrxt`: offset 136..138 (2 bytes)
/// - `spp_pathmtu`: offset 138..142 (4 bytes)
/// - `spp_sackdelay`: offset 142..146 (4 bytes)
/// - `spp_flags`: offset 146..150 (4 bytes)
/// - `spp_ipv6_flowlabel`: offset 150..154 (4 bytes)
/// - `spp_dscp`: offset 154..155 (1 byte)
///
/// Total size is 156 bytes. Byte array with explicit offset getters and setters
/// guarantees exact kernel ABI without compiler-dependent packing quirks.
#[repr(C, align(4))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SctpPaddrParams(pub [u8; 156]);

unsafe impl Pod for SctpPaddrParams {}
const _: () = assert!(size_of::<SctpPaddrParams>() == 156);

impl Default for SctpPaddrParams {
    fn default() -> Self {
        Self([0u8; 156])
    }
}

impl SctpPaddrParams {
    pub fn assoc_id(&self) -> i32 {
        i32::from_ne_bytes(self.0[0..4].try_into().unwrap())
    }
    pub fn set_assoc_id(&mut self, val: i32) {
        self.0[0..4].copy_from_slice(&val.to_ne_bytes());
    }
    pub fn address(&self) -> &[u8; 128] {
        self.0[4..132].try_into().unwrap()
    }
    pub fn set_address(&mut self, val: &[u8; 128]) {
        self.0[4..132].copy_from_slice(val);
    }
    pub fn hbinterval(&self) -> u32 {
        u32::from_ne_bytes(self.0[132..136].try_into().unwrap())
    }
    pub fn set_hbinterval(&mut self, val: u32) {
        self.0[132..136].copy_from_slice(&val.to_ne_bytes());
    }
    pub fn pathmaxrxt(&self) -> u16 {
        u16::from_ne_bytes(self.0[136..138].try_into().unwrap())
    }
    pub fn set_pathmaxrxt(&mut self, val: u16) {
        self.0[136..138].copy_from_slice(&val.to_ne_bytes());
    }
    pub fn pathmtu(&self) -> u32 {
        u32::from_ne_bytes(self.0[138..142].try_into().unwrap())
    }
    pub fn set_pathmtu(&mut self, val: u32) {
        self.0[138..142].copy_from_slice(&val.to_ne_bytes());
    }
    pub fn sackdelay(&self) -> u32 {
        u32::from_ne_bytes(self.0[142..146].try_into().unwrap())
    }
    pub fn set_sackdelay(&mut self, val: u32) {
        self.0[142..146].copy_from_slice(&val.to_ne_bytes());
    }
    pub fn flags(&self) -> u32 {
        u32::from_ne_bytes(self.0[146..150].try_into().unwrap())
    }
    pub fn set_flags(&mut self, val: u32) {
        self.0[146..150].copy_from_slice(&val.to_ne_bytes());
    }
}

/// `struct sctp_paddrinfo` -- `SCTP_GET_PEER_ADDR_INFO`.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SctpPaddrInfo {
    pub assoc_id: i32,
    pub address: [u8; 128],
    pub state: i32,
    pub cwnd: u32,
    pub srtt: u32,
    pub rto: u32,
    pub mtu: u32,
}
unsafe impl Pod for SctpPaddrInfo {}
const _: () = assert!(size_of::<SctpPaddrInfo>() == 152);

impl Default for SctpPaddrInfo {
    fn default() -> Self {
        Self {
            assoc_id: 0,
            address: [0u8; 128],
            state: 0,
            cwnd: 0,
            srtt: 0,
            rto: 0,
            mtu: 0,
        }
    }
}

/// `struct sctp_status` -- `SCTP_STATUS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SctpStatus {
    pub assoc_id: i32,
    pub state: i32,
    pub rwnd: u32,
    pub unackdata: u16,
    pub penddata: u16,
    pub instrms: u16,
    pub outstrms: u16,
    pub fragmentation_point: u32,
    pub primary: SctpPaddrInfo,
}
unsafe impl Pod for SctpStatus {}
const _: () = assert!(size_of::<SctpStatus>() == 176);

/// `struct sctp_assoc_stats` -- `SCTP_GET_ASSOC_STATS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SctpAssocStats {
    pub assoc_id: i32,
    pub pad: u32,
    pub obs_rto_ipaddr: [u8; 128],
    pub maxrto: u64,
    pub isacks: u64,
    pub osacks: u64,
    pub opackets: u64,
    pub ipackets: u64,
    pub rtxchunks: u64,
    pub outofseqtsns: u64,
    pub idupchunks: u64,
    pub gapcnt: u64,
    pub ouodchunks: u64,
    pub iuodchunks: u64,
    pub oodchunks: u64,
    pub iodchunks: u64,
    pub octrlchunks: u64,
    pub ictrlchunks: u64,
}

unsafe impl Pod for SctpAssocStats {}
const _: () = assert!(size_of::<SctpAssocStats>() == 256);

impl Default for SctpAssocStats {
    fn default() -> Self {
        Self {
            assoc_id: 0,
            pad: 0,
            obs_rto_ipaddr: [0u8; 128],
            maxrto: 0,
            isacks: 0,
            osacks: 0,
            opackets: 0,
            ipackets: 0,
            rtxchunks: 0,
            outofseqtsns: 0,
            idupchunks: 0,
            gapcnt: 0,
            ouodchunks: 0,
            iuodchunks: 0,
            oodchunks: 0,
            iodchunks: 0,
            octrlchunks: 0,
            ictrlchunks: 0,
        }
    }
}

/// `struct sctp_assoc_change`, the association notification body.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AssocChange {
    /// `SCTP_ASSOC_CHANGE`.
    pub sn_type: u16,
    /// Notification flags (unused for this event).
    pub sn_flags: u16,
    /// Total notification length in bytes.
    pub sn_length: u32,
    /// `SCTP_COMM_UP` .. `SCTP_CANT_STR_ASSOC`.
    pub state: u16,
    /// Protocol error code; `0` on success.
    pub error: u16,
    /// Streams the local endpoint may send on.
    pub outbound_streams: u16,
    /// Streams the peer may send on.
    pub inbound_streams: u16,
    /// The association's identifier.
    pub assoc_id: i32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching
// `struct sctp_assoc_change`.
unsafe impl Pod for AssocChange {}

/// `struct sctp_paddr_change`, the peer-address notification body.
///
/// The kernel marks this structure `packed, aligned(4)`. Every field is already
/// naturally aligned at its packed offset (the embedded address begins at 8 and
/// spans 128 bytes), so the byte layout below is identical; `addr` is kept as a
/// byte array rather than `sockaddr_storage` so the mirror does not inherit
/// that type's stricter alignment.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PaddrChange {
    /// `SCTP_PEER_ADDR_CHANGE`.
    pub sn_type: u16,
    /// Notification flags (unused for this event).
    pub sn_flags: u16,
    /// Total notification length in bytes.
    pub sn_length: u32,
    /// The affected peer address, as a `sockaddr_storage` image.
    pub addr: [u8; 128],
    /// `SCTP_ADDR_AVAILABLE` .. `SCTP_ADDR_POTENTIALLY_FAILED`.
    pub state: i32,
    /// Protocol error code.
    pub error: i32,
    /// The association's identifier.
    pub assoc_id: i32,
}

// SAFETY: `#[repr(C)]` aggregate of integers and a byte array matching
// `struct sctp_paddr_change`.
unsafe impl Pod for PaddrChange {}

/// `struct sctp_shutdown_event`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ShutdownEvent {
    /// `SCTP_SHUTDOWN_EVENT`.
    pub sn_type: u16,
    /// Notification flags (unused for this event).
    pub sn_flags: u16,
    /// Total notification length in bytes.
    pub sn_length: u32,
    /// The association shutting down.
    pub assoc_id: i32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching
// `struct sctp_shutdown_event`.
unsafe impl Pod for ShutdownEvent {}

/// `struct sctp_adaptation_event`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AdaptationEvent {
    /// `SCTP_ADAPTATION_INDICATION`.
    pub sn_type: u16,
    /// Notification flags (unused for this event).
    pub sn_flags: u16,
    /// Total notification length in bytes.
    pub sn_length: u32,
    /// The peer's announced adaptation indication.
    pub adaptation_ind: u32,
    /// The association the peer announced it for.
    pub assoc_id: i32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching
// `struct sctp_adaptation_event`.
unsafe impl Pod for AdaptationEvent {}

/// `struct sctp_pdapi_event`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PdapiEvent {
    /// `SCTP_PARTIAL_DELIVERY_EVENT`.
    pub sn_type: u16,
    /// Notification flags (unused for this event).
    pub sn_flags: u16,
    /// Total notification length in bytes.
    pub sn_length: u32,
    /// `SCTP_PARTIAL_DELIVERY_ABORTED`.
    pub indication: u32,
    /// The affected association.
    pub assoc_id: i32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching
// `struct sctp_pdapi_event`.
unsafe impl Pod for PdapiEvent {}

/// `struct sctp_remote_error` header (the error causes follow inline).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct RemoteError {
    /// `SCTP_REMOTE_ERROR`.
    pub sn_type: u16,
    /// Notification flags (unused for this event).
    pub sn_flags: u16,
    /// Total notification length in bytes.
    pub sn_length: u32,
    /// The peer's error code, in network byte order.
    pub error: u16,
    /// The affected association.
    pub assoc_id: i32,
}

// SAFETY: `#[repr(C)]` aggregate of integers matching the fixed head of
// `struct sctp_remote_error`.
unsafe impl Pod for RemoteError {}

/// `struct sctp_send_failed` header (the undelivered payload follows inline).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SendFailed {
    /// `SCTP_SEND_FAILED`.
    pub sn_type: u16,
    /// `SCTP_DATA_SENT` (1) when the data reached the wire, `SCTP_DATA_UNSENT`
    /// (0) when it did not.
    pub sn_flags: u16,
    /// Total notification length in bytes.
    pub sn_length: u32,
    /// Protocol error code.
    pub error: u32,
    /// The send parameters the failed message carried.
    pub info: SndRcvInfo,
    /// The affected association.
    pub assoc_id: i32,
}

// SAFETY: `#[repr(C)]` aggregate of integers and a nested `Pod` matching the
// fixed head of `struct sctp_send_failed`.
unsafe impl Pod for SendFailed {}

// ---------------------------------------------------------------------------
// Typed socket options
// ---------------------------------------------------------------------------

/// Write one POD option value with `setsockopt(2)`.
///
/// # Errors
///
/// Propagates the kernel's error for the `(level, name)` pair, notably
/// `EINVAL` for an out-of-range field and `ENOTCONN` for an option that needs a
/// live association.
pub fn set_opt<T: Pod>(fd: impl AsFd, name: i32, value: &T) -> io::Result<()> {
    crate::raw_sockopt::raw_setsockopt(fd, IPPROTO_SCTP, name, as_bytes(value))
}

/// Read one POD option value with `getsockopt(2)`.
///
/// # Errors
///
/// Propagates the kernel's error, or reports `EINVAL` when the kernel returned
/// a shorter value than `T` requires.
pub fn get_opt<T: Pod>(fd: impl AsFd, name: i32, request: &T) -> io::Result<T> {
    // Association-scoped options are read by handing the kernel a value whose
    // `assoc_id` selects the association, so the request bytes seed the buffer
    // rather than starting from zero.
    let mut buf = as_bytes(request).to_vec();
    let read = crate::raw_sockopt::raw_getsockopt_into(fd, IPPROTO_SCTP, name, &mut buf)?;
    from_bytes::<T>(&buf[..read]).ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))
}

/// Write a `c_int`-valued SCTP option.
///
/// # Errors
///
/// Propagates the kernel's error for the option name.
pub fn set_int(fd: impl AsFd, name: i32, value: i32) -> io::Result<()> {
    let value: libc::c_int = value;
    set_opt(fd, name, &value)
}

// SAFETY: `c_int` is a plain integer; every bit pattern is a valid value.
unsafe impl Pod for libc::c_int {}

// ---------------------------------------------------------------------------
// Address conversion
// ---------------------------------------------------------------------------

/// Decode a `sockaddr_storage` image into a [`SocketAddr`].
///
/// Returns `None` for a family other than `AF_INET` / `AF_INET6`, which is what
/// an unbound or unavailable address looks like in a notification.
pub fn sockaddr_from_bytes(bytes: &[u8]) -> Option<SocketAddr> {
    if bytes.len() < 2 {
        return None;
    }
    let family = u16::from_ne_bytes([bytes[0], bytes[1]]) as i32;
    if family == libc::AF_INET {
        if bytes.len() < 8 {
            return None;
        }
        let port = u16::from_be_bytes([bytes[2], bytes[3]]);
        let octets: [u8; 4] = bytes[4..8].try_into().ok()?;
        Some(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::from(octets),
            port,
        )))
    } else if family == libc::AF_INET6 {
        if bytes.len() < 28 {
            return None;
        }
        let port = u16::from_be_bytes([bytes[2], bytes[3]]);
        let flowinfo = u32::from_be_bytes(bytes[4..8].try_into().ok()?);
        let octets: [u8; 16] = bytes[8..24].try_into().ok()?;
        let scope_id = u32::from_ne_bytes(bytes[24..28].try_into().ok()?);
        Some(SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::from(octets),
            port,
            flowinfo,
            scope_id,
        )))
    } else {
        None
    }
}

/// Encode a [`SocketAddr`] as a `sockaddr` image plus its true length.
pub fn sockaddr_to_bytes(addr: &SocketAddr) -> ([u8; 128], usize) {
    let mut out = [0u8; 128];
    match addr {
        SocketAddr::V4(v4) => {
            out[0..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
            out[2..4].copy_from_slice(&v4.port().to_be_bytes());
            out[4..8].copy_from_slice(&v4.ip().octets());
            (out, size_of::<libc::sockaddr_in>())
        }
        SocketAddr::V6(v6) => {
            out[0..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
            out[2..4].copy_from_slice(&v6.port().to_be_bytes());
            out[4..8].copy_from_slice(&v6.flowinfo().to_be_bytes());
            out[8..24].copy_from_slice(&v6.ip().octets());
            out[24..28].copy_from_slice(&v6.scope_id().to_ne_bytes());
            (out, size_of::<libc::sockaddr_in6>())
        }
    }
}

// ---------------------------------------------------------------------------
// sendmsg / recvmsg
// ---------------------------------------------------------------------------

/// One message received from an SCTP socket.
pub struct ReceivedMessage {
    /// Payload bytes: user data, or the raw notification image when
    /// [`Self::notification`] is set.
    pub data: Vec<u8>,
    /// The peer that sent the message, when the kernel reported one.
    pub from: Option<SocketAddr>,
    /// The `SCTP_SNDRCV` control message, when the subscription includes it.
    pub info: Option<SndRcvInfo>,
    /// `true` when `MSG_NOTIFICATION` was set: [`Self::data`] is an event.
    pub notification: bool,
}

/// Control-buffer size: one `SCTP_SNDRCV` control message plus slack for any
/// additional control message the kernel chooses to attach.
const CONTROL_BYTES: usize = 256;

/// Receive one SCTP message with its address and `SCTP_SNDRCV` control data.
///
/// `buf` is the caller-owned landing area; the returned payload is an
/// exact-size copy, so the buffer is free again on return.
///
/// # Errors
///
/// Propagates `recvmsg(2)`'s error, including `EAGAIN` on a non-blocking
/// socket with nothing to read (the caller re-arms readiness and retries).
pub fn recv_message(fd: RawFd, buf: &mut [u8]) -> io::Result<ReceivedMessage> {
    let mut address = [0u8; 128];
    let mut control = [0u8; CONTROL_BYTES];
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: buf.len(),
    };
    // SAFETY: `msghdr` is a plain aggregate; zeroing it is the documented way
    // to start from a defined state before filling the fields used below.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_name = address.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_namelen = address.len() as libc::socklen_t;
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = control.len() as _;

    // SAFETY: every pointer in `msg` refers to a stack local that outlives the
    // call, and each length matches its buffer exactly. The kernel only writes
    // within those bounds and updates the `*len` fields to what it wrote.
    let received = unsafe { libc::recvmsg(fd, &mut msg, 0) };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    let received = received as usize;

    let from = if msg.msg_namelen == 0 {
        None
    } else {
        sockaddr_from_bytes(&address[..(msg.msg_namelen as usize).min(address.len())])
    };

    let info = first_sndrcvinfo(&msg, &control);
    Ok(ReceivedMessage {
        data: buf[..received.min(buf.len())].to_vec(),
        from,
        info,
        notification: msg.msg_flags & MSG_NOTIFICATION != 0,
    })
}

/// Find the `SCTP_SNDRCV` control message in a received `msghdr`, if present.
fn first_sndrcvinfo(msg: &libc::msghdr, control: &[u8; CONTROL_BYTES]) -> Option<SndRcvInfo> {
    let controllen = msg.msg_controllen;
    if controllen == 0 || controllen > control.len() {
        return None;
    }
    // SAFETY: `msg` was filled by `recvmsg(2)` above with `msg_control`
    // pointing at `control` and `msg_controllen` clamped to its length, so the
    // CMSG walk stays inside the buffer. `CMSG_FIRSTHDR` / `CMSG_NXTHDR` are
    // the kernel-sanctioned iteration macros for exactly that layout.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(msg);
        while !cmsg.is_null() {
            let header = &*cmsg;
            if header.cmsg_level == IPPROTO_SCTP && header.cmsg_type == SCTP_SNDRCV {
                let data = libc::CMSG_DATA(cmsg);
                let len = header.cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                if len >= size_of::<SndRcvInfo>() {
                    let bytes = std::slice::from_raw_parts(data, size_of::<SndRcvInfo>());
                    return from_bytes::<SndRcvInfo>(bytes);
                }
            }
            cmsg = libc::CMSG_NXTHDR(msg, cmsg);
        }
    }
    None
}

/// Send one SCTP message, optionally to an explicit destination and optionally
/// carrying `SCTP_SNDRCV` send parameters.
///
/// # Errors
///
/// Propagates `sendmsg(2)`'s error, including `EAGAIN` when a non-blocking
/// socket's send buffer is full and `EPIPE` for an unknown association.
pub fn send_message(
    fd: RawFd,
    data: &[u8],
    dest: Option<&SocketAddr>,
    info: Option<&SndRcvInfo>,
) -> io::Result<usize> {
    let (address, address_len) = match dest {
        Some(addr) => {
            let (bytes, len) = sockaddr_to_bytes(addr);
            (bytes, len)
        }
        None => ([0u8; 128], 0),
    };
    let mut address = address;
    let mut control = [0u8; CONTROL_BYTES];
    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    // SAFETY: see `recv_message`; a zeroed `msghdr` is the defined starting
    // state before the used fields are filled in.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    if address_len > 0 {
        msg.msg_name = address.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_namelen = address_len as libc::socklen_t;
    }
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;

    if let Some(info) = info {
        // SAFETY: `control` is `CONTROL_BYTES` long, far more than the single
        // `SCTP_SNDRCV` control message written here, so `CMSG_FIRSTHDR`
        // returns a header wholly inside the buffer and `CMSG_DATA` a payload
        // region of `CMSG_SPACE(size_of::<SndRcvInfo>()) - CMSG_LEN(0)` bytes.
        unsafe {
            msg.msg_control = control.as_mut_ptr().cast::<libc::c_void>();
            msg.msg_controllen = libc::CMSG_SPACE(size_of::<SndRcvInfo>() as u32) as _;
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = IPPROTO_SCTP;
            (*cmsg).cmsg_type = SCTP_SNDRCV;
            (*cmsg).cmsg_len = libc::CMSG_LEN(size_of::<SndRcvInfo>() as u32) as _;
            std::ptr::copy_nonoverlapping(
                as_bytes(info).as_ptr(),
                libc::CMSG_DATA(cmsg),
                size_of::<SndRcvInfo>(),
            );
        }
    }

    // SAFETY: every pointer in `msg` refers to a stack local that outlives the
    // call, with lengths matching their buffers. `sendmsg(2)` only reads.
    let sent = unsafe { libc::sendmsg(fd, &msg, 0) };
    if sent < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(sent as usize)
    }
}

/// The raw descriptor behind any `AsFd`, for the `msghdr` calls above.
pub fn raw_fd(fd: impl AsFd) -> RawFd {
    fd.as_fd().as_raw_fd()
}

// ---------------------------------------------------------------------------
// sctp_connectx
// ---------------------------------------------------------------------------

#[repr(C)]
struct SctpConnectx3Param {
    assoc_id: i32,
    addr_num: libc::c_int,
    addrs: *mut libc::c_void,
}

/// Initiate an SCTP association to multiple addresses via `sctp_connectx(3)` ABI.
///
/// Tries `SCTP_SOCKOPT_CONNECTX3` first to obtain the kernel-assigned `assoc_id`,
/// falling back to legacy `SCTP_SOCKOPT_CONNECTX` on `ENOPROTOOPT`.
///
/// # Errors
///
/// Returns `Err(errno)` if the underlying kernel syscall fails.
pub fn sctp_connectx(fd: RawFd, _is_ipv6: bool, addrs: &[(IpAddr, u16)]) -> Result<i32, i32> {
    if addrs.is_empty() {
        return Err(libc::EINVAL);
    }
    let mut packed = Vec::new();
    for (ip, port) in addrs {
        let (bytes, len) = match ip {
            IpAddr::V4(v4) => sockaddr_to_bytes(&SocketAddr::V4(SocketAddrV4::new(*v4, *port))),
            IpAddr::V6(v6) => {
                sockaddr_to_bytes(&SocketAddr::V6(SocketAddrV6::new(*v6, *port, 0, 0)))
            }
        };
        packed.extend_from_slice(&bytes[..len]);
    }

    let mut param = SctpConnectx3Param {
        assoc_id: 0,
        addr_num: packed.len() as libc::c_int,
        addrs: packed.as_mut_ptr().cast::<libc::c_void>(),
    };
    let mut optlen = size_of::<SctpConnectx3Param>() as libc::socklen_t;

    // SAFETY: `param` points to valid heap buffer `packed` that outlives the call.
    // Length matches `size_of::<SctpConnectx3Param>()`.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            IPPROTO_SCTP,
            SCTP_SOCKOPT_CONNECTX3,
            (&mut param as *mut SctpConnectx3Param).cast::<libc::c_void>(),
            &mut optlen,
        )
    };
    if rc >= 0 {
        return Ok(param.assoc_id);
    }

    let errno = io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EINVAL);
    if errno == libc::EINPROGRESS {
        return Ok(param.assoc_id);
    }

    if errno == libc::ENOPROTOOPT {
        // Fall back to legacy SCTP_SOCKOPT_CONNECTX
        // SAFETY: `packed` is a valid byte slice of packed sockaddr structures.
        let rc = unsafe {
            libc::setsockopt(
                fd,
                IPPROTO_SCTP,
                SCTP_SOCKOPT_CONNECTX,
                packed.as_ptr().cast::<libc::c_void>(),
                packed.len() as libc::socklen_t,
            )
        };
        if rc >= 0 {
            return Ok(0);
        }
        let errno = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EINVAL);
        if errno == libc::EINPROGRESS {
            return Ok(0);
        }
        return Err(errno);
    }

    Err(errno)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sctp_struct_sizes() {
        assert_eq!(size_of::<SctpSetPeerPrim>(), 132);
        assert_eq!(size_of::<SctpPrim>(), 132);
        assert_eq!(size_of::<SctpPaddrParams>(), 156);
        assert_eq!(size_of::<SctpPaddrInfo>(), 152);
        assert_eq!(size_of::<SctpStatus>(), 176);
        assert_eq!(size_of::<SctpAssocStats>(), 256);
    }

    #[test]
    fn sctp_paddr_params_offsets() {
        let mut params = SctpPaddrParams::default();
        params.set_assoc_id(0x12345678);
        assert_eq!(params.assoc_id(), 0x12345678);
        assert_eq!(&params.0[0..4], &0x12345678i32.to_ne_bytes());

        let mut addr = [0u8; 128];
        addr[0] = 2; // AF_INET
        addr[2] = 0x1f; // port
        addr[3] = 0x90;
        params.set_address(&addr);
        assert_eq!(params.address(), &addr);
        assert_eq!(&params.0[4..132], &addr);

        params.set_hbinterval(30000);
        assert_eq!(params.hbinterval(), 30000);
        assert_eq!(&params.0[132..136], &30000u32.to_ne_bytes());

        params.set_pathmaxrxt(5);
        assert_eq!(params.pathmaxrxt(), 5);
        assert_eq!(&params.0[136..138], &5u16.to_ne_bytes());

        params.set_pathmtu(1500);
        assert_eq!(params.pathmtu(), 1500);
        assert_eq!(&params.0[138..142], &1500u32.to_ne_bytes());

        params.set_sackdelay(200);
        assert_eq!(params.sackdelay(), 200);
        assert_eq!(&params.0[142..146], &200u32.to_ne_bytes());

        params.set_flags(0x55);
        assert_eq!(params.flags(), 0x55);
        assert_eq!(&params.0[146..150], &0x55u32.to_ne_bytes());
    }
}
