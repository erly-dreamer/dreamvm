# dreamvm-test-fixtures

Layer: exempt test infrastructure, per ADR 0001.

`dreamvm-test-fixtures` stores the committed `.beam` modules used throughout
DREAM's tests. Each project-owned fixture keeps readable source beside the
compiled bytes, and the crate exposes a small Rust API for loading those bytes
without requiring Erlang during a test run.

Use a committed fixture when exact bytecode, compiler independence, or
reproducibility matters. For short application-protocol tests that deliberately
exercise DREAM's hosted compiler, prefer `dreamvm_test::Vm::load_erl` or
`LiveVm::load_erl`.

## Layout

- `sources/` contains complete `.erl` modules and a small number of handwritten
  `.S` assembly sources.
- `fixtures/` contains the corresponding compiled `.beam` files and
  `.provenance.toml`.
- `fixtures/otp/` contains unmodified modules copied from the OTP version
  pinned in `mise.toml`.
- `src/lib.rs` embeds the files and provides the lookup API.

The public functions are:

```rust
pub fn fixture_bytes(name: &str) -> &'static [u8];
pub fn fixture_path(name: &str) -> PathBuf;
pub fn list_fixtures() -> &'static [&'static str];
pub fn otp_fixture_bytes(name: &str) -> Option<&'static [u8]>;
pub fn list_otp_fixtures() -> &'static [&'static str];
```

`fixture_bytes` accepts flat names such as `factorial` and namespaced OTP names
such as `otp/gen_server`. It panics for an unknown name because an unknown test
fixture is an authoring error. `fixture_path` is for flat project fixtures;
OTP fixtures should be loaded through the byte API.

## Adding or changing a fixture

- Add or edit the source under `sources/`.
- Run the pinned generator:

  ```console
  cargo xtask gen-fixtures
  ```

- Review the `.beam` and provenance changes together.
- Add its name to the `fixture_table!` in `src/lib.rs`; `fixture_bytes` and `list_fixtures` derive from it. A second generation that reuses an existing module name also goes in `SHARED_MODULE_FIXTURES`.
- Run the focused byte check and the normal gate:

  ```console
  cargo xtask verify-fixtures-deep my_fixture
  cargo xtask check-fixture-provenance
  just gate
  ```

`gen-fixtures` compiles `.erl` sources with the mise-pinned `erlc`,
`+deterministic`, and a scrubbed compiler environment. It recompiles when a
source hash, the OTP pin, or the compile-pipeline fingerprint changes. A source
may select whole-file gzip output with `-compile(compressed).`, using the
same compiler pipeline and provenance checks. The compressed loader fixture
exercises this executable representation. Pass
`--force` when validating the whole corpus from scratch.

When a test needs two generations of the same module, keep the first source
under the module's name and give later sources a suffix such as `_v2`. Later
sources still declare the original module. The generator compiles them through
a correctly named temporary copy, then restores the suffixed fixture filename.
Expose every generation through `fixture_bytes`; include only the first in
`list_fixtures`, whose entries must map one-to-one to BEAM module names.

Handwritten assembly and escript-generated fixtures have separate build
recipes. The general generator records their input hashes but does not replace
their prebuilt bytes.

## Verification commands

The fixture tools serve different costs and failure modes:

- `cargo xtask check-fixture-provenance` is the normal gate. It requires every
  committed `.beam` to have a source record and checks recorded source hashes.
- `cargo xtask verify-fixtures-deep [STEM ...]` recompiles Erlang fixtures in
  temporary directories and byte-compares them with the committed files. With
  no stems it checks the complete Erlang corpus and starts hundreds of compiler
  processes, so use the full form at release or fixture-integrity checkpoints.
- `cargo xtask verify-otp-fixtures` compares the modules under `fixtures/otp/`
  with the pinned OTP installation.
- `cargo xtask refresh-fixture-provenance` records a new precompiled or
  recipe-generated fixture without OTP. It refuses to update a changed,
  previously recorded `.erl` source because a hash-only update cannot prove
  that the bytecode was rebuilt.

The provenance file records the OTP version, compile-pipeline fingerprint,
generation time, source commit, and one SHA-256 per fixture source. The source
commit is informational; it does not make unrelated commits rewrite the file.

## Ownership boundaries

This crate owns fixture sources, compiled bytes, and lookup names. It does not
own:

- expected results or differential oracles, which live with the consuming
  crate's tests;
- test-driving helpers, which belong in `dreamvm-test` or
  `dreamvm-test-harness`;
- compiler behavior, which comes from the pinned upstream language toolchain;
- runtime code loading, parsing, or execution.

The crate has no runtime dependencies or I/O path. `include_bytes!` embeds the
fixture corpus at compile time, and lookups return static slices. If the corpus
eventually makes compile time or test binary size materially worse, measure the
cost before replacing this simple model with filesystem loading.

## Test expectations

Crate tests require every registered fixture to contain BEAM bytes, every
listed flat fixture to have an on-disk path, every OTP name to resolve under
`fixtures/otp/`, and every reachable fixture to appear in the registry.
Consuming crates provide behavioral and differential coverage for the modules
they load.
