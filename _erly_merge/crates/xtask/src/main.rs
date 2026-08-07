//! Internal build-time task runner for the erly workspace -- never a
//! published library.
//!
//! Run the CI gates, regenerate differential-test oracles and fixtures
//! against the pinned OTP/Elixir/Gleam toolchain, and check internal
//! scope-doc coherence. Invoked as `cargo xtask <subcommand>` via the
//! alias in `.cargo/config.toml`.
//!
//! ```text
//! # run every CI gate locally, stopping at the first failure
//! cargo xtask preflight
//!
//! # regenerate a differential oracle against the pinned OTP
//! cargo xtask gen-etf-oracle
//!
//! # verify a committed corpus has not drifted
//! cargo xtask check-types-stdlib
//! ```
//!
//! # Background
//!
//! `xtask` is the Cargo convention for repo-specific automation: a
//! binary crate aliased as `cargo xtask` that lives outside the
//! published crate graph. It is build-time tooling; nothing in the
//! runtime layer depends on it, and it is exempt from the layer rule
//! that `check-layers` enforces.
//!
//! Most commands drive a canonical implementation (real OTP, Elixir, or
//! Gleam, pinned via `mise`) over a curated input set and write the
//! captured output into a crate's `tests/fixtures/` as a committed
//! oracle or fixture. The matching Rust test then decodes that
//! committed data and asserts typed results, so format and protocol
//! crates test against real bytes rather than hand-rolled models.
//!
//! # Main entry points
//!
//! The commands fall into four groups (the per-command reference below
//! gives the full inventory):
//!
//! - **Gates and drift checks** (`preflight`, `check-layers`,
//!   `check-msrv`, `check-scope-docs`, `check-roadmap-status`,
//!   `check-deferrals`, ...): verify formatting, layering, MSRV, and
//!   scope-doc coherence. Cargo only.
//! - **Oracle generation** (`gen-*-oracle`): drive a probe against a
//!   real toolchain peer and write a committed oracle file that a Rust
//!   test decodes.
//! - **Fixture generation** (`gen-*-fixtures`): drive a toolchain to
//!   emit committed binary or text fixtures (BEAM blobs, ETF, crash
//!   dumps, ...).
//! - **Corpus generation** (`gen-types-stdlib`, `gen-companion-beams`):
//!   emit committed Rust source or per-matrix BEAM blobs consumed by a
//!   crate's `src/`.
//!
//! # Related crates
//!
//! `xtask` feeds the runtime crates under `crates/erly-*` by
//! regenerating their committed `tests/fixtures/` oracles and (for
//! `erly-types-stdlib`) their `src/generated/` builder source. It does
//! not follow the codec/client triplet shape used by the runtime
//! crates.
//!
//! # Runtime stance and limitations
//!
//! Binary, build-time, not published. Oracle and fixture commands need
//! the toolchain pinned in `mise.toml` (OTP, Elixir, Gleam) on `PATH`;
//! `gen-ei-term-oracle` and `gen-ei-print-oracle` also need a C
//! compiler, and oracles that start distributed peer nodes need a
//! reachable `epmd`. Gate commands (`preflight`, `check-layers`,
//! `check-scope-docs`, ...) need only Cargo; `check-msrv` additionally
//! needs the rustup-managed MSRV toolchain.
//!
//! Runtime crates declare their layer in `layer_map`; `xtask` itself is
//! exempt via the `excluded` set in `check-layers`.
//!
//! # Subcommand reference
//!
//! ```text
//! Usage: cargo xtask <subcommand>
//!
//! Subcommands:
//!   preflight                  Run every CI gate locally; fail fast on the first.
//!   preflight-matrix           Run release-readiness live OTP checks across
//!                              the supported peer-OTP matrix.
//!   check-otp-matrix           Validate otp-matrix.toml and installed Erlang
//!                              versions.
//!   check-layers               Verify no crate depends upward on a higher-layer
//!                              workspace crate. Same-layer DAGs are allowed.
//!                              The layer map below is authoritative.
//!   check-msrv                 Enforce the workspace-declared MSRV by running
//!                              `cargo +<rust-version> check --workspace --exclude xtask`.
//!                              The toolchain must be installed via rustup; xtask
//!                              is excluded because it is build-time tooling not
//!                              part of the published surface. Part of `preflight`.
//!   check-roadmap-status       Verify every scope doc's Status: line matches
//!                              the at-a-glance table in docs/design/02-roadmap.md,
//!                              AND that no `ready` crate still lists pending
//!                              "Must build before ready" items. Part of `preflight`.
//!   check-deferrals            Verify that every entry under "### Deferred (with
//!                              engineering reason)" in each scope doc carries a
//!   check-scope-docs           Mechanically verify scope-doc-vs-code coherence:
//!                              (1) variant-count claims ("N variants") against enum
//!                              body counts; (2) named-type existence for Rust paths
//!                              in backticks (CamelCase::CamelCase); (3) test-count
//!                              claims ("N tests" near a tests/*.rs reference);
//!                              (4) dead workspace-crate deps (path = "../erly-X"
//!                              with no erly_X usage in src/). Part of `preflight`.
//!   check-conflict-markers     Reject committed merge-conflict marker lines
//!                              (`<`x7, `|`x7, `>`x7 at column 0) anywhere under
//!                              docs/ or crates/. The scope-doc stages read only
//!                              docs/crates/, so a corrupted docs/upstream-footguns.md
//!                              reached main with all four diff3 marker lines intact
//!                              and no gate saw it. `=======` is not checked -- it is
//!                              a markdown heading underline. Part of `preflight`.
//!   check-reexports            Verify that every workspace type named in a crate's
//!                              public surface (struct / variant fields, fn and
//!                              inherent-method signatures including `dyn Trait` and
//!                              `impl Trait`, aliases, free and associated consts,
//!                              an associated type's default and bounds, the bounds
//!                              on a public type's own generic parameters, and a
//!                              public trait's supertraits) is nameable
//!                              from that crate's own `lib.rs`, so a consumer never
//!                              has to add a dependency -- or hunt through a
//!                              submodule -- just to spell a type it was handed. A
//!                              `pub use` below the root does not count. Resolves
//!                              through rustdoc JSON under `--all-features`, so it
//!                              needs a nightly
//!                              toolchain (`ERLY_RUSTDOC_TOOLCHAIN` overrides the
//!                              default `nightly`). Tolerated gaps are listed with a
//!                              reason in `crates/xtask/reexport-baseline.txt`; the
//!                              gate fails on unlisted gaps, on stale listings, on
//!                              duplicate ledger keys, on any line still marked
//!                              `todo:unreviewed`, and on any line claiming
//!                              `todo:pre-dates-the-gate` for a gap the integration
//!                              branch's own ledger does not carry
//!                              (`ERLY_REEXPORT_BASELINE_REF` names that branch;
//!                              `origin/main` then `main` by default). So the
//!                              ledger only shrinks and a regeneration cannot be
//!                              committed unread. `--write-baseline` regenerates it,
//!                              preserving existing reasons. Part of `preflight`.
//!
//!                              recognisable engineering-reason marker (`*Engineering
//!                              reason:*` or `Engineering reason:`), and does not
//!                              rely solely on anti-pattern non-reasons
//!                              ("no caller yet", "later phase", "future release",
//!                              "API shape is uncertain", etc.). Part of `preflight`.
//!                              Escape hatch: append `<!-- allowed-no-caller -->`
//!                              to an entry that is genuinely speculative-ergonomics
//!                              and legitimately has no caller yet.
//!   gen-app-runtime-oracle     Regenerate the erly-app-runtime BIF-decoder oracle by
//!                              driving `oracles/app-runtime/probe.erl`: starts one real
//!                              OTP peer node, loads a synthetic `oracle_app` via
//!                              `application:load/1` with known catalogue values, invokes
//!                              each curated BIF (which_applications, loaded_applications,
//!                              get_all_env, get_all_key, get_application, get_key) via
//!                              rpc:call, and captures the raw reply as `term_to_binary`
//!                              hex. 14 scenarios covering all distinct decoder branches
//!                              (Vec<ApplicationEntry>, proplist, Some(AppKeys), None,
//!                              Some(Atom), ApplicationKeyValue String/AtomList/Env/Mod,
//!                              None for unknown app). Runs under the mise-pinned OTP.
//!                              Writes `app_runtime_oracle.toml` under
//!                              `crates/erly-app-runtime/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd`.
//!   gen-atom-oracle            Regenerate the erly-symbols atom oracle by driving
//!                              `oracles/atom/probe.erl` against the curated input set
//!                              in `oracles/atom/inputs.toml`. Requires OTP on PATH
//!                              (pinned via `mise.toml`).
//!   gen-identity-order-oracle  Regenerate the erly-symbols PID and port ordering
//!                              oracle with the mise-pinned OTP.
//!   gen-elixir-module-oracle   Regenerate the erly-symbols Elixir-module oracle by
//!                              driving `oracles/elixir-module/probe.exs` against the
//!                              curated input set in `oracles/elixir-module/inputs.toml`.
//!                              Requires Elixir on PATH (pinned via `mise.toml`).
//!   gen-elixir-dbgi-oracle     Regenerate the erly-elixir-dbgi differential oracle by
//!                              driving `oracles/elixir-dbgi/probe.exs` over the curated
//!                              .ex fixtures in `oracles/elixir-dbgi/inputs.toml`. The
//!                              probe compiles each .ex file with the pinned Elixir and
//!                              extracts the Dbgi chunk structural fingerprint. Requires
//!                              Elixir on PATH (pinned via `mise.toml`).
//!   gen-etf-oracle             Regenerate the erly-etf differential oracle by driving
//!                              `oracles/etf/probe.erl` against the curated Erlang term
//!                              sources in `oracles/etf/inputs.toml`. Requires OTP on
//!                              PATH (pinned via `mise.toml`).
//!   gen-etf-term-order-oracle  Regenerate the erly-etf term-order oracle by driving
//!                              `oracles/etf-term-order/probe.erl` (OTP standard term
//!                              order via `<` / `>`) over the curated term pairs in
//!                              `oracles/etf-term-order/inputs.toml`. Requires OTP on
//!                              PATH (pinned via `mise.toml`).
//!   gen-beam-format-oracle     Regenerate the erly-beam-format structural oracle by
//!                              driving `oracles/beam-format/probe.erl` against the
//!                              curated BEAM fixtures in
//!                              `oracles/beam-format/inputs.toml`. Requires OTP on
//!                              PATH (pinned via `mise.toml`).
//!   gen-beam-disasm-oracle     Regenerate the erly-beam-disasm differential oracle by
//!                              driving `oracles/beam-disasm/probe.erl`
//!                              (beam_disasm:file/1) against the curated BEAM fixtures in
//!                              `oracles/beam-disasm/inputs.toml`. Requires OTP on
//!                              PATH (pinned via `mise.toml`).
//!   gen-cookie-oracle          Regenerate the erly-cookie validation oracle by
//!                              driving `oracles/cookie/probe.erl` (verbatim copy of
//!                              OTP auth.erl's check_cookie / check_attributes
//!                              functions) against curated content+mode inputs in
//!                              `oracles/cookie/inputs.toml`. Requires OTP on PATH
//!                              (pinned via `mise.toml`).
//!   gen-code-oracle            Regenerate the erly-code BIF-decoder oracle by driving
//!                              `oracles/code/probe.erl`: starts one real OTP peer node
//!                              (all kernel/stdlib modules loaded at boot), loads two
//!                              ephemeral modules (`oracle_eph`, `oracle_eph2`) for the
//!                              purge/soft_purge scenarios, then invokes each curated BIF
//!                              (all_loaded, which, module_status, get_path, get_mode,
//!                              purge, soft_purge) via rpc:call. 10 scenarios covering
//!                              all distinct decoder branches (Vec<ModuleEntry> non-empty,
//!                              Some(File), None for non_existing, Some(Preloaded),
//!                              Loaded status, NotLoaded status, Vec<String> path list,
//!                              Interactive mode, PurgeResult did_kill false,
//!                              SoftPurgeResult Purged). Runs under the mise-pinned OTP.
//!                              Writes `code_oracle.toml` under
//!                              `crates/erly-code/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd`.
//!   gen-file-oracle            Regenerate the erly-file reply oracle by driving
//!                              whole-file, directory, metadata, mutation, and link
//!                              scenarios against the mise-pinned OTP.
//!   gen-companion-beams        Compile `erly_companion.erl` against every OTP major
//!                              in the supported matrix and write the resulting .beam
//!                              blobs to `crates/erly-companion-beams/beams/`.
//!                              Requires mise plus every Erlang row in
//!                              `otp-matrix.toml`.
//!   check-companion-beams      Re-compile every matrix row into a tempdir and
//!                              byte-compare against the committed .beam blobs.
//!                              Fails on drift; part of `preflight`.
//!   gen-erl-ast-oracle         Regenerate the erly-erl-ast structural oracle by
//!                              driving `oracles/erl-ast/probe.erl` over the curated
//!                              Erlang source modules in `oracles/erl-ast/inputs.toml`.
//!                              The probe compiles each module with debug_info and
//!                              extracts the absform list. Requires OTP on PATH
//!                              (pinned via `mise.toml`).
//!   gen-epmd-oracle            Regenerate the erly-epmd differential oracle by
//!                              driving `oracles/epmd/probe.erl` against a real EPMD
//!                              daemon on port 14369. The probe exercises each curated
//!                              scenario (register, port_please, names, kill) and
//!                              captures the exact wire bytes exchanged. Requires OTP
//!                              (`escript`, `epmd`) on PATH (pinned via `mise.toml`).
//!   gen-erldist-oracle         Regenerate the erly-erldist differential oracle by
//!                              driving `oracles/erldist/probe.erl` against real OTP
//!                              `erl` subprocesses. The probe acts as a TCP acceptor,
//!                              completes or rejects the distribution handshake, and
//!                              captures the raw byte streams in both directions.
//!                              Requires OTP (`escript`, `erl`, `epmd`) on PATH
//!                              (pinned via `mise.toml`).
//!   gen-spec-oracle            Regenerate the erly-spec structural oracle by
//!                              driving `oracles/spec/probe.erl` over the curated
//!                              Erlang source modules in `oracles/spec/inputs.toml`.
//!                              The probe compiles each module with debug_info and
//!                              extracts the absform list, then computes a
//!                              spec-focused fingerprint. Requires OTP on PATH
//!                              (pinned via `mise.toml`).
//!   gen-system-info-oracle     Regenerate the erly-system-info BIF-decoder oracle
//!                              by driving `oracles/system-info/probe.erl`: starts
//!                              one real OTP peer node, invokes each curated BIF
//!                              (system_info/1, statistics/1, memory/0,1, nodes/0)
//!                              via rpc:call, and captures the raw reply as
//!                              `term_to_binary` hex. 21 scenarios covering all
//!                              distinct decoder branches (String, UnsignedInteger,
//!                              Integer, Boolean, EmuFlavor, BuildKind,
//!                              LogicalProcessors, TimeOffset, TimeWarpMode,
//!                              HeapSizes, OpaqueTerm, MultiScheduling,
//!                              DynamicTrace, statistics Integer/Pair/GarbageCollection/
//!                              Io/IntegerList, memory/0 MemorySnapshot, memory/1
//!                              u64, nodes/0 empty list). Runs under the mise-pinned
//!                              OTP. Writes `system_info_oracle.toml` under
//!                              `crates/erly-system-info/tests/fixtures/`. Requires
//!                              `mise` and a reachable `epmd`.
//!   gen-types-stdlib           Generate the erly-types-stdlib signature corpus:
//!                              drive the spec-lowering pipeline over the pinned
//!                              OTP stdlib/kernel/erlang module set and emit
//!                              committed builder source under src/generated/.
//!                              Requires the mise-pinned OTP + rustfmt on PATH.
//!   check-types-stdlib         Re-render the erly-types-stdlib corpus and
//!                              byte-compare against the committed source (drift
//!                              gate; the corpus's check-companion-beams).
//!   check-types-stdlib-coverage
//!                              Assert every documented function in the corpus
//!                              module set carries a -spec (completeness gate;
//!                              guards against silent drift on OTP bumps).
//!   gen-elixir-spec-oracle     Compile the erly-elixir-spec cross-language
//!                              differential oracle fixtures: elixir_spec_sample.ex
//!                              (Elixir) and erly_elixir_spec_sample.erl (Erlang)
//!                              -> tests/fixtures/. The Rust oracle test then
//!                              compares FunctionType / TypeExpr bodies from both
//!                              parse paths after anno erasure. Requires Elixir and
//!                              OTP on PATH (pinned via `mise.toml`).
//!   gen-appup-fixtures         Regenerate the erly-appup fixture ETF files by
//!                              driving `oracles/appup/probe.erl` against the
//!                              curated `.appup` source files in
//!                              `oracles/appup/inputs.toml`. Requires OTP on PATH
//!                              (pinned via `mise.toml`).
//!   gen-relup-fixtures         Regenerate the erly-relup fixture ETF files by
//!                              driving `oracles/relup/probe.erl` against the
//!                              curated `.relup` source files in
//!                              `oracles/relup/inputs.toml`. Requires OTP on PATH
//!                              (pinned via `mise.toml`).
//!   gen-release-fixtures       Regenerate the erly-release test fixture tarballs.
//!                              Deletes the existing fixture tarballs and runs
//!                              `cargo build -p erly-release` so that `build.rs`
//!                              regenerates them. No OTP required.
//!                              See `crates/erly-release/tests/fixtures/README.md`.
//!   gen-rpc-oracle             Regenerate the erly-rpc differential oracle by
//!                              driving `oracles/rpc/probe.erl` against real OTP
//!                              `erl` subprocesses. The probe reuses the erldist
//!                              handshake machinery and captures the post-handshake
//!                              REG_SEND frame carrying the gen_call or gen_cast
//!                              envelope for each curated rpc:call / rpc:cast
//!                              scenario. Requires OTP (`escript`, `erl`, `epmd`)
//!                              on PATH (pinned via `mise.toml`).
//!   gen-erl-term-oracle        Regenerate the erly-erl-term differential oracle by
//!                              driving `oracles/erl-term/probe.erl` over the curated
//!                              Erlang source snippets in `oracles/erl-term/inputs.toml`.
//!                              The probe calls erl_parse:parse_term/1 on each snippet
//!                              and emits term_to_binary/1 as ETF hex. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-ei-term-oracle         Regenerate the erly-ei-term differential oracle by
//!                              compiling `oracles/ei-term/probe.c` against the pinned
//!                              OTP libei and driving the real ei_x_format_wo_ver (the
//!                              erl_call -a parser) over `oracles/ei-term/inputs.toml`.
//!                              Emits the ei_x_buff bytes as hex (or ERR on rejection).
//!                              Requires the pinned OTP (libei) and a C compiler (`cc`).
//!   gen-ei-print-oracle        Regenerate the erly-ei-print differential oracle by
//!                              compiling `oracles/ei-print/probe.c` against the pinned
//!                              OTP libei and driving the real ei_print_term (the
//!                              erl_call result printer) over the curated Term corpus in
//!                              `oracle/ei_print.rs`. Emits the printed text (or ERR on
//!                              rejection). Requires the pinned OTP (libei) and a C
//!                              compiler (`cc`).
//!   sync-fixture-cache         Populate or update the project-local OTP source cache
//!                              at `target/fixture-cache/otp/`. Clones the repo on first
//!                              use (full clone); runs `git pull --ff-only` on subsequent
//!                              calls. The gen-app-resource-fixtures and
//!                              gen-boot-script-fixtures commands call `ensure_otp_cache`
//!                              automatically, so you only need this command when you want
//!                              to explicitly refresh the cached clone.
//!   gen-boot-script-fixtures   Copy the OTP bootstrap `.boot` files into
//!                              `crates/erly-boot-script/tests/fixtures/`. Source
//!                              paths come from the project-local OTP source cache
//!                              (`target/fixture-cache/otp/`); the cache is populated
//!                              on first use via `ensure_otp_cache`. No OTP toolchain
//!                              required -- the command copies binary files directly.
//!   gen-behaviours-fixtures    Copy OTP stdlib `gen_server.beam` and `supervisor.beam`
//!                              into `crates/erly-behaviours/tests/fixtures/`, then
//!                              compile the hand-written Erlang source fixtures
//!                              (`gen_server_callbacks.erl`, `minimal_gen_server.erl`,
//!                              `incomplete_gen_server.erl`) from
//!                              `tests/fixtures/sources/` with `erlc +debug_info`.
//!                              Requires OTP (`erl`, `erlc`) on PATH (pinned via
//!                              `mise.toml`).
//!   gen-app-resource-fixtures  Copy the curated OTP `.app.src` files into
//!                              `crates/erly-app-resource/tests/fixtures/`. Source
//!                              paths come from the project-local OTP source cache
//!                              (`target/fixture-cache/otp/`); the cache is populated
//!                              on first use via `ensure_otp_cache`. No OTP toolchain
//!                              required -- the command copies text files.
//!   gen-crashdump-fixtures     Generate the erly-crashdump test fixture crash dumps.
//!                              Spins up ephemeral OTP nodes with `-noshell`, triggers
//!                              `erlang:halt/1`, and copies the resulting erl_crash.dump
//!                              files into `crates/erly-crashdump/tests/fixtures/`.
//!                              Requires OTP (`erl`) on PATH (pinned via `mise.toml`).
//!   gen-gleam-cache-fixtures   Regenerate the erly-gleam-cache real-fixture corpus.
//!                              Builds each fixture project from the committed
//!                              `.gleam` source files under `tests/fixtures/`
//!                              via `gleam build` in /tmp and copies the resulting
//!                              .cache files into
//!                              `crates/erly-gleam-cache/tests/fixtures/`, plus
//!                              `gleam/result` out of `gleam_stdlib` (the only
//!                              reachable source of inlinable function bodies).
//!                              Requires Gleam on PATH at the mise-pinned version
//!                              and network access for the stdlib fixture.
//!   gen-gleam-module-oracle    Regenerate the erly-symbols Gleam-module oracle.
//!                              Writes a dependency-free Gleam project in /tmp
//!                              containing one module per curated input in
//!                              `oracles/gleam-module/inputs.toml` plus an
//!                              aggregator that calls into all of them, runs
//!                              `gleam build`, and records the `-module`
//!                              attribute, artefact file stem, and remote-call
//!                              spelling the compiler emitted for each.
//!                              Requires Gleam on PATH at the mise-pinned
//!                              version and the pinned OTP (`gleam build`
//!                              shells out to erlc). No network access.
//!   gen-core-erlang-oracle     Regenerate the erly-core-erlang differential oracle by
//!                              driving `oracles/core-erlang/probe.erl` against every
//!                              `.erl` input in `oracles/core-erlang/inputs/`
//!                              (the command scans the directory; the corpus
//!                              grows as new inputs land). For each input the
//!                              probe compiles via `compile:forms/2` with
//!                              `[to_core, binary, no_copt]` and emits an ETF hex
//!                              file (`.cmodule.etf.hex`) and a `core_pp:format/1`
//!                              text file (`.core.txt`) into
//!                              `oracles/core-erlang/outputs/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-trace-events-fixtures  Generate the erly-trace-events test fixture binary trace
//!                              files. Spins up ephemeral OTP nodes with `-noshell
//!                              -no_epmd`, runs four known trace scenarios through
//!                              `dbg:tracer(port, dbg:trace_port(file, _))`, and copies
//!                              the results into
//!                              `crates/erly-trace-events/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-trace-events-oracle    Regenerate the erly-trace-events differential oracle by
//!                              driving `oracles/trace-events/probe.erl` against each
//!                              fixture in `crates/erly-trace-events/tests/fixtures/`.
//!                              Emits a per-fixture TOML digest covering frame count,
//!                              drop count, tag set, and timestamp presence. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-crashdump-oracle       Regenerate the erly-crashdump differential oracle by
//!                              driving `oracles/crashdump/probe.erl` against each
//!                              fixture in `crates/erly-crashdump/tests/fixtures/`.
//!                              Emits a TOML digest of per-fixture header, process,
//!                              port, ETS, distribution, and memory fields. Requires
//!                              OTP (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-dets-fixtures          Regenerate the committed DETS binary fixtures
//!                              (set / bag / duplicate_bag) under
//!                              `crates/erly-dets/tests/fixtures/`. Drives `erl`
//!                              with a deterministic insert script; the resulting
//!                              .dets bytes are committed alongside the oracle.
//!   gen-disk-log-fixtures      Regenerate disk_log fixtures (halt-log,
//!                              mnesia .DCL, wrap-log + .idx + .siz)
//!                              under crates/erly-disk-log/tests/fixtures/.
//!   gen-disk-log-oracle        Regenerate the erly-disk-log differential
//!                              oracle by driving oracles/disk-log/probe.erl
//!                              over each fixture.
//!   gen-dets-oracle            Regenerate the erly-dets differential oracle by
//!                              driving `oracles/dets/probe.erl` against each
//!                              fixture. Emits a per-fixture TOML digest of
//!                              (table_type, keypos, no_objects, no_keys,
//!                              sorted-hex-encoded objects). Requires OTP
//!                              (`escript`) on PATH.
//!   gen-mnesia-fixtures        Regenerate mnesia data-directory fixtures
//!                              under crates/erly-mnesia/tests/fixtures/
//!                              by driving real mnesia through curated
//!                              workflows (schema-only, disc_copies typical,
//!                              disc_only_copies typical, bag_typical).
//!   gen-mnesia-oracle          Regenerate the erly-mnesia differential
//!                              oracle by driving oracles/mnesia/probe.erl
//!                              against each fixture directory. Emits a
//!                              per-table TOML digest plus a directory summary.
//!   gen-ttb-fixtures           Regenerate the erly-ttb test fixture binary
//!                              trace files by driving ttb against the curated
//!                              scenarios and copying the resulting binary trace
//!                              outputs into `crates/erly-ttb/tests/fixtures/`.
//!                              Requires OTP (`escript`) on PATH (pinned via
//!                              `mise.toml`).
//!   gen-ttb-oracle             Regenerate the erly-ttb differential oracle by
//!                              driving `oracles/ttb/probe.erl` against each
//!                              fixture and emitting a per-fixture TOML digest.
//!                              Requires OTP (`escript`) on PATH (pinned via
//!                              `mise.toml`).
//!   gen-eprof-fixtures         Regenerate the erly-eprof test fixture analysis text
//!                              files. Drives eprof against five curated workloads
//!                              (procs-typical, total-typical, multi-process, empty,
//!                              filtered-empty) and writes `eprof.log` + `oracle.term`
//!                              into `crates/erly-eprof/tests/fixtures/`. Requires
//!                              OTP (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-eprof-oracle           Regenerate the erly-eprof differential oracle by
//!                              driving `oracles/eprof/probe.erl` against the
//!                              `oracle.term` files in each fixture directory.
//!                              Writes `eprof_oracle.toml` under
//!                              `crates/erly-eprof/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-cprof-fixtures         Regenerate the erly-cprof test fixture ETF files.
//!                              Drives cprof against three curated workloads
//!                              (typical-analyse-1, single-module, empty) and writes
//!                              `cprof.etf` into `crates/erly-cprof/tests/fixtures/`.
//!                              Requires OTP (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-cluster-ets-oracle     Regenerate the erly-cluster ets inline-parser oracle
//!                              by driving `oracles/cluster-ets/probe.erl`: starts one
//!                              real OTP peer node, creates four ETS tables (named set,
//!                              named bag, named ordered_set, unnamed set) with distinct
//!                              properties, fixes one via `ets:safe_fixtable/2`, then
//!                              invokes `ets:all/0`, `ets:info/1`, and `ets:info/2`
//!                              (fixed + safe_fixed_monotonic_time) via rpc:call.
//!                              12 scenarios covering all distinct decoder branches:
//!                              EtsTableId Reference/Name dispatch; EtsType set/bag/
//!                              ordered_set; EtsProtection public/protected/private;
//!                              missing-table undefined; fixed true/false/undefined;
//!                              EtsFixation Fixed/NotFixed/undefined.
//!                              Runs under the mise-pinned OTP. Writes
//!                              `cluster_ets_oracle.toml` under
//!                              `crates/erly-cluster/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd`.
//!   gen-cprof-oracle           Regenerate the erly-cprof differential oracle by
//!                              driving `oracles/cprof/probe.erl` against the
//!                              `cprof.etf` files in each fixture directory.
//!                              Writes `cprof_oracle.toml` under
//!                              `crates/erly-cprof/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-project-lock-fixtures  Copy the four lock-file fixtures (rebar.lock and
//!                              mix.lock from external repos in ~/github/) into
//!                              `crates/erly-project-lock/tests/fixtures/`. No
//!                              toolchain required -- text files are copied directly.
//!   gen-project-probe-oracle   Regenerate the erly-project-probe differential
//!                              oracle by running `mix deps.tree --format=plain`,
//!                              `rebar3 tree`, `gleam deps tree`, and
//!                              `gleam deps list` against each fixture project
//!                              under `crates/erly-project-probe/tests/fixtures/projects/`.
//!                              Writes verbatim stdout to the corresponding oracle
//!                              file under `crates/erly-project-probe/tests/fixtures/oracle/`.
//!                              Requires mix, rebar3, and gleam on PATH (mise-pinned).
//!   gen-ets-snapshot-fixtures  Regenerate the erly-ets-snapshot test fixture binary
//!                              files. Drives ets:new + ets:insert + ets:tab2file for
//!                              five curated scenarios (set-typical, ordered-set-typical,
//!                              bag-typical, empty-set, named-table) and writes
//!                              snapshot.ets into each fixture directory under
//!                              `crates/erly-ets-snapshot/tests/fixtures/`. Requires
//!                              OTP (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-ets-snapshot-oracle    Regenerate the erly-ets-snapshot differential oracle by
//!                              driving `oracles/ets-snapshot/probe.erl` against each
//!                              fixture. The probe calls `ets:tabfile_info/1` and reads
//!                              the trailer via disk_log. Writes `ets_oracle.toml` under
//!                              `crates/erly-ets-snapshot/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-cover-fixtures         Regenerate the erly-cover .coverdata fixtures. Drives
//!                              `cover:start` + `cover:compile` on hand-built worker
//!                              modules with deterministic workloads, then `cover:export/1`.
//!                              Three scenarios: empty (no compiled modules; expected
//!                              0-byte file), single-module (one worker, deterministic
//!                              recursion), multi-module (two workers). Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-cover-oracle           Regenerate the erly-cover differential oracle by driving
//!                              `oracles/cover/probe.erl` against each .coverdata fixture.
//!                              The probe reimplements
//!                              `cover.erl::get_term/1` (1-byte prefix + optional `$size`
//!                              indirection + `binary_to_term/1`); it emits per-fixture
//!                              bump rows lex-sorted by (module, function, arity, clause,
//!                              line). Writes `cover_oracle.toml` under
//!                              `crates/erly-cover/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-msacc-fixtures         Regenerate the erly-msacc fixture ETF files. Drives
//!                              `erlang:system_flag(microstate_accounting, _)` plus a
//!                              deterministic 16-process workload, then captures
//!                              `term_to_binary` of either
//!                              `erlang:statistics(microstate_accounting)` (typical-data)
//!                              or `msacc:stats(realtime, msacc:stats())` (typical-stats).
//!                              Requires OTP (`escript`) on PATH.
//!   gen-msacc-oracle           Regenerate the erly-msacc differential oracle by driving
//!                              `oracles/msacc/probe.erl` against each fixture. The probe
//!                              decodes via `binary_to_term/1` and emits structural shape
//!                              (kind, thread_count, type_histogram, state_keys) -- counter
//!                              VALUES drift run-to-run and are not compared. Writes
//!                              `msacc_oracle.toml` under `crates/erly-msacc/tests/fixtures/`.
//!                              Requires OTP (`escript`) on PATH.
//!   gen-net-kernel-oracle      Regenerate the erly-net-kernel BIF-decoder oracle by
//!                              driving `oracles/net-kernel/probe.erl`: starts one
//!                              distributed peer (longnames, 127.0.0.1) and one
//!                              non-distributed peer (net_kernel not running); invokes
//!                              nodename/0, get_state/0, get_net_ticktime/0, and allowed/0
//!                              via rpc:call (distributed) or peer:call (non-dist); captures
//!                              raw replies as `term_to_binary` hex. 9 scenarios covering
//!                              distinct decoder branches (nodename Named/Ignored,
//!                              get_state Static-longnames/No,
//!                              get_net_ticktime Seconds/Ignored,
//!                              allowed Open/Restricted/Ignored). Writes
//!                              `net_kernel_oracle.toml` under
//!                              `crates/erly-net-kernel/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd`.
//!   gen-persistent-term-oracle Regenerate the erly-persistent-term BIF-decoder oracle by
//!                              driving `oracles/persistent-term/probe.erl`: starts one real
//!                              OTP peer node, erases persistent_term state between scenarios,
//!                              applies put/2 setup ops, invokes the BIF via rpc:call, and
//!                              captures the raw reply as `term_to_binary` hex. 10 scenarios
//!                              covering all decoder branches (get/0 empty/one/multi/tuple,
//!                              get/1 present-atom/present-int/absent, get/2 present/absent,
//!                              info/0). Runs under the mise-pinned OTP. Writes
//!                              `persistent_term_oracle.toml` under
//!                              `crates/erly-persistent-term/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd`.
//!   gen-process-info-oracle    Regenerate the erly-process-info BIF-decoder oracle by
//!                              driving `oracles/process-info/probe.erl`: starts one real
//!                              OTP peer node, spawns three long-lived target pids (anonymous,
//!                              named, dict-populated), invokes process_info/1,2 and
//!                              processes/0 via rpc:call, and captures raw replies as
//!                              `term_to_binary` hex. 13 scenarios covering distinct reply-shape
//!                              categories (processes/0, BIF-default all-items, single-item
//!                              integer/enum/bool/list/MFA, multi-item, registered_name absent
//!                              vs present, non-empty dictionary, dead-pid undefined). Writes
//!                              `process_info_oracle.toml` under
//!                              `crates/erly-process-info/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd`.
//!   gen-port-info-oracle       Regenerate the erly-port-info BIF-decoder oracle by
//!                              driving `oracles/port-info/probe.erl`: opens one live
//!                              `cat` port (spawned, real os_pid), answers ports/0,
//!                              port_info/1, and port_info/2 for every documented item
//!                              (id, connected, links, name, input, output, os_pid,
//!                              memory, queue_size, monitors, monitored_by, parallelism,
//!                              locking, registered_name absent vs present), and closes a
//!                              second port for the dead-port `undefined` reply. Captures
//!                              raw replies as `term_to_binary` hex. No peer node or
//!                              `epmd` is needed. Writes `port_info_oracle.toml` under
//!                              `crates/erly-port-info/tests/fixtures/`. Requires `mise`.
//!   gen-vm-args-oracle         Regenerate the erly-config vm.args oracle by driving
//!                              `oracles/vm-args/probe.erl`: for each curated vm.args
//!                              fixture, boots a child `erl -args_file <file> -boot
//!                              start_clean -noshell` and captures that node's
//!                              `init:get_arguments/0` -- OTP's authoritative parse --
//!                              as `term_to_binary` hex. The test compares
//!                              `parse_vm_args` against the init-visible flag subset.
//!                              Writes `vm_args_oracle.toml` under
//!                              `crates/erly-config/tests/fixtures/`. Requires `mise`.
//!   gen-cluster-mutate-oracle  Regenerate the erly-cluster-mutate inline verb reply-
//!                              parser oracle by driving
//!                              `oracles/cluster-mutate/probe.erl`: starts one real
//!                              OTP peer node, compiles and loads oracle_target (looper
//!                              module) and oracle_app (minimal OTP application), applies
//!                              setup ops per scenario (spawn_looper, trap_exit_false,
//!                              start/stop oracle_app, suspend, register/unregister), and
//!                              captures raw rpc:call replies as `term_to_binary` hex.
//!                              15 scenarios covering all inline decoder branches (exit/2
//!                              alive/normal, process_flag trap_exit bool/priority atom,
//!                              suspend_process, resume_process, register ok/badarg,
//!                              unregister ok/badarg, application start ok/already_started,
//!                              application stop ok/not_started). Runs under the mise-pinned
//!                              OTP. Writes `cluster_mutate_oracle.toml` under
//!                              `crates/erly-cluster-mutate/tests/fixtures/`. Requires
//!                              `mise` and a reachable `epmd`.
//!   gen-supervisor-oracle      Regenerate the erly-supervisor BIF-decoder oracle by
//!                              driving `oracles/supervisor/probe.erl`: starts one real
//!                              OTP peer node, compiles and loads an inline supervisor
//!                              callback module, starts a fresh supervisor per scenario,
//!                              applies setup ops (terminate_child, delete_child, etc.),
//!                              invokes the BIF via rpc:call, and captures the raw reply
//!                              as `term_to_binary` hex. 14 scenarios covering all decoder
//!                              branches (which_children empty/running/terminated/supervisor,
//!                              count_children empty/one-worker/terminated, get_childspec
//!                              found/not_found, get_callback_module, start_child soo,
//!                              terminate_child ok, delete_child ok, restart_child ok).
//!                              Runs under the mise-pinned OTP. Writes
//!                              `supervisor_oracle.toml` under
//!                              `crates/erly-supervisor/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd`.
//!   gen-sys-oracle             Regenerate the erly-sys BIF-decoder oracle by driving
//!                              `oracles/sys/probe.erl`: starts one real OTP peer node,
//!                              compiles and loads an inline gen_server callback module
//!                              (`oracle_sys_cb`) plus a `sys_holder` keeper, starts a
//!                              fresh gen_server per scenario, applies setup ops (suspend,
//!                              log_on), invokes the sys BIF via rpc:call, and captures
//!                              the raw reply as `term_to_binary` hex. 9 scenarios
//!                              covering the query BIFs and the idempotent-mutation BIFs
//!                              (get_status named/pid/suspended, get_state, suspend,
//!                              resume after suspend, no_debug after log_on, terminate
//!                              normal, change_code on suspended target). log/2 and
//!                              statistics/2 write+read cycles are deferred (framework
//!                              limitation; see docs/crates/erly-sys.md). Runs under the
//!                              mise-pinned OTP. Writes `sys_oracle.toml` under
//!                              `crates/erly-sys/tests/fixtures/`. Requires `mise` and a
//!                              reachable `epmd`.
//!   gen-pg-oracle              Regenerate the erly-pg BIF-decoder oracle by driving
//!                              `oracles/pg/probe.erl`: starts one real OTP peer node, starts
//!                              a named pg scope, spawns two long-lived member pids, joins them
//!                              into known groups, and captures raw rpc:call replies as
//!                              `term_to_binary` hex. 12 scenarios covering all five decoders
//!                              (which_groups populated/empty/unknown-badrpc, get_members
//!                              multi/single/absent/unknown-scope, get_local_members
//!                              populated/absent, join ok, leave ok, leave not_joined). Writes
//!                              `pg_oracle.toml` under `crates/erly-pg/tests/fixtures/`.
//!                              Requires `mise` and a reachable `epmd`.
//!   gen-pg-host-oracle         Regenerate the erly-pg-host peer-broadcast oracle by driving
//!                              `oracles/pg-host/probe.erl`: two `peer`-started OTP nodes run
//!                              the real `pg` / `data_publisher` protocol; captures the
//!                              discover/local_data/update terms node A emits plus the
//!                              get_members view a real OTP B scope converges to. Runs under
//!                              the mise-pinned OTP (29+; the data_publisher form is OTP 29+).
//!                              Writes `pg_host_oracle.toml` under
//!                              `crates/erly-pg-host-core/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd` (the probe launches a daemon).
//!   gen-global-oracle          Regenerate the erly-global BIF-decoder oracle by driving
//!                              `oracles/global/probe.erl`: starts one real OTP peer node,
//!                              compiles and loads a long-lived looper module (`oracle_looper`),
//!                              registers four names with distinct term shapes (two atoms, one
//!                              tuple, one integer) via `global:register_name/2`, then invokes
//!                              `registered_names/0` and `whereis_name/1` via rpc:call. 6
//!                              scenarios covering all distinct decoder branches (Vec<Term>
//!                              non-empty list for registered_names; Some(Pid) for present
//!                              atom/tuple/integer names; None for the `undefined` sentinel).
//!                              Runs under the mise-pinned OTP. Writes `global_oracle.toml`
//!                              under `crates/erly-global/tests/fixtures/`. Requires `mise`
//!                              and a reachable `epmd`.
//!   gen-instrument-fixtures    Regenerate the erly-instrument fixture ETF files. Drives an
//!                              `erl +Muatags true` runtime to enable allocator-block tagging,
//!                              then captures `term_to_binary` of
//!                              `instrument:allocations(#{...})` (allocations-default,
//!                              allocations-narrow) or `instrument:carriers(#{...})`
//!                              (carriers-default). Requires OTP (`escript`) on PATH.
//!   gen-instrument-oracle      Regenerate the erly-instrument differential oracle by driving
//!                              `oracles/instrument/probe.erl` against each fixture. Emits
//!                              structural shape (histogram dimensions, atom sets, counts);
//!                              counter / size VALUES are not compared. Writes
//!                              `instrument_oracle.toml` under
//!                              `crates/erly-instrument/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH.
//!   gen-io-lib-oracle          Regenerate the erly-io-lib differential oracle by driving
//!                              `oracles/io-lib/probe.erl` over io_lib:format/2 and
//!                              io_lib:write/1 cases. Writes `io_lib_oracle.toml` under
//!                              `crates/erly-io-lib/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH.
//!   gen-edoc-fixtures          Copy OTP stdlib `lists.erl` and `gen_server.erl` from
//!                              `~/github/erlang/otp/lib/stdlib/src/` into
//!                              `crates/erly-edoc/tests/fixtures/`. No OTP toolchain
//!                              required -- text files are copied directly. The hand-crafted
//!                              `simple_edoc.erl` fixture is not overwritten.
//!   gen-exdoc-fixtures         Both erly-exdoc fixtures (`simple_exdoc.ex`,
//!                              `comprehensive_exdoc.ex`) are hand-rolled and committed
//!                              under `crates/erly-exdoc/tests/fixtures/`. This command
//!                              reports that and exits cleanly. No Elixir toolchain
//!                              required.
//!   check-anticipated-stub     Walk docs/crates/*.md and flag any crate that
//!                              claims Status: anticipated but whose
//!                              crates/<name>/src/ directory contains non-trivial
//!                              source files (pub fn / pub struct / pub enum, or
//!                              more than 20 substantive lines). A crate with no
//!                              src/ directory at all is a genuine stub and passes.
//!                              Part of `preflight`.
//!   check-fixtures-compile     Compile every hand-rolled source fixture under
//!                              `crates/*/tests/fixtures/` against the mise.toml-pinned
//!                              toolchain. Catches drift where a fixture is syntactically
//!                              valid text but compiler-rejected (the erly-exdoc charlist
//!                              regression was exactly this shape).
//!
//!                              `.erl` -> `erlc -o <tmpdir> <files...>` (grouped by
//!                              directory so inter-module references resolve).
//!                              `.ex`  -> `elixirc -o <tmpdir> <file>` (one at a time;
//!                              each is a standalone module).
//!                              `.gleam` -> `gleam check` in the nearest ancestor
//!                              directory containing `gleam.toml`; skipped when no
//!                              project root is found (standalone .gleam files such as
//!                              erly-gleam-cache fixtures and erly-source fixtures
//!                              cannot be compiled without a project context).
//!                              Build-system artefacts under `build/`, `_build/`, and
//!                              `deps/` are skipped silently -- they carry inter-module
//!                              dependencies that require the full project build and are
//!                              not hand-rolled source under our control.
//!
//!                              If `mise` is not on PATH the command prints a clear
//!                              message and exits 0 so CI environments without mise
//!                              are not hard-blocked.
//! ```

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::Instant;

