# Contributing to DREAM

DREAM is a Rust implementation of a BEAM-compatible virtual machine. This
guide covers workspace setup, architecture boundaries, compatibility rules,
and the checks required to land a change. For user-facing capabilities, guides,
and reference contracts, see [docs/features.md](docs/features.md) and
[docs/README.md](docs/README.md).

## Set up the workspace

DREAM is a single unified Cargo workspace under `crates/`:

- `crates/erly-*` (layers 0 to 3): standalone BEAM primitives (identity,
  ETF, `.beam` codec, syntax, types, crashdump, storage, trace, EPMD,
  distribution, PCRE2 10.47 engine, and inspection) with zero upward coupling
  to `dreamvm-*`.
- `crates/dreamvm-*` (layers 10 to 16): the DREAM runtime, BIFs, execution
  engine, JIT, cluster, CLI, and public Rust SDK.

[`mise.toml`](mise.toml) pins Rust, Erlang, Elixir, Gleam, rebar3, `just`, and
`cargo-nextest`. Install those versions and verify the active environment:

```sh
mise install
mise current
```

Some integration tests compile locked Mix projects without network access.
Seed their package cache once while online:

```sh
mise exec -- bash scripts/seed-hex-fixtures.sh
```

Run `cargo xtask check-preflight-prerequisites` to diagnose a missing language
tool, package, PTY capability, or test runner without starting the full test
suite.

## Make a focused change

Before editing a crate, read its `Cargo.toml` and `src/lib.rs` rustdoc and
check its layer in [`crates/xtask/src/check_layers.rs`](crates/xtask/src/check_layers.rs).
Keep the change small enough that its behavior and failure modes are clear.
Add a test that would have failed before a bug fix whenever practical.

Use these repository entry points:

```sh
just gate       # check an integrated candidate
just check      # gate plus workspace unit and integration tests
just preflight  # complete local CI sweep
```

`just gate`, `just check`, and `just acceptance` collect failures once their
sweeps start. The target guard and acceptance runtime preparation can fail
before then. Nextest uses `fail-fast = false` from `.config/nextest.toml`.
For direct `cargo test` runs, use `--no-fail-fast` to continue across failing
test executables, as `just check` does.

When invoking `cargo nextest` or `cargo test` directly on crates that drive
BEAM execution, set `RUST_MIN_STACK=16777216` so worker threads share the
production interpreter stack size.

Run focused tests while iterating. Development checkpoints may be saved before
validation. Review the combined diff and run `just gate` on the integrated
candidate. Run one serialized `just preflight` before accepting and publishing
that candidate. Preflight checks the pinned tools and release prerequisites,
builds the workspace, and runs the nextest, doctest, SDK consumer, launcher
compatibility, and repository integrity checks.

The acceptance suite starts real OS processes and is intentionally separate:

```sh
just acceptance
just acceptance-test <suite>
just acceptance-test <suite> <test_name>
```

Changes to scheduler or thread-affinity invariants must also exercise the
relevant acceptance path with a debug binary. The recipes above build release
runtimes. For a source-backed test such as `liveview_deep_wire`, provision the
Mix fixtures and point the harness at the debug CLI.

```sh
mise exec -- just acceptance-fixtures
mise exec -- cargo build -p dreamvm-cli
target_dir=$(mise exec -- bash scripts/cargo-target-dir.sh)
DREAMVM_BIN="$target_dir/debug/dreamvm" DREAMVM_ACCEPTANCE_STRICT=1 \
  RUSTFLAGS="--cfg acceptance" RUST_MIN_STACK=16777216 \
  mise exec -- cargo test -p dreamvm-acceptance --test liveview_deep_wire -- --test-threads=1
```

For a test that needs an assembled runtime, set `cargo_profile = "dev"`
in the build manifest's `[rust]` table and point `DREAMVM_BIN` at that build.

Use `just --list` for the maintained examples and narrower checks. The
[`justfile`](justfile) is the authority on what each recipe runs.

## Preserve BEAM behavior

Changes visible to BEAM code must match the Erlang/OTP version installed from
[`mise.toml`](mise.toml). To bump the pin, update `[canonical]` in
[`otp-matrix.toml`](otp-matrix.toml), mirror it in `mise.toml`, then install the
new toolchain and run `mise exec -- cargo xtask regen-canonical`.
Verify uncertain behavior against OTP source or the published OTP documentation.
Cite the source in the commit message when it informs the implementation.

Apply the three-bucket rule before implementing an OTP detail or fixing a
failing differential test:

1. **Observable spec and real `.beam` or wire boundaries (must match):**
   documented language and BIF semantics, causal message and signal FIFO,
   external term and distribution wire formats, cross-node PID ordering, and
   entrypoints or tuple shapes directly matched by unmodified OTP `.beam`
   modules.
2. **Convergent natural designs (keep when simplest and fastest):** 61-bit
   signed immediate integers, compact `128 B` `ActorHot` with per-scheduler
   register files, 4,000-reduction slice budgets, pre-work resumable
   continuations, 32-way bitmap HAMT maps, per-function Cranelift JIT, and
   truthful byte accounting.
3. **Forbidden ERTS costumes (never add):** 60-bit small-integer clamps,
   shadow C word-size ledgers, second-pass reduction-billing walks, post-hoc
   fake trap parking, simulated C process-dictionary or AVL static-stack
   structures, or deleting fast Rust BIFs to imitate GC cadence.

Some quantities OTP leaves unspecified or non-deterministic: map iteration
order, exact reduction counts, GC timing and frequency, heap sizes, and
internal hash values. Normalize those quantities in differential tests rather
than transcribing ERTS internals.

- Use real `.beam` fixtures for bytecode behavior. Keep readable source beside
  committed generated artifacts and regenerate them with
  `cargo xtask gen-fixtures` (and `cargo xtask gen-companion-beams` if
  `crates/erly-beam/companion/erly_companion.erl` changes).
- Use differential tests for behavior that must match OTP. Do not regenerate an
  oracle merely to make a failing test green; inspect and explain the change.
- Test registered BIFs with the argument and return shapes used by their OTP
  wrappers. Helper-only tests do not establish compatibility.
- For mailbox object-identity tests, inspect the original value inside the
  receiver; `process_info(Pid, messages)` copies returned messages and cannot
  establish original mailbox identity.
- Keep scheduler threads free of blocking waits such as `Handle::block_on`.
  Use the owning runtime's operation and caller suspension path for async I/O.

See [BEAM compatibility](docs/concepts/beam-compatibility.md) and
[OTP implementation differences](docs/reference/otp-implementation-differences.md)
for the user-facing compatibility contract.

## Respect the architecture

Dependencies flow strictly downward through the crate layers (same-layer
DAGs allowed, no upward edges and no cycles).
[`crates/xtask/src/check_layers.rs`](crates/xtask/src/check_layers.rs) is the
authoritative layer map:

| Layer | Crates | Role |
| --- | --- | --- |
| `L0` | `erly-symbols` | Canonical atom, pid, ref, port, and node identities |
| `L1` | `erly-etf`, `erly-beam` | External Term Format and `.beam` codecs |
| `L2` | `erly-release`, `erly-syntax`, `erly-source`, `erly-types`, `erly-types-stdlib`, `erly-crashdump`, `erly-storage`, `erly-trace` | Release, syntax, types, forensics, storage, and trace codecs |
| `L3` | `erly-epmd`, `erly-dist`, `erly-inspect` | EPMD, distribution wire, and remote inspection |
| `L10` | `dreamvm-alloc`, `dreamvm-core-word` | Allocation-origin tracking and tagged word packing |
| `L11` | `dreamvm-core-heap`, `dreamvm-core-bif`, `dreamvm-nif`, `dreamvm-resources`, `dreamvm-etf` | Process heaps, BIF ABI, NIFs, resources, and runtime ETF |
| `L12` | `dreamvm-core-code`, `dreamvm-embedded-bundles`, `dreamvm-bif-stdlib`, `dreamvm-bif-crypto` | Code loading, embedded OTP/Elixir bundles, stdlib and crypto BIFs |
| `L13` | `dreamvm-core-actor`, `dreamvm-fiber`, `dreamvm-core-exec`, `dreamvm-ets`, `dreamvm-bif-io` | Actor kernel, fibers, bytecode interpreter, ETS, and I/O BIFs |
| `L14` | `dreamvm-core-jit`, `dreamvm-cluster` | Cranelift JIT/AOT compiler and distributed clustering |
| `L15` | `dreamvm-host-runtime`, `dreamvm-build`, `dreamvm-runner` | Host runtime integration, app assembly, and standalone runner |
| `L16` | `dreamvm`, `dreamvm-cli`, `dreamvm-liveview` | Public Rust SDK facade, CLI, and Rust LiveView |

