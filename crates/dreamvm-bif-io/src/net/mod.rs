//! Native host for DREAM's networking BIFs: `prim_socket`, `prim_net`, `inet`,
//! `gen_tcp`, and `gen_udp` on `dreamvm-core-bif`.

pub mod core_inet;
pub mod inet_drv_ctl;
mod net_nif;
pub(crate) mod raw_sockopt;
#[cfg(feature = "ports")]
pub(crate) use raw_sockopt::duplicate_descriptor;
pub use raw_sockopt::{
    ControlledDatagram, in_network_namespace, peer_name, raw_getsockopt_into, raw_setsockopt,
    recv_datagram_with_controls, send_datagram_with_controls, socket_name,
};
mod resolve;
mod sctp_sys;
mod socket_ioctl;
mod socket_nif;

pub use core_inet::*;
pub use resolve::{ResolverIdentity, resolver_identity};
