# zeek/perf-ideas distillation (2026-07-09)

The `zeek/perf-ideas` branch (HEAD `cc4d324d`, ~22.5k lines, written before
the recent perf landings) was mined against current main. Main already
carries a curated subset of its experiment files; ~117 branch experiment
files have no main counterpart. This doc is the distilled residue: what is
still actionable, what new measurement rows the branch motivates, and what
is dead so nobody re-mines it. Paths cite the BRANCH
(`git show origin/zeek/perf-ideas:<path>`), under `docs/perf/experiments/`
unless noted. Confidence tags: [verified-open] = spot-checked against main
code; [likely-open] = title/content not matched by any landed work;
[erly-owned] = the lever lives in erly.

## A. Actionable levers (open, parity-relevant)

Networking / socket / TLS (entirely unmined; no networking perf run exists
in docs/perf/runs/):

- socket-port-receive-pipeline.md: passive recv allocs fresh buffers then
  re-converts; active reader frames into Vec<u8>; LIST MODE CONSES ONE TERM
  PER BYTE; delivery registry drains under a shared lock. [area-verified]
- tls-record-data-path.md: ssl:send flattens iodata -> Vec
  (bif-ssl/src/tls.rs:2455); ssl:recv zero-len drain allocs two 4096
  buffers (resource.rs:970); list mode charlist-per-byte. [verified-open]
- tls-pem-material-cache.md + host-metadata-and-tls-caches.md +
  ssl-capability-and-control-plane.md: PEM reparsed every setup;
  ssl:versions / cipher_suites / crypto:supports rebuild fixed terms per
  call. Cheap setup-path wins. [likely-open]
- http-packet-parser.md, socket-option-control-plane.md,
  external-port-pipe-pipeline.md: packet parse into owned vectors;
  inet:setopts/getopts/getstat decode + result builders. [likely-open]

ETS:

- ets-storage-and-select.md: table.rs:486 stores Vec<Stored> even for
  set/ordered_set (single-row keys); select/3 materializes ALL matches
  before page 1; write_concurrency accepted but backend never changes;
  ets:info(size) walks the table. Split set -> single Stored; cursor
  continuations. [verified-open, M-L]
- ets-iterator-and-element-paths.md, ets-snapshot-streaming.md
  (tab2file/file2tab double-materialization). [likely-open]

Timers: timer-cardinality.md -- HashMap<ErlRef> + BinaryHeap; cancel
leaves heap tombstones; high-cardinality short timers unbenched.
Hierarchical wheel for near deadlines. [open, M]

Counters/atomics: counters-and-atomics-hot-path.md -- counters.rs:292 all
ops SeqCst; counters.rs:218 builds a fresh atom on every ok return;
write_concurrency has no distinct backend. Cache result atoms, review
ordering, sharded/padded backend. Named consumer: LiveView HEEx diff.
[verified-open, S-M]

Zlib / ETF codec:

- zlib-one-shot-buffering.md (+ compressed-term-to-binary-zlib.md):
  one-shot APIs flatten input before encode; borrow plain-binary input,
  stream iodata chunks, keep OTP byte-identity. [likely-open]
- term-native-etf-codec.md: ETF round-trips through an intermediate
  erly_etf::Term tree (dreamvm-etf/src/codec.rs:677,766); a Term-native
  codec skips the second tree copy. [likely-open, L; trades the
  single-conversion-home layering -- measure first]

Binary construct / iodata:

- binary-builder-and-match-context.md: direct byte-aligned builder
  finish, append aligned segment bytes without temp binaries, in-place
  match-context commit. [likely-open] (arc-B double-copy collapse already
  landed; the zero-copy VIEW arc is tracked on main.)
- iodata-streaming.md: shared non-recursive iodata walker, streaming
  hash/checksum, prim_file:read_line read-ahead. [likely-open]

Regex / maps / loader:

- regex-run-pipeline.md: raw patterns recompile per call; subjects
  flatten; named-capture order recomputed per run. Bounded raw-pattern
  cache. [likely-open]
- map-ordering-cache.md / map-bulk-builders-and-combinators.md: hash
  cache + sorted-view cache above a size threshold for HAMT collect+sort
  consumers. [likely-open]
- literal-index-and-loader-boundaries.md: LitT resolves to a cloned
  Operand::Literal(Term), losing literal identity before lowering;
  preserving identity enables shared literals + compact-executable-ir.md
  (box rare wide Instruction variants). [likely-open]

Dist (erly-owned, DREAM-facing benches): dist-atom-cache-pipeline.md,
dist-rpc-pipeline.md, pending-dist-queue-rootset.md,
node-peer-pump-and-broadcast.md (poll_all clones peer names, sequential
broadcast). [erly-owned]

Exceptions: exception-stacktrace-materialization.md -- stacktrace +
location proplists built eagerly per catch; lazy compact frames +
location-term cache. [likely-open]

persistent-term-read-path.md caveat: store.rs:292 read-lock + copy_into
on get is arena-necessary; only lock elision (snapshot map) is real --
modest, not a headline.

