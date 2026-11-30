#![allow(clippy::single_component_path_imports)]
//! Centralized external dependency re-imports for `erly-inspect`.
//!
//! Every import from `erly-{dist,trace,beam,syntax}` flows through this single
//! private facade module so internal submodules remain decoupled from upstream
//! crate boundaries.

pub(crate) use erly_dist::{inet_opts as erly_inet_opts, rpc as erly_rpc};
pub(crate) use erly_trace::events as erly_trace_events;

#[cfg(any(
    feature = "blocking",
    feature = "tokio",
    feature = "anchor",
    feature = "cluster"
))]
pub(crate) use erly_dist as erly_erldist;

#[cfg(any(feature = "blocking", feature = "anchor", feature = "cluster"))]
#[allow(unused_imports)]
pub(crate) use erly_dist::blocking as erly_erldist_blocking;

#[cfg(any(feature = "blocking", feature = "anchor", feature = "cluster"))]
#[allow(unused_imports)]
pub(crate) use erly_dist::blocking::rpc as erly_rpc_blocking;

#[cfg(feature = "tokio")]
pub(crate) use erly_dist::tokio as erly_erldist_tokio;

#[cfg(feature = "tokio")]
pub(crate) use erly_dist::tokio::rpc as erly_rpc_tokio;

#[cfg(feature = "cluster")]
pub(crate) use erly_dist::pool::blocking as erly_dist_pool_blocking;

#[cfg(feature = "anchor")]
pub(crate) use erly_beam::companion as erly_companion_beams;

#[cfg(any(feature = "blocking", feature = "tokio"))]
pub(crate) use erly_trace::{
    cprof as erly_cprof, eprof as erly_eprof, fprof as erly_fprof, instrument as erly_instrument,
    msacc as erly_msacc,
};

#[cfg(feature = "cover")]
pub(crate) use {
    erly_beam as erly_beam_format, erly_syntax::READER_STACK_SIZE,
    erly_syntax::erl_ast as erly_erl_ast, erly_syntax::erl_rewrite as erly_erl_rewrite,
    erly_trace::cover as erly_cover_types,
};