use cargo_metadata::MetadataCommand;

mod oracle;
mod otp_matrix;
mod reexports;
mod regen_canonical;
mod test_epmd;

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("preflight") => exit_on_err(cmd_preflight()),
        Some("preflight-matrix") => exit_on_err(cmd_preflight_matrix()),
        Some("test-epmd") => exit_on_err(test_epmd::cmd(args.next().as_deref())),
        Some("check-otp-matrix") => exit_on_err(otp_matrix::check()),
        Some("check-version-stamps") => exit_on_err(otp_matrix::check_stamps()),
        Some("regen-canonical") => exit_on_err(regen_canonical::regen()),
        Some("check-layers") => exit_on_err(cmd_check_layers()),
        Some("check-msrv") => exit_on_err(cmd_check_msrv()),
        Some("check-roadmap-status") => exit_on_err(cmd_check_roadmap_status()),
        Some("check-deferrals") => exit_on_err(cmd_check_deferrals()),
        Some("check-scope-docs") => exit_on_err(cmd_check_scope_docs()),
        Some("check-conflict-markers") => exit_on_err(cmd_check_conflict_markers()),
        Some("check-reexports") => {
            let arg = args.next();
            match arg.as_deref() {
                None => exit_on_err(reexports::check(false)),
                Some("--write-baseline") => exit_on_err(reexports::check(true)),
                Some(other) => exit_on_err(Err(format!(
                    "check-reexports: unrecognised argument `{other}`; \
                     the only flag is `--write-baseline`"
                ))),
            }
        }
        Some("check-badrpc-discipline") => exit_on_err(cmd_check_badrpc_discipline()),
        Some("check-anticipated-stub") => exit_on_err(cmd_check_anticipated_stub()),
        Some("check-fixtures-compile") => exit_on_err(cmd_check_fixtures_compile()),
        Some("gen-app-runtime-oracle") => exit_on_err(oracle::gen_app_runtime_oracle()),
        Some("gen-atom-oracle") => exit_on_err(oracle::gen_atom_oracle()),
        Some("gen-identity-order-oracle") => exit_on_err(oracle::gen_identity_order_oracle()),
        Some("gen-elixir-module-oracle") => exit_on_err(oracle::gen_elixir_module_oracle()),
        Some("gen-elixir-dbgi-oracle") => exit_on_err(oracle::gen_elixir_dbgi_oracle()),
        Some("gen-etf-oracle") => exit_on_err(oracle::gen_etf_oracle()),
        Some("gen-etf-term-order-oracle") => exit_on_err(oracle::gen_etf_term_order_oracle()),
        Some("gen-beam-format-oracle") => exit_on_err(oracle::gen_beam_format_oracle()),
        Some("gen-beam-disasm-oracle") => exit_on_err(oracle::gen_beam_disasm_oracle()),
        Some("gen-cookie-oracle") => exit_on_err(oracle::gen_cookie_oracle()),
        Some("gen-code-oracle") => exit_on_err(oracle::gen_code_oracle()),
        Some("gen-file-oracle") => exit_on_err(oracle::gen_file_oracle()),
        Some("gen-companion-beams") => exit_on_err(oracle::gen_companion_beams()),
        Some("check-companion-beams") => exit_on_err(oracle::check_companion_beams()),
        Some("test-companion-beams") => exit_on_err(oracle::test_companion_beams()),
        Some("gen-erl-ast-oracle") => exit_on_err(oracle::gen_erl_ast_oracle()),
        Some("gen-epmd-oracle") => exit_on_err(oracle::gen_epmd_oracle()),
        Some("gen-erldist-oracle") => exit_on_err(oracle::gen_erldist_oracle()),
        Some("gen-rpc-oracle") => exit_on_err(oracle::gen_rpc_oracle()),
        Some("gen-spec-oracle") => exit_on_err(oracle::gen_spec_oracle()),
        Some("gen-system-info-oracle") => exit_on_err(oracle::gen_system_info_oracle()),
        Some("gen-types-stdlib") => exit_on_err(oracle::gen_types_stdlib()),
        Some("check-types-stdlib") => exit_on_err(oracle::check_types_stdlib()),
        Some("check-types-stdlib-coverage") => exit_on_err(oracle::check_types_stdlib_coverage()),
        Some("gen-elixir-spec-oracle") => exit_on_err(oracle::gen_elixir_spec_oracle()),
        Some("gen-erl-term-oracle") => exit_on_err(oracle::gen_erl_term_oracle()),
        Some("gen-ei-term-oracle") => exit_on_err(oracle::gen_ei_term_oracle()),
        Some("gen-ei-print-oracle") => exit_on_err(oracle::gen_ei_print_oracle()),
        Some("gen-appup-fixtures") => exit_on_err(oracle::gen_appup_fixtures()),
        Some("gen-relup-fixtures") => exit_on_err(oracle::gen_relup_fixtures()),
        Some("gen-release-fixtures") => exit_on_err(oracle::gen_release_fixtures()),
        Some("gen-boot-script-fixtures") => exit_on_err(oracle::gen_boot_script_fixtures()),
        Some("gen-behaviours-fixtures") => exit_on_err(oracle::gen_behaviours_fixtures()),
        Some("gen-app-resource-fixtures") => exit_on_err(oracle::gen_app_resource_fixtures()),
        Some("gen-crashdump-fixtures") => exit_on_err(oracle::gen_crashdump_fixtures()),
        Some("gen-core-erlang-oracle") => exit_on_err(oracle::gen_core_erlang_oracle()),
        Some("gen-crashdump-oracle") => exit_on_err(oracle::gen_crashdump_oracle()),
        Some("gen-gleam-cache-fixtures") => exit_on_err(oracle::gen_gleam_cache_fixtures()),
        Some("gen-gleam-module-oracle") => exit_on_err(oracle::gen_gleam_module_oracle()),
        Some("gen-trace-events-fixtures") => exit_on_err(oracle::gen_trace_events_fixtures()),
        Some("gen-trace-events-oracle") => exit_on_err(oracle::gen_trace_events_oracle()),
        Some("gen-dets-fixtures") => exit_on_err(oracle::gen_dets_fixtures()),
        Some("gen-dets-oracle") => exit_on_err(oracle::gen_dets_oracle()),
        Some("gen-disk-log-fixtures") => exit_on_err(oracle::gen_disk_log_fixtures()),
        Some("gen-disk-log-oracle") => exit_on_err(oracle::gen_disk_log_oracle()),
        Some("gen-mnesia-fixtures") => exit_on_err(oracle::gen_mnesia_fixtures()),
        Some("gen-mnesia-oracle") => exit_on_err(oracle::gen_mnesia_oracle()),
        Some("gen-ttb-fixtures") => exit_on_err(oracle::gen_ttb_fixtures()),
        Some("gen-ttb-oracle") => exit_on_err(oracle::gen_ttb_oracle()),
        Some("gen-fprof-fixtures") => exit_on_err(oracle::gen_fprof_fixtures()),
        Some("gen-fprof-oracle") => exit_on_err(oracle::gen_fprof_oracle()),
        Some("gen-eprof-fixtures") => exit_on_err(oracle::gen_eprof_fixtures()),
        Some("gen-eprof-oracle") => exit_on_err(oracle::gen_eprof_oracle()),
        Some("gen-cprof-fixtures") => exit_on_err(oracle::gen_cprof_fixtures()),
        Some("gen-cluster-ets-oracle") => exit_on_err(oracle::gen_cluster_ets_oracle()),
        Some("gen-cprof-oracle") => exit_on_err(oracle::gen_cprof_oracle()),
        Some("gen-project-lock-fixtures") => exit_on_err(oracle::gen_project_lock_fixtures()),
        Some("gen-project-probe-oracle") => exit_on_err(oracle::gen_project_probe_oracle()),
        Some("gen-ets-snapshot-fixtures") => exit_on_err(oracle::gen_ets_snapshot_fixtures()),
        Some("gen-ets-snapshot-oracle") => exit_on_err(oracle::gen_ets_snapshot_oracle()),
        Some("gen-cover-fixtures") => exit_on_err(oracle::gen_cover_fixtures()),
        Some("gen-cover-oracle") => exit_on_err(oracle::gen_cover_oracle()),
        Some("gen-msacc-fixtures") => exit_on_err(oracle::gen_msacc_fixtures()),
        Some("gen-msacc-oracle") => exit_on_err(oracle::gen_msacc_oracle()),
        Some("gen-net-kernel-oracle") => exit_on_err(oracle::gen_net_kernel_oracle()),
        Some("gen-persistent-term-oracle") => exit_on_err(oracle::gen_persistent_term_oracle()),
        Some("gen-process-info-oracle") => exit_on_err(oracle::gen_process_info_oracle()),
        Some("gen-port-info-oracle") => exit_on_err(oracle::gen_port_info_oracle()),
        Some("gen-vm-args-oracle") => exit_on_err(oracle::gen_vm_args_oracle()),
        Some("gen-pg-oracle") => exit_on_err(oracle::gen_pg_oracle()),
        Some("gen-pg-host-oracle") => exit_on_err(oracle::gen_pg_host_oracle()),
        Some("gen-supervisor-oracle") => exit_on_err(oracle::gen_supervisor_oracle()),
        Some("gen-sys-oracle") => exit_on_err(oracle::gen_sys_oracle()),
        Some("gen-cluster-mutate-oracle") => exit_on_err(oracle::gen_cluster_mutate_oracle()),
        Some("gen-global-oracle") => exit_on_err(oracle::gen_global_oracle()),
        Some("gen-instrument-fixtures") => exit_on_err(oracle::gen_instrument_fixtures()),
        Some("gen-instrument-oracle") => exit_on_err(oracle::gen_instrument_oracle()),
        Some("gen-io-lib-oracle") => exit_on_err(oracle::gen_io_lib_oracle()),
        Some("gen-edoc-fixtures") => exit_on_err(oracle::gen_edoc_fixtures()),
        Some("gen-exdoc-fixtures") => exit_on_err(oracle::gen_exdoc_fixtures()),
        Some("sync-fixture-cache") => exit_on_err(oracle::sync_fixture_cache()),
        Some(unknown) => {
            eprintln!("unknown subcommand: {unknown}");
            usage();
            process::exit(1);
        }
        None => {
            usage();
            process::exit(1);
        }
    }
}

