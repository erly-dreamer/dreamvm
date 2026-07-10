# Subsystem first-baselines: networking / TLS / binary / zlib / ETF / timers / counters, 2026-07-10

Lane Z. FIRST hardware-counter baselines for the never-profiled subsystems in
section B of `docs/perf/zeek-distillation-2026-07-09.md`. The harness had no
instrument for any of these before this run. Built the P1-P3 subset (rows
1-5, 10, 11); rows 6-9 and 12 stay specced-but-unbuilt.

- Rig: `scripts/perf-subsystems.sh` (REPORT rig; boot-subtracted
  instructions:u / cycles:u ratios, per-row correctness gate, boot-share
  flag). Same shape as `perf-counters.sh` / `perf-daemon.sh`: both VMs driven
  through their `erl -noshell -eval` front door with the SAME eval string,
  each printing one comparable answer (byte counts + checksums + term
  equality) so every row is also a mini-differential.
- Fixtures: `crates/dreamvm-test-fixtures/sources/subsys_{socket,tls,binparse,
  zlib,etf,timers,counters}.erl`.
- Binary: plain `--release` `dreamvm-cli` at main `b9de7ae5` (the profile in
  the binary_parse section used a `-Cforce-frame-pointers=yes` rebuild;
  frame-pointers cost < 1% and do not move the baseline).
- Method: REPEAT=5, OTP 29.0.1 `+S N +sbwt none`, DREAM default parking.
  instructions:u is the determination (~0.02% under load); cycles alongside.
  Box was busy with sibling lanes throughout.

## Baseline table (REPEAT=5, +S1 unless noted)

Boot subtracted per VM: DREAM 0.843B ins / C BEAM 0.734B ins (+S1).

| row | DREAM ins | OTP ins | ins ratio | cyc ratio | boot-share D/C | verdict |
|-----|-----------|---------|-----------|-----------|----------------|---------|
| binary_parse        | 9.002B | 0.312B | **28.83** | 25.19 | 9% / 70%  | FAIL |
| counters_add @+S1   | 8.114B | 0.436B | **18.63** | 16.15 | 9% / 63%  | FAIL |
| counters_add @+S4   | 8.118B | 0.438B | **18.53** | 16.07 | 9% / 63%  | FAIL |
| etf_roundtrip       | 7.751B | 1.445B | **5.37**  | 9.16  | 10% / 34% | FAIL |
| socket_recv_list    | 1.573B | 0.419B | **3.75**  | 3.77  | 35% / 64% | FAIL |
| timer_churn         | 0.891B | 0.331B | **2.69**  | 2.61  | 49% / 69% | FAIL (soft, boot-dom) |
| socket_recv_binary  | 0.370B | 0.295B | 1.25      | 1.68  | 70% / 71% | soft (boot-dom) |
| zlib_codec          | 2.328B | 2.549B | **0.91**  | 1.15  | 27% / 22% | PASS (parity) |
| tls_record          | 0.593B | 1.028B | **0.58**  | 0.80  | 59% / 42% | PASS (DREAM faster) |

