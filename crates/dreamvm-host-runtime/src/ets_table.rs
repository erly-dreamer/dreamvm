//! v0.8 C6: a typed table handle over the bare-Term ETS registry.
//!
//! `dreamvm-ets` stores raw `Term` objects; this facade composes it with the
//! codec so a native author reads and writes typed rows: encode keys/values in,
//! decode them out. Each row is modelled as the 2-tuple `{Key, Value}`, keyed on
//! the first element (keypos 1) -- the honest typed shape; richer object tuples
//! stay the raw registry's domain.
//!
//! The `EtsRegistry` handle (`Arc<RwLock<EtsRegistry>>`) comes from the runtime
//! that owns it (the scheduler): this facade is a typed lens, not the registry's
//! owner.

use std::marker::PhantomData;
use std::sync::{Arc, RwLock};

use dreamvm_ets::{EtsError, EtsRegistry, TableId, TableOptions};
use dreamvm_nif::{ConvError, Decode, Encode, EncodeExt, TermRef};
use dreamvm_term::Term;
use erly_symbols::{Atom, Pid as ErlPid};

/// Why a typed table operation did not succeed.
#[derive(Debug)]
pub enum TypedTableError {
    /// The underlying ETS operation failed (no such table, access denied, bad
    /// key position, ...).
    Ets(EtsError),
    /// A stored row did not decode into this handle's `(K, V)` types -- a
    /// mismatch between what was inserted and what this typed view expects.
    Decode(ConvError),
}

impl From<EtsError> for TypedTableError {
    fn from(e: EtsError) -> Self {
        TypedTableError::Ets(e)
    }
}

impl std::fmt::Display for TypedTableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TypedTableError::Ets(e) => write!(f, "ets error: {e:?}"),
            TypedTableError::Decode(e) => write!(f, "typed ETS row decode failed: {e}"),
        }
    }
}

impl std::error::Error for TypedTableError {}

/// A typed view over one ETS table: `{Key, Value}` rows, encoded in and decoded
/// out over the codec.
///
/// ## Ownership is NOT hidden
///
/// An ETS table is owned by a PROCESS, not by this handle. The table lives and
/// dies with its `owner`: when the owner exits, the table is destroyed -- or
/// transferred to a heir, if [`TableOptions`] set one -- by the scheduler's
/// owner-down sweep, and this handle then resolves `Err(Ets(NoSuchTable))`.
/// Dropping the handle does NOT delete the table (exactly as an Erlang tid going
/// out of scope does not), and holding a handle does NOT keep a dead owner's
/// table alive. The facade surfaces this rather than papering over it: a
/// `TypedTable` is a typed lens on registry state the owner process controls.
pub struct TypedTable<K, V> {
    registry: Arc<RwLock<EtsRegistry>>,
    tid: TableId,
    owner: ErlPid,
    _marker: PhantomData<fn(K, V)>,
}

