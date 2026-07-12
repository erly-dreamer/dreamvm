# 0032: Native assembly + trust (`dreamvm build`)

Status: Accepted
Date: 2026-07-12

Relates to: ADR 0029 (the v0.8 interop architecture -- this is companion
ADR 4 of its four, "native assembly + trust"), ADR 0025 (the native-call
boundary; its "no dynamic loading in production" law is the premise here),
ADR 0012 (DREAM consumes OTP/third-party artifacts, it does not
reimplement them -- the same posture the generator takes toward cargo).
Implements `docs/rust-interop/07-assembly.md`.

## Context

Native code is compiled into the application (ADR 0025: no dynamic `.so` loading in
production). A Phoenix team that will never write Rust still needs a
declarative, reviewable way for a third-party native crate's Rust
half to reach the `dreamvm` binary they run. Their mental model must stay
`deps.get` -> `release` -> deploy; the native crate is a dependency, not a
build-system project.

The decision covers where the crate list lives, how the binary is produced,
and what trust the operator accepts.

## Decision

**A build manifest + a thin `dreamvm build` generator.**

`dream.build.toml` declares a strict `[native] crates` list. Each entry names
one source: a registry version, a Git URL and optional revision, or a local
path. `dreamvm build` refuses `panic = "abort"`, generates a small binary crate
around `dreamvm_cli::run()`, resolves local paths relative to the application,
and runs `cargo build --release`. It commits the resolved lockfile beside the
manifest and stamps `dreamvm:build_info/0` with the manifest and lockfile
SHA-256 hashes. Until the crates are published, the distribution CLI extracts
its compilation-source bundle into `.dreamvm/source` and uses a relative,
exact-version dependency.

**Generator boundary.** The generator shells out to Cargo; it never links
Cargo, and the produced binary is runtime-only. The same posture ADR 0012
takes toward OTP: consume the tool, do not reimplement it.

**The manifest split is deliberate.** The build-time crate list does not
live in the runtime `dream.toml`: that file is boot-consumed VM
configuration with a strict unknown-field-rejecting parser. Keeping build
inputs separate preserves strict validation for both files.
The one genuinely-runtime knob is `dream.toml [native] verified_against`
-- the two-sided version binding recording which wrapper version each
compiled-in native crate was built against, so a boot consumer can warn
on drift. It gets a strict validation row like every other runtime key.

**`panic = "abort"` is refused.** The native panic contract requires a
Rust panic to unwind to the catch at the call boundary rather than abort
the whole VM (`05-lifecycle.md`). The generated `Cargo.toml` pins
`panic = "unwind"`, and `RUSTFLAGS`/`CARGO_BUILD_RUSTFLAGS` are scanned
for an overriding `-C panic=abort`.

**Trust model.**

- Explicit top-level only, never transitive. Every `[native]` entry is
  full-trust code compiled into the VM, like taking a C NIF dependency. The
  manifest is the
  security-review surface; transitive auto-inclusion would hide it.
- "You compile it, you trust it." No sandbox claims (the sandboxed tier
  is the WASM horizon), and no capability-profile field in the manifest at v1
  because an unenforced security field would mislead users. Native entry
  points receive capabilities through `Env`, so capability
  narrowing is buildable later without an API break.
- Prebuilt first-party flavors, v1 supply chain: first-party-built only;
  a small target matrix (gnu + musl published, cross-compile is cargo's
  job); SHA256 per target shipped INSIDE the package (not on the artifact
  host); a provenance pointer per flavor; and a force-build-from-source
  option.
  Signature/attestation infrastructure is post-1.0.
- Rolling upgrades: a cluster runs mixed native-crate versions the same
  way it runs mixed C-NIF versions on BEAM -- terms are terms on the wire;
  semantic skew is app-visible and app-owned. `dreamvm:build_info/0` shows
  per-node roll progress.
- CI requirements: `dreamvm build` requires Rust in the application's CI
  image. Teams that do not build Rust can use prebuilt flavors and pure-BEAM
  dependencies.

The `mix dream.build` sugar (E4) and signature/attestation are out of E1.

## Consequences

- The generated `Cargo.toml`/`main.rs` shapes and the `build_info` wire
  format (a map: `generated`, `manifest_sha256`, `lockfile_sha256`,
  `natives` -- values as binaries) are pinned by E1 as cargo/Elixir-facing
  precedent; the design chapter left them unpinned. They are pre-1.0 and
  revisable.
- The CLI is now a `dreamvm_cli` library (exposing `run()`) plus a
  three-line `dreamvm` binary shim -- the seam the generated crate
  delegates to. The refactor is transparent (all existing CLI tests pass).
- Because production does not dynamically load native code, the manifest,
  lockfile, and `build_info` hashes describe the native surface a node carries.
- Before the crates are published, distribution CLIs carry a compilation-only
  DREAM + erly source bundle. Generated projects use it through a relative
  `.dreamvm/source` path, so ejected output remains ordinary, copyable Cargo.
  Application binaries omit the bundle and remain runtime-only. Publication
  replaces the path dependency with the same exact registry version rather
  than changing the assembly model.
