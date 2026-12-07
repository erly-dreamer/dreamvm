//! Consolidated `dreamvm-cli` `cli_daemon_config` integration suite.

#[path = "../support/mod.rs"]
pub(crate) mod support;

mod dream_boot_apply_failure_clean_exit;
#[cfg(unix)]
mod dream_boot_contracts_diff;
mod dream_boot_module_set_trace_diff;
mod dream_boot_process_order_diff;
mod dream_break_kill_pty;
#[cfg(unix)]
mod dream_config_sources_diff;
#[cfg(unix)]
mod dream_configfd_launcher_diff;
mod dream_daemon_check;
#[cfg(unix)]
mod dream_embedded_otp_boot;
mod dream_emulator_flag_settings_diff;
#[cfg(unix)]
mod dream_erl_env_flags_diff;
mod dream_erl_eval_noshell;
mod dream_erl_jobcontrol_diff;
mod dream_erl_launcher;
mod dream_export_entry_lifecycle_diff;
mod dream_export_stub_lifecycle_diff;
mod dream_halt_semantics_diff;
mod dream_halt_slogan_diff;
#[cfg(unix)]
mod dream_heart_watchdog_diff;
mod dream_init_status_diff;
mod dream_io_lib_pretty_wrap_diff;
mod dream_jit_tail_loop_exit_signal_diff;
mod dream_ka5_real_ac_boot_diff;
#[cfg(unix)]
mod dream_launch_stream_diff;
#[cfg(unix)]
mod dream_launcher_emu_flags_diff;
mod dream_launcher_help;
mod dream_launcher_symlink_dispatch;
mod dream_max_heap_size_flag_diff;
mod dream_noshell_encoding_diff;
#[cfg(unix)]
mod dream_os_cmd_trap_diff;
#[cfg(unix)]
mod dream_os_signal_diff;
mod dream_port_exit_getifaddrs_diff;
mod dream_port_lifecycle_diff;
mod dream_port_monitor_diff;
mod dream_port_raw_filename_diff;
mod dream_port_trace_lifecycle_diff;
mod dream_portable_hash_diff;
mod dream_prim_tty_init_diff;
mod dream_prim_tty_wcswidth_diff;
mod dream_process_exit_signal_options_diff;
#[cfg(unix)]
mod dream_run_erl_forms_diff;
mod dream_run_halt_status;
mod dream_run_pretty_wrap_diff;
mod dream_sasl_report_supervised_diff;
mod dream_save_pointer_signal_conversion_diff;
mod dream_self_exit_signal_diff;
mod dream_sensitive_flag_diff;
#[cfg(unix)]
mod dream_stdout_epipe_diff;
mod dream_system_flag_surface_diff;
mod dream_uncaught_crash_report_diff;
mod dream_warning_map_flag_diff;
mod support_helpers;
mod support_process;
