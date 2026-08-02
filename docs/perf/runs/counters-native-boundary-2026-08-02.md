# Counters native boundary and OTP Ready attribution: 2026-08-02

This run attributes the maintained `counters:add/3` gap to DREAM's current
interpreter dispatch and term boundary. It opens Gate C-1 for one direct native
lowering candidate only. The companion OTP Ready campaign separates artifact
emission and admission from runtime binding. It closes Gate 2 for a
loader-integrated OTP AOT experiment on current evidence: the only selected
binder-supported role accounts for 1.10% of observed dynamic native
completions, and no OTP artifact is linked.

Neither result is an implementation retain decision. The counter profiles use
a feature-off binary, the Ready reports are activation evidence rather than
timing evidence, and artifact admission is not runtime binding.

## Provenance

- Host: `zeek`, Linux 7.1.3-arch2-2, x86-64, AMD Ryzen AI MAX+ 395,
  32 logical CPUs, SMT enabled, and 130,491,836 KiB memory.
- Host policy: `powersave` governor and `perf_event_paranoid=2`.
- Perf: 7.1.1-1.
- Rust: rustc 1.94.0 and cargo 1.94.0.
- Reference VM: OTP 29.0.1 from `mise.toml`, ERTS 17.0.1.
- OTP `beam.smp` SHA-256:
  `467183d61c8e894202bb21d8a2b25845c9c84dd1cc173ec64c559870840cabb0`.
- Ordinary feature-off release binary SHA-256:
  `3dd986a75b82299d2f76e8dda6d55e9f8a5835d0cf57b7afac3a4bc3ba6b7b78`.
- Release-with-debug profile binary SHA-256:
  `8af409fbb93cea6c31abce1e8b590d76102eb882671700af6c860788fae9fd18`.
  It is 448,172,920 bytes and has ELF build ID
  `f3d9fd73780d44123aecea0276d9874900996951`.
- Fixture source SHA-256:
  `39b9e12bf71fcec25548f33be829f21b562691c366b46ae11e99239a6bb7650a`.
- Fixture BEAM SHA-256:
  `251062d71752b6c7f7de0954b8e017d4cd988ec88e34810f5b6774bcbbd4f7a1`.

The ordinary counter binary and the debug profile binary are distinct on
purpose. The former owns the maintained process-counter result. The latter
adds symbols and frame information for attribution without making its
absolute counts a replacement baseline.

## Commands and boundaries

The maintained counter row used seven repetitions, one pinned CPU for `+S1`,
four pinned CPUs for `+S4`, and the feature-off release binary:

```bash
DREAM_CLI_BIN=target/release/dreamvm \
REPEAT=7 \
SUBSYSTEM_ROWS=counters_add \
CPU_SET_S1=0 \
CPU_SET_S4=0-3 \
scripts/perf-subsystems.sh
```

The profiled expression was the same committed fixture and exact workload:

```text
subsys_counters:run(4, 3000000)
```

Each worker executes `counters:add(Ref, 1, 1)` against the same counter index.
The expected result is `{4,3000000,12000000}`. All six profile processes
returned that value, so each profile preserves both value parity and the
no-lost-update oracle.

The retained perf headers record user-space instruction sampling at period
1,000,003 and user-space cycle sampling at period 400,009. Both use DWARF
callchains with an 8,192-byte user stack. This is the replay shape:

```bash
perf record \
  -e instructions:u -c 1000003 \
  --call-graph dwarf,8192 \
  -o instructions-N.data \
  -- target/release/dreamvm erl +S 1 -noshell \
  -pz target/perf-counters-native-boundary/ebin \
  -eval 'io:format("~p~n", [subsys_counters:run(4, 3000000)]), halt(0).'

perf record \
  -e cycles:u -c 400009 \
  --call-graph dwarf,8192 \
  -o cycles-N.data \
  -- target/release/dreamvm erl +S 1 -noshell \
  -pz target/perf-counters-native-boundary/ebin \
  -eval 'io:format("~p~n", [subsys_counters:run(4, 3000000)]), halt(0).'
```

