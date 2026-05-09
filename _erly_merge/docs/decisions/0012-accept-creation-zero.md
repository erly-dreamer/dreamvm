# 0012: Accept creation=0 in identity types

Status: Accepted (amends ADR 0004)
Date: 2026-05-09

## Context

`rizer-symbols` defines the identity types `Pid`, `Port`, and
`Ref` per ADR 0004. Each type's constructor (`Pid::new`,
`Port::new`, `Ref::new`) rejects `creation == 0` with
`ConstructionError::ReservedCreation`. The justification in the
doc comments cites OTP's external-term documentation:

> The value zero is reserved and must be avoided for normal
> operations.

(`erts/doc/guides/erl_ext_dist.md`, `NEW_PID_EXT` section.)

The phase-9 tracing slice surfaced empirical evidence that this
rejection is wrong as a decoder validity rule:

1. **`rizer-ttb` v0.1 fixture generation** failed because
   non-distributed escripts produce trace recordings whose
   pids carry `creation = 0`. The fixture generator was
   amended to call `net_kernel:start([rizer_ttb_fixture,
   shortnames])` before recording so the produced pids would
   carry non-zero creation. The workaround changes the
   recorded process topology (an extra distribution worker
   process, different pid space) -- it does not produce a
   fixture representative of "a non-distributed escript
   recording," only "a non-distributed escript recording with
   net_kernel running."

2. **`rizer-fprof` v0.1 fixture generation** hit the same
   issue and inherited the same workaround.

3. The OTP source confirms creation=0 is **deliberately
   emitted** by the runtime. `erts/emulator/beam/external.c`
   pid encoding (around line 2964), reference encoding
   (around line 3637), and port encoding (around line 3672)
   all set `creation = 0` when `DFLAG_ETS_COMPRESSED` or
   `DFLAG_LOCAL_EXT` is in effect (the same-node /
   ETS-snapshot encodings used inside a single VM). The "must
   be avoided for normal operations" wording in the doc is
   producer-side guidance for distributed encodings, not a
   consumer-side validity rule.

The pattern is: anything that records or replays trace bytes,
ETS snapshots, mnesia DCD/DCL files, or any other artifact
produced by a non-distributed BEAM (or by the local-encoding
fast path on a distributed BEAM) will encounter creation=0
identifiers. Rejecting them at the decoder surface
mistakenly recasts a valid wire-format value as a corruption
indicator.

## Decision

`Pid::new`, `Port::new`, and `Ref::new` accept `creation = 0`.
The `ConstructionError::ReservedCreation` variant is removed.
The `DecodeError::ReservedCreation` variant in `rizer-etf` is
removed (no longer reachable).

Consumers that care about the distinction between
"distribution-emitted" and "local-emitted" identifiers can
inspect `pid.creation() == 0` directly. No typed marker is
added; the `u32` field already carries the information.

The accompanying constructor-error contract remains: invalid
inputs that violate other invariants (e.g.
`Ref::new` with an empty `ids` slice) still error.

## Consequences

- **Decoder honesty.** rizer-etf and any downstream decoder
  now accept the full set of wire-format pids/ports/refs that
  OTP itself emits, including the local-encoding fast path
  values.
- **Fixture generators simplify.** The `net_kernel:start`
  workaround in `xtask::oracle::gen_ttb_fixtures` and
  `gen_fprof_fixtures` can be removed. The fixtures
  regenerate to bytes that match what a real
  non-distributed escript or single-node tool would produce,
  rather than carrying an artefact of the workaround.
- **API surface shrinks.** Removing
  `ConstructionError::ReservedCreation` and
  `DecodeError::ReservedCreation` is a pre-1.0 change (no
  semver obligation per ADR 0007). Consumers that pattern-
  matched on these variants will fail to compile and will
  need to drop the arm; in practice the only consumers were
  rizer-symbols' own tests and rizer-etf's own decoder.
- **No functional regression for distributed recordings.**
  Trace recordings, distribution captures, and EPMD-mediated
  inputs that already carried non-zero creation values
  decode identically.
- **Display formatting.** `Pid`'s `Display` impl
  (`<node.id.serial>`) does not surface creation in any
  variant, so output is unchanged. `Port` and `Ref` display
  formats likewise do not surface creation.
- **Round-trip property tests.** rizer-etf's encode/decode
  round-trip tests gain coverage for the creation=0 case;
  they must round-trip cleanly because the producer emits
  creation=0 and the decoder must accept it.

## What this does not say

This ADR does not add a typed marker (`is_pre_distribution`
or similar). The `u32` creation field is the marker; the
extra type would be cosmetic.

This ADR does not change the encoding side of rizer-etf:
the encoder writes whatever `creation` value the `Pid`
carries, including zero. There is no producer-side rule
that says "rizer must not emit creation=0"; if a consumer
constructed a `Pid` with creation=0 and asked us to encode
it, that is the consumer's choice.

This ADR does not enumerate every place a creation=0
identifier could surface (the trust-model and fixture
discussions live in `docs/stewardship/trust-model.md` and
the per-crate scope docs). It establishes the principle:
identity-type constructors validate structural invariants,
not producer-side stylistic guidance from the OTP docs.

## Amendment relationship

Amends ADR 0004. ADR 0004's core rule (identity types live
once in `rizer-symbols`) is unchanged. This ADR refines the
*content* of those types' invariants: structural invariants
the wire format requires, not producer-side OTP guidance the
wire format permits exceptions to.
