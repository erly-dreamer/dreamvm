# `dreamvm-core-heap`

Layer: 5 (depends on `dreamvm-core-word`).

## Purpose

`dreamvm-core-heap` owns the generational per-actor memory subsystem and core
term engines: category-attributed allocation (`OriginAlloc`), 4-phase Cheney
copying collection (`RegionOwner`, `OverflowScratch`), arbitrary-precision
integers (`bigint`), flat and HAMT maps (`flatmap`, `hamt`), binaries,
multi-segment bit-syntax construction, and bit-syntax matching (`binary`,
`bs_create`, `bs_match`), OTP 29 total and arithmetic term comparison
(`compare`, `term_cmp`), cold resource custody (`cold_resources`), detached ETS
storage with a compiled match-specification engine (`ets`, `ets_full`), and
zero-AST streaming External Term Format (`etf_wire`) wire encoding and decoding.

## Scope

- **Category-attributed allocation (`origin_alloc`).** `OriginAlloc<C>` is a
  zero-sized `std::alloc::Allocator` tagging `Vec` and `Box` backing buffers to
  `Processes`, `Ets`, `Code`, or `Binary` (`OriginStats`), recording live bytes,
  peak bytes, and alloc/dealloc counts without global allocator hooks.
- **Global literal pool (`literal_pool`).** `LiteralPool` is one VM's
  `SPACE_LITERAL` arena: every module's literals and every `persistent_term`
  binding, each one self-contained block addressed by plain index. Readers hold
  immutable `LiteralSnapshot`s, each carrying the pool version it was published
  at; a heap moves only to a newer one (`adopt_literals`, or `refresh_literals`,
  one atomic load per turn). An insert costs its own words and is published, an
  `O(pool)` copy, only when a reader needs it (`covering`); a module load waits for
  the first turn that runs a code version holding it, so loads between turns share
  one publication. A retired block (an erased or replaced binding, a purged module or
  a failed `on_load`) waits in a FIFO release queue, owing the collector one
  `copy_literals` message (`take_notifications`), as `erts_queue_release_literals`
  does; a binding with an immediate value skips the collector and is freed once
  no table snapshot holds it (`release_now`).
  `switch_area` is `release_area_switch/0`: it frees the area whose copies are
  complete and makes the next one active (`active_area`). Freed ranges merge with
  free neighbours and are reused best-fit; a free range at the end shrinks the
  arena; freeing a block drops its cold-handle carriers.
- **Literal reuse and snapshot safety (`literal_pool`).** Reuse writes the arena,
  never a published snapshot, so a snapshot held by a heap or a message stays the
  valid view of its holder's pointers until dropped. Between two snapshots only
  freed ranges differ, and no heap names one: every process copied its
  references out before the area was freed, and a heap adopts the newest
  snapshot after its copy. A message in flight is the one holder that can still
  carry such a pointer, if its sender shared a literal just before copying its own
  references out (OTP closes that window with a thread progress wait and by copying
  active-area literals in sends). The receiver checks instead: while an area is
  active, or for a message whose snapshot predates the last reclaim
  (`needs_release_check`, one atomic load), `release_hazards` names each pointer
  in the active area, in a freed range, or in a block born after the message's
  snapshot, and the receiver copies those words out of the message's own snapshot.
  Publication stays `O(pool)`: readers index one contiguous slice, and segmenting
  it would change every literal reader, the JIT included (parked in the backlog).
- **Copy-literals collection (`literal_release`).** The copies OTP's
  `erts_garbage_collect_literals` and `handle_cla` make.
  `references_literal_area` follows live data from a process's roots, where OTP
  scans whole heaps, so a dead reference never makes a DREAM process collect.
  `copy_literal_area`, after the caller's full sweep, copies everything the roots
  and young heap name in the area onto a fresh old heap of OTP's next heap size
  for the whole area, sharing each copy among its referrers.
  `copy_message_literals` gives each reference in an unread message a flat copy of
  its own in a new heap fragment of the message, at OTP's size, as `handle_cla`
  does. For an off-heap queue the fragment counts toward memory but not
  `mbuf_size` until the receive, which also charges its binaries
  (`charge_received_binaries`). A reference held on the old heap gets its copy
  there, since a minor collection does not follow an old object to a younger
  copy. A binary too
  large for a heap binary, stored inline in the pool, becomes an off-heap binary
  again, sharing one payload per block (`LiteralBinCache`); one on the old heap
  counts toward neither virtual binary heap until a full sweep, as on OTP.
  `shift_literal_block` places a block built from `0` at its pool base.
