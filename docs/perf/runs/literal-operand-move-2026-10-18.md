# Literal operand move without leaving the instruction, 2026-10-18

Release build (`cargo build --release -p dreamvm-cli`, default features, so the
bounded native-code candidate is active). Counts are `instructions:u` per loop
iteration from `scripts/perf-rigs/op-cost-instructions.py`. Two binaries from
one worktree: base `810315759`, and `2b090028d` with fix C.

## Result

| row | base | fix C |
| --- | ---: | ---: |
| `lit_tuple` (`noop2({v,{3,a}}, y)` in a native-candidate loop) | 16,547 | 10,267 |
| `lit_list` (a 50-element literal list argument) | 16,480 | 10,175 |
| `lit_atom` (atom argument, control) | 11,985 | 12,034 |
| `trav_local` (unrelated control) | 9,242 | 9,260 |

A literal argument call falls by about 6.3k instructions, 38%, and costs less
than the atom-argument loop whose shape differs (the control rows did not move).
Reductions per call went from 28 to 43 (and 52 for a 100-element list) to
OTP's count; the literal-operand differential
(`dream_literal_operand_slot_diff.rs`) pins that: eight literal shapes charge
OTP's reductions relative to a call with no literal and open at most a few
slots per 1,000 iterations.

`compile:file("orddict.erl", [to_kernel, binary])`, release, reductions of the
compiling process: 24,541,278 to 23,219,874 (-1.32M, as designed), slot
openings 41,879 to 41,718. Slot openings barely move because the yielding BIF
slices own them (fix A in the design record).

## What changed

- A move of a compound literal this process has already copied asks the term
  lender for the reused word first, a pure read of the literal-origin metadata,
  and writes it to the destination register in place. No holder, no scheduler
  settlement, no charge.
- A miss (never copied, or the copy moved by a collection) declines into the
  unchanged installing path, which copies the literal and records the origin.
  The probe therefore touches each shape once after its collection.
- The per-step charge of the origin lookup's binary search is gone, which made
  the same move cost 29 or 41 reductions depending on the module.

## Not done

Sharing the module's literal fragment directly from registers (design C2) stays
undone: it needs an ADR, and the first-touch copy it would remove is about 8%
of materializations in the compile.
