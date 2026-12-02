//! Linux SCTP protocol and socket-option numeric constants (`<linux/sctp.h>`).

pub(crate) const IPPROTO_SCTP: i32 = 132;

#[cfg(all(test, target_os = "linux"))]
pub(crate) const SCTP_RTOINFO: i32 = 0;
pub(crate) const SCTP_NODELAY: i32 = 3;
pub(crate) const SCTP_AUTOCLOSE: i32 = 4;
pub(crate) const SCTP_DISABLE_FRAGMENTS: i32 = 8;
pub(crate) const SCTP_I_WANT_MAPPED_V4_ADDR: i32 = 12;
pub(crate) const SCTP_MAXSEG: i32 = 13;
