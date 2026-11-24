//! Native jiffy-compatible JSON encoding and decoding (`jiffy:encode/1,2`
//! and `jiffy:decode/1,2`).

#![forbid(unsafe_code)]

#[doc(hidden)]
pub mod core_bifs;
mod parser;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;
