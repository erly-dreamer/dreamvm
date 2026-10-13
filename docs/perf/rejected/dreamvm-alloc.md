# dreamvm-alloc rejected performance changes

All entries below were measured with the crate's fixed-work bench
(`benches/allocation.rs`), built with `cargo bench -p dreamvm-alloc --bench
allocation --no-run` and run as `perf stat -e instructions:u,cycles:u,task-clock
<bench binary> <workload>`. Each workload does the same work every run:

- `tracked`: 2,000,000 allocate/free pairs of 48-byte boxes inside a VM
  category scope;
- `host`: the same pairs with no scope and nothing tracked;
- `host_busy`: `host` while 4,096 tracked 64-byte blocks stay live, so every
  index shard holds entries, as in a running VM;
- `threads`: eight threads splitting `tracked` in one category.

Runs were interleaved baseline/candidate, single-thread workloads pinned to
one performance core and `threads` to eight, on a hybrid Intel host (8
performance threads) that was also running other builds. Values are medians.
An A/A run of the baseline showed instructions repeat exactly, single-thread
cycles within 0.1%, and `threads` cycles within about 9%.

## Skip the index lock when a shard is empty

- **Idea:** keep a copy of each index shard's entry count, written while the
  shard lock is held, so freeing or resizing a block in an empty shard
  returns "untracked" without taking the lock or probing the map
  (`src/index.rs`). A free of a tracked block always sees a nonzero count,
  because the block's admission happened before anyone could free it.
- **Verdict:** `slower`.
- **Evidence:** 2026-10-13. Baseline: the map index with per-thread counter
  stripes. 9 interleaved runs.
  - `host` (empty shards): cycles -70%, CPU -70%, instructions -34%.
  - `host_busy` (populated shards, the realistic case): cycles +18.3%, CPU
    +18.4%, instructions -5.9%.
  - `tracked`: cycles +2.5%, instructions -4.4%.
  - `threads`: with the count updated by `fetch_add`/`fetch_sub`, cycles
    +33%; stored plainly on the shard mutex's cache line, +27%; on its own
    cache line, -1% in one run and +35% in the next. No reliable gain.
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
          return None;
      }
      let mut entries = Self::lock(shard);
      let entry = entries.remove(&address);
      shard.len.0.store(entries.len(), Ordering::Relaxed);
      entry
  }
  // admit, after inserting: shard.len.0.store(entries.len(), Ordering::Relaxed)
  ```

- **Reopen when:** a workload's untracked frees dominate while the index is
  mostly empty, for example a host-heavy process that rarely enters a VM scope.

## Hash each address once with `HashTable`

- **Idea:** compute the address mix once and use it for both shard selection
  and the table slot, through hashbrown's `HashTable`, instead of a `HashMap`
  whose custom hasher mixes the address a second time (`src/index.rs`).
- **Verdict:** `slower`.
- **Evidence:** 2026-10-13. Baseline: the map index with per-thread counter
  stripes and backend resizes. 15 interleaved runs.
  - `tracked`: instructions -12.4%, cycles +7.1%, CPU +6.5%.
  - `threads`: instructions -13.0%, cycles +3.7%, CPU within noise.
  - `host_busy` (9 runs): instructions -14.4%, cycles -1.1%.

  Fewer instructions, more time.
- **Source:** `type Entries = HashTable<Entry, System>`; `Entry` gains
  `address: usize`. `shard()` computes `mix_address(address)` once and returns
  it with the locked shard. Lookups use `find(hash, |e| e.address == address)`,
  removal `find_entry(hash, eq)?.remove()`, insertion
  `entry(hash, eq, |e| mix_address(e.address))` (aborting on an occupied slot),
  and reservation `try_reserve(1, |e| mix_address(e.address))`. The custom
  `AddressHasher` is deleted.
- **Reopen when:** a hashbrown or toolchain upgrade, or a different entry
  layout, could change the cycle cost of the table operations.

## 64 index shards instead of 16

- **Idea:** raise `SHARDS` in `src/index.rs` from 16 to 64 to cut shard-lock
  contention.
- **Verdict:** `inconclusive`.
- **Evidence:** 2026-10-13. Baseline: the map index with one shared counter
  per category (before counter striping). 7 interleaved runs. `threads`:
  cycles -4.6%, CPU -3.5%, inside that workload's run-to-run noise. `tracked`:
  within 1%. The same run showed the shared category counter was the
  contention: removing its updates cut `threads` CPU by 52%, which led to
  per-thread counter stripes instead.
- **Source:** `const SHARDS: usize = 64;`
- **Reopen when:** a threaded workload measured with per-thread counter
  stripes shows time waiting on shard locks.