fn exit_on_err(result: Result<(), String>) {
    if let Err(e) = result {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

fn usage() {
    eprintln!("usage: cargo xtask <subcommand>");
    eprintln!(
        "available: preflight, preflight-matrix, test-epmd (start|stop), \
         check-otp-matrix, check-version-stamps, \
         check-layers, check-msrv, check-roadmap-status, check-deferrals, \
         check-scope-docs, check-conflict-markers, check-badrpc-discipline, \
         check-anticipated-stub, \
         check-fixtures-compile, \
         sync-fixture-cache, \
         gen-app-runtime-oracle, \
         gen-atom-oracle, gen-identity-order-oracle, \
         gen-elixir-module-oracle, gen-elixir-dbgi-oracle, \
         gen-etf-oracle, gen-etf-term-order-oracle, gen-beam-format-oracle, \
         gen-beam-disasm-oracle, gen-cookie-oracle, \
         gen-code-oracle, gen-file-oracle, \
         gen-companion-beams, \
         check-companion-beams, test-companion-beams, gen-erl-ast-oracle, \
         gen-epmd-oracle, gen-erldist-oracle, gen-rpc-oracle, gen-spec-oracle, \
         gen-system-info-oracle, \
         gen-types-stdlib, check-types-stdlib, check-types-stdlib-coverage, \
         gen-appup-fixtures, gen-relup-fixtures, gen-release-fixtures, gen-erl-term-oracle, \
         gen-ei-term-oracle, gen-ei-print-oracle, \
         gen-boot-script-fixtures, \
         gen-app-resource-fixtures, gen-crashdump-fixtures, \
         gen-core-erlang-oracle, gen-crashdump-oracle, gen-gleam-cache-fixtures, \
         gen-gleam-module-oracle, \
         gen-trace-events-fixtures, gen-trace-events-oracle, \
         gen-mnesia-fixtures, gen-mnesia-oracle, gen-ttb-fixtures, gen-ttb-oracle, \
         gen-fprof-fixtures, gen-fprof-oracle, gen-eprof-fixtures, gen-eprof-oracle, \
         gen-cluster-ets-oracle, \
         gen-cprof-fixtures, gen-cprof-oracle, \
         gen-project-lock-fixtures, gen-project-probe-oracle, \
         gen-ets-snapshot-fixtures, gen-ets-snapshot-oracle, \
         gen-cover-fixtures, gen-cover-oracle, \
         gen-msacc-fixtures, gen-msacc-oracle, \
         gen-net-kernel-oracle, \
         gen-persistent-term-oracle, \
         gen-process-info-oracle, \
         gen-port-info-oracle, \
         gen-vm-args-oracle, \
         gen-pg-oracle, \
         gen-pg-host-oracle, \
         gen-cluster-mutate-oracle, \
         gen-supervisor-oracle, \
         gen-sys-oracle, \
         gen-global-oracle, \
         gen-instrument-fixtures, gen-instrument-oracle, \
         gen-io-lib-oracle, \
         gen-behaviours-fixtures, \
         gen-edoc-fixtures, gen-exdoc-fixtures, gen-elixir-spec-oracle"
    );
}

/// Runs every CI gate in sequence so a contributor can verify "is
/// my work green?" with a single command. Stops at the first
/// failure and exits non-zero.
fn cmd_preflight() -> Result<(), String> {
    // Bring up the shared-EPMD coordinator before any stage runs so the
    // realotp test stage reuses one daemon instead of each test binary
    // spawning (and leaking) its own. This is a stack guard: its `Drop`
    // runs `test-epmd stop` on every exit path below -- the ok return, an
    // early `Err(...)` from a failed stage, or an unwinding panic -- so the
    // coordinator is always torn down, unlike the `SHARED_EPMD` static
    // whose `Drop` never fires. Start is best-effort; if it fails, the test
    // binaries fall back to spawning their own EPMD (pre-coordinator
    // behaviour), so a coordinator problem never fails preflight.
    let _epmd_coordinator = test_epmd::PreflightEpmd::start();

    let stages: &[(&str, &[&str])] = &[
        ("fmt", &["fmt", "--check", "--all"]),
        ("build", &["build", "--workspace"]),
        (
            "clippy",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        ),
        ("doc", &["doc", "--workspace", "--no-deps"]),
        (
            "test",
            &["nextest", "run", "--workspace", "--profile", "ci"],
        ),
        (
            "xtask check-fixtures-compile",
            &["xtask", "check-fixtures-compile"],
        ),
        ("xtask check-layers", &["xtask", "check-layers"]),
        ("xtask check-msrv", &["xtask", "check-msrv"]),
        (
            "xtask check-version-stamps",
            &["xtask", "check-version-stamps"],
        ),
        (
            "xtask check-companion-beams",
            &["xtask", "check-companion-beams"],
        ),
        (
            "xtask test-companion-beams",
            &["xtask", "test-companion-beams"],
        ),
        ("xtask check-types-stdlib", &["xtask", "check-types-stdlib"]),
        (
            "xtask check-types-stdlib-coverage",
            &["xtask", "check-types-stdlib-coverage"],
        ),
        (
            "xtask check-roadmap-status",
            &["xtask", "check-roadmap-status"],
        ),
        ("xtask check-deferrals", &["xtask", "check-deferrals"]),
        ("xtask check-scope-docs", &["xtask", "check-scope-docs"]),
        (
            "xtask check-conflict-markers",
            &["xtask", "check-conflict-markers"],
        ),
        ("xtask check-reexports", &["xtask", "check-reexports"]),
        (
            "xtask check-badrpc-discipline",
            &["xtask", "check-badrpc-discipline"],
        ),
        (
            "xtask check-anticipated-stub",
            &["xtask", "check-anticipated-stub"],
        ),
    ];

    let total_start = Instant::now();
    for (label, args) in stages {
        // Verify cargo-nextest is installed before the test stage runs.
        // Other stages are unaffected. Failing here with a clear message is
        // far better than the cryptic "no such subcommand: nextest" cargo gives.
        if *label == "test" {
            let nextest_ok = Command::new("mise")
                .args(["exec", "--", "cargo", "nextest", "--version"])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !nextest_ok {
                return Err("cargo-nextest is required for the test stage; \
                     install with: cargo install cargo-nextest --locked"
                    .into());
            }
        }

        let stage_start = Instant::now();
        eprintln!("preflight: {label} ...");
        let mut command = Command::new("mise");
        command
            .args(["exec", "--", "cargo"])
            .args(*args)
            .env_remove("ERLY_OTP_VERSION")
            .env_remove("ERLY_ELIXIR_VERSION");
        // The doc stage gates rustdoc: any unresolved intra-doc link,
        // redundant link target, or malformed doc block fails preflight.
        if *label == "doc" {
            command.env("RUSTDOCFLAGS", "-D warnings");
        }
        let status = command
            .status()
            .map_err(|e| format!("failed to spawn cargo for stage `{label}`: {e}"))?;
        if !status.success() {
            return Err(format!(
                "stage `{label}` failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
        eprintln!(
            "preflight: {label} ok ({:.1}s)",
            stage_start.elapsed().as_secs_f32()
        );
    }
    eprintln!(
        "preflight: all required gates green ({:.1}s total)",
        total_start.elapsed().as_secs_f32()
    );
    Ok(())
}

const LIVE_OTP_NEXTEST_FILTER: &str = "((binary(realotp) | binary(cluster_realotp) | \
binary(round_trip_realotp) | binary(realepmd) | binary(realdns)) and not test(/fp_elixir_/)) | \
(package(erly-erl-rewrite) and binary(realfixture)) | \
(package(erly-otp-harness) and binary(compile_and_load))";

const LIVE_ELIXIR_NEXTEST_FILTER: &str = "test(/fp_elixir_/)";

/// Release-readiness gate for the supported peer-OTP matrix.
///
/// Runs normal preflight once, validates the matrix, runs a deep
/// lattice proptest stress (20000 cases vs the default 4096), then
/// runs all live OTP test binaries once for every matrix row. This
/// is intentionally heavier than `preflight`; use before releases
/// rather than before every commit.
fn cmd_preflight_matrix() -> Result<(), String> {
    let total_start = Instant::now();

    eprintln!("preflight-matrix: canonical preflight ...");
    cmd_preflight()?;

    eprintln!("preflight-matrix: check-otp-matrix ...");
    otp_matrix::check()?;

    eprintln!("preflight-matrix: check-companion-beams ...");
    oracle::check_companion_beams()?;

    // Deep lattice proptest stress. The default 4096-case run lives in
    // `just preflight`'s test stage; this 20000-case override is the
    // periodic deep coverage that ADR 0008 N/A-status crates (`erly-types`
    // has no OTP differential because the lattice is our own analysis
    // construct) earn instead. Two `ImproperList` soundness bugs hid
    // below 2000 cases historically, so a sub-2000 default would have
    // missed both; the 20000-case matrix stage hardens the correctness
    // spine against a similar long-tail bug landing during the next
    // lattice extension.
    eprintln!("preflight-matrix: deep lattice proptest (20000 cases) ...");
    let stage_start = Instant::now();
    let status = Command::new("cargo")
        .env("ERLY_TYPES_PROPTEST_CASES", "20000")
        .args(["test", "-p", "erly-types", "--test", "lattice_proptest"])
        .status()
        .map_err(|e| format!("failed to spawn cargo test for deep lattice proptest: {e}"))?;
    if !status.success() {
        return Err(format!(
            "deep lattice proptest failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }
    eprintln!(
        "preflight-matrix: deep lattice proptest ok ({:.1}s)",
        stage_start.elapsed().as_secs_f32()
    );

    let matrix = otp_matrix::load()?;
    for row in &matrix.erlang_rows {
        let label = format!("live OTP tests on {}", row.tool());
        let stage_start = Instant::now();
        eprintln!("preflight-matrix: {label} ...");

        let status = Command::new("cargo")
            .env("ERLY_OTP_VERSION", &row.version)
            .env_remove("ERLY_ELIXIR_VERSION")
            .args([
                "nextest",
                "run",
                "--workspace",
                "--profile",
                "ci",
                "-E",
                LIVE_OTP_NEXTEST_FILTER,
            ])
            .status()
            .map_err(|e| format!("failed to spawn cargo nextest for {label}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "{label} failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }

        eprintln!(
            "preflight-matrix: {label} ok ({:.1}s)",
            stage_start.elapsed().as_secs_f32()
        );
    }

    for row in &matrix.elixir_rows {
        let label = format!(
            "Elixir form-patch tests on {} + {}",
            row.erlang_tool(),
            row.elixir_tool()
        );
        let stage_start = Instant::now();
        eprintln!("preflight-matrix: {label} ...");

        let status = Command::new("cargo")
            .env("ERLY_OTP_VERSION", &row.erlang)
            .env("ERLY_ELIXIR_VERSION", &row.elixir)
            .args([
                "nextest",
                "run",
                "--workspace",
                "--profile",
                "ci",
                "-E",
                LIVE_ELIXIR_NEXTEST_FILTER,
            ])
            .status()
            .map_err(|e| format!("failed to spawn cargo nextest for {label}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "{label} failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }

        eprintln!(
            "preflight-matrix: {label} ok ({:.1}s)",
            stage_start.elapsed().as_secs_f32()
        );
    }

    // check-anticipated-stub: periodic drift gate for Status: anticipated crates
    // that have accumulated real shipped code without a DoD walk. Not in default
    // preflight because known instances are queued for readiness walks; matrix
    // preflight is the right cadence (less frequent, more thorough).
    eprintln!("preflight-matrix: check-anticipated-stub ...");
    let stage_start = Instant::now();
    cmd_check_anticipated_stub()?;
    eprintln!(
        "preflight-matrix: check-anticipated-stub ok ({:.1}s)",
        stage_start.elapsed().as_secs_f32()
    );

    eprintln!(
        "preflight-matrix: all matrix gates green ({:.1}s total)",
        total_start.elapsed().as_secs_f32()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// check-fixtures-compile
// ---------------------------------------------------------------------------

/// True if the path component contains a build-system artefact directory.
/// These trees carry inter-module dependencies that require the full project
/// build and are not hand-rolled source under our control.
fn is_build_artifact(path: &Path) -> bool {
    path.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some("build") | Some("_build") | Some("deps")
        )
    })
}

/// Walk `crates/*/tests/fixtures/` and collect all `.erl`, `.ex`, and
/// `.gleam` source files, skipping build-system artefacts.
struct FixtureSources {
    erls: Vec<PathBuf>,
    exs: Vec<PathBuf>,
    gleams: Vec<PathBuf>,
}

fn collect_fixture_sources(crates_dir: &Path) -> Result<FixtureSources, String> {
    let mut erls: Vec<PathBuf> = Vec::new();
    let mut exs: Vec<PathBuf> = Vec::new();
    let mut gleams: Vec<PathBuf> = Vec::new();

    let entries = std::fs::read_dir(crates_dir)
        .map_err(|e| format!("read_dir {}: {e}", crates_dir.display()))?;

    for entry in entries {
        let entry = entry.map_err(|e| format!("read_dir entry: {e}"))?;
        let crate_dir = entry.path();
        if !crate_dir.is_dir() {
            continue;
        }
        let fixtures_dir = crate_dir.join("tests/fixtures");
        if !fixtures_dir.is_dir() {
            continue;
        }
        collect_sources_recursive(&fixtures_dir, &mut erls, &mut exs, &mut gleams);
    }

    erls.sort();
    exs.sort();
    gleams.sort();
    Ok(FixtureSources { erls, exs, gleams })
}

fn collect_sources_recursive(
    dir: &Path,
    erls: &mut Vec<PathBuf>,
    exs: &mut Vec<PathBuf>,
    gleams: &mut Vec<PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_sources_recursive(&path, erls, exs, gleams);
            continue;
        }
        if is_build_artifact(&path) {
            continue;
        }
        match path.extension().and_then(|e| e.to_str()) {
            Some("erl") => erls.push(path),
            Some("ex") => exs.push(path),
            Some("gleam") => gleams.push(path),
            _ => {} // skip silently
        }
    }
}

/// Check whether `mise` is on PATH and has the required Erlang toolchain.
/// Returns `Ok(true)` if available, `Ok(false)` if absent (caller should skip
/// gracefully), `Err` only for unexpected I/O failures.
fn mise_available() -> bool {
    // A plain `mise exec -- erlc` with no args exits non-zero but prints usage
    // to stderr; that is enough to confirm mise + erlc are reachable.
    Command::new("mise")
        .args(["exec", "--", "erlc"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Compile `.erl` fixtures. Files are grouped by parent directory so
/// intra-directory cross-module references (e.g. the three xref demo
/// modules) resolve in a single `erlc` invocation.
fn compile_erl_fixtures(files: &[PathBuf], tmpdir: &Path) -> Result<usize, String> {
    // Group by parent directory.
    let mut by_dir: HashMap<PathBuf, Vec<&PathBuf>> = HashMap::new();
    for f in files {
        by_dir
            .entry(f.parent().unwrap_or(Path::new(".")).to_path_buf())
            .or_default()
            .push(f);
    }

    let mut compiled = 0usize;
    let mut dirs: Vec<&PathBuf> = by_dir.keys().collect();
    dirs.sort();

    for dir in dirs {
        let group = &by_dir[dir];
        let mut cmd = Command::new("mise");
        cmd.arg("exec").arg("--").arg("erlc").arg("-o").arg(tmpdir);
        for f in group.iter() {
            cmd.arg(f.as_os_str());
        }
        let out = cmd.output().map_err(|e| format!("spawning erlc: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stderr_trimmed = stderr.trim();
            // Report each file in the group.
            for f in group.iter() {
                eprintln!("  FAIL  {}", f.display());
            }
            return Err(format!(
                "erlc failed in {}:\n{}",
                dir.display(),
                stderr_trimmed
            ));
        }
        compiled += group.len();
    }
    Ok(compiled)
}

/// Compile `.ex` fixtures. Each file is compiled individually; they are
/// standalone modules with no intra-fixture dependencies.
fn compile_ex_fixtures(files: &[PathBuf], tmpdir: &Path) -> Result<usize, String> {
    let mut compiled = 0usize;
    for f in files {
        let mut cmd = Command::new("mise");
        cmd.arg("exec")
            .arg("--")
            .arg("elixirc")
            .arg("-o")
            .arg(tmpdir)
            .arg(f.as_os_str())
            .env("ELIXIR_ERL_OPTIONS", "+fnu");
        let out = cmd.output().map_err(|e| format!("spawning elixirc: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            eprintln!("  FAIL  {}", f.display());
            return Err(format!(
                "elixirc failed for {}:\n{}",
                f.display(),
                stderr.trim()
            ));
        }
        compiled += 1;
    }
    Ok(compiled)
}

/// True if a Gleam project root is eligible for `gleam check`.
///
/// Eligibility is decided from COMMITTED metadata (`manifest.toml`, else
/// `gleam.toml`), NOT the `build/packages/` directory. `gleam check`
/// *downloads* dependencies into `build/packages/` as it runs, so counting
/// that directory is fetch-order-dependent: a many-package fixture whose deps
/// were not pre-fetched reads as empty, is judged eligible, and then fails
/// when `gleam check` pulls and compiles its third-party closure.
///
/// A project is INELIGIBLE when it pulls any third-party package beyond
/// `gleam_stdlib`. Such fixtures (e.g. erly-project-probe's gleam_demo) are
/// snapshots testing project-tree / dependency detection; their third-party
/// packages drift independently of our toolchain pin and we do not control
/// whether they keep up with `gleam_stdlib`. The committed `manifest.toml`
/// (the resolved dependency closure) is the authority; without one, the
/// declared `[dependencies]` in `gleam.toml` are used. A bare project with
/// neither is eligible (nothing third-party to drift).
fn gleam_project_is_eligible(root: &Path) -> bool {
    if let Ok(text) = std::fs::read_to_string(root.join("manifest.toml")) {
        return gleam_manifest_is_stdlib_only(&text);
    }
    if let Ok(text) = std::fs::read_to_string(root.join("gleam.toml")) {
        return gleam_toml_deps_stdlib_only(&text);
    }
    true
}

/// True when a Gleam `manifest.toml` resolves to nothing beyond `gleam_stdlib`.
///
/// An unparseable manifest is treated as ineligible: skipping a fixture is
/// safer than risking a third-party-drift failure in CI.
fn gleam_manifest_is_stdlib_only(text: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Manifest {
        #[serde(default)]
        packages: Vec<Package>,
    }
    #[derive(serde::Deserialize)]
    struct Package {
        name: String,
    }
    match toml::from_str::<Manifest>(text) {
        Ok(m) => m.packages.iter().all(|p| p.name == "gleam_stdlib"),
        Err(_) => false,
    }
}

/// True when a Gleam `gleam.toml` declares no dependency beyond `gleam_stdlib`.
fn gleam_toml_deps_stdlib_only(text: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct GleamToml {
        #[serde(default)]
        dependencies: toml::Table,
    }
    match toml::from_str::<GleamToml>(text) {
        Ok(g) => g.dependencies.keys().all(|k| k == "gleam_stdlib"),
        Err(_) => false,
    }
}

/// Compile `.gleam` fixtures. Files that belong to a Gleam project
/// (have an ancestor `gleam.toml`) are checked via `gleam check` run
/// once per unique project root, provided the project is eligible (no
/// large third-party package tree committed under `build/packages/`).
///
/// Files without a project root are skipped -- standalone `.gleam` files
/// (erly-gleam-cache and erly-source fixtures) are snapshot source used
/// only for cache parsing tests; `gleam check` requires a project context
/// and cannot operate on individual files.
///
/// Projects with multiple committed packages in `build/packages/` are
/// skipped: those are fixture snapshots of real-world project layouts
/// (erly-project-probe); their third-party packages may drift
/// independently of our toolchain pin.
fn compile_gleam_fixtures(files: &[PathBuf]) -> Result<(usize, usize), String> {
    // Count files per project root once so per-root reporting does not
    // repeatedly walk the same fixture list.
    let mut project_counts: HashMap<PathBuf, usize> = HashMap::new();
    let mut skipped = 0usize;

    for f in files {
        match find_gleam_project_root(f) {
            Some(root) => {
                *project_counts.entry(root).or_default() += 1;
            }
            None => {
                skipped += 1;
            }
        }
    }

    let mut checked = 0usize;
    let mut roots: Vec<PathBuf> = project_counts.keys().cloned().collect();
    roots.sort();

    for root in &roots {
        let count = project_counts.get(root).copied().unwrap_or(0);
        if !gleam_project_is_eligible(root) {
            skipped += count;
            continue;
        }

        let out = Command::new("mise")
            .args(["exec", "--", "gleam", "check"])
            .current_dir(root)
            .output()
            .map_err(|e| format!("spawning gleam check: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            eprintln!("  FAIL  gleam check in {}", root.display());
            return Err(format!(
                "gleam check failed in {}:\n{}",
                root.display(),
                stderr.trim()
            ));
        }
        checked += count;
    }

    Ok((checked, skipped))
}

/// Walk up from `file` looking for an ancestor directory containing
/// `gleam.toml`. Returns `None` if the fixture tree root
/// (`tests/fixtures`) is reached without finding one.
fn find_gleam_project_root(file: &Path) -> Option<PathBuf> {
    let mut dir = file.parent()?;
    loop {
        if dir.join("gleam.toml").is_file() {
            return Some(dir.to_path_buf());
        }
        // Stop if we have left the fixtures tree (i.e., reached or
        // passed the `tests` directory -- walking further would risk
        // picking up workspace-level project files).
        if dir.file_name().map(|n| n == "tests").unwrap_or(false) {
            return None;
        }
        dir = dir.parent()?;
    }
}

fn cmd_check_fixtures_compile() -> Result<(), String> {
    if !mise_available() {
        eprintln!(
            "check-fixtures-compile: mise not found; skipping -- \
             install via https://mise.jdx.dev/"
        );
        return Ok(());
    }

    // Workspace root from the xtask manifest.
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or("could not locate workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();
    let crates_dir = workspace_root.join("crates");

    let sources = collect_fixture_sources(&crates_dir)?;

    let total_erl = sources.erls.len();
    let total_ex = sources.exs.len();

    // A single tmpdir for all compilation output; cleaned up on drop.
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating tmpdir: {e}"))?;

    let compiled_erl = compile_erl_fixtures(&sources.erls, tmpdir.path())?;
    let compiled_ex = compile_ex_fixtures(&sources.exs, tmpdir.path())?;
    let (compiled_gleam, skipped_gleam) = compile_gleam_fixtures(&sources.gleams)?;

    let skipped_erl = total_erl - compiled_erl;
    let skipped_ex = total_ex - compiled_ex;

    eprintln!(
        "check-fixtures-compile: ok \
         ({compiled_erl} erl, {compiled_ex} ex, {compiled_gleam} gleam, \
         {} skipped)",
        skipped_erl + skipped_ex + skipped_gleam
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// check-scope-docs
// ---------------------------------------------------------------------------

/// Mechanically verify scope-doc-vs-code coherence across `docs/crates/erly-*.md`.
///
/// Five checks:
///
/// 1. **Variant-count claims.** Lines containing "N variants" (word or digit)
///    next to a `TypeName` are parsed; the type is grepped in the crate's
///    `src/` as a `pub enum TypeName`; if found, its variant count is
///    compared against the doc claim.
///
/// 2. **Named-type existence.** Backticked Rust paths of the form
///    `CamelCase::CamelCase` that name a symbol inside this crate are
///    grepped in `src/`. Missing symbols are flagged as "scope doc references
///    symbol not in code."
///
/// 3. **Test-count claims.** Lines containing both a `tests/foo.rs` reference
///    and a `(N tests)` parenthetical are parsed; the actual `#[test]`
///    count in the referenced file is compared.
///
/// 4. **Dead workspace deps.** Every `path = "../erly-X"` dep in `Cargo.toml`
///    is checked for at least one `erly_X` usage in the crate's `src/`.
///    Dev-dependencies are excluded from this check (they are only compiled
///    when tests run and may be unused in a test suite that delegates to a
///    child crate).
///
/// 5. **Error-enum variant over-claims.** For each fenced code block in the
///    doc, find `pub enum <Name>Error { ... }` declarations that list explicit
///    variants (placeholder bodies like `{ /* ... */ }` are skipped). The
///    variant identifiers the doc *claims* are cross-checked against the actual
///    `pub enum <Name>Error` variants in the crate's `src/`. A variant the doc
///    names that does NOT exist in code is flagged -- the strongest drift
///    signal (renamed / removed / typo'd variants). This check deliberately
///    does NOT flag the reverse (a code variant absent from the doc block):
///    the doc convention freely lists illustrative subsets of large error
///    enums, so under-claim cannot be distinguished from intentional
///    abbreviation without mandating a doc shape. See the
///    `cross_check_error_variants` doc comment for the precise contract.
///
/// False-positive mitigations:
/// - Variant counts are only checked when the type name can be identified
///   on the same line as the count claim (not vague "several variants").
/// - Named-type check skips: Erlang function patterns (`module:fn/N`),
///   known cross-crate types (`Term::Atom`, `Term::Tuple`, etc.),
///   and identifiers whose leading segment matches a known external crate
///   (Result, Option, Box, etc.).
/// - Test-count check only fires when both a test-file path and a digit
///   count appear on the same line in a recognisable `(N tests)` form.
fn cmd_check_scope_docs() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = Path::new(metadata.workspace_root.as_str());
    let scope_docs_dir = root.join("docs/crates");
    let crates_dir = root.join("crates");

    let mut findings: Vec<String> = Vec::new();
    let mut docs_checked = 0usize;

    // Collect scope docs, sorted for deterministic output.
    let mut entries: Vec<_> = std::fs::read_dir(&scope_docs_dir)
        .map_err(|e| format!("cannot read {}: {e}", scope_docs_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x == "md")
                .unwrap_or(false)
        })
        .filter(|e| {
            e.path()
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("erly-"))
                .unwrap_or(false)
        })
        .collect();
    entries.sort_by_key(|e| e.path());

    for entry in &entries {
        let doc_path = entry.path();
        let file_name = doc_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let crate_name = file_name.trim_end_matches(".md").to_string();
        let src_dir = crates_dir.join(&crate_name).join("src");
        let cargo_toml = crates_dir.join(&crate_name).join("Cargo.toml");

        // Skip scope docs for crates that don't have a src/ yet (anticipated).
        if !src_dir.is_dir() {
            continue;
        }

        let content = std::fs::read_to_string(&doc_path)
            .map_err(|e| format!("cannot read {}: {e}", doc_path.display()))?;
        docs_checked += 1;

        // -- Check 1: variant-count claims --
        check_variant_counts(&doc_path, &crate_name, &content, &src_dir, &mut findings);

        // -- Check 2: named-type existence --
        check_named_types(&doc_path, &crate_name, &content, &src_dir, &mut findings);

        // -- Check 3: test-count claims --
        check_test_counts(&doc_path, &crate_name, &content, &src_dir, &mut findings);

        // -- Check 4: dead workspace deps --
        if cargo_toml.is_file() {
            check_dead_deps(&cargo_toml, &src_dir, &mut findings);
        }

        // -- Check 5: error-enum variant over-claims --
        cross_check_error_variants(&doc_path, &content, &src_dir, &mut findings);
    }

    if findings.is_empty() {
        eprintln!("check-scope-docs: ok ({docs_checked} scope docs checked)");
        Ok(())
    } else {
        for f in &findings {
            eprintln!("{f}");
        }
        Err(format!(
            "{} scope-doc coherence finding(s) -- update scope docs or code to match",
            findings.len()
        ))
    }
}

// ---------------------------------------------------------------------------
// Check 1: variant-count claims
// ---------------------------------------------------------------------------

/// Numeric words mapped to their integer values for variant-count parsing.
fn word_to_num(word: &str) -> Option<usize> {
    match word.to_ascii_lowercase().as_str() {
        "one" | "1" => Some(1),
        "two" | "2" => Some(2),
        "three" | "3" => Some(3),
        "four" | "4" => Some(4),
        "five" | "5" => Some(5),
        "six" | "6" => Some(6),
        "seven" | "7" => Some(7),
        "eight" | "8" => Some(8),
        "nine" | "9" => Some(9),
        "ten" | "10" => Some(10),
        "eleven" | "11" => Some(11),
        "twelve" | "12" => Some(12),
        "thirteen" | "13" => Some(13),
        "fourteen" | "14" => Some(14),
        "fifteen" | "15" => Some(15),
        "sixteen" | "16" => Some(16),
        "seventeen" | "17" => Some(17),
        "eighteen" | "18" => Some(18),
        "nineteen" | "19" => Some(19),
        "twenty" | "20" => Some(20),
        // For larger numbers, only match digit strings up to 99.
        s if s.parse::<usize>().is_ok() => s.parse().ok(),
        _ => None,
    }
}

/// True if `s` is a capitalised-identifier-style word (no spaces, starts with
/// uppercase letter).
fn looks_like_type_name(s: &str) -> bool {
    let first = s.chars().next();
    first.map(|c| c.is_uppercase()).unwrap_or(false) && s.chars().all(|c| c.is_alphanumeric())
}

/// Count variants of `pub enum TypeName` in Rust source files under `src_dir`.
///
/// Returns `None` if the enum is not found (may live in a dep or is in a
/// different crate). Returns `Some(count)` with the number of variants found.
///
/// Strategy: scan every `.rs` file for `pub enum <TypeName>` (without generic
/// params), then count lines that look like variant declarations until the
/// closing `}` at top indentation level.
fn count_enum_variants(src_dir: &Path, type_name: &str) -> Option<usize> {
    let rs_files = collect_rs_files(src_dir);
    for path in &rs_files {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        if let Some(count) = count_variants_in_text(&text, type_name) {
            return Some(count);
        }
    }
    None
}

/// Count enum variants for `type_name` in `text`, or `None` if not found.
///
/// Strategy: find `pub enum TypeName`, then scan lines at exactly the
/// variant indentation level (enum body indent + 4 spaces or 1 tab step)
/// that start with an uppercase letter and are not doc comments or
/// attributes. We use a proper brace-depth tracker but check the variant
/// condition using the depth BEFORE processing braces on the current line.
fn count_variants_in_text(text: &str, type_name: &str) -> Option<usize> {
    // Look for `pub enum TypeName` (with optional generics / where clause on
    // subsequent lines, but we don't bother tracking those -- we just look
    // for the `{` opening and count from there).
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        // Match `pub enum TypeName` with an optional `<` for generics or `{`.
        // We accept `pub enum Foo`, `pub enum Foo<`, `pub enum Foo {`.
        let is_target = trimmed.starts_with("pub enum ") && {
            let rest = trimmed.strip_prefix("pub enum ").unwrap_or("");
            rest.starts_with(type_name)
                && rest[type_name.len()..]
                    .chars()
                    .next()
                    .map(|c| !c.is_alphanumeric() && c != '_')
                    .unwrap_or(true)
        };
        if is_target {
            // Found the enum. Count variants.
            //
            // A variant is a line whose ENTRY brace depth is 1 (i.e., we are
            // directly inside the enum body, not inside a variant's fields),
            // that starts with an uppercase letter, and is not a doc comment
            // or attribute.
            //
            // We track depth using the depth BEFORE processing the current
            // line's braces so that `VariantName {` is caught at depth 1
            // (the `{` opens depth 2 but we see the variant before it does).
            let mut depth = 0i32;
            let mut count = 0usize;
            let mut in_body = false;
            let mut j = i;
            while j < lines.len() {
                let line = lines[j];
                let trimmed_j = line.trim_start();
                let indent = line.len() - line.trim_start().len();

                // Capture entry depth for variant check.
                let entry_depth = depth;

                // Process all braces on this line to update depth.
                for ch in trimmed_j.chars() {
                    match ch {
                        '{' => {
                            depth += 1;
                            in_body = true;
                        }
                        '}' => {
                            depth -= 1;
                        }
                        _ => {}
                    }
                }

                // A variant line is one where entry_depth == 1 and the line
                // has some indentation (i.e., is inside the enum body) and
                // starts with an uppercase letter, and is not a comment or attr.
                if in_body && entry_depth == 1 && indent > 0 {
                    let first_char = trimmed_j.chars().next().unwrap_or(' ');
                    let is_doc = trimmed_j.starts_with("///") || trimmed_j.starts_with("//");
                    let is_attr = trimmed_j.starts_with('#');
                    let is_empty = trimmed_j.is_empty();
                    if first_char.is_uppercase() && !is_doc && !is_attr && !is_empty {
                        count += 1;
                    }
                }

                if in_body && depth == 0 {
                    // Exited the enum body.
                    break;
                }
                j += 1;
            }
            return Some(count);
        }
        i += 1;
    }
    None
}

/// Collect all `.rs` files under `dir`, recursively.
fn collect_rs_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_rs_files_rec(dir, &mut out);
    out.sort();
    out
}

fn collect_rs_files_rec(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files_rec(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Scan `content` for lines claiming "N variants" near a type name.
/// For each match, try to find and count the enum in the crate's `src/`.
fn check_variant_counts(
    doc_path: &Path,
    _crate_name: &str,
    content: &str,
    src_dir: &Path,
    findings: &mut Vec<String>,
) {
    // Pattern examples we want to catch:
    //   "SupervisorClientError -- the blocking error type, with eight variants"
    //   "- `BootScriptError` with all six variants reachable"
    //   "closed `Item` enum (41 variants mirroring `pi_args[]`)"
    //   "`StatisticsKey` -- 19 variants covering"
    //   "CoreErlangError with FOUR variants"
    //
    // We look for lines that contain both:
    //   (a) a count: a numeric word or digit sequence adjacent to "variant(s)"
    //   (b) a type name: a backtick-quoted identifier OR a bare CamelCase word
    //       on the same line, nearby the count.
    //
    // We deliberately skip lines where the "variants" word clearly refers to
    // an Erlang term shape (e.g. "Term variants") or to a generic concept
    // like "v0.1 variant" (singular with no count).

    for (line_no, line) in content.lines().enumerate() {
        let line_no = line_no + 1;

        // Must contain "variant" (or "variants").
        let lower = line.to_ascii_lowercase();
        if !lower.contains("variant") {
            continue;
        }

        // Skip lines that are about Erlang term shapes or code-side
        // one-off mentions that aren't about enum sizes.
        // "v0.1 variant" / "v0.2 variant" -- these mean "the v0.1 version/item".
        if lower.contains("v0.") && lower.contains("variant") && !lower.contains("variants") {
            continue;
        }
        // "Term variant" -- refers to term grammar, not Rust enums.
        if lower.contains("term variant") {
            continue;
        }
        // "wire variant" -- refers to wire-protocol shape.
        if lower.contains("wire variant") {
            continue;
        }
        // "BranchLabel::Clause is the only v0.1 variant" -- singular, no count.
        // Already handled by the v0. guard above; belt-and-suspenders.
        if lower.contains("only") && lower.contains("variant") && !lower.contains("variants") {
            continue;
        }
        // "X extends the EPMD adapter's three-variant enum" -- the count refers
        // to the extended type, not the type named on this line. Skip lines where
        // the variant count is in a subordinate clause describing another type.
        if lower.contains("extends") && lower.contains("variant") {
            continue;
        }
        // "re-surfaces N variants verbatim and adds M live-only variants" -- the
        // "N variants" is about the sans-io sibling, not this crate's enum.
        if lower.contains("re-surface") && lower.contains("variant") {
            continue;
        }

        // Extract the count token adjacent to "variant" or "variants".
        // We look for tokens immediately before "variant" on the same line.
        let claimed_count = extract_variant_count(line);
        let Some(claimed) = claimed_count else {
            continue;
        };

        // Extract a type name from the same line. Prefer backtick-quoted names.
        let type_name = extract_type_name_from_line(line);
        let Some(type_name) = type_name else {
            continue;
        };

        // Now try to count the enum in code.
        let actual = count_enum_variants(src_dir, &type_name);
        let Some(actual) = actual else {
            // Type not found in this crate's src -- likely lives in a dep or is
            // a doc-only type name. Skip rather than false-flag.
            continue;
        };

        if actual != claimed {
            findings.push(format!(
                "{}:{}: variant count drift on {}: doc claims {}, code has {}",
                doc_path.display(),
                line_no,
                type_name,
                claimed,
                actual,
            ));
        }
    }
}

/// Extract the numeric count adjacent to "variant" or "variants" on the line.
///
/// Looks for patterns like:
///   "eight variants", "41 variants", "all six variants", "FOUR variants"
///   "the 14 variants"
fn extract_variant_count(line: &str) -> Option<usize> {
    let lower = line.to_ascii_lowercase();
    // Find the position of "variant" in the lowercased line.
    let variant_pos = lower.find("variant")?;
    // Look at tokens preceding "variant" in the original line (split on whitespace
    // and punctuation).
    let before = &line[..variant_pos];
    // Split the prefix on whitespace, take the last few tokens.
    let tokens: Vec<&str> = before.split_whitespace().collect();
    // Walk backwards through tokens looking for a number word or digit.
    // Skip small filler words like "all", "the", "with", "both".
    let fillers: &[&str] = &["all", "the", "with", "both", "and", "of", "covering", "for"];
    for token in tokens.iter().rev() {
        let t_lower = token.to_ascii_lowercase();
        // Strip trailing punctuation from the token.
        let t_clean: String = t_lower.chars().filter(|c| c.is_alphanumeric()).collect();
        if fillers.contains(&t_clean.as_str()) {
            continue;
        }
        if let Some(n) = word_to_num(&t_clean) {
            return Some(n);
        }
        // If this token is something else (a type name, a preposition), stop.
        break;
    }
    None
}

/// Extract the type name (a `CamelCase` identifier) from the line.
///
/// Prefers backtick-quoted names (`FooError`). Falls back to looking for
/// the first CamelCase word on the line. Returns `None` when no credible
/// type name is found.
fn extract_type_name_from_line(line: &str) -> Option<String> {
    // Preferred: backtick-quoted identifier that looks like a type name.
    // Collect all backtick-quoted tokens.
    let mut btick_names: Vec<&str> = Vec::new();
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '`' {
            let start = i + 1;
            let mut end = start;
            for (j, cc) in line[start..].char_indices() {
                if cc == '`' {
                    end = start + j;
                    break;
                }
            }
            if end > start {
                let token = &line[start..end];
                // Strip Rust path prefix (take last segment for the type name).
                // We want the simple identifier, not the full path.
                let ident = token.split("::").next().unwrap_or(token);
                // Only keep if it looks like a type name (starts uppercase, alphanumeric).
                if looks_like_type_name(ident) {
                    btick_names.push(ident);
                }
            }
            // Advance past the closing backtick.
            for _ in 0..(end.saturating_sub(start) + 1) {
                chars.next();
            }
        }
    }

    // From the backtick-quoted names, prefer one that ends with "Error",
    // "Error<", or other typical enum suffixes; otherwise take the first.
    if !btick_names.is_empty() {
        let preferred = btick_names
            .iter()
            .find(|n| {
                n.ends_with("Error")
                    || n.ends_with("Kind")
                    || n.ends_with("State")
                    || n.ends_with("Reason")
                    || n.ends_with("Action")
            })
            .copied()
            .unwrap_or(btick_names[0]);
        return Some(preferred.to_string());
    }

    // Fallback: first CamelCase word on the line (no backticks found).
    // We look for words that start with an uppercase letter and contain
    // at least one lowercase letter (ruling out all-caps abbreviations).
    for word in line.split_whitespace() {
        // Strip punctuation from the word.
        let clean: String = word.chars().filter(|c| c.is_alphanumeric()).collect();
        if clean.len() >= 4
            && looks_like_type_name(&clean)
            && clean.chars().any(|c| c.is_lowercase())
        {
            return Some(clean);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Check 2: named-type existence
// ---------------------------------------------------------------------------

/// Well-known leading segments that are external crates / stdlib types.
/// A backticked path whose leading segment matches one of these is skipped.
const EXTERNAL_LEADING_SEGMENTS: &[&str] = &[
    // Rust std
    "std",
    "Result",
    "Option",
    "Box",
    "Vec",
    "String",
    "HashMap",
    "HashSet",
    "Arc",
    "Rc",
    "Mutex",
    "RwLock",
    "BTreeMap",
    "BTreeSet",
    "PhantomData",
    "Cow",
    "From",
    "Into",
    "TryFrom",
    "TryInto",
    "Iterator",
    "Error",
    // External ecosystem crates
    "thiserror",
    "serde",
    "tokio",
    "bytes",
    "tracing",
    "anyhow",
    // erly-etf Term variants that appear everywhere in docs.
    // These live in erly-etf, not in each crate's src.
    "Term",
    // erly-erldist types referenced from many scope docs.
    "DistMessage",
    "DistEvent",
    "Adapter",
    // Other commonly-imported types
    "Pid",
    "NodeName",
    "Atom",
    "MfaRef",
    "Mfa",
    "Duration",
    "Instant",
    "Path",
    "PathBuf",
    "OtpRelease",
];

/// Check whether `segment` is a known external/stdlib leading segment.
fn is_external_segment(segment: &str) -> bool {
    EXTERNAL_LEADING_SEGMENTS.contains(&segment)
}

/// True if `token` looks like an Erlang MFA reference (contains `:` or `/N`).
fn is_erlang_ref(token: &str) -> bool {
    // `erlang:process_info/2` or `module:function/arity`
    token.contains(':') || (token.contains('/') && token.chars().last().unwrap_or('x').is_numeric())
}

/// Scan `content` for backticked Rust paths `Leading::Trailing` and check
/// that the symbol exists in `src_dir`.
fn check_named_types(
    doc_path: &Path,
    _crate_name: &str,
    content: &str,
    src_dir: &Path,
    findings: &mut Vec<String>,
) {
    // Lazy cache: which symbols have we already searched for (to avoid
    // grepping the same thing multiple times per doc)?
    let mut checked: HashSet<String> = HashSet::new();

    // Build the set of Rs files once.
    let rs_files = collect_rs_files(src_dir);
    if rs_files.is_empty() {
        return;
    }
    let source_texts: Vec<String> = rs_files
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect();

    for (line_no, line) in content.lines().enumerate() {
        let line_no = line_no + 1;
        // Extract all backticked tokens from the line.
        let tokens = extract_backtick_tokens(line);
        for token in tokens {
            // Only check tokens that look like `Foo::Bar` paths (contain `::`).
            if !token.contains("::") {
                continue;
            }
            // Skip Erlang-style refs.
            if is_erlang_ref(&token) {
                continue;
            }
            // Split on `::` and check the leading segment.
            let parts: Vec<&str> = token.splitn(2, "::").collect();
            let leading = parts[0];
            let trailing = parts.get(1).copied().unwrap_or("");

            // Only flag paths where the leading segment starts uppercase
            // (Rust type path) and trailing also starts uppercase
            // (variant or associated type, not a method call like `Foo::new`).
            if !leading
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
            {
                continue;
            }
            if !trailing
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
            {
                continue;
            }
            // Skip known external types.
            if is_external_segment(leading) {
                continue;
            }

            // The symbol to search for in src. We search for the trailing
            // segment (variant/associated type name) as it appears in code.
            // Strip any trailing punctuation from trailing.
            let trailing_clean: String = trailing
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if trailing_clean.is_empty() {
                continue;
            }

            // The full path key for deduplication.
            let key = format!("{leading}::{trailing_clean}");
            if checked.contains(&key) {
                continue;
            }
            checked.insert(key.clone());

            // Search for the trailing segment in the src files.
            // We look for the trailing name as an identifier (not inside a string).
            // A simple grep for the bare name is enough -- if the variant
            // exists in this crate's src it will appear as an identifier.
            let found = source_texts.iter().any(|text| {
                // Check if trailing_clean appears as a word boundary match.
                // Simple containment is sufficient given the CamelCase shape
                // -- false matches are rare for multi-word names.
                text.contains(&trailing_clean)
            });

            if !found {
                findings.push(format!(
                    "{}:{}: scope doc references `{}` which is not defined in {}",
                    doc_path.display(),
                    line_no,
                    key,
                    src_dir.display(),
                ));
            }
        }
    }
}

/// Extract all backtick-quoted tokens from `line`.
fn extract_backtick_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut in_bt = false;
    let mut start = 0usize;
    for (i, c) in line.char_indices() {
        match c {
            '`' if !in_bt => {
                in_bt = true;
                start = i + 1;
            }
            '`' if in_bt => {
                if i > start {
                    tokens.push(line[start..i].to_string());
                }
                in_bt = false;
            }
            _ => {}
        }
    }
    tokens
}

// ---------------------------------------------------------------------------
// Check 3: test-count claims
// ---------------------------------------------------------------------------

/// Scan `content` for lines that mention both a test file (`tests/foo.rs`)
/// and a parenthetical count (`(N tests)` or `(N test`). Compare the claimed
/// count against `#[test]` occurrences in the referenced file.
fn check_test_counts(
    doc_path: &Path,
    _crate_name: &str,
    content: &str,
    src_dir: &Path,
    findings: &mut Vec<String>,
) {
    // src_dir is crates/erly-X/src; the test file lives at crates/erly-X/tests/.
    let crate_dir = src_dir.parent().unwrap_or(src_dir);

    for (line_no, line) in content.lines().enumerate() {
        let line_no = line_no + 1;

        // Must mention a test file path like `tests/foo.rs`.
        if !line.contains("tests/") || !line.contains(".rs") {
            continue;
        }
        // Must contain a count like "(57 tests)" or "(57 test". Scan for an
        // `<N> test` pattern ANYWHERE on the line, not just digits immediately
        // after '(' -- the project uses both `(57 tests)` and the path-first
        // `(`tests/foo.rs`, 57 tests)` form, and anchoring on `(` silently
        // skipped the latter (every count in that form went unvalidated).
        let bytes = line.as_bytes();
        let mut claimed: Option<usize> = None;
        let mut i = 0;
        while i < line.len() {
            if bytes[i].is_ascii_digit() {
                let start = i;
                while i < line.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if line[i..].trim_start().starts_with("test") {
                    claimed = line[start..i].parse::<usize>().ok();
                    break;
                }
            } else {
                i += 1;
            }
        }
        let Some(claimed) = claimed else {
            continue;
        };

        // Extract the test file path from the line (first `tests/...rs` segment).
        let Some(test_path) = extract_test_path(line) else {
            continue;
        };

        // Resolve the test file path relative to the crate root.
        let test_file = crate_dir.join(&test_path);
        if !test_file.is_file() {
            // File doesn't exist; skip rather than flag (might be a future file).
            continue;
        }

        let Ok(test_content) = std::fs::read_to_string(&test_file) else {
            continue;
        };
        // Count `#[test]` and `#[tokio::test]` occurrences, ignoring
        // `//`-comment lines so doc comments that mention the literal
        // attribute (in prose) don't inflate the count. Block-comment
        // occurrences are not stripped -- none appear in practice;
        // revisit if that changes.
        let actual = test_content
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            // `#[tokio::test(` catches the parametrized form
            // (`#[tokio::test(flavor = ...)]`), which the exact-`]` match missed.
            .filter(|line| {
                line.contains("#[test]")
                    || line.contains("#[tokio::test]")
                    || line.contains("#[tokio::test(")
            })
            .count();

        if actual != claimed {
            findings.push(format!(
                "{}:{}: test count drift in {}: doc claims {}, file has {}",
                doc_path.display(),
                line_no,
                test_path,
                claimed,
                actual,
            ));
        }
    }
}

/// Extract the first `tests/...rs` path from `line`.
fn extract_test_path(line: &str) -> Option<String> {
    // Find a backtick-quoted path like `tests/foo.rs` or a bare `tests/foo.rs`.
    // We look for "tests/" in the line and collect until whitespace, backtick,
    // or closing paren.
    let idx = line.find("tests/")?;
    let rest = &line[idx..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '`' || c == ')' || c == ',' || c == '\'')
        .unwrap_or(rest.len());
    let candidate = &rest[..end];
    if candidate.ends_with(".rs") {
        Some(candidate.to_string())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Check 5: error-enum variant over-claims
// ---------------------------------------------------------------------------

/// Cross-check error-enum variants a scope doc *claims* against the variants
/// the crate's code actually defines, flagging variants the doc names that do
/// not exist in code.
///
/// **What this catches.** A `pub enum <Name>Error { ... }` block inside a
/// fenced code section of the scope doc lists variant identifiers. Each one is
/// looked up against the actual `pub enum <Name>Error` in the crate's `src/`.
/// A doc-claimed variant absent from code is a contradiction (renamed, removed,
/// or typo'd variant) and is flagged.
///
/// **What this deliberately does NOT catch (low-false-positive posture).**
/// - The reverse direction (a code variant missing from the doc block). The
///   doc convention freely lists illustrative *subsets* of large error enums
///   (e.g. a 33-variant `DistBlockingError` doc block names ~24), so a code
///   variant absent from the block is usually intentional abbreviation, not
///   drift. Flagging it would force every doc to exhaustively enumerate, which
///   the project's scope-doc discipline does not require.
/// - Placeholder blocks (`pub enum FooError { /* ... */ }` or an empty body).
///   These make no per-variant claim; there is nothing to contradict.
/// - Enums whose name is not found in `src/` (lives in a dep, re-exported, or
///   the doc names a type the crate does not own). Skipped rather than flagged.
/// - Non-`*Error` enums. Scoped to error enums because that is the highest-
///   signal, lowest-ambiguity surface.
fn cross_check_error_variants(
    doc_path: &Path,
    content: &str,
    src_dir: &Path,
    findings: &mut Vec<String>,
) {
    for (name, claimed, line_no) in doc_error_enum_blocks(content) {
        let Some(actual) = enum_variant_idents(src_dir, &name) else {
            // Enum not found in this crate's src -- lives in a dep, is
            // re-exported, or the doc names a type the crate doesn't own.
            // Skip rather than false-flag.
            continue;
        };
        let actual_set: HashSet<&str> = actual.iter().map(String::as_str).collect();
        for variant in &claimed {
            if !actual_set.contains(variant.as_str()) {
                findings.push(format!(
                    "{}:{}: scope doc claims `{}::{}` but code has no such variant \
                     (code variants: {})",
                    doc_path.display(),
                    line_no,
                    name,
                    variant,
                    {
                        let mut v: Vec<&str> = actual.iter().map(String::as_str).collect();
                        v.sort_unstable();
                        v.join(", ")
                    },
                ));
            }
        }
    }
}

/// Find every explicit-body `pub enum <Name>Error { ... }` declaration inside a
/// fenced code block in `content`.
///
/// Returns `(enum_name, claimed_variant_idents, line_no)` per block. Placeholder
/// bodies (`{ /* ... */ }`, `{}`, or a body with no variant lines) yield an
/// empty variant list and are dropped, so they never produce findings.
fn doc_error_enum_blocks(content: &str) -> Vec<(String, Vec<String>, usize)> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    let mut in_fence = false;
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        // Toggle on fence open/close (``` or ```rust / ```text etc.).
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            i += 1;
            continue;
        }
        if in_fence && let Some(name) = parse_error_enum_header(trimmed) {
            // Reuse the code-side variant extractor on the doc text starting
            // at this header line: the doc block uses the same Rust enum
            // syntax (variant idents at brace-depth 1).
            let block_text = lines[i..].join("\n");
            if let Some(variants) = enum_variant_idents_in_text(&block_text, &name)
                && !variants.is_empty()
            {
                out.push((name, variants, i + 1));
            }
        }
        i += 1;
    }
    out
}

/// If `line` is a `pub enum <Name>Error {` header (variant body opens on the
/// same line), return `<Name>Error`. The enum name must end in `Error` to stay
/// scoped to the highest-signal surface; the opening `{` must be present so we
/// only match block headers, not prose mentions.
fn parse_error_enum_header(line: &str) -> Option<String> {
    let rest = line.strip_prefix("pub enum ")?;
    // Name runs until a non-identifier char.
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if !name.ends_with("Error") || name == "Error" {
        return None;
    }
    // After the name, the rest of the line (ignoring generics) must contain the
    // opening brace -- this is a block header, not a prose sentence.
    let after = &rest[name.len()..];
    if after.contains('{') {
        Some(name)
    } else {
        None
    }
}

/// Collect the variant identifiers of `pub enum <name>` from the crate's `src/`,
/// or `None` if the enum is not defined there.
fn enum_variant_idents(src_dir: &Path, name: &str) -> Option<Vec<String>> {
    for path in collect_rs_files(src_dir) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(idents) = enum_variant_idents_in_text(&text, name) {
            return Some(idents);
        }
    }
    None
}

/// Extract the variant identifiers of `pub enum <name>` from `text`, or `None`
/// if the enum is not found.
///
/// Uses the same brace-depth tracker as [`count_variants_in_text`]: a variant
/// is a line whose entry brace-depth is 1 (directly inside the enum body, not
/// inside a variant's struct fields), that starts with an uppercase letter and
/// is not a doc comment or attribute. The leading identifier of such a line is
/// the variant name.
fn enum_variant_idents_in_text(text: &str, name: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        let is_target = trimmed.starts_with("pub enum ") && {
            let rest = trimmed.strip_prefix("pub enum ").unwrap_or("");
            rest.starts_with(name)
                && rest[name.len()..]
                    .chars()
                    .next()
                    .map(|c| !c.is_alphanumeric() && c != '_')
                    .unwrap_or(true)
        };
        if is_target {
            let mut depth = 0i32;
            let mut in_body = false;
            let mut idents = Vec::new();
            let mut j = i;
            while j < lines.len() {
                let line = lines[j];
                let trimmed_j = line.trim_start();
                let indent = line.len() - trimmed_j.len();
                let entry_depth = depth;
                for ch in trimmed_j.chars() {
                    match ch {
                        '{' => {
                            depth += 1;
                            in_body = true;
                        }
                        '}' => depth -= 1,
                        _ => {}
                    }
                }
                if in_body && entry_depth == 1 && indent > 0 {
                    let first_char = trimmed_j.chars().next().unwrap_or(' ');
                    let is_doc = trimmed_j.starts_with("//");
                    let is_attr = trimmed_j.starts_with('#');
                    if first_char.is_uppercase() && !is_doc && !is_attr {
                        let ident: String = trimmed_j
                            .chars()
                            .take_while(|c| c.is_alphanumeric() || *c == '_')
                            .collect();
                        if !ident.is_empty() {
                            idents.push(ident);
                        }
                    }
                }
                if in_body && depth == 0 {
                    break;
                }
                j += 1;
            }
            return Some(idents);
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// Check 4: dead workspace deps
// ---------------------------------------------------------------------------

/// Parse `Cargo.toml` for `path = "../erly-X"` entries in `[dependencies]`
/// (not `[dev-dependencies]`). For each, verify that `erly_X` (hyphen
/// converted to underscore) appears in at least one `.rs` file under `src/`.
fn check_dead_deps(cargo_toml: &Path, src_dir: &Path, findings: &mut Vec<String>) {
    let Ok(content) = std::fs::read_to_string(cargo_toml) else {
        return;
    };

    // Collect path-dep names from the [dependencies] section only.
    // We stop before [dev-dependencies] or [build-dependencies].
    let dep_names = parse_path_deps_from_toml(&content);
    if dep_names.is_empty() {
        return;
    }

    // Concatenate all src/ Rust source for a single-pass scan.
    let rs_files = collect_rs_files(src_dir);
    let all_src: String = rs_files
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect::<Vec<_>>()
        .join("\n");

    for dep_name in &dep_names {
        // Convert crate name (erly-foo) to crate identifier (erly_foo).
        let use_name = dep_name.replace('-', "_");
        // Look for `erly_foo` or `use erly_foo` or `extern crate erly_foo`.
        // A simple substring check is sufficient for the CamelCase-free use_name.
        if !all_src.contains(&use_name) {
            findings.push(format!(
                "{}: dead dep `{dep_name}` (not used in src/)",
                cargo_toml.display(),
            ));
        }
    }
}

/// Parse `[dependencies]` path deps from Cargo.toml text.
///
/// Returns the crate names (e.g. `erly-etf`) for entries of the form:
///   `erly-etf = { path = "../erly-etf" }`
///
/// Stops at `[dev-dependencies]` or `[build-dependencies]`.
fn parse_path_deps_from_toml(content: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_deps = false;

    for line in content.lines() {
        let trimmed = line.trim();
        // Section headers.
        if trimmed.starts_with('[') {
            in_deps = trimmed == "[dependencies]";
            continue;
        }
        if !in_deps {
            continue;
        }
        // Skip comments and empty lines.
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Parse `erly-X = { path = "../erly-X" }` or
        //        `erly-X = { path = "../erly-X", ... }`.
        if !trimmed.contains("path") || !trimmed.contains("..") {
            continue;
        }
        // Extract the crate name (left side of `=`).
        if let Some((name, rest)) = trimmed.split_once('=') {
            let name = name.trim();
            // Only track erly-* workspace crates.
            if name.starts_with("erly-") && rest.contains("path") {
                names.push(name.to_string());
            }
        }
    }
    names
}

// ---------------------------------------------------------------------------
// check-layers
// ---------------------------------------------------------------------------

/// Layer assignments for runtime crates.
///
/// New crates declare their layer here when added to the workspace.
/// Without an entry in this map, `check-layers` rejects the crate.
/// Build-time crates (`xtask`) are exempt via the `excluded` set in
/// `cmd_check_layers`.
///
/// Layer convention:
///   Layer 1: identity foundation (`erly-symbols`).
///   Layer 2: format readers (`erly-etf`, `erly-beam-format`,
///            `erly-erl-ast`, `erly-cookie`, `erly-source`)
///            Same-layer DAGs are allowed.
///   Layer 3: project introspection, EPMD client.
///   Layer 4: distribution state machine, RPC, runtime adapters.
///   Layer 5+: blocking adapters and analysis-tier model crates.
///   Layer 6+: cluster introspection.
///   Layer 9: end-user applications.
///
/// Layer numbers are conventional but stable; renumbering
/// invalidates docs. Sibling splits within a layer are explicit
/// (sharing a layer number) rather than introducing sub-layers.
fn layer_map() -> HashMap<&'static str, u32> {
    let entries: &[(&str, u32)] = &[
        // Layer 1: identity and pure term-algorithm foundations.
        ("erly-symbols", 1),
        // Zero-dependency, representation-neutral OTP phash/phash2 core.
        // Concrete term crates implement its borrowed TermSource adapter.
        ("erly-term-hash", 1),
        // Layer 2: format / auth readers and shared data models
        // (same-layer DAGs allowed per ADR 0009;
        // erly-beam-format consumes erly-etf).
        ("erly-beam-format", 2),
        ("erly-boot-script", 2),
        ("erly-companion-beams", 2),
        ("erly-cookie", 2),
        ("erly-dets", 2),
        ("erly-disk-log", 2),
        ("erly-erl-ast", 2),
        ("erly-elixir-dbgi", 2),
        ("erly-erl-term", 2),
        ("erly-ei-term", 2),
        // Sans-io ei_print_term port (the inverse of erly-ei-term);
        // same-layer DAG over erly-etf + erly-symbols per ADR 0009.
        ("erly-ei-print", 2),
        ("erly-etf", 2),
        // Sans-io io_lib output-formatting port (format / write / print).
        // Same-layer DAG above erly-etf per ADR 0009 (consumes Term and
        // erly-symbols atom-quoting); siblings with erly-erl-term.
        ("erly-io-lib", 2),
        ("erly-gleam-cache", 2),
        ("erly-source", 2),
        ("erly-types", 2),
        // Layer 3: project introspection, EPMD client, spec view,
        // structural BEAM-module diff, appup view, release walker,
        // AST rewriter.
        ("erly-appup", 3),
        ("erly-erl-rewrite", 3),
        ("erly-dialect", 3),
        ("erly-relup", 3),
        ("erly-release", 3),
        ("erly-beam-diff", 3),
        ("erly-beam-disasm", 3),
        ("erly-epmd", 3),
        ("erly-project", 3),
        ("erly-spec", 3),
        ("erly-app-resource", 3),
        ("erly-config", 3),
        ("erly-edoc", 3),
        ("erly-exdoc", 3),
        ("erly-elixir-quoted", 3),
        ("erly-elixir-spec", 3),
        ("erly-core-erlang", 3),
        ("erly-crashdump", 3),
        // Same-layer DAG above erly-crashdump per ADR 0009: the encoder
        // consumes the reader's CrashDump data model and emits OTP text.
        ("erly-crashdump-encode", 3),
        ("erly-trace-events", 3),
        ("erly-types-stdlib", 3),
        // Typed sans-io model of Erlang inet socket options. Pure Term
        // data model over erly-etf (2) + erly-symbols (1) with no RPC or
        // dist dependency, so it sits at the data-model tier (layer 3),
        // below the layer-4 BIF-codec crates (erly-net-kernel, ...) that
        // will consume it for setopts/2 argument encoding.
        ("erly-inet-opts", 3),
        ("erly-mnesia", 3),
        ("erly-fprof", 3),
        ("erly-eprof", 3),
        ("erly-cprof", 3),
        ("erly-ets-snapshot", 3),
        ("erly-cover", 3),
        ("erly-cover-types", 4),
        ("erly-msacc", 3),
        ("erly-instrument", 3),
        // Layer 4: distribution state machine and application-protocol crates.
        // erly-rpc is a same-layer DAG above erly-erldist per ADR 0009.
        ("erly-behaviours", 4),
        ("erly-project-lock", 4),
        // Shared sans-io types for the dist-pool tier; blocking and tokio pool
        // crates are siblings of each other through this layer-4 dep.
        ("erly-dist-pool-types", 4),
        ("erly-erldist", 4),
        // EPMD daemon state machine: sans-io server-side completion of the
        // erly-epmd client (layer 3). Unlike the layer-8 -host-core crates
        // (BEAM process-tree hosts over erly-node-substrate), this is a pure
        // TCP-protocol daemon with no process semantics -- it consumes
        // erly-epmd's shared wire tags + NodeType/Protocol, so it sits at
        // layer 4 next to the distribution-protocol crates. CB-5 in DREAM's
        // compat-binary-tree design.
        ("erly-epmd-host-core", 4),
        ("erly-project-probe", 4),
        ("erly-rpc", 4),
        ("erly-spec-lower", 4),
        ("erly-tracer-client", 4),
        ("erly-ttb", 4),
        // Layer 5: blocking adapter crates and analysis-tier model crates.
        // erly-trace-blocking is a same-layer sibling of erly-erldist-blocking
        // per ADR 0009: it owns a DistConnection directly and drives the
        // trace lifecycle in lockstep with the dist control plane.
        ("erly-epmd-blocking", 5),
        ("erly-epmd-tokio", 5),
        // Tokio TCP/4369 listener driving erly-epmd-host-core (layer 4).
        // Sibling of erly-epmd-tokio at the async-adapter tier.
        ("erly-epmd-host-tokio", 5),
        ("erly-erldist-tokio", 5),
        ("erly-erldist-tls-tokio", 5),
        ("erly-erldist-blocking", 5),
        ("erly-erldist-tls-blocking", 5),
        // Blocking RPC drive loop + shared BlockingClient<A, E> base over
        // erly-rpc (4) + erly-erldist (4) + erly-erldist-blocking (5).
        // Same-layer DAG with the -blocking client crates (also layer 5) per
        // ADR 0009; absorbed erly-rpc-live per ADR 0032.
        ("erly-rpc-blocking", 5),
        // Async RPC driver over erly-rpc (4) + erly-erldist (4) AsyncAdapter.
        // Same-layer DAG sibling of erly-rpc-blocking (also layer 5) per ADR 0009.
        ("erly-rpc-tokio", 5),
        ("erly-code-server-model", 5),
        ("erly-childspec", 5),
        ("erly-trace-blocking", 5),
        ("erly-instrument-blocking", 5),
        ("erly-msacc-blocking", 5),
        ("erly-msacc-tokio", 5),
        ("erly-cprof-blocking", 5),
        ("erly-cprof-tokio", 5),
        ("erly-eprof-blocking", 5),
        ("erly-eprof-tokio", 5),
        ("erly-fprof-blocking", 5),
        ("erly-fprof-tokio", 5),
        ("erly-instrument-tokio", 5),
        ("erly-trace-tokio", 5),
        // ADR 0017: live-node BIF-query wrappers ship as sans-io codec
        // (layer 4) + -live client (layer 5). erly-app-runtime has
        // been split; erly-process-info / erly-system-info splits
        // follow in subsequent commits.
        ("erly-app-runtime", 4),
        ("erly-app-runtime-blocking", 5),
        ("erly-app-runtime-tokio", 5),
        ("erly-pg", 4),
        ("erly-pg-blocking", 5),
        ("erly-pg-tokio", 5),
        ("erly-global", 4),
        ("erly-global-blocking", 5),
        ("erly-global-tokio", 5),
        ("erly-supervisor", 4),
        ("erly-supervisor-blocking", 5),
        ("erly-supervisor-tokio", 5),
        ("erly-sys", 4),
        ("erly-sys-blocking", 5),
        ("erly-sys-tokio", 5),
        ("erly-net-kernel", 4),
        ("erly-net-kernel-blocking", 5),
        ("erly-net-kernel-tokio", 5),
        ("erly-persistent-term", 4),
        ("erly-persistent-term-blocking", 5),
        ("erly-persistent-term-tokio", 5),
        ("erly-code", 4),
        ("erly-code-blocking", 5),
        ("erly-code-tokio", 5),
        ("erly-port-info", 4),
        ("erly-port-info-blocking", 5),
        ("erly-port-info-tokio", 5),
        ("erly-file", 4),
        ("erly-file-blocking", 5),
        ("erly-file-tokio", 5),
        ("erly-process-info", 4),
        ("erly-process-info-blocking", 5),
        ("erly-process-info-tokio", 5),
        ("erly-system-info", 4),
        ("erly-system-info-blocking", 5),
        ("erly-system-info-tokio", 5),
        // Layer 6: cluster introspection toolkit + anchor primitive.
        ("erly-anchor", 6),
        ("erly-dist-pool-blocking", 6),
        ("erly-dist-pool-tokio", 6),
        ("erly-cluster", 6),
        ("erly-cluster-mutate", 6),
        ("erly-cluster-strategy", 6),
        // NodeSubstrate seam: sans-io trait below the Node crates so both Node
        // siblings (layer 7) and the host crates (layer 8) depend on it without
        // an upward edge. Per ADR 0034.
        ("erly-node-substrate", 6),
        // Layer 7: cluster fan-out + node + cover-live + anchor-tokio +
        // cluster-blocking + cluster-tokio.
        ("erly-anchor-tokio", 7),
        ("erly-cluster-fanout", 7),
        ("erly-cluster-blocking", 7),
        ("erly-cluster-tokio", 7),
        ("erly-cover-blocking", 7),
        ("erly-cover-tokio", 7),
        ("erly-node-blocking", 7),
        ("erly-node-tokio", 7),
        // Layer 8: host crates (genserver, supervisor-host, pg-host, erpc-host, code-host).
        // erly-genserver-core: substrate-generic gen_server model (ADR 0031
        // -host-core pattern); the blocking and tokio bridges depend on it
        // (same-layer DAG, ADR 0009). DREAM consumes -core directly as a BYO
        // substrate. -core depends only on erly-node-substrate (6).
        ("erly-genserver-core", 8),
        ("erly-genserver-blocking", 8),
        ("erly-genserver-tokio", 8),
        // erly-supervisor-host: -core holds the substrate-generic + full
        // OTP-supervisor state machine (ADR 0031 -host-core; extracted from
        // -blocking by the host-fleet retrofit). -core depends only on
        // erly-node-substrate (6); the runtime bridges depend on -core
        // (same-layer DAG, ADR 0009) + their node (7). DREAM consumes -core
        // directly as a BYO substrate.
        ("erly-supervisor-host-core", 8),
        ("erly-supervisor-host-blocking", 8),
        ("erly-supervisor-host-tokio", 8),
        // erly-pg-host: -core holds the substrate-generic + full peer-broadcast
        // host logic (ADR 0031 -host-core; extracted from erly-pg-host-tokio by
        // the ADR-0034 generic-host extraction). -core depends only on
        // erly-node-substrate (6); the runtime bridges depend on -core
        // (same-layer DAG, ADR 0009) + their node (7). DREAM consumes -core
        // directly as a BYO substrate.
        ("erly-pg-host-core", 8),
        ("erly-pg-host-blocking", 8),
        ("erly-pg-host-tokio", 8),
        // erly-erpc-host: -core holds the substrate-generic decode and
        // envelope-build logic (ADR 0031 -host-core). -core depends only on
        // erly-node-substrate (6); the runtime bridges depend on -core
        // (same-layer DAG, ADR 0009) + their node (7).
        ("erly-erpc-host-core", 8),
        ("erly-erpc-host-blocking", 8),
        ("erly-erpc-host-tokio", 8),
        // erly-code-host: -core holds the substrate-generic host logic
        // (ADR 0031 -host-core; parallels erly-file-host-core -- DREAM
        // consumes -core directly as a BYO substrate). -core depends only on
        // erly-node-substrate (6); the runtime bridges depend on -core
        // (same-layer DAG, ADR 0009) + their node (7).
        ("erly-code-host-core", 8),
        ("erly-code-host-blocking", 8),
        ("erly-code-host-tokio", 8),
        // erly-global-host: -core holds the substrate-generic local registry
        // (ADR 0031 -host-core; DREAM consumes -core directly as a BYO
        // substrate). -core depends only on erly-node-substrate (6) +
        // erly-symbols + erly-etf; the runtime bridges depend on -core
        // (same-layer DAG, ADR 0009) + their node (7).
        ("erly-global-host-core", 8),
        ("erly-global-host-blocking", 8),
        ("erly-global-host-tokio", 8),
        // erly-io-host: -core holds the substrate-generic host logic (ADR 0031
        // -host-core; DREAM consumes -core directly as a BYO substrate).
        // -core depends only on erly-node-substrate (6) + erly-etf + erly-io-lib;
        // the runtime bridges depend on -core (same-layer DAG, ADR 0009) +
        // their node (7).
        ("erly-io-host-core", 8),
        ("erly-io-host-blocking", 8),
        ("erly-io-host-tokio", 8),
        // erly-file-host: -core holds the substrate-generic + std::fs host
        // logic (ADR 0031 -host-core; the first in the fleet -- justified
        // because the runtime crates carry no divergent dispatch and DREAM
        // consumes -core directly as a BYO substrate). -core depends only on
        // erly-node-substrate (6) + erly-file (4); the runtime crates depend
        // on -core (same-layer DAG, ADR 0009) + their node (7).
        ("erly-file-host-core", 8),
        ("erly-file-host-blocking", 8),
        ("erly-file-host-tokio", 8),
        // Layer 9: applications.
    ];
    entries.iter().copied().collect()
}

fn cmd_check_layers() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    let layers = layer_map();

    // Build-time crates and test-only crates are exempt from layer
    // enforcement. `xtask` is the build-time runner; `erly-otp-harness`
    // is a test-only support crate consumed exclusively as a
    // `[dev-dependencies]` entry of live-node realotp suites;
    // `erly-node-substrate-conformance` is likewise a test-only support
    // crate (the StubSubstrate conformance test-double) consumed only as
    // a `[dev-dependencies]` entry of the host-crate test suites;
    // `erly-test-epmd` is the workspace EPMD coordinator, test-infra with
    // no runtime callers (only `xtask` and `erly-otp-harness` call it).
    let excluded: HashSet<&str> = [
        "xtask",
        "erly-otp-harness",
        "erly-node-substrate-conformance",
        "erly-test-epmd",
    ]
    .iter()
    .copied()
    .collect();

    let workspace_names: HashSet<String> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.to_string())
        .collect();

    let mut errors: Vec<String> = Vec::new();

    for package in metadata.workspace_packages() {
        let name = package.name.as_str();
        if excluded.contains(name) {
            continue;
        }
        let Some(&pkg_layer) = layers.get(name) else {
            errors.push(format!(
                "crate `{name}` is not in the layer map; add it to \
                 `layer_map` in crates/xtask/src/main.rs",
            ));
            continue;
        };

        for dep in &package.dependencies {
            let dep_name = dep.name.as_str();
            // We only enforce against workspace crates. External
            // deps are always allowed.
            if !workspace_names.contains(dep_name) {
                continue;
            }
            if excluded.contains(dep_name) {
                continue;
            }
            let Some(&dep_layer) = layers.get(dep_name) else {
                errors.push(format!(
                    "crate `{name}` depends on `{dep_name}`, \
                     which is not in the layer map"
                ));
                continue;
            };
            if dep_layer > pkg_layer {
                errors.push(format!(
                    "upward layer violation: `{name}` (layer {pkg_layer}) \
                     depends on `{dep_name}` (layer {dep_layer})"
                ));
            }
        }
    }

    if errors.is_empty() {
        eprintln!("check-layers: ok");
        Ok(())
    } else {
        for err in &errors {
            eprintln!("{err}");
        }
        Err(format!("{} layer violation(s)", errors.len()))
    }
}

/// Enforce the workspace-declared MSRV by building under that exact
/// toolchain. The `rust-version` field in the workspace `Cargo.toml`
/// is the authority; this gate fails if either (a) the toolchain is
/// not installed via rustup, or (b) any workspace crate other than
/// `xtask` fails to compile under it.
///
/// `xtask` is exempt because its `cargo_metadata` dep tracks the
/// current stable rustc; xtask is build-time tooling, not part of
/// the published surface, so it has no MSRV obligation.
///
/// Assumes rustup's proxy shims are on `PATH` so `cargo +<msrv>` routes
/// through them (true under both bare invocation and `mise exec --
/// cargo xtask check-msrv`, since `mise.toml` does not manage Rust). If
/// `+<msrv>` ever fails for a reason that looks toolchain-related, the
/// fallback error message says to confirm rustup proxies are reachable.
fn cmd_check_msrv() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = Path::new(metadata.workspace_root.as_str());
    let cargo_toml_path = root.join("Cargo.toml");
    let cargo_toml = std::fs::read_to_string(&cargo_toml_path)
        .map_err(|e| format!("cannot read {}: {e}", cargo_toml_path.display()))?;
    let msrv = parse_workspace_msrv(&cargo_toml).ok_or_else(|| {
        format!(
            "cannot find `rust-version` under [workspace.package] in {}",
            cargo_toml_path.display()
        )
    })?;

    eprintln!("check-msrv: workspace declares rust-version = {msrv}");

    let probe = Command::new("rustup")
        .args(["run", &msrv, "rustc", "--version"])
        .output()
        .map_err(|e| format!("failed to spawn rustup (required for the MSRV gate): {e}"))?;
    if !probe.status.success() {
        return Err(format!(
            "rust {msrv} toolchain not installed; install with:\n  \
             rustup toolchain install {msrv} --profile minimal\n\
             (rustup stderr: {})",
            String::from_utf8_lossy(&probe.stderr).trim()
        ));
    }

    let status = Command::new("cargo")
        .current_dir(root)
        .args([
            &format!("+{msrv}"),
            "check",
            "--workspace",
            "--exclude",
            "xtask",
        ])
        .status()
        .map_err(|e| format!("failed to spawn cargo +{msrv}: {e}"))?;
    if !status.success() {
        return Err(format!(
            "`cargo +{msrv} check --workspace --exclude xtask` failed (exit {}); \
             if the failure looks like a missing toolchain rather than a real \
             build break, confirm that rustup proxies are on PATH (the `+{msrv}` \
             syntax routes through them)",
            status.code().unwrap_or(-1)
        ));
    }
    eprintln!("check-msrv: ok");
    Ok(())
}

/// Extract the `rust-version` string from a workspace `Cargo.toml`'s
/// `[workspace.package]` table. Returns `None` if the section is
/// absent or the key is missing.
///
/// A hand-written parser is enough for the one structured fact we
/// need; pulling a TOML parser dependency in just for this would be
/// disproportionate to the use case.
fn parse_workspace_msrv(cargo_toml: &str) -> Option<String> {
    let mut in_workspace_pkg = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_workspace_pkg = trimmed == "[workspace.package]";
            continue;
        }
        if !in_workspace_pkg {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("rust-version") {
            // Require the literal `key = "value"` shape; anything looser is
            // a malformed Cargo.toml entry we should fail-fast on rather than
            // silently accept (a missing closing quote, for instance).
            let rest = rest.trim_start().strip_prefix('=')?.trim();
            let value = rest.strip_prefix('"').and_then(|s| s.strip_suffix('"'))?;
            if value.is_empty() {
                return None;
            }
            return Some(value.to_string());
        }
    }
    None
}

/// Checks two scope-doc invariants:
///
/// 1. Every crate's `Status:` line in `docs/crates/<name>.md` matches the
///    at-a-glance status column in `docs/design/02-roadmap.md`.
/// 2. **Ready/must-build coherence**: no `Status: ready` crate still lists
///    pending items under "### Must build before ready" -- that section must
///    be absent or carry only a "(None outstanding)" sentinel.
///
/// Both are drift vectors caught before they accumulate by running in
/// `preflight`.
///
/// ### Normalisation
///
/// Scope-doc status values are normalised to the roadmap table format
/// before comparison:
///
/// - `Status: ready` + `Release: v0.1`                        -> `ready (v0.1)`
/// - `Status: ready (v0.1)` (legacy form)                     -> `ready (v0.1)`
/// - `Status: ready (ADR 0017 pair)` + `Release: v0.1`        -> `ready (v0.1, ADR 0017 pair)`
/// - `Status: ready (post-ADR-0017 split; sans-io codec)` + release
///   -> `ready (v0.1, ADR 0017 pair)`
///
/// Pair rows in the roadmap (`erly-X + -live`) cover two crates. Each
/// sibling is normalised to the pair-row status and compared individually.
///
/// Scope docs with no corresponding roadmap row are skipped (test-only
/// crates like `erly-otp-harness` have scope docs but no roadmap entry).
/// Roadmap rows with no scope doc are skipped symmetrically.
fn cmd_check_roadmap_status() -> Result<(), String> {
    // Locate workspace root via cargo metadata.
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = Path::new(metadata.workspace_root.as_str());

    // ------------------------------------------------------------------
    // Step 1: parse scope docs.
    // ------------------------------------------------------------------
    // Map from crate name to (raw_status, raw_release).
    // Normalisation happens during comparison (step 3), where pair
    // membership is known.
    let scope_docs_dir = root.join("docs/crates");
    let mut scope_raw: HashMap<String, (String, Option<String>)> = HashMap::new();
    // Coherence rule (scope-and-completeness): a `ready` crate must not still
    // carry pending "Must build before ready" items. Accumulated here and
    // reported alongside the roadmap/scope mismatches below.
    let mut must_build_errors: Vec<String> = Vec::new();

    let entries = std::fs::read_dir(&scope_docs_dir)
        .map_err(|e| format!("cannot read {}: {e}", scope_docs_dir.display()))?;

    for entry in entries {
        let entry = entry.map_err(|e| format!("read_dir error: {e}"))?;
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !file_name.ends_with(".md") {
            continue;
        }
        let crate_name = file_name.trim_end_matches(".md").to_string();
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;

        let raw_status = content
            .lines()
            .find_map(|line| line.strip_prefix("Status:").map(|s| s.trim().to_string()));
        let raw_release = content
            .lines()
            .find_map(|line| line.strip_prefix("Release:").map(|s| s.trim().to_string()));

        let Some(status) = raw_status else {
            // No Status line -- skip.
            continue;
        };

        // Coherence: a `ready` crate's "Must build before ready" section must
        // be empty or carry only a "(None outstanding)" sentinel.
        let pending = pending_must_build_bullets(&content, &status);
        if !pending.is_empty() {
            must_build_errors.push(format!(
                "  {crate_name}: Status is `ready` but \"Must build before ready\" still lists {} pending item(s): {}",
                pending.len(),
                pending.join("; ")
            ));
        }

        scope_raw.insert(crate_name, (status, raw_release));
    }

    // ------------------------------------------------------------------
    // Step 2: parse the at-a-glance table in 02-roadmap.md.
    // ------------------------------------------------------------------
    // Build two maps:
    //   roadmap_row: crate name -> roadmap status string
    //   pair_members: set of crate names that appear in pair rows
    let roadmap_path = root.join("docs/design/02-roadmap.md");
    let roadmap_content = std::fs::read_to_string(&roadmap_path)
        .map_err(|e| format!("cannot read {}: {e}", roadmap_path.display()))?;

    let mut roadmap_row: HashMap<String, String> = HashMap::new();
    let mut pair_members: HashSet<String> = HashSet::new();

    for line in roadmap_content.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        // Pipe-delimited row: | crate(s) | tier | phase | status |
        let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        // Expect at least 5 elements: empty, crate, tier, phase, status, ...
        if cols.len() < 5 {
            continue;
        }
        let crate_col = cols[1].trim_matches('`');
        let status_col = cols[4];

        // Skip header and separator rows.
        if crate_col == "Crate" || crate_col.starts_with('-') || status_col.is_empty() {
            continue;
        }
        // Skip wildcard rows like "erly-typesig ..."
        if crate_col.contains("...") {
            continue;
        }

        let row_status = status_col.trim().to_string();

        // Pair rows contain " + ": e.g. "`erly-process-info` + `-live`"
        if let Some((base, suffix)) = crate_col.split_once(" + ") {
            let base_name = base.trim_matches('`').to_string();
            let live_name = if suffix.trim_matches('`') == "-live" {
                format!("{}-live", base_name)
            } else {
                suffix.trim_matches('`').to_string()
            };
            pair_members.insert(base_name.clone());
            pair_members.insert(live_name.clone());
            roadmap_row.insert(base_name, row_status.clone());
            roadmap_row.insert(live_name, row_status);
        } else {
            let name = crate_col.trim_matches('`').to_string();
            roadmap_row.insert(name, row_status);
        }
    }

    // ------------------------------------------------------------------
    // Step 3: compare crates that appear in both maps.
    // ------------------------------------------------------------------
    let mut errors: Vec<String> = Vec::new();
    let mut compared = 0usize;

    let mut all_names: Vec<&String> = scope_raw.keys().collect();
    all_names.sort();
    for name in all_names {
        let Some(roadmap_norm) = roadmap_row.get(name) else {
            // No roadmap row -- not enforced.
            continue;
        };
        compared += 1;
        let (raw_status, raw_release) = &scope_raw[name];
        let is_pair = pair_members.contains(name);
        let scope_norm = normalise_scope_status(raw_status, raw_release.as_deref(), is_pair);
        if scope_norm != *roadmap_norm {
            errors.push(format!(
                "  {name}: scope doc says {scope_norm:?}, roadmap says {roadmap_norm:?}"
            ));
        }
    }

    if errors.is_empty() && must_build_errors.is_empty() {
        eprintln!(
            "check-roadmap-status: ok ({compared} crates checked, ready/must-build coherence verified)"
        );
        Ok(())
    } else {
        if !errors.is_empty() {
            eprintln!("roadmap/scope status mismatches:");
            for err in &errors {
                eprintln!("{err}");
            }
        }
        if !must_build_errors.is_empty() {
            eprintln!("ready crates with pending \"Must build before ready\" items:");
            for err in &must_build_errors {
                eprintln!("{err}");
            }
        }
        Err(format!(
            "{} roadmap-status mismatch(es) + {} ready/must-build coherence violation(s)",
            errors.len(),
            must_build_errors.len()
        ))
    }
}

/// Pending "Must build before ready" bullets for a `ready` crate, or empty.
///
/// Enforces the scope-and-completeness coherence rule: once a crate's
/// `Status:` is `ready`, its "### Must build before ready" section must be
/// absent or contain only a "(None outstanding)" sentinel -- no pending
/// `- ` bullets. Returns the (truncated) offending bullet texts so the gate
/// can name them. Non-`ready` crates never trip this (the section is
/// expected to list real work). The sentinel guard lets a ready crate keep
/// descriptive "shipped" prose under the heading as long as it affirms
/// nothing is outstanding.
fn pending_must_build_bullets(content: &str, raw_status: &str) -> Vec<String> {
    if !raw_status
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("ready")
    {
        return Vec::new();
    }
    // A must-build section is introduced either by the `### Must build before
    // ready` H3 heading OR by a labeled bold subsection whose label carries the
    // marker phrase ("must build before ready" / "must land before ready",
    // e.g. "**In-domain, not yet implemented (must land before ready):**").
    // Keying on the H3 heading alone let erly-erldist evade this gate by
    // parking pending items under a bold subsection -- see
    // docs/process/periodic-audit.md and the enforcement-gate blind-spot note.
    let is_section_header = |t: &str| -> bool {
        let lower = t.to_ascii_lowercase();
        if t.starts_with("### ") && lower.contains("must build before ready") {
            return true;
        }
        t.starts_with("**")
            && t.trim_end().ends_with(":**")
            && (lower.contains("must build before ready")
                || lower.contains("must land before ready"))
    };
    let mut in_section = false;
    let mut bullets: Vec<String> = Vec::new();
    let mut has_none_sentinel = false;
    for line in content.lines() {
        let t = line.trim_start();
        if is_section_header(t) {
            in_section = true;
            continue;
        }
        // A section ends at the next heading or the next bold subsection label.
        if in_section && (t.starts_with("## ") || t.starts_with("### ") || t.starts_with("**")) {
            break;
        }
        if in_section {
            let lower = t.to_ascii_lowercase();
            if lower.contains("none outstanding") || lower.contains("(none") {
                has_none_sentinel = true;
            }
            if let Some(rest) = t.strip_prefix("- ") {
                bullets.push(rest.trim().chars().take(60).collect::<String>());
            }
        }
    }
    if has_none_sentinel {
        Vec::new()
    } else {
        bullets
    }
}

/// Normalise a scope-doc `Status:` value (plus optional `Release:`) into
/// the roadmap table format for comparison.
///
/// The roadmap table uses these status strings:
/// - `ready (v0.1)` for shipped standalone crates
/// - `ready (v0.1, ADR 0017 pair)` for ADR-0017 pair rows
/// - `anticipated`, `candidate`, `declined` for unshipped entries
fn normalise_scope_status(status: &str, release: Option<&str>, is_pair: bool) -> String {
    let ver = release.unwrap_or("").trim();
    match status {
        "ready" => {
            if ver.is_empty() {
                "ready".to_string()
            } else if is_pair {
                format!("ready ({}, ADR 0017 pair)", ver)
            } else {
                format!("ready ({})", ver)
            }
        }
        s if s.starts_with("ready (v") => {
            // Legacy inline form already in roadmap format.
            s.to_string()
        }
        "ready (ADR 0017 pair)" => {
            // sans-io crates that declare themselves as ADR 0017 pair members.
            format!("ready ({}, ADR 0017 pair)", ver)
        }
        "ready (post-ADR-0017 split; sans-io codec)" => {
            // Post-split sans-io codec -- same roadmap row as its -live sibling.
            format!("ready ({}, ADR 0017 pair)", ver)
        }
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// check-conflict-markers
// ---------------------------------------------------------------------------

/// The three merge-conflict marker prefixes, built rather than written.
///
/// Spelling them as literals would make this file its own first hit. Each
/// is seven characters, which is what git emits at column 0.
fn conflict_marker_prefixes() -> [String; 3] {
    ["<", "|", ">"].map(|c| c.repeat(7))
}

/// Reject committed merge-conflict markers anywhere under `docs/` or
/// `crates/`.
///
/// A diff3-style conflict in `docs/upstream-footguns.md` was resolved with
/// a pattern written for two-way markers, so the `|||||||` section fell
/// inside what the pattern treated as the `HEAD` side and all four marker
/// lines survived into a commit on `main`. Nothing caught it: the scope-doc
/// stages read `docs/crates/` and nothing at all greps for markers. Both
/// the corruption and the stale SHA the marker text embedded -- which
/// `AGENTS.md` forbids in a durable doc for exactly the reason that bit
/// here -- were review's problem alone.
///
/// `=======` is deliberately not checked. It is a markdown heading
/// underline and an ASCII rule, and the other three are unambiguous enough
/// to catch every real conflict on their own; adding it would buy nothing
/// and cost a false-positive class.
///
/// Files that are not valid UTF-8 are skipped: fixture corpora under
/// `crates/*/tests/` carry `.beam` and other binaries, and a byte sequence
/// inside one is not a conflict marker.
fn cmd_check_conflict_markers() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = Path::new(metadata.workspace_root.as_str()).to_path_buf();
    let prefixes = conflict_marker_prefixes();
    let mut hits: Vec<String> = Vec::new();
    let mut scanned = 0usize;

    for top in ["docs", "crates"] {
        let dir = root.join(top);
        if !dir.is_dir() {
            continue;
        }
        let mut stack = vec![dir];
        while let Some(current) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                // `target/` holds build output, and a vendored `.git` inside
                // a fixture project holds packed objects; neither is source.
                if name == "target" || name == ".git" {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                scanned += 1;
                for (n, line) in text.lines().enumerate() {
                    if prefixes.iter().any(|p| line.starts_with(p.as_str())) {
                        let shown = path.strip_prefix(&root).unwrap_or(&path);
                        hits.push(format!("  {}:{}: {line}", shown.display(), n + 1));
                    }
                }
            }
        }
    }

    if hits.is_empty() {
        eprintln!("check-conflict-markers: ok ({scanned} text files scanned)");
        return Ok(());
    }
    Err(format!(
        "check-conflict-markers: {} committed merge-conflict marker line(s):\n{}\n  \
         Resolve the conflict by hand. A three-way (diff3) conflict has four \
         marker lines, not three, and a pattern written for the two-way form \
         leaves the `|||||||` section behind.",
        hits.len(),
        hits.join("\n")
    ))
}

// ---------------------------------------------------------------------------
// check-deferrals
// ---------------------------------------------------------------------------

/// Reject deferred scope-doc entries that lack a real engineering reason.
///
/// For each `docs/crates/*.md` file: find the `### Deferred (with engineering
/// reason)` section, parse every `- **...` bullet entry, and reject any entry
/// that either:
/// a) Relies solely on an anti-pattern non-reason without an accompanying
///    engineering-reason marker (`*Engineering reason:*` or `Engineering reason:`),
///    OR
/// b) Contains no engineering-reason marker at all and is not a trivially
///    self-explanatory structural deferral.
///
/// Escape hatch: append `<!-- allowed-no-caller -->` to an entry that is
/// genuinely speculative ergonomics (serde convenience, a Display impl) and
/// legitimately carries "no caller yet" without a concrete blocker.
///
/// Anti-pattern phrases that count as non-reasons:
/// - "no internal erly crate consumes" / "no erly caller"
/// - "we will get to it" / "get to it later" / "later phase"
/// - "api shape is uncertain" / "we need a caller to anchor"
/// - "niche; v0" / "niche, v0" (bare niche without real reason)
/// - "we will refine later" / "will refine later"
///
/// "no caller yet" is treated as an anti-pattern when the entry also lacks
/// an engineering-reason marker AND does not carry the `<!-- allowed-no-caller -->`
/// escape hatch.
fn cmd_check_deferrals() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = Path::new(metadata.workspace_root.as_str());
    let scope_docs_dir = root.join("docs/crates");

    let mut violations: Vec<String> = Vec::new();
    let mut checked_files = 0usize;
    let mut checked_entries = 0usize;

    let mut entries: Vec<_> = std::fs::read_dir(&scope_docs_dir)
        .map_err(|e| format!("cannot read {}: {e}", scope_docs_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x == "md")
                .unwrap_or(false)
        })
        .collect();
    entries.sort_by_key(|e| e.path());

    for entry in entries {
        let path = entry.path();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let crate_name = file_name.trim_end_matches(".md");
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;

        let deferred_entries = extract_deferred_entries(&content);
        if deferred_entries.is_empty() {
            continue;
        }
        checked_files += 1;

        for entry_text in &deferred_entries {
            checked_entries += 1;
            if let Some(reason) = deferral_violation(entry_text) {
                // Excerpt the bold title for a readable error message.
                let title = extract_bold_title(entry_text);
                violations.push(format!("  {crate_name}: \"{title}\" -- {reason}"));
            }
        }
    }

    if violations.is_empty() {
        eprintln!(
            "check-deferrals: ok ({checked_files} scope docs, {checked_entries} deferred entries validated)"
        );
        Ok(())
    } else {
        eprintln!(
            "check-deferrals: {} violation(s) found (scope-and-completeness.md deferral bar):",
            violations.len()
        );
        for v in &violations {
            eprintln!("{v}");
        }
        Err(format!(
            "{} deferral-costume violation(s) -- deferred entries must carry a concrete \
             engineering reason (*Engineering reason:* marker); see \
             docs/stewardship/scope-and-completeness.md",
            violations.len()
        ))
    }
}

// ---------------------------------------------------------------------------
// check-badrpc-discipline
// ---------------------------------------------------------------------------
//
// Three passes over every workspace crate that depends on `erly-rpc`:
//
// Pass 1 (decoding.rs public decoders):
//   Walks every `src/decoding.rs` and checks every `pub fn` whose name
//   matches the decoder naming conventions: `parse_*`, `decode_*`,
//   `check_*_reply`, `expect_*`, `unwrap_*`, `extract_*_reply`.  Each
//   such function body must reach `is_badrpc(`, `check_badrpc(`, or
//   `take_badrpc_reason(` directly or via a same-file helper (transitive).
//
// Pass 2 (all src/*.rs inline RPC matchers):
//   -live crates have no `src/decoding.rs`; their reply handling lives in
//   various src files (client.rs, session.rs, cluster.rs, form_patch.rs, ...).
//   For every function (pub or private) in those files that:
//     a) issues an RPC (`run_rpc(` / `drive_pending(`), AND
//     b) does its own term matching in the same body (`match ` keyword),
//   the function must reach `is_badrpc(`, `check_badrpc(`, or
//   `take_badrpc_reason(` (direct or via same-file helper).
//
// Pass 3 = Pass 1 with broadened name patterns (already captured above).
//
// Exemption annotation:
//   A function immediately preceded by a `// erly-no-badrpc-check: <reason>`
//   comment line is excluded from both passes.  The reason text is free-form;
//   the gate only requires its presence.  This lets genuine legitimate
//   exemptions (e.g. a helper called only from an already-checked site) stay
//   loud and visible rather than silently weakening the gate.
//
// Heuristic limits:
//   The body extraction uses balanced-brace counting that respects line
//   comments (`//`) but not block comments or string literals containing
//   braces.  False negatives (the check finds a call across a sloppy brace
//   count) are acceptable; the dominant failure mode -- a decoder added with
//   NO badrpc call at all -- is caught by the simplest scan.

/// Collect all `*.rs` files under `src_dir` recursively.
///
/// Returns paths in an unspecified order; callers sort before processing so
/// output is deterministic. Non-existent directories return an empty vec.
fn collect_src_rs_files(src_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(src_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(collect_src_rs_files(&path));
        } else if path.extension().map(|e| e == "rs").unwrap_or(false) {
            out.push(path);
        }
    }
    out
}

/// Blank out `#[cfg(test)] mod ... { ... }` blocks in a source file so the
/// badrpc gate ignores functions inside them.
///
/// Test helper functions may call `run_rpc` / `drive_pending` against mock
/// adapters without an `is_badrpc` guard, and that is legitimate.  The block
/// content is replaced with spaces (newlines preserved so line structure
/// remains intact for any position-based secondary analysis).
///
/// Detects the block by searching for `#[cfg(test)]` immediately followed
/// (possibly after whitespace) by `mod `. Handles nested braces.
fn strip_cfg_test_mods(src: &str) -> String {
    // Collect the byte ranges to blank: Vec<(start, end)> in original coords.
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut blank_ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < len {
        let Some(rel) = src[i..].find("#[cfg(test)]") else {
            break;
        };
        let tag_start = i + rel;
        let tag_end = tag_start + "#[cfg(test)]".len();
        // Require `mod ` after optional whitespace.
        let trimmed = src[tag_end..].trim_start();
        if !trimmed.starts_with("mod ") {
            i = tag_end;
            continue;
        }
        // Find the opening `{` for this mod block (scan from tag_end).
        let Some(brace_rel) = src[tag_end..].find('{') else {
            break;
        };
        let brace_open = tag_end + brace_rel;
        // Balanced-brace scan over the original bytes.
        let mut depth = 0i32;
        let mut j = brace_open;
        let mut brace_close: Option<usize> = None;
        let mut in_line_comment = false;
        while j < len {
            let b = bytes[j];
            if in_line_comment {
                if b == b'\n' {
                    in_line_comment = false;
                }
                j += 1;
                continue;
            }
            if b == b'/' && j + 1 < len && bytes[j + 1] == b'/' {
                in_line_comment = true;
                j += 2;
                continue;
            }
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    brace_close = Some(j + 1);
                    break;
                }
            }
            j += 1;
        }
        if let Some(close_pos) = brace_close {
            blank_ranges.push((tag_start, close_pos));
            i = close_pos;
        } else {
            i = tag_end;
        }
    }
    if blank_ranges.is_empty() {
        return src.to_string();
    }
    // Build output: copy src, blanking the collected ranges.
    let mut out = String::with_capacity(src.len());
    let mut pos = 0usize;
    for (start, end) in blank_ranges {
        out.push_str(&src[pos..start]);
        for c in src[start..end].chars() {
            out.push(if c == '\n' { '\n' } else { ' ' });
        }
        pos = end;
    }
    out.push_str(&src[pos..]);
    out
}

fn cmd_check_badrpc_discipline() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = Path::new(metadata.workspace_root.as_str());
    let crates_dir = root.join("crates");

    let mut violations: Vec<String> = Vec::new();
    let mut checked_decoding_files = 0usize;
    let mut checked_decoders = 0usize;
    let mut checked_rpc_files = 0usize;
    let mut checked_rpc_fns = 0usize;

    let mut entries: Vec<_> = std::fs::read_dir(&crates_dir)
        .map_err(|e| format!("cannot read {}: {e}", crates_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|ft| ft.is_dir()).unwrap_or(false))
        .collect();
    entries.sort_by_key(|e| e.path());

    for entry in entries {
        let crate_dir = entry.path();
        let crate_name = match crate_dir.file_name().and_then(|n| n.to_str()) {
            Some(n) if n.starts_with("erly-") => n.to_string(),
            _ => continue,
        };
        let cargo_toml_path = crate_dir.join("Cargo.toml");
        if !cargo_toml_path.exists() {
            continue;
        }
        let cargo_toml = match std::fs::read_to_string(&cargo_toml_path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if !cargo_toml_declares_erly_rpc(&cargo_toml) {
            continue;
        }

        // ----- Pass 1: decoding.rs public decoders -----
        let decoding_path = crate_dir.join("src/decoding.rs");
        if decoding_path.exists() {
            let decoding_src = std::fs::read_to_string(&decoding_path)
                .map_err(|e| format!("cannot read {}: {e}", decoding_path.display()))?;
            checked_decoding_files += 1;
            // Build a map of ALL fn bodies in the file (pub and private) so a
            // public decoder that delegates to a helper -- the erly-sys
            // `parse_suspend_reply -> parse_bare_ok_reply` shape -- counts as
            // compliant when the helper carries the badrpc check.
            let all_bodies = all_fn_bodies(&decoding_src);
            for (fn_name, body) in public_decoder_bodies(&decoding_src) {
                checked_decoders += 1;
                match body_invokes_badrpc_transitively(&body, &all_bodies, &mut Vec::new()) {
                    BadrpcCheck::Present => {}
                    BadrpcCheck::Missing => violations.push(format!(
                        "  {crate_name}::decoding::{fn_name} -- no badrpc guard \
                         call reachable from body (direct or via local helper); remote crashes \
                         will surface as UnexpectedReply instead of BadRpc"
                    )),
                    BadrpcCheck::OrderingViolation => violations.push(format!(
                        "  {crate_name}::decoding::{fn_name} -- ordering violation: \
                         badrpc guard appears after the first `match` in the \
                         body; the badrpc guard must precede the success-shape match"
                    )),
                }
            }
        }

        // ----- Pass 2: all src/*.rs inline RPC matchers -----
        // Walk the src/ directory recursively. Scanning only client.rs and
        // session.rs was the original heuristic; cluster.rs and other files
        // outside the canonical names can carry the same pattern.
        let src_dir = crate_dir.join("src");
        let mut src_files = collect_src_rs_files(&src_dir);
        src_files.sort();
        for rpc_path in src_files {
            let file_stem = rpc_path.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
            let rpc_src = std::fs::read_to_string(&rpc_path)
                .map_err(|e| format!("cannot read {}: {e}", rpc_path.display()))?;
            // Strip #[cfg(test)] mod blocks before analysis: test code may
            // legitimately use run_rpc / drive_pending without is_badrpc (mock
            // setups, compile-only fixture helpers, etc.).
            let rpc_src = strip_cfg_test_mods(&rpc_src);
            checked_rpc_files += 1;
            let all_bodies = all_fn_bodies(&rpc_src);
            for (fn_name, body) in rpc_issuer_bodies(&rpc_src) {
                checked_rpc_fns += 1;
                // Only flag functions that do their own inline term matching
                // (indicated by a `match ` in the body).  Functions that just
                // call `run_rpc()` and pass the raw reply to a cross-crate
                // decoder are covered by Pass 1 on the decoder's decoding.rs.
                if !body.contains("match ") {
                    continue;
                }
                match body_invokes_badrpc_transitively(&body, &all_bodies, &mut Vec::new()) {
                    BadrpcCheck::Present => {}
                    BadrpcCheck::Missing => violations.push(format!(
                        "  {crate_name}::{file_stem}::{fn_name} -- issues RPC and does inline \
                         match but no badrpc guard is reachable; remote crashes will \
                         surface as UnexpectedReply instead of BadRpc"
                    )),
                    BadrpcCheck::OrderingViolation => violations.push(format!(
                        "  {crate_name}::{file_stem}::{fn_name} -- ordering violation: \
                         badrpc guard appears after the first `match` in the \
                         body; the badrpc guard must precede the success-shape match"
                    )),
                }
            }
        }
    }

    if violations.is_empty() {
        eprintln!(
            "check-badrpc-discipline: ok ({checked_decoding_files} decoding.rs files, \
             {checked_decoders} public decoders; {checked_rpc_files} src/*.rs files, \
             {checked_rpc_fns} RPC-issuing functions verified)"
        );
        Ok(())
    } else {
        eprintln!(
            "check-badrpc-discipline: {} violation(s) found:",
            violations.len()
        );
        for v in &violations {
            eprintln!("{v}");
        }
        Err(format!(
            "{} badrpc-discipline violation(s) -- every reply decoder / inline RPC matcher must \
             guard badrpc replies before pattern-matching the success shape; see \
             AGENTS.md \"Skipping `is_badrpc` detection in a new live-node BIF codec crate\"",
            violations.len()
        ))
    }
}

/// Crude `Cargo.toml` scan for a `erly-rpc` dependency (any path or
/// version form). Strict enough for the workspace's actual conventions
/// (`erly-rpc = { path = "../erly-rpc" }`); intentionally not a TOML
/// parser, because pulling in `toml` for one boolean check is excess
/// machinery for a check that itself is one line of grep semantics.
fn cargo_toml_declares_erly_rpc(content: &str) -> bool {
    for line in content.lines() {
        let trimmed = line.trim_start();
        // Skip commented-out deps.
        if trimmed.starts_with('#') {
            continue;
        }
        // Match `erly-rpc = ...` (with or without surrounding whitespace).
        if trimmed.starts_with("erly-rpc ") || trimmed.starts_with("erly-rpc=") {
            return true;
        }
    }
    false
}

/// Return `true` if `fn_name` matches the decoder naming conventions checked
/// by Pass 1:
///   - `parse_*`
///   - `decode_*`
///   - `check_*_reply`
///   - `expect_*`
///   - `unwrap_*`
///   - `extract_*_reply`
fn is_decoder_name(fn_name: &str) -> bool {
    fn_name.starts_with("parse_")
        || fn_name.starts_with("decode_")
        || (fn_name.starts_with("check_") && fn_name.ends_with("_reply"))
        || fn_name.starts_with("expect_")
        || fn_name.starts_with("unwrap_")
        || (fn_name.starts_with("extract_") && fn_name.ends_with("_reply"))
}

/// Return `(fn_name, body)` tuples for every `pub fn` in a `decoding.rs`
/// source file whose name matches [`is_decoder_name`].
///
/// `body` is the substring between the first `{` after the signature and
/// the matching `}`, found via balanced-brace counting that respects line
/// comments (`//`) but NOT block comments or string literals containing
/// braces. In a real `decoding.rs` file the brace shape is predictable;
/// the dominant failure mode this checker prevents -- a decoder declared
/// without any badrpc call at all -- does not depend on exact body
/// extraction.
///
/// Functions annotated with `// erly-no-badrpc-check:` on the immediately
/// preceding non-blank line are excluded from the output.
fn public_decoder_bodies(src: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut i = 0usize;
    let bytes = src.as_bytes();
    while i < bytes.len() {
        // Find next `pub fn ` at column 0 (or after whitespace).
        let Some(rel) = src[i..].find("pub fn ") else {
            break;
        };
        let start = i + rel;
        // Require start-of-line (allow leading whitespace).
        let line_start = src[..start].rfind('\n').map(|p| p + 1).unwrap_or(0);
        let prefix = &src[line_start..start];
        if !prefix.chars().all(|c| c == ' ' || c == '\t') {
            i = start + 7;
            continue;
        }
        // Parse the function name after `pub fn `.
        let name_start = start + "pub fn ".len();
        let name_end = src[name_start..]
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map(|p| name_start + p)
            .unwrap_or(src.len());
        let fn_name = src[name_start..name_end].to_string();
        if !is_decoder_name(&fn_name) {
            i = name_end;
            continue;
        }
        // Check for exemption annotation on the immediately preceding
        // non-blank line.
        if preceding_line_exempts(src, line_start) {
            i = name_end;
            continue;
        }
        // Find the opening `{` of the body, after the signature's `)` /
        // `-> ReturnType` / optional `where` clause.
        let Some(brace_rel) = src[name_end..].find('{') else {
            break;
        };
        let body_open = name_end + brace_rel;
        // Balanced-brace scan for the matching `}`. Strip `//` line
        // comments so they cannot mis-balance braces in commented-out
        // examples.
        let body = match extract_fn_body(src, bytes, body_open) {
            Some((body, body_close)) => {
                i = body_close;
                body
            }
            None => {
                // Unbalanced or unterminated; skip this candidate to avoid
                // false positives from a truncated file.
                i = body_open + 1;
                continue;
            }
        };
        out.push((fn_name, body));
    }
    out
}

/// Return `(fn_name, body)` tuples for every function (pub or private) in
/// `src` that calls `run_rpc(` or `drive_pending(`.
///
/// Used by Pass 2 to scan `client.rs` / `session.rs` for inline RPC
/// matchers that must carry a badrpc guard.
///
/// Functions annotated with `// erly-no-badrpc-check:` on the immediately
/// preceding non-blank line are excluded from the output.
fn rpc_issuer_bodies(src: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Find next `fn ` token (any visibility).
        let Some(rel) = src[i..].find("fn ") else {
            break;
        };
        let start = i + rel;
        // Confirm `fn ` is a real keyword: the byte before must be
        // whitespace or start-of-file.
        if start > 0 {
            let prev = bytes[start - 1];
            if !(prev == b' ' || prev == b'\t' || prev == b'\n') {
                i = start + 3;
                continue;
            }
        }
        let name_start = start + 3;
        let name_end = src[name_start..]
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map(|p| name_start + p)
            .unwrap_or(src.len());
        if name_end <= name_start {
            i = start + 3;
            continue;
        }
        let fn_name = src[name_start..name_end].to_string();
        // Locate the opening brace; skip forward declarations (`fn foo();`).
        let mut probe = name_end;
        let mut body_open: Option<usize> = None;
        while probe < bytes.len() {
            let b = bytes[probe];
            if b == b';' {
                break;
            }
            if b == b'{' {
                body_open = Some(probe);
                break;
            }
            probe += 1;
        }
        let Some(body_open) = body_open else {
            i = name_end;
            continue;
        };
        let (body, body_close) = match extract_fn_body(src, bytes, body_open) {
            Some(r) => r,
            None => {
                i = body_open + 1;
                continue;
            }
        };
        i = body_close;
        // Only keep functions that issue RPCs.
        if !body.contains("run_rpc(") && !body.contains("drive_pending(") {
            continue;
        }
        // Check for exemption annotation.
        let line_start = src[..start].rfind('\n').map(|p| p + 1).unwrap_or(0);
        if preceding_line_exempts(src, line_start) {
            continue;
        }
        out.push((fn_name, body));
    }
    out
}

/// Shared balanced-brace body extractor.
///
/// Given `body_open` (the byte offset of the opening `{`), scans forward
/// using balanced-brace counting that respects `//` line comments.  Returns
/// `Some((body_str, body_close_offset))` on success, `None` on unbalanced
/// input.
fn extract_fn_body(src: &str, bytes: &[u8], body_open: usize) -> Option<(String, usize)> {
    let mut depth = 0i32;
    let mut j = body_open;
    let mut body_close = body_open;
    let mut in_line_comment = false;
    while j < bytes.len() {
        let b = bytes[j];
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            j += 1;
            continue;
        }
        if b == b'/' && j + 1 < bytes.len() && bytes[j + 1] == b'/' {
            in_line_comment = true;
            j += 2;
            continue;
        }
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                body_close = j + 1;
                break;
            }
        }
        j += 1;
    }
    if depth == 0 && body_close > body_open {
        Some((src[body_open..body_close].to_string(), body_close))
    } else {
        None
    }
}