Flat self-time was read with:

```bash
perf report --stdio --no-children --sort=symbol \
  --show-nr-samples -i PROFILE.data
```

## Maintained counter result

Values are boot-subtracted. Ratios are DREAM divided by pinned OTP, so lower
is better.

| Schedulers | DREAM instructions | OTP instructions | Instruction ratio | DREAM cycles | OTP cycles | Cycle ratio |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 60.646 B | 2.959 B | 20.50 | 13.542 B | 0.955 B | 14.17 |
| 4 | 60.643 B | 2.976 B | 20.37 | 14.191 B | 0.846 B | 16.77 |

Instruction work is unchanged by scheduler count within this campaign. The
four-scheduler cycle residual is consistent with contention, but contention
does not own the roughly 20x instruction gap.

## Retained profile integrity

All profiles lost zero samples. The event count is the period-weighted perf
estimate, not the number of sampled records.

| Profile | Samples | Lost | Event count | Duration | Native self | SHA-256 |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| instructions-1 | 61,737 | 0 | 61,737,185,211 | 3,013.608 ms | 0.0000% | `05a4a4fc24252962d774efcbfc354965f6c56cab72dd7f6052bddc6c78d8bfeb` |
| instructions-2 | 61,736 | 0 | 61,736,185,208 | 2,940.174 ms | 0.0000% | `f1e286e3844e0194a8cc42369d8345cc0eaef32d0aa63308d518e0df7c7819bb` |
| instructions-3 | 61,737 | 0 | 61,737,185,211 | 2,933.806 ms | 0.0000% | `5af45ce4825d4dcc09fe704791155b7439007c4264388ec2fc79c0b9276d70d9` |
| cycles-1 | 35,033 | 0 | 14,013,515,297 | 2,883.142 ms | 0.0100% | `3785a6d3f78a60ac2d985127721b845b500cc6f76dc03cb78e80a19eac4d5472` |
| cycles-2 | 35,185 | 0 | 14,074,316,665 | 2,899.791 ms | 0.0000% | `cc0d9236a0158612f19ed57fc9800db7f3783d39ee753a4e1ded6f1f00c90123` |
| cycles-3 | 34,944 | 0 | 13,977,914,496 | 2,877.893 ms | 0.0000% | `3397071d5d39174873b9f8a06bd79346211dd378007fae60df583f29fb0fc501` |

The generated `subsys_counters:add_loop/2` symbol is the native-self row. Its
zero instruction share and at most 0.01% cycle share rule out sustained native
execution in the profiled workload.

## Flat self-symbol ranges

The ranges are the minimum and maximum self percentages across three
independent profiles of each event.

| Symbol | Instructions | Cycles |
| --- | ---: | ---: |
| `Term::clone` | 37.17% to 37.72% | 35.67% to 36.56% |
| `drop_word` | 24.28% to 24.61% | 25.89% to 26.03% |
| `dispatch_resolved_mfa` | 11.93% to 12.26% | 10.69% to 10.92% |
| `bif_counters_add_inner` | 6.14% to 6.14% | 6.72% to 6.85% |
| `static_bif_target_requires_wrapper` | 1.15% to 1.25% | 1.71% to 1.93% |
| `dispatch_static_bif_call` | 1.22% to 1.26% | 1.01% to 1.12% |
| `BifTable::entry_view` | 0.20% to 0.22% | 0.43% to 0.51% |

These named rows account for 82.13% to 83.36% of instruction self and 82.30%
to 83.68% of cycle self. The resolved-MFA and static-BIF funnel alone account
for 14.54% to 14.97% of instruction self and 13.88% to 14.28% of cycle self.
Term clone and drop add another stable roughly 62% self share. The BIF body is
material, but it is much smaller than dispatch plus term movement and does not
separate validation from the atomic update.

