//! xtask: repository maintenance commands for the rizer workspace.
//!
//! Usage: cargo xtask <subcommand>
//!
//! Subcommands:
//!   preflight                  Run every CI gate locally; fail fast on the first.
//!   check-layers               Verify no crate depends upward on a higher-layer
//!                              workspace crate. Same-layer DAGs are allowed per
//!                              ADR 0009. The layer map below is authoritative.
//!   check-roadmap-status       Verify every scope doc's Status: line matches
//!                              the at-a-glance table in docs/design/02-roadmap.md,
//!                              AND that no `ready` crate still lists pending
//!                              "Must build before ready" items. Part of `preflight`.
//!   check-deferrals            Verify that every entry under "### Deferred (with
//!                              engineering reason)" in each scope doc carries a
//!                              recognisable engineering-reason marker (`*Engineering
//!                              reason:*` or `Engineering reason:`), and does not
//!                              rely solely on anti-pattern non-reasons
//!                              ("no consumer yet", "later phase", "future release",
//!                              "API shape is uncertain", etc.). Part of `preflight`.
//!                              Escape hatch: append `<!-- allowed-no-consumer -->`
//!                              to an entry that is genuinely speculative-ergonomics
//!                              and legitimately has no consumer yet.
//!   gen-atom-oracle            Regenerate the rizer-symbols atom oracle by driving
//!                              `oracles/atom/probe.erl` against the curated input set
//!                              in `oracles/atom/inputs.toml`. Requires OTP on PATH
//!                              (pinned via `mise.toml`). See ADR 0008.
//!   gen-elixir-module-oracle   Regenerate the rizer-symbols Elixir-module oracle by
//!                              driving `oracles/elixir-module/probe.exs` against the
//!                              curated input set in `oracles/elixir-module/inputs.toml`.
//!                              Requires Elixir on PATH (pinned via `mise.toml`). See
//!                              ADR 0008.
//!   gen-elixir-dbgi-oracle     Regenerate the rizer-elixir-dbgi differential oracle by
//!                              driving `oracles/elixir-dbgi/probe.exs` over the curated
//!                              .ex fixtures in `oracles/elixir-dbgi/inputs.toml`. The
//!                              probe compiles each .ex file with the pinned Elixir and
//!                              extracts the Dbgi chunk structural fingerprint. Requires
//!                              Elixir on PATH (pinned via `mise.toml`). See ADR 0008.
//!   gen-etf-oracle             Regenerate the rizer-etf differential oracle by driving
//!                              `oracles/etf/probe.erl` against the curated Erlang term
//!                              sources in `oracles/etf/inputs.toml`. Requires OTP on
//!                              PATH (pinned via `mise.toml`). See ADR 0008.
//!   gen-beam-format-oracle     Regenerate the rizer-beam-format structural oracle by
//!                              driving `oracles/beam-format/probe.erl` against the
//!                              curated BEAM fixtures in
//!                              `oracles/beam-format/inputs.toml`. Requires OTP on
//!                              PATH (pinned via `mise.toml`). See ADR 0008.
//!   gen-beam-disasm-oracle     Regenerate the rizer-beam-disasm differential oracle by
//!                              driving `oracles/beam-disasm/probe.erl`
//!                              (beam_disasm:file/1) against the curated BEAM fixtures in
//!                              `oracles/beam-disasm/inputs.toml`. Requires OTP on
//!                              PATH (pinned via `mise.toml`). See ADR 0008.
//!   gen-cookie-oracle          Regenerate the rizer-cookie validation oracle by
//!                              driving `oracles/cookie/probe.erl` (verbatim copy of
//!                              OTP auth.erl's check_cookie / check_attributes
//!                              functions) against curated content+mode inputs in
//!                              `oracles/cookie/inputs.toml`. Requires OTP on PATH
//!                              (pinned via `mise.toml`). See ADR 0008.
//!   gen-companion-beams        Compile `rizer_companion.erl` against every OTP major
//!                              in the supported matrix and write the resulting .beam
//!                              blobs to `crates/rizer-companion-beams/beams/`.
//!                              Requires mise + OTP 26/27/28 (pinned via `mise.toml`).
//!   check-companion-beams      Re-compile every matrix row into a tempdir and
//!                              byte-compare against the committed .beam blobs.
//!                              Fails on drift; part of `preflight`.
//!   gen-erl-ast-oracle         Regenerate the rizer-erl-ast structural oracle by
//!                              driving `oracles/erl-ast/probe.erl` over the curated
//!                              Erlang source modules in `oracles/erl-ast/inputs.toml`.
//!                              The probe compiles each module with debug_info and
//!                              extracts the absform list. Requires OTP on PATH
//!                              (pinned via `mise.toml`). See ADR 0008.
//!   gen-epmd-oracle            Regenerate the rizer-epmd differential oracle by
//!                              driving `oracles/epmd/probe.erl` against a real EPMD
//!                              daemon on port 14369. The probe exercises each curated
//!                              scenario (register, port_please, names, kill) and
//!                              captures the exact wire bytes exchanged. Requires OTP
//!                              (`escript`, `epmd`) on PATH (pinned via `mise.toml`).
//!                              See ADR 0008.
//!   gen-erldist-oracle         Regenerate the rizer-erldist differential oracle by
//!                              driving `oracles/erldist/probe.erl` against real OTP
//!                              `erl` subprocesses. The probe acts as a TCP acceptor,
//!                              completes or rejects the distribution handshake, and
//!                              captures the raw byte streams in both directions.
//!                              Requires OTP (`escript`, `erl`, `epmd`) on PATH
//!                              (pinned via `mise.toml`). See ADR 0008.
//!   gen-spec-oracle            Regenerate the rizer-spec structural oracle by
//!                              driving `oracles/spec/probe.erl` over the curated
//!                              Erlang source modules in `oracles/spec/inputs.toml`.
//!                              The probe compiles each module with debug_info and
//!                              extracts the absform list, then computes a
//!                              spec-focused fingerprint. Requires OTP on PATH
//!                              (pinned via `mise.toml`). See ADR 0008.
//!   gen-types-stdlib           Generate the rizer-types-stdlib signature corpus:
//!                              drive the spec-lowering pipeline over the pinned
//!                              OTP stdlib/kernel/erlang module set and emit
//!                              committed builder source under src/generated/.
//!                              Requires the mise-pinned OTP + rustfmt on PATH.
//!   check-types-stdlib         Re-render the rizer-types-stdlib corpus and
//!                              byte-compare against the committed source (drift
//!                              gate; the corpus's check-companion-beams).
//!   check-types-stdlib-coverage
//!                              Assert every documented function in the corpus
//!                              module set carries a -spec (completeness gate;
//!                              guards against silent drift on OTP bumps).
//!   gen-elixir-spec-oracle     Compile the rizer-elixir-spec cross-language
//!                              differential oracle fixtures: elixir_spec_sample.ex
//!                              (Elixir) and rizer_elixir_spec_sample.erl (Erlang)
//!                              -> tests/fixtures/. The Rust oracle test then
//!                              compares FunctionType / TypeExpr bodies from both
//!                              parse paths after anno erasure. Requires Elixir and
//!                              OTP on PATH (pinned via `mise.toml`). See ADR 0008.
//!   gen-appup-fixtures         Regenerate the rizer-appup fixture ETF files by
//!                              driving `oracles/appup/probe.erl` against the
//!                              curated `.appup` source files in
//!                              `oracles/appup/inputs.toml`. Requires OTP on PATH
//!                              (pinned via `mise.toml`). See ADR 0008.
//!   gen-relup-fixtures         Regenerate the rizer-relup fixture ETF files by
//!                              driving `oracles/relup/probe.erl` against the
//!                              curated `.relup` source files in
//!                              `oracles/relup/inputs.toml`. Requires OTP on PATH
//!                              (pinned via `mise.toml`). See ADR 0008.
//!   gen-release-fixtures       Regenerate the rizer-release test fixture tarballs.
//!                              Deletes the existing fixture tarballs and runs
//!                              `cargo build -p rizer-release` so that `build.rs`
//!                              regenerates them. No OTP required.
//!                              See `crates/rizer-release/tests/fixtures/README.md`.
//!   gen-rpc-oracle             Regenerate the rizer-rpc differential oracle by
//!                              driving `oracles/rpc/probe.erl` against real OTP
//!                              `erl` subprocesses. The probe reuses the erldist
//!                              handshake machinery and captures the post-handshake
//!                              REG_SEND frame carrying the gen_call or gen_cast
//!                              envelope for each curated rpc:call / rpc:cast
//!                              scenario. Requires OTP (`escript`, `erl`, `epmd`)
//!                              on PATH (pinned via `mise.toml`). See ADR 0008.
//!   gen-erl-term-oracle        Regenerate the rizer-erl-term differential oracle by
//!                              driving `oracles/erl-term/probe.erl` over the curated
//!                              Erlang source snippets in `oracles/erl-term/inputs.toml`.
//!                              The probe calls erl_parse:parse_term/1 on each snippet
//!                              and emits term_to_binary/1 as ETF hex. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`). See ADR 0008.
//!   gen-hcr-safety-fixtures    Compile the five HCR-safety fixture BEAM pairs under
//!                              `oracles/hcr-safety/` and write them to
//!                              `crates/rizer-hcr-safety/tests/fixtures/`. Each pair
//!                              exercises one finding category; regenerate when the
//!                              OTP toolchain is bumped. Requires OTP (`erlc`) on PATH
//!                              (pinned via `mise.toml`).
//!   sync-fixture-cache         Populate or update the project-local OTP source cache
//!                              at `target/fixture-cache/otp/`. Clones the repo on first
//!                              use (full clone); runs `git pull --ff-only` on subsequent
//!                              calls. The gen-app-resource-fixtures and
//!                              gen-boot-script-fixtures commands call `ensure_otp_cache`
//!                              automatically, so you only need this command when you want
//!                              to explicitly refresh the cached clone.
//!   gen-boot-script-fixtures   Copy the OTP bootstrap `.boot` files into
//!                              `crates/rizer-boot-script/tests/fixtures/`. Source
//!                              paths come from the project-local OTP source cache
//!                              (`target/fixture-cache/otp/`); the cache is populated
//!                              on first use via `ensure_otp_cache`. No OTP toolchain
//!                              required -- the command copies binary files directly.
//!   gen-behaviours-fixtures    Copy OTP stdlib `gen_server.beam` and `supervisor.beam`
//!                              into `crates/rizer-behaviours/tests/fixtures/`, then
//!                              compile the hand-written Erlang source fixtures
//!                              (`gen_server_callbacks.erl`, `minimal_gen_server.erl`,
//!                              `incomplete_gen_server.erl`) from
//!                              `tests/fixtures/sources/` with `erlc +debug_info`.
//!                              Requires OTP (`erl`, `erlc`) on PATH (pinned via
//!                              `mise.toml`).
//!   gen-app-resource-fixtures  Copy the curated OTP `.app.src` files into
//!                              `crates/rizer-app-resource/tests/fixtures/`. Source
//!                              paths come from the project-local OTP source cache
//!                              (`target/fixture-cache/otp/`); the cache is populated
//!                              on first use via `ensure_otp_cache`. No OTP toolchain
//!                              required -- the command copies text files.
//!   gen-crashdump-fixtures     Generate the rizer-crashdump test fixture crash dumps.
//!                              Spins up ephemeral OTP nodes with `-noshell`, triggers
//!                              `erlang:halt/1`, and copies the resulting erl_crash.dump
//!                              files into `crates/rizer-crashdump/tests/fixtures/`.
//!                              Requires OTP (`erl`) on PATH (pinned via `mise.toml`).
//!   gen-crashdump-diff-fixtures  Regenerate the rizer-crashdump-diff digest fixture.
//!                              Runs `cargo test --test gen_digest -- generate --ignored`
//!                              inside the rizer-crashdump-diff crate, writing
//!                              `crates/rizer-crashdump-diff/tests/fixtures/diff_expected.toml`.
//!                              No OTP required (uses already-committed dump fixtures).
//!   gen-crashdump-resolver-fixtures
//!                              Regenerate the rizer-crashdump-resolver digest fixture.
//!                              Runs `cargo test --test gen_digest -- generate --ignored`
//!                              inside the rizer-crashdump-resolver crate, writing
//!                              `crates/rizer-crashdump-resolver/tests/fixtures/resolver_expected.toml`.
//!                              No OTP required (uses already-committed dump fixtures).
//!   gen-gleam-cache-fixtures   Regenerate the rizer-gleam-cache real-fixture corpus.
//!                              Builds five fixture projects from the committed
//!                              `.gleam` source files under `tests/fixtures/`
//!                              via `gleam build` in /tmp and copies the resulting
//!                              .cache files into
//!                              `crates/rizer-gleam-cache/tests/fixtures/`.
//!                              Requires Gleam 1.15.x on PATH (mise-pinned).
//!   gen-core-erlang-oracle     Regenerate the rizer-core-erlang differential oracle by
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
//!                              See ADR 0008.
//!   gen-trace-events-fixtures  Generate the rizer-trace-events test fixture binary trace
//!                              files. Spins up ephemeral OTP nodes with `-noshell
//!                              -no_epmd`, runs four known trace scenarios through
//!                              `dbg:tracer(port, dbg:trace_port(file, _))`, and copies
//!                              the results into
//!                              `crates/rizer-trace-events/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-trace-events-oracle    Regenerate the rizer-trace-events differential oracle by
//!                              driving `oracles/trace-events/probe.erl` against each
//!                              fixture in `crates/rizer-trace-events/tests/fixtures/`.
//!                              Emits a per-fixture TOML digest covering frame count,
//!                              drop count, tag set, and timestamp presence. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!                              See ADR 0008.
//!   gen-crashdump-oracle       Regenerate the rizer-crashdump differential oracle by
//!                              driving `oracles/crashdump/probe.erl` against each
//!                              fixture in `crates/rizer-crashdump/tests/fixtures/`.
//!                              Emits a TOML digest of per-fixture header, process,
//!                              port, ETS, distribution, and memory fields. Requires
//!                              OTP (`escript`) on PATH (pinned via `mise.toml`).
//!                              See ADR 0008.
//!   gen-dets-fixtures          Regenerate the committed DETS binary fixtures
//!                              (set / bag / duplicate_bag) under
//!                              `crates/rizer-dets/tests/fixtures/`. Drives `erl`
//!                              with a deterministic insert script; the resulting
//!                              .dets bytes are committed alongside the oracle.
//!   gen-disk-log-fixtures      Regenerate disk_log fixtures (halt-log,
//!                              mnesia .DCL, wrap-log + .idx + .siz)
//!                              under crates/rizer-disk-log/tests/fixtures/.
//!   gen-disk-log-oracle        Regenerate the rizer-disk-log differential
//!                              oracle by driving oracles/disk-log/probe.erl
//!                              over each fixture. See ADR 0008.
//!   gen-dets-oracle            Regenerate the rizer-dets differential oracle by
//!                              driving `oracles/dets/probe.erl` against each
//!                              fixture. Emits a per-fixture TOML digest of
//!                              (table_type, keypos, no_objects, no_keys,
//!                              sorted-hex-encoded objects). Requires OTP
//!                              (`escript`) on PATH. See ADR 0008.
//!   gen-mnesia-fixtures        Regenerate mnesia data-directory fixtures
//!                              under crates/rizer-mnesia/tests/fixtures/
//!                              by driving real mnesia through curated
//!                              workflows (schema-only, disc_copies typical,
//!                              disc_only_copies typical, bag_typical).
//!   gen-mnesia-oracle          Regenerate the rizer-mnesia differential
//!                              oracle by driving oracles/mnesia/probe.erl
//!                              against each fixture directory. Emits a
//!                              per-table TOML digest plus a directory
//!                              summary. See ADR 0008 / 0010.
//!   gen-ttb-fixtures           Regenerate the rizer-ttb test fixture binary
//!                              trace files by driving ttb against the curated
//!                              scenarios and copying the resulting binary trace
//!                              outputs into `crates/rizer-ttb/tests/fixtures/`.
//!                              Requires OTP (`escript`) on PATH (pinned via
//!                              `mise.toml`).
//!   gen-ttb-oracle             Regenerate the rizer-ttb differential oracle by
//!                              driving `oracles/ttb/probe.erl` against each
//!                              fixture and emitting a per-fixture TOML digest.
//!                              Requires OTP (`escript`) on PATH (pinned via
//!                              `mise.toml`). See ADR 0008.
//!   gen-xref-fixtures          Compile the rizer-xref demo Erlang modules
//!                              (xref_demo_main, xref_demo_util, xref_demo_dep)
//!                              to .beam files under
//!                              `crates/rizer-xref/tests/fixtures/`. Requires
//!                              OTP (`erlc`) on PATH (pinned via `mise.toml`).
//!   gen-xref-oracle            Regenerate the rizer-xref differential oracle
//!                              by running OTP `xref:m/1` against each fixture
//!                              .beam. Writes `xref_oracle.toml` under
//!                              `crates/rizer-xref/tests/fixtures/`. Requires
//!                              OTP (`escript`) on PATH (pinned via `mise.toml`).
//!                              See ADR 0008.
//!   gen-eprof-fixtures         Regenerate the rizer-eprof test fixture analysis text
//!                              files. Drives eprof against five curated workloads
//!                              (procs-typical, total-typical, multi-process, empty,
//!                              filtered-empty) and writes `eprof.log` + `oracle.term`
//!                              into `crates/rizer-eprof/tests/fixtures/`. Requires
//!                              OTP (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-eprof-oracle           Regenerate the rizer-eprof differential oracle by
//!                              driving `oracles/eprof/probe.erl` against the
//!                              `oracle.term` files in each fixture directory.
//!                              Writes `eprof_oracle.toml` under
//!                              `crates/rizer-eprof/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!                              See ADR 0008.
//!   gen-cprof-fixtures         Regenerate the rizer-cprof test fixture ETF files.
//!                              Drives cprof against three curated workloads
//!                              (typical-analyse-1, single-module, empty) and writes
//!                              `cprof.etf` into `crates/rizer-cprof/tests/fixtures/`.
//!                              Requires OTP (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-cprof-oracle           Regenerate the rizer-cprof differential oracle by
//!                              driving `oracles/cprof/probe.erl` against the
//!                              `cprof.etf` files in each fixture directory.
//!                              Writes `cprof_oracle.toml` under
//!                              `crates/rizer-cprof/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!                              See ADR 0008.
//!   gen-project-lock-fixtures  Copy the four lock-file fixtures (rebar.lock and
//!                              mix.lock from external repos in ~/github/) into
//!                              `crates/rizer-project-lock/tests/fixtures/`. No
//!                              toolchain required -- text files are copied directly.
//!   gen-project-probe-oracle   Regenerate the rizer-project-probe differential
//!                              oracle by running `mix deps.tree --format=plain`,
//!                              `rebar3 tree`, `gleam deps tree`, and
//!                              `gleam deps list` against each fixture project
//!                              under `crates/rizer-project-probe/tests/fixtures/projects/`.
//!                              Writes verbatim stdout to the corresponding oracle
//!                              file under `crates/rizer-project-probe/tests/fixtures/oracle/`.
//!                              Requires mix, rebar3, and gleam on PATH (mise-pinned).
//!                              See ADR 0008.
//!   gen-ets-snapshot-fixtures  Regenerate the rizer-ets-snapshot test fixture binary
//!                              files. Drives ets:new + ets:insert + ets:tab2file for
//!                              five curated scenarios (set-typical, ordered-set-typical,
//!                              bag-typical, empty-set, named-table) and writes
//!                              snapshot.ets into each fixture directory under
//!                              `crates/rizer-ets-snapshot/tests/fixtures/`. Requires
//!                              OTP (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-ets-snapshot-oracle    Regenerate the rizer-ets-snapshot differential oracle by
//!                              driving `oracles/ets-snapshot/probe.erl` against each
//!                              fixture. The probe calls `ets:tabfile_info/1` and reads
//!                              the trailer via disk_log. Writes `ets_oracle.toml` under
//!                              `crates/rizer-ets-snapshot/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!                              See ADR 0008.
//!   gen-cover-fixtures         Regenerate the rizer-cover .coverdata fixtures. Drives
//!                              `cover:start` + `cover:compile` on hand-built worker
//!                              modules with deterministic workloads, then `cover:export/1`.
//!                              Three scenarios: empty (no compiled modules; expected
//!                              0-byte file), single-module (one worker, deterministic
//!                              recursion), multi-module (two workers). Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`).
//!   gen-cover-oracle           Regenerate the rizer-cover differential oracle by driving
//!                              `oracles/cover/probe.erl` against each .coverdata fixture.
//!                              The probe is a faithful reimplementation of
//!                              `cover.erl::get_term/1` (1-byte prefix + optional `$size`
//!                              indirection + `binary_to_term/1`); it emits per-fixture
//!                              bump rows lex-sorted by (module, function, arity, clause,
//!                              line). Writes `cover_oracle.toml` under
//!                              `crates/rizer-cover/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH (pinned via `mise.toml`). See ADR 0008.
//!   gen-msacc-fixtures         Regenerate the rizer-msacc fixture ETF files. Drives
//!                              `erlang:system_flag(microstate_accounting, _)` plus a
//!                              deterministic 16-process workload, then captures
//!                              `term_to_binary` of either
//!                              `erlang:statistics(microstate_accounting)` (typical-data)
//!                              or `msacc:stats(realtime, msacc:stats())` (typical-stats).
//!                              Requires OTP (`escript`) on PATH.
//!   gen-msacc-oracle           Regenerate the rizer-msacc differential oracle by driving
//!                              `oracles/msacc/probe.erl` against each fixture. The probe
//!                              decodes via `binary_to_term/1` and emits structural shape
//!                              (kind, thread_count, type_histogram, state_keys) -- counter
//!                              VALUES drift run-to-run and are not compared. Writes
//!                              `msacc_oracle.toml` under `crates/rizer-msacc/tests/fixtures/`.
//!                              Requires OTP (`escript`) on PATH. See ADR 0008.
//!   gen-instrument-fixtures    Regenerate the rizer-instrument fixture ETF files. Drives an
//!                              `erl +Muatags true` runtime to enable allocator-block tagging,
//!                              then captures `term_to_binary` of
//!                              `instrument:allocations(#{...})` (allocations-default,
//!                              allocations-narrow) or `instrument:carriers(#{...})`
//!                              (carriers-default). Requires OTP (`escript`) on PATH.
//!   gen-instrument-oracle      Regenerate the rizer-instrument differential oracle by driving
//!                              `oracles/instrument/probe.erl` against each fixture. Emits
//!                              structural shape (histogram dimensions, atom sets, counts);
//!                              counter / size VALUES are not compared. Writes
//!                              `instrument_oracle.toml` under
//!                              `crates/rizer-instrument/tests/fixtures/`. Requires OTP
//!                              (`escript`) on PATH. See ADR 0008.
//!   gen-edoc-fixtures          Copy OTP stdlib `lists.erl` and `gen_server.erl` from
//!                              `~/github/erlang/otp/lib/stdlib/src/` into
//!                              `crates/rizer-edoc/tests/fixtures/`. No OTP toolchain
//!                              required -- text files are copied directly. The hand-crafted
//!                              `simple_edoc.erl` fixture is not overwritten.
//!   gen-exdoc-fixtures         Both rizer-exdoc fixtures (`simple_exdoc.ex`,
//!                              `comprehensive_exdoc.ex`) are hand-rolled and committed
//!                              under `crates/rizer-exdoc/tests/fixtures/`. This command
//!                              reports that and exits cleanly. No Elixir toolchain
//!                              required.
//!   check-fixtures-compile     Compile every hand-rolled source fixture under
//!                              `crates/*/tests/fixtures/` against the mise.toml-pinned
//!                              toolchain. Catches drift where a fixture is syntactically
//!                              valid text but compiler-rejected (the rizer-exdoc charlist
//!                              regression was exactly this shape).
//!
//!                              `.erl` -> `erlc -o <tmpdir> <files...>` (grouped by
//!                              directory so inter-module references resolve).
//!                              `.ex`  -> `elixirc -o <tmpdir> <file>` (one at a time;
//!                              each is a standalone module).
//!                              `.gleam` -> `gleam check` in the nearest ancestor
//!                              directory containing `gleam.toml`; skipped when no
//!                              project root is found (standalone .gleam files such as
//!                              rizer-gleam-cache fixtures and rizer-source fixtures
//!                              cannot be compiled without a project context).
//!                              Build-system artefacts under `build/`, `_build/`, and
//!                              `deps/` are skipped silently -- they carry inter-module
//!                              dependencies that require the full project build and are
//!                              not hand-rolled source under our control.
//!
//!                              If `mise` is not on PATH the command prints a clear
//!                              message and exits 0 so CI environments without mise
//!                              are not hard-blocked.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::Instant;