/// Return `true` when the contiguous comment block immediately preceding the
/// line at `line_start` contains a `// erly-no-badrpc-check:` annotation.
///
/// "Contiguous comment block" = the unbroken run of `//`-comment lines
/// (with blank lines allowed between them) that precedes the function
/// declaration.  The scan stops as soon as a non-blank, non-comment line is
/// found -- that line belongs to the previous code or a different block of
/// prose, not to this function.
///
/// This means a multi-line annotation comment is accepted regardless of
/// which line in the block carries the `erly-no-badrpc-check:` marker,
/// as long as no non-comment, non-blank line intervenes between the marker
/// and the `fn`.
fn preceding_line_exempts(src: &str, line_start: usize) -> bool {
    if line_start == 0 {
        return false;
    }
    let before = &src[..line_start];
    for line in before.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // If we reach a non-comment line the comment block is over; stop.
        if !trimmed.starts_with("//") {
            return false;
        }
        if trimmed.contains("erly-no-badrpc-check:") {
            return true;
        }
    }
    false
}

/// Return `(fn_name, body)` tuples for EVERY `fn` declaration in `src`
/// (public and private). Used by the transitive-call check so that a
/// public decoder which delegates to a same-file helper resolves to the
/// helper's body for the badrpc-presence test.
fn all_fn_bodies(src: &str) -> std::collections::HashMap<String, String> {
    let mut out: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Find next `fn ` token. Allow it to be preceded by `pub `,
        // `pub(crate) `, `pub(super) `, or to start at column 0.
        let Some(rel) = src[i..].find("fn ") else {
            break;
        };
        let start = i + rel;
        // Confirm `fn ` is a real keyword (not part of an identifier like
        // `myfn `): require the byte before `fn` to be whitespace or
        // start-of-file.
        if start > 0 {
            let prev = bytes[start - 1];
            if !(prev == b' ' || prev == b'\t' || prev == b'\n') {
                i = start + 3;
                continue;
            }
        }
        let name_start = start + 3;
        let name_end = src[name_start..]
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map(|p| name_start + p)
            .unwrap_or(src.len());
        if name_end <= name_start {
            i = start + 3;
            continue;
        }
        let fn_name = src[name_start..name_end].to_string();
        // Find the function body if any. Some `fn` references are forward
        // declarations or in trait impls without `{` (e.g. `fn foo() ->
        // i32;` in a trait). Locate the next `{` and skip if we hit a `;`
        // first.
        let mut probe = name_end;
        let mut body_open: Option<usize> = None;
        while probe < bytes.len() {
            let b = bytes[probe];
            if b == b';' {
                break;
            }
            if b == b'{' {
                body_open = Some(probe);
                break;
            }
            probe += 1;
        }
        let Some(body_open) = body_open else {
            i = name_end;
            continue;
        };
        match extract_fn_body(src, bytes, body_open) {
            Some((body, body_close)) => {
                // Last-write-wins on collisions (rare; typically only happens
                // for inner test mods which we don't care about here).
                out.insert(fn_name, body);
                i = body_close;
            }
            None => {
                i = body_open + 1;
            }
        }
    }
    out
}