Build-time, proc-macro, test/acceptance, shim, and tooling crates (`xtask`,
`dreamvm-test-support`, `dreamvm-test`, `dreamvm-test-macro`,
`linked-rustler-consumer`, `dreamvm-bif-macro`, `dreamvm-nif-derive`,
`dreamvm-liveview-macro`, `dreamvm-acceptance`, `rustler`,
`dreamvm-rustler-macros`) are excluded from layer enforcement.

Core execution paths:

```text
Rust app  -> dreamvm -> dreamvm-host-runtime -> dreamvm-core-{actor,exec,jit}
BEAM code -> erly-beam -> dreamvm-core-code -> dreamvm-core-{exec,jit} -> dreamvm-core-actor
```

Key architectural and engineering rules (see
[docs/contributing/README.md](docs/contributing/README.md) for the full project
contributing pages):

- **Layer and profile enforcement:** `cargo xtask check-layers` enforces no
  upward edges or same-layer cycles. `cargo xtask check-profiles` enforces
  `Apache-2.0` licensing, publishability boundaries, and the four-profile
  dependency closures (`actors`, `actors + cluster`, `beam-core`, and `full`).
- **Single canonical identity:** Atoms, pids, references, ports, and node names
  live once in `erly-symbols`; DREAM wraps them in `dreamvm-core-word` but
  never forks them.
- **Resilience and lock discipline:** Errors are values at format and protocol
  boundaries; use `panic!` only for framework-level invariants that cannot
  occur by construction. Never `.unwrap()` a VM mutex: recover plain internal
  containers with `unwrap_or_else(PoisonError::into_inner)`, and return a typed
  error (such as `ResourceError::Poisoned`) where caller code could observe
  torn state. Use `loom` (`RUSTFLAGS="--cfg loom" cargo test --test loom_*`)
  to model-check small concurrent primitives.
- **Simplicity and pre-1.0 posture:** Prefer readability, pure computation,
  enums over flag combinations, and typed errors. Favor the right design while
  DREAM is pre-1.0; delete dead variants and avoid compatibility shims for APIs
  that have not shipped as stable.
- **Safe Rust default and performance evidence:** Safe Rust is the default.
  Swappable algorithmic `unsafe` requires a default-off per-crate Cargo
  feature, an equivalent safe configuration, benchmark evidence on a realistic
  workload, and soundness testing of both configurations (ADR 0009). Measure
  performance on release builds against the pinned OTP, and keep raw session
  captures (JSON/JSONL dumps, logs, profiles, host inventories) out of git.

## Documentation and commits

Update public documentation when behavior or the public API changes. Write for
both a Rust developer who has never used Erlang or Elixir and a BEAM developer
who has never written Rust: start with an outcome and a smallest useful
example, bridge unfamiliar vocabulary, then add mental models, contracts,
limitations, and optional internals. Keep crate rustdoc self-contained for
docs.rs, and keep milestone history, internal task IDs, and commit SHAs out of
durable docs.

Write documentation prose in ASCII.

- `cargo xtask check-doc-style` checks for prose `--` separators in `docs/`,
  `examples/`, and top-level Markdown, with exemptions for code, CLI flags,
  and Markdown syntax.
- `cargo xtask check-doc-links` checks references to `docs/` pages in
  non-Markdown sources, local links and heading anchors from pages under
  `docs/`, and reachability from `docs/README.md`. The Markdown pass skips
  external links and placeholder destinations. The source scan has a
  shrink-only baseline.
- `cargo xtask check-parity-hygiene` scans Rust sources, tests, and active docs
  for specific parity-drift, retired-name, and local-path tokens.
  Test exceptions require a rationale. Active docs can name retired designs
  as historical, and the generated conformance reference is excluded.

In every change, identify whether the documentation effect is public,
internal-only, or none; a user-visible change is incomplete until the relevant
guide, example, reference page, or rustdoc describes it.

Follow the existing commit style shown by `git log --oneline`:

```text
area: imperative summary
area(scope): imperative summary
```

Keep the subject under 72 characters. Use the body to explain why the change
was needed, important tradeoffs, and external evidence such as OTP source.

For a defect, include a reproducer and the observed and expected behavior. Do
not publish credentials, cookies, or other sensitive material in a report.
Security-sensitive reports should go privately to the repository maintainers.

## Licensing

All crates in this repository are licensed under `Apache-2.0` (see
[`LICENSE`](LICENSE) and [`NOTICE`](NOTICE)).

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you shall be dual licensed under `Apache-2.0 OR MIT`,
without any additional terms or conditions.
