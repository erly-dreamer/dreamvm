# Native text production-envelope evidence

## Outcome

The complete pinned OTP 29.0.5 installation plus the generated `aot_probe`
application supports a deliberately small, fallback-safe native-text byte
envelope. Explicit conservative policy supplies the unmeasured concurrency and
waiter ceilings. The selected values are reservation ceilings. They allocate
no memory, create no store, and grant no mapping, binding, publication, or
invocation authority.

The representative packet contains 1,415 inputs, 1,356 distinct module names,
and 59 exact duplicate groups contributed by the Ready transcript and complete
OTP root. Of the distinct candidates, 921 complete object emission, P1 load,
P2 seal, and final drop. Another 427 produce no native definitions. Eight fail
object emission and remain typed interpreter fallbacks.

The packet's aggregate high-water is unavailable by design because those eight
keyed candidates have no physical actuals. The smaller Ready-only packet has a
1,036,857-byte conservative coexistence peak that is exact only for the
modeled requested-byte dimensions. Neither value includes resident-set size,
allocator metadata, reference-count headers, page tables, kernel mapping
metadata, parser containers, seal-container spare capacity, or shared observer
allocation.

## Reproduction

The maintained harness first creates the production-ejected subject and exact
Ready transcript. The fallback subject retains the generated runtime identity
but uses an empty static catalog and link plan.

```console
mise exec -- python3 scripts/perf-aot-multivm.py \
  --execution-modes interpreter \
  --runtime-profiles otp \
  --bundle-strategies clone \
  --vm-counts 1 \
  --process-topologies in-process \
  --wall-repetitions 1 \
  --resource-repetitions 1 \
  --skip-perf \
  --report <target>/perf-aot-multivm/corpus-source-report.json \
  --work-root <target>/perf-aot-multivm/work
```

The representative corpus joins that exact transcript and generated archives
with the complete pinned OTP installation and generated application root:

```console
mise exec -- cargo xtask native-text-corpus \
  --population otp-full-plus-aot-probe \
  --transcript <target>/perf-aot-multivm/work/diagnostics/r1-in-process-interpreter-otp-clone-vms-1.jsonl \
  --runtime-manifest <target>/perf-aot-multivm/work/generated/.dreamvm/aot/manifests/a44c91afd55379f87953ff23102b6bb3e7b286a8f12f4b329d1b50856742ed31.manifest \
  --runtime-archive otp=<target>/perf-aot-multivm/work/generated/.dreamvm/runtime/otp.zip \
  --application-archive aot_probe=<target>/perf-aot-multivm/work/generated/.dreamvm/applications/aot_probe-1.0.0.zip \
  --beam-root otp_install=<mise-erlang-29.0.5>/lib \
  --beam-root aot_probe=<target>/perf-aot-multivm/work/input/_build/prod/lib/aot_probe/ebin \
  --output <target>/perf-aot-multivm/native-text-corpus-otp-full-plus-aot-probe.json
```

The packet's internal content SHA-256 is
`b1961cec6f8773738f4c938dd8bcf0ba96b0a245208fa15b6ed2884fa637b55f`.
The serialized file SHA-256 is
`4f8278cd18475baf98ee859cabeea10929f463d3d162b417a892f3956a6ade9e`.
Its input SHA-256 is
`ede0e8dc4e3e9a5cb6e3b997076422def843d8656e8c54cc22a9b4710b0af17a`.
The provider fingerprint is
`ee01ae1e53a6cc773265842c8f35520b005a587e8dae256bdbc4cf21dce91818`.
The path-free build identity is exact and clean, using Rust 1.95.0 and
Cranelift 0.133.1 for `x86_64-unknown-linux-gnu` with a 4,096-byte page.

## Successful unique-artifact evidence

All available requested-byte and lifecycle arithmetic is exact and
unsaturated. The eight compiler fallbacks are excluded from the byte rows
because no object or mapping exists for them.

| Dimension | Sum | P99 | Maximum |
| --- | ---: | ---: | ---: |
| Object bytes | 15,264,728 | 119,520 | 2,524,816 |
| Text mapped | 9,396,224 | 61,440 | 946,176 |
| Material mapped | 4,820,992 | 16,384 | 606,208 |
| Sealed metadata | 5,713,057 | 34,324 | 602,166 |
| Retained requested | 19,930,273 | 112,148 | 2,154,550 |
| Transient peak | 22,832,267 | 176,986 | 3,804,513 |

The successful unique rows record 921 loads, drafts, successful seals, and
final-owner drops. They create and prove retirement of 1,830 maps and
14,217,216 mapped bytes. They receive and retire 15,264,728 object bytes and
1,842 scratch owners. Every object, scratch, load, final-owner, map, and
mapped-byte conservation predicate is true. No map or mapped byte has an
unconfirmed terminal.

## Typed compiler fallbacks