/// Outcome of the badrpc discipline check on a function body.
#[derive(Debug, PartialEq)]
enum BadrpcCheck {
    /// A recognized badrpc guard is reachable and appears before any `match `
    /// in the body that directly contains it.
    Present,
    /// No recognized badrpc guard is reachable from this body.
    Missing,
    /// A recognized badrpc guard is present in a directly-reached body, but it
    /// appears after the first `match ` in that body.
    OrderingViolation,
}

fn badrpc_guard_position(body: &str) -> Option<usize> {
    ["is_badrpc(", "check_badrpc(", "take_badrpc_reason("]
        .into_iter()
        .filter_map(|guard| body.find(guard))
        .min()
}

/// Return `true` if the first recognized badrpc guard in `body` appears
/// strictly before the first `match ` occurrence, or if there is no `match `
/// at all. Returns `false` when the guard follows the match.
fn badrpc_precedes_match(body: &str) -> bool {
    let badrpc_pos = badrpc_guard_position(body);
    match (badrpc_pos, body.find("match ")) {
        (Some(badrpc), Some(first_match)) => badrpc < first_match,
        // No match keyword -- ordering is vacuously satisfied.
        (Some(_), None) => true,
        // No badrpc -- caller should not reach this; treat as not satisfied.
        (None, _) => false,
    }
}

