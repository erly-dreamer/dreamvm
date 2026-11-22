# BEAM compatibility: OTP parity

DREAM runs BEAM bytecode on a Rust implementation. A `.beam` file loaded by
DREAM should produce the same observable result as it does on the pinned OTP
release unless it explicitly uses an additive DREAM feature. The goal is OTP
parity of observable behaviour, not a re-implementation of ERTS's internals.

## Observable contract

Compatibility includes:

- bytecode execution, pattern matching, arithmetic, comparisons, calls, and
  exception handling;
- mailbox and selective-receive ordering, links, monitors, aliases, exits, and
  process lifecycle;
- BIF results, exceptions, side effects, and scheduler-visible behavior;
- ETF and Erlang distribution framing, handshakes, atom caching, ticks, and
  connection-loss behavior;
- module loading, `on_load`, code versions, purge behavior, and hot-code
  replacement; and
- behavior used by standard OTP libraries and tools, including details that
  are observable even when the public documentation is incomplete.

DREAM extensions must be additive. Native Rust processes, typed Rust APIs,
alternative execution homes, tracing, and JIT compilation may add capability;
pure BEAM code must continue to observe BEAM semantics.

This rules out plausible-but-wrong return values, private variants of canonical
formats, and optimizations that change results or ordering. Performance does
not justify a compatibility regression.

## Verify behavior against OTP

The pinned OTP source tree and the published OTP documentation are
the authorities. When a design or fix depends on OTP behavior, cite the module
or source function that establishes it. A precise source reference in the
commit message lets a future maintainer repeat the investigation.

If source and documentation leave an ambiguity, use a small reproducible probe
against the pinned OTP toolchain. Do not infer protocol or error behavior from
memory.

## Differential tests

Every crate whose behavior must match OTP needs a differential oracle or an
equivalent direct comparison, as required by ADR 0008. Curated cases should
cover meaningful boundaries and error shapes. Property tests complement those
cases by exploring broader input spaces; they do not replace the reference
implementation.

The oracle belongs to the observable behavior, not to each internal provider,
feature-gated precursor, or authority layer on the path. An implementation-only
move does not require a duplicate fixture when an existing differential case
still reaches the changed production boundary. A newly reachable call shape,
result, exception, ordering rule, or side effect does require reference evidence
that covers that difference. At an integrated authority cut, show that the
maintained comparison reaches the new authority rather than merely testing a
helper with equivalent-looking logic.

When an oracle fails:

- Determine whether DREAM changed, the pinned OTP release changed, or the
  oracle generator is wrong.
- If DREAM diverged, fix DREAM and keep the reference output unchanged.
- If a deliberate OTP bump changed behavior, review the generated diff and
  update DREAM or document the supported-version distinction before accepting
  the new oracle.
- If OTP appears to have regressed or is ambiguous, reduce the case and follow
  the upstream process in [ecosystem citizenship](ecosystem-citizenship.md).

Never regenerate an oracle merely to make a failing test green.

## BIF outcomes

For a call supported by the pinned OTP build, DREAM either implements the same
behavior or reports a visible compatibility failure while the implementation
is being completed. It must not return a fabricated value that happens to have
a plausible shape.

An explicit `notsup` is appropriate only when the reference build also lacks
the capability, the platform cannot provide it and OTP exposes the same
platform distinction, or a maintained limitation names the temporary gap.
The standard-OTP-success/DREAM-failure sweep must remain empty for the release
surface.

## Implementation freedom

DREAM may choose different data structures, scheduling internals, allocation
strategies, diagnostics, and instrumentation. When a choice is not observable
to BEAM code or standard tools, clarity and performance decide it. When the
choice is observable, match OTP's observable behaviour and add a test.

Copying OTP's internal mechanisms locks DREAM into OTP's designs, and an exact
re-implementation of ERTS is not a goal. Some quantities OTP documents as
unspecified, implementation-dependent or non-deterministic, and they do not
become parity targets because a probe can read them:

- map iteration order (OTP's own atom-keyed order varies between VM starts);
- exact reduction counts and time-slice boundaries;
- GC timing and frequency;
- heap sizes;
- internal hash values;
- `erts_internal` details.

For these, DREAM keeps its own design and differential tests compare behaviour:
expensive work stays bounded and preemptible, memory grows and is reclaimed
comparably, and unspecified order is normalised. The subsystem-by-subsystem
reference of intentional side-effect and introspection differences lives in
[otp-implementation-differences.md](../reference/otp-implementation-differences.md),
alongside open parity gaps and crash-avoidance fixes in
[otp-parity-gaps.md](../reference/otp-parity-gaps.md).

### Three-bucket decision rule

When evaluating an OTP detail or a failing differential probe, classify it into
one of three buckets before changing code:

1. **Observable specification and `.beam` or wire boundary (must match):**
   documented language and BIF results/exceptions, causal signal and message
   FIFO (including native NIF sends ordered with caller signals), ETF and
   distribution wire framing (`[deterministic]` map order, `18/32/32`-bit wire
   reference numbers, cross-node `(serial, number, node)` PID ordering required
   by `global:sync/0`, portable `phash2` values), and private BIFs or tuple
   arities directly called or pattern-matched by unmodified OTP `.beam` bytecode
   (`code_server`, `erts_code_purger`, `erts_literal_area_collector`,
   `erl_debugger`, `prim_buffer`, `ets:repair_continuation/2`). Serve the
   boundary with DREAM's cleanest Rust state machine rather than C structs.
2. **Convergent first-principles design (keep when simplest and fastest):**
   designs DREAM chooses on its own engineering merits, such as pointer-free
   61-bit `TAG_SMALL` and `(SpaceId, word_idx)` `RawWord`s, per-scheduler
   `XRegFile` windows, a `4,000`-reduction turn budget, pre-work chunked BIF
   continuations for large inputs, lazy `(mod_id, pc)` stacktraces, 32-way
   bitmap `HAMT`s, per-function Cranelift JIT compilation, and truthful
   `RegionOwner` / `OriginAlloc` byte accounting.
3. **Unforced ERTS internal costumes (anti-goals; decline and remove):**
   crash-dump boot atom tables, 60-bit small-integer clamps, shadow C word-size
   ledgers (`OtpExtent`, `place_message_as_otp`, `S_REDZONE`), 16-way `Eterm`
   hash transcoding, post-hoc fake trap parking (`PaidWork`, `bif_return_trap`),
   extra billing-only term walks (`term_to_binary_units`,
   `send_copy_reductions`), C process-dictionary or AVL static-stack mirrors,
   and deleting fast Rust BIFs (`lists:seq`, `counters:add`) so GC timing or
   wrapper call counts match ERTS.
