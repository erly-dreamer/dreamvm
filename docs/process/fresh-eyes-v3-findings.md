# Fresh-eyes v3 review -- findings

Date: 2026-06-06. Worktree branch:
`worktree-agent-a918e1e9ed600501c`, base SHA `0d7d8719`.

Scope: the v0.6 sweep landed ~50+ commits across BIF additions
(`os:timestamp`, `code:objfile_extension`, `init:script_id`, prim_file
`io:format` routing, `io:get_line/get_chars`), per-VM state migrations
(persistent_term, vm_registries, port_table on `ProcessBifCtx`),
acceptance tests, and investigation docs. This review is read-only --
no source files were modified. Findings are sorted by severity within
each section. Severity ladder: **critical** (correctness bug observable
on real OTP fixtures), **important** (latent OTP-divergence or perf
hazard reachable from production code), **nit** (smell, documentation
gap, low-impact divergence).

## Target 1 -- `Repr::Map` / `HamtMap` construction sites

I grepped every `Repr::Map(...)` and `Repr::HamtMap(...)` construction
and pattern match across the workspace. The construction invariant is
mediated by `SortedMap::new` (sorts + dedups) and
`SortedMap::from_sorted_unchecked` (asserts in both build modes), and
the two public `Term::map_from_*` paths route through `SortedMap`
before deciding small-Vec vs HAMT. The invariant is forgery-proof by
construction.

### F1 (important) -- HamtMap path in `dreamvm-bif-maps::helpers::as_map` re-sorts on every BIF call

