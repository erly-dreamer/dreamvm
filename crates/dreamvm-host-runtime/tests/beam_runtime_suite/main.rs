//! Consolidated `dreamvm-host-runtime` BEAM-runtime integration suite.

#![cfg(feature = "beam-std")]

mod application_boot;
mod bif_contract;
mod bounded_eval_and_initial_call;
mod compile_and_load;
mod distribution_seams;
mod dreamvm_native_get_state;
#[cfg(feature = "fiber")]
mod embed_runtime_compile;
#[cfg(feature = "tokio")]
mod eval_cancellation;
mod eval_errors;
mod global_beam_names;
mod host_init;
mod host_load_and_extensions;
mod late_reply;
mod lazy_html_and_linked_supervisor;
mod linked_supervisor_calls;
mod multi_vm_isolation;
mod native_crash_report;
mod native_receive_trace;
mod native_spawn;
mod on_load_failure;
mod otp_services_from_rust;
mod owned_term_eval;
mod pg_beam_membership;
mod port_info_name;
mod raw_gen_server;
mod same_pid_apply;
mod same_pid_apply_lifecycle;
mod same_pid_apply_unread;
mod scheduler_topology;
mod typed_stop;
mod vm_context_isolation;
mod vm_limits;