## B. New measurement rows (the harness lacks all of these)

Rows 1-5, 10, 11 are BUILT: `scripts/perf-subsystems.sh` +
`crates/dreamvm-test-fixtures/sources/subsys_*.erl`; first baselines in
`docs/perf/runs/subsystem-baselines-2026-07-10.md` (FAIL: binary_parse 28.8x,
counters 18.6x, etf 5.4x, socket-list 3.75x; PASS: zlib 0.91x, tls 0.58x;
plus a HIGH gen_tcp receive-stall parity finding and a MEDIUM ETF map-ordering
finding). Rows 6-9, 12 remain unbuilt (specs below).

Each row names the workload and the OTP oracle anchor:

1. [BUILT] Socket active/passive packet receive -- TCP echo, {packet,N}, list
   vs binary mode. Oracle: OTP gen_tcp echo, identical byte counts. (Capped to
   one short connection by the receive-stall finding.)
2. [BUILT] TLS record throughput -- ssl:send/recv bulk + active delivery.
   Oracle: OTP ssl bulk transfer. (Same receive-stall cap.)
3. [BUILT] Binary parse pipeline -- 1 MB binary field-by-field via bit-syntax
   + binary:split/match. Oracle: OTP same source.
4. [BUILT] Zlib one-shot + streaming over iodata. Oracle: OTP zlib,
   byte-identical output.
5. [BUILT] ETF round-trip -- term_to_binary/binary_to_term over deep/nested
   terms. Oracle: OTP. (Maps excluded from the crc'd term -- see finding #2.)
6. Dist small-message RTT + RPC -- two-node rpc:call / cross-node
   gen_server:call. Oracle: OTP two-node pair.
7. Process-death fanout -- exit holding many aliases/monitors/links/
   ports/ETS tables/timers. Oracle: OTP exit-signal fanout timing.
8. Trace-active path -- wildcard call_count/call_time/call_memory
   enabled. Oracle: OTP trace throughput delta.
9. File/code cold path -- prim_file:read_line over a large file,
   escript-archive boot, lazy module load. Oracle: OTP.
10. [BUILT] Timer churn -- high-cardinality short timers, heavy cancellation.
    Oracle: OTP start_timer/cancel_timer storm.
11. [BUILT] Counters/atomics contention -- N-scheduler counters:add storm
    (LiveView-diff shape). Oracle: OTP counters. (Run at +S1 and +S4.)
12. QLC composite -- real qlc.beam battery (list-sort + ETS/DETS/Mnesia +
    match-spec + temp-file spill) split from the differential test as a
    scalable perf driver. Oracle: OTP qlc.

## C. Ignore (adjudicated; do not re-mine)

- Already landed / adjudicated on main: jiffy bespoke-AST, arc-B
  double-copy collapse, Process rare-state hoist, inbox signal_count
  cache, compiled match-spec IR, select_val linear scan (deliberate),
  plus the ~20 experiment files main already carries.
- Scheduler/slot seam cluster: covered by the running CurrentProcessSlot
  + wake-hints program (slot-current-context, wakeup-queue-batching,
  registry-send-fast-path, spawn-intent-ready-queue, host-substrate-*,
  port-table-ready-queues, unsafe-arena-exact-roots,
  process-register-frame-layout, process-metadata-small-shape).
- Codegen/IR micro: owned by the codegen-fat lane + docs/perf/ideal/
  (branch-metadata reduction fold = landed batched charges;
  minimal-call-frame-abi, bif-intrinsics-and-jit-handoff,
  no-deopt-jit-profile; external-call-lookup-pre-resolution partly
  addressed by the callext lane).
- NORTHSTAR profile-contract cluster (runtime-profile-contracts,
  typed-kernel-contracts, shape-specialized-terms, monomorphic-worker-
  processes, frozen-code/-persistent-term, deployment-subset-profiles,
  observability-free-profile, message-only-worker-profile, compute-
  scheduling-policy, profiled-ets-storage, binary-representation-
  profiles, research-vm-directions, offline-specialization): trades AWAY
  OTP compat; against v0.7's no-surprises bar. Post-v0.7 at best.
- Cold/rare-path micro with negligible parity payoff: the long tail
  (crashdump/release/epmd/os-mon/prim-tty/system-info/module-info/
  ram-file/debugger/suspend/reload-wire/env-seeding/registry-indexes/
  small-tuple-builders/conversions/phash/bif-wrapper/map-staging/
  process-control-parsing/unicode-chardata/io-formatting/time-unique/
  microstructure/resource-model/logger/observability-hooks/mailbox-
  sweep/atom-name/module-snapshots/ho-fun-drivers/identity-fast-paths/
  tuple-update/persistent-term-write/introspection/pdict-storage/
  erly-seam-notes/prim-file-ipread).
- Attribution-only meta: perf-attribution-counters (worth a glance for
  the disabled-default-counters discipline only), gc-policy notes,
  dirty-work notes, cold-start duplicate, boxed-term-ownership (=arc A).
