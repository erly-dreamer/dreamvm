# 07 -- Assembly: how native crates reach the operator's binary

The adoption story for the team that will never write Rust: a Phoenix
team's mental model stays `mix deps.get` -> `mix release` -> deploy.
Native code is compiled into the application (ADR 0025: no dynamic loading in
production), so the question this doc answers is how a third-party
native crate's Rust half gets into the `dreamvm` binary an operator
runs from a checked manifest.

## One mechanism, three faces

The distributed `dreamvm` executable is an ordinary Rust application assembled
with the stock VM and no custom native crates. `dreamvm-cli` provides reusable
command behavior; its three-line binary target simply calls that library. An
application can expose the same commands, choose a subset such as `myapp iex`,
or provide an entirely different interface.

Adding native Rust code changes the application assembly, not the VM model.
`dreamvm build` generates the same small command application with the selected
native crates linked into it.

The usual Mix project needs only this build manifest plus `dreamvm build`:

```toml
# dream.build.toml -- the BUILD-time manifest (NOT runtime config)
[runtime]
profile = "elixir" # minimal | otp | elixir

# Build the Mix project beside this manifest with MIX_ENV=prod.
[[beam_projects]]
kind = "mix"
```

Native crates and explicitly prebuilt application trees compose in the same
manifest when needed:

```toml
[runtime]
profile = "elixir"

[native]
crates = [
  { name = "ex_tokenize_native", version = "1.3.0" },
  { name = "acme_hsm",           git = "...", rev = "..." },
  { name = "my_app_native",      path = "native/my_app_native" },
]

# Optional alternative/addition: already-built OTP application trees.
# Order is preserved on the generated executable's code path.
[[applications]]
name = "my_app"
version = "1.2.3"
path = "_build/prod/lib/my_app"

[[applications]]
name = "my_dependency"
version = "2.0.0"
path = "_build/prod/lib/my_dependency"
```

Local paths are resolved relative to `dream.build.toml`, not the generated
Cargo project's temporary directory.

For the usual Mix project, `project = "."` and `tool = "mix"` are defaults.
Set either field when the project lives elsewhere or the build must invoke a
specific local executable:

```toml
[[beam_projects]]
kind = "mix"
project = "apps/web"
tool = ".mise/shims/mix"
```

The Mix adapter inspects the declared dependencies, runs
`mix deps.get --check-locked` when any are present, and then runs `mix compile`
with `MIX_ENV=prod`. Dependency-bearing projects must carry their existing
`mix.lock`; DREAM neither resolves nor translates the dependency graph. The
lock's bytes must remain unchanged across both commands. Keeping it in source
control is strongly recommended, but assembly does not depend on Git metadata.
The adapter discovers `_build/prod/lib/*`, reads each identity from its sole
`.app` resource, dereferences Mix's top-level `priv` link into a normalized
temporary tree, and folds Mix's consolidated protocol BEAMs into that tree's
`ebin`. Applications enter the code path in bytewise identity order, then use
the same validation, bounds, hashing, and packing path as `[[applications]]`.

rebar3 and Gleam projects use the same manifest section:

```toml
[[beam_projects]]
kind = "rebar3"
project = "services/catalog" # defaults to "."

[[beam_projects]]
kind = "gleam"
project = "services/rules"   # defaults to "."
```

Use `[runtime] profile = "otp"` for applications that depend only on Erlang/OTP;
choose `elixir` when any application in the graph depends on Elixir.

The rebar3 adapter runs `rebar3 compile` and reads `_build/default/lib`. Set
`profile = "prod"` to run `rebar3 as prod compile` and read
`_build/prod/lib`; DREAM does not assume that every project defines a `prod`
profile. `tool` defaults to `rebar3`.

The Gleam adapter runs `gleam export erlang-shipment`, which builds the Erlang
target in production mode and exports every runtime dependency. A
`manifest.toml` is required and `tool` defaults to `gleam`.

The adapters preserve `rebar.lock` and `manifest.toml` byte for byte. If a
rebar3 build creates a missing lock, review it and run the build again. Each
adapter copies `ebin` and `priv` from its complete application graph and sorts
applications by their `.app` identity before packing.

