//! Consolidated `dreamvm-cli` `cli_dist_cluster_diff` integration suite.

#[path = "../support/mod.rs"]
pub(crate) mod support;

mod dream_cluster_probe;
mod dream_ct_peer_diff;
mod dream_diameter_peer_session_diff;
mod dream_dist_busy_port_diff;
mod dream_dist_closure_spawn_diff;
mod dream_dist_fun_generation_diff;
mod dream_dist_group_leader_diff;
mod dream_dist_monitor_alias_diff;
mod dream_dist_peer_trap_latency_diff;
mod dream_dist_round_trip_latency_diff;
mod dream_dist_spawn_monitor_nodedown_diff;
mod dream_dist_spawn_opts_diff;
mod dream_dist_spawn_seq_trace_diff;
mod dream_dist_stale_incarnation_diff;
mod dream_epmd_module_resolver_diff;
#[cfg(unix)]
mod dream_erl_call_surface_diff;
mod dream_is_alive_dynamic_node_diff;
mod dream_mnesia_advanced_diff;
mod dream_mnesia_concurrency_diff;
mod dream_mnesia_deep_diff;
mod dream_mnesia_frag_diff;
mod dream_mnesia_ops_diff;
mod dream_monitor_node_dist_diff;
mod dream_monitor_nodes_info_diff;
mod dream_multi_call_badnodes_diff;
mod dream_net_kernel_start_diff;
mod dream_node_introspection_diff;
mod dream_peer_standard_io;
mod dream_pg_demonitor_flush_diff;
mod dream_pid_text_across_nodes_diff;
mod dream_remsh_target_pty;
mod dream_self_node_routing_diff;
mod dream_seq_trace_dist_link_exit_diff;
mod dream_seq_trace_dist_send_reset_diff;
mod dream_set_cookie_dist_diff;
mod dream_sname_node_diff;
mod embedded_epmd;
