//! `dreamvm-ets` -- Erlang Term Storage for DREAM.
//!
//! # What this crate is
//!
//! DREAM's implementation of ETS: an in-memory database of `Term`-keyed tables
//! scoped to the VM node. Provides the four OTP logical table types (`set`,
//! `ordered_set`, `bag`, `duplicate_bag`) backed by a `HashMap` for set/bag
//! variants and a `BTreeMap` for `ordered_set`. Each table carries a table-level
//! `RwLock`. Also implements the match-spec compiler and evaluator, the
//! heir/give_away protocol, and owner-exit signaling.
//!
//! # OTP compatibility
//!
//! Table semantics are modelled on OTP's ETS implementation:
//! - Top-level dispatch: `erts/emulator/beam/erl_db.c`
//! - Hash backend: `erts/emulator/beam/erl_db_hash.c`
//! - AVL/Tree backend: `erts/emulator/beam/erl_db_tree.c`
//! - User-facing module: `lib/stdlib/src/ets.erl`
//!
//! # Layer
//!
//! Layer 7. Depends on `dreamvm-process` (layer 6), `dreamvm-term` (layer 4),
//! `dreamvm-error` (layer 5), `dreamvm-bif-traits` (layer 5),
//! `dreamvm-atom-table` (layer 5), and `erly-symbols` (external). See ADR 0001.
//!
//! # v0.4 deferrals
//!
//! - **CATree backend**: requires per-key sharding + lock-free reads; v0.5
//!   optimisation once benchmarks surface contention. Neither `crossbeam-skiplist`
//!   nor `parking_lot` is in workspace deps; the existing `BTreeMap` + RwLock
//!   is correct for v0.4 single-scheduler operation.
//! - **Match-spec compiled-to-native**: v0.5 alongside Cranelift JIT.
//! - **`read_concurrency`/`write_concurrency` sharding**: v0.5 alongside
//!   concurrent scheduler; flags are accepted and stored but have no
//!   structural effect.
//! - **`decentralized_counters`**: counters scoped to multi-scheduler
//!   concurrency; v0.5+.
//! - **`#[bif]` dispatch shims for `ets:*/N` MFAs**: `EtsRegistry` API is
//!   complete; shims in `dreamvm-bif-erlang` land in a coordinated v0.4 chunk.
//!
//! # Scope doc
//!
//! `docs/crates/dreamvm-ets.md`.

#![forbid(unsafe_code)]

mod error;
mod ets_bif_table;
mod match_spec;
mod owner_exit;
mod registry;
mod table;

pub use error::{EtsCause, EtsError};
pub use ets_bif_table::{
    ETS_BIF_REGISTRY, ETS_HO_BIF_REGISTRY, EtsBifEntry, EtsBifFn, EtsBifTable, EtsHoBifEntry,
    EtsHoBifTable, FoldKind,
};
pub use match_spec::{
    MatchEnv, MatchSpec, MatchSpecClause, TraceActions, TraceFlagAction, TraceMatchResult,
    compile_match_spec, compile_match_spec_cached, compile_trace_match_spec, term_to_list,
    vec_to_list,
};
pub use owner_exit::EtsOwnerExitHook;
pub use registry::{EtsRegistry, EtsTableSnapshot, TableId, parse_table_options, resume_ets_fold};
pub use table::{AccessMode, Table, TableOptions, TableType};
