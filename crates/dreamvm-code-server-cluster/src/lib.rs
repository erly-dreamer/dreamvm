#![forbid(unsafe_code)]

//! Coordinate cluster-wide hot code reloads as a two-phase commit (2PC).
//!
//! DREAM's single-node hot reload swaps a new module version into the
//! two-version code registry and drives the `code_change/3` callback chain on
//! affected processes. This crate turns that per-node atomic swap into a
//! cluster-wide eventual one, so every node commits the same version rather
//! than one node drifting ahead.
//!
//! This is `code:load_file`-style reload, not relup or `release_handler`.
//!
//! # Quick start
//!
//! [`ClusterReload`] is a pure state machine: feed it events, execute the
//! actions it returns. One instance plays exactly one role per update; this
//! example coordinates.
//!
//! ```
//! use dreamvm_code_server_cluster::{
//!     ClusterReload, ClusterReloadAction, ClusterReloadConfig, ClusterReloadMsg,
//! };
//!
//! let mut coord = ClusterReload::new("a@host", ClusterReloadConfig::default());
//! // `.beam` bytes would go here; the coordinator does not decode them.
//! let bytecode = vec![1, 2, 3];
//! let actions = coord
//!     .submit(1, "my_mod", bytecode, None, vec!["b@host".to_string()])
//!     .unwrap();
//! assert!(matches!(
//!     actions.as_slice(),
//!     [ClusterReloadAction::Broadcast {
//!         msg: ClusterReloadMsg::Prepare { .. }
//!     }]
//! ));
//! ```
//!
//! # Background: OTP hot code loading
//!
//! OTP keeps at most two versions of a module loaded: the current (`curr`) and
//! the prior (`old`). Reloading stages a new version and promotes it once the
//! `old` slot is free; a process running the old generation keeps doing so
//! until its next fully-qualified call. `Module:code_change/3` is the callback
//! that migrates a long-lived process's state across a version change. This
//! crate sequences those per-node steps as one cluster-wide transaction.
//!
//! # The 2PC protocol
//!
//! ```text
//!   Submit -> Validate -> Distribute -> Stage -> 2PC Commit
//!          -> per-process code_change -> Purge
//! ```
//!
//! 1. **Prepare.** The *coordinator* (any node, exactly one per update, which
//!    serialises concurrent updates to the same module) broadcasts a
//!    `{hot_reload_prepare, UpdateId, Module, Bytecode, MigrationFn}` to every
//!    participant. Each participant decodes the bytecode, stages the candidate
//!    (without touching the live registry yet), checks its code slot can accept
//!    the install, and replies
//!    `{hot_reload_prepared, UpdateId, FromNode, ok | {error, Reason}}`.
//! 2. **Commit.** Once the coordinator has collected `ok` from every expected
//!    participant, it broadcasts `{hot_reload_commit, UpdateId}`. Each
//!    participant atomically swaps the staged candidate into the registry
//!    (`dreamvm_code_server::CodeServer::load_module`) and drives
//!    `code_change/3` on the affected gen_server, supervisor, and gen_statem
//!    processes.
//! 3. **Abort.** Any participant `{error, _}` on prepare, or a coordinator or
//!    peer loss (a nodedown signal), triggers a broadcast
//!    `{hot_reload_abort, UpdateId}` and every node rolls back its staging.
//! 4. **Bounded-prepare safety net.** A participant that reported `prepared`
//!    arms a deadline ([`ClusterReloadConfig::prepare_timeout`], default 60 s).
//!    If neither commit nor abort arrives in time, it self-aborts and releases
//!    the slot, so a network partition cannot leave a node stuck holding a
//!    staged candidate forever.
//!
//! # Main entry points
//!
//! - [`ClusterReload`]: the state machine. Construct it with
//!   [`ClusterReload::new`].
//! - Coordinator entry points: [`ClusterReload::submit`] (a forward reload)
//!   and [`ClusterReload::submit_rollback`] (reverse the prior reload).
//! - Both roles: [`ClusterReload::on_message`] (dispatch an inbound decoded
//!   message), [`ClusterReload::on_nodedown`] (the peer-loss abort trigger),
//!   and [`ClusterReload::tick`] (advance the bounded-prepare deadline).
//! - [`ClusterReloadAction`]: the vocabulary of effects the driver executes.
//!   [`ClusterReloadConfig`] tunes the prepare deadline.
//! - [`ClusterReloadMsg`] with [`encode_message`] and [`decode_message`]: the
//!   wire codec to and from source-erased ETF values.
//!
//! A single instance plays exactly one role per update. There is no
//! in-instance loopback: `submit` only broadcasts the prepare, so the
//! coordinator node's own copy is staged and committed by a separate
//! participant instance the driver runs locally and feeds the same messages it
//! sends peers. An empty `expected` set completes the 2PC at submit (it emits
//! the commit alongside the prepare), since there is no reply to wait on.
//!
//! # Related crates
//!
//! - [`dreamvm_code_server`]: the two-version registry the driver commits into
//!   ([`CodeServer`](dreamvm_code_server::CodeServer), `load_module`,
//!   `rollback_to_old`, `can_load`).
//! - `dreamvm-loader`: `parse_beam`, used at prepare time to validate the
//!   candidate bytecode before it is staged.
//! - `dreamvm-node`: owns the broadcast and directed-send transport and the
//!   nodedown signal the driver maps actions onto. The cluster-server driver
//!   loop that wires this state machine onto a live cluster lives there.
//!
//! # Runtime stance
//!
//! Pure sans-io: no async, no I/O, no sockets. [`ClusterReload`] performs no
//! work outside its own state; the one exception is prepare-side validation,
//! which decodes the candidate bytecode (bytes in, parsed module out) so a
//! malformed module is rejected before it is staged. The driver that owns the
//! node transport and the code registry is the I/O boundary.
//!
//! One update at a time: the 2PC serialises, matching OTP's purger. Rollback is
//! a second 2PC (a fresh update id) that re-promotes the prior generation
//! rather than redistributing bytecode. A rollback whose target node has no
//! prior generation to revert to fails loud: the participant emits
//! [`ClusterReloadAction::ReverseMigrationFailed`] and votes error, aborting
//! the whole rollback instead of leaving the cluster half-rolled-back.

pub mod codec;
pub mod core_cluster_reload;
pub mod machine;

pub use codec::{
    CODE_SERVER_CLUSTER_NAME, ClusterReloadMsg, MsgDecodeError, MsgEncodeError, PrepareResult,
    decode_message, encode_message,
};
// `MsgEncodeError` hands the caller an `AtomTableError`; re-export it so the
// variant can be matched without adding `dreamvm-atom-table` as a direct
// dependency.
pub use dreamvm_atom_table::AtomTableError;
pub use machine::{
    ClusterReload, ClusterReloadAction, ClusterReloadConfig, ClusterReloadError,
    CodeChangeDirection, Role, SlotStatus, UpdateId,
};