/// Does `body` reach a recognized badrpc guard either directly or via a
/// same-file helper call?
///
/// Also enforces ordering: when the badrpc call is in the body that directly
/// contains it, it must appear before any `match ` in that body.
///
/// Recursion depth is bounded by `seen` (cycle-break + small budget).
fn body_invokes_badrpc_transitively(
    body: &str,
    all_bodies: &std::collections::HashMap<String, String>,
    seen: &mut Vec<String>,
) -> BadrpcCheck {
    if badrpc_guard_position(body).is_some() {
        if badrpc_precedes_match(body) {
            return BadrpcCheck::Present;
        } else {
            return BadrpcCheck::OrderingViolation;
        }
    }
    // Cap recursion depth at 5 -- generous given that real delegation
    // chains are one or two hops.
    if seen.len() > 5 {
        return BadrpcCheck::Missing;
    }
    // For each locally-defined fn, check if the body invokes it as
    // `name(` somewhere. If so, recurse into the helper's body.
    for (fn_name, fn_body) in all_bodies {
        if seen.contains(fn_name) {
            continue;
        }
        let needle = format!("{fn_name}(");
        if body.contains(&needle) {
            seen.push(fn_name.clone());
            let result = body_invokes_badrpc_transitively(fn_body, all_bodies, seen);
            seen.pop();
            if result != BadrpcCheck::Missing {
                return result;
            }
        }
    }
    BadrpcCheck::Missing
}