impl<K, V> TypedTable<K, V>
where
    K: Encode + Decode,
    V: Encode + Decode,
{
    /// Open (create) a table named `name`, owned by `owner`. `opts` carries the
    /// OTP table options (type `set`/`bag`/`ordered_set`, access, keypos, heir,
    /// ...); [`TableOptions::default`] is a protected `set`. The table's life is
    /// tied to `owner` (see the type docs).
    pub fn open(
        registry: Arc<RwLock<EtsRegistry>>,
        name: &str,
        opts: TableOptions,
        owner: ErlPid,
    ) -> Result<Self, TypedTableError> {
        let name_term = Term::atom(Atom::from_utf8(name.as_bytes()).map_err(|_| EtsError::BadArg)?);
        let tid = registry
            .write()
            .expect("ets registry lock poisoned")
            .new_table(name_term, opts, owner.clone())?;
        Ok(Self {
            registry,
            tid,
            owner,
            _marker: PhantomData,
        })
    }

    /// Wrap an EXISTING table by id (opened elsewhere, or by BEAM code), reading
    /// and writing as `owner` for the access checks.
    pub fn attach(registry: Arc<RwLock<EtsRegistry>>, tid: TableId, owner: ErlPid) -> Self {
        Self {
            registry,
            tid,
            owner,
            _marker: PhantomData,
        }
    }

    /// The owning process. The table dies when THIS process exits (type docs).
    pub fn owner(&self) -> &ErlPid {
        &self.owner
    }

    /// The raw table id (the registry key / BEAM-visible tid).
    pub fn id(&self) -> TableId {
        self.tid
    }

    /// Insert `{key, value}` (OTP `ets:insert/2`). For a `set` this overwrites a
    /// same-key row; for a `bag`/`duplicate_bag` it adds one.
    pub fn insert(&self, key: K, value: V) -> Result<(), TypedTableError> {
        let object = Term::tuple(vec![key.to_term(), value.to_term()]);
        self.registry
            .read()
            .expect("ets registry lock poisoned")
            .insert(&self.tid.to_term(), &self.owner, object)?;
        Ok(())
    }

    /// Look up every value stored under `key` (OTP `ets:lookup/2`, projecting the
    /// value element). A `set` returns 0 or 1; a `bag`/`duplicate_bag` may return
    /// several, in insertion order.
    pub fn lookup(&self, key: K) -> Result<Vec<V>, TypedTableError> {
        let list = self
            .registry
            .read()
            .expect("ets registry lock poisoned")
            .lookup(&self.tid.to_term(), &self.owner, key.to_term())?;
        Ok(decode_rows::<K, V>(&list)?
            .into_iter()
            .map(|(_, v)| v)
            .collect())
    }

    /// Delete every row under `key` (OTP `ets:delete/2`).
    pub fn delete(&self, key: K) -> Result<(), TypedTableError> {
        self.registry
            .read()
            .expect("ets registry lock poisoned")
            .delete_key(&self.tid.to_term(), &self.owner, key.to_term())?;
        Ok(())
    }

    /// The number of rows in the table (OTP `ets:info(Tab, size)`) -- the typed
    /// "ets info" read of the E3 introspection twin. O(1): the registry tracks
    /// the row count, no walk.
    pub fn size(&self) -> Result<usize, TypedTableError> {
        let item = self
            .registry
            .read()
            .expect("ets registry lock poisoned")
            .info_item(&self.tid.to_term(), &self.owner, "size")?;
        TermRef::new(&item)
            .decode::<usize>()
            .map_err(TypedTableError::Decode)
    }

    /// The table's memory footprint in words (OTP `ets:info(Tab, memory)`) --
    /// the VM-tracked ETS memory, honestly the same number `ets:info` reports.
    pub fn memory_words(&self) -> Result<usize, TypedTableError> {
        let item = self
            .registry
            .read()
            .expect("ets registry lock poisoned")
            .info_item(&self.tid.to_term(), &self.owner, "memory")?;
        TermRef::new(&item)
            .decode::<usize>()
            .map_err(TypedTableError::Decode)
    }

    /// Decode-then-filter select: walk the table, decode each `{Key, Value}` row,
    /// and keep the rows `predicate` accepts (OTP `ets:select/2`'s typed analog).
    ///
    /// COST, stated honestly: this is an O(n) full-table walk that DECODES every
    /// row before filtering -- there is NO match-spec pushdown. A typed
    /// match-spec builder (translating a Rust predicate into the registry's
    /// match-spec AST, so the scan filters bare terms and only decodes the hits)
    /// is a future increment; until it lands, prefer [`Self::lookup`] for keyed
    /// access and reserve `select_where` for genuine scans over bounded tables.
    pub fn select_where(
        &self,
        predicate: impl Fn(&K, &V) -> bool,
    ) -> Result<Vec<(K, V)>, TypedTableError> {
        let list = self
            .registry
            .read()
            .expect("ets registry lock poisoned")
            .tab2list(&self.tid.to_term(), &self.owner)?;
        Ok(decode_rows::<K, V>(&list)?
            .into_iter()
            .filter(|(k, v)| predicate(k, v))
            .collect())
    }
}