use cargo_metadata::MetadataCommand;

mod oracle;

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("preflight") => exit_on_err(cmd_preflight()),
        Some("check-layers") => exit_on_err(cmd_check_layers()),
        Some("check-roadmap-status") => exit_on_err(cmd_check_roadmap_status()),
        Some("check-deferrals") => exit_on_err(cmd_check_deferrals()),
        Some("check-fixtures-compile") => exit_on_err(cmd_check_fixtures_compile()),
        Some("gen-atom-oracle") => exit_on_err(oracle::gen_atom_oracle()),
        Some("gen-elixir-module-oracle") => exit_on_err(oracle::gen_elixir_module_oracle()),
        Some("gen-elixir-dbgi-oracle") => exit_on_err(oracle::gen_elixir_dbgi_oracle()),
        Some("gen-etf-oracle") => exit_on_err(oracle::gen_etf_oracle()),
        Some("gen-beam-format-oracle") => exit_on_err(oracle::gen_beam_format_oracle()),
        Some("gen-beam-disasm-oracle") => exit_on_err(oracle::gen_beam_disasm_oracle()),
        Some("gen-cookie-oracle") => exit_on_err(oracle::gen_cookie_oracle()),
        Some("gen-companion-beams") => exit_on_err(oracle::gen_companion_beams()),
        Some("check-companion-beams") => exit_on_err(oracle::check_companion_beams()),
        Some("gen-erl-ast-oracle") => exit_on_err(oracle::gen_erl_ast_oracle()),
        Some("gen-epmd-oracle") => exit_on_err(oracle::gen_epmd_oracle()),
        Some("gen-erldist-oracle") => exit_on_err(oracle::gen_erldist_oracle()),
        Some("gen-rpc-oracle") => exit_on_err(oracle::gen_rpc_oracle()),
        Some("gen-spec-oracle") => exit_on_err(oracle::gen_spec_oracle()),
        Some("gen-types-stdlib") => exit_on_err(oracle::gen_types_stdlib()),
        Some("check-types-stdlib") => exit_on_err(oracle::check_types_stdlib()),
        Some("check-types-stdlib-coverage") => exit_on_err(oracle::check_types_stdlib_coverage()),
        Some("gen-elixir-spec-oracle") => exit_on_err(oracle::gen_elixir_spec_oracle()),
        Some("gen-erl-term-oracle") => exit_on_err(oracle::gen_erl_term_oracle()),
        Some("gen-appup-fixtures") => exit_on_err(oracle::gen_appup_fixtures()),
        Some("gen-relup-fixtures") => exit_on_err(oracle::gen_relup_fixtures()),
        Some("gen-release-fixtures") => exit_on_err(oracle::gen_release_fixtures()),
        Some("gen-hcr-safety-fixtures") => exit_on_err(oracle::gen_hcr_safety_fixtures()),
        Some("gen-boot-script-fixtures") => exit_on_err(oracle::gen_boot_script_fixtures()),
        Some("gen-behaviours-fixtures") => exit_on_err(oracle::gen_behaviours_fixtures()),
        Some("gen-app-resource-fixtures") => exit_on_err(oracle::gen_app_resource_fixtures()),
        Some("gen-crashdump-fixtures") => exit_on_err(oracle::gen_crashdump_fixtures()),
        Some("gen-crashdump-diff-fixtures") => exit_on_err(oracle::gen_crashdump_diff_fixtures()),
        Some("gen-crashdump-resolver-fixtures") => {
            exit_on_err(oracle::gen_crashdump_resolver_fixtures())
        }
        Some("gen-core-erlang-oracle") => exit_on_err(oracle::gen_core_erlang_oracle()),
        Some("gen-crashdump-oracle") => exit_on_err(oracle::gen_crashdump_oracle()),
        Some("gen-gleam-cache-fixtures") => exit_on_err(oracle::gen_gleam_cache_fixtures()),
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
        Some("gen-cprof-oracle") => exit_on_err(oracle::gen_cprof_oracle()),
        Some("gen-project-lock-fixtures") => exit_on_err(oracle::gen_project_lock_fixtures()),
        Some("gen-project-probe-oracle") => exit_on_err(oracle::gen_project_probe_oracle()),
        Some("gen-xref-fixtures") => exit_on_err(oracle::gen_xref_fixtures()),
        Some("gen-xref-oracle") => exit_on_err(oracle::gen_xref_oracle()),
        Some("gen-ets-snapshot-fixtures") => exit_on_err(oracle::gen_ets_snapshot_fixtures()),
        Some("gen-ets-snapshot-oracle") => exit_on_err(oracle::gen_ets_snapshot_oracle()),
        Some("gen-cover-fixtures") => exit_on_err(oracle::gen_cover_fixtures()),
        Some("gen-cover-oracle") => exit_on_err(oracle::gen_cover_oracle()),
        Some("gen-msacc-fixtures") => exit_on_err(oracle::gen_msacc_fixtures()),
        Some("gen-msacc-oracle") => exit_on_err(oracle::gen_msacc_oracle()),
        Some("gen-instrument-fixtures") => exit_on_err(oracle::gen_instrument_fixtures()),
        Some("gen-instrument-oracle") => exit_on_err(oracle::gen_instrument_oracle()),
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
        "available: preflight, check-layers, check-roadmap-status, check-deferrals, \
         check-fixtures-compile, \
         sync-fixture-cache, \
         gen-atom-oracle, gen-elixir-module-oracle, gen-elixir-dbgi-oracle, \
         gen-etf-oracle, gen-beam-format-oracle, gen-beam-disasm-oracle, gen-cookie-oracle, \
         gen-companion-beams, \
         check-companion-beams, gen-erl-ast-oracle, \
         gen-epmd-oracle, gen-erldist-oracle, gen-rpc-oracle, gen-spec-oracle, \
         gen-types-stdlib, check-types-stdlib, check-types-stdlib-coverage, \
         gen-appup-fixtures, gen-relup-fixtures, gen-release-fixtures, gen-erl-term-oracle, \
         gen-boot-script-fixtures, \
         gen-hcr-safety-fixtures, gen-app-resource-fixtures, gen-crashdump-fixtures, \
         gen-core-erlang-oracle, gen-crashdump-oracle, gen-gleam-cache-fixtures, \
         gen-trace-events-fixtures, gen-trace-events-oracle, \
         gen-mnesia-fixtures, gen-mnesia-oracle, gen-ttb-fixtures, gen-ttb-oracle, \
         gen-fprof-fixtures, gen-fprof-oracle, gen-eprof-fixtures, gen-eprof-oracle, \
         gen-cprof-fixtures, gen-cprof-oracle, \
         gen-project-lock-fixtures, gen-project-probe-oracle, \
         gen-xref-fixtures, gen-xref-oracle, \
         gen-ets-snapshot-fixtures, gen-ets-snapshot-oracle, \
         gen-cover-fixtures, gen-cover-oracle, \
         gen-msacc-fixtures, gen-msacc-oracle, \
         gen-instrument-fixtures, gen-instrument-oracle, \
         gen-behaviours-fixtures, \
         gen-crashdump-diff-fixtures, \
         gen-crashdump-resolver-fixtures, \
         gen-edoc-fixtures, gen-exdoc-fixtures, gen-elixir-spec-oracle"
    );
}

