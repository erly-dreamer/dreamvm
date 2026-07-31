//! Oracle generation: drives canonical implementations against
//! curated input sets and writes the committed oracle files.
//!
//! Per-language probe sources
//! (`oracles/<crate>/probe.erl`, `probe.exs`, etc.) and curated
//! input lists (`oracles/<crate>/inputs.toml`) live alongside this
//! module so each language's logic stays in its own file.
//!
//! ## Structure
//!
//! Three things are genuinely shared across every oracle:
//! generic input-TOML loading, probe-process orchestration
//! (spawn + pipe stdin + collect stdout + check exit), and
//! oracle-file writing (provenance header + serde TOML body +
//! mkdir + write). Those live in `shared`. Each oracle module
//! then has its own input schema, output schema, per-line parser,
//! and provenance text -- the bits that genuinely differ.

pub mod cache;
pub mod shared;

mod app_resource;
mod app_runtime;
mod appup;
mod atom;
mod beam_disasm;
mod beam_format;
mod behaviours;
mod boot_script;
mod cluster_ets;
mod cluster_mutate;
mod code;
mod companion_beams;
mod cookie;
mod core_erlang;
mod cover;
mod cprof;
mod crashdump;
mod dets;
mod disk_log;
mod edoc;
mod ei_print;
mod ei_term;
mod elixir_dbgi;
mod elixir_module;
mod elixir_spec;
mod epmd;
mod eprof;
mod erl_ast;
mod erl_term;
mod erldist;
mod erldist_canon;
mod etf;
mod etf_term_order;
mod ets_snapshot;
mod exdoc;
mod file;
mod fprof;
mod gleam_cache;
mod gleam_module;
mod global;
mod identity_order;
mod instrument;
mod io_lib;
mod mnesia;
mod msacc;
mod net_kernel;
mod persistent_term;
mod pg;
mod pg_host;
mod port_info;
mod process_info;
mod project_lock;
mod relup;
mod rpc;
mod spec;
mod supervisor;
mod sys;
mod system_info;
mod trace_events;
mod ttb;
mod types_stdlib;
mod vm_args;

pub use app_resource::*;
pub use app_runtime::*;
pub use appup::*;
pub use atom::*;
pub use beam_disasm::*;
pub use beam_format::*;
pub use behaviours::*;
pub use boot_script::*;
pub use cache::sync_fixture_cache;
pub use cluster_ets::*;
pub use cluster_mutate::*;
pub use code::*;
pub use companion_beams::*;
pub use cookie::*;
pub use core_erlang::*;
pub use cover::*;
pub use cprof::*;
pub use crashdump::*;
pub use dets::*;
pub use disk_log::*;
pub use edoc::*;
pub use ei_print::*;
pub use ei_term::*;
pub use elixir_dbgi::*;
pub use elixir_module::*;
pub use elixir_spec::*;
pub use epmd::*;
pub use eprof::*;
pub use erl_ast::*;
pub use erl_term::*;
pub use erldist::*;
pub use etf::*;
pub use etf_term_order::*;
pub use ets_snapshot::*;
pub use exdoc::*;
pub use file::*;
pub use fprof::*;
pub use gleam_cache::*;
pub use gleam_module::*;
pub use global::*;
pub use identity_order::*;
pub use instrument::*;
pub use io_lib::*;
pub use mnesia::*;
pub use msacc::*;
pub use net_kernel::*;
pub use persistent_term::*;
pub use pg::*;
pub use pg_host::*;
pub use port_info::*;
pub use process_info::*;
pub use project_lock::*;
pub use relup::*;
pub use rpc::*;
pub use spec::*;
pub use supervisor::*;
pub use sys::*;
pub use system_info::*;
pub use trace_events::*;
pub use ttb::*;
pub use types_stdlib::*;
pub use vm_args::*;
