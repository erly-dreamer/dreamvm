#![forbid(unsafe_code)]

//! Safe external evidence for candidate A over Tokio 1.52.3 `Notify`.
//!
//! This crate is not a production dependency or a candidate selector. Its
//! non-Copy payload models only the queue slot occupied by
//! `dreamvm_process::StagedEntry`. Term detachment, mailbox folding,
//! `RunLease`, PID-directory weak tombstones, attachments, and the production
//! L6 to L7 authority join remain outside this evidence.

pub mod candidate_a;
pub mod common;
#[doc(hidden)]
pub mod sync;

const _: [(); 32] = [(); std::mem::size_of::<dreamvm_process::StagedEntry>()];
const _: [(); 8] = [(); std::mem::align_of::<dreamvm_process::StagedEntry>()];

const _: [(); 32] = [(); std::mem::size_of::<common::Payload>()];
const _: [(); 8] = [(); std::mem::align_of::<common::Payload>()];