#[cfg(test)]
mod badrpc_discipline_tests {
    use super::{
        BadrpcCheck, all_fn_bodies, badrpc_precedes_match, body_invokes_badrpc_transitively,
        cargo_toml_declares_erly_rpc, is_decoder_name, preceding_line_exempts,
        public_decoder_bodies, rpc_issuer_bodies, strip_cfg_test_mods,
    };

    #[test]
    fn cargo_toml_detects_path_dep() {
        let toml = r#"
[package]
name = "erly-foo"

[dependencies]
erly-rpc = { path = "../erly-rpc" }
"#;
        assert!(cargo_toml_declares_erly_rpc(toml));
    }

    #[test]
    fn cargo_toml_detects_version_dep() {
        let toml = "erly-rpc = \"0.0.1\"";
        assert!(cargo_toml_declares_erly_rpc(toml));
    }

    #[test]
    fn cargo_toml_ignores_commented_dep() {
        let toml = "# erly-rpc = { path = \"../erly-rpc\" }";
        assert!(!cargo_toml_declares_erly_rpc(toml));
    }

    #[test]
    fn cargo_toml_misses_when_no_dep() {
        let toml = "[dependencies]\nerly-etf = { path = \"../erly-etf\" }";
        assert!(!cargo_toml_declares_erly_rpc(toml));
    }

    #[test]
    fn extracts_pub_decoder_body() {
        let src = r#"
pub fn parse_foo_reply(t: Term) -> Result<(), E> {
    check_badrpc(&t, "module:foo")?;
    Ok(())
}

fn private_helper(t: Term) -> bool {
    // not extracted
    true
}
"#;
        let bodies = public_decoder_bodies(src);
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0].0, "parse_foo_reply");
        assert!(bodies[0].1.contains("check_badrpc"));
    }

    #[test]
    fn skips_non_decoder_pub_fn() {
        let src = "pub fn build_request(args: Args) -> Term {\n    todo!()\n}\n";
        let bodies = public_decoder_bodies(src);
        assert!(bodies.is_empty());
    }

    #[test]
    fn handles_nested_braces_in_body() {
        let src = r#"
pub fn decode_x(t: Term) -> Result<(), E> {
    match t {
        Term::Tuple(elems) => {
            if elems.len() == 2 {
                Ok(())
            } else {
                Err(E::Bad)
            }
        }
        _ => Err(E::Bad),
    }
}
"#;
        let bodies = public_decoder_bodies(src);
        assert_eq!(bodies.len(), 1);
        // Body must end at the function's outer `}`, not at a nested one.
        assert!(bodies[0].1.contains("Err(E::Bad),"));
        assert!(bodies[0].1.ends_with('}'));
    }

    #[test]
    fn flags_decoder_missing_badrpc() {
        let src = r#"
pub fn decode_x(t: Term) -> Result<(), E> {
    match t {
        Term::Atom(_) => Ok(()),
        other => Err(E::Bad),
    }
}
"#;
        let bodies = public_decoder_bodies(src);
        assert_eq!(bodies.len(), 1);
        assert!(!bodies[0].1.contains("is_badrpc("));
        assert!(!bodies[0].1.contains("check_badrpc("));
    }

    #[test]
    fn transitive_check_accepts_delegation_via_helper() {
        // erly-sys shape: parse_suspend_reply delegates to parse_bare_ok_reply
        // which has the actual is_badrpc check.
        let src = r#"
pub fn parse_suspend_reply(t: Term, call: &'static str) -> Result<(), E> {
    parse_bare_ok_reply(t, call)
}

fn parse_bare_ok_reply(t: Term, call: &'static str) -> Result<(), E> {
    if let Some(reason) = is_badrpc(&t) {
        return Err(E::BadRpc { call, reason });
    }
    Ok(())
}
"#;
        let all = all_fn_bodies(src);
        assert!(all.contains_key("parse_suspend_reply"));
        assert!(all.contains_key("parse_bare_ok_reply"));
        let decoders = public_decoder_bodies(src);
        assert_eq!(decoders.len(), 1);
        let (_, body) = &decoders[0];
        assert_eq!(
            body_invokes_badrpc_transitively(body, &all, &mut Vec::new()),
            BadrpcCheck::Present
        );
    }

    #[test]
    fn transitive_check_rejects_decoder_with_no_path() {
        let src = r#"
pub fn parse_x(t: Term) -> Result<(), E> {
    helper(t)
}

fn helper(t: Term) -> Result<(), E> {
    // no badrpc check here either
    Ok(())
}
"#;
        let all = all_fn_bodies(src);
        let decoders = public_decoder_bodies(src);
        assert_eq!(decoders.len(), 1);
        let (_, body) = &decoders[0];
        assert_eq!(
            body_invokes_badrpc_transitively(body, &all, &mut Vec::new()),
            BadrpcCheck::Missing
        );
    }

    #[test]
    fn transitive_check_handles_recursive_helper() {
        // Pathological case: helper calls itself. Must not infinite-loop.
        let src = r#"
pub fn parse_x(t: Term) -> Result<(), E> {
    helper(t)
}

fn helper(t: Term) -> Result<(), E> {
    helper(t)
}
"#;
        let all = all_fn_bodies(src);
        let decoders = public_decoder_bodies(src);
        let (_, body) = &decoders[0];
        // Should terminate; should not find badrpc (because it doesn't
        // exist).
        assert_eq!(
            body_invokes_badrpc_transitively(body, &all, &mut Vec::new()),
            BadrpcCheck::Missing
        );
    }

    // ----- Pass 3: broadened decoder name patterns -----

    #[test]
    fn decoder_name_accepts_parse_and_decode() {
        assert!(is_decoder_name("parse_foo_reply"));
        assert!(is_decoder_name("decode_bar"));
    }

    #[test]
    fn decoder_name_accepts_broadened_patterns() {
        assert!(is_decoder_name("check_status_reply"));
        assert!(is_decoder_name("expect_atom"));
        assert!(is_decoder_name("unwrap_ok"));
        assert!(is_decoder_name("extract_result_reply"));
    }

    #[test]
    fn decoder_name_rejects_non_decoder_names() {
        assert!(!is_decoder_name("build_request"));
        assert!(!is_decoder_name("check_companion_beams")); // no _reply suffix
        assert!(!is_decoder_name("extract_alias")); // no _reply suffix
    }

    #[test]
    fn public_decoder_bodies_accepts_broadened_names() {
        let src = r#"
pub fn check_status_reply(t: Term) -> Result<(), E> {
    is_badrpc(&t);
    Ok(())
}

pub fn extract_ok_reply(t: Term) -> Result<(), E> {
    is_badrpc(&t);
    Ok(())
}

pub fn expect_atom(t: &Term) -> Result<Atom, TermDescription> {
    // no badrpc needed -- shape helper, not a reply decoder
    match t { _ => todo!() }
}
"#;
        let bodies = public_decoder_bodies(src);
        let names: Vec<_> = bodies.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"check_status_reply"));
        assert!(names.contains(&"extract_ok_reply"));
        assert!(names.contains(&"expect_atom"));
    }

    // ----- Exemption annotation -----

    #[test]
    fn annotation_skips_annotated_decoder() {
        let src = r#"
// erly-no-badrpc-check: called only from already-checked entry points
pub fn parse_inner(t: Term) -> Result<(), E> {
    match t { _ => Ok(()) }
}
"#;
        let bodies = public_decoder_bodies(src);
        assert!(bodies.is_empty(), "annotated function should be excluded");
    }

    #[test]
    fn annotation_does_not_skip_non_annotated() {
        let src = r#"
// some other comment
pub fn parse_inner(t: Term) -> Result<(), E> {
    match t { _ => Ok(()) }
}
"#;
        let bodies = public_decoder_bodies(src);
        assert_eq!(bodies.len(), 1);
    }

    #[test]
    fn preceding_line_exempts_detects_annotation() {
        let src = "// erly-no-badrpc-check: reason text\npub fn foo() {}\n";
        // line_start for `pub fn foo()` is at byte 39 (after the first line).
        let line_start = src.find("pub fn").unwrap();
        assert!(preceding_line_exempts(src, line_start));
    }

    #[test]
    fn preceding_line_exempts_ignores_blank_lines() {
        let src = "// erly-no-badrpc-check: reason\n\npub fn foo() {}\n";
        let line_start = src.find("pub fn").unwrap();
        assert!(preceding_line_exempts(src, line_start));
    }

    #[test]
    fn preceding_line_exempts_false_for_unrelated_comment() {
        let src = "// just a doc comment\npub fn foo() {}\n";
        let line_start = src.find("pub fn").unwrap();
        assert!(!preceding_line_exempts(src, line_start));
    }

    #[test]
    fn preceding_line_exempts_multiline_comment_block() {
        // The annotation can appear on any line in the contiguous comment
        // block immediately before the fn, not just the last one.
        let src = concat!(
            "// erly-no-badrpc-check: match is on Result, not Term\n",
            "// Additional explanation on the next line.\n",
            "fn foo() {}\n"
        );
        let line_start = src.find("fn foo").unwrap();
        assert!(preceding_line_exempts(src, line_start));
    }

    #[test]
    fn preceding_line_exempts_stops_at_non_comment() {
        // A non-comment line before the comment block breaks the scan.
        let src = concat!(
            "let x = 1;\n",
            "// erly-no-badrpc-check: reason\n",
            "fn foo() {}\n"
        );
        let line_start = src.find("fn foo").unwrap();
        // The annotation IS in the contiguous comment block.
        assert!(preceding_line_exempts(src, line_start));

        // But if there is a non-comment, non-blank line BETWEEN the
        // annotation and the fn, the block is broken.
        let src2 = concat!(
            "// erly-no-badrpc-check: reason\n",
            "let x = 1;\n",
            "// another comment\n",
            "fn bar() {}\n"
        );
        let line_start2 = src2.find("fn bar").unwrap();
        // Walk backward: "another comment" → not annotation; "let x = 1" →
        // non-comment → stop. Should NOT be exempt.
        assert!(!preceding_line_exempts(src2, line_start2));
    }

    // ----- Pass 2: rpc_issuer_bodies -----

    #[test]
    fn rpc_issuer_bodies_finds_run_rpc_fn() {
        let src = r#"
pub fn query(&mut self) -> Result<(), E> {
    let reply = self.0.run_rpc(encode_call())?;
    match reply {
        Term::Atom(_) => Ok(()),
        _ => Err(E::Bad),
    }
}
"#;
        let bodies = rpc_issuer_bodies(src);
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0].0, "query");
        assert!(bodies[0].1.contains("run_rpc("));
    }

    #[test]
    fn rpc_issuer_bodies_finds_drive_pending_fn() {
        let src = r#"
fn internal(rpc: &mut Rpc) -> Result<(), E> {
    let reply = drive_pending(rpc, id, timeout, "label")?;
    match reply {
        Term::Atom(_) => Ok(()),
        _ => Err(E::Bad),
    }
}
"#;
        let bodies = rpc_issuer_bodies(src);
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0].0, "internal");
    }

    #[test]
    fn rpc_issuer_bodies_skips_non_rpc_fn() {
        let src = r#"
fn helper(t: Term) -> bool {
    match t { Term::Atom(_) => true, _ => false }
}
"#;
        let bodies = rpc_issuer_bodies(src);
        assert!(bodies.is_empty());
    }

    #[test]
    fn rpc_issuer_bodies_skips_annotated_fn() {
        let src = r#"
// erly-no-badrpc-check: called from already-checked site
fn setup(rpc: &mut Rpc) -> Result<(), E> {
    let reply = self.run_rpc(encode())?;
    match reply { _ => Ok(()) }
}
"#;
        let bodies = rpc_issuer_bodies(src);
        assert!(bodies.is_empty(), "annotated function must be excluded");
    }

    #[test]
    fn pass2_flags_inline_match_without_badrpc() {
        let src = r#"
pub fn query(&mut self) -> Result<Atom, E> {
    let reply = self.0.run_rpc(encode_call())?;
    match reply {
        Term::Atom(a) => Ok(a),
        _ => Err(E::Bad),
    }
}
"#;
        let bodies = rpc_issuer_bodies(src);
        assert_eq!(bodies.len(), 1);
        let (_, body) = &bodies[0];
        assert!(body.contains("match "));
        let all = all_fn_bodies(src);
        assert_eq!(
            body_invokes_badrpc_transitively(body, &all, &mut Vec::new()),
            BadrpcCheck::Missing
        );
    }

    #[test]
    fn pass2_accepts_inline_match_with_badrpc() {
        let src = r#"
pub fn query(&mut self) -> Result<Atom, E> {
    let reply = self.0.run_rpc(encode_call())?;
    if let Some(reason) = is_badrpc(&reply) {
        return Err(E::BadRpc { call: "foo", reason: Box::new(reason.clone()) });
    }
    match reply {
        Term::Atom(a) => Ok(a),
        _ => Err(E::Bad),
    }
}
"#;
        let bodies = rpc_issuer_bodies(src);
        assert_eq!(bodies.len(), 1);
        let (_, body) = &bodies[0];
        assert!(body.contains("match "));
        let all = all_fn_bodies(src);
        assert_eq!(
            body_invokes_badrpc_transitively(body, &all, &mut Vec::new()),
            BadrpcCheck::Present
        );
    }

    #[test]
    fn pass2_skips_run_rpc_without_inline_match() {
        // Function calls run_rpc then delegates to a cross-crate decoder
        // (no `match` in own body).  Pass 1 covers the decoder; Pass 2 should
        // not double-flag the client wrapper.
        let src = r#"
pub fn which_applications(&mut self) -> Result<Vec<App>, E> {
    let reply = self.0.run_rpc(encode_which_applications_call())?;
    parse_which_applications_reply(reply, "application:which_applications").map_err(Into::into)
}
"#;
        let bodies = rpc_issuer_bodies(src);
        assert_eq!(bodies.len(), 1);
        let (_, body) = &bodies[0];
        // Body has run_rpc but no `match ` -- delegation-only, Pass 2 skips.
        assert!(!body.contains("match "));
    }

    // ----- Pass 2 broadening: strip_cfg_test_mods + subdir file coverage -----

    #[test]
    fn strip_cfg_test_mods_removes_test_block() {
        // A `#[cfg(test)] mod tests { ... }` containing a drive_pending call
        // should be blanked so the gate ignores it.
        let src = concat!(
            "fn real_fn(rpc: &mut Rpc) -> Result<(), E> {\n",
            "    let reply = drive_pending(rpc, id, t, \"x\")?;\n",
            "    match reply { _ => Ok(()) }\n",
            "}\n",
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    fn test_helper(rpc: &mut Rpc) {\n",
            "        let _ = drive_pending(rpc, id, t, \"x\");\n",
            "        match () { _ => {} }\n",
            "    }\n",
            "}\n",
        );
        let stripped = strip_cfg_test_mods(src);
        // real_fn must survive the strip.
        assert!(stripped.contains("fn real_fn"));
        // The test block content must be blanked (drive_pending call inside
        // mod tests should not appear in the stripped output).
        assert!(
            !stripped.contains("test_helper"),
            "test_helper should be blanked out:\n{stripped}"
        );
        // Newlines preserved: line count must match.
        assert_eq!(
            src.lines().count(),
            stripped.lines().count(),
            "line count must be preserved"
        );
    }

    #[test]
    fn strip_cfg_test_mods_ignores_non_mod_cfg_test() {
        // `#[cfg(test)]` on a struct / fn (not a mod) must be left intact.
        let src = concat!(
            "#[cfg(test)]\n",
            "fn cfg_test_fn() {\n",
            "    let _ = drive_pending();\n",
            "    match () { _ => {} }\n",
            "}\n",
        );
        let stripped = strip_cfg_test_mods(src);
        // The function is NOT inside a `mod tests` block; it should survive.
        assert!(
            stripped.contains("cfg_test_fn"),
            "non-mod #[cfg(test)] item must not be stripped"
        );
    }

    #[test]
    fn strip_cfg_test_mods_leaves_clean_file_unchanged() {
        // A file with no `#[cfg(test)] mod` block is returned as-is.
        let src = "fn foo() -> u32 { 42 }\n";
        let stripped = strip_cfg_test_mods(src);
        assert_eq!(stripped, src);
    }

    // ----- Ordering check: badrpc_precedes_match + ordering violation -----

    #[test]
    fn badrpc_precedes_match_accepts_badrpc_before_match() {
        let body = "{ if let Some(r) = is_badrpc(&t) { return Err(r); } match t { _ => Ok(()) } }";
        assert!(badrpc_precedes_match(body));
    }

    #[test]
    fn badrpc_precedes_match_accepts_taken_reason_before_match() {
        let body = "{ if let Some(r) = take_badrpc_reason(&mut t) { return Err(r); } match t { _ => Ok(()) } }";
        assert!(badrpc_precedes_match(body));
    }

    #[test]
    fn badrpc_precedes_match_rejects_badrpc_after_match() {
        let body = "{ match t { _ => Ok(()) } is_badrpc(&t); }";
        assert!(!badrpc_precedes_match(body));
    }

    #[test]
    fn badrpc_precedes_match_accepts_badrpc_without_match() {
        // No match keyword at all -- ordering is vacuously satisfied.
        let body = "{ if let Some(r) = is_badrpc(&t) { return Err(r); } Ok(()) }";
        assert!(badrpc_precedes_match(body));
    }

    #[test]
    fn flags_decoder_with_badrpc_after_match() {
        // Regression test for F-0003: is_badrpc is present but appears AFTER
        // the match -- the gate must flag this as an ordering violation, not
        // accept it as compliant.
        let src = r#"
pub fn parse_foo_reply(t: Term) -> Result<Foo, E> {
    match t {
        Term::Atom(a) => Ok(Foo(a)),
        other => {
            // is_badrpc comes too late -- after the match already ran
            if let Some(reason) = is_badrpc(&other) {
                return Err(E::BadRpc { call: "foo", reason: Box::new(reason.clone()) });
            }
            Err(E::UnexpectedReply { call: "foo", got: TermDescription::from(&other) })
        }
    }
}
"#;
        let all = all_fn_bodies(src);
        let decoders = public_decoder_bodies(src);
        assert_eq!(decoders.len(), 1);
        let (_, body) = &decoders[0];
        assert_eq!(
            body_invokes_badrpc_transitively(body, &all, &mut Vec::new()),
            BadrpcCheck::OrderingViolation,
            "is_badrpc after match must yield OrderingViolation, not Present"
        );
    }

    #[test]
    fn transitive_check_propagates_ordering_violation_from_helper() {
        // If a helper has is_badrpc but it appears after a match in the
        // helper's body, the top-level call should propagate OrderingViolation.
        let src = r#"
pub fn parse_x_reply(t: Term) -> Result<(), E> {
    inner_decode(t)
}

fn inner_decode(t: Term) -> Result<(), E> {
    match t {
        Term::Atom(_) => Ok(()),
        other => {
            if let Some(r) = is_badrpc(&other) {
                return Err(E::BadRpc { call: "x", reason: Box::new(r.clone()) });
            }
            Err(E::Bad)
        }
    }
}
"#;
        let all = all_fn_bodies(src);
        let decoders = public_decoder_bodies(src);
        assert_eq!(decoders.len(), 1);
        let (_, body) = &decoders[0];
        assert_eq!(
            body_invokes_badrpc_transitively(body, &all, &mut Vec::new()),
            BadrpcCheck::OrderingViolation,
        );
    }
}

// ---------------------------------------------------------------------------
// check-anticipated-stub
// ---------------------------------------------------------------------------

/// A non-trivial source file is one where the content signals real
/// implementation work: more than `LINE_THRESHOLD` non-blank, non-comment
/// lines, OR the presence of at least one `pub fn`, `pub struct`, or
/// `pub enum` definition.
///
/// A file that is only module-declaration glue (`pub mod foo;`, `pub use`,
/// crate-level doc comments) stays below the threshold and does not trip
/// the gate.
const ANTICIPATED_STUB_LINE_THRESHOLD: usize = 20;

/// Returns true when the source text looks like real implementation code
/// rather than a thin module-declaration stub.
fn src_file_is_nontrivial(content: &str) -> bool {
    // Quick keyword check: any pub fn / pub struct / pub enum means real code.
    if content.contains("pub fn ")
        || content.contains("pub struct ")
        || content.contains("pub enum ")
    {
        return true;
    }
    // Fallback: count non-blank, non-comment lines.
    let substantive = content
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with("//") && !t.starts_with("/*") && !t.starts_with("*")
        })
        .count();
    substantive > ANTICIPATED_STUB_LINE_THRESHOLD
}

/// Parse the bare status keyword from a scope doc `Status:` line.
///
/// Handles three forms:
/// - `Status: anticipated (...)` (plain)
/// - `**Status:** anticipated (...)` (bold with colon inside markers)
/// - `**Status**: anticipated (...)` (bold with colon outside markers)
fn parse_scope_status(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        // Bold-with-colon-outside form: `**Status**: <value>`
        if let Some(rest) = trimmed.strip_prefix("**Status**:") {
            return Some(rest.trim().to_string());
        }
        // Bold-with-colon-inside form: `**Status:** <value>`
        if let Some(rest) = trimmed.strip_prefix("**Status:**") {
            return Some(rest.trim().to_string());
        }
        // Plain form: `Status: <value>`
        if let Some(rest) = trimmed.strip_prefix("Status:") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

/// Describes a non-trivial src/ file found inside an anticipated crate.
struct NontrivialFile {
    name: String,
    line_count: usize,
}

/// Walk `docs/crates/*.md` and flag any crate that claims
/// `Status: anticipated` but whose `crates/<name>/src/` directory contains
/// non-trivial source files.
///
/// The heuristic: a src/ file is "non-trivial" when it contains `pub fn`,
/// `pub struct`, or `pub enum`, OR when it has more than
/// `ANTICIPATED_STUB_LINE_THRESHOLD` substantive (non-blank, non-comment) lines.
/// A crate with no `crates/<name>/src/` directory at all is a genuine stub --
/// not flagged.
fn cmd_check_anticipated_stub() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = Path::new(metadata.workspace_root.as_str());

    let scope_docs_dir = root.join("docs/crates");
    let crates_dir = root.join("crates");

    let mut entries: Vec<_> = std::fs::read_dir(&scope_docs_dir)
        .map_err(|e| format!("cannot read {}: {e}", scope_docs_dir.display()))?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.path());

    let mut mismatches: Vec<String> = Vec::new();
    let mut checked = 0usize;

    for entry in entries {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !file_name.ends_with(".md") {
            continue;
        }
        let crate_name = file_name.trim_end_matches(".md");
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;

        let Some(status) = parse_scope_status(&content) else {
            continue;
        };
        if !status
            .trim()
            .to_ascii_lowercase()
            .starts_with("anticipated")
        {
            continue;
        }
        checked += 1;

        // The corresponding crate lives at crates/<name>/src/.
        let src_dir = crates_dir.join(crate_name).join("src");
        if !src_dir.is_dir() {
            // No src/ at all -- genuine stub, pass.
            continue;
        }

        // Collect non-trivial files from src/ (non-recursive: we only care
        // about top-level src/*.rs; sub-modules in deeper dirs are also covered
        // by the sibling *.rs files at the top that declare them).
        let mut nontrivial: Vec<NontrivialFile> = Vec::new();
        let src_entries = std::fs::read_dir(&src_dir)
            .map_err(|e| format!("cannot read {}: {e}", src_dir.display()))?;
        let mut rs_files: Vec<PathBuf> = src_entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("rs"))
            .collect();
        rs_files.sort();

        for rs_path in &rs_files {
            let file_content = std::fs::read_to_string(rs_path)
                .map_err(|e| format!("cannot read {}: {e}", rs_path.display()))?;
            if src_file_is_nontrivial(&file_content) {
                let name = rs_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("?")
                    .to_string();
                let line_count = file_content.lines().count();
                nontrivial.push(NontrivialFile { name, line_count });
            }
        }

        if !nontrivial.is_empty() {
            let lib_lines = rs_files
                .iter()
                .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("lib.rs"))
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|c| c.lines().count())
                .unwrap_or(0);

            let file_list: Vec<String> = nontrivial
                .iter()
                .filter(|f| f.name != "lib.rs")
                .map(|f| format!("{} ({} lines)", f.name, f.line_count))
                .collect();

            let lib_summary = if lib_lines > 0 {
                format!("src/lib.rs is {lib_lines} lines; ")
            } else {
                String::new()
            };

            let files_summary = if file_list.is_empty() {
                // lib.rs itself is non-trivial, no siblings
                "non-trivial src/lib.rs".to_string()
            } else {
                format!("non-trivial src/ files: {}", file_list.join(", "))
            };

            mismatches.push(format!(
                "  - {crate_name}\n    {lib_summary}{files_summary}"
            ));
        }
    }

    if mismatches.is_empty() {
        eprintln!(
            "check-anticipated-stub: ok ({checked} anticipated crates checked, all stubs verified)"
        );
        Ok(())
    } else {
        eprintln!("check-anticipated-stub: FAIL\n");
        eprintln!("The following crates claim Status: anticipated but have non-stub src/:\n");
        for m in &mismatches {
            eprintln!("{m}");
        }
        eprintln!();
        eprintln!("Each crate either:");
        eprintln!(
            "  (a) needs an ADR-0005 readiness walk + Status flip (in-progress or ready), or"
        );
        eprintln!(
            "  (b) is genuinely a stub with accidental code under src/ -- in which case the code should be removed"
        );
        Err(format!(
            "check-anticipated-stub: {} crate(s) claim anticipated but have non-stub src/",
            mismatches.len()
        ))
    }
}

// ---------------------------------------------------------------------------
// check-deferrals helpers
// ---------------------------------------------------------------------------