- **`persistent_term` table (`persistent_term`).** `CorePersistentTermTable`
  copies each put's key and value into one pool block with OTP's `copy_literals`
  rules (runtime sharing kept, every literal occurrence copied flat, off-heap
  binaries stored inline as module literals are). `get/1,2` return the stored
  literal itself; `get/0` builds fresh pairs, flat-copies keys and shares
  values. A caller whose snapshot is older than the table's reads through a
  covering one and adopts it when its heap scope ends (`HeapMut::request_literals`).
  Equal puts keep the original binding; `info/0` reports OTP's table and
  literal-area bytes. Replacing or erasing a binding retires its block, as
  `delete_tuple` does, with its cold-handle custody until the block is freed.
  `app_env::AppEnvTable` is the
  copying `{App, Key}` table for the fallback application environment, which
  OTP keeps in ETS.
- **Generational region ownership and Cheney GC (`region`).** `RegionOwner`
  holds contiguous `Young`, `Old`, and shared `Literal` (`LiteralSnapshot`)
  spaces, `OffHeapBinTable`, and `bin_vheap` accounting. It adopts a literal
  snapshot only if newer than its own (`adopt_literals`), and neither minor
  nor full collection copies a `SPACE_LITERAL` word. `OverflowScratch` is
  a BIF's spill for results that outgrow the young space mid-call; its
  `TAG_OVERFLOW` words are readable only through that call's `HeapMut` and a
  collection materializes them, so it is not a heap fragment. `HeapMut` uses
  `std::mem::DropGuard` transactional young allocation with mid-turn
  `OverflowScratch` fallback (`TAG_OVERFLOW`), `TurnRead<'a, 'turn>` branded
  read views, and 4-phase Cheney copying Minor GC (`collect_minor`) with
  survivor promotion and non-recursive DAG relocation.
- **Heap block and heap fragments (`region`).** `RegionOwner.young` is the
  process's heap block (OTP `HEAP_SIZE`, `heap_block_words`) followed by its
  heap fragments (`MBUF_SIZE`, `fragment_words`); `young_top` bumps over both,
  so `heap_top_words` is `HTOP - HEAP_START`. In OTP's layout the stack sits at
  the block's end, so a caller passes its stack words: `heap_free_words` is the
  free space below them and `heap_lacks` applies the emulator's heap check
  (`emit_gc_test`: fewer than need plus `S_RESERVED`, 4 words in the
  `[jit:ns]` build, free). Outside a collection the block never grows:
  `reserve_young` / `alloc_young` place data on the block when it fits and
  otherwise in a new fragment (`HAlloc` falling back to `erts_heap_alloc`),
  and `reserve_message` places a message copy on the heap only when more than
  its size is free below the stack and `S_REDZONE` (`HEAP_LIMIT`,
  `erts_try_alloc_message_on_heap`). A BIF allocates through a `HeapMut` cut
  off at that same limit; when its result spills, `absorb_overflow` makes the
  whole result, the part on the heap and the spill, one fragment, as OTP's
  single `HAlloc` of a result that does not fit. A collection absorbs every fragment into
  a block of exactly the size its caller picks; hibernation compacts to the live
  data plus the reserve and stack (`collect_hibernate`). `young_mark` /
  `rewind_young` discard scratch built on the heap, such as a reply OTP builds
  off the process's heap. Each off-heap binary charges its size in whole words
  (`vheap_charge`), and `next_vheap_size` resizes the young
  (`bin_vheap_limit`) and old (`bin_old_vheap_limit`) binary virtual heaps from
  `BIN_VH_MIN_SIZE` (`DEFAULT_BIN_VHEAP_LIMIT`). `gc_cost` is OTP's reduction
  cost of a collection; the actor's `ActorColdExec::gc_reductions` in
  `dreamvm-core-actor` holds what the collections since the scheduler last
  billed them cost. The collection policy itself (when to
  collect, block sizes, `max_heap_size`, billing) lives in
  `dreamvm-core-exec`'s `gc_turn_roots`.
