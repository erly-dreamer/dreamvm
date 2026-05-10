//! Per-section typed parsers for crash dump sections.

pub mod allocator;
pub mod atoms;
pub mod binary;
pub mod distribution;
pub mod ets;
pub mod fun;
pub mod header;
pub mod loaded_modules;
pub mod memory;
pub mod persistent_terms;
pub mod pid_port;
pub mod ports;
pub mod proc_dictionary;
pub mod proc_heap;
pub mod proc_messages;
pub mod proc_stack;
pub mod processes;
pub mod scheduler;
pub mod term;
pub mod timer;
