# S5: bounded data operations, the OTP way

Status: Selected (outline; the full design and its ADR follow). Owned by the
[performance recovery plan](../plans/otp-performance-gap-closure.md).
Date: 2026-10-18. Builds on the [S2](s2-slot-scoped-storage-access.md) and
[S4](s4-native-frames-and-links.md) designs.

## Outcome

Relations, codecs and short scans cost what OTP's do: equality and term order
decide inside one segment without yielding or charging reductions; codec
continuations hold raw positions while the owning process's heap is fenced
against movement; short `length/1`, `binary:split` and `binary:matches` finish
inline within the budget; a minor collection promotes into old storage and
never rescans it; module literals live in an immutable range that collection
skips and heap accounting excludes.

Targets (2026-10-18 attribution): ETF 398.6M to under 80M instructions per
iteration (historical 26.0M) and reductions equal to OTP's (618.8M to 4.0M for
the run); `=:=` on a 2,000-element list from about 28k to about 130
instructions per element; minor collection proportional to young survivors.

## Parts

### A. Non-yielding relations

`=:=`, `==`, term order and the map-key relation walk raw words with an
explicit stack under the S2 segment, as OTP's `eq()` and `erts_cmp()`
(`erts/emulator/beam/utils.c`) do: no work bound, no root admission per child,
no seen-set hashing, no reductions. The rooted relation engine
(`ComparisonContinuation`, `crates/dreamvm-bif-erlang/src/cmp.rs:139`, through
`owner_map_semantic.rs:2251`) leaves the comparison path. Map operations that
must stay resumable keep their own bounded engine, but share the raw kernel.
The stack lives in the S3 per-scheduler workspace.

### B. Fenced codec continuations

`term_to_binary` and `binary_to_term` keep their slices and their OTP
reduction factors, but a live continuation fences movement of its owner, as
OTP's `erts_set_gc_state(BIF_P, 0)` does (`erts/emulator/beam/external.c`).
Encode writes off-heap, so it never grows the heap. Decode sizes first and
reserves once before it starts writing. While fenced, nothing moves the
heap: no collection, no growth, no inbox import into the heap (arrivals stay
in their Fragment or ingress), and `erlang:garbage_collect/1,2` requests are
answered after the fence lifts. An exit drops the continuation. Frames become
raw words on an explicit stack; the 136-byte frame moves and the per-value
owner re-entry go.

### C. Inline short scans

`binary:split`, `binary:matches` and similar BIFs complete inline when the
input fits the remaining budget and trap only past it, building parts directly
under the segment instead of through a term plan per part.

### D. Preserving minor collection

Young survivors are promoted into old storage in place; old storage is not
rescanned or recopied by a minor collection. BEAM immutability means there are
no old-to-young edges outside named mutation points; the design enumerates
DREAM's (writable binary append, match-context cursors, cold-slot and
record-byte reuse, and any destructive update the compiler emits on fresh
tuples) and either proves each stays young or records it. Promotion and
`fullsweep_after` follow OTP, which also fixes today's non-promotion
divergence in `heap_size`. Whether old storage fits as a B5 section with
header-described capacity, or needs a separate allocation, is the design's
first question; ADR 0058 already directs trying B5 first.

### E. Literal range

An activated literal is a word into a qualified immutable range named by a
B5 descriptor kind. Collection traces through it without copying; heap
accounting excludes it, matching OTP (`erts_is_literal` in `erl_gc.c`). Purge
copies referenced literals into every holder before the range is released, as
OTP's literal area collector does (`beam_bif_load.c`). Same-owner message copy
keeps literal words shared, which removes the literal-origin Fragment sidecar
case from S3's detached path.

## Invariants

| # | Invariant | Holds today? |
| --- | --- | --- |
| D1 | A relation runs inside one segment with no movement. | Needs S2. |
| D2 | A fenced owner does not move until the fence lifts. | Needs B's growth and inbox rules; B5 growth is a move. |
| D3 | No old-to-young edge exists outside enumerated mutation points. | To be proved per mutation point (part D). |
| D4 | Every holder of a literal word is visible to purge. | Needs the holder inventory below. |
| D5 | Collection roots include S4's in-slot native frame records. | Needs S4b. |

## ADRs

A new ADR amending ADR 0041 (a suspended continuation may retain raw words
while its owner's movement is fenced; relations do not yield) and ADR 0049
(the literal-origin vector becomes an immutable skip range; preserving minor
collection inside B5, or a split old space if B5 cannot hold it, with its own
provenance, relocation, failure, accounting and density evidence). The
reduction factors are a parity fix, not an ADR change.

## Interop

See the [interop compatibility analysis](structural-change-interop-compatibility.md),
section S5. The preserving collector roots Rust parent records, the native
mailbox detach session's partial owners and S4's native frame records; literal
purge scans inbox Fragments, parked parents and persistent terms; `OwnedTerm`
values never name the literal range. Rust-side `Decode` and distribution
encoding are unaffected.

## Risk

High for D (a missed old-to-young edge is a dangling word after collection)
and E (purge must find every holder). Medium for A and B: their correctness
rests on S2's borrow discipline, and the latency they give up matches OTP's
own choice. Mitigations: a collection property model with forced minor and
major collections after every mutation-point operation, a fresh-copy oracle,
Miri over promotion, and pinned-OTP differentials on `process_info` heap and
GC keys, `erts_debug:same/2` literal aliasing, purge with live literal holders,
and large-term `=:=` and codec rows.

## Expected gain

ETF 11.8 to about 2.9 (instruction ratio after S1 to S4), parser 2.00 to about
1.70, gen_server 2.01 to about 1.86, and boot through cheaper literal
activation. Literal-heavy code and many processes touching a large literal
gain memory as well as time.
