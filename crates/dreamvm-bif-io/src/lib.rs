//! Native `prim_file`, `erl_prim_loader`, `file`, `prim_socket`, `prim_net`,
//! `inet`, `gen_tcp`, `gen_udp`, `os_mon`, and Erlang port drivers for DREAM.

#![deny(unsafe_code)]

#[cfg(any(feature = "fs", feature = "net", feature = "ports"))]
mod errno;
#[cfg(feature = "fs")]
pub mod fs;
#[cfg(any(feature = "fs", feature = "ports"))]
mod native_name;
#[cfg(feature = "net")]
pub mod net;
#[cfg(all(unix, feature = "ports"))]
mod new_session;
#[cfg(feature = "os-mon")]
pub mod os_mon;
#[cfg(feature = "ports")]
pub mod port;

#[cfg(feature = "fs")]
pub use fs::{
    FilenameWarningMode, NativeNameEncoding, core_file, set_filename_warning_mode,
    set_native_name_encoding,
};
#[cfg(feature = "net")]
pub use net::{
    ControlledDatagram, ResolverIdentity, core_inet, in_network_namespace, inet_drv_ctl, peer_name,
    raw_getsockopt_into, raw_setsockopt, recv_datagram_with_controls, resolver_identity,
    send_datagram_with_controls, socket_name,
};
#[cfg(feature = "ports")]
pub use port::{
    CodeServerSource, InetHost, InetProto, OsReadFraming, PacketMode, PortMessage,
    PreparedReadStep, RamFilePort, RamFilePrepareError, RamReply, RamReplyHead, TraceFileDriver,
    TraceFileStartError, TraceIpDriver, TraceIpStartError, core_port_host, errno_name,
};

/// Link anchor retaining all enabled `dreamvm-bif-io` `CoreBifRegistration`s.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    #[allow(unused_mut)]
    let mut total = 0usize;
    #[cfg(feature = "fs")]
    {
        total += fs::core_file::core_bif_link_anchor();
    }
    #[cfg(feature = "net")]
    {
        total += net::core_inet::core_bif_link_anchor();
    }
    #[cfg(feature = "os-mon")]
    {
        total += os_mon::core_bif_link_anchor();
    }
    total
}