These are compiler coverage gaps, not corpus-tool failures. Each produces no
artifact actuals, enters no text owner, and keeps interpreter fallback as the
exact outcome. Their absent actuals deliberately make the full aggregate
high-water unavailable.

| Module | Raw BEAM SHA-256 | Stable failure signature |
| --- | --- | --- |
| `beam_ssa_bool` | `2fa5a9254f7adcca85b77b9dc9914d96dbfae2747e6b0294cfaef27e71474301` | `unsupported opcode for JIT: leaf-y-depth-join` |
| `cerl` | `c2466fa1129b85a10b4aad02e9112e48dc3bedff09c241067632ebebfd1968d9` | `unsupported opcode for JIT: leaf-y-depth-join` |
| `dialyzer_utils` | `685609486ed6af4053ffecd739e5f78c5382d21cdfd48d3822937068fba69c8c` | `unsupported opcode for JIT: leaf-y-depth-join` |
| `pubkey_cert` | `e32d181f24f80e8d20dc6d1e1ac1c7e63bd8b805412efaa20bf9f83b1e29b151` | `unsupported opcode for JIT: leaf-y-depth-join` |
| `ssh_options` | `c3b90e64fbde6bb5b0a885809425e0b86d2496afbd615f34af173a7dd19fe8bf` | `unsupported opcode for JIT: leaf-y-depth-join` |
| `erl_lint` | `00f7e582e0fa34e422f75bfac37daf3974ac5670dd50fffa383893b3c363416e` | `unsupported opcode for JIT: leaf-y-depth-join` |
| `leex` | `1357cd3d35aa732d4246432daa2f726e4043e9b9cea6b999b6b0721b679d1d78` | `cranelift module error: Compilation error: Verifier errors` |
| `snmp_misc` | `933171a5a83095d1660222c445162ff8bbb7f417c59ed4689d3d977f63af2654` | `cranelift module error: Compilation error: Verifier errors` |

## Selected envelope

The sequential corpus measures no concurrent builds and observes no waiters.
It therefore supplies no empirical concurrency or fan-in values. The entry cap
is the next power of two above the 1,356-module population. Byte ceilings are
the next power-of-two MiB bounds above the observed successful totals or
maxima.

The in-flight and joiner limits are conservative admission policy, not corpus
measurements. Eight in-flight builds bound simultaneous maximum declarations
at the selected 32 MiB retained and 64 MiB transient aggregate byte ceilings.
The 128-joiner per-build ceiling bounds singleflight fan-in. The VM-wide joiner
ceiling is the checked, reachable product `8 * 128 = 1,024`; it adds no
unobserved concurrency claim. The store remains future work, so all refusals
preserve the interpreter rather than becoming VM correctness failures.

| Scope | Dimension | Selected limit |
| --- | --- | ---: |
| VM | Artifact entries | 2,048 |
| VM | Terminal outcomes | 2,048 |
| VM | In-flight builds | 8 |
| VM | Total joiners | 1,024 |
| Build | Joiners | 128 |
| Artifact | Object bytes | 4 MiB |
| Artifact | Text mapped | 2 MiB |
| Artifact | Material mapped | 1 MiB |
| Artifact | Sealed metadata | 1 MiB |
| Artifact | Retained requested | 4 MiB |
| Build | Transient requested | 8 MiB |
| VM | Text mapped | 16 MiB |
| VM | Material mapped | 8 MiB |
| VM | Sealed metadata | 8 MiB |
| VM | Retained requested | 32 MiB |
| VM | Transient requested | 64 MiB |

The declaration reserves the per-artifact maxima before emission. Checked
arithmetic enforces that retained bytes equal text plus material plus metadata,
transient bytes contain the object reservation, every artifact limit fits its
aggregate limit, and count and byte additions cannot overflow. Eight maximum
pre-build declarations exactly fill the 32 MiB retained and 64 MiB transient
aggregate reservations. None of these values preallocates storage.
Those eight builds at 128 joiners each also exactly fill the reachable 1,024
VM-wide joiner ceiling; the next joiner is refused.

| Simultaneous VMs | Retained ceiling | Transient ceiling | Combined logical ceiling |
| ---: | ---: | ---: | ---: |
| 1 | 32 MiB | 64 MiB | 96 MiB |
| 2 | 64 MiB | 128 MiB | 192 MiB |
| 20 | 640 MiB | 1.25 GiB | 1.875 GiB |

These are logical requested-byte ceilings if every VM reaches its limit at the
same time. They are not committed memory, RSS, or complete host physical cost.
The unavailable physical dimensions remain outside the arithmetic rather than
being assigned fabricated constants.

The population covers the pinned OTP product and one generated application.
It does not prove exhaustive user-application sizing. A candidate outside any
selected declaration or aggregate budget must receive a typed refusal and run
in the interpreter.