- **FlatMaps and HAMTs (`flatmap`, `hamt`).** OTP's flatmap layout
  (`<= 32` entries): a `HDR_FLATMAP` header carrying the key flags, the keys as
  an ordinary tuple (`{}` when empty), then the values. Every update that keeps
  the key set reuses the keys word, so map versions share one tuple, as on OTP
  (`erts_internal:map_to_tuple_keys/1` returns it), and `maps:merge/2` adopts
  the left map's literal keys tuple as OTP's `flatmap_merge` does
  (`share_literal_keys`). `x86_64` safe SSE4.1 atom-key scanning
  (`find_atom_key_simd_sse41`), 1-slot `MapKeyIC`, and XMM
  `update_map_exact_raw`. Maps exceeding 32 keys promote into OTP's large-map
  trie: 16-way bitmap-compressed nodes keyed by OTP's 64-bit
  `erts_internal_hash` (`etf_wire/otp_hash.rs`), with OTP's head (`2 + n`
  words, the size as a small integer), inner (`1 + n`) and collision (`1 + n`,
  leaves in term order) node layouts and `[K|V]` leaves. The trie is canonical,
  so its shape, iteration order (`etf_wire::collect_map_pairs_iter`), ETF byte
  order and `erts_debug:flat_size/1` match OTP. `hamt::alloc_hamt_from_pairs`
  builds one directly; `hamt_insert_raw` path-copies an insert and
  `hamt_remove_raw` a removal, collapsing emptied branches as OTP's
  `hashmap_delete` does; `term_cmp::map_size` reads the head's size word. Every
  single-key operation on a trie, lookup included, walks it by hash for any key,
  so loops that grow or shrink a large map stay `O(N log N)` whatever the keys
  are. Three cursors work a trie in slices while its
  caller keeps their heap words rooted: `hamt::HamtWalk` visits leaves in
  OTP's order, forward or backward, and encodes and seeks OTP's
  `erts_internal:map_next/3` integer path; `hamt_merge::HamtMerge` is OTP's
  structural `hashmap_merge` at eight loop iterations a reduction; and
  `hamt_build::HamtBulk` collects a list's distinct pairs (a later value
  replacing an earlier one) and builds the canonical trie bottom up, as
  `hashmap_from_validated_list` does.
  Every flat map stores its keys in OTP's flat-map key order
  (`term_cmp::flatmap_key_cmp`, `compare::flatmap_key_cmp_in_heap`: two atoms
  by atom index, anything else by exact term order), whether it was built by a
  BIF, decoded from ETF, or loaded as a literal.
- **Binaries, `BsCreateBin`, and bit-syntax matching (`binary`, `bs_create`, `bs_match`).**
  Inline `HeapBin` (`<= 64` bytes), shared `RefcBin` (`Arc<TrackedBinBox>` under
  `OriginAlloc<Binary>`), growable `WritableBin` (`bs_append`) with OTP's
  allocation schedule (`GROW_PROC_BIN_SIZE`, a 256-byte floor for a fresh
  `append`, `bs_init_writable`'s size hint, an apparent size that pinning on
  send or ETS insert shrinks to, and `binary:referenced_byte_size/1` reporting
  the allocation), zero-copy
  `SubBin` windows using `[u8]::subslice_range`, multi-segment `BsCreateBin`
  construction across integer, float, binary, and UTF-8/16/32 segments, in the
  JIT's order (a size pass, the append step, then a value pass) with its
  `{Segment, Type, Kind, Value}` failure causes and `BUMP_REDS` copy charges,
  and explicit `MAX_BS_CREATE_BYTES` bounds, and 4-word inline `HDR_MATCH_CTX`
  (`bs_start_match_raw`, `bs_get_u8_raw`, `bs_get_u16_be_raw`,
  `bs_get_u32_be_raw`, `bs_test_tail_raw`).
