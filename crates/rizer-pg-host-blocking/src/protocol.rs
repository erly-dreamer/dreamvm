//! Protocol constants and notes for the OTP `pg` scope protocol.
//!
//! OTP 23 replaced the old `pg2` module with `pg`. The modern protocol (OTP
//! 23-28) used `gen_server`-backed scopes with `join`, `leave`, `sync`, and
//! `discover` messages exchanged between scope server processes across nodes.
//! OTP 29 replaced the gen_server backend with `data_publisher` (a new
//! generic CRDT-broadcast abstraction).
//!
//! This module documents the wire shapes that a full peer-broadcast
//! implementation would use. The shapes are referenced in the Out-of-scope
//! notes in `docs/crates/rizer-pg-host-blocking.md` and serve as the design
//! anchor for a future peer-broadcast buildout.
//!
//! **None of the peer-broadcast machinery is implemented here.** The
//! `PgHost` in this crate is local-node only; it tracks memberships in
//! in-process data structures and does not communicate with remote pg scope
//! processes. See the scope doc for the engineering reasons and deferred
//! trigger.
//!
//! ## OTP 23-28 wire shapes (gen_server path)
//!
//! A scope server on each node runs as a registered process under the scope
//! atom (e.g. `pg` for the default scope). Peer scope servers discover each
//! other via:
//!
//! - `{discover, FromPid}` -- sent when a new pg scope server comes up or
//!   when it receives a `nodeup` notification. The receiver replies with
//!   `{sync, FromPid, Membership}` where `Membership` is `[{Group, [Pid]}]`.
//! - `{sync, FromPid, Membership}` -- reply to `discover`; full group
//!   snapshot from the sending node. The receiver populates its remote-view
//!   table.
//! - `{join, FromPid, Group, PidOrPids}` -- broadcast when a local process
//!   joins a group. All known peer scope servers receive this message.
//! - `{leave, FromPid, PidOrPids, Groups}` -- broadcast when a local
//!   process leaves groups (or when the scope server detects a monitored
//!   pid has exited without leaving).
//!
//! ## OTP 29+ wire shapes (data_publisher path)
//!
//! OTP 29 replaces the gen_server with `data_publisher`, a generic module
//! for eventually-consistent distributed data. The wire shapes at the
//! `data_publisher` level use versioned `update` messages:
//!
//! - `{update, [{{Group, Add, Remove}}]}` -- diff from a peer node.
//! - `{local_data, Peer, Version, LocalState}` -- full snapshot on connect.
//! - `{discover, Peer, Version}` -- peer discovery probe.
//!
//! Backward compat: OTP 29 `translate_update/3` and
//! `translate_local_data/3` handle version-0 (OTP 23-28) peers by
//! converting old `join`/`leave`/`sync` shapes to the new format.
//!
//! ## Peer-broadcast deferred trigger
//!
//! The peer-broadcast path requires:
//! 1. A registered pid under the scope atom that peer nodes can send to.
//! 2. Handling `nodeup` notifications to initiate discovery with new peers.
//! 3. Processing `discover`, `sync`, `join`, `leave` (OTP 23-28) or the
//!    `data_publisher` envelope (OTP 29+) arriving at the scope pid's mailbox.
//! 4. Maintaining a per-node view of remote memberships.
//! 5. Correctly handling node disconnect (removing all remote memberships
//!    for the disconnected node from the local view).
//!
//! The engineering cost is substantial (state machine, version negotiation,
//! disconnect handling). The trigger for implementing it is a consumer that
//! needs cross-node pg membership from a Rust-side scope server. The
//! local-only surface is sufficient for single-node testing and for Rust
//! processes that query a remote OTP pg scope via `rizer-pg-blocking`.