## Exact route proof

The exact-site observer used a fresh `subsys_counters:add_loop/2` generation
and 64 iterations. It records this sequence:

- the first 7 calls run in the interpreter before the dynamic threshold;
- the next 16 calls attempt the dynamic entry, hit its sole native callsite,
  deopt through the interpreter trampoline, and replay in the interpreter;
- the 16th deoptimization demotes the entry; and
- the remaining 41 calls stay interpreter-only.

The snapshot records 16 dynamic entry attempts, 16 native callsite hits,
16 native deoptimizations, no native completions, and no native resumes. All
64 calls record exactly one interpreter callsite hit, static BIF dispatch,
argument materialization, reduction-cost evaluation, precharge, extra drain,
tuple validation, backend validation, resource-term validation,
resource-type validation, downcast, index validation, increment validation,
atomic update, cached `ok` result, and interpreter X0 installation.

The 12,000,000-call performance processes are feature-off, so the exact-site
observer does not count their phases. Their exact result, the route proof, and
zero generated-body instruction self support the narrower inference that the
steady profiled row follows the same interpreter and static-BIF route. They do
not turn 12,000,000 into an observed per-phase counter.

## Gate C-1 decision

Gate C-1 opens for direct native lowering only. The resolved-MFA and
static-BIF funnel independently clear the 2% full-row opportunity threshold,
and the term clone and drop rows make the transition ceiling larger. A direct
candidate can remove that route only if it calls one shared checked semantic
operation and preserves badarg behavior, reductions, tracing, reload,
deoptimization, and scheduler fairness.

This evidence does not open the other owners:

- shared BIF cleanup has no profile evidence that one repeated validation
  dominates the checked body;
- resource representation has no cross-BIF evidence or current second
  consumer; and
- atomic or scheduler policy cannot own the scheduler-invariant instruction
  gap, while the four-scheduler cycles remain a control for contention.

The candidate still needs the arc's full-row retain gates. This record does
not authorize exposing the private counter tuple, resource, or `Arc` layout to
generated code.

## Exact OTP Ready definition campaign

Each report selects one exact raw BEAM digest, entry label, and native role in
the `in-process/dynamic/otp/clone/vms-1` scenario through Ready. The selector's
impossible source site keeps all callsite and BIF-body counters at zero, so the
snapshot contains definition-level activation only.

The first row built the generated subjects. The remaining rows reused those
exact generated inputs:

```bash
python3 scripts/perf-aot-multivm.py \
  --execution-modes dynamic \
  --runtime-profiles otp \
  --bundle-strategies clone \
  --process-topologies in-process \
  --vm-counts 1 \
  --ready-native-definition RAW_BEAM_SHA256:ENTRY_LABEL:ROLE \
  --report target/perf-aot-multivm/ready-definition-campaign/NAME.json
```

Reuse rows add `--reuse-generated --skip-cli-build`. All reports carry the
same global Ready counters: 9 cache insertions, 636 dynamic native
completions, zero static attempts, and zero static completions. The fallback
reports use a dynamic subject and therefore do not test static binding. The
matched linked subject also records zero static attempts and completions for
the exact `get_env_key/3` Entry selector; its single linked artifact is the
application artifact, not an OTP closure artifact.

| Report | Exact definition | Role | Artifact projection | Dynamic attempts | Completes | Deopts |
| --- | --- | --- | --- | ---: | ---: | ---: |
| basename | `filename:basename/4`, label 57 | entry | rejected | 16 | 0 | 16 |
| maybe-remove-dirsep | `filename:maybe_remove_dirsep/2`, label 173 | entry | rejected | 16 | 0 | 16 |
| split | `filename:split/4`, label 279 | entry | rejected | 16 | 0 | 16 |
| separators | `filename:separators/0`, label 295 | entry | rejected | 16 | 0 | 16 |
| cache-key | `code_server:cache_key/1`, label 187 | entry | rejected | 16 | 0 | 16 |
| discard-after-hyphen | `code_server:discard_after_hyphen/1`, label 227 | fused-call | admitted | 641 | 629 | 0 |
| archive-extension | `code_server:archive_extension/0`, label 515 | entry | rejected | 16 | 0 | 16 |
| get-opt | `application_controller:get_opt/3`, label 482 | entry | rejected | 6 | 0 | 6 |
| get-env-key | `application_controller:get_env_key/3`, label 525 | entry | admitted | 7 | 7 | 0 |