Verdict class = instructions ratio (lower is better; ~1.0 is parity). The
DREAM-slow rows (binary_parse, counters, etf) clear the boot floor easily on
the DREAM side; their OTP side is boot-dominated, but boot subtraction is
exact for instructions so the ratio stands. The networking rows are capped
boot-dominated by the receive-stall (see Parity finding #1) and read soft.

## FAIL-class rows, ranked, with attributions

### 1. binary_parse -- 28.83x (the single worst; profiled)

`subsys_binparse:run/2` makes Iters passes over a 1 MiB binary: a 32-bit
bit-syntax field walk (`<<F:32, Rest/binary>>`, 262144 extractions/pass) plus
`binary:matches`/`binary:split` over a recurring separator. A
`--call-graph fp` profile of the DREAM run (`perf record -F 1999`) attributes
the cost to the FIELD WALK, not the binary BIFs:

| symbol | self% | total% | what |
|--------|-------|--------|------|
| `dispatch::binary::bs_match`         | 9.4% | 30.1% | per-field match-context advance + integer extract |
| `Dispatcher::op_gc_bif2`             | 5.7% | 20.8% | per-field `(Acc + F) band 0xFFFFFFFF` arithmetic |
| `BifTable::dispatch`                 | 6.9% | 14.4% | BIF dispatch overhead |
| `Term as Drop::drop` + `Rc::drop_slow` | 13.1% | ~24% | boxed-term alloc/drop churn |

The `drop_slow` callers are `dreamvm_term::tagged::boxed_alloc` (5.3%),
`dispatch::binary::run_command` (2.7%), and `match_context::get_integer`
(0.8%): each field extraction boxes the `Rest` sub-binary match-context and
the extracted integer, both immediately dropped -> Rc refcount + dealloc
churn. `binary:matches` + `binary:split` together are only ~2% -- they are NOT
the bottleneck. OTP does the same walk in a tight C loop over a match buffer
with unboxed small-ints (~170 ins/field); DREAM is ~3000 ins/field, and the
delta is the boxed match-context + Rc churn on top of interpreted `bs_match`.

LEAD: an in-place / unboxed match-context commit for the aligned integer-field
case (section A "binary-builder-and-match-context: in-place match-context
commit"), plus the boxed-term-churn levers the Wave-4 allocator/slab-pool
lanes target. Highest-value subsystem lever found.

### 2. counters_add -- 18.63x (+S1) / 18.53x (+S4)

`subsys_counters:run/2`: 4 workers x 300000 `counters:add/3` on ONE shared
write_concurrency index. Two observations:

- The ratio is IDENTICAL at +S1 and +S4 (18.63 vs 18.53). The gap is a
  per-op COST problem, not a contention-SCALING problem -- adding schedulers
  neither helps nor hurts DREAM relative to OTP. This directly corroborates
  section A: `counters.rs:292` all ops SeqCst, and `counters.rs:218` builds a
  fresh `ok` atom on every return (1.2M atom-table interactions here).
- LEADS (section A, S-M): cache the `ok` result atom, review the SeqCst
  ordering (Relaxed/AcqRel where the semantics allow), and a sharded/padded
  write_concurrency backend. The +S1==+S4 result says start with the per-op
  atom + ordering cost, not the sharding.

### 3. etf_roundtrip -- 5.37x (cyc 9.16x)

`subsys_etf:run/1`: term_to_binary/binary_to_term over a deep-list +
large-proplist + bignum + binary term, Iters passes. The cycles ratio (9.16x)
is far worse than instructions (5.37x) -- a stall/layout signal on top of the
instruction gap (per `perf-counters.sh` diagnostics: lower instructions with
worse cycles = layout/alloc stalls). LEAD: section A
`term-native-etf-codec` -- the round-trip goes through an intermediate
`erly_etf::Term` tree (`dreamvm-etf/src/codec.rs`); a Term-native codec skips
the second tree copy. Not yet profiled (binary_parse was the single-worst
budget); worth a fp profile in a follow-up lane.

### 4. socket_recv_list -- 3.75x

List-mode payload delivery conses one term per byte (section A
`socket-port-receive-pipeline`: "LIST MODE CONSES ONE TERM PER BYTE"). The
binary-mode twin is only 1.25x (and boot-dominated), so the 3.75x is the
list-consing tax specifically. Capped small by the receive-stall, but the
DREAM-side boot-share (35%) is low enough that the signal is real.

### 5. timer_churn -- 2.69x (soft, boot-dominated)

`subsys_timers:run/1`: N start_timer + N/2 cancel + N/2 fire. DREAM boot-share
49% -- boot-dominated, so read as a soft ">2x". Corroborates section A's
timer-cardinality lever (HashMap + BinaryHeap, cancel leaves tombstones) but
needs a larger N to firm up; the 300 ms firing delay bounds how tight the
per-run wall gets. Follow-up: raise `TIMER_N` on a quieter box.

## Parity-or-better rows

- **zlib_codec 0.91x** -- DREAM at parity (slightly fewer instructions,
  slightly more cycles). The gzip one-shot + streaming-deflate output is
  byte-identical to OTP (the rig's round-trip crc matched and the compressed
  sizes matched). No lever needed; the section A zlib-buffering ideas are not
  worth a lane on this evidence.
- **tls_record 0.58x** -- DREAM FASTER than OTP. One TLS connection is
  handshake-dominated at this (stall-capped) size, and DREAM's rustls-backed
  handshake beats OTP's pure-Erlang `ssl` handshake. Record throughput itself
  is under-sampled here (see finding #1); the number is a handshake-path
  signal, not a bulk-record signal.
- **socket_recv_binary 1.25x** -- soft; 70% boot-share. Directionally near
  parity for the binary passive-recv path but too boot-dominated to rank.

## PARITY FINDINGS (loud)

### Finding #1 -- gen_tcp receiver stalls under sustained one-directional load (HIGH)

**RESOLVED 2026-07-10 (task #32).** NOT a deadlock and NOT the socket layer: a
~10 ms per-op idle-poll tax in the escript / `erl -eval` boot-eval driver (every
socket trap waited out one poll interval instead of waking on the
trap-completion notify), PLUS a distinct accept-inherited active-mode hang. Both
fixed; see `docs/perf/runs/gentcp-deadlock-fix-2026-07-10.md`. The attribution
below (socket trap re-poll / delivery-registry) was on the right thread but the
mechanism was the boot-eval driver's blind `thread::sleep`, not `park_for_io`.
The characterization is kept as the historical finding.

DREAM's `gen_tcp` receiver DEADLOCKS when a sender streams a modest volume
one-directionally. Minimal repro (plain `gen_tcp`, no fixture):

- A client streams 64-byte packets under `{packet, 4}` to a server that
  `gen_tcp:recv`s them. The server advances in lockstep with the client to
  ~50 packets, then BOTH stall: the receiver's `recv` stops returning buffered
  data and the sender's `send` blocks on TCP backpressure. Exact stall at the
  52nd packet, reproducibly.
- NOT single-scheduler, NOT same-VM: reproduces at `+S1`, `+S2`, `+S4`, and
  with client and server in SEPARATE VMs over loopback.
- NOT packet-mode-specific: `{packet, 0 | 2 | 4}` and active mode all stall.
- It is pipeline-depth, not a fixed count: large packets (>= 50 KiB) that
  force the sender to block per-send (no backlog) flow fine up to ~60 frames,
  but 100 x 100 KiB stalls; 8 sequential short connections on a reused
  listener stall 0/3. OTP handles 2000+ packets in-VM trivially either way.

This CONTRADICTS `docs/known-limitations.md`, which scopes the "gen_tcp
reader-starvation" residual to a DREAM ssh *client* vs a *foreign* daemon
under load and asserts "Loopback and DREAM-as-daemon paths are unaffected."
This repro is plain loopback gen_tcp, multi-scheduler, DREAM-both-ends -- so
the limitation is materially broader than documented. It was latent because
the Phoenix request/response path (the only tested gen_tcp shape) never streams
tens of packets one-directionally, and no networking perf run existed until now.

ATTRIBUTION (code-read, not a fix): the passive framed-recv path
(`crates/dreamvm-bif-inet/src/resource.rs::socket_recv_framed`) retains
leftover bytes and refills correctly in isolation -- the stall is upstream, in
how the scheduler re-polls the socket trap future once unread data piles up
(consistent with the documented reader-starvation and section A's "delivery
registry drains under a shared lock"). A hang, not a slow path, so no fp
profile applies; the characterization above is the attribution.

IMPACT ON THIS LANE: rows 1-2 (socket, TLS) are capped at ONE short
sub-stall connection, which is boot-dominated. The baselines are reported with
the boot flag; a proper bulk-throughput number for these rows is BLOCKED until
this is fixed. This is the highest-value networking finding of the lane --
worth more than the capped numbers.

### Finding #2 -- ETF map-pair ordering (ADJUDICATED: NOT A BUG, task #33)

Original claim: `term_to_binary` emits atom-keyed flatmaps and > 32-entry maps
in a different pair order than OTP. RESOLUTION (OTP-source verified, byte-match
proven): this compared DREAM against the WRONG oracle. OTP has three distinct
map orders, only one of which is reproducible:

- plain flatmap, atom keys: OTP sorts by ATOM-TABLE INDEX
  (`erts_cmp_flatmap_keys` = `key_a - key_b`, `erl_utils.h:267`), i.e. atom
  interning order -- NOT name order and NOT stable across OTP node restarts.
- plain hashmap (> 32): OTP emits HAMT hash-traversal order
  (`external.c` `enc_term` `ENC_HASHMAP_NODE`), reproducible only by cloning
  erts's map hash + node layout.
- `[deterministic]` (any map): OTP sorts by `CMP_TERM` (`map_key_compare`,
  `external.c:3201`) = term order, atoms by NAME (`erts_cmp_atoms`,
  `erl_utils.h:193` = lexicographic UTF-8 bytes, shorter-prefix-first).

DREAM's `dreamvm-term` sorted-map invariant makes `term_to_binary` ALWAYS emit
canonical term order, which is byte-identical to OTP's `[deterministic]` for
every class (verified against OTP 29.0.1 goldens: atom flatmap, > 32 atom HAMT,
prefix/length atom ordering `a<ab<abc<b`, large int map). It is deliberately
NOT equal to OTP's plain order, which is unspecified and (for atom flatmaps)
not even reproducible OTP-to-OTP. Matching OTP plain would make DREAM's output
non-canonical and require forking erts map internals -- wrong on both counts.
`[deterministic]`, the only order a cross-VM content-address can rely on,
already matches. No encoder change; coverage extended
(`crates/dreamvm-etf/tests/term_to_binary_map_order.rs`,
`dreamvm-bif-erlang/src/term_to_binary.rs`). Full write-up + citations:
`docs/perf/runs/etf-map-order-parity-2026-07-10.md`.

## Unbuilt rows (specs intact in the distillation doc)

- Row 6 (dist small-message RTT + RPC), 7 (process-death fanout), 8
  (trace-active path), 9 (file/code cold path), 12 (QLC composite) -- OUT of
  this lane's P1-P3 scope; specs left in section B. Rows 6-8 are the natural
  next networking/observability wave; row 9 pairs with the file lane; row 12
  is a differential-test split.

## Integration risks

- New fixtures only (`subsys_*.erl` + `.beam` + provenance) and a new script +
  two doc edits; no Rust/VM code touched. `just gate` (fmt/clippy/layers) is
  unaffected; `check-fixture-provenance` needs the provenance refresh that
  ships with the fixtures.
- The socket/TLS rows can stall under heavy load even at the capped size
  (the stall threshold is fuzzy). The rig wraps every eval in `timeout 120`,
  so a stalled row surfaces as a CORRECTNESS MISMATCH (empty DREAM answer) and
  sets exit 1 rather than hanging the sweep -- re-run a flaky networking row
  before trusting a mismatch.
- TLS row needs `openssl` on PATH (cert mint) -- the rig checks and errors
  clearly if absent.

## Recommended wave-4 lanes (from these baselines)

1. binary_parse (28.8x): unboxed/in-place bit-syntax match-context commit for
   aligned integer fields + the boxed-term-churn allocator work. Top lever.
2. counters_add (18.6x): cache the `ok` result atom + review SeqCst ordering
   FIRST (the +S1==+S4 result says per-op cost, not sharding).
3. etf_roundtrip (5.4x, cyc 9.2x): Term-native ETF codec (skip the second tree
   copy); fp-profile it first.
4. gen_tcp receive-stall (finding #1): a correctness/parity fix that also
   UNBLOCKS a real networking throughput baseline -- prerequisite for rows 1-2
   being more than boot-dominated.
