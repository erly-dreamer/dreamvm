# Boot performance

## Outcome

OTP and Elixir runtime profiles carry an optional deterministic BootImage for
the fixed OTP no-dot boot set. The image skips proven representation work only
when it exactly matches the selected embedded archive and current VM binding;
otherwise the same raw BEAM source remains authoritative. A same-binary
counterfactual establishes whether the feature improves startup enough to keep
or extend.

ADR 0039 owns the artifact and admission contract. The
[BootImage scope](../crates/dreamvm-boot-image.md),
[code-server scope](../crates/dreamvm-code-server.md), and
[cold-start experiment](../perf/experiments/cold-start.md) own their respective
details.

## Current boundary

The cold-start rig, parsed-once runtime archives, hybrid stored boot entries,
relocatable IR codec, bounded deterministic envelope, exact-source code-server
admission, and same-source raw fallback exist. The CLI build script now derives
the exact no-dot `primLoad` set from the finalized embedded OTP ZIP and emits a
canonical sibling image. Every selected module must parse, lower with the
production BIF table, and encode; the image records exact compressed-archive
and raw-module identities plus loader metadata, type-fact versions, atom plans,
and relocatable symbolic IR. There is no generated-project carrying path or
runnable image-enabled workflow yet.
Persisted function-head `nif_start` markers are canonical and rebind against
the destination VM's native registry; producer-side coverage no longer freezes
whether the live module uses an intercept.

## Next slice

1. Carry the optional image through `RuntimeBundle::register_archives` and the
   generated runtime assembly beside `otp.zip`. OTP and Elixir profiles carry
   the same OTP image; the minimal profile carries none. A configured build
   rejects a mismatched archive/image pair, while runtime rejection remains a
   typed diagnostic followed by ordinary raw loading.
2. Preserve ordinary code-path precedence and code-load behavior. Disk, `-pa`,
   `.ez`, escript, replacement files, and `load_binary` do not consult the
   image. Exact embedded winners may use it; stale or pre-mutation invalid
   modules use the same raw bytes; a live atom/BIF binding failure after
   mutation begins is a terminal load error rather than a retry.
3. Add a same-executable image-disabled cold-start row. Measure boot-to-ready,
   halt wall time, artifact and executable size, accepted/raw/not-considered
   counts, fallback reasons, raw parse/lower/prepare time, instructions,
   cycles, task-clock, minor/major faults, peak RSS, and exact artifact/archive
   provenance.

## Completion gates

- The fixed set is derived from the finalized pinned archive and generation is
  canonical under repeated and permuted inputs.
- Live NIF interception upgrades and downgrades at decode against the current
  VM table.
- Generated/ejected projects reproduce the exact paired archive and image;
  profile changes remove stale image content.
- Differential coverage preserves boot transcript and observable module
  metadata, raw fallback, path shadowing, atom caps, `on_load`, reload,
  delete/purge, closures, stacktraces, and NIF behavior.
- Quiet-host evidence compares enabled and disabled modes in the same binary
  before any shipping-default or public performance claim.
- User-facing assembly documentation explains the accelerator as optional and
  transparent, with raw BEAM as the correctness path.

## Deferred extensions

Do not absorb Elixir or application images, compression, mmap, zero-copy or
image-only runtimes, parallel preparation, AOT/BootImage combined packaging, a
general artifact framework, or snapshot/restore into this slice. Each requires
evidence or a separate ownership decision after the fixed OTP image is
measured.
