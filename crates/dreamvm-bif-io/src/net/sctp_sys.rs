//! Linux SCTP protocol and socket-option numeric constants (`<linux/sctp.h>`).

pub(crate) const IPPROTO_SCTP: i32 = 132;

#[cfg(target_os = "linux")]
pub(crate) const SCTP_RTOINFO: i32 = 0;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_ASSOCINFO: i32 = 1;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_INITMSG: i32 = 2;
pub(crate) const SCTP_NODELAY: i32 = 3;
pub(crate) const SCTP_AUTOCLOSE: i32 = 4;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_SET_PEER_PRIMARY_ADDR: i32 = 5;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_PRIMARY_ADDR: i32 = 6;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_ADAPTATION_LAYER: i32 = 7;
pub(crate) const SCTP_DISABLE_FRAGMENTS: i32 = 8;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_DEFAULT_SEND_PARAM: i32 = 10;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_EVENTS: i32 = 11;
pub(crate) const SCTP_I_WANT_MAPPED_V4_ADDR: i32 = 12;
pub(crate) const SCTP_MAXSEG: i32 = 13;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_STATUS: i32 = 14;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_GET_PEER_ADDR_INFO: i32 = 15;
#[cfg(target_os = "linux")]
pub(crate) const SCTP_GET_ASSOC_STATS: i32 = 112;
