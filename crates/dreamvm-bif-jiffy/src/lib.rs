//! Encode and decode JSON through DREAM's native `jiffy` BIF provider.
//!
//! BEAM applications call `jiffy:encode/{1,2}` and `jiffy:decode/{1,2}` with
//! the EJSON values and options supported by jiffy 2.0.1. For example:
//!
//! ```erlang
//! jiffy:decode(jiffy:encode(#{answer => 42}), [return_maps]).
//! ```
//!
//! The `CoreBifRegistration` entries stream JSON directly between process heap
//! terms and UTF-8 bytes without intermediate AST allocation.

#[doc(hidden)]
pub mod core_bifs;
mod parser;

#[doc(hidden)]
pub use core_bifs::*;
