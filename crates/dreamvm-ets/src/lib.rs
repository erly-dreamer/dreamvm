//! Erlang Term Storage for DREAM.
//!
//! # What this crate is
//!
//! This crate implements VM-scoped ETS tables, ownership and heir behavior,
//! match specifications, snapshot I/O, and the context-bearing BIF dispatch
//! tables consumed by the interpreter. [`EtsRegistry`] is the node-local table
//! directory; it shares live tables as `Arc<Table>`, while each [`Table`]
//! synchronizes its own metadata and storage.
//!
//! Objects cross an explicit ownership boundary. Writes detach terms into
//! table-owned off-heap storage, and object-returning reads copy terms into the
//! caller's current arena. This prevents process collection from invalidating
//! table data and prevents later table mutation from changing an earlier read.
//!
//! `{read_concurrency, true}` selects sharded storage. The
//! `write_concurrency` and `decentralized_counters` options are preserved and
//! reported but do not yet select distinct implementations.
//!
//! # OTP compatibility
//!
//! Table semantics follow the pinned OTP release. The primary sources are:
//!
//! - Top-level dispatch: `erts/emulator/beam/erl_db.c`
//! - Hash backend: `erts/emulator/beam/erl_db_hash.c`
//! - Ordered backend: `erts/emulator/beam/erl_db_tree.c`
//! - Match specifications: `erts/emulator/beam/erl_db_util.c`
//! - User-facing module: `lib/stdlib/src/ets.erl`
//!
//! # Layer
//!
//! Layer 7. The interpreter consumes this crate's dispatch tables; the
//! scheduler owns the registry and invokes [`EtsOwnerExitHook`] when a process
//! exits. This crate does not depend upward on either layer.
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
pub use table::{
    AccessMode, Table, TableOptions, TableType, WriteConcurrency, effective_write_concurrency,
};
