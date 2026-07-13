# mnesia -- v0.6-IN drop-in state store

**Scope locked 2026-06-29. mnesia is v0.6-IN.**

This is the standalone scope doc consolidating DREAM's mnesia surface. There is
no `dreamvm-mnesia` crate (so ADR 0005's per-crate scope doc does not apply); the
deliverable owed by the backlog was this consolidation.

## What mnesia is in DREAM

mnesia runs as the **real OTP `mnesia.beam` stdlib bytecode** -- the same
`.beam` files DREAM ships from the pinned OTP, executed by the interpreter. It is
NOT reimplemented in Rust. It is layered over DREAM's own substrate:

- **ETS registry** (`dreamvm-ets`) -- `ram_copies` and the in-memory index/table
  storage; mnesia's `mnesia_lib` table ops resolve to DREAM's ETS BIFs.
- **`dets`** -- `disc_only_copies`.
- **`disc_log`** -- `disc_copies` (the transaction log + dump).
- **the `file` BIFs** -- schema/dump/backup/restore on-disc I/O.
- **the term / match-spec machinery** -- `select` / `match_object` / qlc.
- **the scheduler + distribution layer** -- the `mnesia_tm` / `mnesia_locker`
  process protocol, and (distributed) replication over the dist transport.
- **`erlang:phash2`** -- `mnesia_frag_hash` fragment placement.

### Stewardship consequence (the strongest BEAM-compat form)

Because DREAM executes the actual `mnesia.beam`, behaviour-equivalence is
**structural**, not re-derived: any divergence from OTP necessarily routes into
DREAM's ETS / dets / disc_log / file / BIF / interp / scheduler layer -- never
into `mnesia.beam` itself. A mnesia differential failure is therefore always a
bug in one of those lower layers, and the mnesia battery doubles as a deep
integration test of the whole substrate. See
`docs/stewardship/beam-compatibility.md`.

## v0.6 scope -- each leg driven to a real OTP 29.0.1 differential

Promoted from CONTINGENT to v0.6-IN because a large fraction of real Erlang/OTP
applications use mnesia for state, so "drop-in BEAM replacement" implies it.

### Local tables -- VERIFIED byte-identical

`ram_copies` / `disc_copies` / `disc_only_copies` create + schema; `set` /
`ordered_set` / `bag`; `write` / `read` / `delete` / `match_object` / `select` /
`index_read`; dirty ops (`dirty_write` / `dirty_read` / `dirty_index_read` /
`dirty_select` / `dirty_match_object` / `dirty_update_counter`).

### Transactions -- VERIFIED byte-identical

`transaction/1` commit + abort + exception-abort/rollback; `transaction/2`
retry-budget arity (integer + `infinity`); `activity`; `sync_transaction`;
nested transactions; `write` / `sticky_write` / `read` lock modes;
read-your-writes inside a transaction; explicit lock acquisition
(`lock({table|record}, read|write)`, `read_lock_table/1`, `write_lock_table/1`);
the transaction-vs-dirty isolation boundary; lock-free concurrent (disjoint-key)
transactions.

#### Contended transactions -- FIXED (v0.7, 2026-07-01), steal-on-idle now DEFAULT

N transactions serializing on a single write-locked key commit all N byte-identical
to OTP under `>=2` schedulers, now with **steal-on-idle migration DEFAULT ON**
(mnesia contended-txn reproducer 48/48 at S=2 AND S=4). This previously WEDGED (a
non-deterministic subset never committed).

Root cause (CORRECTED 2026-07-01): the 2026-06-29 analysis (a per-sender-pair message
FIFO REORDER across migration) was WRONG. Instrumentation proved the wedge was TWO
migration-COMPLETENESS bugs: (1) a `receive ... after T` timer (mnesia_tm restart's
`timer:sleep`) stranded on the origin scheduler's per-table wheel across migration --
fired there with the process gone, never re-armed on the destination, so the sleep
hung forever; (2) the mnesia_locker `tid_released` reply dropped when the worker had
migrated away but the STATIC pure-home resolver (`id % N`) still pointed the sender's
local direct-push at this scheduler, missing the absent process. Both are fixed +
regression-tested (`dreamvm-process`). See ADR 0022's "ROOT-CAUSE CORRECTION" + the
lab notebook `docs/perf/experiments/scheduler-decoupled-delivery.md`.

The v0.6 placement-only bridge (`steal_enabled` default OFF) is RETIRED. The
ADR-0022 decoupled-delivery producer/`InboxDirectory` shipped too -- and the
directory is load-bearing (the delivery-loss reroute consults it as the
authoritative live-residency map), even though the reorder it was designed for
turned out not to exist.

### Distributed -- VERIFIED on a live 2-node DREAM cluster

Driven by `mnesia_dist.rs`, which boots two real `dreamvm` daemons over real
distribution and asserts each probe against the OTP 29.0.1 oracle:

- `change_config(extra_db_nodes, [N])` cluster form + `system_info(
  running_db_nodes)` agreement; create-time replicated `ram_copies` /
  `disc_copies` placement; replicated transactional / `sync_transaction` /
  `dirty` read/write in both directions; `wait_for_tables`.
- `add_table_copy(Tab, N, ram_copies)` ONLINE replication (create on one node,
  add a copy to a second: pre-existing rows carry across, both-direction writes
  flow through the new copy, a duplicate add aborts
  `{already_exists, Tab, N}`).
- `set_master_nodes/1,2` (all / per-table / clear -> `ok`).
- partition/heal convergence: hard `kill9` of one node (sustained outage --
  mnesia observes the real `nodedown` and drops the peer from
  `running_db_nodes`; the survivor keeps serving its replica), healed via
  `restart` + `change_config(extra_db_nodes, [N])` (membership reconverges, the
  table re-replicates onto the returned node, a post-heal write flows across).
- `mnesia_frag` MULTI-NODE `node_pool` distribution: a fragmented table
  (`{frag_properties, [{n_fragments, 4}, {node_pool, [N1, N2]}, {n_ram_copies,
  1}]}`) whose 4 physical fragments spread balanced across BOTH nodes
  (`frag_dist` -> 2 nodes, 2 fragments each), a frag read from the PEER reaches
  every fragment (`foldl` sum over the table matches), the key -> fragment hash
  placement holds from EITHER node (the `dirty_read` reaches the remote fragment
  copy), and a frag write from one node routes cross-node into the correct
  fragment and reads back on the other. This is the distributed complement to
  the single-node `dream_mnesia_frag_diff` battery; the multi-node distribution
  rides entirely on the dist / `add_table_copy` / replicated-ETS substrate the
  bullets above prove, never a DREAM reimplementation of `mnesia_frag`.

**Partition-mechanism note:** a bare `erlang:disconnect_node/1` between two
ClusterLab daemons does NOT yield an observable sustained partition -- the
daemons are mutual cluster seeds and `dreamvm-node`'s `ReconnectBackoff` re-dials
a freshly-dropped LIVE peer on the next sweep, so the link self-heals in a
sub-second blip and mnesia never sees a lasting `nodedown`. That auto-heal is
DREAM's additive libcluster-style daemon behaviour (a documented additive
extension, not a divergence from OTP's `net_kernel`, which leaves
`disconnect_node` severed until demand/nodeup). The battery therefore drives the
partition with `kill9` for a real sustained outage.