/// Decode a registry object list (`[{Key, Value}, ...]`) into typed rows.
fn decode_rows<K: Decode, V: Decode>(list: &Term) -> Result<Vec<(K, V)>, TypedTableError> {
    TermRef::new(list)
        .decode::<Vec<(K, V)>>()
        .map_err(TypedTableError::Decode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_ets::EtsRegistry;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use std::sync::Arc;

    fn registry() -> Arc<RwLock<EtsRegistry>> {
        Arc::new(RwLock::new(EtsRegistry::new()))
    }

    // A process table only to mint real pids (owners); ETS keys ownership on the
    // ErlPid, so any real pid stands in for a native-tier process's identity.
    fn owner() -> (ProcessTable, ErlPid) {
        let atom_table = Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut pt = ProcessTable::new(atom_table);
        let pid = pt.spawn(SpawnOpts::default());
        (pt, pid)
    }

    #[test]
    fn insert_lookup_round_trips_typed_rows() {
        let (_pt, pid) = owner();
        let table: TypedTable<u32, String> =
            TypedTable::open(registry(), "config", TableOptions::default(), pid).unwrap();
        table.insert(1, "one".to_owned()).unwrap();
        table.insert(2, "two".to_owned()).unwrap();
        assert_eq!(table.lookup(1).unwrap(), vec!["one".to_owned()]);
        assert_eq!(table.lookup(2).unwrap(), vec!["two".to_owned()]);
        assert!(table.lookup(3).unwrap().is_empty(), "absent key -> no rows");
    }

    #[test]
    fn set_overwrites_a_same_key_row() {
        let (_pt, pid) = owner();
        let table: TypedTable<u32, u32> =
            TypedTable::open(registry(), "counters", TableOptions::default(), pid).unwrap();
        table.insert(7, 1).unwrap();
        table.insert(7, 99).unwrap();
        assert_eq!(table.lookup(7).unwrap(), vec![99], "a set overwrites");
    }

    #[test]
    fn delete_removes_the_row() {
        let (_pt, pid) = owner();
        let table: TypedTable<u32, String> =
            TypedTable::open(registry(), "t", TableOptions::default(), pid).unwrap();
        table.insert(1, "a".to_owned()).unwrap();
        table.delete(1).unwrap();
        assert!(table.lookup(1).unwrap().is_empty());
    }

    #[test]
    fn select_where_decode_then_filters() {
        let (_pt, pid) = owner();
        let table: TypedTable<u32, u32> =
            TypedTable::open(registry(), "scores", TableOptions::default(), pid).unwrap();
        for (k, v) in [(1, 10), (2, 40), (3, 25), (4, 90)] {
            table.insert(k, v).unwrap();
        }
        let mut high = table.select_where(|_, v| *v >= 30).unwrap();
        high.sort();
        assert_eq!(high, vec![(2, 40), (4, 90)]);
    }

    #[test]
    fn a_wrong_typed_row_is_a_decode_error_not_a_panic() {
        // Insert as <u32, u32>, then read the same table through a <u32, String>
        // view: the value element decodes String from an integer and fails.
        let (_pt, pid) = owner();
        let reg = registry();
        let ints: TypedTable<u32, u32> =
            TypedTable::open(reg.clone(), "mixed", TableOptions::default(), pid.clone()).unwrap();
        ints.insert(1, 42).unwrap();
        let strs: TypedTable<u32, String> = TypedTable::attach(reg, ints.id(), pid);
        assert!(matches!(strs.lookup(1), Err(TypedTableError::Decode(_))));
    }

    #[test]
    fn owner_exit_sweeps_a_native_pids_table() {
        // The owner-down sweep is keyed on ErlPid, so it covers a native-tier
        // process's tables identically: create a table owned by `pid`, then run
        // the same `handle_owner_exit` the scheduler runs on that pid's exit and
        // assert the table is gone.
        let (_pt, pid) = owner();
        let reg = registry();
        let table: TypedTable<u32, u32> =
            TypedTable::open(reg.clone(), "owned", TableOptions::default(), pid.clone()).unwrap();
        table.insert(1, 1).unwrap();

        let transfers = reg.write().unwrap().handle_owner_exit(&pid);
        assert!(
            transfers.is_empty(),
            "no heir was set, so the table is destroyed (no ETS-TRANSFER)"
        );
        // The handle now resolves to no-such-table -- the owner's exit reaped it.
        assert!(matches!(
            table.lookup(1),
            Err(TypedTableError::Ets(EtsError::NoSuchTable))
        ));
    }
}
