//! Synchronously drive a sans-io [`rizer_rpc::Rpc`] to completion over a
//! blocking [`rizer_erldist::Adapter`].
//!
//! `rizer-rpc` is the sans-io RPC state machine: it encodes envelopes, ingests
//! [`DistEvent`](rizer_erldist::DistEvent)s, and exposes the status of each
//! pending call -- but it does no I/O. A blocking client therefore repeats one
//! loop for every call: poll the adapter, feed events to the `Rpc`, drain and
//! send whatever the `Rpc` queued in reply, and check the pending slot, until
//! the call resolves or the budget runs out. That loop had been copied
//! verbatim into well over a dozen `-live` client crates.
//!
//! This crate is the `rizer-rpc` analogue of the `rizer-erldist` ->
//! `rizer-erldist-blocking` split: the blocking glue between a sans-io state
//! machine and a concrete blocking adapter, living once. [`drive`] is the loop;
//! [`DriveError`] is its typed, adapter-error-preserving failure. Consumers
//! wrap [`drive`] to attach a call label and map [`DriveError`] into their own
//! error type, so each crate keeps its error identity while the loop lives
//! here.
//!
//! Sans-io posture: this crate performs no I/O itself. The blocking happens
//! inside the consumer-supplied [`Adapter`](rizer_erldist::Adapter); `drive`
//! only orchestrates the poll/drain/send sequence.

mod drive;

pub use drive::{DriveError, drive};
