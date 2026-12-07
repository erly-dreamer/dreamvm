//! Consolidated `dreamvm-cli` `cli_elixir_gleam_diff` integration suite.

#[path = "../support/mod.rs"]
pub(crate) mod support;

mod dream_elixir_cluster_diff;
mod dream_elixir_concurrency_diff;
mod dream_elixir_dist_flags_diff;
mod dream_elixir_eval_newline_diff;
mod dream_elixir_file_ops_diff;
mod dream_elixir_inspect_algebra_diff;
mod dream_elixir_io_latin1_diff;
mod dream_elixir_launchers;
mod dream_elixir_metaprogramming_diff;
mod dream_elixir_mix_fprof_diff;
mod dream_elixir_mix_project_diff;
mod dream_elixir_protocol_consolidation_diff;
mod dream_elixir_regex_literal_diff;
mod dream_elixir_smoke;
mod dream_elixir_stdlib_diff;
mod dream_elixir_system_cmd_port_opts_diff;
mod dream_elixir_uri_decode_diff;
mod dream_ets_internal_protocol_diff;
mod dream_gleam_application_controller_diff;
mod dream_hex_nif_packages_e2e;
mod dream_iex_prompt_newline_diff;
mod dream_iex_remsh_pty;
mod dream_iex_tab_listing_diff;
mod dream_iex_tab_setopts_diff;
mod dream_mix_release_embedded_boot;
#[cfg(unix)]
mod dream_mix_rust_crates;
mod dream_new_mixed;
mod dream_plug_bandit_diff;
mod dream_plug_crypto_pubsub_diff;
mod dream_run_project_mix;
mod dream_toolchain_29_1_2_deltas_diff;
