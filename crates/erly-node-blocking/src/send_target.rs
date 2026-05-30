//! Send / link targets.
//!
//! The `SendTarget` and `LinkTarget` value types were lifted into
//! `erly-node-substrate` (ADR 0034, Open Question 1) so a single canonical
//! definition serves the `NodeSubstrate` trait and every implementor. They are
//! re-exported here so existing consumer import paths
//! (`erly_node_blocking::SendTarget`, `erly_node_blocking::LinkTarget`) keep
//! working unchanged.

pub use erly_node_substrate::{LinkTarget, SendTarget};
