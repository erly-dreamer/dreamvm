# Immediate atom/pid/port packing -- the narrow-Term residual (secondary)

> **The keystone already shipped.** The narrow-`Term` 56->8 byte tagged-word
> flip (N3 step 4) LANDED -- commit `cb7eaadb`, `Term(u64)`, compile-time
> `assert!(size_of::<Term>() == 8)` (`crates/dreamvm-term/src/term.rs:454`). N0
> (`d022e6a2`) through N5 magic refs (`550970fb`) are all in git. This seed is
> the *deferred residual* the ADR carved off "off the fib critical path," NOT the
> flip. The flip closed the per-proc memory floor (~4.0 kB/proc, ~1.7x C BEAM)
> and banked the immediate-small-int clone win (100% of fib's clones). The
> dominant remaining dispatch lever is the JIT ([[jit-tier2]]), which
> narrow-`Term` unblocked.

- **Lever**: fill the reserved immediate tags `0b011` (atom) / `0b100` (pid) /
  `0b101` (port) so atom/pid/port `Term`s are word-immediate instead of
  heap-boxed -- the second-most-common term class after small int. Plus the
  trivial N4 bignum/float boxing perf guard.
- **Branch**: `perf/narrow-term-immediate-identity` (prefer this over
  `perf/narrow-term-tagged-word`, which implies the flip is pending).
- **Status**: not-started. Gated on a global atom registry (sub-chunk 1).

## Current state

`tagged.rs` tag map: `0b000` boxed, `0b001` cons, `0b010` small `i61`, `0b110`
special (NIL/NON_VALUE), `0b111` = `TAG_MOVED` (the C4 collector's from-space
forwarding mark -- **so `0b111` is NOT free**). The reserved `0b011`/`0b100`/
`0b101` are declared unused (`tagged.rs:26,30-31`). atom/pid/port stayed BOXED at
N3 -- the as-built deviation (ADR `0013:537-560`, `dreamvm-term.md:255-270`).
The `NodeIndexTable` pack/unpack for pid/port (N2, `node_index.rs`) is already
built and SAFE; `AtomIndex::packed_low40()` exists but `from_packed_low40()` was
deliberately NOT added (it needs a registry, `dreamvm-term.md:606`).

**The structural blocker**: immediate atom/pid identity needs a process-global
`index -> Arc<str>` resolver reachable from `Term`'s **table-free**
`Eq`/`Ord`/`Hash`/`Display` trait impls. `dreamvm-atom-table` is a per-runtime
sharded instance needing `&self` -- unreachable from a trait impl with no
context. This is exactly why N3 deferred immediate atoms.

## Hypothesis

atom-keyed and pid-keyed hot paths (guard tests, `case` on atoms, message-tag
matching, monitor/registry lookups) still pay a boxed deref + `Arc` refcount on
every clone/drop. Making them immediate turns those into word-moves -- the same
lever that worked for small int, applied to the second-most-common class. A
**dispatch-density** contribution. **Honest magnitude bound**: off the fib
critical path (fib has no atoms); payoff is on atom/message-bound workloads
(gen_server tag matching, presence, pingpong), NOT fib. Will not close the 18x
or the 3x floor alone -- secondary to the JIT and the R6 scheduler lever.

## Sub-chunks

1. **(XL)** global atom registry reachable from trait impls -- the load-bearing
   blocker. A process-global `AtomId -> Arc<str>` resolver `Term::{eq,cmp,hash,
   fmt}` can reach without `&self`. Design axes: where it lives (`static
   OnceLock`? thread-local install at scheduler entry?), generation/eviction (a
   stale generation must not collapse two atoms to one word), multi-runtime
   isolation. **Likely its own mini-ADR.** Everything else blocks on it.
2. **(M)** atom immediate encode/decode (`0b011`); add `from_packed_low40()`.
3. **(S)** untabled-atom carve-out -- untabled atoms have no registry entry, must
   stay boxed; only table-resolved atoms go immediate.
4. **(L)** the `ReprView::Atom` borrow wrinkle -- an immediate has no backing
   storage to borrow; either change the arm to by-value (re-churns every atom
   match site, re-opening the blast radius N3 closed) or stage a per-`view()`
   scratch. This dominates the call-site cost; prefer scratch-backed borrow.
5. **(L)** pid immediate (`0b100`) via `pack_pid`/`unpack_pid`; creation
   recovered from the node table; oversized/external pids fall back to boxed.
6. **(M)** port immediate (`0b101`), same mechanism, narrower fields.
7. **(M)** collapse the `normalize_*_for_lookup` shims (pid/port keyed on the
   packed word -> dissolve onto `RefKey` in bif-erlang/timer/distribution).
8. **(M)** golden-vector oracle gate + Miri on the new tag arms + the full
   ADR-0008 `.beam` differential pass.
9. **(S)** N4 bignum/float boxing perf guard (independent) -- criterion on
   factorial; a small-float fast path would want a tag, but `0b111` collides with
   `TAG_MOVED` -- flag before pursuing.

## Attribution target

The atom/pid/port clone/drop component of the **18x reduction-density** lever
(NOT the small-int component, already banked; NOT GC). A/B (flip-isolated):
`perf-throughput.sh` gen_server (atom-tag bound) + ring (pid-bound); **fib is the
negative control** (no atoms -- must not regress). App-latency rig: pingpong +
presence (atom/message-tag heavy), watch the reduction ratio. `perf-spawn-rss.sh`
(a pid-heavy table should shed the per-pid `Arc<str>` node atom).

## Risks

- The `ReprView` borrow wrinkle (sub-chunk 4) is the real blast radius.
- GC classify: new immediate tags must be added to `classify` (`tagged.rs:207`)
  as no-op immediates, or a tagged atom word is misread -> UAF (the GAP-9
  cautionary tale).
- Bit budget: pid packs `node_index:24 | serial:16 | id:21` = 61 bits exactly,
  no slack -- overflow must box; boxed-vs-immediate must compare/print/encode
  identically (differential-tested).
- `0b111` is taken by `TAG_MOVED` (GC) -- N4's float-tag idea collides.

## Dependencies / sequencing

Narrow-`Term` (N0-N3) was the *gate* on the JIT; that gate is now CLEARED. This
immediate-identity chunk is **parallel to the JIT, not upstream of it** -- it
unblocks the `normalize_*` shim collapse + the last OTP-fidelity gains (immediate
local pid/port matching OTP's `_TAG_IMMED1_PID/PORT`). Given the magnitude bound,
**the JIT and R6 take priority for v0.7**; this lands when the global-atom-
registry design is independently motivated (it also helps `~p`/ETF atom paths).

## Safe/unsafe

Extends the canonical `tagged.rs` unsafe kernel (new immediate tag encode/decode
is `u64` bit-twiddling). **Governed by ADR 0013 section 4, NOT ADR 0009** -- a
foundation-representation continuation under the audited-kernel posture
(Strict/Exposed Provenance, Miri in CI, golden-vector oracle), not the
feature-gate-plus-benchmark model. The bit-twiddling on immediates is itself safe
(no deref). Safe default = the boxed-payload fallback (already shipped). The
global atom registry (sub-chunk 1) stays safe Rust; if it needs `unsafe` for the
no-context trait reach, that is a *new* ADR decision.

## DOC-ROT TO FIX (surfaced by this research)

`docs/perf/status.md`, `docs/design/02-roadmap.md`, and
`docs/perf/runs/app-latency-2026-06-30.md` still call the 56-byte boxed `Term`
"the root cause" / "the single biggest remaining lever." That language predates
the flip and is now FALSE (`size_of::<Term>()==8` is compile-asserted). Corrected
in the perf-home rebuild; tracked here so the lesson is durable.
