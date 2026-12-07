//! Native `prim_file`, `erl_prim_loader`, and `file` operations on
//! `dreamvm-core-bif`.

#[cfg(unix)]
mod adopt_fd;
pub mod core_file;
mod encoding;
mod errno;
pub(crate) mod fs_ops;
pub(crate) mod posix;
mod utf8_compose;

#[cfg(unix)]
pub use adopt_fd::{adopt_descriptor, is_inherited_descriptor};
pub use core_file::*;
pub use encoding::{
    FilenameWarningMode, NativeNameEncoding, set_filename_warning_mode, set_native_name_encoding,
};