/// Runs every CI gate in sequence so a contributor can verify "is
/// my work green?" with a single command. Stops at the first
/// failure and exits non-zero.
fn cmd_preflight() -> Result<(), String> {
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
        (
            "test",
            &["nextest", "run", "--workspace", "--profile", "ci"],
        ),
        (
            "xtask check-fixtures-compile",
            &["xtask", "check-fixtures-compile"],
        ),
        ("xtask check-layers", &["xtask", "check-layers"]),
        (
            "xtask check-companion-beams",
            &["xtask", "check-companion-beams"],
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
    ];

    let total_start = Instant::now();
    for (label, args) in stages {
        // Verify cargo-nextest is installed before the test stage runs.
        // Other stages are unaffected. Failing here with a clear message is
        // far better than the cryptic "no such subcommand: nextest" cargo gives.
        if *label == "test" {
            let nextest_ok = Command::new("cargo")
                .args(["nextest", "--version"])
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
        let status = Command::new("cargo")
            .args(*args)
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
/// Projects with many external packages committed under `build/packages/`
/// are fixture snapshots testing project-tree detection (e.g. rizer-project-probe
/// gleam_demo). Their downloaded third-party packages can drift independently
/// of our toolchain pin and we do not control them. A project is eligible
/// when its `build/packages/` directory has at most one entry (gleam_stdlib,
/// which is part of the toolchain) or is absent entirely.
fn gleam_project_is_eligible(root: &Path) -> bool {
    let packages_dir = root.join("build/packages");
    if !packages_dir.is_dir() {
        return true;
    }
    let count = std::fs::read_dir(&packages_dir)
        .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).count())
        .unwrap_or(0);
    // Allow up to 1 package (gleam_stdlib). Projects with more have
    // committed third-party trees that may drift.
    count <= 1
}

/// Compile `.gleam` fixtures. Files that belong to a Gleam project
/// (have an ancestor `gleam.toml`) are checked via `gleam check` run
/// once per unique project root, provided the project is eligible (no
/// large third-party package tree committed under `build/packages/`).
///
/// Files without a project root are skipped -- standalone `.gleam` files
/// (rizer-gleam-cache and rizer-source fixtures) are snapshot source used
/// only for cache parsing tests; `gleam check` requires a project context
/// and cannot operate on individual files.
///
/// Projects with multiple committed packages in `build/packages/` are
/// skipped: those are fixture snapshots of real-world project layouts
/// (rizer-project-probe); their third-party packages may drift
/// independently of our toolchain pin.
fn compile_gleam_fixtures(files: &[PathBuf]) -> Result<(usize, usize), String> {
    // Find unique project roots for the collected files.
    let mut project_roots: HashSet<PathBuf> = HashSet::new();
    let mut skipped = 0usize;

    for f in files {
        match find_gleam_project_root(f) {
            Some(root) => {
                project_roots.insert(root);
            }
            None => {
                skipped += 1;
            }
        }
    }

    let mut checked = 0usize;
    let mut roots: Vec<PathBuf> = project_roots.into_iter().collect();
    roots.sort();

    for root in &roots {
        if !gleam_project_is_eligible(root) {
            // Count how many of our collected files belong to this project.
            let count = files
                .iter()
                .filter(|f| find_gleam_project_root(f).as_deref() == Some(root))
                .count();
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
        // Count the gleam files in this project root (for the summary).
        let count = files
            .iter()
            .filter(|f| find_gleam_project_root(f).as_deref() == Some(root))
            .count();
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
// check-layers
// ---------------------------------------------------------------------------

/// Layer assignments for runtime crates.
///
/// New crates declare their layer here when added to the workspace.
/// Without an entry in this map, `check-layers` rejects the crate.
/// Build-time crates (`xtask`) are exempt via the `excluded` set in
/// `cmd_check_layers`.
///
/// Layer convention (planned; see docs/design/01-architecture.md):
///   Layer 1: identity foundation (`rizer-symbols`).
///   Layer 2: format readers (`rizer-etf`, `rizer-beam-format`,
///            `rizer-erl-ast`, `rizer-cookie`, `rizer-source`)
///            and shared data models (`rizer-diagnostics`).
///            Same-layer DAGs are allowed per ADR 0009.
///   Layer 3: project introspection, EPMD client.
///   Layer 4: distribution state machine, RPC, runtime adapters.
///   Layer 5+: blocking adapters and analysis-tier model crates.
///   Layer 6+: cluster introspection.
///   Layer 7: applications such as HCR safety.
///   Layer 9: end-user applications (`rizer-explorer`).
///
/// Layer numbers are conventional but stable; renumbering
/// invalidates docs. Sibling splits within a layer are explicit
/// (sharing a layer number) rather than introducing sub-layers.
fn layer_map() -> HashMap<&'static str, u32> {
    let entries: &[(&str, u32)] = &[
        // Layer 1: identity foundation.
        ("rizer-symbols", 1),
        // Layer 2: format / auth readers and shared data models
        // (same-layer DAGs allowed per ADR 0009;
        // rizer-beam-format consumes rizer-etf).
        ("rizer-beam-format", 2),
        ("rizer-boot-script", 2),
        ("rizer-companion-beams", 2),
        ("rizer-cookie", 2),
        ("rizer-dets", 2),
        ("rizer-diagnostics", 2),
        ("rizer-disk-log", 2),
        ("rizer-erl-ast", 2),
        ("rizer-elixir-dbgi", 2),
        ("rizer-erl-term", 2),
        ("rizer-etf", 2),
        ("rizer-gleam-cache", 2),
        ("rizer-source", 2),
        ("rizer-types", 2),
        // Layer 3: project introspection, EPMD client, spec view,
        // structural BEAM-module diff, appup view, release walker,
        // AST rewriter.
        ("rizer-appup", 3),
        ("rizer-erl-rewrite", 3),
        ("rizer-dialect", 3),
        ("rizer-relup", 3),
        ("rizer-release", 3),
        ("rizer-beam-diff", 3),
        ("rizer-beam-disasm", 3),
        ("rizer-epmd", 3),
        ("rizer-project", 3),
        ("rizer-spec", 3),
        ("rizer-app-resource", 3),
        ("rizer-config", 3),
        ("rizer-edoc", 3),
        ("rizer-exdoc", 3),
        ("rizer-elixir-quoted", 3),
        ("rizer-elixir-spec", 3),
        ("rizer-core-erlang", 3),
        ("rizer-crashdump", 3),
        ("rizer-trace-events", 3),
        ("rizer-types-stdlib", 3),
        ("rizer-mnesia", 3),
        ("rizer-fprof", 3),
        ("rizer-eprof", 3),
        ("rizer-cprof", 3),
        ("rizer-ets-snapshot", 3),
        ("rizer-cover", 3),
        ("rizer-cover-types", 4),
        ("rizer-msacc", 3),
        ("rizer-instrument", 3),
        // Layer 4: distribution state machine and application-protocol crates.
        // rizer-rpc is a same-layer DAG above rizer-erldist per ADR 0009.
        // rizer-spec-diff is a same-layer sibling: signature-level diff over
        // rizer-spec (layer 3) values.
        ("rizer-behaviours", 4),
        ("rizer-crashdump-diff", 4),
        ("rizer-project-lock", 4),
        ("rizer-crashdump-resolver", 4),
        ("rizer-erldist", 4),
        ("rizer-project-probe", 4),
        ("rizer-rpc", 4),
        ("rizer-spec-diff", 4),
        ("rizer-spec-lower", 4),
        ("rizer-tracer-client", 4),
        ("rizer-ttb", 4),
        // Layer 5: blocking adapter crates and analysis-tier model crates.
        // rizer-trace-live is a same-layer sibling of rizer-erldist-blocking
        // per ADR 0009: it owns a DistConnection directly and drives the
        // trace lifecycle in lockstep with the dist control plane.
        ("rizer-epmd-blocking", 5),
        ("rizer-erldist-blocking", 5),
        ("rizer-erldist-tls-blocking", 5),
        // Blocking RPC drive loop over rizer-rpc (4) + rizer-erldist (4).
        // Same-layer DAG with the -live client crates (also layer 5) per
        // ADR 0009; depends only on layer-4 crates, so no cycle.
        ("rizer-rpc-blocking", 5),
        // Shared live-RPC client base; same-layer DAG with rizer-rpc-blocking
        // and the -live client crates (all layer 5) per ADR 0009.
        ("rizer-rpc-live", 5),
        ("rizer-code-server-model", 5),
        ("rizer-callgraph", 5),
        ("rizer-childspec", 5),
        ("rizer-xref", 5),
        ("rizer-trace-live", 5),
        ("rizer-instrument-live", 5),
        ("rizer-msacc-live", 5),
        ("rizer-cprof-live", 5),
        ("rizer-eprof-live", 5),
        ("rizer-fprof-live", 5),
        // ADR 0017: phase-9.5 BIF-query wrappers ship as sans-io codec
        // (layer 4) + -live client (layer 5). rizer-app-runtime has
        // been split; rizer-process-info / rizer-system-info splits
        // follow in subsequent commits.
        ("rizer-app-runtime", 4),
        ("rizer-app-runtime-live", 5),
        ("rizer-pg", 4),
        ("rizer-pg-live", 5),
        ("rizer-global", 4),
        ("rizer-global-live", 5),
        ("rizer-supervisor", 4),
        ("rizer-supervisor-live", 5),
        ("rizer-sys", 4),
        ("rizer-sys-live", 5),
        ("rizer-net-kernel", 4),
        ("rizer-net-kernel-live", 5),
        ("rizer-persistent-term", 4),
        ("rizer-persistent-term-live", 5),
        ("rizer-code", 4),
        ("rizer-code-live", 5),
        ("rizer-port-info", 4),
        ("rizer-port-info-live", 5),
        ("rizer-file", 4),
        ("rizer-file-live", 5),
        ("rizer-process-info", 4),
        ("rizer-process-info-live", 5),
        ("rizer-system-info", 4),
        ("rizer-system-info-live", 5),
        // Layer 6: cluster introspection toolkit + anchor primitive.
        ("rizer-anchor", 6),
        ("rizer-dist-pool", 6),
        ("rizer-cluster", 6),
        ("rizer-cluster-strategy", 6),
        // Layer 7: HCR safety analyzer + cluster fan-out + node + cover-live + cluster-live.
        ("rizer-cluster-fanout", 7),
        ("rizer-cluster-live", 7),
        ("rizer-cover-live", 7),
        ("rizer-cover-report", 5),
        ("rizer-hcr-safety", 7),
        ("rizer-node", 7),
        // Layer 9: applications (HCR safety, observer, ...).
        ("rizer-explorer", 9),
    ];
    entries.iter().copied().collect()
}

fn cmd_check_layers() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    let layers = layer_map();

    // Build-time crates and test-only crates are exempt from layer
    // enforcement. `xtask` is the build-time runner; `rizer-otp-harness`
    // is a test-only support crate consumed exclusively as a
    // `[dev-dependencies]` entry of phase-9.5 realotp suites.
    let excluded: HashSet<&str> = ["xtask", "rizer-otp-harness"].iter().copied().collect();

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

/// Checks two scope-doc invariants:
///
/// 1. Every crate's `Status:` line in `docs/crates/<name>.md` matches the
///    at-a-glance status column in `docs/design/02-roadmap.md`.
/// 2. **Ready/must-build coherence**: no `Status: ready` crate still lists
///    pending items under "### Must build before ready" -- that section must
///    be absent or carry only a "(None outstanding)" sentinel. This enforces
///    the scope-and-completeness axis mechanically; historically, several
///    crates shipped `ready` with outstanding must-build items because the
///    Status flag was flipped without walking the section back (ADR 0005's
///    release-readiness checklist is the prose discipline; this is its teeth).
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
/// Pair rows in the roadmap (`rizer-X + -live`) cover two crates. Each
/// sibling is normalised to the pair-row status and compared individually.
///
/// Scope docs with no corresponding roadmap row are skipped (test-only
/// crates like `rizer-otp-harness` have scope docs but no roadmap entry).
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
        // Skip wildcard rows like "rizer-typesig ..."
        if crate_col.contains("...") {
            continue;
        }

        let row_status = status_col.trim().to_string();

        // Pair rows contain " + ": e.g. "`rizer-process-info` + `-live`"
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
    // Keying on the H3 heading alone let rizer-erldist evade this gate by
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
// check-deferrals
// ---------------------------------------------------------------------------

/// Enforce the deferral-bar discipline from `docs/stewardship/scope-and-completeness.md`
/// and ADR 0005's release-readiness checklist.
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
/// Escape hatch: append `<!-- allowed-no-consumer -->` to an entry that is
/// genuinely speculative ergonomics (serde convenience, a Display impl) and
/// legitimately carries "no consumer yet" without a concrete blocker.
///
/// Anti-pattern phrases (from scope-and-completeness.md § deferred bar):
/// - "no internal rizer crate consumes" / "no rizer consumer"
/// - "we will get to it" / "get to it later" / "later phase"
/// - "api shape is uncertain" / "we need a consumer to anchor"
/// - "niche; v0" / "niche, v0" (bare niche without real reason)
/// - "we will refine later" / "will refine later"
///
/// "no consumer yet" is treated as an anti-pattern when the entry also lacks
/// an engineering-reason marker AND does not carry the `<!-- allowed-no-consumer -->`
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
/// "no consumer yet" (and close variants) is handled separately because it
/// is allowed for speculative ergonomics -- see `deferral_violation`.
static HARD_ANTIPATTERNS: &[(&str, &str)] = &[
    (
        "no internal rizer crate consumes",
        "polls wrong audience (scope-and-completeness.md: 'no internal rizer crate consumes this yet' is not a valid deferral reason)",
    ),
    (
        "no rizer consumer",
        "polls wrong audience (scope-and-completeness.md: 'no rizer consumer' is not a valid deferral reason)",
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
        "we need a consumer to anchor",
        "pre-1.0 shape is cheapest to change; waiting for a consumer deadlocks adoption",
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
///    "no consumer yet" soft-anti-pattern is allowed.
/// 2. If the entry has NO engineering-reason marker:
///    a. Any hard anti-pattern phrase triggers a violation.
///    b. "no consumer yet" (and close variants) triggers a violation unless
///    the entry carries the `<!-- allowed-no-consumer -->` escape hatch.
fn deferral_violation(entry: &str) -> Option<String> {
    // Normalise newlines and runs of whitespace to single spaces so that
    // multi-line entries do not break phrase matching when a key word
    // wraps across a line boundary (e.g. "Engineering\nreason:").
    let normalised: String = entry.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = normalised.to_ascii_lowercase();
    let has_escape_hatch = entry.contains("<!-- allowed-no-consumer -->");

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
    // or entries that only say "no consumer yet" with nothing else).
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

    // "no consumer yet" and close variants are soft: allowed when a reason
    // marker is present (speculative-ergonomics entries on a complete surface
    // may legitimately say "no consumer yet" alongside a real reason) OR when
    // the escape hatch is present.
    let no_consumer_phrases: &[&str] = &[
        "no consumer yet",
        "none do yet",
        "no consumer needs",
        "no consumer has",
        "until a consumer surfaces",
        "until a consumer needs",
    ];
    if !has_reason_marker {
        for phrase in no_consumer_phrases {
            if lower.contains(phrase) {
                return Some(format!(
                    "soft anti-pattern '{phrase}' without an engineering-reason \
                     explanation or escape hatch (<!-- allowed-no-consumer -->); \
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
        // The form rizer-erldist used to evade the H3-keyed gate: a labeled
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
        // "no consumer yet" is soft-anti-pattern but is allowed alongside a real reason.
        let entry = "**Typed DateTime.** *Engineering reason:* no consumer yet computes \
                     durations from these values; typed decoding adds surface without demand. \
                     Earns its place when a consumer wants uptime computations.";
        assert!(
            deferral_violation(entry).is_none(),
            "'no consumer yet' + *Engineering reason:* should pass"
        );
    }

    #[test]
    fn deferral_no_consumer_allowed_with_escape_hatch() {
        // Speculative-ergonomics entry: no reason marker but has escape hatch.
        let entry = "**Display impl.** No consumer yet has asked for this. \
                     <!-- allowed-no-consumer -->";
        assert!(
            deferral_violation(entry).is_none(),
            "'no consumer yet' + escape hatch should pass"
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
        let entry = "**Feature X.** No internal rizer crate consumes this yet. \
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
        let entry = "**Serde derive.** No consumer yet has asked for serialization.";
        let v = deferral_violation(entry);
        assert!(
            v.is_some(),
            "'no consumer yet' without marker or hatch must fail"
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
        let entry = "**Builder API.** API shape is uncertain; we need a consumer to anchor \
                     the design choice. Will ship once the shape is clearer.";
        let v = deferral_violation(entry);
        assert!(v.is_some(), "'API shape is uncertain' must fail");
        assert!(v.unwrap().contains("hard anti-pattern"));
    }
}