Missing build tools, missing required locks, lock changes during assembly,
duplicate identities, incomplete `.app`/`ebin`/`priv` output, symlinks inside
runtime payloads, native libraries, and executable ports fail with the project
and offending path.
Tool acquisition, a DREAM-owned offline object cache, and development reload
remain separate work. Tool and project paths are build inputs only; they are
not written to runtime provenance.

`[runtime].profile` selects the linked runtime contents. `minimal` links no OTP
or Elixir archive but may carry a self-contained application; `otp` links the
pinned OTP archive and may carry the application; `elixir` links the same OTP
archive plus the pinned Elixir archive. The section and profile are required;
an omitted runtime is an error rather than an implicit large build. Generated Cargo features are exact: none of the
three profiles link `embedded-source`, `minimal` names neither runtime archive
feature, and `otp` does not name `embedded-elixir`.
Pure Rust is `minimal` with no `[[applications]]`. A custom BEAM payload that
does not need OTP or Elixir can use `minimal` when all dependencies named by
its `.app` resources are also declared as application payloads.

Each application's name and literal version must match `ebin/<name>.app`.
Names and canonical source roots must be unique; overlapping roots are
rejected. The builder packages each `ebin/` and optional `priv/` into a
deterministic archive with normalized paths, modes, ordering, and per-file
SHA-256 records. Symlinks and path traversal are rejected. The resulting
executable needs neither the application tree nor Erlang/Elixir tooling at
runtime; modules, the `.app` resource, and `code:priv_dir/1` data are served
from the embedded archives. Declared order is code-path order. Assembly makes
the applications loadable; it does not automatically start them. Normalization
applies to the archive container, not bytes inside `.beam` or other payload
files. Producers remain responsible for reproducible compiler flags and for
excluding build-machine paths from payload metadata.

One executable accepts at most 256 applications, 1 GiB of aggregate compressed
application archives, 2 GiB of aggregate uncompressed content, and 65,536
aggregate archive entries. Per-application file and size limits still apply.

`dreamvm build` (1) generates a thin bin crate -- one `use <crate> as _;`
per entry (link-time inventory registration does the rest) around
`dreamvm_cli::run()` -- plus a Cargo.toml pinning `dreamvm-cli = "=X.Y.Z"`
and preserving registry/git entries while rebasing local paths relative to the
generated crate; (2) extracts the unpublished DREAM and erly Cargo
sources carried by the installed CLI into `.dreamvm/source` and uses a relative
path dependency; external native crates can name the exact `dreamvm-native`
package normally, with the generator patching that facade to the bundled source
until publication; (3) runs `cargo build --release`, emitting the
binary as `dreamvm` beside the manifest and committing the resolved lockfile as
`dream.build.lock`; (4) stamps
`dreamvm:build_info/0` with the runtime profile, manifest + lockfile hashes,
an ordered `applications` list containing each name, version, and archive hash,
and an aggregate `application_bundle_sha256`. The generator shells out
to Cargo rather than embedding it, and the produced binary is
runtime-only. Generated binaries omit the source bundle, so their build
subcommand reports that a distribution build is required instead of recursively
adding assembly sources to every application binary. The generator lives in
the `dream` CLI (one artifact, cargo-style),
feature-gated if binary size ever argues.

Use `--output PATH` to choose another artifact path. `--eject DIR` also keeps
the generated Cargo project for teams that want to maintain or inspect it. The
project declares its own Cargo workspace, so ejecting beneath another workspace
does not accidentally inherit that workspace's package settings.

`dreamvm build` can drive Mix, rebar3, and Gleam projects or consume explicit
already-built trees. It does not implement a dependency resolver: each build
tool and its native lock remain authoritative.

**The escape hatch: `dreamvm build --eject`** leaves the generated bin
crate on disk. A hand-maintained bin crate is ejected output, not a
second mechanism.

**The complement: prebuilt first-party flavors.** Plain `dreamvm` stays
downloadable; apps with no third-party natives never touch any of this.

## Manifest placement (a deliberate split)

The build manifest does NOT live in the runtime `dream.toml`: that file
is boot-consumed VM configuration with a strict unknown-field-rejecting
parser. Keeping build inputs separate preserves strict validation for both
files:

- **`dream.build.toml`** -- the explicit `[runtime]` profile, optional ordered
  `[[beam_projects]]` and `[[applications]]`, and `[native]` crate list. Consumed by
  `dreamvm build` only.
- **Runtime `dream.toml`** gains one small, genuinely-runtime block:
  `[native] verified_against` -- the boot-time two-sided version
  binding (the Rust crate was built against Elixir wrapper version X;
  boot warns on mismatch). It gets a validation row like every other
  runtime key.

## Trust model

- **Explicit top-level only, never transitive.** Every `[native]` entry
  is full-trust code compiled into the VM, like taking a C NIF dependency. The
  manifest is the
  security-review surface; transitive auto-inclusion would hide it.
- **"You compile it, you trust it."** No sandbox claims (the sandboxed
  tier is the WASM horizon chapter). No capability-profile field in the
  manifest at v1 because an unenforced security field would mislead users.
  Native entry points receive capabilities through `Env`, so narrowing them is
  buildable later without an API break.
- **Prebuilt flavors, v1 supply chain:** first-party-built only; a
  small target matrix (gnu + musl published, cross-compile is cargo's
  job); SHA256 per target shipped INSIDE the package (not on the
  artifact host); a provenance pointer (source tag/commit per flavor);
  and a force-build-from-source option. Signature and attestation
  infrastructure is post-1.0.
- **`panic = "abort"` is refused** by the generator (the panic contract
  rides unwinding; `05-lifecycle.md`).
- **Rolling upgrades:** a cluster runs mixed native-crate versions the
  same way it runs mixed C-NIF versions on BEAM -- terms are terms on
  the wire; semantic skew is app-visible and app-owned. Documented with
  the standard mitigations (feature-flag gating, drain-then-roll), and
  `dreamvm:build_info/0` shows per-node roll progress.
- **CI requirements:** `dreamvm build` requires Rust in the application's CI
  image. Teams that do not build Rust can use prebuilt flavors and pure-BEAM
  dependencies.

Until DREAM's crates are published, assembly recompiles the CLI from its
bundled sources. The build host therefore also needs the pinned OTP and Elixir
toolchains used to create the embedded runtime archives. Missing toolchains fail
in the CLI build script with the required version and setup command. Publishing
the crates and prepacked runtime assets will replace this relative source
dependency with the exact registry version without changing the generated
application shape.

## Keep an existing NIF wrapper

A package can use the same Erlang or Elixir wrapper on DREAM and stock BEAM.
The native crate declares the wrapper module and library basename through the
SDK:

```rust
use dreamvm_native::prelude::*;

register_nif_interception! {
    package: "fast_hash",
    modules: ["Elixir.FastHash.Native"],
    library: "fast_hash_nif",
    load: already_loaded,
    verified: {
        min: "1.4.0",
        max: "1.4.0",
        provenance: "hex fast_hash 1.4.0",
    },
}
```

On stock BEAM, `load_nif/2` loads the package's shared library. In an assembled
DREAM binary, the declaration keeps the unchanged wrapper loaded and its native
functions dispatch to the Rust implementations linked into the binary. Package,
wrapper-module, and library-basename collisions fail when the VM starts. The
loaded wrapper's version is still checked against the declared range and warns
when it has drifted.

The declaration is metadata only. Register the package's functions through the
normal native function surface as well. Tokenboard's `ex_tokenize` package is
the end-to-end example.

## `dreamvm-test`: the out-of-tree test facade

Third-party native crates test themselves without booting a cluster:

- `Vm::new()` -- minimal substrate (one scheduler, no
  distribution, ms-class boot), BIF tables from the linked inventory.
- `vm.call(m, f, args)` runs an MFA to completion, driving traps and
  dirty offloads transparently; `vm.call_typed::<R: Request>()` speaks
  the same protocol types as production; `vm.decode::<T>()` uses the
  same codec.
- `vm.load_beam(bytes)` accepts wrapper modules so Tier-0 interception
  is testable end to end.
