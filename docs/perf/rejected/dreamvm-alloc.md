# dreamvm-alloc rejected performance changes

Bench: `crates/dreamvm-alloc/benches/allocation.rs`, fixed work per workload,
run as `perf stat -e instructions:u,cycles:u` on the release bench binary.
Single-thread workloads are pinned to one performance core, `threads` to eight.

## Skip the index lock when a shard is empty

- **Idea:** keep a copy of each shard's entry count, written under the lock,
  so frees and resizes of untracked blocks skip the lock and map probe when
  their shard is empty (`src/index.rs`).
- **Verdict:** `slower`.
- **Evidence:** 2026-10-13, hybrid Intel host, 9 interleaved runs against the
  striped-counter build. With empty shards (`host`): cycles -70%, CPU -70%.
  With 4096 tracked blocks live, as in a running VM (`host_busy`): cycles
  +18%, CPU +18%. `tracked`: cycles +2.5%. The count on the mutex's cache line
  made `threads` 27-37% slower; on its own line `threads` was neutral, but
  `host_busy` stayed slower.
- **Source:**

  ```rust
  #[repr(align(128))]
  struct Shard {
      entries: Mutex<Entries>,
      len: PaddedLen, // copy of entries.len(), stored while locked
  }
  #[repr(align(128))]
  struct PaddedLen(AtomicUsize);

  pub(crate) fn remove(&self, address: usize) -> Option<Entry> {
      let shard = self.shard(address);
      if shard.len.0.load(Ordering::Relaxed) == 0 {
          return None; // the block's admission happened before its free
      }
      let mut entries = Self::lock(shard);
      let entry = entries.remove(&address);
      shard.len.0.store(entries.len(), Ordering::Relaxed);
      entry
  }
  // admit: after insert, shard.len.0.store(entries.len(), Relaxed)
  ```

- **Reopen when:** a workload's untracked frees dominate while the index is
  mostly empty, for example a host-heavy process that rarely enters a VM scope.

## Hash each address once with `HashTable`

- **Idea:** compute the address mix once and use it for both shard selection
  and the slot, through hashbrown's `HashTable<Entry>` (entries store their
  address), replacing `HashMap` and the custom `AddressHasher`
  (`src/index.rs`).
- **Verdict:** `slower`.
- **Evidence:** 2026-10-13, 15 interleaved runs. `tracked`: instructions
  -12.4%, cycles +7.1%, CPU +6.5%. `threads`: instructions -13.0%, cycles
  +3.7%, CPU neutral. `host_busy`: instructions -14.4%, cycles neutral.
  Fewer instructions, more time.
- **Source:** `Entries = HashTable<Entry, System>`; `Entry` gains
  `address: usize`; lookups use `find(hash, |e| e.address == address)`,
  removal `find_entry(..).remove()`, insertion `entry(hash, eq, rehash)` with
  `rehash = |e| mix_address(e.address)`; `shard()` returns the hash with the
  guard.
- **Reopen when:** a hashbrown or toolchain upgrade, or a different entry
  layout, changes the cycle cost of the table operations.

## 64 index shards instead of 16

- **Idea:** raise `SHARDS` from 16 to 64 to reduce shard-lock contention.
- **Verdict:** `inconclusive`.
- **Evidence:** 2026-10-13, 7 interleaved runs, before counter striping:
  `threads` cycles -4.6%, CPU -3.5%; `tracked` neutral. Inside the threaded
  workload's run-to-run noise on this host. The shared category counter, not
  the shard locks, was the contention (removing it cut threaded CPU by half).
- **Source:** `const SHARDS: usize = 64;` in `src/index.rs`.
- **Reopen when:** a threaded workload is measured after counter striping and
  shows shard-lock waiting.

## Earlier index layouts

- **Idea:** the index variants tried while the observer was first installed:
  single-hash raw-entry lookup, grouped account retention, dense reusable
  accounting slots, and a flat address table.
- **Verdict:** `superseded`. They targeted an index that also kept a second
  map from origins to accounts, which no longer exists. The single-hash idea
  was re-measured on the current index above. The flat table measured more
  CPU than the index it would have replaced.
- **Evidence:** [allocation-origin CPU record](../runs/allocation-origin-cpu-2026-10-09.md).
- **Source:** described in that record.
- **Reopen when:** the index gains per-entry state the current map does not
  hold well.