- **Inline `BigInt` and OTP 29 comparison (`bigint`, `compare`, `term_cmp`).**
  Normalized inline `HDR_BIG_INT` base-`2^64` arithmetic with canonical `Small`
  (`i61`) demotion, Erlang truncated `div`/`rem`, two's-complement bitwise ops,
  and exact `f64` conversion. `compare` and `term_cmp` implement iterative,
  stack-bounded OTP 29 exact (`=:=`), arithmetic (`==`), and total term ordering
  (`Number < Atom < Reference < Fun < Port < Pid < Tuple < Map < Nil < List < Bitstring`).
  Pids, ports and references order as `erts_cmp` orders them across local and
  remote nodes, in the numbers their wire forms carry: pids by serial, number,
  then node; ports by number locally and by node across nodes; references by
  node, then ids from the most significant. Nodes compare by name, then
  creation, through the node table attached to the VM's `AtomTable`. Local
  funs order by their fun entry's module name, then `index` and `old_uniq` as
  signed integers, then free variables, through the fun table attached to the
  same `AtomTable`; a fun decoded for code that never loaded carries those
  fields itself.
- **Term sizes in OTP's layout (`term_size`).** `otp_term_words` counts the
  words a term occupies in OTP's 64-bit layout (a literal binary above 64
  bytes, stored inline in the pool, counts as OTP's off-heap binary) as `size_object`
  (`erts_debug:flat_size/1`), `size_shared` (`erts_debug:size_shared/1`), or
  `size_object_litopt` (the words a send copies, literals and external funs
  excluded), or a `copy_literals` area (`persistent_term` memory, each literal
  occurrence flat), stopping at a caller's limit; `otp_terms_words` counts
  several roots together. `otp_object_words` is one object's OTP size when its
  header decides it, and `otp_terms_words` reads those sizes from it: a float,
  bignum, heap or off-heap binary, map node, native record, local fun,
  reference or magic reference (OTP's three-word `ErtsMRefThing`), or external
  identity (four words for a pid or port, and for a reference four with one id,
  five with two or three, six with four or five). `otp_extra_words` gives one
  object's words beyond DREAM's layout, for the collector: `otp_object_words`
  less the layout's words, and one for a sub-binary.
- **OTP-size heap accounting (`otp_extent`).** Some DREAM objects are smaller
  than OTP's: a flatmap or heap binary has no size word, an off-heap binary
  reference is two words to OTP's eight, a reference or magic reference two to
  three, and an external pid, port or reference two to four to OTP's four to
  six. `RegionOwner` is the one
  authority on OTP's heap sizes and writes no padding to the heap. Beside the
  physical words it keeps, in `OtpExtent`, OTP's surplus for each region, each
  object counted once in the region that holds it:
  - the heap fragments', charged by `charge_fragment_surplus`, of which
    `queue_message_words` records, per unread message of an off-heap queue, the
    part that message holds, until `receive_queued` moves exactly that
    message's share into `MBUF_SIZE` (`QueuedFragments`, which a collection
    clears as it absorbs every fragment);
  - the heap block's, charged by `charge_heap_surplus` for message copies placed
    on it;
  - the old heap's, which a copy-literals collection sets and a minor
    collection's promotions add to;
  - the mature data's, the survivors below `young_mature_limit`.

  A collection clears the young surpluses and counts what it copies again, object
  by object as it scans: the survivors it keeps young set the mature surplus, and
  those it promotes add to the old heap's. A full sweep also clears the old
  heap's. A rewind to a `YoungMark` restores the young surpluses with the words
  (`rewind_young`). `young_mature_limit` leaves out what only an off-heap queue's
  unread messages reach, since OTP keeps those messages in fragments. The readers (`fragment_otp_words`, `queued_otp_words`,
  `young_otp_words`, `heap_top_otp_words`, `old_heap_words`,
  `mature_otp_words`, `mature_fits_otp`, `total_heap_otp_words`) feed every
  OTP-visible size:
  - the minor collection's promote-or-sweep check, the fragment GC-desire tests,
    and the next block's usage;
  - `garbage_collection_info`, `total_heap_size` and `memory`;
  - the `max_heap_size` report.

  `place_message_as_otp` places a delivered message as OTP's
  `erts_try_alloc_message_on_heap` places OTP's copy. It takes the words the
  copy wrote, which a slab holding objects its root does not reach (a
  distribution message decoded with its control message) exceeds, and OTP's
  surplus, which the copy counts object by object with `otp_object_words`. An
  object whose OTP size depends on more than its header leaves the copy to be
  measured with `otp_copy_words`. The message goes on the heap block when OTP's
  copy fits strictly and into a fragment otherwise. A copy that fit only because
  DREAM's objects are smaller is counted as a fragment, and one that went into a
  fragment that OTP's would not need is counted on the heap. A copy can be
  smaller in OTP, and then charges no surplus, when it holds a term DREAM stores
  larger: an external fun decoded from the external format (a heap closure here,
  its export entry's literal fun in OTP), a bitstring of at most 64 bytes whose
  length is not whole bytes (a sub-binary over a heap binary of its own bytes
  here, one heap-bits object in OTP), or a heap binary over 64 bytes, which only
  a rescued literal puts in a message.
- **Cold resources and `SPACE_DETACHED` ETS (`cold_resources`, `ets`, `ets_full`).**
  `ColdResourceTable` and `SharedColdResourceTable` manage generational
  `HDR_COLD_HANDLE` slots for `ResourceArc<T>` (`KeepGuard` deferred
  finalization), `ResourceMonitor` registrations, and magic-reference payloads,
  with `catch_unwind`-contained `PendingFinalizerQueue` and call-scoped
  `BytePinSlab`.
- **Cold-handle custody (`cold_resources`, `region`, `ets_full`, `etf_wire`).**
  A shared-table slot lives while some `ColdRef` names it; the slot keeps only a
  `Weak`, and the last `ColdRef` drop retires it and queues its destructor for a
  scheduler to drain (OTP `nif_resource_dtor_prologue`). Each `RegionOwner`
  owns a `ColdCustodyTable` (reached through `HeapMut::cold`) with one carrier
  per handle, marked, promoted, and swept by minor and full GC with the
  off-heap binary rules, and dropped with the heap. `alloc_cold_handle_in_heap`
  registers the carrier; `alloc_untracked_cold_handle_in_heap` is only for
  unshared tables that retire explicitly. `copy_term_from`, `DetachedRow`
  (ETS rows, `cold_refs`), a `persistent_term` binding's carriers, `DetachedEtfSlab`,
  and a table `ResourceArc` carry custody. ETF decode resolves an encoded cold
  handle through `EtfContext::cold_table` only while the slot generation is
  alive and yields a plain reference otherwise (`erts_magic_ref_lookup_bin`).
  An explicit `retire_handle` followed by the last custody drop retires once.
  A handle standing for an OTP magic binary (`ColdRef::orig_size`) charges that
  size to the binary virtual heap at birth, when ETF decode recovers it
  (`dec_term`), and in every collection that keeps it (`sweep_off_heap`). A
  message copy charges nothing, as `copy_struct` does not. A collection's
  `uncharged` roots (the caller passes an off-heap queue's unread messages,
  which OTP's collector never sees) are relocated after every other root's
  closure, and the handles only they reach charge nothing.
  A finalized resource's monitors are returned as `demonitored`, not fired.
- **ETS engines.** `ets` provides a 16-shard `ShardedEtsSet`, and `ets_full`
  implements all four OTP table modes (`Set`, `OrderedSet`, `Bag`,
  `DuplicateBag`) in `SPACE_DETACHED` `DetachedRow` slabs with `update_element`,
  `update_counter`, select scans that run `match_spec` programs over rows
  without copying them, `copy_shared_to_heap` (`erts_debug:copy_shared/2`'s
  sharing-preserving copy through a row, keeping or flattening module
  literals), and the resumable walks behind chunked selects
  (`ordered_select_walk` from a key toward a partly bound end condition with
  OTP's per-trap visit budget, `hash_select_walk` over whole buckets). An
  `OrderedSet` keeps its objects in key order and, in `ets_tree`, the AVL
  shape and static stack `erl_db_tree.c` would have after the same inserts and
  deletes. Key searches descend that shape and `first`, `last`, `next` and
  `prev` continue from the stack, so lookups and iteration match OTP even after
  keys stop ordering as they did on insert (a local pid against a remote one
  once the local node is renamed). A chunked select pass (`ets:select/3`,
  `select_reverse/3`, `match/3`, `match_object/3` and their continuations)
  walks on the stack as `traverse_forward` and `traverse_backwards` do: it
  starts from the stack while its top holds the continuation key, descends
  from a partly bound key as `find_prev_from_pb_key` and
  `find_next_from_pb_key` do, and leaves the stack on the path to the object
  after the last one it visited. Full selects (`select/2`, `select_reverse/2`,
  `select_count/2`, `match/2`, `match_object/2`) take the same walk: a bound
  key is looked up without the stack, and a partly bound one is walked from
  beside its range to the first key beyond it in OTP's 1000-object rounds,
  leaving the stack where `db_select_tree_common` and
  `db_select_count_tree_common` do. A select over unbound keys and the other
  whole-table walks clear the stack, as an OTP traversal that runs off the end
  of the table leaves it.
- **The ERTS `%T` term printer (`term_printer`).** `render_term` transcribes
  `print_term` in OTP's `erl_printf_term.c` over any `TermSource`: one shared
  precision counter, OTP's atom quoting, printable string and binary forms,
  maps in flatmap key order and HAMT physical order, native records in
  atom-index order, `%.6e` floats, and `"... "` after exhaustion. It is the one
  printer behind `erlang:display/1`, `erts_internal:term_to_string/1,2`,
  `erlang:fun_to_list/1`, and match-spec diagnostics and `{display, _}`. A
  `TermPrinterHost` supplies remote-node channels and local fun entries; without
  one those print as `#External<>` and `#Fun<>`. An optional byte bound serves a
  fixed diagnostic buffer.
- **Match specifications (`match_spec`).** The one match-spec authority for
  ETS, tracing and `erlang:match_spec_test/3`. `lint` ports the compile-time
  checks in OTP's `erl_db_util.c` over the spec in the process heap, with
  OTP's error texts, trace-event permissions, variable renumbering and
  nesting limit. `CompiledMatchSpec` and `CompiledTraceMatchSpec` compile a
  linted spec into a program with a literal slab and per-spec variable slots,
  and run it with `db_prog_match`'s semantics: every guard BIF, OTP's
  evaluation order, `'EXIT'` for a failing body call, and the trace forms. The
  process a spec runs in is a `Host` (`self()`, `node/0,1`, the sequential
  trace token, `{display, _}`, `{caller}`, and the trace-flag changes of
  `enable_trace`, `disable_trace`, `trace` and `silent`, as `TraceChange`);
  `dreamvm-core-bif` supplies the `match_spec_test/3` host, `dreamvm-ets` and
  `dreamvm-core-exec` the ETS and trace-event hosts. Forms DREAM cannot run
  (`{process_dump}` and `{current_stacktrace}` values, `get_seq_token` with an
  active token, and trace-flag changes outside a send or call event) raise
  `notsup` from `match_spec_test/3` and leave a trace event reported as a
  plain match.
- **Zero-AST streaming ETF and distribution wire engine (`etf_wire`).**
  Single-pass `v131` External Term Format encoder and decoder operating directly
  over `TurnRead<'_, '_>`, `&HeapMut<'_>`, and `SPACE_DETACHED`
  `DetachedEtfSlab`s (`OriginAlloc<Processes>`), including 2048-slot
  `DIST_HEADER` `OutAtomCache` compression and 64 KiB `DFLAG_FRAGMENTS`
  streaming reassembly without intermediate `erly_etf::Term` AST allocation.
  `decode_etf_body_slice_to_detached` decodes into a slab in slices that an
  `EtfDecodeCursor` resumes, counting work in OTP's `binary_to_term` units
  (two a term, plus tuple arity, list and string length, and a unit per 8
  binary bytes; `ETF_DECODE_UNITS_PER_REDUCTION` is 128), so a large decode
  can give up the caller's turn; every decode reports its units.

## Out of scope

### Out of domain

- **BIF dispatch ABI, `.beam` file decoding, process mailboxes, and scheduling.**
  Owned by `dreamvm-core-bif`, `dreamvm-core-code`, `dreamvm-core-actor`, and
  `dreamvm-core-exec`.
- **Distribution socket handshakes, EPMD registration, and TLS transport.**
  Owned by the distribution and node crates above the wire term codec.
- **Global process-wide allocator installation.** Owned by the host binary under
  [ADR 0052](../decisions/0052-observe-vm-allocation-origins.md); this crate
  only attributes its own container allocations via `OriginAlloc<C>`.

### Deferred (with engineering reason)

- **Extended 4- and 5-word `DFLAG_V4_NC` reference GC layout entries.**
  `decode_header_layout` in `region.rs` handles standard 2-word 96-bit
  `HDR_LOCAL_REF` and `HDR_EXTERNAL_ID` payloads; extending `RegionOwner`
  collection to wide 3- and 4-word `DFLAG_V4_NC` alias-pid-reference blocks
  awaits distributed alias-reference routing cutover at the node boundary.

## Runtime stance

`#![deny(unsafe_code)]`. All submodules except `origin_alloc.rs` carry
`#![forbid(unsafe_code)]`; `origin_alloc.rs` is the sole audited
`unsafe impl Allocator` module delegating 1:1 to `std::alloc::Global`.
Synchronous and sans-I/O.

## Verification

- `tests/origin_accounting.rs`: exact `OriginAlloc<C>` live/peak/zero-leak
  accounting across `Processes`, `Binary`, and `Ets`.
- `tests/oom_and_drop_containment.rs`: `DropGuard` transactional rollback and
  panic containment in `PendingFinalizerQueue`.
- `tests/hamt_collision_path_copy.rs`: `FlatMap -> HAMT` promotion, full-hash
  collisions, and path-copy immutability.
- `tests/bigint_and_compare_otp29.rs`: `BigInt` arithmetic/bitwise parity and
  OTP 29 total/arithmetic term ordering differentials against `erl`.
- `tests/cold_resources_and_ets_otp29.rs`: `ColdResourceTable`, 4-mode ETS,
  `update_counter`, and match-spec differential parity against OTP 29.
- Unit tests in `otp_extent`: surpluses counted once per region, survivors and
  promoted external identities at OTP's size, `otp_object_words` against
  `otp_copy_words`, and message placement on a roomy heap and in a fragment.
- Unit tests in `literal_pool`, `literal_release` and `persistent_term`: lazy
  publication and snapshot versions, the release queue, reclaim, best-fit reuse,
  merging and tail shrinking, the hazards a stale snapshot sees, area copies that
  share and turn large binaries off-heap, flat message copies, lookup identity and
  covering adoption, equal-put identity, OTP `info/0` sizes, and `get/0` key
  copies with shared values.
- `tests/cold_custody.rs`: last-custody retirement, explicit retire then custody
  drop retiring once, minor/promotion/full GC sweeps, heap drop, heap-to-heap,
  detached-row and read-back carriers, and Rust-holder identity.
