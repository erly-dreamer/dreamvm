# Boot performance

## Outcome

OTP and Elixir runtime profiles carry an optional deterministic BootImage for
the fixed OTP no-dot boot set. The image skips proven representation work only
when it exactly matches the selected embedded archive and current VM binding;
otherwise the same raw BEAM source remains authoritative. The quiet-host
same-binary counterfactual is now complete: current image activation regresses
the central startup path and must not be extended or described as an
accelerator. Production bundles now leave it detached. The bounded 202-entry
Stored archive policy is the measured production default; the all-Deflated
layout remains an explicit compact opt-out.

ADR 0039 owns the artifact and admission contract. The
[BootImage scope](../crates/dreamvm-boot-image.md),
[code-server scope](../crates/dreamvm-code-server.md), and
[cold-start experiment](../perf/experiments/cold-start.md) own their respective
details.

## Workflow

Checked items are prerequisites already on main. The measured Stored archive
default is adopted. The deterministic CLI producer and generated-project
carriage remain, but production bundles do not attach the image automatically;
the hidden `DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1` stock-CLI seam opts into
activation only for tests and measurement. Shared per-module admission timing
supports that comparison. The
[quiet-host closeout](../perf/runs/boot-image-cold-start-2026-07-22.md) records
the decision evidence. The
[production-default spot](../perf/runs/production-default-cold-start-spot-2026-07-22.md)
then confirms selector-free Stored classification and detached-image
admissions. Execution is paused before the dormant producer/carriage cleanup;
that cleanup remains the only open work in this plan. The historical `<100 ms`
synthetic row is retained as a future optimization idea, not an active
completion bar. Archive adoption, automatic-image removal, and the policy A/B
are complete.

### B0 — trustworthy startup evidence

- [x] Establish a pinned cold-start script with explicit runtime profile,
  workload, readiness point, warm-up policy, and environment provenance.
- [x] Record baseline boot-to-ready, halt, bundle-build, and process-start rows,
  including the OTP-only production Criterion path.
- [x] Correct the public mental model: archive registration is eager, while
  ordinary module parsing and loading remain demand-driven.
- [x] Rebaseline on a quiet host after the active boot slices land, with
  repeatable raw observations rather than a shipping-performance claim.
  The retained schema-v4 reports include ten ordered AB/BA observations per
  side, confidence intervals, counter repeat variability, resources, sizes,
  exact subject identities, the worktree-clean guard, and host/CPU provenance.
  The narrative measurement record separately documents the process/load
  quiescence snapshots.
- [x] Add per-stage timing and committed-generation counts where they can
  explain a decision without materially perturbing the path being measured.
  Conditional production trace points distinguish resolution, embedded-entry
  read/decompression/copy, raw parse/lower, aggregate preparation, and
  code-server generation publication. Scheduler-directive microtiming is not
  part of this decision and remains intentionally absent.

### B1 — cheaper authoritative archive access

- [x] Parse embedded runtime archives once and retain validated indexes instead
  of rediscovering their structure on each lookup.
- [x] Implement the bounded selectable hybrid candidate that stores only the
  fixed boot-critical entries while leaving the remaining archive compact.
- [x] Preserve deterministic assembly and exact code-path/archive precedence.
- [x] Differentially exercise stored and deflated entries, archive classes,
  extracted bytes, and corruption/fallback diagnostics across runtime profiles.
  `build_archive_policy` pins the exact Stored selector, entry order, and
  extracted bytes for generated and configured archives;
  `dream_build_runtime_profiles` pins profile carriage; and
  `boot_image_admission` pins typed corruption and same-source fallback.
- [x] Measure artifact size, page faults, peak RSS, and boot impact before
  widening the stored-entry set.
  The 202-entry candidate improves the primary embedded CLI median by 3.25%
  and integrated boot by 8.00% for 2,028,592 additional archive bytes. Do not
  widen the set without new evidence.
- [x] Adopt the exact 202-entry Stored policy as the default in a separate
  minimal implementation change and validate the ordinary generated-runtime
  path against this evidence. `DREAM_EMBED_OTP_ZIP_POLICY=deflated` remains the
  explicit compact opt-out; configured archives remain byte-authoritative.

### B2 — relocatable BootImage substrate

- [x] Fix ownership and admission in ADR 0039 and the BootImage, code-server,
  loader, IR, and assembly scopes.
- [x] Encode relocatable symbolic IR rather than persisting VM-local terms,
  handles, atom indexes, executable addresses, or a full disassembly tree.
- [x] Record a deterministic atom plan, exhaustive schema-versioned codec,
  exact raw-source digests, bounded lengths/counts, and canonical envelope.
- [x] Admit an entry only for the exact selected embedded source; reject stale,
  corrupt, mismatched, unlowerable, or over-cap inputs through typed raw-BEAM
  fallback before destination mutation.
- [x] Preserve canonical function-head `nif_start` markers and rebind them
  against the destination VM's live native registry, allowing both interception
  upgrades and downgrades relative to the producer.
- [x] Bound the post-mutation failure rule: live atom or BIF binding failure is
  terminal rather than retrying partially mutated state.

### B3 — first generated OTP image

- [x] Derive the exact fixed module set from the finalized embedded ZIP's
  authoritative `releases/*/no_dot_erlang.script` `primLoad` entries, sort it
  canonically, and fail rather than silently omit a selected module.