`crates/dreamvm-bif-maps/src/helpers.rs:43-54`. `as_map` returns
`Cow::Owned` for `Repr::HamtMap` and pays a full
`Vec<(Term,Term)>::sort_by` per BIF entry. That cost is amortised by
`Cow::Borrowed` on the small-map path (the #40 fix), but every
`maps:get/2`, `maps:find/2`, `maps:put/3`, `maps:update/3`,
`maps:remove/2`, `maps:take/2`, `maps:without/2`, `maps:with/2`,
`maps:keys/1`, `maps:values/1`, `maps:iterator/{1,2}`,
`maps:filter/2`, and the `merge_with/3` / `update_with/{3,4}` HO BIFs
still re-sort the full HAMT on each call.

The companion commit `74400e36 -- "interp: replace HAMT sort+binary_search
with direct O(log n) key lookup"` fixed this for the **opcode dispatch**
arms in `dreamvm-interp/src/dispatch/maps.rs` (`get_map_elements`,
`has_map_fields`, `put_map_assoc`, `put_map_exact`) by going through
`im::HashMap::get` / `contains_key` / `insert` directly. The BIF
surface was not migrated.

The memory note claims #58 closed this; #58 actually closed the
opcode-path fix. The BIF-path is still O(n log n) per call.

Suggested fix: split `as_map` into two helpers. Read-only callers
(`get/2`, `find/2`, `keys/1`, `values/1`, single-key lookups) take a
`&imbl::HashMap` directly and use `.get` / `.contains_key`. Bulk
operations (`with/2`, `without/2`, `merge`, iteration) keep the
sorted-Vec materialiser. Equivalent shape to what the opcode arms
already do.

### F2 (important) -- `erts_internal:term_type/1` reports `badarg` for `Repr::HamtMap`

`crates/dreamvm-bif-erlang/src/erts_internal.rs:783-790`. OTP returns
`hashmap` for >32-entry maps and `flatmap` for smaller ones. The DREAM
arm only matches `Repr::Map(_) -> flatmap` and falls through to
`Err(badarg)` for `Repr::HamtMap`, which is the wrong shape for any
caller (and the wrong observable behaviour for `erts_debug:pp_map/1`).

Suggested fix: add `Repr::HamtMap(_) => Ok(atom_named("hashmap"))`
before the badarg fallthrough.

### F3 (important) -- `erts_internal:map_to_tuple_keys/1` mishandles `Repr::HamtMap`

`crates/dreamvm-bif-erlang/src/erts_internal.rs:808-817`. Same shape as
F2: only the `Repr::Map` arm is implemented. A large map (>32 keys)
yields badarg, but OTP returns the sorted-key tuple for any flatmap;
hashmap inputs are passed to `erts_internal:map_hashmap_children/1`
instead. DREAM has no hashmap-trie node so the closest faithful
behaviour for `Repr::HamtMap` is: collect+sort the keys and return the
same tuple shape (the caller cannot distinguish a HAMT-backed map from
a flatmap-backed one via DREAM's surface anyway).

Suggested fix: add `Repr::HamtMap(hamt) =>` arm that collects keys,
sorts them in BEAM term order, and returns
`Term(Repr::Tuple(sorted_keys))`. Matches the small-map output for any
caller that does not depend on the implementation distinction.

### F4 (nit) -- `decode_state_tuple` in `rand_mod.rs` ignores `Repr::HamtMap` handler maps

`crates/dreamvm-bif-erlang/src/rand_mod.rs:470-488`. `rand:seed_s/1`'s
handler map always has 3-4 keys so this never fires in practice, but
the pattern is "HamtMap-blind" code: a caller hand-crafting a >32-key
handler would hit badarg. Lower priority than F2/F3 because the
handler key set is bounded by the algorithm's surface.

Suggested fix: extract a `pairs_of(&Term) -> Option<&[(Term,Term)]>` /
`Cow` helper local to `dreamvm-bif-erlang` and use it here; matches the
pattern `dreamvm-bif-maps::helpers::as_map` uses.

### F5 (nit) -- `process_flag(max_heap_size, M)` ignores `Repr::HamtMap`

`crates/dreamvm-bif-erlang/src/process.rs:3128-3153`. Map has at most
~4 keys in practice (`size`, `kill`, `error_logger`,
`include_shared_binaries`); a HAMT-form input badargs. Same shape as
F4. Lowest priority of the HamtMap-blind set because the OTP surface
for `process_flag` is fixed.

Suggested fix: same as F4 -- a small helper that yields `Cow` of
pairs.

## Target 2 -- `ProcessBifCtx` initialisers

17 construction sites in `crates/dreamvm-interp/src/lib.rs` plus one
in `crates/dreamvm-sched/src/lib.rs`. The struct has 20 named fields
and no `Default` impl and no `..Default::default()` fallthrough at any
callsite, so Rust's struct-literal rule guarantees every site names
every field; a missing field is a compile error. Verified by
inspection: all 18 sites enumerate all 20 fields.

### No findings on missed fields.

The compile-time invariant is load-bearing; the cross-agent merge
concern was unfounded for this struct because Rust catches it.

### F6 (nit) -- 16 of 18 sites are test fixtures that hard-code `persistent_term_table: None` + `scheduler_info: None`

The two production-relevant sites (`sched/src/lib.rs:1624` and
`interp/src/lib.rs:21413`) are correct. The remaining 16 are test
fixtures inside `lib.rs#[cfg(test)]` blocks. The duplication is the
cost of inline test ctxs; pre-1.0 this is acceptable but a
`ProcessBifCtx::for_test(table, bif_table, atom_table)` helper would
reduce the surface that has to be edited whenever a new field lands.

Suggested fix (cleanup, not correctness): add a constructor in
`#[cfg(test)]` that defaults all `Option<_>` fields to `None` /
`Vec::new()`. Eliminates the 200+ lines of repeated `None`s and gives
new fields a single insertion point for the test surface.

## Target 3 -- `persistent_term` panic surface

The shim has a two-path design (`crates/dreamvm-persistent-term/src/dispatch.rs:1-31`):
Path 1 (proc_ctx present) routes through the per-VM `PersistentTermTable`;
Path 2 (proc_ctx absent) goes through the empty-table fallback BIFs.
Both paths are panic-free on user input.

### F7 (nit) -- `PersistentTermTable::read/write` panic on lock poisoning

`crates/dreamvm-persistent-term/src/store.rs:26-33`. The two helpers
`.read()` / `.write()` call `.expect("persistent-term RwLock poisoned")`.
Lock poisoning only happens if a previous holder panicked. In a
production VM this means "the VM has already crashed once, in some
other unrelated section, while holding the persistent_term lock" --
treating it as a hard fail is correctness > graceful-degradation per
`docs/stewardship/resilience.md`. Acceptable; flagging because the
finding requested "every `expect()` on a user-supplied input path"
verified.

User-supplied input never reaches these helpers without going through
the per-VM dispatch path, which routes through `PersistentTermTable::get
/ put / put_new / erase / erase_all / all_pairs / info`. None of those
panic on user input.

### F8 (nit) -- `PersistentTermTable::info` returns a deeply approximate memory estimate

`crates/dreamvm-persistent-term/src/store.rs:73-78`:
`count * size_of::<Term>() * 2`. OTP's `persistent_term:info/0`
returns the actual `total_size` from `erts_persistent_term_total_size`
(`erl_bif_persistent.c::do_info`), which includes the literal
deep-copied storage plus the HAMT overhead. DREAM's two-word estimate
under-reports by a factor of 10x-100x depending on the term shapes.
Not user-reachable as a panic, but observable as a behaviour
divergence when an operator reads `persistent_term:info()`.

Suggested fix: walk the stored terms with a `Term::flat_size`-style
estimator and sum, the same shape `erts_debug:flat_size` already
implements. Defer until a v0.6 perf-instrumentation chunk wants it;
not blocking.

### F9 (nit) -- `BifTable::dispatch` uses `expect("BifRef out of range")`

`crates/dreamvm-persistent-term/src/dispatch.rs:282-285`. The `BifRef`
came from a lookup against the same `BIF_REGISTRY` so out-of-range is
unreachable by construction. Framework-level invariant violation;
defensible per `resilience.md`. No fix needed.

## Target 4 -- recent BIF families spot-check

Picked 3: `process_info/1` (#5 41-key parity), `io:format` group_leader
routing (#41), `erts_internal:open_port/2` + port stubs (#13).

### F10 (important) -- `io:format` to a remote group_leader uses caller pid as both From and ReplyAs

`crates/dreamvm-bif-erlang/src/io_format.rs:396-419`. The
`Device::IoServer(gl_pid)` arm splits into local vs remote. Local
generates a fresh ref via `fresh_reply_ref(table)` and registers a
reply slot (correct). Remote builds:

```rust
let msg = Term(Repr::Tuple(vec![
    term_atom("io_request"),
    from_term.clone(),
    from_term,        // ReplyAs == From, not a fresh ref
    inner,
]));
```

OTP `io.erl::execute_request/3` uses `MRef = monitor(process, Pid);
Pid ! {io_request, self(), MRef, Req}` -- ReplyAs is a fresh ref, not
the caller pid. A C BEAM peer that strictly pattern-matches
`{io_reply, MRef, Reply}` will not see the reply tagged with what its
io.erl expects, because DREAM is tagging it with the caller pid. The
peer will accept the request but the reply will not match any local
receive clause on the originating side -- DREAM's local side is
fire-and-forget for remote GL writes anyway, so the symptom is silent
output loss, not a crash. Still an OTP-shape divergence flagged in
the inline comment but not fixed.

The local-GL path is correct.

Suggested fix: generate a fresh ref for the remote case too. Even
without a reply slot on the DREAM side, the remote peer will tag its
reply correctly and a future "real" remote-GL trap can pick up the
reply via the dist channel. Comment in the code already says "the full
distributed io round-trip is a Phase C/D item" -- this is the cheap
half of that work.

### F11 (important) -- `io:format` reply slots accumulate in `Process::io_reply_waiters` on dead/slow GLs

`crates/dreamvm-bif-erlang/src/io_format.rs:380-393` and
`crates/dreamvm-process/src/process.rs:1133` +
`crates/dreamvm-process/src/table.rs:1258`. When the GL never replies
(crashed mid-handshake, dropped messages, sluggish io_server), the
slot is registered into `io_reply_waiters` and never removed except
when the matching `{io_reply, Ref, ...}` message fires
`send_with_token` -- which by definition does not happen in the
dead-GL case. The `Process` itself caps the surface (the slots are
freed at process exit), but a long-running gen_server logging through
a broken GL accumulates unbounded `Arc<Mutex<Option<Term>>>` per
io:format call.

Suggested fix: register a DOWN monitor on the GL when the slot is
inserted, and drop the slot on the DOWN signal. Mirrors OTP's
`execute_request/3` shape: `MRef = monitor(process, Pid); ...; receive
... {'DOWN', MRef, _, _, _} -> error_no_io end`. The cost is one
monitor + one demonitor per io:format call to a non-self GL; same
cost OTP pays.

### F12 (nit) -- `io:format` treats `user` as an alias for the group_leader

`crates/dreamvm-bif-erlang/src/io_format.rs:185-191`:

```rust
if let Repr::Atom(a) = &device.0
    && matches!(a.atom().as_str(), "standard_io" | "user")
{
    return resolve_gl_device(caller, table);
}
```

OTP only treats `standard_io` as an alias for `group_leader()`. `user`
is a registered process name resolved via `whereis(user)`. With the
kernel `user_drv` skeleton landing in commit `8481ff1f` (registering
`dreamvm_user_io` as `user`), this divergence becomes observable when
a caller does `io:format(user, ...)` expecting the message to land in
the `user_drv` mailbox rather than the caller's GL. Pre-`user_drv`
this was harmless because `user` was usually unregistered or pointed
at the same place; once the `user_drv` work lands, the two are
distinct.

Suggested fix: drop the `| "user"` branch; let the call fall through
to the `Term` device path so registered-name resolution against
`user` happens via the normal `whereis` lookup.

### `process_info/1` -- no findings

`PI1_KEYS` (`crates/dreamvm-bif-erlang/src/process.rs:4127-4145`)
matches OTP `pi_1_keys[]` from `erl_bif_info.c` exactly: same 17 keys,
same order. `messages` is intentionally absent from the /1 form (OTP
omits it to avoid draining the mailbox). The ALWAYS_WRAP behaviour
(`val` wrapped as `{Key, Val}` when not already a tuple, line 4156-4159)
matches OTP `erl_bif_info.c:1274` `always_wrap = !is_atom(opt)`.

The 41-key claim in the memory note refers to the /2 form universe
(`process_info_aux`'s switch), which I spot-checked: `registered_name`,
`messages`, `links`, `monitors`, `monitored_by`, `trap_exit`,
`current_function`, `current_location`, `current_stacktrace`,
`dictionary`, `error_handler`, `garbage_collection`, `group_leader`,
`heap_size`, `initial_call`, `min_heap_size`, `min_bin_vheap_size`,
`max_heap_size`, `message_queue_data`, `message_queue_len`,
`priority`, `reductions`, `stack_size`, `status`, `suspending`,
`total_heap_size`, `binary`, `catchlevel`, `backtrace`, `async_dist`,
`label` are all handled. A few of the 41 OTP keys (`call_count`,
`call_time`, `call_memory`, `garbage_collection_info`, `gc_info`,
`magic_ref`, `fullsweep_after`, `last_calls`, `monitored_processes`,
`registered_processes`, etc.) may or may not be present -- not
material to this review's scope.

### `erts_internal` port stubs -- no findings

`bif_erts_internal_open_port`, `port_command`, `port_connect`,
`port_close` at `crates/dreamvm-bif-erlang/src/erts_internal.rs:2412-2474`
all return `Err(badarg)` consistently as off-slot stubs. The real path
runs through `Dispatcher::try_intercept_port` in
`crates/dreamvm-interp/src/lib.rs:6317-6344` which guards on
`ctx.port_table.as_mut()?` and falls through to the BIF (and thus
badarg) on absence. Honest shape end-to-end.

## Target 5 -- cross-agent design dust-ups

Three in-flight refactors named in plan.md `Active regressions`:
SortedMap+HamtMap, persistent_term per-VM table, port_table on
`ProcessBifCtx`. All three landed cleanly; the structural concerns
they raised translate into Targets 1-4 above. Specifically:

- **SortedMap+HamtMap**: covered by Target 1. F1 is the perf debt
  still owed; F2/F3 are latent OTP-divergence bugs; F4/F5 are
  HamtMap-blind smell.
- **persistent_term per-VM table**: covered by Target 3. F7 (lock
  poisoning panic) is intentional per resilience.md. F8 (info memory
  estimate) is the only observable behaviour gap; F9 is a
  framework-level invariant violation.
- **port_table on `ProcessBifCtx`**: covered by Target 2. Compile-time
  field-presence invariant makes a missed-field bug structurally
  impossible. F6 is a cleanup-only cosmetic concern.

### No additional cross-cutting findings.

The hand-merging concern that motivated this review was sound but the
landing already absorbed the structural risk. The remaining work is
the per-finding list above.

## Summary

Total: 12 findings (0 critical, 6 important, 6 nit).

Important: F1 (HamtMap re-sort in BIF surface), F2 (`term_type/1`
hashmap miss), F3 (`map_to_tuple_keys/1` hashmap miss), F10 (remote GL
ReplyAs not a fresh ref), F11 (io_reply slot leak on dead GLs), F12
(`user` treated as `standard_io` alias).

Nit: F4 (rand handler HamtMap-blind), F5 (max_heap_size map
HamtMap-blind), F6 (test fixture ctx cleanup), F7 (lock poisoning
panic, intentional), F8 (persistent_term info memory estimate), F9
(BifRef framework-invariant panic, defensible).

Critical: none. The compile-time guarantees on `ProcessBifCtx` and
`SortedMap` kept the cross-agent merges from producing
correctness-critical drift.
