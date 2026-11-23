//! Core `erlang`, `erts_internal`, `code`, `os`, `re`, `zlib`, `atomics`, and
//! `prim_buffer` BIF implementations on `dreamvm-core-bif`.
//!
//! Loaded BEAM modules call these built-in functions directly:
//!
//! ```erlang
//! erlang:phash2({hello, 42}).
//! re:run(<<"abc123">>, <<"[0-9]+">>).
//! ```
//!
//! `core_bifs` registers those native leaves in `CoreBifRegistration` backed
//! by `SharedColdResourceTable` handles, while [`prim_tty`] maintains the
//! process-global cooked `termios` save/restore invariant across VM exit paths.

#[macro_use]
mod stateless;

use dreamvm_core_bif::canonical_bifs;
mod checksum;
#[doc(hidden)]
pub mod core_bifs;
/// The `erlang:decode_packet/3` grammar, shared with the inet port driver's framing.
pub mod decode_packet;
mod display_string_ffi;
mod dist_ctrl;
mod dreamvm_info;
mod local_zone;
#[cfg(unix)]
mod locale_ffi;
mod os_info;
mod prim_buffer;
pub mod prim_tty;
mod prim_tty_caps;
pub mod prim_tty_nif;
mod re;
mod term_conversions;
mod time_calendar;
mod zlib_deflate_ffi;
mod zlib_inflate_ffi;
mod zlib_mod;

pub use canonical_bifs::CANONICAL_BIFS;
#[doc(hidden)]
pub use canonical_bifs::is_canonical_bif;
pub use core_bifs::*;

/// Whether the optional bundled PCRE2 C backend (`c-pcre2`) is enabled in this build.
pub const C_PCRE2_ENABLED: bool = cfg!(feature = "c-pcre2");