## Conformance battery

Single-node, `escript`-driven (the real bytecode path -- `mnesia:start()` over
its supervisor tree, run identically on `dreamvm escript` and OTP 29.0.1
`escript`, asserting byte-identical printed results):

- `dream_mnesia_advanced_diff.rs` -- transactions, dirty ops, select/index,
  table management (RAM schema).
- `dream_mnesia_deep_diff.rs` -- backup/restore, checkpoints, fallbacks, schema
  migration, storage-type changes, the subscription event protocol, deep
  `table_info` / `system_info` keys (real disc schema, cross-restart
  persistence).
- `dream_mnesia_concurrency_diff.rs` -- multi-process transaction concurrency,
  isolation, explicit locks; includes the un-`#[ignore]`d contended-txn case
  `dream_mnesia_contended_txn_cross_scheduler_matches_otp` (`DREAM_SCHEDULERS=2`).
- `dream_mnesia_frag_diff.rs` -- fragmented tables (`mnesia_frag` /
  `mnesia_frag_hash`): records spread across N physical fragments keyed by
  `erlang:phash2`.
- `dream_mnesia_ops_diff.rs` -- QLC multi-table cross-join, QLC traversal/sort,
  QLC count/bag, `write/3` lock modes -- the residual ops the other suites do
  not exercise.
- `dreamvm/tests/mnesia_smoke_probe.rs` -- a fast boot smoke.

Two-node, live-daemon (`#[ignore]`, run via `just acceptance` /
`cargo test -- --ignored`; self-skip green in a loopback-constrained sandbox):

- `dreamvm-acceptance/tests/mnesia_dist.rs` -- the distributed battery above
  (cluster form + replication; `add_table_copy` + master-nodes + partition/heal;
  `mnesia_frag` `node_pool` multi-node distribution), oracle = the
  `mnesia_dist_driver.erl` fixture run on two `erl` peer nodes.

## Residuals / fix-on-trigger

- The fragmented-table `mnesia_frag` **deep** API beyond basic frag access and
  the verified `node_pool` multi-node distribution is fix-on-trigger (no current
  consumer exercises it).
- The `mnesia_frag` parallel-load flake observed in the harness is a test
  contention artifact, NOT a behaviour gap.

## Relationship to other docs

- ADR 0022 -- the contended-transaction fix. NOTE its ROOT-CAUSE CORRECTION:
  the wedge was two migration-completeness bugs (a stranded receive-after timer +
  a migrated-away delivery loss), not the delivery reorder the ADR first assumed;
  steal-on-idle is now default ON and the decoupled-delivery directory shipped as
  the load-bearing residency map.
- `docs/stewardship/beam-compatibility.md` -- why running the real `mnesia.beam`
  makes behaviour-equivalence structural.
- `docs/process/backlog.md` (`## mnesia` section) -- the live scope-lock record
  this doc consolidates.
