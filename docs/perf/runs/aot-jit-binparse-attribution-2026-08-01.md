# AOT and JIT binary-parse attribution: 2026-08-01

This run closes the first native-code observability experiment with a negative
shared-codegen result. The same exact `subsys_binparse:walk/2` definition ran
through retained AOT and the live JIT, but its generated body accounted for
only 0.65% and 1.22% of sampled cycles. Binary-match helper and term-ownership
work dominated both profiles. No guard or type-fact optimization clears the
two-percent opportunity gate, so this cost belongs to the match-context and
term-ownership boundary rather than to a new compiler specialization.

The result is still useful. It proves that the AOT diagnostic product can join
one real static definition to the corresponding live JIT definition, explain
their shared lowering, distinguish backend policy, and route a large
DREAM-to-OTP gap without changing code solely because the gap is large.

## Subject and environment

The subject was the committed `subsys_binparse.beam` fixture, raw-BEAM digest
`561b291175dc9743d89d3e7b49d4249a0d7b77a7cc51a059ebc7be1dba4d9317`.
The selected definition was `subsys_binparse:walk/2`, Entry label 7, ordinary
recipe. Its workload walks a 1 MiB binary as 32-bit big-endian fields for 200
iterations and also runs the fixture's `binary:matches/2` and
`binary:split/3` checks.

The host was Linux 7.1.3 on an AMD Ryzen AI MAX+ 395 with 32 logical CPUs. All
CPUs reported the `powersave` governor. No other build, test, agent, or
benchmark ran during the profiles and alternating measurements. The one-minute
load average after the campaign was 1.68; the generated release build had
completed before measurement. Tool versions were:

- rustc and Cargo 1.94.0;
- Cranelift 0.133.1;
- perf 7.1.1-1; and
- GNU objdump 2.46.1.

DREAM AOT, DREAM JIT, the interpreter control, and pinned OTP 29.0.1 all
returned `{1048576,33816576,4096,4097,1044480}` for the reduced correctness
call before measurement.

## Matched diagnostic capture

The maintainer capture command was:

```console
cargo xtask capture-native-code \
  crates/dreamvm-test-fixtures/fixtures/subsys_binparse.beam \
  --runtime-manifest <generated-otp-profile-artifact.manifest> \
  --entry-label 7 \
  --role entry \
  --output <empty-diagnostic-directory>
```

Both records used comparison digest
`242486cb161ee74c9ef07211bc78abf40a27ef211755b45b84bf1f1d907a3f06`.
The inspector established these shared values:

- canonical completed-CLIF SHA-256
  `dc33ddf9f24b7ae09eba2e383a6ff3662c6df65fe42c79f2327ca17c65efbb16`;
- raw completed-CLIF SHA-256
  `5900a7280f755c7c993750a5725553cb7350423fb273a6b572b5cb2638c27c34`;
- the exact ordinary recipe, source table, MFA navigation, and definition
  identity; and
- the same semantic decisions: `BsStartMatch` and `BsMatch` helper calls,
  bit-syntax command material, emitted type, bounds, shape, and small-integer
  guards, available small-integer facts, deopt exits, yield, and return.

The producer evidence remained truthfully different:

| Product | CPU and code model | VCode SHA-256 | Machine bytes | Machine SHA-256 |
| --- | --- | --- | ---: | --- |
| Static AOT | baseline ISA, PIC | `d54cdd480cb63b9864f83e96ec23b4bbbc2b9a125ca471153d7fd6aecbf10931` | 744 | `e503f8e70d0d49747854a321b4148dbe5c9c67de9f0732fa93ce44dfd0fa09a7` |
| Live JIT | host ISA, non-PIC | `e3c9985cbbacc0b2b8f5dfdfe302adf3b75e6b9914fd17c7deaada008790460d` | 696 | `8057ebc14c0f9fcef949bcc9a64e3595c8e344ee6fe9af495f476d4f94b93aaf` |

The canonical static and live record SHA-256 values were
`2c0680440c1fa983dfc07751370268a83f9090391c061efd92c468945d327d25`
and
`58fce81950413bdcc78d005acad13df58575dcf361917a0fb126abee355912bd`.
The raw records remain the authority for every source range, compiler flag,
runtime fingerprint, byte, relocation, and disassembly line.

## Linked AOT proof

A production `dreamvm build` assembled an OTP-profile application containing
the exact fixture:

```console
dreamvm build \
  --manifest <input>/dream.build.toml \
  --eject <generated-project> \
  --output <generated-dreamvm>
```

The generated project retained the comparison-digest-named manifest and
object. Their SHA-256 values were:

| Artifact | Bytes | SHA-256 |
| --- | ---: | --- |
| Manifest | 740 | `9e2d9971dd684747cb9bf274135ba59b8ec3128555298133bddd949a4d68fc0a` |
| Object | 2,264 | `b52257ac9f84db837a8dfa2ede06cb847781e4f31b43f4b188bbd8c8c0642edd` |
| Generated executable | 119,066,416 | `7a99b3cee7c90c2ddf981fadcdd4b1007fabb099835572b160050fb1d95bbcb6` |

`perf record -F 1999 -e cycles:u --call-graph fp` resolved the executing static
symbol as
`dream_aot_f01_a242486cb161ee74c9ef07211bc78abf40a27ef211755b45b84bf1f1d907a3f06_e00000007_r00`.
The stock release profile resolved the corresponding live symbol as
`dream_jit_f01_n0000000000000009_e00000007_r00`. These names, the matching
result, and the profiles prove retained-static and live-JIT activation instead
of inferring a tier from build configuration.