- [x] Generate one canonical sibling image from the exact finalized ZIP bytes
  with archive, raw-module, loader, type-fact, atom-plan, and relocatable-IR
  provenance; repeated generation from the same source produces identical
  bytes.
- [x] Prove the real build-script artifact matches independent regeneration and
  fail loudly for missing, malformed, unlowerable, or unencodable selected
  modules.
- [x] Carry the optional image through `RuntimeBundle::register_archives` and
  generated runtime assembly beside `otp.zip`; OTP and Elixir profiles share
  it and the minimal profile carries none.
- [x] Reject a configured archive/image mismatch during assembly, while runtime
  admission failure reports a typed reason and follows the same raw source.
- [x] Prove disk, `-pa`, `.ez`, escript, replacement-file, and `load_binary`
  winners preserve ordinary code-load behavior after runtime wiring.
- [x] Add same-executable image-enabled and image-disabled rows with accepted,
  raw, and not-considered counts; fallback reasons; parse/lower/prepare time;
  instructions, cycles, task-clock, faults, RSS, sizes, and exact provenance.
  The paired Criterion row, stock-executable maintainer override, shared trace
  source, and optional full-evidence collectors are implemented. The canonical
  report retains Criterion lower/point/upper intervals and AB/BA interleaved
  ordered primary process wall observations from a persistent Python monotonic
  clock helper, with median and median absolute deviation. Its parser checks
  explicit sequence and repetition labels against the recorded repetition
  count, validates the report's summaries, and
  preserves the existing diagnostic population digests. Optional perf/resource
  collections remain aggregate corroboration; repeat variability emitted by
  perf is retained. `REQUIRE_CLEAN=1` and recorded CPU affinity/governor
  provenance support closeout without obstructing exploratory runs; the
  quiet-host evidence is recorded in the 2026-07-22 closeout.
- [x] Add paired same-binary short-tooling wall rows for a tiny Erlang escript,
  an Elixir evaluation, and a dependency-free warmed Gleam run. Keep language
  work outside the hardware-counter/resource collector unless the net result
  needs deeper attribution.

## Completion gates

- [x] The fixed set is derived from the finalized pinned archive; producer and
  envelope tests pin canonical ordering, repeated generation, and exact source
  identity.
- [x] Live NIF interception upgrades and downgrades at decode against the current
  VM table.
- [x] Generated/ejected projects reproduce the exact paired archive and image;
  profile changes remove stale image content.
- [x] Differential coverage preserves boot transcript and observable module
  metadata, raw fallback, path shadowing, atom caps, `on_load`, reload,
  delete/purge, closures, stacktraces, and NIF behavior.
  The stock-executable counterfactual covers metadata and execution parity;
  accepted-image admission suites cover fallback, shadowing, caps, generations,
  and live NIF rebinding; and the scheduler suite runs a real accepted-image
  `on_load` fixture before publication.
- [x] Quiet-host evidence compares enabled and disabled modes in the same binary
  before any shipping-default or public performance claim.
  Image activation is 3.50% to 3.58% slower on the primary process row,
  retires 17.13% to 18.78% more instructions, and raises peak RSS by 10.89% to
  11.46%; reject activation and extension on this implementation.
- [x] User-facing assembly documentation explains the optional artifact,
  lack of an enablement switch, transparent fallback, continued raw-BEAM
  correctness path, and measured negative performance result.
- [x] Remove the current automatic image-activation cost and update user-facing
  documentation so no inactive or losing path is called an accelerator.
  Production stock and generated runtime bundles now leave the image detached;
  only the hidden stock-CLI measurement seam attaches it explicitly.
- [ ] After an explicit restart, retire the now-dormant BootImage producer and
  generated-project carriage, or redesign them behind new evidence. This is an
  artifact-size and build-time cleanup, not remaining boot-path activation
  work. Before integration, prove ordinary build-script artifact absence,
  preserve feature-enabled producer and exact same-binary differential
  coverage, compare controlled release binary/`OUT_DIR` artifacts and sizes,
  reconcile assembly/performance/scope/ADR wording, and run the workspace
  gates.
- [x] Record a final-default quiet-host spot measurement from an ordinary
  selector-free build, confirming the Stored archive classification and
  production image-detached admissions without reopening the completed A/B.
  The retained spot measured 113.49 ms at the integrated boundary and a
  415.434 ms production-process median; it classified 202 Stored / 1,326
  Deflated entries and recorded zero accepted, zero raw-fallback, and 74
  not-considered image admissions.
- [x] Remove the historical synthetic kernel `<100 ms` target from this
  program's completion bar. The quiet-host closeout measured 105.69-106.04 ms;
  retain further improvement as a future measured optimization idea because
  this row is not interchangeable with the integrated archive decision
  boundary.

## Deferred extensions

Do not absorb Elixir or application images, compression, mmap, zero-copy or
image-only runtimes, parallel preparation, AOT/BootImage combined packaging, a
general artifact framework, or snapshot/restore into this slice. Each requires
evidence or a separate ownership decision after the fixed OTP image is
measured.

Future boot optimization may revisit the 105.69-106.04 ms synthetic kernel row
and pursue a sub-100 ms result, but only from a fresh profile and without
reopening the completed archive/BootImage verdict by implication.
