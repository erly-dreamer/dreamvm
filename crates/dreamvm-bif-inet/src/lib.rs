//! Native host for DREAM's networking BIFs: `prim_socket`, `prim_net`, `inet`,
//! `gen_tcp`, and `gen_udp` on `dreamvm-core-bif`.
//!
//! Application code calls standard OTP networking APIs from Erlang, Elixir, or
//! Gleam:
//!
//! ```erlang
//! {ok, Listen} = gen_tcp:listen(0, [binary, {active, false}]),
//! {ok, Addr} = inet:getaddr("localhost", inet).
//! ```
//!
//! [`core_inet`] registers those native leaves in `CoreBifRegistration` backed
//! by `SharedColdResourceTable` handles, nonblocking `socket2` descriptors, and
//! `CoreTrapIoDescriptor` readiness parking (`0x67D`), while
//! [`resolver_identity`] derives the OS hostname and resolver domain in
//! `inet_config:init/0` order for node-name startup.

/// Micro-Core networking BIF registrations and cold socket handles.
pub mod core_inet;
/// Host service and interface requests of the `tcp_inet` and `udp_inet`
/// port drivers.
pub mod inet_drv_ctl;
mod net_nif;
mod raw_sockopt;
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
