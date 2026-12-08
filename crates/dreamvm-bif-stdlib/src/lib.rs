//! **Internal DREAM runtime crate for Erlang standard library built-in functions.**<br>
//! For the public Rust SDK, use [`dreamvm`](https://docs.rs/dreamvm) (`dreamvm = "0.1"`).
//!
//! The VM calls these Rust implementations for operations such as
//! `lists:reverse/1`, `maps:merge/2`, and `binary:split/2`. For large inputs,
//! [`yielding_lists`], [`yielding_maps`], and [`yielding_binary`] divide work
//! across scheduler turns so other processes can run.
//!
//! [`decode_packet`] implements the packet framing used by
//! `erlang:decode_packet/3` and the network driver. The default `asn1` and
//! `json` features also enable native ASN.1 and JSON operations.

#[macro_use]
mod stateless;

#[cfg(feature = "asn1")]
pub mod asn1;
mod checksum;
#[doc(hidden)]
pub mod core_bifs;
/// The `erlang:decode_packet/3` grammar, shared with the inet port driver's framing.
pub mod decode_packet;
mod display_string_ffi;
mod dist_ctrl;
mod dreamvm_info;
mod erts_debug;
mod inet_strict;
#[cfg(feature = "json")]
pub mod json;
pub mod lazy_html;
#[doc(hidden)]
pub mod lists_bifs;
mod local_zone;
#[cfg(unix)]
mod locale_ffi;
#[doc(hidden)]
pub mod maps_bifs;
pub mod oracle_bifs;
mod os_info;
mod prim_buffer;
pub mod prim_tty;
mod prim_tty_caps;
pub mod prim_tty_nif;
mod re;
pub mod stdlib_ext;
mod term_conversions;
mod time_calendar;
pub mod yielding_binary;
pub mod yielding_iodata;
pub mod yielding_lists;
pub mod yielding_maps;
mod zlib_deflate;
mod zlib_inflate;
mod zlib_mod;

pub use dreamvm_core_bif::canonical_bifs::{CANONICAL_BIFS, is_canonical_bif};
pub use oracle_bifs::{ORACLE_STDLIB_BIF_TABLE, ensure_compiled_pattern_serializer_registered};
pub use stdlib_ext::{
    EXT_STDLIB_BIF_TABLE, ExtStdlibBifRegistry, bif_binary_to_integer, bif_binary_to_integer_base,
    bif_binary_to_list, bif_binary_to_list_range, bif_erts_internal_map_next,
    bif_integer_to_binary, bif_integer_to_binary_10, bif_integer_to_list, bif_integer_to_list_10,
    bif_iolist_size, bif_list_to_integer, bif_list_to_integer_base, bif_list_to_tuple,
    bif_lists_append, bif_lists_flatten, bif_maps_from_list, bif_maps_keys, bif_maps_to_list,
    bif_maps_values, bif_tuple_to_list,
};

/// Whether the PCRE2 regular expression engine (`erly-pcre2`) is enabled in this build.
pub const PCRE2_ENABLED: bool = true;

inventory::submit! {
    dreamvm_core_bif::CoreBifTableContribution {
        priority: 0,
        entries: stdlib_ext::EXT_STDLIB_BIF_TABLE,
    }
}

inventory::submit! {
    dreamvm_core_bif::CoreBifTableContribution {
        priority: 1,
        entries: oracle_bifs::ORACLE_STDLIB_BIF_TABLE,
    }
}

fn register_stdlib_hooks() {
    static ONCE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        oracle_bifs::ensure_compiled_pattern_serializer_registered();
        dreamvm_core_bif::register_core_yielding_hooks(dreamvm_core_bif::CoreYieldingHooks {
            is_whole_byte_bitstring: yielding_iodata::is_whole_byte_bitstring,
            list_to_binary: yielding_iodata::list_to_binary,
            lists_reverse: yielding_lists::reverse,
            maps_merge_builds_in_slices: yielding_maps::merge_builds_in_slices,
            maps_merge_start: yielding_maps::Merge::start,
        });
    });
}

/// Link anchor retaining all `dreamvm-bif-stdlib` `CoreBifRegistration`s and hooks
/// in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    register_stdlib_hooks();
    #[allow(unused_mut)]
    let mut total = core_bifs::core_bif_link_anchor()
        + lists_bifs::core_bif_link_anchor()
        + maps_bifs::core_bif_link_anchor()
        + lazy_html::core_bif_link_anchor();
    #[cfg(feature = "asn1")]
    {
        total += asn1::core_bif_link_anchor();
    }
    #[cfg(feature = "json")]
    {
        total += json::core_bif_link_anchor();
    }
    total
}
