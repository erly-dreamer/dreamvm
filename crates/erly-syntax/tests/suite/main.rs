#![allow(missing_docs)]
#![allow(dead_code)]

#[cfg(feature = "beam-diff")]
mod beam_diff_common;
#[cfg(feature = "beam-diff")]
mod beam_diff_proptest_diff_self_empty;
#[cfg(feature = "beam-diff")]
mod beam_diff_proptest_diff_symmetry;
#[cfg(feature = "beam-diff")]
mod beam_diff_realfixture;

#[cfg(feature = "erlang")]
mod behaviours_discovery;
#[cfg(feature = "erlang")]
mod behaviours_realfixture;
#[cfg(feature = "erlang")]
mod behaviours_surface_extraction;
#[cfg(feature = "erlang")]
mod behaviours_validation;

#[cfg(feature = "erlang")]
mod childspec_realfixture;

#[cfg(feature = "erlang")]
mod core_erlang_oracle;
#[cfg(feature = "erlang")]
mod core_erlang_realfixture;
#[cfg(feature = "erlang")]
mod core_erlang_unit;

mod dialect_depth_cap;
mod dialect_elixir_render;
mod dialect_erlang_render;
mod dialect_from_str;
mod dialect_gleam_render;
#[cfg(feature = "serde")]
mod dialect_serde_roundtrip;

#[cfg(feature = "erlang")]
mod edoc_blocks;
#[cfg(feature = "erlang")]
mod edoc_probe;
#[cfg(feature = "erlang")]
mod edoc_realfixture;
#[cfg(feature = "erlang")]
mod edoc_scanning;
#[cfg(feature = "erlang")]
mod edoc_tag_names;

#[cfg(feature = "elixir")]
mod elixir_dbgi_elixir_dbgi_oracle;
#[cfg(feature = "elixir")]
mod elixir_dbgi_fixture_beam;
#[cfg(feature = "elixir")]
mod elixir_dbgi_unit;

#[cfg(feature = "elixir")]
mod elixir_spec_cross_language_oracle;

#[cfg(feature = "erlang")]
mod erl_ast_erl_ast_oracle;
#[cfg(feature = "erlang")]
mod erl_ast_parse_complex_forms_unit;
#[cfg(feature = "erlang")]
mod erl_ast_parse_errors_unit;
#[cfg(feature = "erlang")]
mod erl_ast_parse_expr_unit;
#[cfg(feature = "erlang")]
mod erl_ast_parse_forms_unit;
#[cfg(feature = "erlang")]
mod erl_ast_parse_type_unit;
#[cfg(feature = "erlang")]
mod erl_ast_printer_unit;
#[cfg(feature = "erlang")]
mod erl_ast_realfixture;

#[cfg(feature = "erlang")]
mod erl_rewrite_fixtures;
#[cfg(feature = "erlang")]
mod erl_rewrite_property;
#[cfg(feature = "erlang")]
mod erl_rewrite_property_rename_fold;
#[cfg(feature = "erlang")]
mod erl_rewrite_unit_desugar;
#[cfg(feature = "erlang")]
mod erl_rewrite_unit_instrument;
#[cfg(feature = "erlang")]
mod erl_rewrite_unit_runner;
#[cfg(feature = "erlang")]
mod erl_rewrite_unit_uninstrument;

#[cfg(feature = "gleam")]
mod gleam_cache_common;
#[cfg(feature = "gleam")]
mod gleam_cache_container_wire_compat;
#[cfg(feature = "gleam")]
mod gleam_cache_fixtures;
#[cfg(feature = "gleam")]
mod gleam_cache_proptest_roundtrip;
#[cfg(feature = "gleam")]
mod gleam_cache_unit;

#[cfg(feature = "erlang")]
mod spec_oracle;
#[cfg(feature = "erlang")]
mod spec_proptest_round_trip;
