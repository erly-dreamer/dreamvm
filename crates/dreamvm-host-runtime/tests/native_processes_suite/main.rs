//! Consolidated `dreamvm-host-runtime` native-processes integration suite.

#![cfg(feature = "runtime-base")]

mod async_effect_cancellation;
#[cfg(feature = "tokio")]
mod async_service_init;
#[cfg(feature = "tokio")]
mod async_tokio_context;
mod core_polyglot_homes_and_hosts;
mod duration_max;
mod environment_config;
#[cfg(feature = "fiber")]
mod native_home_semantics;
mod node_dest;
mod process_effects;
mod raw_gen_server_native;
mod registered_before_start;
mod service_context_effects;
mod supervisor_dynamic_children;
mod supervisor_group_temporary;
mod supervisor_restart_limits;
mod supervisor_same_shard;
mod timeouts_never_fire_early;
mod typed_hibernation;
#[cfg(feature = "tokio")]
mod typed_init_timeout;
mod with_process;