The two artifact-admitted rows split dynamic Ready activation 629 versus 7.
Their 636 native completions exactly equal the global Ready completion counter.
At the current static-catalog boundary, however, `bind_entry` accepts only
Entry and FusedEntry roots. `get_env_key/3` is the only selected
binder-supported role and owns 7 of 636 completions (1.10%).
`discard_after_hyphen/1` owns the other 629 (98.90%), but its FusedCall role
returns `UnsupportedRole` from the current binder. The other seven definitions
were dynamically emitted and cached, but every observed attempt deoptimized
and their artifact projections reject an unsupported external call.

The evidence distinguishes four states:

- a JIT diagnostic or perf-map symbol proves that a compiler emitted code;
- a dynamic completion proves that code finished natively for that attempt;
- artifact admission proves that the static artifact compiler can carry a
  definition, not that the loader can bind it; and
- retained AOT requires a binder-supported root, a linked exact artifact, and
  observed loader binding.

The campaign proves dynamic emission, completion, and artifact admission for
the two active definitions. It proves no OTP loader binding. The role boundary
makes `get_env_key/3` eligible for a future exact binding test, while
`discard_after_hyphen/1` is not bindable by the current static catalog.

The selected module identities are:

| Module | Raw BEAM SHA-256 |
| --- | --- |
| `application_controller` | `662fb022043f721d1d18834454235ccaaba06070a52ed1a4a581a7821bdefd8c` |
| `code_server` | `ab724c56ce0e9c0d0bf0f2ffc97c3a04f5f7581e2210fed6f85daddbfa4a8318` |
| `filename` | `758d512c1ab4db696bad9a50ea41f9721855bc9a2c8e705e7809ad3d305d6ba8` |

## Gate 2 decision

The deterministic boot inventory covers the exact 59-module Ready closure.
It projects 5,364 source entries, admits 438 entries (8.16%), retains 4,926
bytecode fallbacks, and emits 442 definitions. The population SHA-256 is
`3073b2c631589e7eaeb0ba01d56bfa8deb87f40d482e457547be3b57906c5e64`.
Two independent inventory processes produced byte-identical packets with
file SHA-256
`aa23a84e355123646fe3b4abfd4a9128049dbd934beba09d45afbafff394f584`
and internal content SHA-256
`69904ab5cce2b0c349767d2cf475cfc31ca5ea41761691b6279de54d421f40fc`.

The 442 emitted definitions split into 393 Entry, 41 FusedCall, 4 TailEntry,
and 4 TailBody definitions. The current binder accepts Entry and FusedEntry
roots, and this inventory contains no FusedEntry definitions. At most 393 of
the 438 admitted source entries are therefore root-role-eligible (89.73% of
admitted entries and 7.33% of all source entries). The 41 FusedCall and 4
TailEntry admissions are not bindable through the current root path; the 4
TailBody definitions are supporting context rather than additional admitted
source entries. Role eligibility remains a ceiling until an exact artifact is
linked and binding is observed.

The inventory was reproduced with this command for each output packet:

```bash
cargo xtask boot-aot-inventory \
  --transcript target/perf-aot-multivm/boot-aot-inventory/otp-ready-loader.jsonl \
  --runtime-manifest target/perf-aot-multivm/work/generated/.dreamvm/aot/manifests/82c48d46eb754ff960c42d03aaeea646a181969a7ddf34a4d36e8e063484ef53.manifest \
  --runtime-archive otp=target/perf-aot-multivm/work/generated/.dreamvm/runtime/otp.zip \
  --application-archive aot_probe=target/perf-aot-multivm/work/generated/.dreamvm/applications/aot_probe-1.0.0.zip \
  --output target/perf-aot-multivm/boot-aot-inventory/boot-aot-inventory-canonical-N.json
```

The transcript SHA-256 is
`4286674f6cf8854403a8c751314e2aafcfe31a98ccd8522266f272a8049b6aa5`.
The reference manifest SHA-256 is
`86431584ac40d93c68bc974986e4a50b38a9ba7b6381f031ff5a52adf5bb5fd1`.
The application archive SHA-256 is
`a4b6752953de1ed4c4878b8bfa53bfa82f7e9ca84fd36488deaeb563c6fb4608`.

Gate 2 remains closed for a loader-integrated OTP AOT experiment. Artifact
admission covers part of the exact observed closure, but the current binder
excludes the FusedCall definition responsible for 629 of 636 observed dynamic
native completions. The only selected binder-supported Entry owns 7
completions (1.10%). The matched linked subject still records zero static
attempts and completions because no OTP closure artifact is linked. Current
evidence therefore demonstrates neither OTP static activation nor a credible
user-visible Ready opportunity through the existing binder.

The deterministic closure inventory remains the exact input for a future
reopening. Reopening Gate 2 requires either measured Ready activity in
binder-supported Entry or FusedEntry roots, or separately justified compiler
and binder work that makes the dominant role safely publishable. The resulting
linked experiment must then prove actual static attempts and completions,
reduced dynamic cache insertion or compilation, authoritative raw BEAM
fallback, and a user-visible Ready improvement before retaining loader AOT.

## Ready report digests

The reports are retained under
`target/perf-aot-multivm/ready-definition-campaign/`.

| Report | Bytes | SHA-256 |
| --- | ---: | --- |
| `archive-extension.json` | 31,197 | `a2108aa36d28cc3420cf99b3a14551b5336d13fc75513d74bd347b739e606331` |
| `basename.json` | 31,192 | `4c80993d058bda03e0cbc47c261f94ff2bf79e12c94338aec7ccd3ac3a62b31d` |
| `cache-key.json` | 31,196 | `09bbbf41f500a0bb6dcd013140bd3bdadadd9fad9d84d753c2c7876480bb2129` |
| `discard-after-hyphen.json` | 31,221 | `7eae2411e520bd0ddde8f14e7c0cda695da04b05817de4bea0739e94cec3481a` |
| `get-env-key.json` | 31,216 | `8bde657b0701b14852998d032aa06184378ca970e7559caa5bd2d2744e63543f` |
| `get-opt.json` | 31,193 | `305d5484cd421d73a87eea52d351b19b85c535d0315ef5525a4f8c0ab2ad7da3` |
| `maybe-remove-dirsep.json` | 31,197 | `6eedaade9d5f02ef566cf6c901910d7bc7ed44c17da8ba3f662d70876b25528a` |
| `separators.json` | 31,197 | `47356d7a51913d80d92e15b4af4e4b73e970655e49f70032b0be5a6fae9a224e` |
| `split.json` | 31,196 | `d343ad72472b9486cdd3311e99ff8b6d50abb26b6a807e26b0758234ec41784b` |

The Ready fallback subject SHA-256 is
`f38b49cfe183850fb7d00bdf63af8177403882dca0a78f2867b876bd99ed89a7`.
The matched linked subject SHA-256 is
`c7dabe27ccb0cda751c70f00524f3b4e13c8eabef3375d064fc0790e3e0bc8ec`.
The pinned OTP archive SHA-256 is
`5a4d36cb1dd0c0d959eee43419670258476a7c377bb2f730670baaf52c493723`.
