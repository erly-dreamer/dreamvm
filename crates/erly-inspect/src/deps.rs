#![allow(clippy::single_component_path_imports)]
//! Centralized external dependency re-imports for `erly-inspect`.
//!
//! Every import from `erly-{erldist*,rpc*,dist-pool*,trace-events,cprof,eprof,fprof,msacc,cover*,instrument,companion-beams,beam-format,erl-ast,erl-rewrite,inet-opts}`
//! flows through this single private facade module so downstream crate merges
//! can rewire imports in one place.

pub(crate) use erly_inet_opts;
pub(crate) use erly_rpc;
pub(crate) use erly_trace_events;

#[cfg(any(
    feature = "blocking",
    feature = "tokio",
    feature = "anchor",
    feature = "cluster"
))]
pub(crate) use erly_erldist;

#[cfg(any(feature = "blocking", feature = "anchor", feature = "cluster"))]
#[allow(unused_imports)]
pub(crate) use erly_erldist_blocking;

#[cfg(any(feature = "blocking", feature = "anchor", feature = "cluster"))]
#[allow(unused_imports)]
pub(crate) use erly_rpc_blocking;

#[cfg(feature = "tokio")]
pub(crate) use erly_erldist_tokio;

#[cfg(feature = "tokio")]
pub(crate) use erly_rpc_tokio;

#[cfg(feature = "cluster")]
pub(crate) use erly_dist_pool_blocking;

#[cfg(feature = "anchor")]
pub(crate) use erly_companion_beams;

#[cfg(any(feature = "blocking", feature = "tokio"))]
pub(crate) use {erly_cprof, erly_eprof, erly_fprof, erly_instrument, erly_msacc};

#[cfg(all(
    feature = "anchor",
    feature = "cluster",
    any(feature = "blocking", feature = "tokio")
))]
pub(crate) use {erly_beam_format, erly_cover_types, erly_erl_ast, erly_erl_rewrite};
