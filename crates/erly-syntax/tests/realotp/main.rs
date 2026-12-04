#![allow(missing_docs)]
#![allow(dead_code)]

#[cfg(feature = "erlang")]
mod common;
#[cfg(feature = "erlang")]
mod core_erlang_common;

#[cfg(feature = "erlang")]
mod core_erlang_round_trip_realotp;
// The two suites below wait on the probe children through
// dreamvm-test-toolchain's process-group runner, which is Unix-only.
#[cfg(all(feature = "erlang", unix))]
mod erl_ast_proptest_round_trip;
#[cfg(feature = "erlang")]
mod erl_ast_round_trip_realotp;
#[cfg(all(feature = "erlang", unix))]
mod erl_rewrite_realfixture;
