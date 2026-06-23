//! Node-global process-alias table (`erlang:alias/0,1`, the OTP 24+ alias-ref
//! send target, and the `[alias|Ref]` reply tag).
//!
//! # Why this is node-global, not per-scheduler
//!
//! In BEAM a process alias is a `reference()` that resolves to a single owning
//! process for the whole node. A message sent to an alias ref
//! (`AliasRef ! Msg`, `erlang:send(AliasRef, Msg)`, or the OTP `gen` reply tag
//! `[alias|Ref]`) is delivered to that owner's mailbox regardless of which
//! scheduler thread the sender runs on. The alias->owner mapping is a node-wide
//! structure (`erts/emulator/beam/erl_proc_sig_queue.c` alias handling), exactly
//! like the registered-name table.
//!
//! DREAM runs N scheduler threads, each owning its own [`crate::ProcessTable`].
//! The alias table must NOT be split that way: an alias created by a process
//! homed on scheduler A must resolve from a send running on scheduler B. Unlike a
//! pid (whose home scheduler is encoded in the pid, so `op_send` / exit / link /
//! monitor route cross-scheduler), an alias ref carries no home encoding -- the
//! table itself must be shared so any scheduler can resolve it to the owner pid,
//! then route the message to that pid's home (the chunk-5d cross-scheduler send
//! seam).
//!
//! This is the K-A chunk 5e bug: Elixir's `Task.async` replies to an ALIAS (the
//! `Task` `ref` field is `:erlang.alias(pid)`), so `send(alias, {ref, result})`
//! from a stolen task on a sibling scheduler resolved the alias against the
//! sibling's EMPTY per-scheduler table -> the reply was silently dropped and
//! `Task.await` saw only the monitor `DOWN` -> `(EXIT) normal`, crashing
//! `mix compile`'s parallel protocol consolidation at N>1.
//!
//! The fix mirrors the chunk-5c name registry: one shared
//! [`SharedAliasRegistry`] behind an `Arc<RwLock<_>>`, installed into every
//! sibling `ProcessTable` at construction, exactly as the siblings already share
//! the `Arc<PidGenerator>`, `Arc<AtomTable>`, and the node-global name registry.
//! At N=1 the single table keeps its own registry and behaviour is byte-identical.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use erly_symbols::{Pid as ErlPid, Ref as ErlRef};

/// The shared handle every sibling `ProcessTable` holds. Cloning it is a cheap
/// `Arc::clone`; all clones observe one another's writes under the lock.
pub type SharedAliasRegistry = Arc<RwLock<AliasRegistry>>;

/// Create a fresh, empty shared alias registry.
///
/// `ProcessTable::new` / `with_arc_pid_gen` each call this for a standalone
/// table; `Scheduler::new_sibling` instead clones the primary's handle so all
/// N tables share one node-global alias table.
pub fn new_shared() -> SharedAliasRegistry {
    Arc::new(RwLock::new(AliasRegistry::default()))
}

/// The node-global alias table: alias `ErlRef` -> owning `ErlPid`.
#[derive(Debug, Default)]
pub struct AliasRegistry {
    alias_to_owner: HashMap<ErlRef, ErlPid>,
}

impl AliasRegistry {
    /// Record `alias` -> `owner`. A re-insert of the same alias overwrites
    /// (BEAM's `erlang:alias/0` mints a fresh ref each call, so collisions do not
    /// occur in practice; overwrite keeps the op total).
    pub fn insert(&mut self, alias: ErlRef, owner: ErlPid) {
        self.alias_to_owner.insert(alias, owner);
    }

    /// Resolve an alias ref to its owner pid, if live.
    pub fn get(&self, alias: &ErlRef) -> Option<ErlPid> {
        self.alias_to_owner.get(alias).cloned()
    }

    /// Remove a single alias (`erlang:unalias/1` or demonitor-with-flush).
    /// Returns the owner it was bound to, if present.
    pub fn remove(&mut self, alias: &ErlRef) -> Option<ErlPid> {
        self.alias_to_owner.remove(alias)
    }

    /// Drop every alias owned by `owner` (process-exit / halt cleanup). Mirrors
    /// the per-table `alias_table.retain(|_, o| o != pid)` sweep.
    pub fn remove_owned_by(&mut self, owner: &ErlPid) {
        self.alias_to_owner.retain(|_alias, o| o != owner);
    }

    /// Number of live aliases (test/introspection helper).
    pub fn len(&self) -> usize {
        self.alias_to_owner.len()
    }

    /// Whether the table holds no aliases.
    pub fn is_empty(&self) -> bool {
        self.alias_to_owner.is_empty()
    }
}
