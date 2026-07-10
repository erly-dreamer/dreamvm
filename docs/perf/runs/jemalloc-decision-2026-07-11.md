# The jemalloc default decision -- 2026-07-11 (ADR 0028 increment 1)

The verification battery behind the allocator flip that ADR 0028's
term-build-arena adjudication called for (the pooling allocator owns
the boxed-build residual). Note the history: #42 decided NO-FLIP for
MIMALLOC earlier the same day, with the recorded re-open trigger "a
term-model change shifts the alloc profile materially" -- ADR 0028 is
that trigger firing.

## The battery (instructions:u, committed rigs, one coherent run per
binary; default = main @ d3a29f06, jemalloc = `--features
alloc-jemalloc` same commit)

| row | default | jemalloc | delta |
| --- | ---: | ---: | ---: |
| jiffy_encdec | 14.969B | 11.643B | **-22.2%** |
| etf_roundtrip | 9.782B | 8.891B | **-9.1%** |
| timer_churn | 4.083B | 3.750B | **-8.2%** |
| tls_record | 1.528B | 1.475B | -3.5% |
| gen_server | 28.891B | 28.153B | **-2.6%** |
| socket_recv_binary | 2.179B | 2.132B | -2.2% |
| zlib_codec | 2.327B | 2.284B | -1.8% |
| ring | 7.156B | 7.031B | -1.7% |
| crypto_hash | 3.653B | 3.605B | -1.3% |
| fib / mutual / tailchain / binparse / aead / zstd | -- | -- | neutral (<=0.5%) |
| counters_add | 45.103B | 45.475B | +0.8% |
| mix compile (4 rounds) | 46.44-46.64B | 47.20-47.71B | **+2.1%** |
| socket_recv_list | 20.148B | 21.131B | **+4.9%** |

RSS spot (etf row, ru_maxrss): 210.4MB -> 213.1MB (+1.3%, flat); the
2026-07-10 allocator experiment already established jemalloc
at-or-below baseline on big heaps (the leaner-RSS pick).

## The allocator split-profile finding

mimalloc and jemalloc WIN DIFFERENT ROWS: mimalloc -7.0% on mix
compile but +5-14% RSS uniformly; jemalloc -22/-9/-8% on the
term-churn rows (jiffy/etf/timer) with flat RSS but +2.1% on mix
compile and +4.9% on socket_recv_list. Neither dominates glibc
everywhere; each dominates it where its size-class profile fits.

## DECISION (delegated flip authority): default flips to jemalloc

Rationale: the flip operationalizes ADR 0028 -- the allocator IS the
term-build-residual mechanism, and jemalloc's wins land exactly on
the rows that program targets (the NIF/codec/timer churn + the
gen_server/ring machinery share), with RSS safety fitting a
long-running server VM. The counterweights are small, explained
(size-class fit: the compile row's many small short-lived allocs
favor glibc tcache; the socket-list row's slab-heavy cons churn maps
worse), and both rows' real levers are the JIT / process-row
programs, not the allocator. mimalloc remains a supported OPT-IN for
compile-heavy workflows (its -7% there is real); the flags coexist.

EXECUTION GATE (owed before the flip commit lands): the FULL
acceptance battery on the jemalloc-default binary on a CLEAN box (the
N=CPU default-flip lesson), plus `just gate` + workspace sweep on the
flipped default. Tracked as its own task; the flip is one Cargo.toml
default-features edit + this doc + ADR 0028 status.