## Profiles

Both profiles sampled user cycles at 1,999 Hz with frame-pointer call graphs.
The generated AOT profile retained 10,535 samples, and the live JIT profile
retained 10,168 samples. No samples were lost.

| Self cost | Retained AOT | Live JIT |
| --- | ---: | ---: |
| `Term::copy_into` | 29.18% | 22.96% |
| thread-local arena access | 15.84% | 17.47% |
| bit-command execution | 8.90% | 10.75% |
| boxed-term drop | 8.98% | 9.50% |
| `clone_leaf` | 6.26% | 6.75% |
| `shim_bs_match` | 6.39% | 5.27% |
| interpreter slot loop | 4.71% | 4.68% |
| selected generated body | 0.65% | 1.22% |

The selected code has visible guards and helper calls, but removing every
cycle in the generated body would still fall below the two-percent gate on
both tiers. That is a generous ceiling, not a forecast for removing one guard.
The previous same-binary type-fact comparison was also neutral at -0.0030% of
instructions. A new fact consumer is therefore rejected for this subject.

The larger opportunity is the boxed bit-match context and the ownership work
below `shim_bs_match`: copying, cloning, command execution, arena access, and
drop. That is a runtime-helper and `dreamvm-term` representation problem. It
may eventually benefit both native tiers, but it requires a separately
designed helper/context contract and cannot be justified as a local CLIF or
type-guard edit.

## Alternating AOT and JIT measurements

Five boot-subtracted pairs alternated AOT/JIT and JIT/AOT order. Each perf
invocation counted `duration_time`, user task clock, user cycles, and user
instructions at 100% event runtime.

| Round | AOT wall ms | JIT wall ms | AOT cycles | JIT cycles | AOT instructions | JIT instructions |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 4,585.013 | 4,499.415 | 22,408,261,700 | 22,635,371,865 | 84,586,719,477 | 84,788,435,702 |
| 2 | 4,479.871 | 4,500.290 | 22,421,657,095 | 22,628,173,590 | 84,586,694,356 | 84,785,448,859 |
| 3 | 4,404.382 | 4,506.880 | 22,335,303,844 | 22,559,536,931 | 84,586,142,920 | 84,787,912,074 |
| 4 | 4,423.857 | 4,476.758 | 22,353,351,176 | 22,606,507,215 | 84,583,249,495 | 84,790,111,670 |
| 5 | 4,466.765 | 4,480.762 | 22,364,142,362 | 22,514,059,295 | 84,583,035,755 | 84,786,271,290 |

| Metric | AOT median | AOT MAD | JIT median | JIT MAD | AOT/JIT |
| --- | ---: | ---: | ---: | ---: | ---: |
| Wall ms | 4,466.765 | 42.908 | 4,499.415 | 7.464 | 0.992743 |
| User task-clock ms | 4,445.630 | 13.510 | 4,488.030 | 16.170 | 0.990553 |
| Cycles | 22,364,142,362 | 28,838,518 | 22,606,507,215 | 28,864,650 | 0.989279 |
| Instructions | 84,586,142,920 | 576,557 | 84,787,912,074 | 1,640,784 | 0.997620 |

The backend difference is below one percent in wall time and instructions and
about one percent in cycles. It does not support an AOT speed claim or a
backend-specific optimization. It does show that the matched lowering reaches
both tiers without a material performance split on this subject.

## JIT value control

A separate five-pair alternating comparison used the same stock source build
with and without `unsafe-jit`. Both retained `unsafe-arena`, embedded OTP and
Elixir, embedded source, and jemalloc. This control confirms that the live
native path materially helps the whole workload even though the selected
machine body is not the remaining local hotspot.

| Metric | JIT median | Interpreter median | JIT/interpreter |
| --- | ---: | ---: | ---: |
| Wall ms | 4,530.164 | 6,578.163 | 0.688667 |
| User task-clock ms | 4,503.860 | 6,574.910 | 0.685007 |
| Cycles | 22,555,682,049 | 33,132,955,927 | 0.680763 |
| Instructions | 84,796,026,436 | 148,787,835,577 | 0.569912 |

## Decision and routing

No implementation change lands from this experiment.

- Preserve the exact AOT/JIT capture and inspector as a maintainer-only
  performance microscope.
- Do not add a type-fact consumer for `walk/2`; both the measured type-fact
  experiment and the profile ceiling fail the two-percent gate.
- Route the remaining binary-walk cost to the bit-match context and term
  ownership boundary, principally `dreamvm-term` plus the native
  `shim_bs_match` contract. A future design must avoid repeated copying and
  boxing while retaining deopt, GC-root, and exact-generation semantics.
- Keep AOT private. The broader matrix shows a retained-recursion instruction
  benefit but no startup or RSS advantage, while this matched code-generation
  subject is effectively neutral between AOT and JIT. The current value is
  diagnostic and assembly-internal, not a supported user capability.

The raw perf-data SHA-256 values were
`c5ad2443473938d8ed7dfaf21190adc1654717a9a2888794fc78dca0b89aa75d`
for live JIT and
`0e1df88e7b3c76c9edfad082a5f17ba8acf5bb511df094cc5af5a4b601883c9f`
for retained AOT.
