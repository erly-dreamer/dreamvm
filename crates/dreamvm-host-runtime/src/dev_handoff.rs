#![forbid(unsafe_code)]

//! Re-exports safe `LISTEN_FDS` and Unix-domain `SCM_RIGHTS` listener handoff from `dreamvm-dev-reload`.

pub use dreamvm_dev_reload::listener_handoff::{
    ENV_HANDOFF_SOCK, ENV_LISTEN_MAP, ENV_REGISTER_SOCK, take_or_bind_listener,
    take_or_bind_tcp_listener,
};
#[cfg(unix)]
pub use dreamvm_dev_reload::listener_handoff::{
    recv_listener_scm_rights, send_listener_scm_rights,
};
