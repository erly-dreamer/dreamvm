//! Consolidated `dreamvm-cli` `cli_tools_build` integration suite.

#[path = "../support/mod.rs"]
pub(crate) mod support;

mod dream_build_panic_flags;
#[cfg(unix)]
mod dream_build_producer_signal_cleanup;
mod dream_check_lint;
mod dream_code_coverage_diff;
#[cfg(unix)]
mod dream_common_test_suite_diff;
mod dream_cover_live_run_diff;
mod dream_crashdump_cli;
mod dream_ct_run_oracle;
mod dream_debug_dap_cli;
mod dream_debugger_inspection_diff;
mod dream_dialyzer_live_analysis_diff;
mod dream_dot_erlang_startup_diff;
mod dream_erl_debugger_diff;
mod dream_erl_tar_zip_archive_diff;
mod dream_erlc_compile;
mod dream_escript_flat_body_memory;
mod dream_escript_run;
mod dream_escript_stdout_drain;
mod dream_mcp_triage_cli;
mod dream_observer_backend_osmon_diff;
mod dream_otp_version_discovery_diff;
mod dream_ram_file_tar_diff;
mod dream_rebar3_compile;
#[cfg(unix)]
mod dream_run_project_leaf;
mod dream_snmpc_mib_compile_diff;
mod dream_test_project_cli;
mod dream_test_sim_cli;
mod dream_typer_opaque_diff;
mod dream_xref_live_analysis_diff;
