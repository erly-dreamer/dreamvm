#![forbid(unsafe_code)]

//! Safe `LISTEN_FDS` and Unix-domain `SCM_RIGHTS` listener descriptor handoff (`ADR 0066`).

pub use dreamvm_host_runtime::dev::{
    ENV_HANDOFF_SOCK, ENV_LISTEN_MAP, ENV_REGISTER_SOCK, take_or_bind_listener,
    take_or_bind_tcp_listener,
};
#[cfg(unix)]
pub use dreamvm_host_runtime::dev::{recv_listener_scm_rights, send_listener_scm_rights};
