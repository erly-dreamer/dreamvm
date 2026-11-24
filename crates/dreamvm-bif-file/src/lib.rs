//! Native `prim_file`, `erl_prim_loader`, and `file` operations on
//! `dreamvm-core-bif`.
//!
//! Loaded Erlang code calls the standard OTP `file` and `prim_file` APIs:
//!
//! ```erlang
//! file:read_file("notes.txt").
//! file:list_dir(".").
//! ```
//!
//! `core_file` registers those native leaves in `CoreBifRegistration` backed
//! by `SharedColdResourceTable` handles, `fs_ops`, and `posix`, while
//! `encoding` exposes the per-VM `+fn{l,u,a}{w,i,e}` filename encoding policy.

#![deny(unsafe_code)]

#[cfg(unix)]
mod adopt_fd;
pub mod core_file;
mod encoding;
mod errno;
pub(crate) mod fs_ops;
pub(crate) mod posix;

pub use core_file::*;
pub use encoding::{
    FilenameWarningMode, NativeNameEncoding, set_filename_warning_mode, set_native_name_encoding,
};