/// Extract all deferred bullet entries from a scope doc's
/// `### Deferred (with engineering reason)` section.
///
/// Each entry is a `- **...` bullet that may span multiple lines (continuation
/// lines are indented or blank). Returns the entry blocks as raw multi-line
/// strings, with leading `- ` stripped from the first line.
fn extract_deferred_entries(content: &str) -> Vec<String> {
    let mut in_deferred = false;
    let mut current_entry: Option<String> = None;
    let mut entries: Vec<String> = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim_start();

        // Detect section start: `### Deferred (with engineering reason)`
        if trimmed.starts_with("### ") && trimmed.to_ascii_lowercase().contains("deferred") {
            in_deferred = true;
            continue;
        }

        if !in_deferred {
            continue;
        }

        // Section ends at the next `##` or `###` heading.
        if trimmed.starts_with("## ") || trimmed.starts_with("### ") {
            if let Some(entry) = current_entry.take() {
                entries.push(entry);
            }
            in_deferred = false;
            continue;
        }

        // New bullet entry: `- **` starts a new top-level entry.
        if trimmed.starts_with("- **") {
            if let Some(entry) = current_entry.take() {
                entries.push(entry);
            }
            // Strip the leading `- ` from the first line.
            let body = trimmed.strip_prefix("- ").unwrap_or(trimmed);
            current_entry = Some(body.to_string());
            continue;
        }

        // Continuation line: append to current entry (if any).
        if let Some(ref mut entry) = current_entry {
            entry.push('\n');
            entry.push_str(trimmed);
        }
    }

    if let Some(entry) = current_entry {
        entries.push(entry);
    }

    entries
}

/// Anti-pattern phrases that constitute deferral costumes when found in a
/// deferred entry without an accompanying engineering-reason marker.
///
/// Tuples are `(phrase_to_match_lowercase, human_label_for_error)`.
///
/// "no caller yet" (and close variants) is handled separately because it
/// is allowed for speculative ergonomics -- see `deferral_violation`.
static HARD_ANTIPATTERNS: &[(&str, &str)] = &[
    (
        "no internal erly crate consumes",
        "polls wrong audience (scope-and-completeness.md: 'no internal erly crate consumes this yet' is not a valid deferral reason)",
    ),
    (
        "no erly caller",
        "polls wrong audience (scope-and-completeness.md: 'no erly caller' is not a valid deferral reason)",
    ),
    (
        "we will get to it",
        "incompleteness, not a deferral (scope-and-completeness.md: 'we will get to it later' is explicitly listed as a non-reason)",
    ),
    (
        "get to it later",
        "incompleteness, not a deferral ('get to it later' has no concrete engineering blocker)",
    ),
    (
        "api shape is uncertain",
        "pre-1.0 shape is cheapest to change; this is the deadlock the toolbox exists to break",
    ),
    (
        "we need a caller to anchor",
        "pre-1.0 shape is cheapest to change; waiting for a caller deadlocks adoption",
    ),
    (
        "we will refine later",
        "incompleteness, not a deferral ('we will refine later' has no concrete engineering blocker)",
    ),
    (
        "will refine later",
        "incompleteness, not a deferral ('will refine later' has no concrete engineering blocker)",
    ),
];

/// Check whether a deferred entry text is a violation.
///
/// Returns `Some(reason_string)` if the entry should be rejected, `None` if
/// it is clean.
///
/// Logic:
/// 1. If the entry has an engineering-reason marker (`*Engineering reason:*`
///    or `Engineering reason:`), hard anti-patterns are still flagged (a
///    reason marker does not excuse a hard-forbidden phrase), but the
///    "no caller yet" soft-anti-pattern is allowed.
/// 2. If the entry has NO engineering-reason marker:
///    a. Any hard anti-pattern phrase triggers a violation.
///    b. "no caller yet" (and close variants) triggers a violation unless
///    the entry carries the `<!-- allowed-no-caller -->` escape hatch.
fn deferral_violation(entry: &str) -> Option<String> {
    // Normalise newlines and runs of whitespace to single spaces so that
    // multi-line entries do not break phrase matching when a key word
    // wraps across a line boundary (e.g. "Engineering\nreason:").
    let normalised: String = entry.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = normalised.to_ascii_lowercase();
    let has_escape_hatch = entry.contains("<!-- allowed-no-caller -->");

    // A "reason marker" is any signal that the entry contains a substantive
    // engineering explanation.  Recognised forms (all case-insensitive):
    //   *Engineering reason:*  Engineering reason:  Engineering reason for deferral:
    //   Deferred because       Deferred from ... because    Deferred:
    //   blocked on             requires a          needs a
    //   not yet in             not yet authored    not yet in the workspace
    //   because the            because a           because no
    //   until ... is           trigger:
    //
    // The bar is intentionally low: if the author wrote a substantive
    // sentence explaining *why*, the marker fires.  What the check catches
    // is entries that skip the explanation entirely (hard anti-patterns,
    // or entries that only say "no caller yet" with nothing else).
    let has_reason_marker = lower.contains("engineering reason")
        || lower.contains("deferred because")
        || lower.contains("deferred from")
        || lower.contains("deferred:")
        || lower.contains("deferred until")
        || lower.contains("blocked on")
        // "requires" covers: "requires a/its/the/that ..." forms.
        || lower.contains("requires ")
        // "needs a/the" -- narrow enough to avoid false matches on "what the user needs".
        || lower.contains("needs a ")
        || lower.contains("needs the ")
        || lower.contains("not yet in")
        || lower.contains("not yet authored")
        || lower.contains("because the ")
        || lower.contains("because a ")
        || lower.contains("because no ")
        || lower.contains("because we ")
        || lower.contains("because its ")
        || lower.contains("because it ")
        || lower.contains("trigger:")
        || lower.contains("unblocks when")
        || lower.contains("lands when")
        || lower.contains("earns its place")
        // "per the deferred-benchmark pattern" / "per adr" / "per stewardship" --
        // legitimate short-hand references to accepted ADRs and stewardship docs.
        || lower.contains("per the deferred")
        || lower.contains("per adr")
        || lower.contains("per the stewardship")
        // "overlaps with" -- used for legitimate cross-crate dep reasons.
        || lower.contains("overlaps with")
        // "out of scope for v0" -- re-classification within the section (explicit cut).
        || lower.contains("out of scope for v0")
        // "same posture as" -- explicit reference to established precedent.
        || lower.contains("same posture as")
        // "lifts later" / "lands later" used for explicit follow-on work.
        || lower.contains("lifts later")
        || lower.contains("per the") && lower.contains("pattern")
        || has_escape_hatch;

    // Check hard anti-pattern phrases (forbidden regardless of reason marker).
    for (phrase, label) in HARD_ANTIPATTERNS {
        if lower.contains(phrase) {
            return Some(format!("hard anti-pattern '{phrase}': {label}"));
        }
    }

    // "no caller yet" and close variants are soft: allowed when a reason
    // marker is present (speculative-ergonomics entries on a complete surface
    // may legitimately say "no caller yet" alongside a real reason) OR when
    // the escape hatch is present.
    let no_consumer_phrases: &[&str] = &[
        "no caller yet",
        "none do yet",
        "no caller needs",
        "no caller has",
        "until a caller surfaces",
        "until a caller needs",
    ];
    if !has_reason_marker {
        for phrase in no_consumer_phrases {
            if lower.contains(phrase) {
                return Some(format!(
                    "soft anti-pattern '{phrase}' without an engineering-reason \
                     explanation or escape hatch (<!-- allowed-no-caller -->); \
                     if this is speculative ergonomics on a complete surface, \
                     add the escape hatch; otherwise state the concrete blocker"
                ));
            }
        }
    }

    // "later phase" / "future release" are soft: they may appear legitimately
    // alongside a real engineering reason that names a future release as the
    // natural landing point.  Flag only when no reason marker is present.
    let future_phrases: &[&str] = &["later phase", "future release"];
    if !has_reason_marker {
        for phrase in future_phrases {
            if lower.contains(phrase) {
                return Some(format!(
                    "soft anti-pattern '{phrase}' without an engineering-reason \
                     explanation; name the concrete blocker, not just the future slot"
                ));
            }
        }
    }

    None
}

/// Extract the bold title from the first line of a deferred entry.
///
/// Entry format: `**Title text.**  rest of line...`
/// Returns the text between the first `**` pair, or a truncated excerpt if
/// the title markers are absent.
fn extract_bold_title(entry: &str) -> String {
    let first_line = entry.lines().next().unwrap_or(entry);
    if let Some(after_open) = first_line.strip_prefix("**")
        && let Some(end) = after_open.find("**")
    {
        return after_open[..end].to_string();
    }
    // Fallback: first 60 chars of the first line.
    first_line.chars().take(60).collect()
}

#[cfg(test)]
mod tests {
    use super::{deferral_violation, extract_deferred_entries, pending_must_build_bullets};

    #[test]
    fn detects_h3_must_build_section() {
        let doc = "Status: ready\n\n### Must build before ready\n\n- item one\n- item two\n";
        let pending = pending_must_build_bullets(doc, "ready (v0.1)");
        assert_eq!(pending.len(), 2);
    }

    #[test]
    fn detects_bold_marker_subsection() {
        // The form erly-erldist used to evade the H3-keyed gate: a labeled
        // bold subsection carrying the marker phrase.
        let doc = "Status: ready\n\n\
                   **In-domain, not yet implemented (must land before ready):**\n\n\
                   - dynamic node names\n- the ALTACT_SIG_SEND op\n\n\
                   ## Scope\n";
        let pending = pending_must_build_bullets(doc, "ready (v0.1)");
        assert_eq!(
            pending.len(),
            2,
            "the bold marker-phrase subsection must be caught, got {pending:?}"
        );
    }

    #[test]
    fn none_outstanding_sentinel_suppresses() {
        let doc = "Status: ready\n\n### Must build before ready\n\n(None outstanding.)\n";
        assert!(pending_must_build_bullets(doc, "ready").is_empty());
    }

    #[test]
    fn non_ready_status_is_exempt() {
        let doc = "**Must build before ready:**\n\n- not done yet\n";
        assert!(pending_must_build_bullets(doc, "in progress").is_empty());
    }

    #[test]
    fn bold_section_ends_at_next_subsection() {
        // Bullets after the section (under a different bold label) are not counted.
        let doc = "Status: ready\n\n\
                   **In-domain (must land before ready):**\n\n- real item\n\n\
                   **Deferred (with reason):**\n\n- deferred item\n- another deferred\n";
        let pending = pending_must_build_bullets(doc, "ready");
        assert_eq!(
            pending.len(),
            1,
            "only the must-build bullet counts, got {pending:?}"
        );
    }

    // ------------------------------------------------------------------
    // check-deferrals: extract_deferred_entries
    // ------------------------------------------------------------------

    #[test]
    fn extract_deferred_entries_empty_when_no_section() {
        let doc = "## Out of scope\n\n### Out of domain\n\n- **Foo.** Out of domain.\n";
        assert!(extract_deferred_entries(doc).is_empty());
    }

    #[test]
    fn extract_deferred_entries_single_entry() {
        let doc = "### Deferred (with engineering reason)\n\n\
                   - **Fuzz target.** *Engineering reason:* fuzz infra not yet in workspace.\n\
                   \n\
                   ## Definition of done\n";
        let entries = extract_deferred_entries(doc);
        assert_eq!(entries.len(), 1, "expected 1 entry, got {:?}", entries);
        assert!(entries[0].contains("Fuzz target"));
    }

    #[test]
    fn extract_deferred_entries_multiple_entries_multiline() {
        let doc = "### Deferred (with engineering reason)\n\n\
                   - **Entry A.** *Engineering reason:* blocked on upstream dep.\n\
                   Continuation of entry A.\n\
                   - **Entry B.** *Engineering reason:* fixture not yet captured.\n\
                   \n\
                   ## Next section\n";
        let entries = extract_deferred_entries(doc);
        assert_eq!(entries.len(), 2, "expected 2 entries, got {:?}", entries);
        assert!(entries[0].contains("Entry A"));
        assert!(entries[0].contains("Continuation"));
        assert!(entries[1].contains("Entry B"));
    }

    #[test]
    fn extract_deferred_entries_stops_at_next_heading() {
        let doc = "### Deferred (with engineering reason)\n\n\
                   - **A.** *Engineering reason:* infra gap.\n\
                   ### Something else\n\
                   - **B.** This is not in the deferred section.\n";
        let entries = extract_deferred_entries(doc);
        assert_eq!(entries.len(), 1, "should stop at the next ### heading");
        assert!(entries[0].contains('A'));
    }

    // ------------------------------------------------------------------
    // check-deferrals: deferral_violation -- PASS cases
    // ------------------------------------------------------------------

    #[test]
    fn deferral_clean_with_engineering_reason_marker() {
        // Standard well-formed deferred entry: has *Engineering reason:* marker.
        let entry = "**Fuzz target.** A cargo-fuzz target is in-domain. \
                     *Engineering reason:* fuzz infra not yet in workspace; \
                     oracle + round-trip tests cover the in-scope tag set.";
        assert!(
            deferral_violation(entry).is_none(),
            "clean entry with *Engineering reason:* must pass"
        );
    }

    #[test]
    fn deferral_clean_with_deferred_because_marker() {
        let entry = "**Compressed encode.** Deferred because \
                     the benchmark workload to pick a compression level has not been authored; \
                     shipping a level-selection API without measurement commits to an unvalidated default.";
        assert!(
            deferral_violation(entry).is_none(),
            "entry with 'Deferred because' marker must pass"
        );
    }

    #[test]
    fn deferral_clean_deferred_from_because() {
        // Natural-language form used by many scope docs.
        let entry = "**Fuzz target.** In-domain for any format crate. Deferred from v0.1 because \
                     the fuzz harness and corpus infrastructure are not yet in the workspace.";
        assert!(
            deferral_violation(entry).is_none(),
            "'Deferred from v0.1 because' is a valid reason form"
        );
    }

    #[test]
    fn deferral_clean_deferred_colon_natural_language() {
        let entry = "**Structural re-encoding.** In-domain; the scope doc intended re-encoding. \
                     Deferred: the encode path must preserve the wire form across OTP versions.";
        assert!(
            deferral_violation(entry).is_none(),
            "'Deferred:' followed by explanation is a valid reason form"
        );
    }

    #[test]
    fn deferral_no_consumer_allowed_with_reason_marker() {
        // "no caller yet" is soft-anti-pattern but is allowed alongside a real reason.
        let entry = "**Typed DateTime.** *Engineering reason:* no caller yet computes \
                     durations from these values; typed decoding adds surface without demand. \
                     Earns its place when a caller wants uptime computations.";
        assert!(
            deferral_violation(entry).is_none(),
            "'no caller yet' + *Engineering reason:* should pass"
        );
    }

    #[test]
    fn deferral_no_consumer_allowed_with_escape_hatch() {
        // Speculative-ergonomics entry: no reason marker but has escape hatch.
        let entry = "**Display impl.** No caller yet has asked for this. \
                     <!-- allowed-no-caller -->";
        assert!(
            deferral_violation(entry).is_none(),
            "'no caller yet' + escape hatch should pass"
        );
    }

    #[test]
    fn deferral_future_release_allowed_with_reason_marker() {
        // "future release" is soft and allowed when accompanied by a real reason.
        let entry = "**Dep extraction.** v0.1 returns empty. \
                     Engineering reason: shape variation across Mix / rebar3 / Gleam \
                     requires a focused pass with real fixtures; lands in a future release \
                     once the heuristic-clean shape is established.";
        assert!(
            deferral_violation(entry).is_none(),
            "'future release' + Engineering reason: should pass"
        );
    }

    // ------------------------------------------------------------------
    // check-deferrals: deferral_violation -- FAIL cases
    // ------------------------------------------------------------------

    #[test]
    fn deferral_no_antipattern_is_clean() {
        // An entry with substantive free-form text and no anti-pattern phrases
        // should pass even without an explicit "Engineering reason:" marker.
        // The check is anti-pattern driven, not positive-marker driven.
        let entry = "**Feature X.** The implementation is well-scoped but non-trivial \
                     and interacts with the ownership shape in open question 1.";
        assert!(
            deferral_violation(entry).is_none(),
            "substantive free-form entry without anti-pattern phrases must pass"
        );
    }

    #[test]
    fn deferral_hard_antipattern_no_internal_consumer() {
        let entry = "**Feature X.** No internal erly crate consumes this yet. \
                     *Engineering reason:* this phrase is itself an anti-pattern; \
                     the reason marker doesn't excuse the hard phrase.";
        let v = deferral_violation(entry);
        assert!(
            v.is_some(),
            "hard anti-pattern must fail even with reason marker"
        );
        assert!(
            v.as_ref().unwrap().contains("hard anti-pattern"),
            "error should label it a hard anti-pattern, got: {:?}",
            v
        );
    }

    #[test]
    fn deferral_hard_antipattern_we_will_get_to_it() {
        let entry = "**Encoder.** We will get to it later when we have time.";
        let v = deferral_violation(entry);
        assert!(v.is_some(), "'we will get to it' must fail");
        assert!(v.unwrap().contains("hard anti-pattern"));
    }

    #[test]
    fn deferral_soft_no_consumer_without_marker_is_violation() {
        let entry = "**Serde derive.** No caller yet has asked for serialization.";
        let v = deferral_violation(entry);
        assert!(
            v.is_some(),
            "'no caller yet' without marker or hatch must fail"
        );
        assert!(v.unwrap().contains("soft anti-pattern"));
    }

    #[test]
    fn deferral_future_release_without_marker_is_violation() {
        let entry = "**Merge helper.** A combine_projects helper lands in a future release.";
        let v = deferral_violation(entry);
        assert!(
            v.is_some(),
            "'future release' without reason marker must fail"
        );
        assert!(v.unwrap().contains("soft anti-pattern"));
    }

    #[test]
    fn deferral_api_shape_uncertain_is_violation() {
        let entry = "**Builder API.** API shape is uncertain; we need a caller to anchor \
                     the design choice. Will ship once the shape is clearer.";
        let v = deferral_violation(entry);
        assert!(v.is_some(), "'API shape is uncertain' must fail");
        assert!(v.unwrap().contains("hard anti-pattern"));
    }
}

#[cfg(test)]
mod gleam_eligibility_tests {
    use super::{
        cross_check_error_variants, doc_error_enum_blocks, enum_variant_idents_in_text,
        gleam_manifest_is_stdlib_only, gleam_toml_deps_stdlib_only, parse_error_enum_header,
    };
    use std::path::Path;

    #[test]
    fn manifest_stdlib_only_is_eligible() {
        let m = r#"
packages = [
  { name = "gleam_stdlib", version = "0.71.0", build_tools = ["gleam"], requirements = [], otp_app = "gleam_stdlib", source = "hex", outer_checksum = "X" },
]
"#;
        assert!(gleam_manifest_is_stdlib_only(m));
    }

    #[test]
    fn manifest_with_third_party_is_ineligible() {
        // gleam_demo-shaped: third-party packages (wisp) beyond stdlib that
        // drift independently of our toolchain pin.
        let m = r#"
packages = [
  { name = "gleam_stdlib", version = "0.71.0", build_tools = ["gleam"], requirements = [], otp_app = "gleam_stdlib", source = "hex", outer_checksum = "X" },
  { name = "wisp", version = "1.8.0", build_tools = ["gleam"], requirements = ["gleam_stdlib"], otp_app = "wisp", source = "hex", outer_checksum = "Y" },
]
"#;
        assert!(!gleam_manifest_is_stdlib_only(m));
    }

    #[test]
    fn empty_manifest_is_eligible() {
        assert!(gleam_manifest_is_stdlib_only("packages = []\n"));
    }

    #[test]
    fn unparseable_manifest_is_ineligible() {
        // Better to skip a fixture than risk a third-party-drift CI failure.
        assert!(!gleam_manifest_is_stdlib_only("this is not = toml ["));
    }

    #[test]
    fn gleam_toml_stdlib_only_is_eligible() {
        let g = r#"
name = "gleam_minimal"

[dependencies]
gleam_stdlib = ">= 0.34.0 and < 2.0.0"
"#;
        assert!(gleam_toml_deps_stdlib_only(g));
    }

    #[test]
    fn gleam_toml_with_third_party_is_ineligible() {
        let g = r#"
name = "probe_demo"

[dependencies]
gleam_stdlib = ">= 0.34.0 and < 2.0.0"
wisp = ">= 1.0.0 and < 2.0.0"
"#;
        assert!(!gleam_toml_deps_stdlib_only(g));
    }

    #[test]
    fn gleam_toml_no_deps_is_eligible() {
        assert!(gleam_toml_deps_stdlib_only("name = \"x\"\n"));
    }

    // -- Check 5: error-enum variant over-claims --

    #[test]
    fn error_enum_header_matches_only_error_suffix_block_openers() {
        // Block opener with the `Error` suffix and an opening brace.
        assert_eq!(
            parse_error_enum_header("pub enum FooError {"),
            Some("FooError".to_string())
        );
        // Generic params before the brace are tolerated.
        assert_eq!(
            parse_error_enum_header("pub enum BarError<T> {"),
            Some("BarError".to_string())
        );
        // Non-Error enums are out of scope.
        assert_eq!(parse_error_enum_header("pub enum ChildState {"), None);
        // Bare `Error` is the stdlib trait name; never a crate enum here.
        assert_eq!(parse_error_enum_header("pub enum Error {"), None);
        // A prose mention with no opening brace is not a block header.
        assert_eq!(parse_error_enum_header("pub enum FooError"), None);
    }

    #[test]
    fn variant_idents_extracted_at_brace_depth_one() {
        let text = "\
pub enum FooError {
    /// doc comment, skipped
    #[error(\"x\")]
    Alpha { call: &'static str, reason: Box<Term> },
    Beta(SomeInner),
    Gamma,
}
";
        let idents = enum_variant_idents_in_text(text, "FooError").unwrap();
        assert_eq!(idents, vec!["Alpha", "Beta", "Gamma"]);
    }

    #[test]
    fn variant_idents_ignore_nested_struct_fields() {
        // The `peer`/`decision` fields live at brace-depth 2 and must NOT be
        // counted as variants -- this mirrors the AcceptRefused shape.
        let text = "\
pub enum FooError {
    AcceptRefused {
        peer: Option<NodeName>,
        decision: AcceptDecision,
    },
    Closed,
}
";
        let idents = enum_variant_idents_in_text(text, "FooError").unwrap();
        assert_eq!(idents, vec!["AcceptRefused", "Closed"]);
    }

    #[test]
    fn variant_idents_none_when_enum_absent() {
        assert_eq!(
            enum_variant_idents_in_text("pub struct NotAnEnum;", "FooError"),
            None
        );
    }

    #[test]
    fn doc_blocks_skip_placeholder_bodies() {
        // A `/* ... */` placeholder makes no per-variant claim; it yields no
        // block (empty variant lists are dropped).
        let content = "\
```rust
pub enum FooError { /* ... */ }
```
";
        assert!(doc_error_enum_blocks(content).is_empty());
    }

    #[test]
    fn doc_blocks_ignore_enums_outside_fences() {
        // A `pub enum FooError { ... }` in prose (not inside a fenced block)
        // is not a claim block.
        let content = "\
Some prose mentioning pub enum FooError { Alpha, Beta } inline.
";
        assert!(doc_error_enum_blocks(content).is_empty());
    }

    #[test]
    fn doc_blocks_extract_fenced_error_enum_claims() {
        let content = "\
intro text
```rust
pub enum FooError {
    Alpha,
    Beta,
}
```
trailing text
";
        let blocks = doc_error_enum_blocks(content);
        assert_eq!(blocks.len(), 1);
        let (name, variants, _line) = &blocks[0];
        assert_eq!(name, "FooError");
        assert_eq!(variants, &vec!["Alpha".to_string(), "Beta".to_string()]);
    }

    #[test]
    fn cross_check_flags_overclaim_and_spares_underclaim() {
        // Build a throwaway crate src/ with a known error enum, then feed a doc
        // that (a) names a nonexistent variant -- must flag -- and (b) omits a
        // real variant -- must NOT flag (illustrative-subset tolerance).
        let dir = std::env::temp_dir().join(format!("erly-xtask-check5-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("error.rs"),
            "pub enum FooError {\n    Alpha,\n    Beta,\n    Gamma,\n}\n",
        )
        .unwrap();

        let doc = "\
```rust
pub enum FooError {
    Alpha,
    Bogus,
}
```
";
        let mut findings: Vec<String> = Vec::new();
        cross_check_error_variants(Path::new("scope.md"), doc, &src, &mut findings);

        assert_eq!(findings.len(), 1, "exactly one over-claim expected");
        assert!(findings[0].contains("FooError::Bogus"));
        // Gamma is a real code variant absent from the doc -- under-claim, not
        // flagged.
        assert!(!findings[0].contains("Gamma") || findings[0].contains("code variants"));

        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod anticipated_stub_tests {
    use super::{parse_scope_status, src_file_is_nontrivial};

    // ------------------------------------------------------------------
    // parse_scope_status
    // ------------------------------------------------------------------

    #[test]
    fn plain_status_anticipated_parsed() {
        let doc = "Status: anticipated (Wave 4)\n\nSome content.\n";
        let s = parse_scope_status(doc).expect("should find status");
        assert!(s.starts_with("anticipated"), "got: {s:?}");
    }

    #[test]
    fn bold_status_anticipated_parsed() {
        let doc = "**Status:** anticipated (further out)\n\nSome content.\n";
        let s = parse_scope_status(doc).expect("should find status");
        assert!(s.starts_with("anticipated"), "got: {s:?}");
    }

    #[test]
    fn non_anticipated_status_is_not_anticipated() {
        let doc = "Status: ready\n\nContent.\n";
        let s = parse_scope_status(doc).expect("should find status");
        assert!(!s.starts_with("anticipated"), "got: {s:?}");
    }

    #[test]
    fn missing_status_returns_none() {
        let doc = "## Some Section\n\nNo status line here.\n";
        assert!(parse_scope_status(doc).is_none());
    }

    // ------------------------------------------------------------------
    // src_file_is_nontrivial
    // ------------------------------------------------------------------

    #[test]
    fn pub_fn_makes_nontrivial() {
        let src = "//! doc\n\npub fn hello() {}\n";
        assert!(src_file_is_nontrivial(src));
    }

    #[test]
    fn pub_struct_makes_nontrivial() {
        let src = "pub struct Foo { x: u32 }\n";
        assert!(src_file_is_nontrivial(src));
    }

    #[test]
    fn pub_enum_makes_nontrivial() {
        let src = "pub enum Bar { A, B }\n";
        assert!(src_file_is_nontrivial(src));
    }

    #[test]
    fn stub_with_only_mod_decls_is_trivial() {
        // A lib.rs that is purely module re-exports: no pub fn/struct/enum,
        // and well under the line threshold.
        let src = "//! Crate doc.\n\npub mod foo;\npub mod bar;\n";
        assert!(!src_file_is_nontrivial(src));
    }

    #[test]
    fn over_threshold_substantive_lines_is_nontrivial() {
        // Build a file with more than 20 substantive lines but no pub
        // fn/struct/enum keywords.
        let src = vec!["use something::Other;"; 25].join("\n");
        assert!(src_file_is_nontrivial(&src));
    }

    #[test]
    fn comment_lines_do_not_count_toward_threshold() {
        // Many comment lines but no real substance -- should be trivial.
        let src = vec!["// This is a comment line."; 30].join("\n");
        assert!(!src_file_is_nontrivial(&src));
    }

    #[test]
    fn in_progress_status_is_not_anticipated() {
        let doc = "Status: in-progress\n\nContent.\n";
        let s = parse_scope_status(doc).expect("should find status");
        assert!(!s.starts_with("anticipated"), "got: {s:?}");
    }

    #[test]
    fn ready_status_is_not_anticipated() {
        let doc = "Status: ready (v0.1)\n\nContent.\n";
        let s = parse_scope_status(doc).expect("should find status");
        assert!(!s.starts_with("anticipated"), "got: {s:?}");
    }
}
