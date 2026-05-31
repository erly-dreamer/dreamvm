//! Substrate-generic local `global` name registry.
//!
//! `erly-global-host-core` is the runtime-neutral core of the
//! `erly-global-host` family. It provides [`GlobalHost`] -- a local
//! name-to-pid registry in the style of OTP's `global` module, generic over
//! any [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) -- together with
//! [`GlobalHostError`].
//!
//! BYO-substrate runtimes (DREAM) consume this crate directly. The thin
//! runtime bridges (`erly-global-host-blocking`, `erly-global-host-tokio`)
//! wrap it for `erly-node-blocking` and `erly-node-tokio` consumers.
//!
//! # What this host is
//!
//! `GlobalHost` is a pure registry: it owns no pid, no mailbox, and no
//! per-host state beyond the name -> pid map plus a single `allow_multi_name`
//! flag. The substrate is queried per operation that needs it (liveness
//! gating, local/remote routing, `send` delivery); the host itself holds no
//! substrate reference.
//!
//! # Local-only limitation
//!
//! The full OTP `global` protocol maintains a cluster-wide registry via a
//! distributed lock-set protocol (`new_nodes`, `lock_set`, `async_del_name`,
//! name-collision resolution). This crate is local-node only: remote
//! registrations are not visible, and `register_name` does not advertise to
//! peers. See `docs/crates/erly-global-host-core.md` Out-of-scope for the
//! engineering reasons and deferred trigger.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); **never bound to a concrete Node**.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use error::GlobalHostError;
pub use host::GlobalHost;
