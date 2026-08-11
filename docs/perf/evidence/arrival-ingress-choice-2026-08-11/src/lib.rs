#![forbid(unsafe_code)]

//! Safe external evidence model for the ArrivalIngress physical choice.
//!
//! This crate is not a production dependency. Its 32-byte payload models only
//! the queue slot occupied by `dreamvm_process::StagedEntry`. It deliberately
//! excludes term detachment, allocation, destruction, inbox folding, and I/O
//! interception. Those operations are common to both candidates and are not
//! evidence about the ingress control representation.

pub mod candidate_a;
pub mod candidate_b;
pub mod common;
#[doc(hidden)]
pub mod sync;

const _: [(); 32] = [(); std::mem::size_of::<dreamvm_process::StagedEntry>()];
const _: [(); 8] = [(); std::mem::align_of::<dreamvm_process::StagedEntry>()];

const _: [(); 32] = [(); std::mem::size_of::<common::Payload>()];
const _: [(); 8] = [(); std::mem::align_of::<common::Payload>()];
