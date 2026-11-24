#![allow(missing_docs)]
#![allow(dead_code)]

#[cfg(feature = "erlang")]
mod common;
#[cfg(feature = "erlang")]
mod core_erlang_common;

#[cfg(feature = "erlang")]
mod core_erlang_round_trip_realotp;
#[cfg(feature = "erlang")]
mod erl_ast_proptest_round_trip;
#[cfg(feature = "erlang")]
mod erl_ast_round_trip_realotp;
#[cfg(feature = "erlang")]
mod erl_rewrite_realfixture;