- Protocol assertions (`assert_received` / `try_received` /
  `assert_no_message` at a `drain()` quiescence point) and kill
  (`kill(pid)` runs the owner-down sweep) -- **LANDED v0.8 C3 as
  `dreamvm_test::LiveVm`.** These need a PERSISTENT scheduler, which the
  stateless `Vm` (per-call execution) does not expose, so they land on
  the persistent scheduler seam (`Vm::build_persistent_scheduler` +
  `SchedulerRuntime`) that the `Node` handle requires anyway -- the facade
  never re-implements boot wiring. `LiveVm::new()`
  boots it and installs a native message-SINK `RustProcess`; a term
  delivered to the sink is forwarded to a channel the facade drains, so
  the assertion is a plain receive rather than an off-thread mailbox
  read. Scripted responders (`stub_server::<R>` -- a real process, not a
  mock of the VM) following C2's `Request` remain a follow-on (a
  Node-spawned gen_server already serves the same role today); failing
  tests emit the same incident bundle production crashes get once E3's
  enrichment exists.
- A virtual clock (`advance_ms`) -- DEFERRED to the deterministic-sim
  time-model design (B5 adjudication): the shipped time source is an
  ambient `now_ms()` read at 15+ sites, and a piecemeal
  scheduler-field clock would under-deliver (idle-park bounds, tokio
  time in trap futures, and inet deadlines still read real time)
  while committing a runtime clock abstraction before the simulation design is
  settled.
  Facade tests drive real short timers until that design lands. See
  `open-questions.md`.
- **`#[dreamvm_test::test]`** (walk-adopted; shipped): the
  tokio::test-feel attribute -- `#[dreamvm_test::test] fn t(vm: &mut
  Vm)` expands to a plain `#[test]` wrapping `Vm::boot_test(|vm| ..)`,
  removing the per-test `Vm::new()` boilerplate. (Reconciled from
  the sketch's `#[dreamvm::test]`/`&Vm`: attributes need a proc-macro
  crate, and `.beam` loading needs `&mut`.)
- **Peer nodes (multi-node native tests).** The OTP 25+ `peer` model,
  natively: `Peer::start()` boots a second dreamvm node whose lifetime
  is BOUND to the test process (leak-proof -- the peer dies with its
  owner), with I/O forwarded and `peer.call_typed::<R>()` speaking the
  same `Request` types. This is how cross-node handoff, remote native
  spawn, and the acceptance test's survival behavior gets direct coverage
  without external orchestration -- a multi-node story Rust test
  harnesses simply do not have.
- **Oracle replay:** `dreamvm_test::replay(vm, module, function,
  oracle.toml)` consumes the workspace's committed-TOML differential
  format (ADR 0008; the format carries per-entry args + expected
  values but no MFA, so the caller names it -- reconciled from the
  sketch's 2-arg spelling at B5). A
  porting crate captures oracles from the ORIGINAL NIF on real BEAM
  (a provided escript) and replays them against its Rust kernels -- the
  same discipline first-party surfaces use, offered to the ecosystem.
- **Fixture provenance for the NON-port case.** The more common v0.8
  tester is not porting a NIF -- they are a Rust crate whose typed
  imports call a business-logic Elixir module that evolves
  independently, with no "original" to diff against. The convention:
  the BEAM-side team publishes versioned `.beam` fixtures from their
  CI (a fixtures artifact per release); the Rust crate PINS a fixture
  version in its dev-dependencies and `vm.load_beam`s it; drift
  surfaces as a `verified_against`-style warning when the pinned
  fixture version falls behind the wrapper version the manifest
  declares. Same discipline as oracle replay -- committed, versioned,
  provenance-stamped test inputs -- pointed at a moving target.

**Cross-compiling your own manifest.** The prebuilt-flavor matrix
covers first-party binaries; a team running `dreamvm build` against a
mixed fleet (x86_64 CI runners, arm64 nodes) builds PER TARGET on
matching runners (or via cargo cross-compilation where their native
deps allow) -- one manifest, N binaries, each `build_info`-stamped with
its triple; deploy matches triple to node. The musl-vs-gnu posture for
self-built binaries mirrors the first-party one (publish/build both
where the fleet mixes). Stated here because the 2am version of this
question is "why does the arm64 node crash-loop on an x86_64 binary."

Ships EARLY (first-party surfaces dogfood it), because the rustler port
guide (`09-acceptance.md` gate) is only credible if the testing story
exists when the first external port begins.
