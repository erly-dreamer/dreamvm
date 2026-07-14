//! Send / link targets.
//!
//! The `SendTarget` and `LinkTarget` value types live in
//! `erly-node-substrate`, the canonical home shared by the `NodeSubstrate`
//! trait and every implementor. They are re-exported here so consumer import
//! paths (`erly_node_blocking::SendTarget`, `erly_node_blocking::LinkTarget`)
//! keep working.

pub use erly_node_substrate::{LinkTarget, SendTarget};
